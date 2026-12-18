mod compose;
mod mask;
mod panel;
mod settings;

use ui_core::network::{Priority, ReadExecutor};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    num::NonZeroU64,
    rc::Rc,
    sync::Arc,
    time::Duration,
};

use app_core::{
    accounts::{Buvid, Purpose, Session},
    danmaku::{Danmaku, Index, Mode, UserHash, segment_index},
    links::Bvid,
};
use gpui_kit::{
    App, AppContext, Context, Entity, IntoElement, Pixels, Size, Task, ViewElement, WeakEntity, Window,
};
use http::HeaderValue;
use ui_core::danmaku::{CloudRules, Matcher, RuleSync};

use ui_core::{
    preferences::danmaku::{BlockType, Numeric, Prefs, Rule},
    snapshot::Load,
};
use ui_kit::ui::player::danmaku::{
    Cue, Occurrence, Overlay, Style, Timeline, VideoInteraction, VideoMask, VideoOverlay,
};

use super::{DetailView, Phase, Playback, Progress, Status};
use compose::Composer;
use mask::Mask;
use panel::List;

type Id = NonZeroU64;
const MERGE_WINDOW: Duration = Duration::from_secs(5);
const SEGMENT_SECONDS: u64 = 360;

pub enum DanmakuPreferences {
    Toggle,
    ToggleWithHint,
    AddKeyword(String),
    SaveDefaults(DefaultChanges),
}

