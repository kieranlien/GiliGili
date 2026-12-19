use std::{
    collections::{BTreeMap, BTreeSet},
    num::NonZeroU64,
};

use app_core::{
    comments::{CommentLink, CommentLinkKind},
    links::{LinkTarget, PageLink, SHOP_SHORT_LINK_PREFIX, VideoLink},
};
use serde::Deserialize;
use serde_json::Value;
use url::Url;

use super::{
    Author, Comment, Content, Emote, EmoteChoice, EmotePackage, EmoteSize, Page, Picture, Pin,
    RequestError, Subject, SubjectKind, Vote, subject_kind,
};

pub(super) fn page(value: &Value, prior_offset: Option<&str>) -> Page {
    let mut seen = BTreeSet::new();
    let owner_pins = [&value["top"]["upper"], &value["upper"]["top"]]
        .into_iter()
        .map(|value| (value, Some(Pin::Owner)));
    let platform_pins = [&value["top"]["admin"], &value["top"]["vote"]]
        .into_iter()
        .chain(list(&value["top_replies"]))
        .map(|value| (value, Some(Pin::Platform)));
    let ordinary = list(&value["replies"]).iter().map(|value| (value, None));
    let mut items = Vec::new();
    for (value, pin) in owner_pins.chain(platform_pins).chain(ordinary) {
        if let Some(mut comment) = reply(value)
            && seen.insert(comment.id)
        {
            comment.pin = comment.pin.or(pin);
            items.push(comment);
        }
    }
    let cursor = &value["cursor"];
    let next = text(&cursor["pagination_reply"]["next_offset"])
        .filter(|offset| cursor["is_end"] != true && Some(*offset) != prior_offset)
        .map(str::to_owned);
    Page { items, next, total: number(&cursor["all_count"]) }
}

pub(super) fn reply(value: &Value) -> Option<Comment> {
    let id = field_id(value, "rpid", "rpid_str")?;
    let content = &value["content"];
    let member = &value["member"];
    let mentions = list(&content["members"])
        .iter()
        .filter_map(|member| {
            let name = text(&member["uname"])?;
            let mid = field_id(member, "mid", "mid_str")?;
            Some((name.to_owned(), mid))
        })
        .chain(
            [&content["at_name_to_mid"], &content["at_name_to_mid_str"]]
                .into_iter()
                .flat_map(object_entries)
                .filter_map(|(name, mid)| Some((name.to_owned(), NonZeroU64::new(number(mid)?)?))),
        )
        .collect();
    let links = object_entries(&content["jump_url"])
        .filter_map(|(token, data)| {
            let url = jump_url(token, data)?;
            let kind = if data["extra"]["is_word_search"] == true
                && let Some(LinkTarget::Page(page)) = LinkTarget::parse(url.as_str())
                && matches!(PageLink::from_url(&page), Some(PageLink::Search(_)))
            {
                CommentLinkKind::WordSearch { match_once: data["match_once"] != false }
            } else {
                CommentLinkKind::Regular
            };
            Some((
                token.to_owned(),
                CommentLink {
                    url,
                    title: text(&data["title"]).map(str::to_owned),
                    icon: asset(&data["prefix_icon"]),
                    kind,
                },
            ))
        })
        .collect();
    let message = decode_message(content["message"].as_str().unwrap_or_default());
    let commercial = commercial_url(&message)
        || object_entries(&content["jump_url"]).any(|(_, link)| {
            let extra = &link["extra"];
            [&link["pc_url"], &link["app_url"], &link["url"], link]
                .into_iter()
                .filter_map(Value::as_str)
                .any(commercial_url)
                || [link, extra].into_iter().any(|detail| {
                    number(&detail["goods_cm_control"]) == Some(1)
                        || number(&detail["goods_item_id"]).is_some_and(|id| id != 0)
                        || !detail["goods_prefetched_cache"].is_null()
                })
        });
    let emotes = object_entries(&content["emote"])
        .filter_map(|(token, entry)| Some((token.to_owned(), emote(entry, token)?)))
        .collect();
    Some(Comment {
        id,
        root: field_id(value, "root", "root_str"),
        parent: field_id(value, "parent", "parent_str"),
        author: Author {
            id: field_id(member, "mid", "mid_str").or_else(|| field_id(value, "mid", "mid_str")),
            name: text(&member["uname"]).unwrap_or("用户").into(),
            avatar: asset(&member["avatar"]),
            level: small_number(&member["level_info"]["current_level"]),
            vip: number(&member["vip"]["vipStatus"]) == Some(1),
            verified: number(&member["official_verify"]["type"]).is_some(),
        },
        message,
        posted_at: number(&value["ctime"]).unwrap_or_default(),
        ip_location: text(&value["reply_control"]["location"])
            .map(str::trim)
            .map(|label| {
                label
                    .strip_prefix("IP属地：")
                    .or_else(|| label.strip_prefix("IP属地:"))
                    .unwrap_or(label)
                    .trim()
            })
            .filter(|location| !location.is_empty())
            .map(str::to_owned),
        likes: number(&value["like"]).unwrap_or_default(),
        vote: match number(&value["action"]) {
            Some(1) => Vote::Like,
            Some(2) => Vote::Dislike,
            _ => Vote::None,
        },
        reply_count: number(&value["rcount"])
            .or_else(|| number(&value["count"]))
            .unwrap_or_default(),
        pictures: list(&content["pictures"])
            .iter()
            .filter_map(|value| picture(value, "img"))
            .collect(),
        emotes,
        mentions,
        links,
        folded: value["folder"]["is_folded"] == true
            || value["reply_control"]["is_folded_reply"] == true,
        pin: (value["reply_control"]["is_up_top"] == true).then_some(Pin::Owner),
        author_liked: value["up_action"]["like"] == true,
        commercial,
    })
}

