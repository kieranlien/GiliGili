use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use app_core::feed::Source;
use gpui_kit::{
    App, Context, Entity, EntityInputHandler, EventEmitter, FocusHandle, Focusable, IntoElement, Render,
    ScrollAnchor, ScrollHandle, Subscription, Window,
    base::input::{InputEvent, InputState},
    div,
    prelude::*,
};
use ui_account::AccountView;
use ui_core::{
    accounts::AccountChanges, incognito::Incognito, playback::CdnSample,
    preferences::changes::DataRestored,
};
use ui_kit::ui::{Palette, wallpaper::PreparedWallpaper};

use crate::{
    CurrentSettings, DataSettings, FavoritePicker, MessageSettings, Section, PlaybackPanel, Settings,
    cdn::CdnSettings, danmaku::RuleEditor, feed::FeedSettings, keywords::PreferenceKeywords,
    maintenance::MaintenanceSettings, search::SearchSettings, segments::SegmentSettings,
    shortcuts::ShortcutEditor, sponsor, updates::AppUpdate,
};

#[cfg(any(target_os = "linux", windows))]
use crate::desktop;

#[derive(Clone, Copy)]
pub enum SettingsEvent {
    PreviewToolbarHeight(Option<u8>),
    SelectSection(Section),
    OpenShortcutSearch,
    OpenBlacklist,
    SetIncognito(Incognito),
    ChooseRecommendationSource(Option<Source>),
    OpenDetail(crate::SettingsDetail),
    Breadcrumb(crate::SettingsBreadcrumb),
}

type SaveSettings = dyn Fn(Settings, &mut Window, &mut App) -> Result<Settings, String>;

pub struct SettingsPersistence {
    save: Box<SaveSettings>,
    pub(crate) publish: fn(Settings, &mut App),
}

impl SettingsPersistence {
    pub fn new(
        save: impl Fn(Settings, &mut Window, &mut App) -> Result<Settings, String> + 'static,
        publish: fn(Settings, &mut App),
    ) -> Self {
        Self { save: Box::new(save), publish }
    }
}

pub struct SettingsVisit {
    pub(crate) section: Cell<Section>,
    pub(crate) detail: Cell<Option<crate::SettingsDetail>>,
    pub(crate) detail_scroll: ScrollHandle,
    search_open: Cell<bool>,
    search_trigger: FocusHandle,
    pub(crate) input: Entity<InputState>,
    pub(crate) playback: Entity<PlaybackPanel>,
    pub(crate) scroll: ScrollHandle,
    group_anchor: RefCell<Option<(crate::Card, ScrollAnchor)>>,
    _input_events: Subscription,
}

impl SettingsVisit {
    pub fn new<V: 'static>(
        section: Section,
        scroll: ScrollHandle,
        window: &mut Window,
        cx: &mut Context<V>,
    ) -> Rc<Self> {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("搜索设置"));
        let input_events = cx.subscribe(&input, {
            let scroll = scroll.clone();
            move |_, _, event, cx| {
                if matches!(event, InputEvent::Change) {
                    scroll.set_offset(Default::default());
                    cx.notify();
                }
            }
        });
        Rc::new(Self {
            section: Cell::new(section),
            detail: Cell::new(None),
            detail_scroll: ScrollHandle::new(),
            search_open: Cell::new(false),
            search_trigger: cx.focus_handle().tab_stop(true),
            input,
            playback: cx.new(|_| PlaybackPanel::default()),
            scroll,
            group_anchor: RefCell::default(),
            _input_events: input_events,
        })
    }

    pub fn follow_breadcrumb(
        &self,
        target: crate::SettingsBreadcrumb,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.reset_search(window, cx);
        if let crate::SettingsBreadcrumb::Group(detail) = target {
            let anchor = ScrollAnchor::for_handle(self.scroll.clone());
            anchor.scroll_to(window, cx);
            self.group_anchor.replace(Some((detail.parent(), anchor)));
            window.on_next_frame(|window, _| window.refresh());
        }
    }

    pub(super) fn anchor_for(&self, card: crate::Card) -> Option<ScrollAnchor> {
        self.group_anchor
            .borrow()
            .as_ref()
            .filter(|(target, _)| *target == card)
            .map(|(_, anchor)| anchor.clone())
    }

    pub fn search_text(&self, cx: &App) -> String {
        self.input.read(cx).value().to_string()
    }

    pub fn restore_search(&self, text: String, window: &mut Window, cx: &mut App) {
        self.search_open.set(!text.is_empty());
        self.input.update(cx, |input, cx| input.set_value(text, window, cx));
    }

    pub fn reset_search(&self, window: &mut Window, cx: &mut App) {
        self.group_anchor.take();
        self.search_open.set(false);
        if !self.input.read(cx).value().is_empty() {
            self.input.update(cx, |input, cx| input.set_value("", window, cx));
        }
        self.scroll.set_offset(Default::default());
    }

    pub fn close_search(&self, window: &mut Window, cx: &mut App) -> bool {
        if self.detail.get().is_some() || !self.search_open.get() {
            return false;
        }
        self.reset_search(window, cx);
        window.focus(&self.search_trigger, cx);
        true
    }

    pub fn escape_search_input(&self, window: &mut Window, cx: &mut App) -> bool {
        if self.detail.get().is_some()
            || !self.search_open.get()
            || !self.input.read(cx).focus_handle(cx).is_focused(window)
        {
            return false;
        }
        if self.input.read(cx).is_composing() {
            self.input.update(cx, |input, cx| input.unmark_text(window, cx));
            return true;
        }
        self.close_search(window, cx)
    }

    pub fn search_trigger(&self) -> &FocusHandle {
        &self.search_trigger
    }

    pub fn search_input(&self) -> Option<&Entity<InputState>> {
        (self.detail.get().is_none() && self.search_open.get()).then_some(&self.input)
    }

    pub fn focus_search(&self, window: &mut Window, cx: &mut App) {
        self.search_open.set(true);
        self.input.update(cx, |input, cx| input.focus(window, cx));
    }
}

