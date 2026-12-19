use std::{
    collections::VecDeque,
    convert::Infallible,
    io,
    net::{Ipv4Addr, TcpListener},
    ops::Range,
    sync::{
        Arc, LazyLock, Mutex, MutexGuard,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::Duration,
};

use app_core::{offline::MediaContent, streams::is_pcdn_host};
use futures_util::stream;
use http::{HeaderValue, Method, Request, Response, StatusCode, header};
use http_body_util::{BodyExt, Empty, StreamBody, combinators::UnsyncBoxBody};
use hyper::body::{Bytes, Frame, Incoming};
use media_core::{
    playback::stream::VOD_TIMEOUT,
    source::{AudioCandidates, AudioResourceKey, Media, MediaCandidate, PlaybackRelay},
};
use reqwest::Client;
use tokio::{
    runtime,
    sync::watch,
    time::{Instant, timeout},
};
use url::Url;

use crate::media_http::{is_identity, is_redirect, media_url, parse_range, redirect_url, serve};

type Body = UnsyncBoxBody<Bytes, io::Error>;
const RESPONSE_BUDGET: Duration = VOD_TIMEOUT.saturating_sub(Duration::from_millis(300));

const BLOCK: usize = 64 * 1024;
const HEAD: u64 = 512 * 1024;
const LIMIT: usize = 4 * 1024 * 1024;
const METADATA_BUDGET: usize = 64 * 1024;
const MAX_BLOCKS: usize = (LIMIT - METADATA_BUDGET) / BLOCK;
const MAX_SPANS: usize = 8;
const MAX_KEY_LEN: usize = 4096;

#[derive(Default)]
struct AudioSlot {
    key: Option<AudioResourceKey>,
    generation: u64,
    identity: Option<Identity>,
    blocks: VecDeque<Block>,
}

struct Block {
    start: u64,
    data: Box<[u8]>,
    valid: Vec<Range<usize>>,
}

struct AudioCache {
    slot: Arc<Mutex<AudioSlot>>,
    generation: u64,
}

impl AudioCache {
    fn attach(slot: &Arc<Mutex<AudioSlot>>, key: Option<&AudioResourceKey>) -> Option<Self> {
        let key = key.filter(|k| {
            !k.video.is_empty()
                && !k.codec.is_empty()
                && k.quality != 0
                && k.video.len() + k.language.len() + k.codec.len() <= MAX_KEY_LEN
        });
        let mut state = slot.lock().ok()?;
        if state.key.as_ref() != key {
            *state = AudioSlot {
                key: key.cloned(),
                generation: state.generation.wrapping_add(1),
                ..AudioSlot::default()
            };
        }
        key.map(|_| Self { slot: slot.clone(), generation: state.generation })
    }

    fn lock(&self) -> Option<MutexGuard<'_, AudioSlot>> {
        let slot = self.slot.lock().ok()?;
        (slot.generation == self.generation).then_some(slot)
    }
}

impl AudioSlot {
    fn read(&self, offset: u64, end: u64) -> Option<Bytes> {
        let index = (offset % BLOCK as u64) as usize;
        let block = self.blocks.iter().find(|b| b.start == offset - index as u64)?;
        let range = block.valid.iter().find(|r| r.contains(&index))?;
        let last = (end - block.start).min((range.end - 1) as u64) as usize;
        Some(Bytes::from(block.data[index..=last].to_vec()))
    }

    fn take_block(&mut self, start: u64) -> Option<Block> {
        if let Some(i) = self.blocks.iter().position(|b| b.start == start) {
            return self.blocks.remove(i);
        }
        if self.blocks.len() < MAX_BLOCKS {
            return Some(Block {
                start,
                data: vec![0; BLOCK].into_boxed_slice(),
                valid: Vec::new(),
            });
        }
        let i = self.blocks.iter().position(|b| b.start >= HEAD)?;
        let mut block = self.blocks.remove(i)?;
        block.start = start;
        block.valid.clear();
        Some(block)
    }

    fn write(&mut self, mut offset: u64, mut data: &[u8]) {
        while !data.is_empty() {
            let index = (offset % BLOCK as u64) as usize;
            let start = offset - index as u64;
            let Some(mut block) = self.take_block(start) else {
                return;
            };
            let count = data.len().min(BLOCK - index);
            block.data[index..index + count].copy_from_slice(&data[..count]);
            let mut span = index..index + count;
            block.valid.retain(|r| {
                if r.end < span.start || r.start > span.end {
                    return true;
                }
                span.start = span.start.min(r.start);
                span.end = span.end.max(r.end);
                false
            });
            let i = block.valid.partition_point(|r| r.start < span.start);
            block.valid.insert(i, span);
            block.valid.truncate(MAX_SPANS);
            self.blocks.push_back(block);
            data = &data[count..];
            offset += count as u64;
        }
    }
}

