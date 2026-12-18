use std::{convert::Infallible, net::IpAddr, time::Duration};
use app_core::offline::MediaContent;
use http::{HeaderMap, HeaderValue, Request, Response, StatusCode, header};
use hyper::{body::Incoming, server::conn::http1, service::service_fn};
use hyper_util::rt::{TokioIo, TokioTimer};
use tokio::task::JoinSet;
use url::Url;
use reqwest::{Client, redirect::Policy};
use crate::bilibili::USER_AGENT;

pub(crate) fn cdn_client(connect_timeout: Duration) -> reqwest::ClientBuilder {
    Client::builder()
        .tls_backend_native()
        .https_only(true)
        .user_agent(USER_AGENT)
        .no_proxy()
        .no_gzip()
        .redirect(Policy::none())
        .referer(false)
        .retry(reqwest::retry::never())
        .connect_timeout(connect_timeout)
        .pool_idle_timeout(Duration::from_secs(15))
        .pool_max_idle_per_host(3)
}

pub(crate) fn media_url(mut url: Url) -> Option<Url> {
    url.set_password(None).ok()?;
    url.set_username("").ok()?;
    Some(url)
}

pub(crate) fn is_redirect(status: StatusCode) -> bool {
    status.is_redirection() && status != StatusCode::NOT_MODIFIED
}

pub(crate) fn redirect_url(url: &Url, headers: &HeaderMap) -> Option<Url> {
    let location = headers.get_all(header::LOCATION).iter().next_back()?;
    media_url(url.join(location.to_str().ok()?).ok()?)
}

pub(crate) fn is_identity(headers: &HeaderMap) -> bool {
    headers
        .get_all(header::CONTENT_ENCODING)
        .iter()
        .all(|encoding| encoding == "identity")
}

pub(crate) fn parse_range(value: &HeaderValue) -> Option<MediaContent> {
    let (range, total) = value.to_str().ok()?.strip_prefix("bytes ")?.split_once('/')?;
    let (start, end) = range.split_once('-')?;
    let (start, end, total) = (start.parse().ok()?, end.parse().ok()?, total.parse().ok()?);
    (start <= end && end < total).then_some(MediaContent::Partial { start, end, total })
}

pub(crate) async fn serve<F, B>(
    listener: tokio::net::TcpListener,
    peer_ip: IpAddr,
    closed: async_channel::Receiver<()>,
    respond: impl Fn(Request<Incoming>) -> F + Clone + Send + 'static,
) where
    F: Future<Output = Result<Response<B>, Infallible>> + Send + 'static,
    B: hyper::body::Body + Send + 'static,
    B::Data: Send,
    B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            biased;
            _ = closed.recv() => return,
            _ = connections.join_next(), if !connections.is_empty() => {},
            incoming = listener.accept(), if connections.len() < 8 => {
                let Ok((connection, peer)) = incoming else { return; };
                if peer.ip() == peer_ip {
                    let respond = respond.clone();
                    connections.spawn(async move {
                        let _ = http1::Builder::new()
                            .keep_alive(false)
                            .timer(TokioTimer::new())
                            .header_read_timeout(Duration::from_secs(5))
                            .serve_connection(TokioIo::new(connection), service_fn(respond))
                            .await;
                    });
                }
            }
        }
    }
}
