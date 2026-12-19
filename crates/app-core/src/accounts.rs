pub mod auth;

use std::{fmt, num::NonZeroU64};

use crate::RequestError;

use http::HeaderValue;
use serde::{Deserialize, Serialize};

pub use auth::{AuthError, QrChallenge, QrPoll};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LoginMethod {
    #[serde(rename = "qr")]
    App,
    Cookie,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Account {
    pub mid: NonZeroU64,
    pub name: String,
    pub method: LoginMethod,
}

#[derive(Clone)]
pub struct Session {
    account: Account,
    cookies: Cookies,
    access_key: Option<String>,
}

impl Session {
    pub fn new(account: Account, cookies: Cookies, access_key: Option<String>) -> Self {
        Self { account, cookies, access_key }
    }

    pub fn cookies(&self) -> &Cookies {
        &self.cookies
    }

    pub fn account(&self) -> &Account {
        &self.account
    }

    pub fn csrf(&self) -> Option<&str> {
        self.cookies.get("bili_jct")
    }

    pub fn cookie_header(&self, buvid: Option<&Buvid>) -> HeaderValue {
        self.cookies.header(buvid)
    }

    pub fn access_key(&self) -> Option<&str> {
        self.access_key.as_deref()
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Identity {
    #[default]
    Guest,
    Saved(NonZeroU64),
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Purpose {
    Main,
    History,
    Recommendations,
    Playback,
}

impl Purpose {
    pub const ALL: [Self; 4] = [Self::Main, Self::History, Self::Recommendations, Self::Playback];

    pub const fn index(self) -> usize {
        match self {
            Self::Main => 0,
            Self::History => 1,
            Self::Recommendations => 2,
            Self::Playback => 3,
        }
    }

    pub fn read_error(self, details: impl fmt::Display) -> RequestError {
        RequestError::Retryable(format!("无法读取账号用途「{}」。{details}", self.label()))
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Main => "主账号",
            Self::History => "观看记录",
            Self::Recommendations => "推荐与搜索",
            Self::Playback => "视频取流",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Main => "用于个人资料、动态、私信、关注、收藏和视频互动。",
            Self::History => "用于查看、管理和同步 B 站观看记录。游客模式下仅在本机保存观看记录和进度。",
            Self::Recommendations => {
                "用于首页、相关推荐、番剧影视浏览、直播发现和站内搜索。可选择游客模式。"
            }
            Self::Playback => {
                "用于视频和直播取流、视频预览、章节和互动剧情。游客模式下部分画质和会员内容不可用。"
            }
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Buvid(String, Option<GuestSession>);

#[derive(Clone, Debug, Eq, PartialEq)]
struct GuestSession {
    buvid4: String,
    b_nut: Option<u64>,
    updated_at: u64,
}

impl Buvid {
    pub fn parse(value: &str) -> Option<Self> {
        let value = value.trim();
        (!value.is_empty()
            && value.len() <= 128
            && value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')))
        .then(|| Self(value.to_owned(), None))
    }

    pub fn with_guest(mut self, fourth: &str, nut: Option<u64>, updated_at: u64) -> Option<Self> {
        if fourth.is_empty()
            || fourth.len() > 256
            || !fourth
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.+/=".contains(&b))
        {
            return None;
        }
        self.1 = Some(GuestSession { buvid4: fourth.into(), b_nut: nut, updated_at });
        Some(self)
    }

    pub fn stored(&self) -> String {
        match &self.1 {
            None => self.0.clone(),
            Some(session) => format!(
                "{}:{}:{}:{}",
                self.0,
                session.buvid4,
                session.b_nut.unwrap_or_default(),
                session.updated_at
            ),
        }
    }

    pub fn from_stored(value: &str) -> Option<Self> {
        let Some((id, rest)) = value.split_once(':') else {
            return Self::parse(value);
        };
        let (fourth, rest) = rest.split_once(':')?;
        let (nut, time) = rest.split_once(':')?;
        let nut = nut.parse().ok()?;
        Self::parse(id)?.with_guest(fourth, (nut != 0).then_some(nut), time.parse().ok()?)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    #[expect(
        clippy::expect_used,
        reason = "Guest identifiers validate cookie bytes at input"
    )]
    fn guest_cookie_header(&self) -> HeaderValue {
        let mut value = format!("buvid3={}", self.as_str());
        if let Some(session) = &self.1 {
            value.push_str(&format!("; buvid4={}", session.buvid4));
            if let Some(nut) = session.b_nut {
                value.push_str(&format!("; b_nut={nut}"));
            }
        }
        let mut header = HeaderValue::from_str(&value).expect("validated buvid");
        header.set_sensitive(true);
        header
    }
}

#[derive(Clone)]
pub struct Cookies(Vec<(&'static str, String)>);

const MAX_COOKIE_BYTES: usize = 16 * 1024;

impl Cookies {
    pub fn parse(text: &str) -> Option<Self> {
        if text.len() > MAX_COOKIE_BYTES || text.bytes().any(|byte| byte.is_ascii_control()) {
            return None;
        }
        let text = text.trim();
        let text = match text.split_once(':') {
            Some((name, value)) if name.eq_ignore_ascii_case("Cookie") => value,
            _ => text,
        };
        Self::from_pairs(text.split(';'))
    }

    pub fn from_pairs<'a>(pairs: impl IntoIterator<Item = &'a str>) -> Option<Self> {
        let mut cookies = Self(Vec::new());
        for pair in pairs.into_iter().map(str::trim).filter(|pair| !pair.is_empty()) {
            let (name, value) = pair.split_once('=')?;
            let name = match name {
                "SESSDATA" => "SESSDATA",
                "bili_jct" => "bili_jct",
                "DedeUserID" => "DedeUserID",
                "DedeUserID__ckMd5" => "DedeUserID__ckMd5",
                "sid" => "sid",
                "buvid3" => "buvid3",
                "buvid4" => "buvid4",
                "b_nut" => "b_nut",
                _ => continue,
            };
            let value = value
                .strip_prefix('"')
                .and_then(|value| value.strip_suffix('"'))
                .unwrap_or(value);
            if !value
                .bytes()
                .all(|byte| byte.is_ascii_graphic() && !matches!(byte, b'"' | b';' | b'\\'))
            {
                return None;
            }
            if let Some(existing) = cookies.get(name) {
                if existing != value {
                    return None;
                }
            } else if !value.is_empty() {
                cookies.0.push((name, value.to_owned()));
            }
        }
        cookies.get("SESSDATA")?;
        (cookies.encoded(None).len() <= MAX_COOKIE_BYTES).then_some(cookies)
    }

    pub fn get(&self, name: &str) -> Option<&str> {
        self.0
            .iter()
            .find_map(|(key, value)| (*key == name).then_some(value.as_str()))
    }

    pub fn encoded(&self, buvid: Option<&Buvid>) -> String {
        let mut pairs: Vec<_> = self
            .0
            .iter()
            .filter(|(name, _)| buvid.is_none() || *name != "buvid3")
            .map(|(name, value)| format!("{name}={value}"))
            .collect();
        if let Some(buvid) = buvid {
            pairs.push(format!("buvid3={}", buvid.as_str()));
        }
        pairs.join("; ")
    }

    pub fn header(&self, buvid: Option<&Buvid>) -> HeaderValue {
        #[expect(
            clippy::expect_used,
            reason = "Cookies and Buvid validate all bytes used in the header"
        )]
        let mut header = HeaderValue::from_str(&self.encoded(buvid)).expect("validated Cookie");
        header.set_sensitive(true);
        header
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn purpose_indices_match_order() {
        for (position, purpose) in Purpose::ALL.into_iter().enumerate() {
            assert_eq!(purpose.index(), position);
        }
    }

    #[test]
    fn cookie_import_accepts_only_bilibili_credentials_without_header_injection() {
        for invalid in [
            "SESSDATA=",
            "bili_jct=csrf",
            "SESSDATA=a; SESSDATA=b",
            "SESSDATA=one\r\nHost: other.example",
            "SESSDATA=\"unclosed",
        ] {
            assert!(Cookies::parse(invalid).is_none());
        }

        let cookies =
            Cookies::parse("Cookie: SESSDATA=one%2Ctwo; bili_jct=csrf; ignored=secret; buvid3=old")
                .unwrap();
        let buvid = Buvid::parse("device-3").unwrap();
        let value = cookies.header(Some(&buvid));
        assert!(value.is_sensitive());
        assert_eq!(value, "SESSDATA=one%2Ctwo; bili_jct=csrf; buvid3=device-3");
    }

    #[test]
    fn accepted_cookies_fit_after_persistence() {
        let tail = ";bili_jct=csrf";
        let prefix = "SESSDATA=";
        let value = "a".repeat(MAX_COOKIE_BYTES - prefix.len() - tail.len());
        let oversized = format!("{prefix}{value}{tail}");
        assert!(Cookies::parse(&oversized).is_none());
        assert!(Cookies::from_pairs(oversized.split(';')).is_none());

        let accepted = format!("{prefix}{}{tail}", &value[1..]);
        let stored = Cookies::parse(&accepted).unwrap().encoded(None);
        assert_eq!(stored.len(), MAX_COOKIE_BYTES);
        assert!(Cookies::parse(&stored).is_some());
    }
}

pub trait AccountReader {
    fn selected(&self, purpose: Purpose) -> Result<Identity, String>;
    fn session(&self, mid: NonZeroU64) -> Result<Option<Session>, String>;
    fn buvid(&self, identity: Identity) -> Result<Option<Buvid>, String>;
}

#[derive(Clone, Copy)]
pub struct LoginTarget {
    pub purpose: Purpose,
    pub identity: Identity,
}

impl LoginTarget {
    pub fn for_account(purpose: Purpose, uid: Option<NonZeroU64>) -> Self {
        Self {
            purpose,
            identity: uid.map_or(Identity::Guest, Identity::Saved),
        }
    }

    pub fn selected(api: &crate::Application, purpose: Purpose) -> Result<Self, String> {
        Ok(Self {
            purpose,
            identity: api.accounts()?.selected(purpose)?,
        })
    }
}

#[derive(Clone, Copy)]
pub enum LoginRequest {
    Add,
    Refresh(NonZeroU64),
    ForPurpose(LoginTarget),
}

#[derive(Clone, Copy)]
pub enum LoginAssignment {
    Preserve,
    All,
    GuestPurpose(Purpose),
}

impl LoginAssignment {
    pub fn binds_guest_history(self) -> bool {
        matches!(self, Self::All | Self::GuestPurpose(Purpose::History))
    }
}

#[derive(Debug)]
pub struct LoginOutcome {
    pub bound_guest_history: bool,
}

impl LoginRequest {
    pub fn validate_session(
        self,
        accounts: &dyn AccountReader,
        session: &Session,
    ) -> Result<(), String> {
        let uid = match self {
            Self::Refresh(uid)
            | Self::ForPurpose(LoginTarget { identity: Identity::Saved(uid), .. }) => uid,
            _ => return Ok(()),
        };
        if uid != session.account().mid {
            return Err(format!("请登录原账号 UID {uid}。"));
        }
        if matches!(self, Self::Refresh(_)) && accounts.session(uid)?.is_none() {
            return Err("此账号已移除，请使用「添加账号」重新登录。".into());
        }
        Ok(())
    }

    pub fn assignment(
        self,
        accounts: &dyn AccountReader,
        is_first_account: impl FnOnce() -> Result<bool, String>,
    ) -> Result<LoginAssignment, String> {
        let guest_purpose = match self {
            Self::Refresh(_) => return Ok(LoginAssignment::Preserve),
            Self::Add => None,
            Self::ForPurpose(target) => {
                if accounts.selected(target.purpose)? != target.identity {
                    return Err("账号用途已切换，请返回原页面重试。".into());
                }
                if target.identity != Identity::Guest {
                    return Ok(LoginAssignment::Preserve);
                }
                Some(target.purpose)
            }
        };
        Ok(if is_first_account()? {
            LoginAssignment::All
        } else {
            guest_purpose.map_or(LoginAssignment::Preserve, LoginAssignment::GuestPurpose)
        })
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct PlaybackAccount {
    pub authenticated: bool,
    pub uid: Option<NonZeroU64>,
    pub cookie: Option<HeaderValue>,
}

impl PlaybackAccount {
    pub fn from_session(session: Option<Session>, buvid: Option<Buvid>) -> Self {
        Self {
            authenticated: session.is_some(),
            uid: session.as_ref().map(|session| session.account().mid),
            cookie: account_cookie(session.as_ref(), buvid.as_ref()),
        }
    }
}

pub trait Accounts: AccountReader {
    fn accounts(&self) -> Result<Vec<Account>, String>;
    fn assign(&self, purposes: &[Purpose], identity: Identity) -> Result<(), String>;
    fn preview_login(&self, request: LoginRequest) -> Result<LoginAssignment, String>;
    fn login(&self, request: LoginRequest, session: &Session) -> Result<LoginOutcome, String>;
    fn forget(&self, mid: NonZeroU64) -> Result<bool, String>;
    fn forget_session(&self, session: &Session) -> Result<bool, String>;
    fn initialize_guest(&self, previous: Option<&Buvid>, next: &Buvid) -> Result<bool, String>;
    fn set_buvid(&self, identity: Identity, value: Option<&Buvid>) -> Result<(), String>;

    fn select_identity(
        &self,
        purpose: Option<Purpose>,
        identity: Identity,
    ) -> Result<Vec<Purpose>, String> {
        let mut changed = Vec::new();
        let previous_main = if purpose == Some(Purpose::Main) {
            Some(self.selected(Purpose::Main)?)
        } else {
            None
        };
        for item in Purpose::ALL {
            let current = self.selected(item)?;
            let follows_main = previous_main == Some(current);
            if (purpose.is_none_or(|purpose| purpose == item) || follows_main) && current != identity {
                changed.push(item);
            }
        }
        if !changed.is_empty() {
            self.assign(&changed, identity)?;
        }
        Ok(changed)
    }
}

#[derive(Clone, Copy)]
pub enum AccountScope {
    SavedOnly,
    IncludeGuest,
}

pub struct AccountSelection {
    pub identity: Identity,
    pub session: Option<Session>,
    pub buvid: Option<Buvid>,
}

impl AccountSelection {
    pub fn read(
        accounts: &dyn AccountReader,
        purpose: Purpose,
        scope: AccountScope,
    ) -> Result<Self, String> {
        Self::read_identity(accounts, accounts.selected(purpose)?, scope)
    }

    pub(crate) fn read_identity(
        accounts: &dyn AccountReader,
        identity: Identity,
        scope: AccountScope,
    ) -> Result<Self, String> {
        let (session, buvid) = match identity {
            Identity::Guest if matches!(scope, AccountScope::SavedOnly) => (None, None),
            Identity::Guest => (None, accounts.buvid(identity)?),
            Identity::Saved(uid) => {
                let session = accounts.session(uid)?;
                let buvid = if session.is_some() {
                    accounts.buvid(identity)?
                } else {
                    None
                };
                (session, buvid)
            }
        };
        Ok(Self { identity, session, buvid })
    }

    pub fn require_saved(self, missing: &str) -> Result<(Option<Session>, Option<Buvid>), String> {
        match self {
            Self { identity: Identity::Saved(_), session: None, .. } => Err(missing.into()),
            Self { session, buvid, .. } => Ok((session, buvid)),
        }
    }
}

#[derive(Default)]
pub struct GuestBootstrap(std::sync::Mutex<Option<std::time::Instant>>);

impl GuestBootstrap {
    pub fn cookie(
        &self,
        repositories: &dyn crate::Repositories,
        fetch: impl FnOnce(Option<Buvid>) -> Result<Buvid, AuthError>,
    ) -> Result<Option<HeaderValue>, String> {
        let mut failure = self.0.lock().map_err(|_| "游客会话不可用")?;
        let store = repositories.accounts()?;
        let current = store.buvid(Identity::Guest)?;
        if current.as_ref().is_some_and(|id| id.1.is_some())
            || failure.is_some_and(|t| t.elapsed() < std::time::Duration::from_mins(5))
        {
            return Ok(account_cookie(None, current.as_ref()));
        }
        *failure = Some(std::time::Instant::now());
        let next = fetch(current.clone()).map_err(|e| e.to_string())?;
        let saved = store.initialize_guest(current.as_ref(), &next)?;
        *failure = None;
        if saved {
            Ok(account_cookie(None, Some(&next)))
        } else {
            Ok(account_cookie(None, store.buvid(Identity::Guest)?.as_ref()))
        }
    }
}

pub fn account_cookie(session: Option<&Session>, buvid: Option<&Buvid>) -> Option<HeaderValue> {
    session
        .map(|session| session.cookie_header(buvid))
        .or_else(|| buvid.map(Buvid::guest_cookie_header))
}

impl crate::Application {
    pub fn logout(&self, session: &Session, buvid: Option<&Buvid>) -> Result<bool, String> {
        let store = self.accounts()?;
        match self.remote.logout_session(session, buvid) {
            Ok(()) | Err(AuthError::Expired) => {
                let removed = store.forget_session(session)?;
                if removed {
                    self.snapshots().remove_account(session.account().mid);
                }
                Ok(removed)
            }
            Err(error) => Err(error.to_string()),
        }
    }

    pub fn forget_account(&self, uid: NonZeroU64) -> Result<(), String> {
        self.accounts()?.forget(uid)?;
        self.snapshots().remove_account(uid);
        Ok(())
    }

    pub fn read_account(
        &self,
        purpose: Purpose,
        scope: AccountScope,
    ) -> Result<AccountSelection, String> {
        AccountSelection::read(self.accounts()?.as_ref(), purpose, scope)
    }

    pub fn selected_session(
        &self,
        purpose: Purpose,
    ) -> Result<(Option<Session>, Option<Buvid>), RequestError> {
        self.read_account(purpose, AccountScope::IncludeGuest)
            .and_then(|selection| selection.require_saved("账号已从本机移除。"))
            .map_err(|details| purpose.read_error(details))
    }

    pub fn playback_account(&self) -> Result<PlaybackAccount, RequestError> {
        self.playback_account_for(Purpose::Playback)
    }

    pub fn playback_account_for(&self, purpose: Purpose) -> Result<PlaybackAccount, RequestError> {
        let (session, buvid) = self.selected_session(purpose)?;
        Ok(PlaybackAccount::from_session(session, buvid))
    }
}