struct Relay {
    main: Arc<Track>,
    audio: Option<Arc<Track>>,
    seek: watch::Sender<()>,
    _close: async_channel::Sender<()>,
}

struct Track {
    local: String,
    path: String,
    urls: Vec<Url>,
    client: Client,
    referer: HeaderValue,
    current: AtomicUsize,
    retry: watch::Sender<()>,
    exhausted: AtomicBool,
    generation: watch::Receiver<()>,
    identity: Mutex<Option<Identity>>,
    cache: Option<AudioCache>,
}

#[derive(Clone)]
struct Identity {
    total: u64,
    etag: Option<HeaderValue>,
    filename: String,
}

impl Identity {
    fn matches(&self, other: &Self) -> bool {
        self.total == other.total
            && match (&self.etag, &other.etag) {
                (Some(a), Some(b)) => a == b,
                _ => !self.filename.is_empty() && self.filename == other.filename,
            }
    }
}

impl PlaybackRelay for Relay {
    fn candidate(&self) -> MediaCandidate {
        MediaCandidate {
            url: self.main.local.clone(),
            audio: self.audio.as_ref().map(|audio| {
                Arc::new(AudioCandidates { primary: audio.local.clone(), backups: Vec::new() })
            }),
        }
    }

    fn upstream(&self) -> (&str, Option<&str>) {
        (self.main.url(), self.audio.as_ref().map(|a| a.url()))
    }

    fn cancel_pending(&self) {
        self.seek.send_replace(());
        self.main.exhausted.store(false, Ordering::Release);
    }

    fn retry_video_range(&self) -> bool {
        self.main.retry.send(()).is_ok()
    }

    fn exhausted(&self) -> bool {
        self.main.exhausted.load(Ordering::Acquire)
            && self
                .main
                .urls
                .iter()
                .any(|url| !url.host_str().is_some_and(is_pcdn_host))
    }
}

pub fn playback_relay(media: &Media) -> Option<Box<dyn PlaybackRelay>> {
    let first = media.candidates.first()?;
    if media
        .candidates
        .iter()
        .any(|c| !c.url.starts_with("https://") || c.audio.is_some() != first.audio.is_some())
    {
        return None;
    }
    let client = crate::media_http::cdn_client(VOD_TIMEOUT).build().ok()?;
    static SLOT: LazyLock<Arc<Mutex<AudioSlot>>> = LazyLock::new(Default::default);
    start(media, client, &SLOT).map(|relay| Box::new(relay) as Box<dyn PlaybackRelay>)
}

fn start(media: &Media, client: Client, slot: &Arc<Mutex<AudioSlot>>) -> Option<Relay> {
    let runtime = runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(4)
        .build()
        .ok()?;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).ok()?;
    let address = listener.local_addr().ok()?;
    listener.set_nonblocking(true).ok()?;
    let listener = {
        let _guard = runtime.enter();
        tokio::net::TcpListener::from_std(listener).ok()?
    };
    let (seek, generation) = watch::channel(());
    let track = |urls: Vec<&str>| {
        let urls = urls
            .into_iter()
            .map(|url| media_url(Url::parse(url).ok()?))
            .collect::<Option<Vec<_>>>()?;
        let path = format!("/{}.mp4", uuid::Uuid::new_v4().simple());
        Some(Track {
            local: format!("http://{address}{path}"),
            path,
            cache: None,
            urls,
            client: client.clone(),
            referer: HeaderValue::from_str(&media.referer).ok()?,
            current: AtomicUsize::new(0),
            retry: watch::channel(()).0,
            exhausted: AtomicBool::new(false),
            generation: generation.clone(),
            identity: Mutex::default(),
        })
    };
    let mut audio = match &media.candidates.first()?.audio {
        Some(a) => Some(track(
            std::iter::once(&a.primary)
                .chain(&a.backups)
                .map(String::as_str)
                .collect(),
        )?),
        None => None,
    };
    let mut main = track(media.candidates.iter().map(|c| c.url.as_str()).collect())?;
    audio.as_mut().unwrap_or(&mut main).cache = AudioCache::attach(slot, media.audio_key.as_ref());
    let main = Arc::new(main);
    let audio = audio.map(Arc::new);
    let (close, closed) = async_channel::bounded(1);
    let relay = Relay {
        main: main.clone(),
        audio: audio.clone(),
        seek,
        _close: close,
    };
    thread::Builder::new()
        .name("giligili-vod-relay".into())
        .spawn(move || {
            runtime.block_on(serve(listener, address.ip(), closed, move |request| {
                let path = request.uri().path();
                let track = if path == main.path {
                    Some(main.clone())
                } else {
                    audio.clone().filter(|a| a.path == path)
                };
                respond(request, track)
            }));
            runtime.shutdown_background();
        })
        .ok()?;
    Some(relay)
}

