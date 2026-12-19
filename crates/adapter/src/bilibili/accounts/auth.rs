use std::{
    num::NonZeroU64,
    time::{Duration, Instant},
};

use app_core::accounts::auth::{AuthError, Authentication, QrChallenge, QrPoll};
use reqwest::{
    blocking::Response,
    header::{self, HeaderValue},
};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::value::RawValue;

use crate::bilibili::network::{HttpError, NetworkFailure, ResponseRead};
use crate::bilibili::{API, Api, Envelope, SITE, https_url, signing::sign_app_query};

use super::{Account, Buvid, Cookies, LoginMethod, Session};

const QR_GENERATE: &str = "https://passport.bilibili.com/x/passport-tv-login/qrcode/auth_code";
const QR_POLL: &str = "https://passport.bilibili.com/x/passport-tv-login/qrcode/poll";
const LOGOUT: &str = "https://passport.bilibili.com/login/exit/v2";
const QR_VALIDITY: Duration = Duration::from_secs(180);

impl Authentication for Api {
    fn begin_qr(&self) -> Result<QrChallenge, AuthError> {
        let started_at = Instant::now();
        let mut response = self.qr_request(
            QR_GENERATE,
            [("local_id", "0"), ("platform", "android"), ("mobi_app", "android_hd")],
        )?;
        let qr: QrData = read_data(&mut response)?;
        let url = https_url(&qr.url)
            .filter(|url| url.host_str() == Some("passport.bilibili.com") && url.port().is_none())
            .ok_or(AuthError::InvalidResponse)?;
        if qr.auth_code.trim().is_empty() {
            return Err(AuthError::InvalidResponse);
        }
        Ok(QrChallenge::new(url, qr.auth_code, started_at + QR_VALIDITY))
    }

    fn poll_qr(&self, challenge: &QrChallenge) -> Result<QrPoll, AuthError> {
        if Instant::now() >= challenge.expires_at() {
            return Ok(QrPoll::Expired);
        }
        let mut response =
            self.qr_request(QR_POLL, [("auth_code", challenge.key()), ("local_id", "0")])?;
        let poll = auth_envelope(&mut response)?;
        if let Some(status) = qr_pending(poll.code)? {
            return Ok(status);
        }
        let login: QrLogin = decode_data(poll.data.as_deref())?;
        self.verify_app_login(login.token, login.cookie_info)
            .map(QrPoll::Confirmed)
    }

    fn import_cookie(&self, cookie: &str) -> Result<Session, AuthError> {
        let cookies = Cookies::parse(cookie).ok_or(AuthError::InvalidCookie)?;
        self.verify_cookies(cookies, LoginMethod::Cookie)
    }

    fn recheck_session(&self, session: &Session, buvid: Option<&Buvid>) -> Result<Session, AuthError> {
        let account = self.nav(session.cookie_header(buvid), session.account().method)?;
        if account.mid != session.account().mid {
            return Err(AuthError::AccountChanged);
        }
        Ok(Session::new(
            account,
            session.cookies().clone(),
            session.access_key().map(str::to_owned),
        ))
    }

    fn logout_session(&self, session: &Session, buvid: Option<&Buvid>) -> Result<(), AuthError> {
        let csrf = session.csrf().ok_or(AuthError::MissingCsrf)?;
        let mut response = checked_response(
            self.transport
                .post(LOGOUT)
                .header(header::COOKIE, session.cookie_header(buvid))
                .header(header::ORIGIN, SITE.trim_end_matches('/'))
                .header(header::REFERER, SITE)
                .header(header::ACCEPT, "application/json")
                .send_form([("biliCSRF", csrf)]),
        )?;
        read_envelope(&mut response)?;
        Ok(())
    }

    fn random_buvid(&self) -> Result<Buvid, AuthError> {
        self.bootstrap_guest(None)
    }
}