pub struct SettingsView {
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    pub(super) uninstall: Option<Entity<crate::uninstall::Uninstall>>,
    focus: FocusHandle,
    pub(crate) active: Option<Rc<SettingsVisit>>,
    width: f32,
    pub(crate) settings: Settings,
    pub(crate) toolbar_height: Entity<gpui_kit::base::slider::SliderState>,
    pub(crate) settings_error: Option<String>,
    pub(crate) persistence: SettingsPersistence,
    pub(crate) account_view: Entity<AccountView>,
    pub(crate) cloud_privacy: Entity<crate::privacy::CloudPrivacy>,
    pub(crate) message_settings: Entity<MessageSettings>,
    pub(crate) custom_density: bool,
    pub(crate) wallpaper: crate::appearance::WallpaperEditor,
    pub(crate) theme_editor: Option<crate::appearance::ThemeEditor>,
    pub(crate) shortcut_editor: ShortcutEditor,
    pub(crate) data_settings: DataSettings,
    pub(super) interpolation: crate::media::InterpolationSettings,
    pub(crate) player_rate_input: Entity<InputState>,
    pub(crate) subtitle_fullscreen_preview: bool,
    pub(crate) danmaku_rule_editor: RuleEditor,
    pub(crate) cdn_settings: CdnSettings,
    pub(crate) maintenance: MaintenanceSettings,
    pub(crate) error_log: crate::diagnostics::ErrorLog,
    pub(crate) favorite_picker: FavoritePicker,
    pub(crate) comment_keywords: PreferenceKeywords,
    pub(crate) dynamic_keywords: PreferenceKeywords,
    pub(crate) feed_settings: FeedSettings,
    pub(crate) search_settings: SearchSettings,
    pub(crate) segment_settings: SegmentSettings,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<SettingsEvent> for SettingsView {}

impl Focusable for SettingsView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_theme_editor(window, cx);
        let Some(active) = &self.active else {
            return div().into_any_element();
        };
        let palette = Palette::current(window, cx);
        self.wallpaper.sync_opacity_slider(palette, window, cx);
        self.settings_page(active, self.width, palette, cx).into_any_element()
    }
}