pub(super) fn album(value: &Value, target: Option<NonZeroU64>) -> Result<Content, RequestError> {
    let sections = list(&value["section"])
        .iter()
        .flat_map(|section| list(&section["episodes"]));
    let mut seen = BTreeSet::new();
    let episodes: Vec<_> = list(&value["episodes"])
        .iter()
        .chain(sections)
        .filter_map(|episode| {
            let id =
                field_id(episode, "ep_id", "ep_id_str").or_else(|| field_id(episode, "id", "id_str"))?;
            let oid = field_id(episode, "aid", "aid_str")?;
            let title = text(&episode["show_title"])
                .or_else(|| text(&episode["long_title"]))
                .or_else(|| text(&episode["title"]))
                .map_or_else(|| format!("分集 {id}"), str::to_owned);
            seen.insert(id).then_some((id, title, oid))
        })
        .collect();
    let (_, episode, oid) = episodes
        .iter()
        .find(|(id, _, _)| target.is_none_or(|target| target == *id))
        .ok_or_else(super::episodes_unavailable)?;
    let title = text(&value["season_title"])
        .or_else(|| text(&value["title"]))
        .unwrap_or("番剧");
    let title = format!("{title} · {episode}");
    let oid = *oid;
    Ok(Content {
        subject: Subject { kind: SubjectKind::Video, oid },
        title,
        owner: field_id(&value["up_info"], "mid", "mid_str"),
        description: text(&value["evaluate"]).unwrap_or_default().into(),
        episodes: episodes.into_iter().map(|(id, title, _)| (id, title)).collect(),
        emotes: BTreeMap::new(),
    })
}

