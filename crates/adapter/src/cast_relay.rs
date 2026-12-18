use std::{
    convert::Infallible,
    io,
    net::{IpAddr, TcpListener},
    sync::Arc,
    thread,
    time::Duration,
};

use futures_util::stream;
use http_body_util::{BodyExt, Empty, StreamBody, combinators::UnsyncBoxBody};
use hyper::{
    Method, Request, Response, StatusCode,
    body::{Bytes, Frame, Incoming},
    header::{self, HeaderValue},
};
use media_core::source::Media;
use reqwest::Client;
use tokio::{runtime, time::timeout};
use url::Url;

use crate::media_http::{is_identity, is_redirect, media_url, redirect_url, serve};

pub(crate) const CONTENT_FEATURES: &str = "DLNA.ORG_OP=01;DLNA.ORG_CI=0";
pub(crate) const MIME_TYPE: &str = "video/mp4";
const MAX_REDIRECTS: usize = 2;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(7);
const HEADERS_TIMEOUT: Duration = Duration::from_secs(12);
const READ_TIMEOUT: Duration = Duration::from_secs(8);
const PROBE_RANGE: HeaderValue = HeaderValue::from_static("bytes=0-0");

pub(crate) struct Relay {
    uri: String,
    close: async_channel::Sender<()>,
}

pub(crate) fn cdn_client() -> Result<Client, String> {
    let builder = crate::media_http::cdn_client(CONNECT_TIMEOUT).http1_only();
    builder.build().map_err(|_| "无法初始化投屏媒体客户端。".into())
}

impl Relay {
    pub(crate) fn start(
        local: IpAddr,
        renderer: IpAddr,
        media: Media,
        client: Client,
    ) -> Result<Self, String> {
        let runtime = runtime::Builder::new_current_thread()
            .enable_all()
            .max_blocking_threads(8)
            .build()
            .map_err(|_| "无法启动投屏服务。")?;
        let upstream = match runtime.block_on(Upstream::new(media, client)) {
            Ok(upstream) => upstream,
            Err(error) => {
                runtime.shutdown_background();
                return Err(error);
            }
        };
        let listener = TcpListener::bind((local, 0)).map_err(|_| "无法在局域网接口上启动投屏服务。")?;
        let address = listener.local_addr().map_err(|_| "无法读取投屏服务的地址。")?;
        listener.set_nonblocking(true).map_err(|_| "无法配置投屏服务。")?;
        let listener = {
            let _runtime = runtime.enter();
            tokio::net::TcpListener::from_std(listener).map_err(|_| "无法启动投屏服务。")?
        };
        let path: Arc<str> = format!("/{}.mp4", uuid::Uuid::new_v4().simple()).into();
        let upstream = Arc::new(upstream);
        let uri = format!("http://{address}{path}");
        let (close, closed) = async_channel::bounded(1);
        thread::Builder::new()
            .name("giligili-cast-relay".into())
            .spawn(move || {
                runtime.block_on(serve(listener, renderer, closed, move |request| {
                    respond(request, path.clone(), upstream.clone())
                }));
                runtime.shutdown_background();
            })
            .map_err(|_| "无法启动投屏服务。")?;
        Ok(Self { uri, close })
    }

    pub(crate) fn uri(&self) -> &str {
        &self.uri
    }

    pub(crate) fn close(&self) -> bool {
        self.close.close()
    }
}

async fn respond(
    request: Request<Incoming>,
    path: Arc<str>,
    upstream: Arc<Upstream>,
) -> Result<Response<RelayBody>, Infallible> {
    if request.uri().path_and_query().map(|value| value.as_str()) != Some(path.as_ref()) {
        return Ok(reply(StatusCode::NOT_FOUND));
    }
    let method = request.method().clone();
    if method == Method::OPTIONS {
        let mut response = reply(StatusCode::NO_CONTENT);
        let headers = response.headers_mut();
        headers.insert(
            header::ACCESS_CONTROL_ALLOW_METHODS,
            HeaderValue::from_static("GET, HEAD, OPTIONS"),
        );
        headers.insert(header::ACCESS_CONTROL_ALLOW_HEADERS, HeaderValue::from_static("Range"));
        return Ok(response);
    }
    if method != Method::GET && method != Method::HEAD {
        let mut response = reply(StatusCode::METHOD_NOT_ALLOWED);
        response
            .headers_mut()
            .insert(header::ALLOW, HeaderValue::from_static("GET, HEAD, OPTIONS"));
        return Ok(response);
    }
    let range = request.headers().get(header::RANGE).cloned();
    Ok(upstream
        .fetch(&method, range.as_ref())
        .await
        .unwrap_or_else(|| reply(StatusCode::BAD_GATEWAY)))
}

type RelayBody = UnsyncBoxBody<Bytes, io::Error>;

