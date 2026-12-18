use std::time::Duration;

use app_core::offline::{MediaContent, MediaResponse, MediaTransport};
use http::{StatusCode, header};
use reqwest::{
    blocking::{Client, Response},
    redirect::Policy,
};
use url::Url;

use crate::{
    bilibili::USER_AGENT,
    media_http::{parse_range, is_identity, is_redirect, media_url, redirect_url},
};

const TIMEOUT: Duration = Duration::from_secs(8);
const MAX_REDIRECTS: usize = 10;

pub(crate) struct Transport {
    client: Result<Client, reqwest::Error>,
}

impl Transport {
    pub(crate) fn new() -> Self {
        let builder = Client::builder()
            .tls_backend_native()
            .http1_only()
            .https_only(true)
            .user_agent(USER_AGENT)
            .no_proxy()
            .no_gzip()
            .redirect(Policy::none())
            .referer(false)
            .retry(reqwest::retry::never())
            .connect_timeout(TIMEOUT)
            .timeout(TIMEOUT)
            .pool_idle_timeout(Duration::from_secs(15))
            .pool_max_idle_per_host(3);
        Self { client: builder.build() }
    }

    fn fetch(&self, url: &str, referer: &str, range: &str) -> Result<Response, String> {
        let client = self.client.as_ref().map_err(|_| "无法初始化媒体客户端。")?;
        let mut url = Url::parse(url).ok().and_then(media_url).ok_or("媒体地址无效。")?;
        for hop in 0..=MAX_REDIRECTS {
            let response = client
                .get(url)
                .header(header::RANGE, range)
                .header(header::REFERER, referer)
                .header(header::ACCEPT_ENCODING, "identity")
                .send()
                .map_err(|error| format!("媒体请求失败。{}", error.without_url()))?;
            let status = response.status();
            if status.is_client_error() || status.is_server_error() {
                return Err(format!("媒体请求失败。http status: {}", status.as_u16()));
            }
            if !is_redirect(status) {
                return Ok(response);
            }
            if hop == MAX_REDIRECTS {
                break;
            }
            url = redirect_url(response.url(), response.headers())
                .ok_or("媒体请求失败。重定向地址无效。")?;
        }
        Err("媒体请求失败。重定向次数过多。".to_owned())
    }
}

impl MediaTransport for Transport {
    fn request(
        &self,
        url: &str,
        referer: &str,
        start: u64,
        end: Option<u64>,
    ) -> Result<MediaResponse, String> {
        let range = match end {
            Some(end) => format!("bytes={start}-{end}"),
            None => format!("bytes={start}-"),
        };
        let response = self.fetch(url, referer, &range)?;
        let headers = response.headers();
        if !is_identity(headers) {
            return Err("服务器返回了压缩的媒体响应。".into());
        }
        let content = match response.status() {
            StatusCode::PARTIAL_CONTENT => headers
                .get(header::CONTENT_RANGE)
                .and_then(parse_range)
                .ok_or_else(|| "媒体响应缺少有效的数据范围。".to_owned())?,
            StatusCode::OK => MediaContent::Full(
                headers
                    .get(header::CONTENT_LENGTH)
                    .and_then(|value| value.to_str().ok()?.parse().ok()),
            ),
            status => return Err(format!("无法下载媒体（HTTP {status}）。")),
        };
        let etag = headers
            .get(header::ETAG)
            .and_then(|value| value.to_str().ok())
            .filter(|value| value.starts_with('"') && value.ends_with('"'))
            .map(str::to_owned);
        Ok(MediaResponse { content, etag, body: Box::new(response) })
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::TcpListener,
        thread,
    };

    use super::*;

    #[test]
    fn media_range_preserves_wire_bytes_and_rejects_encoded_responses() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = thread::spawn(move || {
            for (path, encoding) in [("/identity", "identity"), ("/encoded", "gzip")] {
                let (mut socket, _) = listener.accept().unwrap();
                socket.set_read_timeout(Some(TIMEOUT)).unwrap();
                let mut input = BufReader::new(&socket);
                let mut request = String::new();
                loop {
                    let mut line = String::new();
                    assert!(input.read_line(&mut line).unwrap() > 0);
                    if line == "\r\n" {
                        break;
                    }
                    request.push_str(&line);
                }
                assert!(request.starts_with(&format!("GET {path} HTTP/1.1\r\n")));
                let headers = request.to_ascii_lowercase();
                assert!(headers.contains("\r\nrange: bytes=1-3\r\n"));
                assert!(headers.contains("\r\naccept-encoding: identity\r\n"));
                write!(
                    socket,
                    "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 1-3/5\r\nContent-Length: 3\r\nContent-Encoding: {encoding}\r\nETag: \"stable\"\r\nConnection: close\r\n\r\nbcd"
                )
                .unwrap();
            }
        });
        let transport = Transport {
            client: Client::builder().no_proxy().no_gzip().timeout(TIMEOUT).build(),
        };
        let referer = "https://www.bilibili.com/";
        let mut response = transport
            .request(&format!("{url}/identity"), referer, 1, Some(3))
            .unwrap();
        assert!(matches!(
            response.content,
            MediaContent::Partial { start: 1, end: 3, total: 5 }
        ));
        assert_eq!(response.etag.as_deref(), Some("\"stable\""));
        let mut bytes = Vec::new();
        response.body.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, b"bcd");
        assert_eq!(
            transport
                .request(&format!("{url}/encoded"), referer, 1, Some(3))
                .err()
                .as_deref(),
            Some("服务器返回了压缩的媒体响应。")
        );
        server.join().unwrap();
    }
}