impl Api {
    pub(crate) fn bootstrap_guest(&self, existing: Option<Buvid>) -> Result<Buvid, AuthError> {
        let home =
            checked_response(self.transport.get(SITE).no_redirect().independent().no_retry().call())?;
        let cookie = |key: &str| {
            home.headers()
                .get_all(header::SET_COOKIE)
                .iter()
                .filter_map(|v| v.to_str().ok())
                .find_map(|s| {
                    let (name, value) = s.split(';').next()?.split_once('=')?;
                    (name == key).then_some(value)
                })
        };
        let third = existing.or_else(|| cookie("buvid3").and_then(Buvid::parse));
        let nut = cookie("b_nut").and_then(|s| s.parse::<u64>().ok());
        let mut pairs = Vec::new();
        if let Some(id) = &third {
            pairs.push(format!("buvid3={}", id.as_str()));
        }
        if let Some(n) = nut {
            pairs.push(format!("b_nut={n}"));
        }
        let mut request = self
            .transport
            .get(format!("{API}/x/frontend/finger/spi"))
            .no_redirect()
            .no_retry()
            .independent()
            .header(header::REFERER, SITE);
        if !pairs.is_empty() {
            request = request.header(header::COOKIE, pairs.join("; "));
        }
        let mut response = checked_response(request.call())?;
        let envelope = auth_envelope(&mut response)?;
        self.transport.observe_api_code(response.url(), envelope.code);
        if envelope.code != 0 {
            return Err(platform_error(envelope.code));
        }
        let data: Fingerprint = decode_data(envelope.data.as_deref())?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| AuthError::InvalidResponse)?
            .as_secs();
        third
            .or_else(|| Buvid::parse(&data.b_3))
            .and_then(|id| id.with_guest(&data.b_4, nut, now))
            .ok_or(AuthError::InvalidResponse)
    }

    fn verify_cookies(&self, cookies: Cookies, method: LoginMethod) -> Result<Session, AuthError> {
        let account = self.nav(cookies.header(None), method)?;
        Ok(Session::new(account, cookies, None))
    }

    fn verify_app_login(&self, token: AppToken, cookie_info: AppCookies) -> Result<Session, AuthError> {
        if token.access_token.is_empty()
            || !token.access_token.bytes().all(|byte| byte.is_ascii_graphic())
        {
            return Err(AuthError::InvalidResponse);
        }
        let pairs: Vec<_> = cookie_info
            .cookies
            .into_iter()
            .map(|cookie| format!("{}={}", cookie.name, cookie.value))
            .collect();
        let cookies =
            Cookies::from_pairs(pairs.iter().map(String::as_str)).ok_or(AuthError::InvalidResponse)?;
        let account = self.nav(cookies.header(None), LoginMethod::App)?;
        if account.mid != token.mid {
            return Err(AuthError::AccountChanged);
        }
        Ok(Session::new(account, cookies, Some(token.access_token)))
    }

    fn nav(&self, cookie: HeaderValue, method: LoginMethod) -> Result<Account, AuthError> {
        let mut response = self.auth_get(&format!("{API}/x/web-interface/nav"), Some(cookie))?;
        let data: Nav = read_data(&mut response)?;
        data.into_account(method)
    }

    fn auth_get(&self, url: &str, cookie: Option<HeaderValue>) -> Result<Response, AuthError> {
        let mut request = self
            .transport
            .get(url)
            .no_redirect()
            .header(header::REFERER, SITE)
            .header(header::ACCEPT, "application/json");
        if let Some(cookie) = cookie {
            request = request.header(header::COOKIE, cookie);
        } else {
            request = request.independent();
        }
        checked_response(request.limit(256 * 1024).call())
    }

    fn qr_request<'a>(
        &self,
        url: &str,
        params: impl IntoIterator<Item = (&'static str, &'a str)>,
    ) -> Result<Response, AuthError> {
        let params = sign_app_query(params).map_err(|_| AuthError::InvalidResponse)?;
        checked_response(
            self.transport
                .post(url)
                .query_pairs(params)
                .header(header::ACCEPT, "application/json")
                .send_form([] as [(&str, &str); 0]),
        )
    }
}

#[derive(Deserialize)]
struct QrData {
    url: String,
    auth_code: String,
}

#[derive(Deserialize)]
struct QrLogin {
    #[serde(flatten)]
    token: AppToken,
    cookie_info: AppCookies,
}

#[derive(Deserialize)]
struct AppToken {
    mid: NonZeroU64,
    access_token: String,
}

#[derive(Deserialize)]
struct AppCookies {
    cookies: Vec<AppCookie>,
}

#[derive(Deserialize)]
struct AppCookie {
    name: String,
    value: String,
}

fn qr_pending(code: i32) -> Result<Option<QrPoll>, AuthError> {
    match code {
        0 => Ok(None),
        86039 => Ok(Some(QrPoll::WaitingForScan)),
        86090 => Ok(Some(QrPoll::WaitingForConfirmation)),
        86038 => Ok(Some(QrPoll::Expired)),
        code => Err(platform_error(code)),
    }
}

