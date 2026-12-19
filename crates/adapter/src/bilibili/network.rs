mod dns;
mod reads;

pub(crate) use app_core::network::*;
use std::{
    borrow::Cow,
    collections::HashMap,
    error::Error as _,
    fmt,
    io::{self, Read},
    sync::{
        Arc, Mutex, MutexGuard, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant, SystemTime},
};

use reqwest::{
    IntoUrl, Method, StatusCode,
    blocking::{Body, Client, ClientBuilder, RequestBuilder, Response, multipart::Form},
    header::{self, HeaderName, HeaderValue},
    redirect::Policy,
};

use serde::{Serialize, de::DeserializeOwned};

use url::Url;

use crate::proxy::ExternalClient;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(12);

pub(super) const BODY_LIMIT: u64 = 10 * 1024 * 1024;

#[derive(Clone, Debug)]
pub(super) enum HttpError {
    StatusCode(u16),
    Cooldown(CooldownReason, Duration),
    Timeout,
    Offline,
    Cancelled,
    InvalidResponse,
    InvalidJson {
        category: serde_json::error::Category,
        line: usize,
        column: usize,
    },
    Transport,
}

impl HttpError {
    pub(super) fn diagnostic(&self) -> String {
        match self {
            Self::InvalidJson { category, line, column } => {
                format!("JSON {category:?} at line {line}, column {column}")
            }
            _ => format!("{self:?}"),
        }
    }
}

impl fmt::Display for HttpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::StatusCode(code) => write!(f, "请求返回 HTTP {code}。"),
            Self::Cooldown(reason, delay) => {
                let seconds = delay.as_secs().saturating_add(u64::from(delay.subsec_nanos() > 0));
                write!(f, "{}，请在 {seconds} 秒后重试。", reason.explanation())
            }
            Self::Timeout => f.write_str(NetworkFailure::Timeout.explanation()),
            Self::Offline => f.write_str(NetworkFailure::Offline.explanation()),
            Self::Cancelled => f.write_str("请求已取消。"),
            Self::InvalidResponse | Self::InvalidJson { .. } => {
                f.write_str("返回的数据超过大小限制或格式有误。")
            }
            Self::Transport => f.write_str(NetworkFailure::Unreachable.explanation()),
        }
    }
}

impl From<reqwest::Error> for HttpError {
    fn from(error: reqwest::Error) -> Self {
        Self::from(&error)
    }
}

impl From<&reqwest::Error> for HttpError {
    fn from(error: &reqwest::Error) -> Self {
        if let Some(status) = error.status() {
            Self::StatusCode(status.as_u16())
        } else if error.is_timeout() {
            Self::Timeout
        } else {
            let mut source = error.source();
            while let Some(cause) = source {
                if let Some(io) = cause.downcast_ref::<io::Error>() {
                    match io.kind() {
                        io::ErrorKind::NetworkDown | io::ErrorKind::NetworkUnreachable => {
                            return Self::Offline;
                        }
                        io::ErrorKind::TimedOut => return Self::Timeout,
                        _ => {}
                    }
                }
                source = cause.source();
            }
            Self::Transport
        }
    }
}

impl From<io::Error> for HttpError {
    fn from(error: io::Error) -> Self {
        if error.kind() == io::ErrorKind::TimedOut
            || error.get_ref().is_some_and(|source| {
                source
                    .downcast_ref::<reqwest::Error>()
                    .is_some_and(reqwest::Error::is_timeout)
            })
        {
            Self::Timeout
        } else {
            Self::InvalidResponse
        }
    }
}

impl From<serde_json::Error> for HttpError {
    fn from(error: serde_json::Error) -> Self {
        Self::InvalidJson {
            category: error.classify(),
            line: error.line(),
            column: error.column(),
        }
    }
}