fn media_response(
    remote: reqwest::Response,
    method: &Method,
    status: StatusCode,
) -> Response<RelayBody> {
    let mut response = reply(status);
    let headers = response.headers_mut();
    if let Some(range) = remote.headers().get(header::CONTENT_RANGE) {
        headers.insert(header::CONTENT_RANGE, range.clone());
    }
    if status == StatusCode::RANGE_NOT_SATISFIABLE {
        return response;
    }
    if let Some(length) = remote.headers().get(header::CONTENT_LENGTH) {
        headers.insert(header::CONTENT_LENGTH, length.clone());
    }
    let content_type = remote
        .headers()
        .get(header::CONTENT_TYPE)
        .filter(|value| value.as_bytes().starts_with(b"multipart/byteranges;"))
        .cloned()
        .unwrap_or_else(|| HeaderValue::from_static(MIME_TYPE));
    headers.insert(header::CONTENT_TYPE, content_type);
    headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    headers.insert("contentfeatures.dlna.org", HeaderValue::from_static(CONTENT_FEATURES));
    headers.insert("transfermode.dlna.org", HeaderValue::from_static("Streaming"));
    if method == Method::HEAD {
        return response;
    }
    *response.body_mut() = StreamBody::new(stream::try_unfold(remote, |mut remote| async move {
        let chunk = timeout(READ_TIMEOUT, remote.chunk())
            .await
            .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))?
            .map_err(|error| io::Error::other(error.without_url()))?;
        Ok(chunk.map(|chunk| (Frame::data(chunk), remote)))
    }))
    .boxed_unsync();
    response
}

fn reply(status: StatusCode) -> Response<RelayBody> {
    let mut response = Response::new(Empty::new().map_err(|never| match never {}).boxed_unsync());
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
    headers.insert(
        header::ACCESS_CONTROL_EXPOSE_HEADERS,
        HeaderValue::from_static("Accept-Ranges, Content-Length, Content-Range"),
    );
    response
}

struct Upstream {
    client: Client,
    urls: Vec<String>,
    referer: String,
}

impl Upstream {
    async fn new(media: Media, client: Client) -> Result<Self, String> {
        let mut upstream = Self {
            client,
            urls: media
                .candidates
                .into_iter()
                .filter(|candidate| candidate.audio.is_none())
                .map(|candidate| candidate.url)
                .collect(),
            referer: media.referer,
        };
        for (index, url) in upstream.urls.iter().enumerate() {
            if upstream
                .request(url, &Method::GET, Some(&PROBE_RANGE))
                .await
                .is_some_and(|response| response.status() == StatusCode::PARTIAL_CONTENT)
            {
                upstream.urls[..=index].rotate_right(1);
                return Ok(upstream);
            }
        }
        Err("无法读取可投屏的哔哩哔哩视频流。".to_owned())
    }

    async fn fetch(&self, method: &Method, range: Option<&HeaderValue>) -> Option<Response<RelayBody>> {
        let mut unsatisfiable = None;
        let expected = if range.is_some() {
            StatusCode::PARTIAL_CONTENT
        } else {
            StatusCode::OK
        };
        for url in &self.urls {
            if let Some(response) = self.request(url, method, range).await {
                if response.status() == expected
                    && (method != Method::HEAD
                        || response.headers().contains_key(header::CONTENT_LENGTH))
                {
                    return Some(media_response(response, method, expected));
                }
                if response.status() == StatusCode::RANGE_NOT_SATISFIABLE && range.is_some() {
                    unsatisfiable = Some(response);
                }
            }
            if method == Method::HEAD
                && let Some(mut probe) =
                    self.request(url, &Method::GET, range.or(Some(&PROBE_RANGE))).await
            {
                if probe.status() == StatusCode::RANGE_NOT_SATISFIABLE && range.is_some() {
                    unsatisfiable = Some(probe);
                    continue;
                }
                if probe.status() != StatusCode::PARTIAL_CONTENT {
                    continue;
                }
                if range.is_none() {
                    let Some(length) = probe
                        .headers()
                        .get(header::CONTENT_RANGE)
                        .and_then(|value| value.to_str().ok())
                        .and_then(|value| value.rsplit_once('/'))
                        .and_then(|(_, size)| size.parse::<u64>().ok())
                    else {
                        continue;
                    };
                    probe.headers_mut().remove(header::CONTENT_RANGE);
                    probe
                        .headers_mut()
                        .insert(header::CONTENT_LENGTH, HeaderValue::from(length));
                }
                return Some(media_response(probe, method, expected));
            }
        }
        unsatisfiable.map(|remote| media_response(remote, method, StatusCode::RANGE_NOT_SATISFIABLE))
    }

    async fn request(
        &self,
        url: &str,
        method: &Method,
        range: Option<&HeaderValue>,
    ) -> Option<reqwest::Response> {
        let mut url = media_url(Url::parse(url).ok()?)?;
        for hop in 0..=MAX_REDIRECTS {
            let mut request = self
                .client
                .request(method.clone(), url)
                .header(header::REFERER, &self.referer)
                .header(header::ACCEPT_ENCODING, "identity");
            if let Some(range) = range {
                request = request.header(header::RANGE, range);
            }
            let response = timeout(HEADERS_TIMEOUT, request.send()).await.ok()?.ok()?;
            let status = response.status();
            if !is_redirect(status) {
                return (status == StatusCode::RANGE_NOT_SATISFIABLE || is_identity(response.headers()))
                    .then_some(response);
            }
            if hop == MAX_REDIRECTS {
                return None;
            }
            url = redirect_url(response.url(), response.headers())?;
        }
        None
    }
}
