use std::num::NonZeroU64;

use chrono::NaiveDate;
use serde_json::Value;
use url::Url;

use super::{
    AppFeedback, Bvid, Card, CardTarget, FeedbackKind, FeedbackReason, RequestError, SITE, VideoId,
    WeeklyIssue, WeeklyIssueDates, missing_data,
};
use crate::bilibili::{
    comments,
    links::{is_main_host, number},
    original_image_url,
};

pub(super) fn array(value: &Value) -> Result<&[Value], RequestError> {
    value.as_array().map(Vec::as_slice).ok_or_else(missing_data)
}

pub(super) fn weekly_issue(row: &Value) -> Option<WeeklyIssue> {
    let number = id(&row["number"])?.get().try_into().ok()?;
    let name = text(&row["name"])?;
    Some(WeeklyIssue {
        number,
        name: name.into(),
        subject: text(&row["subject"]).unwrap_or_default().into(),
        dates: weekly_issue_dates(name, number),
    })
}

fn weekly_issue_dates(name: &str, number: u32) -> Option<WeeklyIssueDates> {
    let (year, rest) = name.split_once('第')?;
    let (issue, dates) = rest.split_once('期')?;
    if year.len() != 4 || issue.parse::<u32>().ok()? != number {
        return None;
    }
    let year = year.parse::<i32>().ok().filter(|year| *year > 0)?;
    let (start, end) = dates.split_once('-')?;
    let (start_month, start_day) = month_day(start)?;
    let (end_month, end_day) = month_day(end)?;
    let end_year = year + i32::from((start_month, end_month) == (12, 1));
    let start = NaiveDate::from_ymd_opt(year, start_month, start_day)?;
    let end = NaiveDate::from_ymd_opt(end_year, end_month, end_day)?;
    (start <= end).then_some(WeeklyIssueDates { start, end })
}

fn month_day(date: &str) -> Option<(u32, u32)> {
    let (month, day) = date.trim().split_once('.')?;
    Some((month.parse().ok()?, day.parse().ok()?))
}

pub(super) fn app_cursor(rows: &[Value]) -> Option<u32> {
    rows.iter().rev().find_map(|row| {
        let value = uint(&row["idx"])?;
        u32::try_from(value).ok().filter(|index| *index > 0)
    })
}

pub(super) fn video_card(row: &Value) -> Option<Card> {
    if !row.is_object() || !row["ad_info"].is_null() || !row["business_info"].is_null() {
        return None;
    }
    let ogv = &row["ogv_info"];
    let uri = text(&row["uri"]).or_else(|| text(&row["redirect_url"]));
    let aid = id(&row["aid"]).or_else(|| id(&row["id"]));
    let bvid = text(&row["bvid"]).and_then(Bvid::parse);
    let target = match text(&row["goto"]) {
        Some("bangumi" | "ogv" | "pgc") => {
            season_target(uri, id(&ogv["episode_id"]), id(&ogv["season_id"]))?
        }
        Some("picture" | "dynamic") => CardTarget::Dynamic(dynamic_url(uri?)?),
        Some("av") | None => match uri.and_then(page_target) {
            Some(target) => target,
            None => CardTarget::Video(video_id(bvid, aid)?),
        },
        _ => return None,
    };
    let owner = &row["owner"];
    let stat = &row["stat"];
    let reason = text(&row["rcmd_reason"]["content"])
        .or_else(|| text(&row["rcmd_reason"]))
        .or_else(|| text(&row["achievement"]));
    let (reason, followed) = reason_and_following(reason, flag(&row["is_followed"]));
    let badge = text(&row["pgc_label"])
        .or_else(|| text(&row["badge"]))
        .or_else(|| text(&ogv["badge_info"]["text"]));
    let badge = target_badge(&target, badge);
    Some(Card {
        target,
        title: text(&row["title"])?.into(),
        cover: text(&row["pic"]).and_then(original_image_url).map(Into::into),
        owner: text(&owner["name"]).unwrap_or_default().into(),
        owner_id: id(&owner["mid"]),
        aid,
        cid: id(&row["cid"]),
        duration: uint(&row["duration"]),
        views: uint(&stat["view"]),
        danmaku: uint(&stat["danmaku"]),
        likes: uint(&stat["like"]),
        published: row["pubdate"].as_i64().filter(|date| *date > 0),
        category: text(&row["tname"]).map(str::to_owned),
        reason,
        badge,
        followed,
        app_feedback: None,
    })
}