fn reply(status: StatusCode) -> Response<Body> {
    let mut response = Response::new(Empty::new().map_err(|never| match never {}).boxed_unsync());
    *response.status_mut() = status;
    response
}

async fn respond(
    request: Request<Incoming>,
    track: Option<Arc<Track>>,
) -> Result<Response<Body>, Infallible> {
    let Some(track) = track else {
        return Ok(reply(StatusCode::NOT_FOUND));
    };
    if request.method() != Method::GET && request.method() != Method::HEAD {
        return Ok(reply(StatusCode::METHOD_NOT_ALLOWED));
    }
    let range = request.headers().get(header::RANGE);
    let (start, end) = if let Some(range) = range {
        let Some((start, end)) = range
            .to_str()
            .ok()
            .and_then(|r| r.strip_prefix("bytes="))
            .and_then(|r| r.split_once('-'))
        else {
            return Ok(reply(StatusCode::RANGE_NOT_SATISFIABLE));
        };
        let (Ok(start), Ok(end)) =
            (start.parse::<u64>(), if end.is_empty() { Ok(u64::MAX) } else { end.parse() })
        else {
            return Ok(reply(StatusCode::RANGE_NOT_SATISFIABLE));
        };
        if end < start {
            return Ok(reply(StatusCode::RANGE_NOT_SATISFIABLE));
        }
        (start, end)
    } else {
        (0, u64::MAX)
    };
    let known_size = track.identity.lock().ok().and_then(|i| i.as_ref().map(|i| i.total));
    if let Some(size) = known_size.filter(|size| start >= *size) {
        let mut response = reply(StatusCode::RANGE_NOT_SATISFIABLE);
        if let Ok(value) = HeaderValue::from_str(&format!("bytes */{size}")) {
            response.headers_mut().insert(header::CONTENT_RANGE, value);
        }
        return Ok(response);
    }
    let mut transfer = Transfer::new(track, start, end);
    transfer.prefix = transfer.cached();
    if transfer.prefix.is_none() && !transfer.open().await {
        return Ok(reply(if transfer.stale() {
            StatusCode::CONFLICT
        } else {
            StatusCode::BAD_GATEWAY
        }));
    }
    let mut response = reply(if range.is_some() {
        StatusCode::PARTIAL_CONTENT
    } else {
        StatusCode::OK
    });
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("video/mp4"));
    headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    headers.insert(header::CONTENT_LENGTH, (transfer.end - start + 1).into());
    if range.is_some() {
        let Ok(value) =
            HeaderValue::from_str(&format!("bytes {start}-{}/{}", transfer.end, transfer.total))
        else {
            return Ok(reply(StatusCode::BAD_GATEWAY));
        };
        headers.insert(header::CONTENT_RANGE, value);
    }
    if request.method() == Method::GET {
        *response.body_mut() =
            StreamBody::new(stream::try_unfold(transfer, |mut transfer| async move {
                let bytes = transfer.next().await?;
                Ok::<_, io::Error>(bytes.map(|bytes| (Frame::data(bytes), transfer)))
            }))
            .boxed_unsync();
    }
    Ok(response)
}

impl Track {
    fn url(&self) -> &str {
        self.urls[self.current.load(Ordering::Acquire)].as_str()
    }

    async fn request(&self, index: usize, start: u64, end: u64) -> Option<(reqwest::Response, u64)> {
        let range = if end == u64::MAX {
            format!("bytes={start}-")
        } else {
            format!("bytes={start}-{end}")
        };
        let mut url = self.urls[index].clone();
        for _ in 0..=2 {
            let response = self
                .client
                .get(url.clone())
                .header(header::REFERER, self.referer.clone())
                .header(header::ACCEPT_ENCODING, "identity")
                .header(header::RANGE, &range)
                .send()
                .await
                .ok()?;
            let headers = response.headers();
            if is_redirect(response.status()) {
                url = redirect_url(&url, headers)?;
                continue;
            }
            if response.status() != StatusCode::PARTIAL_CONTENT || !is_identity(headers) {
                return None;
            }
            let MediaContent::Partial { start: first, end: last, total } =
                parse_range(headers.get(header::CONTENT_RANGE)?)?
            else {
                return None;
            };
            if first != start
                || last != end.min(total - 1)
                || response.content_length().is_some_and(|len| len != last - first + 1)
            {
                return None;
            }
            let identity = Identity {
                total,
                filename: self.urls[index].path_segments()?.next_back()?.to_owned(),
                etag: headers
                    .get(header::ETAG)
                    .filter(|e| e.as_bytes().starts_with(b"\""))
                    .cloned(),
            };
            let mut known = self.identity.lock().ok()?;
            if known.as_ref().is_some_and(|previous| !previous.matches(&identity)) {
                if let Some(mut slot) = self.cache.as_ref().and_then(AudioCache::lock)
                    && slot.identity.as_ref().is_some_and(|old| !old.matches(&identity))
                {
                    slot.blocks.clear();
                    slot.identity = None;
                }
                return None;
            }
            let cacheable = identity.filename.len() <= MAX_KEY_LEN
                && identity.etag.as_ref().is_none_or(|e| e.len() <= MAX_KEY_LEN);
            if let Some(mut slot) = self.cache.as_ref().and_then(AudioCache::lock) {
                if slot.identity.as_ref().is_some_and(|old| !old.matches(&identity)) {
                    slot.blocks.clear();
                    slot.identity = None;
                }
                if cacheable {
                    match &mut slot.identity {
                        None => slot.identity = Some(identity.clone()),
                        Some(old) if old.etag.is_none() && identity.etag.is_some() => {
                            old.etag = identity.etag.clone();
                        }
                        _ => {}
                    }
                }
            }
            match &mut *known {
                None => *known = Some(identity),
                Some(previous) if previous.etag.is_none() && identity.etag.is_some() => {
                    previous.etag = identity.etag;
                }
                _ => {}
            }
            return Some((response, total));
        }
        None
    }
}

