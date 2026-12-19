use http::HeaderValue;
pub(super) use app_core::video::{Staff, VideoAccount, VideoStats, VideoTarget};
mod insights;

use std::num::NonZeroU64;

use app_core::{
    favorites::{Favorites, Folder, ResourceId},
    feed::FeedActions,
    video::{CoinAmount, Relation, Tag, TripleOutcome, VideoActions, Vote, VoteAction},
};
use http::header;
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::value::RawValue;

use super::{
    API, Api, Envelope, Flag, RequestError, SITE, http_error,
    links::{Bvid, VideoId},
};

#[derive(Deserialize)]
pub(super) struct WireVideoStats {
    #[serde(rename = "view", default, deserialize_with = "count")]
    views: Option<u64>,
    #[serde(default, deserialize_with = "count")]
    danmaku: Option<u64>,
    #[serde(rename = "reply", default, deserialize_with = "count")]
    replies: Option<u64>,
    #[serde(rename = "favorite", default, deserialize_with = "count")]
    favorites: Option<u64>,
    #[serde(rename = "coin", default, deserialize_with = "count")]
    coins: Option<u64>,
    #[serde(rename = "share", default, deserialize_with = "count")]
    shares: Option<u64>,
    #[serde(rename = "like", default, deserialize_with = "count")]
    likes: Option<u64>,
}

impl From<WireVideoStats> for VideoStats {
    fn from(stats: WireVideoStats) -> Self {
        Self {
            views: stats.views,
            danmaku: stats.danmaku,
            replies: stats.replies,
            favorites: stats.favorites,
            coins: stats.coins,
            shares: stats.shares,
            likes: stats.likes,
        }
    }
}

fn count<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Option<u64>, D::Error> {
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(value.as_u64().or_else(|| value.as_str()?.parse().ok()))
}

#[derive(Deserialize)]
pub(super) struct WireStaff {
    #[serde(default, deserialize_with = "member_mid")]
    mid: Option<NonZeroU64>,
    #[serde(default, deserialize_with = "optional_default")]
    name: String,
    #[serde(rename = "title", default, deserialize_with = "optional_default")]
    role: String,
}

impl From<WireStaff> for Staff {
    fn from(staff: WireStaff) -> Self {
        Self { mid: staff.mid, name: staff.name, role: staff.role }
    }
}

fn member_mid<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<NonZeroU64>, D::Error> {
    Ok(count(deserializer)?.and_then(NonZeroU64::new))
}

fn optional_default<'de, D: serde::Deserializer<'de>, T: Deserialize<'de> + Default>(
    deserializer: D,
) -> Result<T, D::Error> {
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

#[derive(Deserialize)]
struct TagEntry {
    tag_id: Option<u64>,
    tag_name: Option<String>,
}

#[derive(Deserialize)]
struct RelationData {
    like: Option<Flag>,
    dislike: Option<Flag>,
    favorite: Option<Flag>,
    season_fav: Option<Flag>,
    coin: Option<u8>,
}

#[derive(Deserialize)]
struct WireTripleOutcome {
    like: bool,
    coin: bool,
    fav: bool,
    multiply: Option<u8>,
}

impl From<WireTripleOutcome> for TripleOutcome {
    fn from(outcome: WireTripleOutcome) -> Self {
        Self {
            liked: outcome.like,
            coined: outcome.coin,
            favorited: outcome.fav,
            coins_added: outcome.multiply,
        }
    }
}

#[derive(Deserialize)]
struct VideoRejection {
    ga_data: Option<VerificationDecision>,
}

#[derive(Deserialize)]
struct VerificationDecision {
    #[serde(default)]
    decisions: Vec<String>,
}

#[derive(Debug, PartialEq, Eq)]
enum VerificationSignal {
    CaptchaLevel2,
    OtherDecision,
    Absent,
    Malformed,
}

impl VerificationSignal {
    fn from_data(data: Option<&RawValue>) -> Self {
        let Some(data) = data else {
            return Self::Absent;
        };
        match serde_json::from_str::<VideoRejection>(data.get()) {
            Ok(rejection) => match rejection.ga_data {
                Some(decision)
                    if decision.decisions.iter().any(|item| item == "verify_captcha_level2") =>
                {
                    Self::CaptchaLevel2
                }
                Some(decision) if !decision.decisions.is_empty() => Self::OtherDecision,
                _ => Self::Absent,
            },
            Err(_) => Self::Malformed,
        }
    }
}

const VIDEO_ACTION_QUERY: [(&str, &str); 2] = [
    (
        "x-bili-locale-json",
        r#"{"c_locale":{"language":"zh","script":"Hans"},"always_translate":false}"#,
    ),
    (
        "x-bili-device-req-json",
        r#"{"platform":"web","device":"pc","spmid":"333.788","mobi_app":"web_cn"}"#,
    ),
];

enum VideoAction {
    Like(bool),
    Coin { amount: CoinAmount, also_like: bool },
    Triple,
}

impl VideoAction {
    fn endpoint(&self) -> &'static str {
        match self {
            Self::Like(_) => "/x/web-interface/archive/like",
            Self::Coin { .. } => "/x/web-interface/coin/add",
            Self::Triple => "/x/web-interface/archive/like/triple",
        }
    }

    fn form<'a>(&self, aid: &'a str) -> Vec<(&'static str, &'a str)> {
        let mut fields = Vec::with_capacity(11);
        fields.push(("aid", aid));
        match self {
            Self::Like(like) => fields.push(("like", if *like { "1" } else { "2" })),
            Self::Coin { amount, also_like } => fields.extend([
                (
                    "multiply",
                    match amount {
                        CoinAmount::One => "1",
                        CoinAmount::Two => "2",
                    },
                ),
                ("select_like", if *also_like { "1" } else { "0" }),
                ("cross_domain", "true"),
            ]),
            Self::Triple => {}
        }
        fields.extend([
            ("from_spmid", ""),
            ("spmid", "333.788.0.0"),
            ("statistics", r#"{"appId":100,"platform":5}"#),
            ("eab_x", "2"),
            ("ramval", "0"),
            ("source", "web_normal"),
            ("ga", "1"),
        ]);
        fields
    }
}