pub(super) fn app_card(row: &Value) -> Option<Card> {
    let goto = text(&row["card_goto"])?;
    if !row["ad_info"].is_null() {
        return None;
    }
    let param = id(&row["param"]);
    let player = &row["player_args"];
    let args = &row["args"];
    let uri = text(&row["uri"]);
    let aid = id(&player["aid"]).or_else(|| id(&args["aid"]));
    let (target, aid) = match goto {
        "av" if row["can_play"].is_null() || flag(&row["can_play"]) => {
            let aid = aid.or(param);
            let bvid = text(&row["bvid"]).and_then(Bvid::parse);
            (CardTarget::Video(video_id(bvid, aid)?), aid)
        }
        "bangumi" => (season_target(uri, param, None)?, aid),
        "picture" | "dynamic" => (CardTarget::Dynamic(dynamic_url(uri?)?), None),
        _ => return None,
    };
    let reason = text(&row["rcmd_reason"]).filter(|reason| *reason != "竖屏");
    let (reason, followed) = reason_and_following(reason, flag(&row["is_followed"]));
    let owner = text(&args["up_name"])
        .or_else(|| text(&row["desc_button"]["text"]))
        .unwrap_or_default();
    let badge = match &target {
        CardTarget::Season(_) => text(&row["cover_right_text"]),
        _ => None,
    };
    let badge = target_badge(&target, badge);
    Some(Card {
        target,
        title: text(&row["title"])?.into(),
        cover: text(&row["cover"]).and_then(original_image_url).map(Into::into),
        owner: owner.into(),
        owner_id: id(&args["up_id"]),
        aid,
        cid: id(&player["cid"]),
        duration: uint(&player["duration"]),
        views: text(&row["cover_left_text_1"]).and_then(display_count),
        danmaku: text(&row["cover_left_text_2"]).and_then(display_count),
        likes: None,
        published: row["pubdate"].as_i64().filter(|date| *date > 0),
        category: text(&args["tname"]).map(str::to_owned),
        reason,
        badge,
        followed,
        app_feedback: param.and_then(|id| feedback(row, goto, id)),
    })
}

pub(super) fn season_card(row: &Value) -> Option<Card> {
    let target = season_target(text(&row["url"]), None, id(&row["season_id"]))?;
    let stat = &row["stat"];
    let badge = text(&row["badge"]).or_else(|| text(&row["badge_info"]["text"]));
    let badge = target_badge(&target, badge);
    Some(Card {
        target,
        title: text(&row["title"])?.into(),
        cover: text(&row["ss_horizontal_cover"])
            .or_else(|| text(&row["cover"]))
            .and_then(original_image_url)
            .map(Into::into),
        owner: String::new(),
        owner_id: None,
        aid: None,
        cid: None,
        duration: None,
        views: uint(&stat["view"]),
        danmaku: uint(&stat["danmaku"]),
        likes: None,
        published: None,
        category: None,
        reason: text(&row["new_ep"]["index_show"]).map(str::to_owned),
        badge,
        followed: false,
        app_feedback: None,
    })
}

fn feedback(row: &Value, goto: &str, id: NonZeroU64) -> Option<AppFeedback> {
    let mut reasons = Vec::new();
    for menu in row["three_point_v2"].as_array()? {
        let kind = match menu["type"].as_str() {
            Some("dislike") => FeedbackKind::Dislike,
            Some("feedback") => FeedbackKind::Report,
            _ => continue,
        };
        if let Some(items) = menu["reasons"].as_array() {
            reasons.extend(items.iter().filter_map(|reason| {
                Some(FeedbackReason {
                    label: text(&reason["name"])?.into(),
                    kind,
                    id: self::id(&reason["id"])?,
                    extend: text(&reason["extend"]).map(str::to_owned),
                })
            }));
        }
    }
    (!reasons.is_empty()).then(|| AppFeedback { goto: goto.into(), id, reasons })
}

