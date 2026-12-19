use std::{
    convert::Infallible,
    io,
    net::{Ipv4Addr, TcpListener},
    sync::{
        Arc, Mutex,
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
    source::{AudioCandidates, Media, MediaCandidate, PlaybackRelay},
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
}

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
    start(media, client).map(|relay| Box::new(relay) as Box<dyn PlaybackRelay>)
}

fn start(media: &Media, client: Client) -> Option<Relay> {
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
        Some(Arc::new(Track {
            local: format!("http://{address}{path}"),
            path,
            urls,
            client: client.clone(),
            referer: HeaderValue::from_str(&media.referer).ok()?,
            current: AtomicUsize::new(0),
            retry: watch::channel(()).0,
            exhausted: AtomicBool::new(false),
            generation: generation.clone(),
            identity: Mutex::default(),
        }))
    };
    let audio = match &media.candidates.first()?.audio {
        Some(a) => Some(track(
            std::iter::once(&a.primary)
                .chain(&a.backups)
                .map(String::as_str)
                .collect(),
        )?),
        None => None,
    };
    let main = track(media.candidates.iter().map(|c| c.url.as_str()).collect())?;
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
    if !transfer.open().await {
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
            match known.as_ref() {
                None => *known = Some(identity),
                Some(previous) if !previous.matches(&identity) => return None,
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
            remote: None,
            retry: None,
            deadline: Some(Instant::now() + RESPONSE_BUDGET),
        }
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
        let relay = start(&media, Client::builder().no_proxy().build().unwrap()).unwrap();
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