pub(super) fn dynamic(html: &str, id: NonZeroU64) -> Result<Content, RequestError> {
    let (_, state) = html
        .split_once("window.__INITIAL_STATE__=")
        .ok_or_else(super::missing_data)?;
    let state = Value::deserialize(&mut serde_json::Deserializer::from_str(state))
        .map_err(|_| super::missing_data())?;
    let detail = &state["detail"];
    let basic = &detail["basic"];
    let subject = field_id(basic, "comment_id", "comment_id_str")
        .zip(small_number(&basic["comment_type"]).filter(|kind| *kind > 0))
        .filter(|_| field_id(detail, "id", "id_str") == Some(id))
        .map(|(oid, kind)| Subject { kind: subject_kind(kind), oid })
        .ok_or_else(|| RequestError::Unavailable("此动态没有评论区".into()))?;
    let modules = list(&detail["modules"]);
    let title = modules
        .iter()
        .find_map(|module| text(&module["module_title"]["text"]))
        .or_else(|| text(&basic["title"]).map(|title| title.trim_end_matches(" - 哔哩哔哩")))
        .unwrap_or("动态")
        .into();
    let mut emotes = BTreeMap::new();
    let description = modules
        .iter()
        .flat_map(|module| list(&module["module_content"]["paragraphs"]))
        .filter_map(|paragraph| {
            let nodes = list(&paragraph["text"]["nodes"]);
            let mut line = String::new();
            for node in nodes {
                let rich = &node["rich"];
                if let Some(word) = node["word"]["words"].as_str() {
                    line.push_str(word);
                } else if let Some(token) = text(&rich["orig_text"]).or_else(|| text(&rich["text"])) {
                    if let Some(emoji) = emote(&rich["emoji"], token) {
                        emotes.insert(token.into(), emoji);
                    }
                    line.push_str(token);
                }
            }
            (!line.is_empty()).then_some(line)
        })
        .collect::<Vec<_>>()
        .join("\n");
    Ok(Content {
        subject,
        title,
        owner: field_id(basic, "uid", "uid_str"),
        description,
        episodes: Vec::new(),
        emotes,
    })
}

pub(super) fn article(value: &Value, id: NonZeroU64) -> Content {
    Content {
        subject: Subject { kind: SubjectKind::Article, oid: id },
        title: text(&value["title"]).unwrap_or("专栏").into(),
        owner: field_id(value, "mid", "mid_str"),
        description: text(&value["summary"]).unwrap_or_default().into(),
        episodes: Vec::new(),
        emotes: BTreeMap::new(),
    }
}

pub(super) fn emote_packages(value: &Value) -> Result<Vec<EmotePackage>, RequestError> {
    let packages = value["packages"].as_array().ok_or_else(super::missing_data)?;
    let mut result = Vec::new();
    let mut malformed = false;
    for package in packages {
        let Some(entries) = package["emote"].as_array() else {
            malformed = true;
            continue;
        };
        if entries.is_empty() {
            continue;
        }
        let Some(name) = text(&package["text"]) else {
            malformed = true;
            continue;
        };
        let items = package_items(package, entries);
        if !items.is_empty() {
            result.push(EmotePackage {
                name: name.to_owned(),
                cover: asset(&package["url"]),
                items,
            });
        }
    }
    if result.is_empty() && malformed {
        return Err(super::missing_data());
    }
    Ok(result)
}

fn package_items(package: &Value, entries: &[Value]) -> Vec<EmoteChoice> {
    let kind = number(&package["type"]);
    let mut seen = BTreeSet::new();
    entries
        .iter()
        .filter_map(|entry| {
            let token = text(&entry["text"])?;
            if matches!(kind, Some(2 | 3)) && entry["flags"]["no_access"] == true {
                return None;
            }
            let item = if kind == Some(4) {
                EmoteChoice::Text(token.to_owned())
            } else {
                let mut image = emote(entry, token)?;
                if number(&entry["meta"]["size"]).is_none() {
                    image.size = emote_size(package);
                }
                EmoteChoice::Image(image)
            };
            seen.insert(token).then_some(item)
        })
        .collect()
}

pub(super) fn picture(value: &Value, prefix: &str) -> Option<Picture> {
    let (url, width, height) = if prefix == "image" {
        (&value["image_url"], &value["image_width"], &value["image_height"])
    } else {
        (&value["img_src"], &value["img_width"], &value["img_height"])
    };
    Some(Picture {
        url: asset(url)?,
        width: small_number(width).unwrap_or_default(),
        height: small_number(height).unwrap_or_default(),
        motion: None,
    })
}