fn route_attempts(urls: &[Url], current: usize) -> Vec<usize> {
    let edge = |i: &usize| urls[*i].host_str().is_some_and(is_pcdn_host);
    let (mut regular, mut peers): (Vec<_>, Vec<_>) = (0..urls.len()).partition(|i| !edge(i));
    regular.sort_by_key(|i| *i != current);
    let mut attempts = regular.clone();
    attempts.extend(regular);
    if current == 0 && peers.first() == Some(&current) {
        attempts.insert(0, peers.remove(0));
    }
    attempts.extend(peers);
    attempts
}

fn route_budget(remaining: Duration, backups: usize, preferred: bool) -> Duration {
    let attempts = if preferred { backups.min(2) } else { backups };
    remaining / (attempts as u32 + 1)
}

struct Transfer {
    track: Arc<Track>,
    generation: watch::Receiver<()>,
    routes: std::vec::IntoIter<usize>,
    offset: u64,
    end: u64,
    total: u64,
    prefix: Option<Bytes>,
    remote: Option<reqwest::Response>,
    retry: Option<watch::Receiver<()>>,
    deadline: Option<Instant>,
}

impl Transfer {
    fn new(track: Arc<Track>, offset: u64, end: u64) -> Self {
        let current = track.current.load(Ordering::Acquire);
        let routes = route_attempts(&track.urls, current);
        let mut generation = track.generation.clone();
        generation.borrow_and_update();
        Self {
            track,
            generation,
            routes: routes.into_iter(),
            offset,
            end,
            total: 0,
            prefix: None,
            remote: None,
            retry: None,
            deadline: Some(Instant::now() + RESPONSE_BUDGET),
        }
    }

    fn cached(&mut self) -> Option<Bytes> {
        let cache = self.track.cache.as_ref()?;
        let mut known = self.track.identity.lock().ok()?;
        let slot = cache.lock()?;
        let identity = slot.identity.as_ref()?;
        if known.as_ref().is_some_and(|old| !old.matches(identity)) {
            return None;
        }
        let bytes = slot.read(self.offset, self.end)?;
        known.get_or_insert_with(|| identity.clone());
        self.total = identity.total;
        self.end = self.end.min(identity.total - 1);
        self.track.exhausted.store(false, Ordering::Release);
        Some(bytes)
    }

    fn stale(&self) -> bool {
        self.generation.has_changed().unwrap_or(true)
    }

    async fn open(&mut self) -> bool {
        let mut preferred = self.remote.take().is_none();
        self.retry = None;
        while let Some(i) = self.routes.next() {
            if self.stale() {
                return false;
            }
            let remaining = self
                .deadline
                .map_or(RESPONSE_BUDGET, |deadline| deadline.saturating_duration_since(Instant::now()));
            let budget = route_budget(remaining, self.routes.len(), preferred);
            preferred = false;
            let mut cancelled = self.generation.clone();
            let result = tokio::select! {
                biased;
                _ = cancelled.changed() => return false,
                result = timeout(budget,self.track.request(i,self.offset,self.end)) => result,
            };
            if let Ok(Some((response, total))) = result {
                self.total = total;
                self.end = self.end.min(total - 1);
                self.track.current.store(i, Ordering::Release);
                self.track.exhausted.store(false, Ordering::Release);
                self.retry = (self.routes.len() > 0).then(|| self.track.retry.subscribe());
                self.remote = Some(response);
                return true;
            }
        }
        if !self.stale() {
            self.track.exhausted.store(true, Ordering::Release);
        }
        false
    }