#[derive(Deserialize)]
struct Nav {
    #[serde(rename = "isLogin")]
    is_login: bool,
    mid: Option<u64>,
    uname: Option<String>,
}

impl Nav {
    fn into_account(self, method: LoginMethod) -> Result<Account, AuthError> {
        if !self.is_login {
            return Err(AuthError::Expired);
        }
        let mid = self.mid.and_then(NonZeroU64::new).ok_or(AuthError::InvalidResponse)?;
        let name = self
            .uname
            .filter(|name| !name.trim().is_empty())
            .ok_or(AuthError::InvalidResponse)?;
        Ok(Account { mid, name, method })
    }
}

#[derive(Deserialize)]
struct Fingerprint {
    b_3: String,
    b_4: String,
}

fn read_data<T: DeserializeOwned>(response: &mut Response) -> Result<T, AuthError> {
    decode_data(read_envelope(response)?.as_deref())
}

fn decode_data<T: DeserializeOwned>(data: Option<&RawValue>) -> Result<T, AuthError> {
    let data = data.ok_or(AuthError::InvalidResponse)?;
    serde_json::from_str(data.get()).map_err(|_| AuthError::InvalidResponse)
}

fn auth_envelope(response: &mut Response) -> Result<Envelope<Box<RawValue>>, AuthError> {
    response.read_json_limited(256 * 1024).map_err(http_error)
}

fn read_envelope(response: &mut Response) -> Result<Option<Box<RawValue>>, AuthError> {
    let envelope = auth_envelope(response)?;
    if envelope.code != 0 {
        return Err(platform_error(envelope.code));
    }
    Ok(envelope.data)
}

fn checked_response(result: Result<Response, HttpError>) -> Result<Response, AuthError> {
    let response = result.map_err(http_error)?;
    if !response.status().is_success() {
        return Err(AuthError::Http(response.status().as_u16()));
    }
    Ok(response)
}

fn http_error(error: HttpError) -> AuthError {
    match error {
        HttpError::StatusCode(401) => AuthError::Expired,
        HttpError::StatusCode(412 | 429) | HttpError::Cooldown(..) => AuthError::RiskControl,
        HttpError::StatusCode(status) => AuthError::Http(status),
        HttpError::InvalidResponse | HttpError::InvalidJson { .. } => AuthError::InvalidResponse,
        HttpError::Offline => AuthError::Network(NetworkFailure::Offline),
        HttpError::Timeout => AuthError::Network(NetworkFailure::Timeout),
        HttpError::Transport | HttpError::Cancelled => AuthError::Network(NetworkFailure::Unreachable),
    }
}

fn platform_error(code: i32) -> AuthError {
    match code {
        -101 => AuthError::Expired,
        -352 | -401 | -412 | -429 | -509 => AuthError::RiskControl,
        _ => AuthError::Rejected(code),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn poll_uses_the_app_login_status() {
        assert!(matches!(qr_pending(86039), Ok(Some(QrPoll::WaitingForScan))));
        assert!(matches!(qr_pending(86090), Ok(Some(QrPoll::WaitingForConfirmation))));
        assert!(matches!(qr_pending(86038), Ok(Some(QrPoll::Expired))));
        assert!(matches!(qr_pending(0), Ok(None)));
        assert!(matches!(qr_pending(-352), Err(AuthError::RiskControl)));
    }

    #[test]
    fn risk_control_does_not_expire_the_session() {
        assert_eq!(platform_error(-401), AuthError::RiskControl);
        assert_eq!(platform_error(-101), AuthError::Expired);
    }

    #[test]
    fn nav_rejects_signed_out_or_missing_account_data() {
        let signed_out: Nav = serde_json::from_str(r#"{"isLogin":false}"#).unwrap();
        assert_eq!(signed_out.into_account(LoginMethod::Cookie), Err(AuthError::Expired));

        let malformed: Nav = serde_json::from_str(r#"{"isLogin":true,"mid":0,"uname":"name"}"#).unwrap();
        assert_eq!(malformed.into_account(LoginMethod::App), Err(AuthError::InvalidResponse));

        let signed_in: Nav =
            serde_json::from_str(r#"{"isLogin":true,"mid":123,"uname":"name"}"#).unwrap();
        let account = signed_in.into_account(LoginMethod::App).unwrap();
        assert_eq!(account.mid.get(), 123);
        assert_eq!(account.name, "name");
        assert_eq!(account.method, LoginMethod::App);
    }
}