fn emote(value: &Value, token: &str) -> Option<Emote> {
    if token.trim().is_empty() {
        return None;
    }
    let url = ["webp_url", "gif_url", "url", "icon_url"]
        .into_iter()
        .find_map(|key| asset(&value[key]))?;
    Some(Emote {
        token: token.into(),
        url,
        label: if token.contains('_') {
            emote_label(token)
        } else {
            text(&value["jump_title"])
                .or_else(|| text(&value["meta"]["alias"]))
                .map_or_else(|| emote_label(token), str::to_owned)
        },
        size: emote_size(value),
    })
}

fn emote_size(value: &Value) -> EmoteSize {
    match number(&value["meta"]["size"]) {
        Some(2) => EmoteSize::Large,
        _ => EmoteSize::Small,
    }
}

fn emote_label(token: &str) -> String {
    token
        .strip_prefix('[')
        .and_then(|name| name.strip_suffix(']'))
        .unwrap_or(token)
        .replacen('_', " · ", 1)
}

pub(super) fn number(value: &Value) -> Option<u64> {
    value.as_u64().or_else(|| value.as_str()?.parse().ok())
}

fn small_number(value: &Value) -> Option<u32> {
    number(value)?.try_into().ok()
}

pub(super) fn field_id(value: &Value, number_field: &str, string_field: &str) -> Option<NonZeroU64> {
    number(&value[string_field])
        .and_then(NonZeroU64::new)
        .or_else(|| number(&value[number_field]).and_then(NonZeroU64::new))
}