#[derive(Clone)]
pub(super) struct Transport {
    pub(super) guest: Option<Arc<dyn Fn() -> Option<HeaderValue> + Send + Sync>>,
    #[cfg(feature = "memory-soak")]
    pub(super) replay: bool,
    clients: Arc<Clients>,
    revision: Arc<AtomicU64>,
    config: Arc<Mutex<Arc<Config>>>,
    cooldowns: Arc<Mutex<Cooldowns>>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Retry {
    count: u8,
    delay: Duration,
}

struct Config {
    proxy: ProxyMode,
    http2: bool,
    retry: Retry,
}

impl From<&NetworkPrefs> for Config {
    fn from(prefs: &NetworkPrefs) -> Self {
        Self {
            proxy: prefs.proxy.clone(),
            http2: prefs.http2,
            retry: Retry {
                count: prefs.retry_count.min(NetworkPrefs::MAX_RETRY_COUNT),
                delay: Duration::from_millis(prefs.retry_delay_ms.min(NetworkPrefs::MAX_RETRY_DELAY_MS)),
            },
        }
    }
}

#[derive(Default)]
struct Clients {
    http1: Pool,
    http2: Pool,
    reads: OnceLock<Result<reads::Reads, String>>,
}

#[derive(Default)]
struct Pool {
    direct: OnceLock<Result<Client, String>>,
    redirect: OnceLock<Result<Client, String>>,
    read_direct: OnceLock<Result<Arc<reqwest::Client>, String>>,
    read_redirect: OnceLock<Result<Arc<reqwest::Client>, String>>,
}

impl Clients {
    fn pool(&self, http2: bool) -> &Pool {
        if http2 { &self.http2 } else { &self.http1 }
    }

    fn blocking(&self, http2: bool, follow: bool) -> Result<&Client, HttpError> {
        let pool = self.pool(http2);
        let slot = if follow { &pool.redirect } else { &pool.direct };
        initialized(slot, || {
            ClientBuilder::from(api_builder(follow, http2))
                .timeout(REQUEST_TIMEOUT)
                .build()
                .map_err(|_| "无法初始化网络客户端。".to_owned())
        })
    }

    fn reader(&self, http2: bool, follow: bool) -> Result<Arc<reqwest::Client>, HttpError> {
        let pool = self.pool(http2);
        let slot = if follow {
            &pool.read_redirect
        } else {
            &pool.read_direct
        };
        initialized(slot, || {
            api_builder(follow, http2)
                .build()
                .map(Arc::new)
                .map_err(|_| "无法初始化网络客户端。".to_owned())
        })
        .cloned()
    }
}

fn initialized<T>(
    slot: &OnceLock<Result<T, String>>,
    build: impl FnOnce() -> Result<T, String>,
) -> Result<&T, HttpError> {
    slot.get_or_init(|| build().inspect_err(|error| eprintln!("初始化网络服务失败：{error}")))
        .as_ref()
        .map_err(|_| HttpError::Transport)
}

type Cooldowns = HashMap<String, HashMap<String, Cooldown>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CooldownReason {
    RiskControl,
    RateLimited,
}

impl CooldownReason {
    pub(super) fn from_api_code(code: i32) -> Option<Self> {
        match code {
            -352 | -412 => Some(Self::RiskControl),
            -429 | -509 => Some(Self::RateLimited),
            _ => None,
        }
    }

    fn from_status(status: StatusCode) -> Option<Self> {
        match status {
            StatusCode::PRECONDITION_FAILED => Some(Self::RiskControl),
            StatusCode::TOO_MANY_REQUESTS => Some(Self::RateLimited),
            _ => None,
        }
    }

    fn default_delay(self) -> Duration {
        match self {
            Self::RiskControl => Duration::from_secs(5),
            Self::RateLimited => Duration::from_secs(10),
        }
    }

    pub(super) fn explanation(self) -> &'static str {
        match self {
            Self::RiskControl => "哔哩哔哩风控检查拦截了请求",
            Self::RateLimited => "请求过于频繁",
        }
    }
}

struct Cooldown {
    reason: CooldownReason,
    delay: Duration,
    started: Instant,
}

impl Cooldown {
    fn remaining(&self, now: Instant) -> Duration {
        self.delay.saturating_sub(now.saturating_duration_since(self.started))
    }
}

fn lock_cooldowns(cooldowns: &Mutex<Cooldowns>) -> MutexGuard<'_, Cooldowns> {
    cooldowns.lock().unwrap_or_else(|error| {
        let guard = error.into_inner();
        cooldowns.clear_poison();
        guard
    })
}

fn check_cooldown(cooldowns: &Mutex<Cooldowns>, url: &Url) -> Result<(), HttpError> {
    if let Some(host) = bilibili_host(url)
        && let Some(cooldown) = lock_cooldowns(cooldowns)
            .get(host)
            .and_then(|paths| paths.get(url.path()))
    {
        let remaining = cooldown.remaining(Instant::now());
        if !remaining.is_zero() {
            return Err(HttpError::Cooldown(cooldown.reason, remaining));
        }
    }
    Ok(())
}