impl Api {
    fn post_video<T: DeserializeOwned>(
        &self,
        action: VideoAction,
        target: &VideoTarget,
        account: &VideoAccount<'_>,
    ) -> Result<Envelope<T>, RequestError> {
        let endpoint = action.endpoint();
        let aid = target.aid.to_string();
        let fields = action.form(&aid).into_iter().chain([("csrf", account.csrf()?)]);
        let response = self
            .transport
            .post(format!("{API}{endpoint}"))
            .query_pairs(VIDEO_ACTION_QUERY)
            .header(header::COOKIE, account.cookie)
            .header(header::ORIGIN, "https://www.bilibili.com")
            .header(header::REFERER, format!("{SITE}video/{}/", target.bvid))
            .header(header::ACCEPT, "application/json")
            .send_form(fields)
            .map_err(|error| {
                eprintln!("视频互动请求失败（{endpoint}）：{error}");
                http_error(error)
            })?;
        let envelope = Envelope::read_raw(response)?;
        if envelope.code == -401 {
            let signal = VerificationSignal::from_data(envelope.data.as_deref());
            eprintln!(
                "视频互动请求被拒绝（{endpoint}，错误码 {}，验证标记 {signal:?}）。",
                envelope.code
            );
        } else if envelope.code != 0 {
            eprintln!("视频互动请求被拒绝（{endpoint}，错误码 {}）。", envelope.code);
        }
        Envelope::decode(envelope)
    }
}

impl VideoActions for Api {
    fn video_tags(&self, bvid: &Bvid, cookie: Option<&HeaderValue>) -> Result<Vec<Tag>, RequestError> {
        let tags = self
            .get_envelope::<Vec<TagEntry>>(
                "/x/web-interface/view/detail/tag",
                &format!("{SITE}video/{bvid}/"),
                [("bvid", bvid.as_str())],
                cookie,
            )?
            .checked()?
            .unwrap_or_default();
        Ok(tags
            .into_iter()
            .filter_map(|tag| {
                Some(Tag {
                    id: NonZeroU64::new(tag.tag_id?)?,
                    name: tag.tag_name.filter(|name| !name.trim().is_empty())?,
                })
            })
            .collect())
    }

    fn video_online_total(
        &self,
        bvid: &Bvid,
        cid: NonZeroU64,
        cookie: Option<&HeaderValue>,
    ) -> Result<String, RequestError> {
        #[derive(Deserialize)]
        struct OnlineTotal {
            total: String,
        }

        let data: OnlineTotal = self.get(
            "/x/player/online/total",
            &format!("{SITE}video/{bvid}/"),
            &[("bvid", bvid.as_str()), ("cid", &cid.to_string())],
            cookie,
        )?;
        if data.total.trim().is_empty() {
            return Err(RequestError::InvalidResponse("哔哩哔哩返回的同时在看人数为空。".into()));
        }
        Ok(data.total)
    }

    fn video_relation(
        &self,
        target: &VideoTarget,
        account: &VideoAccount<'_>,
    ) -> Result<Relation, RequestError> {
        let data: RelationData = self
            .get_envelope(
                "/x/web-interface/archive/relation",
                &format!("{SITE}video/{}/", target.bvid),
                [("aid", target.aid.to_string()), ("bvid", target.bvid.to_string())],
                Some(account.cookie),
            )?
            .into_data()?;
        let vote = if data.dislike.is_some_and(Flag::enabled) {
            Vote::Dislike
        } else if data.like.is_some_and(Flag::enabled) {
            Vote::Like
        } else {
            Vote::None
        };
        Ok(Relation {
            vote,
            coins: data.coin.unwrap_or_default(),
            favorited: data.favorite.is_some_and(Flag::enabled),
            season_favored: data.season_fav.map(Flag::enabled),
        })
    }