pub(super) fn list(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

fn object_entries(value: &Value) -> impl Iterator<Item = (&String, &Value)> {
    value.as_object().into_iter().flatten()
}

fn text(value: &Value) -> Option<&str> {
    value.as_str().filter(|value| !value.trim().is_empty())
}

fn asset(value: &Value) -> Option<String> {
    let normalized = public_url(text(value)?)?;
    super::super::https_url(normalized.as_str()).map(|url| url.into())
}

fn jump_url(token: &str, data: &Value) -> Option<Url> {
    let mut web = None;
    let mut app = None;
    let mut fallback = None;
    for raw in [
        &data["pc_url"],
        &data["url"],
        data,
        &data["app_url"],
        &data["app_url_schema"],
    ]
    .into_iter()
    .filter_map(text)
    {
        if let Some(url) = public_url(raw).or_else(|| native_web_url(raw)) {
            if let Some(target) = LinkTarget::from_web(url.as_str()) {
                if target.comment_anchor().is_some() {
                    return Some(url);
                }
                web.get_or_insert(url);
            } else {
                fallback.get_or_insert(url);
            }
        } else if let Some(target) = LinkTarget::parse_app_url(raw)
            && let Ok(url) = Url::parse(raw)
        {
            if target.comment_anchor().is_some() {
                return Some(url);
            }
            app.get_or_insert(url);
        }
    }
    web.or(app)
        .or_else(|| native_web_url(token))
        .or_else(|| VideoLink::parse(token).map(|link| link.to_url()))
        .or(fallback)
}

fn native_web_url(raw: &str) -> Option<Url> {
    LinkTarget::from_web(raw)?;
    public_url(raw).or_else(|| public_url(&format!("https://{raw}")))
}

fn public_url(text: &str) -> Option<Url> {
    let mut url = match text.strip_prefix("//") {
        Some(path) => Url::parse(&format!("https://{path}")),
        None => Url::parse(text),
    }
    .ok()?;
    if url.host_str().is_none() || !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    match url.scheme() {
        "http" => url.set_scheme("https").ok()?,
        "https" => {}
        _ => return None,
    }
    Some(url)
}

fn decode_message(message: &str) -> String {
    let Some((prefix, rest)) = message.split_once('&') else {
        return message.to_owned();
    };
    let mut decoded = String::with_capacity(message.len());
    decoded.push_str(prefix);
    for part in rest.split('&') {
        if let Some(entity) = part.strip_prefix('#').or_else(|| part.strip_prefix("amp;#"))
            && let Some((digits, suffix)) = entity.split_once(';')
            && digits.bytes().all(|b| b.is_ascii_digit())
            && let Some(ch) = digits.parse().ok().and_then(char::from_u32)
            && !ch.is_control()
        {
            decoded.push(ch);
            decoded.push_str(suffix);
        } else {
            decoded.push('&');
            decoded.push_str(part);
        }
    }
    if decoded.len() < message.len() {
        for marker in ["<br />\r\n", "&lt;br /&gt;\r\n"] {
            if message.contains(marker) {
                decoded = decoded.replace(marker, "\n");
            }
        }
    }
    decoded
}

fn commercial_url(text: &str) -> bool {
    text.contains("//gaoneng.bilibili.com/tetris")
        || text
            .match_indices(SHOP_SHORT_LINK_PREFIX)
            .any(|(start, _)| text[..start].ends_with("//"))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn decodes_legacy_comment_entities_from_detail_and_thread() {
        for (id, message, expected) in [
            (
                3812,
                "&#21673;&#21704;&#21704;&#21704;&#12290;&#12290;&#25250;- -&#36825;&#28784;&#24120;&#22909;&#12290;&#12290;",
                "咩哈哈哈。。抢- -这灰常好。。",
            ),
            (
                3813,
                "&amp;#36393;&amp;#27004;&amp;#19979;&amp;#12290;&amp;#12290;",
                "踩楼下。。",
            ),
            (3815, "&#12290;<br />\r\n &#37027;", "。\n 那"),
            (3815, "&amp;#12290;&lt;br /&gt;\r\n &amp;#37027;", "。\n 那"),
            (43, "示例 <br />\r\n &lt;br /&gt;\r\n", "示例 <br />\r\n &lt;br /&gt;\r\n"),
            (
                42,
                "A &amp; B &#0; &#55296; &#1114112; &#123",
                "A &amp; B &#0; &#55296; &#1114112; &#123",
            ),
        ] {
            let comment = reply(&json!({ "rpid": id, "content": { "message": message } })).unwrap();
            assert_eq!(comment.message, expected);
        }
    }

    #[test]
    fn maps_optional_ip_location_for_comments_and_replies() {
        let page = page(
            &json!({"replies": [
                {"rpid": 1, "reply_control": {"location": "IP属地：山东"}},
                {"rpid": 2, "root": 1, "reply_control": {"location": "IP属地: 湖北"}},
                {"rpid": 3, "reply_control": {"location": "广东"}},
                {"rpid": 4, "reply_control": {"location": "IP属地： "}},
                {"rpid": 5}
            ]}),
            None,
        );
        let locations: Vec<_> = page.items.iter().map(|row| row.ip_location.as_deref()).collect();
        assert_eq!(locations, [Some("山东"), Some("湖北"), Some("广东"), None, None]);
    }

    #[test]
    fn emote_packages_keep_panel_order_and_scope_duplicates_to_each_package() {
        let packages = emote_packages(&json!({"packages": [
            {"type": 1, "text": "小黄脸", "url": "//i0.hdslb.com/cover.png", "emote": [
                {"text": "[doge]", "url": "invalid"},
                {"text": "[doge]", "url": "//i0.hdslb.com/doge.png", "flags": {"no_access": true}},
                {"text": "[doge]", "url": "//i0.hdslb.com/duplicate.png"}
            ]},
            {"text": "无效包", "emote": null},
            {"type": 4, "text": "颜文字", "emote": [
                {"text": "( ゜- ゜)つロ", "url": "( ゜- ゜)つロ"}
            ]},
            {"type": 3, "text": "专属", "meta": {"size": 2}, "emote": [
                {"text": "[锁定]", "url": "//i0.hdslb.com/locked.png", "flags": {"no_access": true}},
                {"text": "[doge]", "gif_url": "//i0.hdslb.com/large.gif"}
            ]}
        ]}))
        .unwrap();
        assert_eq!(packages.len(), 3);
        assert_eq!(packages[0].cover.as_deref(), Some("https://i0.hdslb.com/cover.png"));
        assert_eq!(packages[0].name, "小黄脸");
        assert!(matches!(&packages[0].items[..], [EmoteChoice::Image(image)]
            if image.url == "https://i0.hdslb.com/doge.png" && image.size == EmoteSize::Small));
        assert_eq!(packages[1].items, [EmoteChoice::Text("( ゜- ゜)つロ".into())]);
        assert!(matches!(&packages[2].items[..], [EmoteChoice::Image(image)]
            if image.url == "https://i0.hdslb.com/large.gif" && image.size == EmoteSize::Large));
    }

    #[test]
    fn empty_emote_panel_is_distinct_from_malformed_data() {
        assert!(emote_packages(&json!({"packages": []})).unwrap().is_empty());
        assert!(
            emote_packages(&json!({"packages": [{"emote": []}]}))
                .unwrap()
                .is_empty()
        );
        for panel in [json!({}), json!({"packages": {}}), json!({"packages": [{"text": "x"}]})] {
            assert!(matches!(emote_packages(&panel), Err(RequestError::InvalidResponse(_))));
        }
    }

    #[test]
    fn comment_emotes_prefer_animated_assets_and_skip_unusable_sources() {
        let comment = reply(&json!({
            "rpid": 12,
            "content": {
                "message": "[动图][表情][静态]",
                "emote": {
                    "[动图]": {"gif_url": "//i0.hdslb.com/a.gif", "url": "//i0.hdslb.com/a.png"},
                    "[表情]": {"webp_url": "//i0.hdslb.com/b.webp"},
                    "[静态]": {"gif_url": "invalid", "icon_url": "//i0.hdslb.com/c.png"},
                    "": {"url": "//i0.hdslb.com/empty.png"}
                }
            }
        }))
        .unwrap();
        assert_eq!(comment.emotes.len(), 3);
        assert_eq!(comment.emotes["[动图]"].url, "https://i0.hdslb.com/a.gif");
        assert_eq!(comment.emotes["[表情]"].url, "https://i0.hdslb.com/b.webp");
        assert_eq!(comment.emotes["[静态]"].url, "https://i0.hdslb.com/c.png");
    }

    #[test]
    fn reads_mentions_from_string_identifier_map() {
        let comment = reply(&json!({
            "rpid": 42,
            "content": {
                "message": "@用户",
                "at_name_to_mid_str": { "用户": "9007199254740993" }
            }
        }))
        .unwrap();
        assert_eq!(comment.mentions.get("用户").map(|uid| uid.get()), Some(9007199254740993));
    }

    #[test]
    fn recognizes_only_marked_words_with_a_native_search_target() {
        let comment = reply(&json!({
            "rpid": 42,
            "content": {
                "message": "徽剑案",
                "jump_url": {
                    "徽剑案": {
                        "pc_url": "//search.bilibili.com/all?from_source=webcommentline_search&keyword=%E5%BE%BD%E5%89%91%E6%A1%88",
                        "extra": {"is_word_search": true},
                        "match_once": true
                    },
                    "客户端": {
                        "app_url_schema": "bilibili://search?keyword=Rust",
                        "extra": {"is_word_search": true},
                        "match_once": false
                    },
                    "网页": {"pc_url": "//search.bilibili.com/all?keyword=Rust"},
                    "外部": {
                        "pc_url": "//example.org/all?keyword=Rust",
                        "extra": {"is_word_search": true}
                    }
                }
            }
        }))
        .unwrap();
        let link = &comment.links["徽剑案"];
        assert_eq!(link.kind, CommentLinkKind::WordSearch { match_once: true });
        assert_eq!(PageLink::from_url(&link.url), Some(PageLink::Search("徽剑案".into())));
        assert_eq!(
            comment.links["客户端"].kind,
            CommentLinkKind::WordSearch { match_once: false }
        );
        assert_eq!(comment.links["网页"].kind, CommentLinkKind::Regular);
        assert_eq!(comment.links["外部"].kind, CommentLinkKind::Regular);
    }

    #[test]
    fn maps_comment_jump_targets_without_losing_app_only_links() {
        let app = "bilibili://video/123?p=2&t=37";
        let comment_app = "bilibili://comment/detail/1/123/654?anchor=655";
        let comment = reply(&json!({
            "rpid": 42,
            "content": {
                "jump_url": {
                    "占位": {"pc_url": "//www.bilibili.com/", "app_url": app},
                    "网页": {"pc_url": "//www.bilibili.com/video/av123", "app_url": app},
                    "客户端": {"app_url": app},
                    "外部": {"pc_url": "https://example.org/"},
                    "评论": {"pc_url": "//www.bilibili.com/video/av123", "app_url": comment_app},
                    "av123": {"title": "视频标题"},
                    "忽略": {"app_url": "bilibili://unsupported/123"}
                }
            }
        }))
        .unwrap();
        assert_eq!(comment.links["占位"].url.as_str(), app);
        assert_eq!(comment.links["网页"].url.as_str(), "https://www.bilibili.com/video/av123");
        assert_eq!(comment.links["客户端"].url.as_str(), app);
        assert_eq!(comment.links["外部"].url.as_str(), "https://example.org/");
        assert_eq!(comment.links["评论"].url.as_str(), comment_app);
        assert_eq!(comment.links["av123"].url.as_str(), "https://www.bilibili.com/video/av123");
        assert_eq!(comment.links["av123"].title.as_deref(), Some("视频标题"));
        assert!(!comment.links.contains_key("忽略"));
    }

    #[test]
    fn retains_bangumi_titles_when_the_jump_target_is_the_map_key() {
        let token = "https://b23.tv/ep173181";
        let comment = reply(&json!({
            "rpid": 42,
            "content": {
                "message": "0:50 https://b23.tv/ep173181 雏鹤爱",
                "jump_url": {
                    (token): {
                        "title": "龙王的工作！",
                        "prefix_icon": "https://i0.hdslb.com/play.png",
                        "pc_url": "",
                        "app_url_schema": ""
                    }
                }
            }
        }))
        .unwrap();
        let link = &comment.links[token];
        assert_eq!(link.url.as_str(), token);
        assert_eq!(link.title.as_deref(), Some("龙王的工作！"));
        assert_eq!(link.icon.as_deref(), Some("https://i0.hdslb.com/play.png"));
    }

    #[test]
    fn retains_sticky_and_rich_replies_with_mixed_identifier_formats() {
        let payload = json!({
            "top_replies": [{ "rpid_str": "9007199254740993", "content": { "message": "置顶" } }],
            "replies": [
                { "rpid": 9007199254740993_u64 },
                {
                    "rpid": "42",
                    "member": { "mid": "7", "uname": "测试" },
                    "folder": { "is_folded": true },
                    "content": {
                        "message": "@测试 [doge] [香奈美·追寻那道光_委屈] 商品",
                        "at_name_to_mid": { "测试": "7" },
                        "jump_url": {
                            "商品": {
                                "pc_url": "//www.bilibili.com/",
                                "extra": { "goods_item_id": 9 }
                            }
                        },
                        "pictures": [
                            { "img_src": "//i0.hdslb.com/image.png", "img_width": "16", "img_height": 32 }
                        ],
                        "emote": {
                            "[doge]": { "url": "//i0.hdslb.com/emote.png", "meta": { "size": 1 } },
                            "[香奈美·追寻那道光_委屈]": { "url": "//i0.hdslb.com/dress.png", "meta": { "size": 2 } }
                        }
                    }
                }
            ],
            "cursor": { "pagination_reply": { "next_offset": "next" } }
        });
        let page = page(&payload, Some("next"));
        assert_eq!(page.items.len(), 2);
        assert_eq!(page.items[0].id.get(), 9007199254740993);
        assert!(page.items[0].pin.is_some());
        assert_eq!(page.next, None);
        let item = &page.items[1];
        assert!(item.folded);
        assert!(item.commercial);
        assert_eq!(item.mentions["测试"].get(), 7);
        assert_eq!(item.links["商品"].url.as_str(), "https://www.bilibili.com/");
        assert_eq!(item.emotes["[doge]"].label, "doge");
        assert_eq!(item.emotes["[doge]"].size, EmoteSize::Small);
        let dress = &item.emotes["[香奈美·追寻那道光_委屈]"];
        assert_eq!(dress.size, EmoteSize::Large);
        assert_eq!(dress.label, "香奈美·追寻那道光 · 委屈");
        assert_eq!(item.pictures[0].height, 32);
    }
}