fn cool_down(cooldowns: &Mutex<Cooldowns>, url: &Url, reason: CooldownReason, delay: Duration) {
    let Some(host) = bilibili_host(url) else {
        return;
    };
    let mut cooldowns = lock_cooldowns(cooldowns);
    let now = Instant::now();
    cooldowns.retain(|_, paths| {
        paths.retain(|_, cooldown| !cooldown.remaining(now).is_zero());
        !paths.is_empty()
    });
    let paths = cooldowns.entry(host.to_owned()).or_default();
    if paths
        .get(url.path())
        .is_none_or(|cooldown| cooldown.remaining(now) <= delay)
    {
        paths.insert(url.path().to_owned(), Cooldown { reason, delay, started: now });
    }
}

fn check_response_status(
    cooldowns: &Mutex<Cooldowns>,
    url: &Url,
    status: StatusCode,
    headers: &header::HeaderMap,
) -> Result<(), HttpError> {
    if let Some(reason) = CooldownReason::from_status(status)
        && bilibili_host(url).is_some()
    {
        let delay = retry_after(headers).unwrap_or_else(|| reason.default_delay());
        cool_down(cooldowns, url, reason, delay);
        Err(HttpError::Cooldown(reason, delay))
    } else if status.is_client_error() || status.is_server_error() {
        Err(HttpError::StatusCode(status.as_u16()))
    } else {
        Ok(())
    }
}

impl Transport {
    pub(super) fn new(prefs: &NetworkPrefs) -> Self {
        Self {
            clients: Arc::default(),
            config: Arc::new(Mutex::new(Arc::new(Config::from(prefs)))),
            revision: Arc::default(),
            #[cfg(feature = "memory-soak")]
            replay: false,
            guest: None,
            cooldowns: Arc::default(),
        }
    }

    fn reads(&self) -> Result<&reads::Reads, HttpError> {
        initialized(&self.clients.reads, || reads::Reads::new(self.cooldowns.clone()))
    }

    fn config(&self) -> Arc<Config> {
        self.config
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub(super) fn set_network(&self, prefs: &NetworkPrefs) {
        let config = Arc::new(Config::from(prefs));
        *self.config.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = config;
    }

    pub(super) fn update_requests(&self) -> Result<UpdateRequests, String> {
        let config = self.config();
        Ok(UpdateRequests {
            transport: self.clone(),
            client: ExternalClient::new(&config.proxy, config.http2, REQUEST_TIMEOUT)?,
            config,
        })
    }

    pub(super) fn check_cooldown(&self, url: &Url) -> Result<(), HttpError> {
        check_cooldown(&self.cooldowns, url)
    }

    pub(super) fn revision(&self) -> u64 {
        self.revision.load(Ordering::Relaxed)
    }

    pub(super) fn invalidate(&self) {
        self.revision.fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn observe_api_code(&self, url: &Url, code: i32) {
        if let Some(reason) = CooldownReason::from_api_code(code) {
            cool_down(&self.cooldowns, url, reason, reason.default_delay());
        }
    }

    fn check_status(&self, response: Response) -> Result<Response, HttpError> {
        check_response_status(&self.cooldowns, response.url(), response.status(), response.headers())?;
        Ok(response)
    }

    pub(super) fn get(&self, url: impl IntoUrl) -> Request<'_> {
        self.request(Method::GET, url, Route::FollowRedirects, &self.config())
    }

    pub(super) fn post(&self, url: impl IntoUrl) -> Request<'_> {
        self.request(Method::POST, url, Route::Direct, &self.config())
    }

    pub(super) fn grpc_post(&self, url: impl IntoUrl) -> Request<'_> {
        self.request(Method::POST, url, Route::Grpc, &self.config())
            .header(header::CONTENT_TYPE, "application/grpc")
    }

    fn request<'a>(
        &'a self,
        method: Method,
        url: impl IntoUrl,
        route: Route<'a>,
        config: &Config,
    ) -> Request<'a> {
        let retry = if matches!(method, Method::GET | Method::HEAD) {
            config.retry
        } else {
            Retry::default()
        };
        let http2 = config.http2 && !matches!(route, Route::Grpc);
        let client = route.client(&self.clients, http2, false);
        Request {
            transport: self,
            builder: client.map(|client| client.request(method, url).timeout(REQUEST_TIMEOUT)),
            buffered: matches!(route, Route::FollowRedirects),
            route,
            http2,
            retry,
            limit: BODY_LIMIT,
        }
    }
}

#[derive(Clone)]
pub(super) struct UpdateRequests {
    transport: Transport,
    client: ExternalClient,
    config: Arc<Config>,
}

