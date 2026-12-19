use std::{
    collections::HashSet,
    sync::Arc,
    time::{Duration, Instant},
};

use app_core::{
    accounts::{Identity, Purpose},
    danmaku::{BlockRule, BlockRules, RuleChange, UserHash},
    snapshots,
};
use gpui_kit::{App, Global, Task};
use regex::Regex;

use crate::{
    accounts::AccountChanges,
    network::{Priority, ReadExecutor},
    preferences::danmaku::Rule,
    services::{CurrentSettings, application, local_data},
};

#[derive(Default)]
pub struct Matcher {
    keywords: Vec<String>,
    patterns: Vec<Regex>,
    users: HashSet<UserHash>,
}

impl Matcher {
    pub fn local(rules: &[Rule], cloud: Option<&CloudRules>) -> Self {
        let mut matcher = Self::default();
        for rule in rules
            .iter()
            .filter(|rule| !cloud.is_some_and(|cloud| cloud.contains(rule)))
        {
            match rule {
                Rule::Keyword(text) => matcher.keywords.push(text.clone()),
                Rule::Regex(pattern) => matcher.patterns.extend(Regex::new(pattern).ok()),
                Rule::User(uid) => {
                    matcher.users.insert(UserHash::from_uid(*uid));
                }
            }
        }
        matcher
    }

    pub fn blocks_with_cloud(
        &self,
        cloud: Option<&CloudRules>,
        text: &str,
        user: Option<UserHash>,
    ) -> bool {
        self.blocks(text, user) || cloud.is_some_and(|rules| rules.matcher.blocks(text, user))
    }

    pub fn blocks(&self, text: &str, user: Option<UserHash>) -> bool {
        user.is_some_and(|user| self.users.contains(&user))
            || self.keywords.iter().any(|word| text.contains(word))
            || self.patterns.iter().any(|pattern| pattern.is_match(text))
    }
}

fn local_pattern(pattern: &str) -> Option<std::borrow::Cow<'_, str>> {
    let Some((body, flags)) = pattern.strip_prefix('/').and_then(|text| text.rsplit_once('/')) else {
        return Some(pattern.into());
    };
    if body.is_empty() || !flags.chars().all(|flag| "gimsu".contains(flag)) {
        return None;
    }
    let flags: String = "ims".chars().filter(|flag| flags.contains(*flag)).collect();
    if flags.is_empty() {
        Some(body.into())
    } else {
        Some(format!("(?{flags}){body}").into())
    }
}

fn cloud_regex(pattern: &str) -> Option<Regex> {
    Regex::new(&local_pattern(pattern)?).ok()
}

pub struct CloudRules {
    pub data: BlockRules,
    pub matcher: Matcher,
    pub unsupported: HashSet<usize>,
    pub counts: [usize; 3],
}

impl CloudRules {
    pub fn contains(&self, rule: &Rule) -> bool {
        match rule {
            Rule::Keyword(word) => self.matcher.keywords.contains(word),
            Rule::Regex(pattern) => self.matcher.patterns.iter().any(|item| item.as_str() == pattern),
            Rule::User(uid) => self.matcher.users.contains(&UserHash::from_uid(*uid)),
        }
    }

    pub fn copy_change(rule: &Rule) -> Option<RuleChange> {
        match rule {
            Rule::Keyword(text) => Some(RuleChange::AddKeyword(text.clone())),
            Rule::Regex(pattern) => {
                let encoded = match pattern.strip_prefix("(?").and_then(|rest| rest.split_once(')')) {
                    Some((flags, body))
                        if !flags.is_empty() && flags.chars().all(|c| "ims".contains(c)) =>
                    {
                        format!("/{body}/{flags}")
                    }
                    _ if pattern.starts_with('/') => format!("/{pattern}/"),
                    _ => pattern.clone(),
                };
                (local_pattern(&encoded)?.as_ref() == pattern).then_some(RuleChange::AddRegex(encoded))
            }
            Rule::User(_) => None,
        }
    }

    pub fn local_rule(&self, index: usize) -> Option<Rule> {
        match &self.data.rules.get(index)?.value {
            BlockRule::Keyword(text) => Some(Rule::Keyword(text.clone())),
            BlockRule::Regex(pattern) if !self.unsupported.contains(&index) => {
                Some(Rule::Regex(local_pattern(pattern)?.into_owned()))
            }
            _ => None,
        }
    }

    fn compile(data: BlockRules) -> Arc<Self> {
        let mut matcher = Matcher::default();
        let mut unsupported = HashSet::new();
        let mut counts = [0; 3];
        for (index, rule) in data.rules.iter().enumerate() {
            match &rule.value {
                BlockRule::Keyword(text) => {
                    counts[0] += 1;
                    matcher.keywords.push(text.clone());
                }
                BlockRule::Regex(pattern) => {
                    counts[1] += 1;
                    match cloud_regex(pattern) {
                        Some(regex) => matcher.patterns.push(regex),
                        None => {
                            unsupported.insert(index);
                        }
                    }
                }
                BlockRule::User(hash) => {
                    counts[2] += 1;
                    matcher.users.insert(*hash);
                }
            }
        }
        Arc::new(Self { data, matcher, unsupported, counts })
    }
}