    fn set_video_vote(
        &self,
        target: &VideoTarget,
        account: &VideoAccount<'_>,
        action: VoteAction,
    ) -> Result<(), RequestError> {
        match action {
            VoteAction::Like | VoteAction::Unlike => {
                self.post_video::<serde::de::IgnoredAny>(
                    VideoAction::Like(matches!(action, VoteAction::Like)),
                    target,
                    account,
                )?
                .checked()?;
            }
            VoteAction::Dislike | VoteAction::Undislike => {
                let access_key = account.access_key.ok_or_else(|| {
                    RequestError::Unavailable("点踩需要 App 登录凭据，请使用 App 扫码登录。".into())
                })?;
                self.web_dislike(access_key, target.aid, matches!(action, VoteAction::Undislike))?;
            }
        }
        Ok(())
    }

    fn coin_video(
        &self,
        target: &VideoTarget,
        account: &VideoAccount<'_>,
        amount: CoinAmount,
        also_like: bool,
    ) -> Result<Option<bool>, RequestError> {
        #[derive(Deserialize)]
        struct CoinReceipt {
            like: Option<bool>,
        }

        let response =
            self.post_video::<Box<RawValue>>(VideoAction::Coin { amount, also_like }, target, account)?;
        match response.code {
            -104 => Err(RequestError::Unavailable("硬币余额不足。".into())),
            34005 => Err(RequestError::Unavailable("已达此视频的投币上限。".into())),
            _ => Ok(response
                .checked()?
                .and_then(|receipt| serde_json::from_str::<CoinReceipt>(receipt.get()).ok()?.like)),
        }
    }

    fn triple_video(
        &self,
        target: &VideoTarget,
        account: &VideoAccount<'_>,
    ) -> Result<TripleOutcome, RequestError> {
        let response = self.post_video::<WireTripleOutcome>(VideoAction::Triple, target, account)?;
        if response.code == -104 {
            return Err(RequestError::Unavailable("硬币余额不足。".into()));
        }
        response.into_data().map(Into::into)
    }

    fn video_folders(
        &self,
        target: &VideoTarget,
        account: &VideoAccount<'_>,
    ) -> Result<Vec<Folder>, RequestError> {
        self.folders_for_video(account.mid, account.cookie, Some(target.aid))
    }

    fn set_video_folders(
        &self,
        target: &VideoTarget,
        account: &VideoAccount<'_>,
        add: &[NonZeroU64],
        remove: &[NonZeroU64],
    ) -> Result<(), RequestError> {
        self.set_favorite_resources(account, &[ResourceId::video(target.aid)], add, remove)
    }

    fn watch_video_later(
        &self,
        target: &VideoTarget,
        account: &VideoAccount<'_>,
    ) -> Result<(), RequestError> {
        self.watch_later(account.cookie, account.csrf()?, &VideoId::Av(target.aid))
    }
}

#[cfg(test)]
mod tests {
    use super::{Envelope, VerificationSignal};
    use serde_json::value::RawValue;

    #[test]
    fn video_actions_share_context_but_keep_distinct_operations() {
        use super::{CoinAmount, VideoAction};
        for (action, like, coin) in [
            (VideoAction::Like(true), Some("1"), None),
            (VideoAction::Like(false), Some("2"), None),
            (
                VideoAction::Coin { amount: CoinAmount::One, also_like: false },
                None,
                Some(("1", "0")),
            ),
            (
                VideoAction::Coin { amount: CoinAmount::Two, also_like: true },
                None,
                Some(("2", "1")),
            ),
            (VideoAction::Triple, None, None),
        ] {
            let fields = action.form("116223");
            let form: std::collections::HashMap<_, _> = fields.iter().copied().collect();
            assert_eq!(form.len(), fields.len());
            assert_eq!(form["aid"], "116223");
            assert_eq!(form.get("like").copied(), like);
            assert_eq!(form.get("multiply").copied(), coin.map(|c| c.0));
            assert_eq!(form.get("select_like").copied(), coin.map(|c| c.1));
            assert_eq!(form.get("cross_domain").copied(), coin.map(|_| "true"));
            assert_eq!(form["source"], "web_normal");
            for key in ["from_spmid", "spmid", "statistics", "eab_x", "ramval", "ga"] {
                assert!(form.contains_key(key), "missing {key}");
            }
        }
    }

    #[test]
    fn projects_only_verification_from_video_rejections() {
        for (payload, expected) in [
            (
                r#"{"code":-401,"data":{"ga_data":{"decisions":["verify_captcha_level2"],"v_voucher":"private"}}}"#,
                VerificationSignal::CaptchaLevel2,
            ),
            (
                r#"{"code":-401,"data":{"ga_data":{"decisions":["private"]}}}"#,
                VerificationSignal::OtherDecision,
            ),
            (
                r#"{"code":-401,"data":{"ga_data":{"decisions":5}}}"#,
                VerificationSignal::Malformed,
            ),
            (r#"{"code":-401,"data":null}"#, VerificationSignal::Absent),
        ] {
            let wire: Envelope<Box<RawValue>> = serde_json::from_str(payload).unwrap();
            assert_eq!(VerificationSignal::from_data(wire.data.as_deref()), expected);
        }
    }
}