impl UpdateRequests {
    pub(super) fn get(&self, url: Url) -> Result<Request<'_>, String> {
        let client = self.client.for_url(&url)?;
        Ok(self
            .transport
            .request(Method::GET, url, Route::Fixed(client), &self.config))
    }
}

fn api_builder(follow: bool, http2: bool) -> reqwest::ClientBuilder {
    let redirect = if follow {
        Policy::limited(10)
    } else {
        Policy::none()
    };
    crate::proxy::client_builder(redirect, http2)
        .no_proxy()
        .dns_resolver(Arc::new(dns::BilibiliDns::default()))
}

fn carries_credentials(request: &reqwest::blocking::Request) -> bool {
    let headers = request.headers();
    headers.contains_key(header::COOKIE)
        || headers.contains_key(header::AUTHORIZATION)
        || headers.contains_key(header::PROXY_AUTHORIZATION)
        || !request.url().username().is_empty()
        || request.url().password().is_some()
}

enum Route<'a> {
    FollowRedirects,
    Direct,
    Grpc,
    Fixed(Cow<'a, Client>),
}

impl Route<'_> {
    fn client<'a>(
        &'a self,
        clients: &'a Clients,
        http2: bool,
        follow: bool,
    ) -> Result<&'a Client, HttpError> {
        match self {
            Self::Fixed(client) => Ok(client.as_ref()),
            _ => clients.blocking(http2, follow && matches!(self, Self::FollowRedirects)),
        }
    }
}

pub(super) struct Request<'a> {
    transport: &'a Transport,
    builder: Result<RequestBuilder, HttpError>,
    route: Route<'a>,
    http2: bool,
    retry: Retry,
    buffered: bool,
    limit: u64,
}