#[derive(Default)]
pub struct RuleSync {
    revision: u64,
    enabled: bool,
    pub rules: Option<Arc<CloudRules>>,
    pub guest: bool,
    pub error: Option<&'static str>,
    retry_after: Option<Instant>,
    request: Option<Task<()>>,
    pub pending: Option<Arc<RuleChange>>,
    pub write_error: Option<&'static str>,
}

impl Global for RuleSync {}

impl RuleSync {
    pub fn init(cx: &mut App) {
        cx.set_global(Self::default());
        cx.observe_global::<AccountChanges>(Self::reconcile).detach();
        cx.observe_global::<CurrentSettings>(Self::reconcile).detach();
        Self::reconcile(cx);
    }

    fn reconcile(cx: &mut App) {
        let revision = AccountChanges::revision(cx, Purpose::Main);
        let enabled = cx.global::<CurrentSettings>().0.danmaku.sync_rules;
        let state = cx.global::<Self>();
        if state.revision != revision || state.enabled != enabled {
            cx.set_global(Self { revision, enabled, ..Self::default() });
            if enabled {
                Self::refresh(cx);
            }
        }
    }

    pub fn loading(&self) -> bool {
        self.request.is_some()
    }

    pub fn on_video(cx: &mut App) {
        let Some(state) = cx.try_global::<Self>() else {
            return;
        };
        if !state.guest
            && !state.rules.as_ref().is_some_and(|rules| rules.data.fresh())
            && !state.retry_after.is_some_and(|deadline| deadline > Instant::now())
        {
            Self::refresh(cx);
        }
    }

    fn finish(&mut self, result: Result<Option<Arc<CloudRules>>, &'static str>) {
        self.request = None;
        match result {
            Ok(rules) => {
                self.guest = rules.is_none();
                self.rules = rules;
                self.error = None;
                self.retry_after = None;
            }
            Err(error) => {
                self.error = Some(error);
                self.retry_after = Some(Instant::now() + Duration::from_mins(1));
            }
        }
    }