impl DanmakuPreferences {
    pub fn apply(&self, prefs: &mut Prefs) {
        match self {
            Self::Toggle | Self::ToggleWithHint => prefs.enabled = !prefs.enabled,
            Self::AddKeyword(keyword) if !prefs.has_keyword(keyword) => {
                prefs.rules.push(Rule::Keyword(keyword.clone()));
            }
            Self::AddKeyword(_) => {}
            Self::SaveDefaults(changes) => changes.apply(prefs),
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
struct Video {
    bvid: Bvid,
    aid: Option<Id>,
    cid: Id,
}

#[derive(Clone)]
struct Account {
    session: Option<Session>,
    buvid: Option<Buvid>,
}

impl Account {
    fn selected(api: &app_core::Application) -> Result<Self, String> {
        let (session, buvid) = api
            .read_account(Purpose::Main, app_core::accounts::AccountScope::IncludeGuest)?
            .require_saved("主账号已退出，请重新登录。")?;
        Ok(Self { session, buvid })
    }

    fn uid(&self) -> Option<Id> {
        self.session.as_ref().map(|session| session.account().mid)
    }

    fn cookie(&self) -> Option<HeaderValue> {
        app_core::accounts::account_cookie(self.session.as_ref(), self.buvid.as_ref())
    }
}

#[derive(Default)]
enum Fetch {
    #[default]
    Idle,
    Loading {
        _task: Task<()>,
        demanded: bool,
    },
    Ready,
    Failed {
        prefetch: bool,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SegmentRequest {
    Prefetch,
    Load,
    Refresh,
}

#[derive(Default)]
struct PageData {
    rows: Arc<Vec<Danmaku>>,
    closed: bool,
    fetch: Fetch,
}

struct Filter {
    local: Matcher,
    cloud: Option<Arc<CloudRules>>,
}

impl Filter {
    fn allows(&self, row: &Danmaku, state: &DanmakuState) -> bool {
        let block_type = match row.mode {
            Mode::Scroll | Mode::Reverse => BlockType::Scroll,
            Mode::Top => BlockType::Top,
            Mode::Bottom => BlockType::Bottom,
            Mode::Advanced => BlockType::Advanced,
            Mode::Other(_) => return false,
        };
        let matches_type = state.blocks_type(block_type)
            || ((row.colorful || row.color != 0xffffff) && state.blocks_type(BlockType::Colored));
        let cloud_level = state.numeric(Numeric::Cloud, state.prefs.cloud_level);
        let content = row.display_text();
        if (cloud_level > 0 && row.weight < i32::from(cloud_level))
            || matches_type
            || state.quick().is_some_and(|quick| quick.exact.contains(content))
        {
            return false;
        }
        !self.local.blocks(content, row.user_hash)
            && !self
                .cloud
                .as_ref()
                .is_some_and(|rules| rules.matcher.blocks(content, row.user_hash))
    }
}

#[derive(Clone, Default)]
pub struct DefaultChanges {
    numeric: HashMap<Numeric, u16>,
    blocked: HashMap<BlockType, bool>,
    merge: Option<bool>,
    avoid_subjects: Option<bool>,
}

impl DefaultChanges {
    fn is_empty(&self) -> bool {
        self.numeric.is_empty()
            && self.blocked.is_empty()
            && self.merge.is_none()
            && self.avoid_subjects.is_none()
    }

    fn retain_differences(&mut self, prefs: &Prefs) {
        self.numeric.retain(|kind, value| kind.setting().value(prefs) != *value);
        self.blocked
            .retain(|kind, blocked| prefs.blocked.contains(kind) != *blocked);
        self.merge = self.merge.filter(|merge| *merge != prefs.merge);
        self.avoid_subjects = self.avoid_subjects.filter(|avoid| *avoid != prefs.avoid_subjects);
    }

    fn apply(&self, prefs: &mut Prefs) {
        for (&kind, &value) in &self.numeric {
            kind.setting().set(prefs, value);
        }
        for (&kind, &blocked) in &self.blocked {
            if blocked {
                prefs.blocked.insert(kind);
            } else {
                prefs.blocked.remove(&kind);
            }
        }
        if let Some(merge) = self.merge {
            prefs.merge = merge;
        }
        if let Some(avoid_subjects) = self.avoid_subjects {
            prefs.avoid_subjects = avoid_subjects;
        }
    }
}

struct QuickSettings {
    video: Video,
    defaults: DefaultChanges,
    exact: HashSet<String>,
}

impl QuickSettings {
    fn new(video: Video) -> Self {
        Self {
            video,
            defaults: DefaultChanges::default(),
            exact: HashSet::new(),
        }
    }
}

enum DefaultsFeedback {
    Saved { _expiry: Task<()> },
    Failed(String),
}

pub(super) struct DanmakuState {
    prefs: Prefs,
    quick: Option<QuickSettings>,
    defaults_feedback: Option<DefaultsFeedback>,
    prefs_error: Option<String>,
    filter: Filter,
    video: Option<Video>,
    account: Result<Account, String>,
    membership: Option<Load<bool>>,
    membership_request: Option<Task<()>>,
    list: Option<List>,
    composer: Option<Composer>,
    pages: BTreeMap<u64, PageData>,
    index: Option<Load<Index>>,
    index_request: Option<Task<()>>,
    cached_count: Option<usize>,
    sent: HashMap<Id, Danmaku>,
    recalled: HashSet<Id>,
    liked: HashSet<(Id, Id)>,
    timeline_page: Option<u64>,
    cues: Arc<Vec<Cue>>,
    overlay: Entity<Overlay>,
    mask: Mask,
    write: Option<Task<()>>,
    send_confirmation: Option<Task<()>>,
    notice: Option<String>,
}

impl DanmakuState {
    pub(super) fn fps(&self, cx: &App) -> Option<f64> {
        self.overlay.read(cx).fps()
    }

    pub(super) fn cached_count(&self) -> usize {
        self.cached_count.unwrap_or_default()
    }

    pub(super) fn is_enabled(&self) -> bool {
        self.prefs.enabled
    }

    pub(super) fn new(prefs: Prefs, cx: &mut Context<DetailView>) -> Self {
        let cloud = cx.try_global::<RuleSync>().and_then(|sync| sync.rules.clone());
        Self {
            filter: Filter {
                local: Matcher::local(&prefs.rules, cloud.as_deref()),
                cloud,
            },
            prefs,
            quick: None,
            defaults_feedback: None,
            prefs_error: None,
            video: None,
            account: Ok(Account { session: None, buvid: None }),
            membership: None,
            membership_request: None,
            list: None,
            composer: None,
            pages: BTreeMap::new(),
            index: None,
            index_request: None,
            cached_count: None,
            sent: HashMap::new(),
            recalled: HashSet::new(),
            liked: HashSet::new(),
            timeline_page: None,
            cues: Arc::default(),
            overlay: cx.new(|_| Overlay::default()),
            mask: Mask::default(),
            write: None,
            send_confirmation: None,
            notice: None,
        }
    }

    pub(super) fn clear_overlay(&self, cx: &App) {
        self.overlay.read(cx).clear();
    }

    pub(super) fn release_overlay(&mut self, cx: &mut Context<DetailView>) {
        self.mask = Mask::default();
        self.timeline_page = None;
        self.cues = Arc::default();
        self.overlay = cx.new(|_| Overlay::default());
    }

    pub(super) fn reset(&mut self, cx: &mut Context<DetailView>) {
        let quick = self.quick.take();
        *self = Self::new(std::mem::take(&mut self.prefs), cx);
        self.quick = quick;
    }

    fn quick(&self) -> Option<&QuickSettings> {
        self.quick.as_ref()
    }

    fn numeric(&self, kind: Numeric, default: u16) -> u16 {
        self.quick()
            .and_then(|quick| quick.defaults.numeric.get(&kind).copied())
            .unwrap_or(default)
    }

    fn blocks_type(&self, kind: BlockType) -> bool {
        self.quick()
            .and_then(|quick| quick.defaults.blocked.get(&kind).copied())
            .unwrap_or_else(|| self.prefs.blocked.contains(&kind))
    }

    fn merge(&self) -> bool {
        self.quick()
            .and_then(|quick| quick.defaults.merge)
            .unwrap_or(self.prefs.merge)
    }

    fn avoid_subjects(&self) -> bool {
        self.quick()
            .and_then(|quick| quick.defaults.avoid_subjects)
            .unwrap_or(self.prefs.avoid_subjects)
    }

    fn uid(&self) -> Option<Id> {
        self.account.as_ref().ok().and_then(Account::uid)
    }

    fn refresh_account(&mut self, api: &app_core::Application) -> bool {
        let previous = self.uid();
        self.account = Account::selected(api);
        if self.uid() == previous {
            return false;
        }
        self.membership_request.take();
        self.membership = None;
        if let Some(composer) = &mut self.composer {
            composer.clear_vip_color();
        }
        self.rebuild_cues();
        true
    }

    fn set_prefs(&mut self, prefs: Prefs, error: Option<String>) {
        let rules_changed = self.prefs.rules != prefs.rules;
        let rebuild = rules_changed
            || self.prefs.merge != prefs.merge
            || self.prefs.cloud_level != prefs.cloud_level
            || self.prefs.blocked != prefs.blocked;
        if rules_changed {
            self.filter.local = Matcher::local(&prefs.rules, self.filter.cloud.as_deref());
        }
        self.prefs = prefs;
        self.prefs_error = error;
        if let Some(quick) = &mut self.quick {
            quick.defaults.retain_differences(&self.prefs);
        }
        if !self.avoid_subjects() {
            self.mask = Mask::default();
        }
        if rebuild {
            self.rebuild_cues();
        }
    }

    fn has_closed_danmaku(&self) -> bool {
        matches!(self.index, Some(Load::Ready(Index { closed: true, .. })))
            || self
                .timeline_page
                .and_then(|page| self.pages.get(&page))
                .is_some_and(|page| page.closed)
    }

    fn rebuild_cues(&mut self) {
        let Some(page) = self.timeline_page else {
            return;
        };
        let uid = self.uid().map(UserHash::from_uid);
        let merge = self.merge();
        let mut rows: Vec<_> = self
            .pages
            .range(page.saturating_sub(1)..=page + 1)
            .flat_map(|(_, page)| page.rows.iter())
            .collect();
        rows.sort_by_key(|row| (row.position, row.id));
        let mut seen = HashSet::new();
        let mut latest = HashMap::<_, (Duration, usize)>::new();
        let mut cues: Vec<Cue> = Vec::new();
        for row in rows {
            if !seen.insert(row.id) {
                continue;
            }
            if !self.filter.allows(row, self) {
                continue;
            }
            let own = uid.is_some() && uid == row.user_hash;
            if merge && !own && row.advanced.is_none() {
                let key = (row.text.as_str(), row.picture.as_deref());
                if let Some(&(start, index)) = latest.get(&key)
                    && row.position - start <= MERGE_WINDOW
                {
                    cues[index]
                        .occurrences
                        .push(Occurrence { id: row.id, delay: row.position - start });
                    continue;
                }
                latest.insert(key, (row.position, cues.len()));
            }
            cues.push(Cue {
                occurrences: smallvec::smallvec![Occurrence { id: row.id, delay: Duration::ZERO }],
                position: row.position.as_secs_f64(),
                mode: row.mode,
                font_size: row.font_size,
                color: row.color,
                colorful: row.colorful,
                parts: row.parts().collect(),
                advanced: row.advanced.clone(),
                own,
            });
        }
        self.cues = Arc::new(cues);
    }

    fn style(&self, fullscreen: bool) -> Style {
        let prefs = &self.prefs;
        Style {
            font_size: f32::from(if fullscreen {
                self.numeric(Numeric::FullscreenSize, prefs.fullscreen_font_size)
            } else {
                self.numeric(Numeric::WindowSize, prefs.font_size)
            }),
            font_weight: prefs.font_weight,
            outline: f32::from(prefs.outline) / 10.,
            line_height: f32::from(prefs.line_height) / 10.,
            opacity: f32::from(self.numeric(Numeric::Opacity, prefs.opacity)) / 100.,
            area: f32::from(self.numeric(Numeric::Area, prefs.area)) / 100.,
            scroll_duration: f32::from(self.numeric(Numeric::ScrollDuration, prefs.scroll_duration))
                / 10.,
            fixed_duration: f32::from(prefs.fixed_duration) / 10.,
            massive: prefs.massive,
            fixed_to_scroll: prefs.fixed_to_scroll,
            fixed_speed: prefs.fixed_speed,
        }
    }
}

impl DetailView {
    #[cfg(feature = "memory-soak")]
    pub fn playing_sample(&self, cid: NonZeroU64, cx: &App) -> bool {
        self.danmaku.video.as_ref().is_some_and(|video| video.cid == cid)
            && !self.danmaku.cues.is_empty()
            && !self.frame.read(cx).waiting_for_first_paint()
            && matches!(&self.playback, Playback::Active { status, .. }
                if status.phase == Phase::Playing && status.position >= 0.25)
    }

    pub(super) fn cloud_rules_changed(&mut self, cx: &mut Context<Self>) {
        let rules = &cx.global::<RuleSync>().rules;
        match (&self.danmaku.filter.cloud, rules) {
            (None, None) => return,
            (Some(old), Some(new)) if old.data.rules == new.data.rules => return,
            _ => {}
        }
        self.danmaku.filter.local = Matcher::local(&self.danmaku.prefs.rules, rules.as_deref());
        self.danmaku.filter.cloud = rules.clone();
        self.danmaku.rebuild_cues();
        self.danmaku.clear_overlay(cx);
        cx.notify();
    }

    pub fn sync_danmaku_preferences(&mut self, prefs: &Prefs, cx: &mut Context<Self>) {
        if self.danmaku.prefs != *prefs {
            self.set_danmaku_preferences(prefs.clone(), None, cx);
        }
    }

    pub fn set_danmaku_preferences(
        &mut self,
        prefs: Prefs,
        error: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let previous_enabled = self.danmaku.prefs.enabled;
        let previous_avoid_subjects = self.danmaku.avoid_subjects();
        self.danmaku.set_prefs(prefs, error);
        if previous_enabled && !self.danmaku.prefs.enabled {
            self.danmaku.clear_overlay(cx);
        }
        if self.danmaku.prefs.enabled
            && (!previous_enabled || (self.danmaku.avoid_subjects() && !previous_avoid_subjects))
        {
            self.update_danmaku(cx);
        }
        cx.notify();
    }

    #[cfg(feature = "memory-soak")]
    pub fn sample_danmaku(
        &self,
        interval: &std::ops::Range<f64>,
        cx: &App,
    ) -> (bool, usize, Option<f64>, usize) {
        let cues = &self.danmaku.cues;
        let first = cues.partition_point(|cue| cue.position < interval.start);
        let end = cues.partition_point(|cue| cue.position < interval.end);
        (self.danmaku_enabled(), cues.len(), self.danmaku.fps(cx), end - first)
    }

    pub(super) fn danmaku_enabled(&self) -> bool {
        self.danmaku.prefs.enabled
    }

    pub(super) fn toggle_danmaku(&mut self, cx: &mut Context<Self>) {
        cx.emit(DanmakuPreferences::Toggle);
    }

    fn bind_danmaku(&mut self, cx: &mut Context<Self>) -> Option<Video> {
        if !self.playback_kind().supports_danmaku_controls() {
            return None;
        }
        let Load::Ready(video) = &self.detail else {
            return None;
        };
        let start = video.start.as_ref().ok()?;
        let video = Video {
            bvid: video.detail.bvid.clone(),
            aid: video.detail.aid(),
            cid: self.interaction.active_cid().unwrap_or(start.cid),
        };
        if self.danmaku.video.as_ref() != Some(&video) {
            self.danmaku.reset(cx);
            if self.danmaku.quick.as_ref().is_some_and(|quick| quick.video != video) {
                self.danmaku.quick = None;
            }
            self.danmaku.video = Some(video.clone());
            if self.playback_kind().supports_online_danmaku() {
                RuleSync::on_video(cx);
                self.danmaku.refresh_account(&self.api);
            }
        }
        Some(video)
    }

    fn danmaku_quick_mut(&mut self, cx: &mut Context<Self>) -> Option<&mut QuickSettings> {
        let video = self.bind_danmaku(cx)?;
        Some(self.danmaku.quick.get_or_insert_with(|| QuickSettings::new(video)))
    }

    pub(super) fn prefetch_danmaku_target(&mut self, position: Duration, cx: &mut Context<Self>) {
        if self.playback_kind().supports_online_danmaku()
            && !self.media.audio_only
            && self.danmaku.prefs.enabled
            && matches!(&self.detail, Load::Ready(video) if !video.detail.interactive)
            && self.bind_danmaku(cx).is_some()
            && !self.danmaku.has_closed_danmaku()
        {
            self.fetch_danmaku_segment(segment_index(position), SegmentRequest::Prefetch, cx);
        }
    }

    pub(super) fn start_danmaku(&mut self, position: Duration, cx: &mut Context<Self>) {
        if self.bind_danmaku(cx).is_some() {
            if self.playback_kind().uses_cached_danmaku() {
                if self.danmaku.cached_count.is_none() && self.danmaku.index_request.is_none() {
                    self.load_cached_danmaku(cx);
                }
            } else if self.sidebar_tab == Some(super::episodes::SidebarTab::Danmaku)
                && self.danmaku.list.is_none()
            {
                self.open_danmaku_list(segment_index(position), cx);
            }
            if self.danmaku.prefs.enabled {
                self.danmaku_at(position, None, cx);
            }
        }
    }

    pub(super) fn load_cached_danmaku(&mut self, cx: &mut Context<Self>) {
        if !self.playback_kind().uses_cached_danmaku() || self.bind_danmaku(cx).is_none() {
            return;
        }
        let Some(entry) = self.cached_entry(cx).cloned() else {
            return;
        };
        let app = ui_core::services::application(cx);
        let task = cx.spawn(async move |this, cx| {
            let pages = cx
                .background_executor()
                .spawn(async move {
                    let mut pages = BTreeMap::<u64, Vec<Danmaku>>::new();
                    if let Some(segment) = app
                        .offline()
                        .danmaku(&entry)
                        .ok()
                        .and_then(|data| app.danmaku().decode_danmaku_segment(&data).ok())
                    {
                        for row in segment.comments {
                            pages.entry(segment_index(row.position)).or_default().push(row);
                        }
                    }
                    pages
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.danmaku.index_request.take();
                view.danmaku.cached_count = Some(pages.values().map(Vec::len).sum());
                view.danmaku.pages = pages
                    .into_iter()
                    .map(|(index, rows)| {
                        (
                            index,
                            PageData {
                                rows: Arc::new(rows),
                                closed: false,
                                fetch: Fetch::Ready,
                            },
                        )
                    })
                    .collect();
                view.danmaku.rebuild_cues();
                cx.notify();
            });
        });
        self.danmaku.index_request = Some(task);
    }

    pub(super) fn refresh_playback_danmaku(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Playback::Active { status, .. } = &self.playback else {
            return false;
        };
        let clock = status.danmaku_clock;
        let page = self.danmaku.timeline_page;
        self.update_danmaku(cx);
        self.danmaku
            .overlay
            .update(cx, |overlay, cx| overlay.set_video_clock(clock, window, cx));
        page != self.danmaku.timeline_page
    }

    pub(super) fn update_danmaku(&mut self, cx: &mut Context<Self>) {
        if self.media.audio_only || !self.danmaku.prefs.enabled || self.danmaku.has_closed_danmaku() {
            return;
        }
        if let Playback::Active { status, progress: Progress::Following, .. } = &self.playback
            && let Some(position) = status.confirmed_position
        {
            self.danmaku_at(position, Duration::try_from_secs_f64(status.duration).ok(), cx);
        }
    }

    fn danmaku_at(&mut self, position: Duration, duration: Option<Duration>, cx: &mut Context<Self>) {
        let index = segment_index(position);
        if self.danmaku.timeline_page.replace(index) != Some(index) {
            self.danmaku.rebuild_cues();
        }
        if !self.playback_kind().supports_online_danmaku() {
            return;
        }
        self.update_danmaku_mask(position, cx);
        self.fetch_danmaku_segment(index, SegmentRequest::Load, cx);
        let offset = position.as_secs() % SEGMENT_SECONDS;
        if index > 1 && offset < 30 {
            self.fetch_danmaku_segment(index - 1, SegmentRequest::Load, cx);
        }
        if offset >= SEGMENT_SECONDS - 15
            && duration.is_some_and(|duration| duration > Duration::from_secs(index * SEGMENT_SECONDS))
        {
            self.fetch_danmaku_segment(index + 1, SegmentRequest::Load, cx);
        }
    }

    fn fetch_danmaku_segment(&mut self, index: u64, request: SegmentRequest, cx: &mut Context<Self>) {
        if !self.playback_kind().supports_online_danmaku() {
            return;
        }
        let Some(video) = self.danmaku.video.clone() else {
            return;
        };
        let prefetch = request == SegmentRequest::Prefetch;
        let page = self.danmaku.pages.entry(index).or_default();
        match &mut page.fetch {
            Fetch::Loading { demanded, .. } => {
                *demanded |= !prefetch;
                return;
            }
            Fetch::Idle => {}
            Fetch::Failed { prefetch: true, .. } if !prefetch => {}
            _ if request == SegmentRequest::Refresh => {}
            _ => return,
        }
        let cookie = self.danmaku.account.as_ref().ok().and_then(Account::cookie);
        let api = self.api.clone();
        let task = cx.spawn(async move |view, cx| {
            let result = cx
                .background_executor()
                .spawn_read(Priority::page(prefetch), async move {
                    api.danmaku()
                        .danmaku_segment(&video.bvid, video.cid, index, cookie.as_ref())
                })
                .await;
            let _ = view.update(cx, |view, cx| {
                let state = &mut view.danmaku;
                let Some(page) = state.pages.get_mut(&index) else {
                    return;
                };
                let retry = prefetch
                    && result.is_err()
                    && matches!(page.fetch, Fetch::Loading { demanded: true, .. });
                page.fetch = match result {
                    Ok(Some(segment)) => {
                        let mut rows = segment.comments;
                        rows.retain(|row| !state.recalled.contains(&row.id));
                        let mut seen: HashSet<_> = rows.iter().map(|row| row.id).collect();
                        rows.extend(
                            state
                                .sent
                                .values()
                                .filter(|row| {
                                    segment_index(row.position) == index && seen.insert(row.id)
                                })
                                .cloned(),
                        );
                        rows.sort_by_key(|row| row.position);
                        page.rows = Arc::new(rows);
                        page.closed = segment.closed;
                        Fetch::Ready
                    }
                    Ok(None) => Fetch::Ready,
                    Err(_) => Fetch::Failed { prefetch },
                };
                if retry {
                    view.fetch_danmaku_segment(index, SegmentRequest::Load, cx);
                    return;
                }
                if state.timeline_page.is_some_and(|page| page.abs_diff(index) <= 1) {
                    state.rebuild_cues();
                }
                cx.notify();
            });
        });
        page.fetch = Fetch::Loading { _task: task, demanded: !prefetch };
        cx.notify();
    }

    fn fetch_danmaku_index(&mut self, refresh: bool, cx: &mut Context<Self>) {
        if !self.playback_kind().supports_online_danmaku()
            || self.danmaku.index_request.is_some()
            || (!refresh && self.danmaku.index.is_some())
        {
            return;
        }
        let Some(video) = self.danmaku.video.clone() else {
            return;
        };
        let Some(aid) = video.aid else { return };
        let cookie = self.danmaku.account.as_ref().ok().and_then(Account::cookie);
        let api = self.api.clone();
        self.danmaku.index_request = Some(cx.spawn(async move |view, cx| {
            let result = cx
                .background_executor()
                .spawn_read(Priority::Interactive, async move {
                    api.danmaku()
                        .danmaku_index(&video.bvid, aid, video.cid, cookie.as_ref())
                })
                .await;
            let _ = view.update(cx, |view, cx| {
                view.danmaku.index_request.take();
                view.danmaku.index = Some(result.into());
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn danmaku_interaction(owner: WeakEntity<Self>) -> VideoInteraction {
        let player = owner.clone();
        VideoInteraction {
            actions: Rc::new(move |id, cx| {
                let owner = owner.upgrade()?;
                Some(
                    owner
                        .read(cx)
                        .danmaku_hover_actions(id, owner.downgrade(), cx)
                        .into_any_element(),
                )
            }),
            jump: Rc::new(move |id, seconds, window, cx| {
                let _ = player.update(cx, |view, cx| {
                    let target = seconds as f64;
                    if !view.controls_locked(window)
                        && view.hovered_danmaku(id, cx).is_some()
                        && matches!(&view.playback, Playback::Active { status, .. } if target < status.duration)
                    {
                        view.pending_stage_click = None;
                        view.seek_to(target);
                        cx.notify();
                    }
                });
            }),
        }
    }

    pub(super) fn danmaku_overlay(
        &self,
        status: &Status,
        progress: &Progress,
        fullscreen: bool,
        picture: Size<Pixels>,
        interaction: Option<WeakEntity<Self>>,
        cx: &App,
    ) -> Option<impl IntoElement + use<>> {
        let state = &self.danmaku;
        let overlay = state.overlay.read(cx);
        let visible = status.confirmed_position.is_some()
            && state.prefs.enabled
            && !state.has_closed_danmaku()
            && !state.cues.is_empty()
            && !matches!(progress, Progress::Seeking { .. })
            && status.phase != Phase::Ended;
        let interaction = interaction.filter(|_| state.prefs.hover_actions);
        if !visible {
            overlay.clear();
        } else if interaction.is_none() {
            overlay.clear_hover();
        }
        visible.then(|| {
            ViewElement::new(VideoOverlay {
                overlay: state.overlay.clone(),
                cues: state.cues.clone(),
                style: state.style(fullscreen),
                timeline: Timeline::Video {
                    duration: status.duration,
                    picture,
                    seek_revision: status.seek_revision,
                    interaction: interaction.map(|owner| Self::danmaku_interaction(owner)),
                    mask: state.avoid_subjects().then(|| VideoMask {
                        segments: state.mask.segments(),
                        rotation: self.video_options().rotation,
                    }),
                },
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saving_quick_settings_only_updates_edited_defaults_and_clears_the_draft() {
        let mut prefs = Prefs {
            fullscreen_font_size: 30,
            blocked: [BlockType::Top, BlockType::Advanced].into(),
            rules: vec![Rule::Keyword("剧透".into())],
            ..Prefs::default()
        };
        let mut changes = DefaultChanges {
            numeric: [(Numeric::Opacity, 75), (Numeric::WindowSize, prefs.font_size)].into(),
            blocked: [(BlockType::Top, false), (BlockType::Bottom, true)].into(),
            merge: Some(true),
            avoid_subjects: Some(false),
        };

        changes.retain_differences(&prefs);
        prefs.font_size = 24;
        prefs.avoid_subjects = true;
        DanmakuPreferences::SaveDefaults(changes.clone()).apply(&mut prefs);

        assert_eq!(prefs.opacity, 75);
        assert_eq!(prefs.font_size, 24);
        assert_eq!(prefs.fullscreen_font_size, 30);
        assert_eq!(prefs.blocked, [BlockType::Bottom, BlockType::Advanced].into());
        assert_eq!(prefs.rules, vec![Rule::Keyword("剧透".into())]);
        assert!(prefs.merge);
        assert!(prefs.avoid_subjects);
        changes.retain_differences(&prefs);
        assert!(changes.is_empty());
    }
}