impl Request<'_> {
    #[cfg(test)]
    pub(super) fn build_without_redirects(self) -> reqwest::blocking::Request {
        assert!(!matches!(self.route, Route::FollowRedirects));
        self.builder.unwrap().build().unwrap()
    }

    pub(super) fn no_redirect(mut self) -> Self {
        if matches!(self.route, Route::FollowRedirects) {
            self.route = Route::Direct;
        }
        self
    }

    pub(super) fn independent(mut self) -> Self {
        self.buffered = false;
        self
    }

    pub(super) fn limit(mut self, limit: u64) -> Self {
        self.limit = limit;
        self
    }

    pub(super) fn no_retry(mut self) -> Self {
        self.retry = Retry::default();
        self
    }

    pub(super) fn timeout(mut self, timeout: Duration) -> Self {
        self.builder = self.builder.map(|builder| builder.timeout(timeout));
        self
    }

    pub(super) fn header<K, V>(mut self, name: K, value: V) -> Self
    where
        HeaderName: TryFrom<K>,
        <HeaderName as TryFrom<K>>::Error: Into<http::Error>,
        HeaderValue: TryFrom<V>,
        <HeaderValue as TryFrom<V>>::Error: Into<http::Error>,
    {
        self.builder = self.builder.map(|builder| builder.header(name, value));
        self
    }

    pub(super) fn query(self, name: impl AsRef<str>, value: impl AsRef<str>) -> Self {
        self.query_pairs([(name, value)])
    }

    pub(super) fn query_pairs<K: AsRef<str>, V: AsRef<str>>(
        mut self,
        pairs: impl IntoIterator<Item = (K, V)>,
    ) -> Self {
        let pairs: Vec<_> = pairs.into_iter().collect();
        let pairs: Vec<_> = pairs
            .iter()
            .map(|(key, value)| (key.as_ref(), value.as_ref()))
            .collect();
        self.builder = self.builder.map(|builder| builder.query(&pairs));
        self
    }

    pub(super) fn send(mut self, body: impl Into<Body>) -> Result<Response, HttpError> {
        self.builder = self.builder.map(|builder| builder.body(body));
        self.call()
    }

    pub(super) fn send_multipart(mut self, form: Form) -> Result<Response, HttpError> {
        self.builder = self.builder.map(|builder| builder.multipart(form));
        self.call()
    }

    pub(super) fn send_json(mut self, value: impl Serialize) -> Result<Response, HttpError> {
        self.builder = self.builder.map(|builder| builder.json(&value));
        self.call()
    }

    pub(super) fn send_form(
        self,
        fields: impl IntoIterator<Item = (impl AsRef<str>, impl AsRef<str>)>,
    ) -> Result<Response, HttpError> {
        let body: String = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(fields)
            .finish();
        self.header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .send(body)
    }

    pub(super) fn update_response(self) -> Result<Response, HttpError> {
        #[cfg(feature = "memory-soak")]
        if self.transport.replay {
            return self.read(false, None).map(|(response, _)| response);
        }
        Ok(self.builder?.send()?)
    }

    pub(super) fn call(self) -> Result<Response, HttpError> {
        self.execute(false)
    }

    pub(super) fn call_allow_not_found(self) -> Result<Response, HttpError> {
        self.execute(true)
    }

    pub(super) fn bytes(self) -> Result<(Response, Arc<[u8]>), HttpError> {
        self.read(false, None)
    }

    pub(super) fn asset(self, generation: u64) -> Result<(Response, Arc<[u8]>), HttpError> {
        self.read(false, Some(generation))
    }

    fn read(
        self,
        allow_not_found: bool,
        asset: Option<u64>,
    ) -> Result<(Response, Arc<[u8]>), HttpError> {
        let mut request = self.builder?.build()?;
        #[cfg(feature = "memory-soak")]
        if self.transport.replay {
            return super::soak::response(request.url());
        }
        if asset.is_none()
            && request.url().scheme() == "https"
            && request.url().host_str() == Some("api.bilibili.com")
            && request.url().port().is_none()
            && request.url().path().starts_with("/x/")
            && request
                .headers()
                .get(header::COOKIE)
                .is_none_or(|v| v.as_bytes().starts_with(b"buvid3=") && !v.as_bytes().contains(&b';'))
            && let Some(provider) = &self.transport.guest
        {
            self.transport.check_cooldown(request.url())?;
            if let Some(cookie) = provider() {
                request.headers_mut().insert(header::COOKIE, cookie);
            }
        }
        let context = if asset.is_some() {
            ReadContext::for_asset()
        } else {
            ReadContext::current()
        };
        let query = reads::Query {
            client: self.transport.clients.reader(
                self.http2,
                matches!(self.route, Route::FollowRedirects) && !carries_credentials(&request),
            )?,
            request,
            retry: self.retry,
            limit: self.limit,
            generation: asset.map_or_else(
                || reads::Generation::Api(self.transport.revision()),
                reads::Generation::Asset,
            ),
            allow_not_found,
        };
        let reply = self.transport.reads()?.get(query, context)?;
        let bytes = reply.body().clone();
        let response = Response::from(reply.map(hyper::body::Bytes::from_owner));
        Ok((response, bytes))
    }

    fn execute(self, allow_not_found: bool) -> Result<Response, HttpError> {
        #[cfg(feature = "memory-soak")]
        if self.transport.replay {
            return self.read(allow_not_found, None).map(|(response, _)| response);
        }
        if self.buffered {
            return self.read(allow_not_found, None).map(|(response, _)| response);
        }
        let request = self.builder?.build()?;
        let client =
            self.route
                .client(&self.transport.clients, self.http2, !carries_credentials(&request))?;
        let attempts = self.retry.count;
        let check_status = |response: Response| {
            if allow_not_found && response.status() == StatusCode::NOT_FOUND {
                Ok(response)
            } else {
                self.transport.check_status(response)
            }
        };
        for attempt in 1..=attempts {
            self.transport.check_cooldown(request.url())?;
            let Some(next) = request.try_clone() else {
                break;
            };
            let delay = match client.execute(next) {
                Ok(response) => {
                    let Some(delay) = response_retry_delay(request.url(), &response) else {
                        return check_status(response);
                    };
                    delay
                }
                Err(error) if retry_error(request.url(), &error) => Duration::ZERO,
                Err(error) => return Err(error.into()),
            };
            thread::sleep(delay.max(self.retry.delay * u32::from(attempt)));
        }
        self.transport.check_cooldown(request.url())?;
        let write = request.method() == Method::POST;
        let response = client.execute(request)?;
        if write {
            self.transport.invalidate();
        }
        check_status(response)
    }
}

fn bilibili_host(url: &Url) -> Option<&str> {
    url.host_str()
        .filter(|host| *host == "bilibili.com" || host.ends_with(".bilibili.com"))
}

fn response_retry_delay(request_url: &Url, response: &Response) -> Option<Duration> {
    retry_status(request_url, response.url(), response.status(), response.headers())
}

fn retry_status(
    request_url: &Url,
    url: &Url,
    status: StatusCode,
    headers: &header::HeaderMap,
) -> Option<Duration> {
    if bilibili_host(request_url).is_some() || bilibili_host(url).is_some() {
        return None;
    }
    if matches!(status.as_u16(), 408 | 429 | 500 | 502 | 503 | 504) {
        let delay = retry_after(headers).unwrap_or_default();
        return (delay <= REQUEST_TIMEOUT).then_some(delay);
    }
    None
}