fn video_id(bvid: Option<Bvid>, aid: Option<NonZeroU64>) -> Option<VideoId> {
    bvid.or_else(|| aid.and_then(Bvid::from_aid))
        .map(VideoId::Bv)
        .or_else(|| aid.map(VideoId::Av))
}

fn reason_and_following(reason: Option<&str>, followed: bool) -> (Option<String>, bool) {
    match reason {
        Some("已关注" | "新关注") => (None, true),
        _ => (reason.map(str::to_owned), followed),
    }
}

fn target_badge(target: &CardTarget, badge: Option<&str>) -> Option<String> {
    badge
        .or(match target {
            CardTarget::Video(_) => None,
            CardTarget::Season(_) => Some("番剧"),
            CardTarget::Dynamic(_) => Some("动态"),
        })
        .map(str::to_owned)
}

fn season_target(
    uri: Option<&str>,
    episode: Option<NonZeroU64>,
    season: Option<NonZeroU64>,
) -> Option<CardTarget> {
    if let Some(target @ CardTarget::Season(_)) = uri.and_then(page_target) {
        return Some(target);
    }
    episode
        .map(|id| ("ep", id))
        .or_else(|| season.map(|id| ("ss", id)))
        .and_then(|(kind, id)| {
            Url::parse(&format!("{SITE}bangumi/play/{kind}{id}"))
                .ok()
                .map(CardTarget::Season)
        })
}

fn dynamic_url(uri: &str) -> Option<Url> {
    match page_target(uri)? {
        CardTarget::Dynamic(url) => Some(url),
        _ => None,
    }
}

fn page_target(uri: &str) -> Option<CardTarget> {
    let url = if uri.starts_with("//") {
        Url::parse(&format!("https:{uri}")).ok()?
    } else {
        Url::parse(uri).ok()?
    };
    if !url.username().is_empty() || url.password().is_some() || url.port().is_some() {
        return None;
    }
    let host = url.host_str()?;
    let path = url.path().trim_matches('/');
    use comments::Source as Content;
    let source = match url.scheme() {
        "https" | "http" if is_main_host(host) || host == "t.bilibili.com" => Content::from_url(&url),
        "bilibili" => match (host, path.rsplit_once('/')) {
            ("bangumi" | "pgc", Some(("season", value))) => number(value).map(Content::Season),
            ("pgc", Some(("season/ep", value))) => number(value).map(Content::Episode),
            ("following" | "dynamic" | "opus", Some(("detail", value))) => {
                number(value).map(Content::Dynamic)
            }
            ("opus" | "dynamic", None) => number(path).map(Content::Dynamic),
            _ => None,
        },
        _ => None,
    }?;
    let (path, is_dynamic) = match source {
        Content::Episode(id) => (format!("bangumi/play/ep{id}"), false),
        Content::Season(id) => (format!("bangumi/play/ss{id}"), false),
        Content::Media(id) => (format!("bangumi/media/md{id}"), false),
        Content::Dynamic(id) => (format!("opus/{id}"), true),
        _ => return None,
    };
    let url = Url::parse(&format!("{SITE}{path}")).ok()?;
    Some(if is_dynamic {
        CardTarget::Dynamic(url)
    } else {
        CardTarget::Season(url)
    })
}

pub(super) fn text(value: &Value) -> Option<&str> {
    value.as_str().map(str::trim).filter(|text| !text.is_empty())
}

pub(super) fn uint(value: &Value) -> Option<u64> {
    value.as_u64().or_else(|| text(value)?.parse().ok())
}

pub(super) fn id(value: &Value) -> Option<NonZeroU64> {
    NonZeroU64::new(uint(value)?)
}

fn flag(value: &Value) -> bool {
    value.as_bool().unwrap_or_else(|| uint(value) == Some(1))
}