impl SettingsView {
    pub fn new(
        settings_error: Option<String>,
        wallpaper: Option<async_channel::Receiver<PreparedWallpaper>>,
        account_view: Entity<AccountView>,
        persistence: SettingsPersistence,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let settings = cx.global::<CurrentSettings>().0.clone();
        let message_settings = cx.new(|cx| MessageSettings::new(window, cx));
        let cloud_privacy = cx.new(|_| crate::privacy::CloudPrivacy::new(account_view.clone()));
        use gpui_kit::base::slider::{SliderEvent, SliderState};
        use platform::desktop::WindowPrefs;
        let range = WindowPrefs::TOOLBAR_RANGE;
        let toolbar_height = cx.new(|_| {
            SliderState::new()
                .min(f32::from(*range.start()))
                .max(f32::from(*range.end()))
                .step(1.)
                .default_value(f32::from(settings.window.toolbar_height))
        });
        let subscriptions = vec![
            cx.subscribe_in(&toolbar_height, window, |view, _, event, window, cx| match event {
                SliderEvent::Change(value) => {
                    cx.emit(SettingsEvent::PreviewToolbarHeight(Some(value.end().round() as u8)));
                    cx.notify();
                }
                SliderEvent::Release(value) => {
                    view.set_toolbar_height(value.end().round() as u8, window, cx);
                    cx.emit(SettingsEvent::PreviewToolbarHeight(None));
                }
            }),
            cx.subscribe(&cloud_privacy, |_, _, detail, cx| cx.emit(*detail)),
            cx.subscribe(&message_settings, |_, _, detail, cx| cx.emit(*detail)),
            cx.observe_global_in::<CurrentSettings>(window, Self::settings_synced),
            cx.on_release(|view, cx| view.wallpaper.clear_images(cx)),
            cx.observe_global_in::<DataRestored>(window, Self::data_restored),
            cx.observe_global_in::<AccountChanges>(window, |view, window, cx| {
                view.favorite_picker = FavoritePicker::default();
                view.message_settings
                    .update(cx, |settings, cx| settings.refresh_account(window, cx));
                view.cloud_privacy.update(cx, |_, cx| cx.notify());
                cx.notify();
            }),
            cx.observe_global_in::<ui_core::danmaku::RuleSync>(window, Self::sync_rule_lists),
            cx.observe_global::<AppUpdate>(|_, cx| cx.notify()),
            cx.observe(&sponsor::connection(cx), |_, _, cx| cx.notify()),
            #[cfg(any(target_os = "linux", windows))]
            cx.observe_global::<desktop::VideoAssociation>(|_, cx| cx.notify()),
        ];
        Self {
            #[cfg(any(target_os = "linux", target_os = "macos", windows))]
            uninstall: None,
            focus: cx.focus_handle(),
            active: None,
            width: f32::from(window.viewport_size().width),
            settings_error,
            persistence,
            cloud_privacy,
            account_view,
            message_settings,
            custom_density: false,
            toolbar_height,
            wallpaper: crate::appearance::WallpaperEditor::new(
                settings.wallpaper.clone(),
                wallpaper,
                window,
                cx,
            ),
            theme_editor: None,
            shortcut_editor: ShortcutEditor::new(window, cx),
            interpolation: Default::default(),
            data_settings: DataSettings::new(&settings.webdav.prefs, window, cx),
            player_rate_input: cx.new(|cx| InputState::new(window, cx).placeholder("如 1.3")),
            subtitle_fullscreen_preview: false,
            danmaku_rule_editor: RuleEditor::default(),
            cdn_settings: CdnSettings::new(window, cx),
            maintenance: MaintenanceSettings::new(&settings, window, cx),
            error_log: Default::default(),
            favorite_picker: FavoritePicker::default(),
            comment_keywords: PreferenceKeywords::new(
                |settings| &mut settings.comments.keywords,
                window,
                cx,
            ),
            dynamic_keywords: PreferenceKeywords::new(
                |settings| &mut settings.dynamics.keywords,
                window,
                cx,
            ),
            feed_settings: FeedSettings::new(&settings.feed.filters, window, cx),
            search_settings: SearchSettings::new(cx),
            segment_settings: SegmentSettings::new(&settings.segments, window, cx),
            settings,
            _subscriptions: subscriptions,
        }
    }

    pub fn activate(
        &mut self,
        section: Section,
        visit: Rc<SettingsVisit>,
        detail: Option<crate::SettingsDetail>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        #[cfg(windows)]
        crate::desktop_shortcut::refresh_on_entry(section, cx);
        if visit.section.replace(section) != section {
            self.theme_editor = None;
            visit.reset_search(window, cx);
        }
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        if detail == Some(crate::SettingsDetail::Uninstall)
            && !self.uninstall.as_ref().is_some_and(|view| view.read(cx).starting())
        {
            self.uninstall =
                platform::uninstall::Target::detect().map(|target| crate::uninstall::load(target, cx));
        }
        if detail == Some(crate::SettingsDetail::ErrorLog) {
            self.show_error_log(window, cx);
        }
        let previous = visit.detail.replace(detail);
        if previous != detail {
            visit.detail_scroll.set_offset(Default::default());
        }
        self.cloud_privacy.update(cx, |view, cx| {
            view.editing = detail == Some(crate::SettingsDetail::Privacy);
            cx.notify()
        });
        self.message_settings.update(cx, |view, cx| {
            view.panel = match detail {
                Some(crate::SettingsDetail::Messages(panel)) => Some(panel),
                _ => None,
            };
            cx.notify()
        });
        self.active = Some(visit);
        self.sync_rule_lists(window, cx);
        if section == Section::Playback || self.interpolation.info.is_none() {
            self.manage_interpolation(media_core::playback::interpolation::ComponentAction::Inspect, cx);
        }
        if section == Section::Playback || detail == Some(crate::SettingsDetail::Sponsor) {
            self.recheck_sponsor_server(cx);
        }
        #[cfg(any(target_os = "linux", windows))]
        if desktop::can_register_associations() {
            desktop::VideoAssociation::ensure_loaded(cx);
        }
        cx.notify();
    }

    pub fn deactivate(&mut self) {
        self.active = None;
        self.theme_editor = None;
        self.shortcut_editor.cancel_capture();
    }