pub(super) fn retry_after(headers: &header::HeaderMap) -> Option<Duration> {
    let value = headers.get(header::RETRY_AFTER).and_then(|value| value.to_str().ok())?;
    if let Ok(seconds) = value.parse::<u64>() {
        return Some(Duration::from_secs(seconds));
    }
    httpdate::parse_http_date(value)
        .ok()
        .map(|date| date.duration_since(SystemTime::now()).unwrap_or_default())
}

fn retry_error(request_url: &Url, error: &reqwest::Error) -> bool {
    if bilibili_host(request_url).is_some() || error.url().and_then(bilibili_host).is_some() {
        return error.is_connect() && !matches!(HttpError::from(error), HttpError::Offline);
    }
    if error.is_timeout() {
        return true;
    }
    let mut source = error.source();
    while let Some(error) = source {
        if let Some(io) = error.downcast_ref::<io::Error>()
            && matches!(
                io.kind(),
                io::ErrorKind::ConnectionReset
                    | io::ErrorKind::ConnectionRefused
                    | io::ErrorKind::ConnectionAborted
                    | io::ErrorKind::UnexpectedEof
                    | io::ErrorKind::BrokenPipe
            )
        {
            return true;
        }
        if let Some(hyper) = error.downcast_ref::<hyper::Error>()
            && hyper.is_incomplete_message()
        {
            return true;
        }
        source = error.source();
    }
    false
}

pub(super) trait ResponseRead {
    fn read_bytes(&mut self, limit: u64) -> Result<Vec<u8>, HttpError>;
    fn read_text(&mut self, limit: u64) -> Result<String, HttpError>;
    fn read_json_limited<T: DeserializeOwned>(&mut self, limit: u64) -> Result<T, HttpError>;
    fn read_json<T: DeserializeOwned>(&mut self) -> Result<T, HttpError> {
        self.read_json_limited(BODY_LIMIT)
    }
}

impl ResponseRead for Response {
    fn read_bytes(&mut self, limit: u64) -> Result<Vec<u8>, HttpError> {
        if self.content_length().is_some_and(|length| length > limit) {
            return Err(HttpError::InvalidResponse);
        }
        let mut bytes = Vec::new();
        self.take(limit.saturating_add(1)).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > limit {
            return Err(HttpError::InvalidResponse);
        }
        Ok(bytes)
    }

    fn read_text(&mut self, limit: u64) -> Result<String, HttpError> {
        String::from_utf8(self.read_bytes(limit)?).map_err(|_| HttpError::InvalidResponse)
    }

    fn read_json_limited<T: DeserializeOwned>(&mut self, limit: u64) -> Result<T, HttpError> {
        Ok(serde_json::from_slice(&self.read_bytes(limit)?)?)
    }
}