    async fn next(&mut self) -> io::Result<Option<Bytes>> {
        while self.offset <= self.end {
            if self.remote.is_none() {
                if self.stale() {
                    return Err(io::ErrorKind::Interrupted.into());
                }
                if let Some(bytes) = self.prefix.take().or_else(|| self.cached()) {
                    self.offset += bytes.len() as u64;
                    self.deadline = None;
                    return Ok(Some(bytes));
                }
                if self.end.checked_add(1) == Some(self.total) {
                    self.end = u64::MAX;
                }
                self.deadline = Some(Instant::now() + RESPONSE_BUDGET);
                if !self.open().await {
                    return Err(io::ErrorKind::UnexpectedEof.into());
                }
            }
            let remote = self.remote.as_mut().ok_or(io::ErrorKind::UnexpectedEof)?;
            let now = Instant::now();
            let deadline = *self.deadline.get_or_insert(now + RESPONSE_BUDGET);
            let remaining = deadline.saturating_duration_since(now);
            let wait = if self.routes.len() == 0 {
                remaining
            } else {
                remaining / 2
            };
            let read = tokio::select! {
                biased;
                _ = self.generation.changed() => return Err(io::ErrorKind::Interrupted.into()),
                _ = async {
                    if let Some(retry) = &mut self.retry {
                        let _ = retry.changed().await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                } => {
                    self.deadline = Some(Instant::now() + RESPONSE_BUDGET);
                    None
                }
                result = timeout(wait, remote.chunk()) => result.ok().and_then(Result::ok).flatten(),
            };
            if let Some(bytes) = read
                && bytes.len() as u64 <= self.end - self.offset + 1
            {
                if let Some(cache) = &self.track.cache
                    && let Ok(known) = self.track.identity.lock()
                    && let Some(mut slot) = cache.lock()
                    && let (Some(a), Some(b)) = (known.as_ref(), slot.identity.as_ref())
                    && a.matches(b)
                {
                    slot.write(self.offset, &bytes);
                }
                self.deadline = None;
                self.offset += bytes.len() as u64;
                return Ok(Some(bytes));
            }
            if !self.open().await {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpStream,
    };

    fn fixture(paths: &[&str]) -> (Relay, TcpListener) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let media = Media {
            audio_key: None,
            volume: None,
            candidates: paths
                .iter()
                .map(|path| MediaCandidate {
                    url: format!("http://{}/{path}", listener.local_addr().unwrap()),
                    audio: None,
                })
                .collect(),
            referer: "https://www.bilibili.com/".into(),
        };
        let relay =
            start(&media, Client::builder().no_proxy().build().unwrap(), &Default::default()).unwrap();
        (relay, listener)
    }

    fn get(url: &str, range: &str) -> reqwest::blocking::Response {
        reqwest::blocking::Client::builder()
            .no_proxy()
            .timeout(VOD_TIMEOUT)
            .build()
            .unwrap()
            .get(url)
            .header(header::RANGE, range)
            .send()
            .unwrap()
    }

    fn request(listener: &TcpListener, path: &str, range: &str) -> TcpStream {
        let (socket, _) = listener.accept().unwrap();
        socket.set_read_timeout(Some(VOD_TIMEOUT)).unwrap();
        let lines = BufReader::new(&socket)
            .lines()
            .map(Result::unwrap)
            .take_while(|l| !l.is_empty())
            .collect::<Vec<_>>();
        assert_eq!(lines[0], format!("GET /{path} HTTP/1.1"));
        assert!(
            lines.iter().any(|l| l.eq_ignore_ascii_case(&format!("range: {range}"))),
            "{lines:?}"
        );
        socket
    }

    fn partial(mut socket: TcpStream, first: u64, etag: &str, data: &str) {
        write!(socket,"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {first}-9/10\r\nContent-Length: {}\r\nETag: \"{etag}\"\r\nConnection: close\r\n\r\n{data}",10-first).unwrap();
    }

    fn audio_key(cid: u64) -> AudioResourceKey {
        AudioResourceKey {
            video: "video".into(),
            part: std::num::NonZeroU64::new(cid).unwrap(),
            quality: 30232,
            codec: "mp4a.40.2".into(),
            codec_id: None,
            language: String::new(),
        }
    }

    fn audio_relay(slot: &Arc<Mutex<AudioSlot>>, base: &str, video: Option<&str>) -> Relay {
        keyed_relay(slot, base, video, Some(1))
    }

    fn keyed_relay(
        slot: &Arc<Mutex<AudioSlot>>,
        base: &str,
        video: Option<&str>,
        cid: Option<u64>,
    ) -> Relay {
        let candidate = match video {
            Some(name) => MediaCandidate {
                url: format!("{base}/{name}"),
                audio: Some(Arc::new(AudioCandidates {
                    primary: format!("{base}/audio?video"),
                    backups: Vec::new(),
                })),
            },
            None => MediaCandidate { url: format!("{base}/audio?new"), audio: None },
        };
        let media = Media {
            audio_key: cid.map(audio_key),
            volume: None,
            candidates: vec![candidate],
            referer: "https://www.bilibili.com/".into(),
        };
        start(&media, Client::builder().no_proxy().build().unwrap(), slot).unwrap()
    }

    #[test]
    fn identical_urls_never_share_audio_across_parts_or_unidentified_streams() {
        let slot = Default::default();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        for (cid, data) in [
            (Some(1), "0123456789"),
            (Some(2), "abcdefghij"),
            (None, "ABCDEFGHIJ"),
            (None, "9876543210"),
        ] {
            let listener = listener.try_clone().unwrap();
            let relay = keyed_relay(&slot, &base, None, cid);
            let server = thread::spawn(move || {
                partial(request(&listener, "audio?new", "bytes=0-"), 0, "same", data);
            });
            assert_eq!(get(&relay.main.local, "bytes=0-").text().unwrap(), data);
            server.join().unwrap();
        }
    }

    #[test]
    fn audio_survives_relay_role_quality_and_host_changes() {
        let slot = Default::default();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let relay = audio_relay(&slot, &base, Some("low"));
        assert!(relay.main.cache.is_none());
        let server = thread::spawn(move || {
            partial(request(&listener, "audio?video", "bytes=0-"), 0, "same", "0123456789");
            listener
        });
        assert_eq!(
            get(&relay.audio.as_ref().unwrap().local, "bytes=0-").text().unwrap(),
            "0123456789"
        );
        drop(relay);
        let listener = server.join().unwrap();
        listener.set_nonblocking(true).unwrap();
        for video in [None, Some("low"), Some("high")] {
            let relay = audio_relay(&slot, &base.replace("127.0.0.1", "localhost"), video);
            let url = &relay.audio.as_ref().unwrap_or(&relay.main).local;
            let response = get(url, "bytes=2-6");
            assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
            assert_eq!(response.headers()[header::CONTENT_RANGE], "bytes 2-6/10");
            assert_eq!(response.text().unwrap(), "23456");
            let full = reqwest::blocking::Client::builder()
                .no_proxy()
                .timeout(VOD_TIMEOUT)
                .build()
                .unwrap()
                .get(url)
                .send()
                .unwrap();
            assert_eq!(full.status(), StatusCode::OK);
            assert_eq!(full.text().unwrap(), "0123456789");
        }
        assert_eq!(listener.accept().unwrap_err().kind(), io::ErrorKind::WouldBlock);
    }

    #[test]
    fn head_and_playback_ranges_are_local_and_seeking_before_a_gap_never_opens_it() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let slot = Default::default();
        let relay = audio_relay(&slot, &base, None);
        let tail = HEAD + BLOCK as u64 - 2;
        {
            let mut state = slot.lock().unwrap();
            state.identity = Some(Identity {
                total: tail + 4,
                filename: "audio".into(),
                etag: None,
            });
            state.write(0, b"head");
            state.write(tail, b"body");
        }
        listener.set_nonblocking(true).unwrap();
        assert_eq!(get(&relay.main.local, "bytes=0-3").text().unwrap(), "head");
        assert_eq!(get(&relay.main.local, &format!("bytes={tail}-")).text().unwrap(), "body");
        runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                for cancel in [false, true] {
                    let mut transfer = Transfer::new(relay.main.clone(), 0, u64::MAX);
                    assert_eq!(transfer.next().await.unwrap().unwrap(), "head");
                    if cancel {
                        relay.cancel_pending();
                        assert_eq!(
                            transfer.next().await.unwrap_err().kind(),
                            io::ErrorKind::Interrupted
                        );
                    }
                }
            });
        assert_eq!(listener.accept().unwrap_err().kind(), io::ErrorKind::WouldBlock);
    }

    #[test]
    fn cached_prefix_streams_before_continuation_and_cancel_preserves_only_received_bytes() {
        use std::io::Read;
        let slot = Default::default();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let relay = audio_relay(&slot, &format!("http://{}", listener.local_addr().unwrap()), None);
        let url = &relay.main.local;
        let server = thread::spawn(move || {
            let held = request(&listener, "audio?new", "bytes=0-");
            partial(held.try_clone().unwrap(), 0, "same", "01234");
            (listener, held)
        });
        let mut first = get(url, "bytes=0-");
        let (listener, _held) = server.join().unwrap();
        first.read_exact(&mut [0; 5]).unwrap();
        relay.cancel_pending();
        assert!(first.read_exact(&mut [0]).is_err());
        drop(first);
        let mut second = get(url, "bytes=2-");
        assert_eq!(second.headers()[header::CONTENT_RANGE], "bytes 2-9/10");
        let mut prefix = [0; 3];
        second.read_exact(&mut prefix).unwrap();
        assert_eq!(&prefix, b"234");
        let failed = request(&listener, "audio?new", "bytes=5-");
        partial(failed, 5, "same", "56");
        let backup = request(&listener, "audio?new", "bytes=7-9");
        partial(backup, 7, "same", "789");
        let mut rest = Vec::new();
        second.read_to_end(&mut rest).unwrap();
        assert_eq!(rest, b"56789");
        assert_eq!(get(url, "bytes=0-").text().unwrap(), "0123456789");
        assert!(!relay.exhausted());
    }

    #[test]
    fn changed_identity_cannot_complete_a_cached_prefix() {
        let slot = Default::default();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let relay = audio_relay(&slot, &base, None);
        let server = thread::spawn(move || {
            let mut socket = request(&listener, "audio?new", "bytes=0-2");
            write!(socket,"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-2/10\r\nContent-Length: 3\r\nETag: \"old\"\r\n\r\n012").unwrap();
            for _ in 0..2 {
                partial(request(&listener, "audio?new", "bytes=3-"), 3, "new", "xxxxxxx");
            }
        });
        assert_eq!(get(&relay.main.local, "bytes=0-2").text().unwrap(), "012");
        drop(relay);
        let relay = audio_relay(&slot, &base, None);
        assert!(get(&relay.main.local, "bytes=0-").bytes().is_err());
        server.join().unwrap();
        assert!(relay.exhausted());
        assert!(slot.lock().unwrap().blocks.is_empty());
    }

    #[test]
    fn strong_etag_upgrades_cached_identity_and_blocks_later_mismatch() {
        let slot = Default::default();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let first = audio_relay(&slot, &base, None);
        let server = thread::spawn(move || {
            let mut socket = request(&listener, "audio?new", "bytes=0-2");
            write!(
                socket,
                "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-2/10\r\nContent-Length: 3\r\n\r\n012"
            )
            .unwrap();
            let mut socket = request(&listener, "audio?new", "bytes=3-5");
            write!(
                socket,
                "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 3-5/10\r\nContent-Length: 3\r\nETag: \"v1\"\r\n\r\n345"
            )
            .unwrap();
            for _ in 0..2 {
                partial(request(&listener, "audio?new", "bytes=6-"), 6, "v2", "xxxx");
            }
        });
        assert_eq!(get(&first.main.local, "bytes=0-2").text().unwrap(), "012");
        drop(first);
        let second = audio_relay(&slot, &base, None);
        assert_eq!(get(&second.main.local, "bytes=3-5").text().unwrap(), "345");
        drop(second);
        let third = audio_relay(&slot, &base, None);
        assert!(get(&third.main.local, "bytes=0-").bytes().is_err());
        server.join().unwrap();
        assert!(third.exhausted());
        assert!(slot.lock().unwrap().blocks.is_empty());
    }

    #[test]
    fn audio_blocks_preserve_head_and_recent_bytes_without_filling_holes() {
        let slot = Default::default();
        let old = AudioCache::attach(&slot, Some(&audio_key(1))).unwrap();
        {
            let mut state = old.lock().unwrap();
            for i in 0..128 {
                state.write(i * BLOCK as u64, &vec![i as u8; BLOCK]);
                let allocated = state
                    .blocks
                    .iter()
                    .map(|b| b.data.len() + b.valid.capacity() * size_of::<Range<usize>>())
                    .sum::<usize>()
                    + state.blocks.capacity() * size_of::<Block>();
                assert!(allocated <= LIMIT);
            }
            for i in 0..128 {
                let offset = i * BLOCK as u64;
                let data = state.read(offset, u64::MAX);
                if offset < HEAD || i >= 128 - MAX_BLOCKS as u64 + HEAD / BLOCK as u64 {
                    assert_eq!(data.unwrap().as_ref(), vec![i as u8; BLOCK]);
                } else {
                    assert!(data.is_none());
                }
            }
        }
        let new = AudioCache::attach(&slot, Some(&audio_key(2))).unwrap();
        assert!(old.lock().is_none());
        let mut state = new.lock().unwrap();
        assert!(state.read(0, 9).is_none());
        state.write(0, b"012");
        state.write(5, b"567");
        assert_eq!(state.read(0, 9).unwrap(), "012");
        assert!(state.read(3, 9).is_none());
        state.write(2, b"2345");
        assert_eq!(state.read(0, 9).unwrap(), "01234567");
    }

    #[test]
    fn interrupted_body_resumes_at_next_byte_without_changing_downstream_response() {
        let (relay, listener) = fixture(&["one", "wrong-range", "wrong-file", "two"]);
        let server = thread::spawn(move || {
            partial(request(&listener, "one", "bytes=2-"), 2, "original", "234");
            partial(request(&listener, "wrong-range", "bytes=5-9"), 4, "original", "456789");
            partial(request(&listener, "wrong-file", "bytes=5-9"), 5, "different", "xxxxx");
            partial(request(&listener, "two", "bytes=5-9"), 5, "original", "56789");
        });
        let response = get(&relay.candidate().url, "bytes=2-");
        assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(response.headers()[header::CONTENT_RANGE], "bytes 2-9/10");
        assert_eq!(response.text().unwrap(), "23456789");
        assert!(relay.upstream().0.ends_with("/two"));
        assert!(!relay.exhausted());
        assert_eq!(get(&relay.candidate().url, "bytes=10-").status(), 416);
        assert!(!relay.exhausted());
        server.join().unwrap();
    }

    #[test]
    fn stalled_seek_switches_upstream_without_reloading_or_repeating_bytes() {
        use std::io::Read;
        let (relay, listener) = fixture(&["slow", "backup"]);
        assert!(!relay.retry_video_range());
        let server = thread::spawn(move || {
            let slow = request(&listener, "slow", "bytes=2-");
            partial(slow.try_clone().unwrap(), 2, "same", "234");
            partial(request(&listener, "backup", "bytes=5-9"), 5, "same", "56789");
        });
        let mut response = get(&relay.candidate().url, "bytes=2-");
        let mut prefix = [0; 3];
        response.read_exact(&mut prefix).unwrap();
        assert_eq!(&prefix, b"234");
        assert!(relay.retry_video_range());
        let mut rest = Vec::new();
        response.read_to_end(&mut rest).unwrap();
        assert_eq!(rest, b"56789");
        assert!(relay.upstream().0.ends_with("/backup"));
        server.join().unwrap();
    }

    #[test]
    fn seek_cancels_waiting_headers_without_exhausting_routes() {
        let (relay, listener) = fixture(&["one"]);
        let url = relay.candidate().url;
        let old = thread::spawn(move || get(&url, "bytes=3-").status());
        let _held = request(&listener, "one", "bytes=3-");
        relay.cancel_pending();
        assert_eq!(old.join().unwrap(), StatusCode::CONFLICT);
        assert!(!relay.exhausted());
        let server =
            thread::spawn(move || partial(request(&listener, "one", "bytes=7-"), 7, "same", "789"));
        assert_eq!(get(&relay.candidate().url, "bytes=7-").text().unwrap(), "789");
        server.join().unwrap();
    }

    #[test]
    fn retries_regular_routes_before_peers_and_honors_a_pinned_peer() {
        let urls = [
            "https://one.example",
            "https://two.example",
            "https://xy123.mcdn.example",
        ]
        .map(|url| Url::parse(url).unwrap());
        assert_eq!(route_attempts(&urls, 1), [1, 0, 1, 0, 2]);
        assert_eq!(route_attempts(&urls, 2), [0, 1, 0, 1, 2]);
        let mut pinned = urls;
        pinned.rotate_right(1);
        assert_eq!(route_attempts(&pinned, 0), [0, 1, 2, 1, 2]);
    }

    #[test]
    fn a_slow_body_on_the_first_route_can_continue_without_a_switch() {
        let (relay, listener) = fixture(&["one", "two", "three"]);
        let server = thread::spawn(move || {
            let mut socket = request(&listener, "one", "bytes=0-");
            write!(socket,"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-9/10\r\nContent-Length: 10\r\nConnection: close\r\n\r\n0123").unwrap();
            thread::sleep(Duration::from_millis(900));
            socket.write_all(b"456789").unwrap();
        });
        let response = get(&relay.candidate().url, "bytes=0-");
        assert_eq!(response.text().unwrap(), "0123456789");
        server.join().unwrap();
        assert!(!relay.exhausted());
    }

    #[test]
    fn a_successful_retry_keeps_the_current_quality() {
        let (relay, listener) = fixture(&["one", "two"]);
        let server = thread::spawn(move || {
            for path in ["one", "two"] {
                let mut socket = request(&listener, path, "bytes=0-");
                write!(
                    socket,
                    "HTTP/1.1 503 Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                )
                .unwrap();
            }
            partial(request(&listener, "one", "bytes=0-"), 0, "same", "0123456789");
        });
        assert_eq!(get(&relay.candidate().url, "bytes=0-").text().unwrap(), "0123456789");
        assert!(!relay.exhausted());
        server.join().unwrap();
    }

    #[test]
    fn retries_every_route_before_reporting_exhaustion() {
        let (relay, listener) = fixture(&["one", "two"]);
        let server = thread::spawn(move || {
            for path in ["one", "two", "one", "two"] {
                let mut socket = request(&listener, path, "bytes=0-");
                write!(
                    socket,
                    "HTTP/1.1 503 Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                )
                .unwrap();
            }
        });
        assert_eq!(get(&relay.candidate().url, "bytes=0-").status(), StatusCode::BAD_GATEWAY);
        assert!(relay.exhausted());
        server.join().unwrap();
    }
}