    pub fn change(source: &Arc<CloudRules>, change: RuleChange, cx: &mut App) -> bool {
        let state = cx.global::<Self>();
        if state.loading()
            || state.pending.is_some()
            || !state.enabled
            || state.revision != AccountChanges::revision(cx, Purpose::Main)
            || !state.rules.as_ref().is_some_and(|rules| Arc::ptr_eq(rules, source))
        {
            return false;
        }
        let change = Arc::new(change);
        let source = source.clone();
        let api = application(cx);
        let state = cx.global_mut::<Self>();
        state.pending = Some(change.clone());
        state.write_error = None;
        cx.spawn(async move |cx| {
            let write = change.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    if let RuleChange::AddRegex(pattern) = write.as_ref()
                        && cloud_regex(pattern).is_none()
                    {
                        return Err("正则表达式无效或不兼容");
                    }
                    api.change_danmaku_rule(&source.data, &write)
                        .map(CloudRules::compile)
                        .map_err(|error| error.diagnostic())
                })
                .await;
            cx.update(|cx| {
                let state = cx.global_mut::<Self>();
                if !state
                    .pending
                    .as_ref()
                    .is_some_and(|pending| Arc::ptr_eq(pending, &change))
                {
                    return;
                }
                state.pending = None;
                match result {
                    Ok(updated) => {
                        state.rules = Some(updated);
                        Self::refresh(cx);
                    }
                    Err(error) => {
                        state.write_error = Some(error);
                        local_data(cx).record_error("修改 B 站弹幕屏蔽规则失败", error);
                    }
                }
            });
        })
        .detach();
        true
    }

    pub fn refresh(cx: &mut App) {
        let state = cx.global::<Self>();
        if !state.enabled || state.loading() || state.pending.is_some() {
            return;
        }
        let load_cache = state.rules.is_none();
        let api = application(cx);
        let request = cx.spawn(async move |cx| {
            let reader = api.clone();
            let cached = cx
                .background_executor()
                .spawn(async move {
                    let identity = reader.accounts()?.selected(Purpose::Main)?;
                    let rules = match identity {
                        Identity::Saved(uid) if load_cache => snapshots::danmaku_rules(uid)
                            .read(reader.snapshots())
                            .into_value()
                            .filter(|data| data.owner == uid)
                            .map(CloudRules::compile),
                        _ => None,
                    };
                    Ok::<_, String>((identity, rules))
                })
                .await;
            let result = match cached {
                Ok((Identity::Guest, _)) => Ok(None),
                Err(_) => Err("无法读取主账号"),
                Ok((Identity::Saved(uid), rules)) => {
                    if rules.is_some() {
                        cx.update(|cx| cx.global_mut::<Self>().rules = rules);
                    }
                    cx.background_executor()
                        .spawn_read(Priority::Background, async move {
                            api.refresh_danmaku_rules(uid)
                                .map(CloudRules::compile)
                                .map(Some)
                                .map_err(|error| error.diagnostic())
                        })
                        .await
                }
            };
            cx.update(|cx| {
                if let Err(error) = result {
                    local_data(cx).record_error("同步 B 站弹幕屏蔽规则失败", error);
                }
                cx.global_mut::<Self>().finish(result);
            });
        });
        let state = cx.global_mut::<Self>();
        state.error = None;
        state.write_error = None;
        state.request = Some(request);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{num::NonZeroU64, time::SystemTime};

    fn entries(rules: Vec<BlockRule>) -> Vec<app_core::danmaku::AccountRule> {
        rules
            .into_iter()
            .map(|value| app_core::danmaku::AccountRule { id: None, value })
            .collect()
    }

    #[test]
    fn sync_failure_keeps_cached_rules_until_replaced_or_signed_out() {
        let mut sync = RuleSync::default();
        let rules = |rules| {
            CloudRules::compile(BlockRules {
                owner: NonZeroU64::MIN,
                rules: entries(rules),
                synced_at: SystemTime::now(),
                valid_for: Duration::from_hours(1),
            })
        };
        sync.finish(Ok(Some(rules(vec![BlockRule::Keyword("剧透".into())]))));
        sync.finish(Err("断网"));
        assert!(sync.rules.as_ref().unwrap().matcher.blocks("剧透", None));
        sync.finish(Ok(Some(rules(vec![]))));
        assert!(!sync.rules.as_ref().unwrap().matcher.blocks("剧透", None));
        assert!(sync.error.is_none());
        sync.finish(Ok(None));
        assert!(sync.guest && sync.rules.is_none());
    }

    #[test]
    fn copied_rules_keep_flags_and_remain_active_without_the_cloud() {
        let uid = NonZeroU64::MIN;
        let cloud = CloudRules::compile(BlockRules {
            owner: uid,
            rules: entries(vec![
                BlockRule::Keyword("剧透".into()),
                BlockRule::Regex("/spoiler/i".into()),
                BlockRule::User(UserHash::from_uid(uid)),
                BlockRule::Regex("[".into()),
            ]),
            synced_at: SystemTime::now(),
            valid_for: Duration::from_hours(1),
        });
        assert!(cloud.local_rule(2).is_none());
        assert!(cloud.local_rule(3).is_none());
        let local = [
            cloud.local_rule(0).unwrap(),
            cloud.local_rule(1).unwrap(),
            Rule::User(uid),
            Rule::Keyword("本地".into()),
        ];
        assert_eq!(
            CloudRules::copy_change(&local[0]),
            Some(RuleChange::AddKeyword("剧透".into()))
        );
        assert_eq!(
            CloudRules::copy_change(&local[1]),
            Some(RuleChange::AddRegex("/spoiler/i".into()))
        );
        assert_eq!(CloudRules::copy_change(&local[2]), None);
        let combined = Matcher::local(&local, Some(&cloud));
        assert!(combined.blocks_with_cloud(Some(&cloud), "本地", None));
        assert!(combined.blocks_with_cloud(Some(&cloud), "前方剧透", None));
        assert!(combined.blocks_with_cloud(Some(&cloud), "Spoiler", None));
        assert!(!combined.blocks_with_cloud(Some(&cloud), "正常内容", None));
        assert_eq!(combined.keywords, ["本地"]);
        assert!(combined.patterns.is_empty() && combined.users.is_empty());
        let offline = Matcher::local(&local, None);
        assert!(offline.blocks("剧透", None));
        assert!(offline.blocks("Spoiler", None));
        assert!(offline.blocks("你好", Some(UserHash::from_uid(uid))));
    }

    #[test]
    fn cloud_rules_match_display_text_and_author_without_changing_local_rules() {
        let hash = UserHash::from_uid(NonZeroU64::new(42).unwrap());
        let cloud = CloudRules::compile(BlockRules {
            owner: NonZeroU64::MIN,
            rules: entries(vec![
                BlockRule::Keyword("剧透".into()),
                BlockRule::Regex("/^广告/".into()),
                BlockRule::Regex("[".into()),
                BlockRule::Regex("/spoiler/i".into()),
                BlockRule::User(hash),
            ]),
            synced_at: SystemTime::now(),
            valid_for: Duration::from_hours(24),
        });
        let local = Matcher::local(&[Rule::Keyword("本地".into())], None);
        assert_eq!(cloud.unsupported, HashSet::from([2]));
        assert!(cloud.matcher.blocks("Spoiler", None));
        assert!(cloud.matcher.blocks("前方剧透", None));
        assert!(cloud.matcher.blocks("广告来了", None));
        assert!(cloud.matcher.blocks("你好", Some(hash)));
        assert!(!cloud.matcher.blocks("本地", None));
        assert!(local.blocks("本地", None));
        assert!(!local.blocks("前方剧透", Some(hash)));
    }
}