    pub fn set_width(&mut self, width: f32, cx: &mut Context<Self>) {
        if self.width != width {
            self.width = width;
            cx.notify();
        }
    }

    pub fn set_cdn_sample(&mut self, sample: CdnSample) {
        self.cdn_settings.sample(sample);
    }

    pub fn error(&self) -> Option<&str> {
        self.settings_error.as_deref()
    }

    pub fn set_error(&mut self, error: Option<String>, cx: &mut Context<Self>) {
        self.settings_error = error;
        cx.notify();
    }

    pub(crate) fn edit_settings(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        edit: impl FnOnce(&mut Settings),
    ) {
        if let Err(error) = self.try_edit_settings(window, cx, edit) {
            self.settings_error = Some(error);
        }
        cx.notify();
    }

    pub(crate) fn try_edit_settings(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        edit: impl FnOnce(&mut Settings),
    ) -> Result<(), String> {
        let mut next = cx.global::<CurrentSettings>().0.clone();
        edit(&mut next);
        self.settings = (self.persistence.save)(next, window, cx)?;
        self.settings_error = None;
        Ok(())
    }

    pub(crate) fn set_toolbar_height(
        &mut self,
        height: u8,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.settings.window.toolbar_height != height {
            self.edit_settings(window, cx, |settings| settings.window.toolbar_height = height);
        }
        self.sync_toolbar_height(window, cx);
    }

    fn sync_toolbar_height(&self, window: &mut Window, cx: &mut Context<Self>) {
        let height = f32::from(self.settings.window.toolbar_height);
        if self.toolbar_height.read(cx).value().end() != height {
            self.toolbar_height
                .update(cx, |slider, cx| slider.set_value(height, window, cx));
        }
    }

    fn settings_synced(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let settings = &cx.global::<CurrentSettings>().0;
        if self.settings.webdav.prefs != settings.webdav.prefs {
            self.data_settings.clear_webdav_feedback();
        }
        self.danmaku_rule_editor.discard_stale(&settings.danmaku.rules);
        let height_changed = self.settings.window.toolbar_height != settings.window.toolbar_height;
        self.settings = settings.clone();
        self.sync_rule_lists(window, cx);
        if height_changed {
            self.sync_toolbar_height(window, cx);
        }
        if self.wallpaper_changed() {
            self.sync_wallpaper(window, cx);
        }
        cx.notify();
    }

    fn data_restored(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let restored = *cx.global::<DataRestored>();
        if restored.settings {
            self.theme_editor = None;
            self.settings = cx.global::<CurrentSettings>().0.clone();
            self.sync_toolbar_height(window, cx);
            self.settings_error = None;
            self.danmaku_rule_editor = RuleEditor::default();
            self.sync_rule_lists(window, cx);
            let settings = &self.settings;
            self.data_settings.sync(&settings.webdav.prefs, window, cx);
            self.maintenance = MaintenanceSettings::new(settings, window, cx);
            self.segment_settings = SegmentSettings::new(&settings.segments, window, cx);
            self.feed_settings = FeedSettings::new(&settings.feed.filters, window, cx);
            self.comment_keywords.clear(window, cx);
            self.dynamic_keywords.clear(window, cx);
        }
        if restored.accounts {
            self.favorite_picker = FavoritePicker::default();
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{TestAppContext, TestDispatcher};

    #[test]
    fn title_search_restores_query_and_returns_focus_without_changing_the_active_tab() {
        let mut app = TestAppContext::build(TestDispatcher::new(0), None);
        app.update(gpui_kit::init);
        let cx = app.add_empty_window();
        cx.update(|window, cx| {
            let owner = cx.new(|_| ());
            let visit = owner.update(cx, |_, cx| {
                SettingsVisit::new(Section::Shortcuts, ScrollHandle::new(), window, cx)
            });
            assert!(visit.search_input().is_none());
            visit.focus_search(window, cx);
            assert!(visit.input.read(cx).focus_handle(cx).is_focused(window));
            visit.restore_search("字幕".into(), window, cx);
            assert!(visit.search_input().is_some());
            assert_eq!(visit.search_text(cx), "字幕");
            visit.detail.set(Some(crate::SettingsDetail::Privacy));
            assert!(visit.search_input().is_none());
            assert!(!visit.close_search(window, cx));
            visit.detail.set(None);
            assert!(visit.search_input().is_some());
            assert_eq!(visit.search_text(cx), "字幕");
            assert!(visit.escape_search_input(window, cx));
            assert!(visit.search_trigger().is_focused(window));
            assert!(visit.search_input().is_none());
            assert_eq!(visit.search_text(cx), "");
            assert_eq!(visit.section.get(), Section::Shortcuts);
            assert!(!visit.close_search(window, cx));
        });
    }
}