fn display_count(value: &str) -> Option<u64> {
    let start = value.find(|ch: char| ch.is_ascii_digit())?;
    let number = &value[start..];
    let end = number
        .find(|ch: char| !ch.is_ascii_digit() && ch != '.')
        .unwrap_or(number.len());
    let suffix = &number[end..];
    let multiplier = if suffix.starts_with('亿') {
        100_000_000.
    } else if suffix.starts_with('万') {
        10_000.
    } else if suffix.starts_with('千') {
        1000.
    } else {
        1.
    };
    let count = number[..end].parse::<f64>().ok()? * multiplier;
    (count.is_finite() && count < u64::MAX as f64).then_some(count.round() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn app_video_cards_keep_positive_publication_dates() {
        let mut row = json!({"card_goto": "av", "param": "12", "title": "video"});
        for (date, expected) in [
            (json!(1_754_006_400), Some(1_754_006_400)),
            (json!(0), None),
            (json!(-1), None),
            (Value::Null, None),
        ] {
            row["pubdate"] = date;
            assert_eq!(app_card(&row).unwrap().published, expected);
        }
    }

    #[test]
    fn weekly_issue_trims_subject_and_defaults_when_unavailable() {
        let row = json!({"number":402, "name":"2026第402期 11.27 - 12.03"});
        assert_eq!(weekly_issue(&row).unwrap().subject, "");

        for (subject, expected) in [
            (json!("  到底啥是黎曼猜想  "), "到底啥是黎曼猜想"),
            (json!(" \t"), ""),
            (Value::Null, ""),
        ] {
            let mut row = row.clone();
            row["subject"] = subject;
            assert_eq!(weekly_issue(&row).unwrap().subject, expected);
        }
    }

    #[test]
    fn weekly_issue_dates_roll_over_in_january() {
        let issue = weekly_issue(&json!({"number":354, "name":"2025第354期 12.26 - 01.01"})).unwrap();
        let dates = issue.dates.unwrap();
        assert_eq!(dates.start.to_string(), "2025-12-26");
        assert_eq!(dates.end.to_string(), "2026-01-01");
    }

    #[test]
    fn weekly_issues_keep_their_name_when_dates_cannot_be_parsed() {
        for name in ["特别篇", "2026第402期 02.30 - 03.03", "2026第402期 11.27 - 11.20"] {
            let issue = weekly_issue(&json!({"number":402, "name":name})).unwrap();
            assert_eq!(issue.name, name);
            assert!(issue.dates.is_none());
        }
        assert!(weekly_issue(&json!({"number":0, "name":"特别篇"})).is_none());
    }

    #[test]
    fn app_rows_preserve_their_distinct_targets_and_skip_ads() {
        let rows = json!([
            {"card_goto":"ad_av", "title":"推广", "param":"170001", "can_play":1},
            {"card_goto":"av", "title":"视频", "param":"170001", "can_play":1,
             "cover_left_text_1":"27.9万", "cover_left_text_2":"1055",
             "player_args":{"cid":123,"duration":965}, "rcmd_reason":"已关注"},
            {"card_goto":"bangumi", "title":"番剧", "param":"123456", "can_play":1},
            {"card_goto":"picture", "title":"动态", "param":"832703053858603029",
             "uri":"bilibili://following/detail/832703053858603029", "can_play":0},
            {"card_goto":"av", "title":false},
        ]);
        let cards: Vec<_> = array(&rows).unwrap().iter().filter_map(app_card).collect();
        assert_eq!(cards.len(), 3);
        assert_eq!(cards[0].bvid().unwrap().as_str(), "BV17x411w7KC");
        assert_eq!(cards[0].views, Some(279_000));
        assert_eq!(cards[0].duration, Some(965));
        assert!(cards[0].followed);
        assert_eq!(
            cards[1].target,
            CardTarget::Season(Url::parse("https://www.bilibili.com/bangumi/play/ep123456").unwrap())
        );
        assert_eq!(
            cards[2].target,
            CardTarget::Dynamic(Url::parse("https://www.bilibili.com/opus/832703053858603029").unwrap())
        );
    }
}