pub(super) fn public_url(url: &Url) -> bool {
    url.scheme() == "https"
        && url.host().is_some()
        && url.username().is_empty()
        && url.password().is_none()
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::ResponseBuilderExt;

    fn response(url: &Url, status: u16, retry_after: Option<&str>) -> Response {
        let mut response = http::Response::builder().url(url.clone()).status(status);
        if let Some(retry_after) = retry_after {
            response = response.header(header::RETRY_AFTER, retry_after);
        }
        Response::from(response.body("").unwrap())
    }

    #[test]
    fn network_changes_apply_to_new_requests_only() {
        use std::net::TcpListener;

        let origin = TcpListener::bind("127.0.0.1:0").unwrap();
        origin.set_nonblocking(true).unwrap();
        let url = Url::parse(&format!("https://{}/", origin.local_addr().unwrap())).unwrap();
        let timeout = Duration::from_millis(120);
        let delay = Duration::from_millis(80);
        let mut prefs = NetworkPrefs {
            proxy: ProxyMode::Direct,
            retry_count: 0,
            ..Default::default()
        };
        let transport = Transport::new(&prefs);
        let settings = transport.clone();
        let pending = transport.get(url.clone());
        let original = transport.clients.reader(true, true).unwrap();

        prefs.retry_count = 1;
        prefs.retry_delay_ms = delay.as_millis() as u64;
        settings.set_network(&prefs);
        assert!(Arc::ptr_eq(&original, &transport.clients.reader(true, true).unwrap()));
        let updates = transport.update_requests().unwrap();
        let queued = transport.get(url.clone());
        let blocking = transport.get(url.clone()).independent();

        prefs.http2 = false;
        prefs.retry_count = 0;
        settings.set_network(&prefs);
        let current = transport.get(url.clone());
        assert!(!current.http2);
        assert!(pending.http2);
        assert!(!transport.grpc_post(url.clone()).http2);
        assert!(!Arc::ptr_eq(&original, &transport.clients.reader(false, true).unwrap()));

        let check = |request: Request<'_>, attempts: u32| {
            let start = Instant::now();
            assert!(request.timeout(timeout).call().is_err());
            if attempts > 1 {
                assert!(start.elapsed() >= timeout * attempts + delay / 2);
            }
            for _ in 0..attempts {
                origin.accept().unwrap();
            }
            assert_eq!(origin.accept().unwrap_err().kind(), io::ErrorKind::WouldBlock);
        };
        check(pending, 1);
        check(queued, 2);
        check(blocking, 2);
        check(current, 1);
        check(updates.get(url.clone()).unwrap(), 2);
        check(transport.update_requests().unwrap().get(url.clone()).unwrap(), 1);
        prefs.http2 = true;
        settings.set_network(&prefs);
        assert!(transport.get(url).http2);
        assert!(Arc::ptr_eq(&original, &transport.clients.reader(true, true).unwrap()));
    }

    #[test]
    fn only_external_requests_use_the_selected_proxy() {
        use std::{net::TcpListener, process::Command};

        const CHILD: &str = "GILIGILI_PROXY_TEST_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let proxy = TcpListener::bind("127.0.0.1:0").unwrap();
            let output = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", thread::current().name().unwrap()])
                .env(CHILD, "1")
                .env("HTTPS_PROXY", format!("http://{}", proxy.local_addr().unwrap()))
                .env_remove("REQUEST_METHOD")
                .env_remove("NO_PROXY")
                .env_remove("no_proxy")
                .output()
                .unwrap();
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stdout));
            proxy.set_nonblocking(true).unwrap();
            assert!(proxy.accept().is_ok());
            assert_eq!(proxy.accept().unwrap_err().kind(), io::ErrorKind::WouldBlock);
            return;
        }

        let origin = TcpListener::bind("127.0.0.1:0").unwrap();
        let manual = TcpListener::bind("127.0.0.1:0").unwrap();
        origin.set_nonblocking(true).unwrap();
        manual.set_nonblocking(true).unwrap();
        let url = Url::parse(&format!("https://{}/", origin.local_addr().unwrap())).unwrap();
        let timeout = Duration::from_millis(250);
        let transport = Transport::new(&NetworkPrefs::default());
        let settings = transport.clone();
        let original = transport.update_requests().unwrap();
        for mode in [
            ProxyMode::Direct,
            ProxyMode::Manual(manual.local_addr().unwrap().to_string().parse().unwrap()),
            ProxyMode::Manual(format!("socks5://{}", manual.local_addr().unwrap()).parse().unwrap()),
        ] {
            settings.set_network(&NetworkPrefs { proxy: mode.clone(), ..Default::default() });
            let _ = transport.get(url.clone()).timeout(timeout).no_retry().call();
            assert!(origin.accept().is_ok(), "{mode:?}");
            let updates = transport.update_requests().unwrap();
            let _ = updates.get(url.clone()).unwrap().timeout(timeout).no_retry().call();
            assert_eq!(origin.accept().is_ok(), matches!(mode, ProxyMode::Direct));
            assert_eq!(manual.accept().is_ok(), matches!(mode, ProxyMode::Manual(_)));
        }
        let _ = original.get(url).unwrap().timeout(timeout).no_retry().call();
        assert!(manual.accept().is_err());
        assert!(origin.accept().is_err());
    }

    #[test]
    fn cooldown_covers_other_queries_to_the_same_endpoint() {
        let transport = Transport::new(&NetworkPrefs::default());
        let first = Url::parse("https://api.bilibili.com/x/feed?number=1").unwrap();
        let second = Url::parse("https://api.bilibili.com/x/feed?number=2").unwrap();
        let other_path = Url::parse("https://api.bilibili.com/x/other").unwrap();
        let other_host = Url::parse("https://app.bilibili.com/x/feed").unwrap();
        transport.observe_api_code(&first, -352);

        assert!(matches!(
            transport.clone().check_cooldown(&second),
            Err(HttpError::Cooldown(CooldownReason::RiskControl, _))
        ));
        assert!(transport.check_cooldown(&other_path).is_ok());
        assert!(transport.check_cooldown(&other_host).is_ok());

        cool_down(&transport.cooldowns, &other_path, CooldownReason::RiskControl, Duration::ZERO);
        assert!(transport.check_cooldown(&other_path).is_ok());
    }

    #[test]
    fn cooldown_survives_a_poisoned_lock() {
        let transport = Transport::new(&NetworkPrefs::default());
        let url = Url::parse("https://api.bilibili.com/x/feed").unwrap();
        cool_down(&transport.cooldowns, &url, CooldownReason::RateLimited, Duration::MAX);

        let cooldowns = &transport.cooldowns;
        let result = std::panic::catch_unwind(|| {
            let _guard = cooldowns.lock().unwrap();
            panic!("poison cooldown state");
        });
        assert!(result.is_err());

        assert!(matches!(
            transport.check_cooldown(&url),
            Err(HttpError::Cooldown(CooldownReason::RateLimited, _))
        ));
        assert!(!cooldowns.is_poisoned());
    }

    #[test]
    fn business_codes_set_their_own_cooldown_durations() {
        use CooldownReason::{RateLimited, RiskControl};

        let transport = Transport::new(&NetworkPrefs::default());
        for (code, reason, seconds) in [
            (-352, RiskControl, 5),
            (-412, RiskControl, 5),
            (-429, RateLimited, 10),
            (-509, RateLimited, 10),
        ] {
            let path = format!("/x/feed/{code}");
            let url = Url::parse(&format!("https://api.bilibili.com{path}")).unwrap();
            transport.observe_api_code(&url, code);
            let cooldowns = transport.cooldowns.lock().unwrap();
            let cooldown = &cooldowns["api.bilibili.com"][&path];
            let delay = Duration::from_secs(seconds);
            assert_eq!(cooldown.reason, reason);
            assert_eq!(cooldown.remaining(cooldown.started), delay);
            assert_eq!(cooldown.remaining(cooldown.started + delay), Duration::ZERO);
        }
    }

    #[test]
    fn response_cooldown_uses_status_and_retry_after_from_bilibili() {
        use CooldownReason::{RateLimited, RiskControl};

        let transport = Transport::new(&NetworkPrefs::default());
        let host = "api.bilibili.com";
        for (index, (status, header, reason, seconds)) in [
            (412, None, RiskControl, 5),
            (429, None, RateLimited, 10),
            (412, Some("45"), RiskControl, 45),
            (429, Some("120"), RateLimited, 120),
            (429, Some("18446744073709551615"), RateLimited, u64::MAX),
        ]
        .into_iter()
        .enumerate()
        {
            let path = format!("/x/feed/{index}");
            let url = Url::parse(&format!("https://{host}{path}")).unwrap();
            let delay = Duration::from_secs(seconds);
            assert!(matches!(
                transport.check_status(response(&url, status, header)),
                Err(HttpError::Cooldown(actual_reason, actual_delay))
                    if actual_reason == reason && actual_delay == delay
            ));
            let cooldowns = transport.cooldowns.lock().unwrap();
            let cooldown = &cooldowns[host][&path];
            assert_eq!(cooldown.reason, reason);
            assert_eq!(cooldown.remaining(cooldown.started), delay);
        }

        let other = Url::parse("https://example.com/x/feed").unwrap();
        for status in [412, 429] {
            assert!(matches!(
                transport.check_status(response(&other, status, Some("120"))),
                Err(HttpError::StatusCode(actual)) if actual == status
            ));
        }
    }

    #[test]
    fn response_retries_exclude_bilibili_requests_and_redirect_targets() {
        let bilibili = Url::parse("https://api.bilibili.com/x/feed").unwrap();
        let other = Url::parse("https://example.com/x/feed").unwrap();
        for status in [408, 429, 500, 502, 503, 504] {
            let bilibili_response = response(&bilibili, status, Some("1"));
            let other_response = response(&other, status, Some("1"));
            assert_eq!(response_retry_delay(&bilibili, &bilibili_response), None);
            assert_eq!(response_retry_delay(&bilibili, &other_response), None);
            assert_eq!(response_retry_delay(&other, &bilibili_response), None);
            assert_eq!(response_retry_delay(&other, &other_response), Some(Duration::from_secs(1)));
        }
        assert_eq!(response_retry_delay(&other, &response(&other, 429, Some("120"))), None);
        assert_eq!(response_retry_delay(&other, &response(&other, 412, None)), None);
    }
}
