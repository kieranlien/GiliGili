use ui_core::shortcuts::{
    DISMISS, FIXED, FixedScope, GridCommand, PLAYER_GROUPS, Shortcut, ShortcutBindings, ShortcutSpec,
    application_shortcuts, canonical_key, display_key, player_shortcuts,
};

use std::collections::BTreeMap;

use gpui_kit::{
    AnyElement, App, Context, Div, Entity, FocusHandle, Keystroke, OperatingSystem, Subscription,
    Window,
    assets::IconName,
    base::{
        Button as KeyButton,
        input::{InputEvent, InputState},
    },
    component::{
        ActiveTheme, Disableable, Icon, Sizable,
        button::{Button, ButtonVariants},
    },
    div,
    prelude::*,
    rems, rgb, transparent_black,
};

use crate::{
    CurrentSettings, SettingsView,
    ui::{
        Palette,
        settings::{CONTROL_RADIUS, SECTION_GAP, SettingRow, hint, inset_input, section},
    },
};

use super::controls::segmented_control;
use ui_kit::ui::keycaps::{Keycaps, caps_text, key_name, keycaps, range_caps, render_caps, sequence_caps};

const SHORTCUT_ROW: &str = "shortcut-row";

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Scope {
    #[default]
    All,
    Player,
    PlaybackPage,
    Application,
    Navigation,
}

impl Scope {
    const ALL: [(Self, &'static str); 5] = [
        (Self::All, "全部"),
        (Self::Player, "播放器"),
        (Self::PlaybackPage, Group::PlaybackPage.label()),
        (Self::Application, "应用"),
        (Self::Navigation, "内置导航"),
    ];

    fn groups(self) -> impl Iterator<Item = Group> {
        Group::all().filter(move |group| self == Self::All || self == group.scope())
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Group {
    Player(usize),
    PlaybackPage,
    Application,
    Navigation,
}

impl Group {
    fn all() -> impl Iterator<Item = Self> {
        (0..PLAYER_GROUPS.len()).map(Self::Player).chain([
            Self::PlaybackPage,
            Self::Application,
            Self::Navigation,
        ])
    }

    fn scope(self) -> Scope {
        match self {
            Self::Player(_) => Scope::Player,
            Self::PlaybackPage => Scope::PlaybackPage,
            Self::Application => Scope::Application,
            Self::Navigation => Scope::Navigation,
        }
    }

    pub(super) const fn label(self) -> &'static str {
        match self {
            Self::Player(index) => PLAYER_GROUPS[index].0,
            Self::PlaybackPage => "播放页",
            Self::Application => "应用与窗口",
            Self::Navigation => "内置导航",
        }
    }
}

pub(crate) struct ShortcutEditor {
    search: Entity<InputState>,
    scope: Scope,

    focus: BTreeMap<Shortcut, FocusHandle>,
    capture: Option<Capture>,
    _search: Subscription,
}

struct Capture {
    action: Shortcut,
    error: Option<String>,
    _keyboard: Subscription,
    _blur: Subscription,
}

impl ShortcutEditor {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<SettingsView>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("搜索操作名或快捷键…"));
        let search_events = cx.subscribe(&search, |view, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                view.reset_shortcut_scroll();
                cx.notify();
            }
        });
        Self {
            search,
            scope: Scope::All,

            focus: player_shortcuts()
                .chain(application_shortcuts())
                .map(|(action, _, _)| (action, cx.focus_handle().tab_stop(true)))
                .collect(),
            capture: None,
            _search: search_events,
        }
    }

    pub(crate) fn cancel_capture(&mut self) {
        self.capture = None;
    }

    fn is_filtering(&self, cx: &App) -> bool {
        !self.search.read(cx).value().trim().is_empty()
    }
}

impl SettingsView {
    pub fn focus_shortcut_search(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.shortcut_editor
            .search
            .update(cx, |input, cx| input.focus(window, cx));
    }

    fn reset_shortcut_scroll(&self) {
        if let Some(active) = &self.active {
            active.scroll.set_offset(Default::default());
        }
    }

    pub(super) fn shortcut_toolbar(&self, width: f32, palette: Palette, cx: &Context<Self>) -> Div {
        let editor = &self.shortcut_editor;
        let search = inset_input(&editor.search, cx)
            .w_full()
            .cleanable(true)
            .accessibility_id("shortcut-search")
            .prefix(
                Icon::new(IconName::Search)
                    .size(rems(1.))
                    .text_color(rgb(palette.muted)),
            );
        let filter = segmented_control(
            "shortcut-scope",
            Scope::ALL.map(|(_, label)| label),
            Scope::ALL.iter().position(|(scope, _)| *scope == editor.scope),
            false,
            cx.listener(|view, &index: &usize, _, cx| {
                let scope = Scope::ALL[index].0;
                if view.shortcut_editor.scope != scope {
                    view.shortcut_editor.scope = scope;
                    view.reset_shortcut_scroll();
                    cx.notify();
                }
            }),
            cx,
        );
        let reset = Button::new("reset-shortcuts")
            .ghost()
            .small()
            .icon(IconName::RefreshCw)
            .label("恢复默认")
            .accessibility_label("恢复全部快捷键默认设置")
            .disabled(self.settings.shortcuts.is_default())
            .on_click(cx.listener(|view, _, window, cx| {
                view.shortcut_editor.cancel_capture();
                view.edit_settings(window, cx, |settings| settings.shortcuts = Default::default());
            }));
        let search = div().flex_1().min_w_0().child(search);
        let row = div().flex().items_center().gap_2().min_w_0();
        if width >= 580. {
            row.child(search).child(filter).child(reset)
        } else {
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(row.child(search).child(reset))
                .child(filter)
        }
    }

    pub(super) fn shortcut_cards(&self, palette: Palette, cx: &Context<Self>) -> Div {
        let editor = &self.shortcut_editor;
        let value = editor.search.read(cx).value();
        let query = Query::new(value.as_ref(), cx.platform_info().os);
        let filtering = editor.is_filtering(cx);
        let sections = editor.scope.groups().filter_map(|group| {
            if filtering {
                return self.shortcut_section(group, self.shortcut_rows(group, &query, palette, cx), cx);
            }
            let count = match group {
                Group::Player(index) => PLAYER_GROUPS[index].1.len(),
                Group::PlaybackPage => FixedRow::PLAYBACK_PAGE.len(),
                Group::Application => application_shortcuts().count(),
                Group::Navigation => FixedRow::NAVIGATION.len(),
            };
            let entry =
                crate::SettingsDetail::Shortcuts(group).entry(hint(format!("{count} 项"), cx), cx);
            Some(div().child(entry))
        });
        if !filtering {
            return section(crate::Card::ShortcutGroups.heading(), None, sections, cx);
        }
        let mut sections = sections.peekable();

        div()
            .flex()
            .flex_col()
            .gap(SECTION_GAP)
            .children(
                self.settings_error
                    .as_ref()
                    .filter(|_| editor.capture.is_none())
                    .map(|error| hint(error.clone(), cx).text_color(rgb(palette.danger.ink))),
            )
            .when(sections.peek().is_none(), |list| list.child(hint("没有匹配的快捷键", cx)))
            .children(sections)
    }

    fn shortcut_rows(
        &self,
        group: Group,
        query: &Query,
        palette: Palette,
        cx: &Context<Self>,
    ) -> Vec<AnyElement> {
        match group {
            Group::Player(index) => {
                self.matching_shortcuts(PLAYER_GROUPS[index].1.iter().copied(), query, palette, cx)
            }
            Group::PlaybackPage => {
                fixed_shortcut_rows(&FixedRow::PLAYBACK_PAGE, &self.settings.shortcuts, query, cx)
            }
            Group::Application => self.matching_shortcuts(application_shortcuts(), query, palette, cx),
            Group::Navigation => {
                fixed_shortcut_rows(&FixedRow::NAVIGATION, &self.settings.shortcuts, query, cx)
            }
        }
    }

    pub(super) fn shortcut_group(&self, group: Group, palette: Palette, cx: &Context<Self>) -> Div {
        let query = Query::new("", cx.platform_info().os);
        self.shortcut_section(group, self.shortcut_rows(group, &query, palette, cx), cx)
            .unwrap_or_else(div)
    }

    fn shortcut_section(&self, group: Group, rows: Vec<AnyElement>, cx: &Context<Self>) -> Option<Div> {
        if rows.is_empty() {
            return None;
        }
        let label = group.label();
        let aside = matches!(group, Group::PlaybackPage | Group::Navigation)
            .then(|| hint("只读", cx).into_any_element());
        Some(section(label, aside, rows, cx))
    }

    fn matching_shortcuts(
        &self,
        specs: impl Iterator<Item = ShortcutSpec>,
        query: &Query,
        palette: Palette,
        cx: &Context<Self>,
    ) -> Vec<AnyElement> {
        specs
            .filter_map(|spec @ (action, label, _)| {
                let caps = query.matching_caps(spec, &self.settings.shortcuts)?;
                Some(self.editable_shortcut(action, label, caps, palette, cx))
            })
            .collect()
    }

    fn editable_shortcut(
        &self,
        action: Shortcut,
        label: &'static str,
        caps: Keycaps,
        palette: Palette,
        cx: &Context<Self>,
    ) -> AnyElement {
        let editor = &self.shortcut_editor;
        let focus = &editor.focus[&action];
        let theme = cx.theme();
        let active = editor.capture.as_ref().filter(|capture| capture.action == action);
        let row = if let Some(capture) = active {
            let backspace = key_name("backspace", cx.platform_info().os == OperatingSystem::Mac);
            SettingRow::new(
                label,
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_end()
                    .gap_1()
                    .child(
                        div()
                            .id(("shortcut-capture", action as usize))
                            .accessibility_id("shortcut-recording")
                            .key_context("Modal")
                            .track_focus(focus)
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_x_2()
                            .gap_y_1()
                            .rounded(CONTROL_RADIUS)
                            .border_1()
                            .border_color(theme.ring)
                            .bg(crate::ui::settings::control_surface(cx))
                            .px_2()
                            .py_1()
                            .text_sm()
                            .child("按下快捷键…")
                            .child(hint(format!("Esc 取消 · {backspace} 解绑"), cx)),
                    )
                    .child(
                        Button::new(("cancel-shortcut", action as usize))
                            .ghost()
                            .small()
                            .icon(IconName::X)
                            .tooltip("取消录制")
                            .accessibility_label("取消录制")
                            .on_click(cx.listener(move |view, _, window, cx| {
                                view.finish_shortcut_capture(action, window, cx);
                            })),
                    ),
            )
            .status(capture.error.as_ref().map(|error| {
                hint(error.clone(), cx)
                    .text_color(rgb(palette.danger.ink))
                    .into_any_element()
            }))
        } else {
            let hover = theme.foreground.alpha(0.065);
            let ring = theme.ring;
            let shortcut = caps_text(&caps);
            SettingRow::new(
                label,
                div()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap_1()
                    .when(self.settings.shortcuts.is_modified(action), |control| {
                        control.child(
                            Button::new(("reset-shortcut", action as usize))
                                .ghost()
                                .small()
                                .icon(IconName::RefreshCw)
                                .tooltip("恢复此项默认快捷键")
                                .accessibility_label(format!("恢复{label}的默认快捷键"))
                                .on_click(cx.listener(move |view, _, window, cx| {
                                    view.edit_settings(window, cx, |settings| {
                                        settings.shortcuts.reset(action);
                                    });
                                    view.focus_shortcut_row(action, window, cx);
                                })),
                        )
                    })
                    .child(
                        KeyButton::new(("record-shortcut", action as usize))
                            .track_focus(focus)
                            .accessibility_label(format!("录制{label}的快捷键，当前 {shortcut}"))
                            .cursor_pointer()
                            .rounded(CONTROL_RADIUS)
                            .border_1()
                            .border_color(transparent_black())
                            .px_1()
                            .py_0p5()
                            .group_hover(SHORTCUT_ROW, move |key| key.bg(hover))
                            .focus_visible(move |key| key.border_color(ring))
                            .child(render_caps(&caps, cx))
                            .on_click(cx.listener(move |view, _, window, cx| {
                                view.start_shortcut_capture(action, window, cx);
                            })),
                    ),
            )
        };
        shortcut_row(row, cx)
            .id(("shortcut-row", action as usize))
            .group(SHORTCUT_ROW)
            .into_any_element()
    }

    fn start_shortcut_capture(&mut self, action: Shortcut, window: &mut Window, cx: &mut Context<Self>) {
        let focus = self.shortcut_editor.focus[&action].clone();
        let handle = window.window_handle();
        let weak = cx.weak_entity();
        let focused = focus.clone();
        let keyboard = cx.intercept_keystrokes(move |event, window, cx| {
            if handle != window.window_handle() || !focused.is_focused(window) {
                return;
            }
            let Some(key) = canonical_key(&event.keystroke) else {
                return;
            };
            if matches!(key.as_str(), "tab" | "shift-tab") {
                return;
            }
            let _ = weak.update(cx, |view, cx| view.capture_shortcut(key, window, cx));
            cx.stop_propagation();
        });
        let blur = cx.on_blur(&focus, window, move |view, _, cx| {
            if view
                .shortcut_editor
                .capture
                .as_ref()
                .is_some_and(|capture| capture.action == action)
            {
                view.shortcut_editor.cancel_capture();
                cx.notify();
            }
        });
        window.focus(&focus, cx);
        self.shortcut_editor.capture = Some(Capture {
            action,
            error: None,
            _keyboard: keyboard,
            _blur: blur,
        });
        cx.notify();
    }

    fn finish_shortcut_capture(
        &mut self,
        action: Shortcut,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.shortcut_editor.cancel_capture();
        self.focus_shortcut_row(action, window, cx);
        cx.notify();
    }

    fn focus_shortcut_row(&self, action: Shortcut, window: &mut Window, cx: &mut Context<Self>) {
        let editor = &self.shortcut_editor;
        let text = editor.search.read(cx).value();
        let query = Query::new(text.as_ref(), cx.platform_info().os);
        let visible = player_shortcuts()
            .chain(application_shortcuts())
            .find(|(shortcut, _, _)| *shortcut == action)
            .is_some_and(|spec| query.matching_caps(spec, &self.settings.shortcuts).is_some());
        if visible {
            window.focus(&editor.focus[&action], cx);
        } else {
            editor.search.update(cx, |input, cx| input.focus(window, cx));
        }
    }

    fn capture_shortcut(&mut self, key: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(capture) = self.shortcut_editor.capture.as_mut() else {
            return;
        };
        let action = capture.action;
        if key == DISMISS {
            self.finish_shortcut_capture(action, window, cx);
            return;
        }

        let unbind = key == "backspace";
        if !unbind && let Some(owner) = cx.global::<CurrentSettings>().0.shortcuts.conflict(action, &key)
        {
            capture.error =
                Some(format!("{} 已用于「{owner}」", display_key(&key, cx.platform_info().os)));
            cx.notify();
            return;
        }

        self.edit_settings(window, cx, |settings| {
            if unbind {
                settings.shortcuts.unbind(action);
            } else {
                settings.shortcuts.assign(action, key);
            }
        });
        if let Some(error) = &self.settings_error
            && let Some(capture) = self.shortcut_editor.capture.as_mut()
        {
            capture.error = Some(error.clone());
            cx.notify();
            return;
        }
        self.finish_shortcut_capture(action, window, cx);
    }
}

fn shortcut_row(row: SettingRow, cx: &App) -> Div {
    row.render(cx).min_h(rems(33. / 14.)).py_0p5()
}

#[derive(Clone, Copy)]
enum FixedRow {
    Toolbar,
    Grid,
    Open,
    Position,
    Region,
    PaneDirections,
    Sidebar,
    SidebarSections,
    Comments,
    PanePlayback,
    DanmakuInput,
    Progress,
}

impl FixedRow {
    const NAVIGATION: [(Self, &'static str); 4] = [
        (Self::Toolbar, "切换顶部标签"),
        (Self::Grid, "网格导航"),
        (Self::Open, "打开卡片／在新窗口打开"),
        (Self::Position, "切换分区／返回顶部"),
    ];

    const PLAYBACK_PAGE: [(Self, &'static str); 8] = [
        (Self::Region, "切换播放页焦点区块"),
        (Self::PaneDirections, "按方向切换播放页区块"),
        (Self::Sidebar, "浏览播放侧栏"),
        (Self::SidebarSections, "切换播放列表／相关推荐"),
        (Self::Comments, "浏览／互动评论"),
        (Self::PanePlayback, "在列表中后退／快进"),
        (Self::DanmakuInput, "弹幕样式／发送弹幕"),
        (Self::Progress, "跳转播放进度"),
    ];

    fn includes(self, scope: FixedScope) -> bool {
        use GridCommand as Grid;
        matches!(
            (self, scope),
            (Self::Toolbar, FixedScope::Tabs(_))
                | (Self::Grid, FixedScope::Grid(Grid::Up | Grid::Down | Grid::Left | Grid::Right))
                | (Self::Open, FixedScope::Grid(Grid::Open | Grid::OpenInNewWindow))
                | (
                    Self::Position,
                    FixedScope::Grid(Grid::PreviousCategory | Grid::NextCategory | Grid::Top)
                )
                | (Self::Region, FixedScope::PlayerPage)
                | (Self::PaneDirections, FixedScope::PlayerPanes(_))
                | (Self::Sidebar, FixedScope::Sidebar)
                | (Self::SidebarSections, FixedScope::SidebarSections(_))
                | (
                    Self::Comments,
                    FixedScope::Comments | FixedScope::CommentReplies | FixedScope::CommentInput
                )
                | (Self::PanePlayback, FixedScope::PanePlayback)
                | (Self::DanmakuInput, FixedScope::DanmakuInput)
                | (Self::Progress, FixedScope::Playback)
        )
    }

    fn keycaps(self, keys: &[&str], os: OperatingSystem) -> Keycaps {
        match self {
            Self::Toolbar => {
                if let Some(positions) = keys.get(..4)
                    && let Some(range) = range_caps(positions, os)
                {
                    return std::iter::once(range).chain(keycaps(&keys[4..], os)).collect();
                }
            }
            Self::Progress => {
                if let Some(range) = range_caps(keys, os) {
                    return vec![range];
                }
            }
            Self::PaneDirections | Self::SidebarSections => {
                let (arrows, letters): (Vec<_>, Vec<_>) = keys.iter().copied().partition(|key| {
                    Keystroke::parse_with_os(key, os).is_ok_and(|stroke| {
                        matches!(stroke.key.as_str(), "up" | "down" | "left" | "right")
                    })
                });
                return [arrows, letters]
                    .into_iter()
                    .filter_map(|keys| {
                        let (first, rest) = keys.split_first()?;
                        let mut caps = sequence_caps(first, os);
                        caps.extend(rest.iter().filter_map(|key| sequence_caps(key, os).pop()));
                        Some(caps)
                    })
                    .collect();
            }
            Self::Grid | Self::Sidebar | Self::Comments => {
                let directions = ["up", "down", "left", "right"];
                let arrows: Vec<_> = directions
                    .iter()
                    .copied()
                    .filter(|arrow| keys.contains(arrow))
                    .flat_map(|arrow| sequence_caps(arrow, os))
                    .collect();
                let other: Vec<_> =
                    keys.iter().copied().filter(|key| !directions.contains(key)).collect();
                let mut caps = Vec::new();
                if !arrows.is_empty() {
                    caps.push(arrows);
                }
                if matches!(self, Self::Grid) {
                    if !other.is_empty() {
                        caps.push(keycaps(&other, os).into_iter().flatten().collect());
                    }
                } else {
                    caps.extend(keycaps(&other, os));
                }
                return caps;
            }
            _ => {}
        }
        keycaps(keys, os)
    }
}

fn fixed_shortcut_rows(
    rows: &[(FixedRow, &'static str)],
    bindings: &ShortcutBindings,
    query: &Query,
    cx: &App,
) -> Vec<AnyElement> {
    rows.iter()
        .copied()
        .filter_map(|(group, label)| {
            let specs = FIXED.iter().filter(|fixed| group.includes(fixed.scope));
            let keys: Vec<_> = specs.clone().flat_map(|fixed| bindings.fixed_keys(fixed)).collect();
            let caps = group.keycaps(&keys, query.os);
            (query.matches(label, keys.iter().copied(), &caps)
                || specs
                    .clone()
                    .any(|fixed| query.matches(fixed.label, std::iter::empty(), &[])))
            .then(|| {
                shortcut_row(SettingRow::new(label, render_caps(&caps, cx).opacity(0.78)), cx)
                    .into_any_element()
            })
        })
        .collect()
}

struct Query {
    name: String,
    key: String,
    os: OperatingSystem,
}

impl Query {
    fn new(text: &str, os: OperatingSystem) -> Self {
        Self {
            name: text.trim().to_lowercase(),
            key: searchable_key(text, os),
            os,
        }
    }

    fn matching_caps(
        &self,
        (action, label, defaults): ShortcutSpec,
        bindings: &ShortcutBindings,
    ) -> Option<Keycaps> {
        let keys: Vec<_> = bindings.keys(action, defaults).collect();
        let caps = keycaps(&keys, self.os);
        self.matches(label, keys.iter().copied().chain(defaults.iter().copied()), &caps)
            .then_some(caps)
    }

    fn matches<'a>(
        &self,
        label: &str,
        keys: impl Iterator<Item = &'a str>,
        caps: &[Vec<String>],
    ) -> bool {
        self.name.is_empty()
            || label.to_lowercase().contains(&self.name)
            || (!self.key.is_empty()
                && (keys
                    .map(|key| searchable_key(key, self.os))
                    .any(|key| key.contains(&self.key))
                    || caps
                        .iter()
                        .any(|group| searchable_key(&group.join(""), self.os).contains(&self.key))))
    }
}

fn searchable_key(text: &str, os: OperatingSystem) -> String {
    let mut text = text.to_lowercase();
    for (alias, name) in [
        ("secondary", "mod"),
        ("command", "platform"),
        ("cmd", "platform"),
        ("super", "platform"),
        ("meta", "platform"),
        ("win", "platform"),
        ("control", "ctrl"),
        ("option", "alt"),
        ("⌘", "platform"),
        ("⌃", "ctrl"),
        ("⌥", "alt"),
        ("⇧", "shift"),
        ("↩", "enter"),
        ("⇥", "tab"),
        ("⌫", "backspace"),
        ("⎋", "escape"),
        ("↑", "up"),
        ("↓", "down"),
        ("←", "left"),
        ("→", "right"),
        (
            "mod",
            if os == OperatingSystem::Mac {
                "platform"
            } else {
                "ctrl"
            },
        ),
    ] {
        text = text.replace(alias, name);
    }
    let mut characters = text.chars().filter(|c| !c.is_whitespace()).peekable();
    let mut key = String::new();
    while let Some(c) = characters.next() {
        if !matches!(c, '+' | '-' | '–') || characters.peek().is_none() {
            key.push(c);
        }
    }
    let order = ["ctrl", "alt", "platform", "shift", "fn"];
    let mut modifiers = [false; 5];
    let mut main_key = key.as_str();
    while let Some((index, suffix)) = order
        .iter()
        .enumerate()
        .find_map(|(index, &modifier)| main_key.strip_prefix(modifier).map(|suffix| (index, suffix)))
    {
        modifiers[index] = true;
        main_key = suffix;
    }
    order
        .into_iter()
        .zip(modifiers)
        .filter_map(|(modifier, used)| used.then_some(modifier))
        .chain(std::iter::once(main_key))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_shortcut_group_has_a_unique_destination() {
        let mut labels = std::collections::BTreeSet::new();
        for group in Group::all() {
            let page = crate::SettingsDetail::Shortcuts(group);
            assert!(labels.insert(page.title()));
            assert_eq!(page.section(), crate::Section::Shortcuts);
        }
    }

    #[test]
    fn shortcut_lookup_recognizes_modifier_names_glyphs_and_sequences() {
        let keys = ["secondary-shift-f", "g g"];
        let caps = keycaps(&keys, OperatingSystem::Mac);
        assert_eq!(caps, [["⌘", "⇧", "F"].to_vec(), ["G", "G"].to_vec()]);
        for search in ["⌘⇧F", "Command + Shift + F", "Shift+Cmd+F", "Mod-Shift-F", "GG"] {
            assert!(Query::new(search, OperatingSystem::Mac).matches("播放", keys.into_iter(), &caps));
        }
    }

    #[test]
    fn consolidated_tab_caps_keep_each_original_key_searchable() {
        let keys = ["alt-1", "alt-2", "alt-3", "alt-4", "ctrl-tab", "ctrl-shift-tab"];
        let caps = FixedRow::Toolbar.keycaps(&keys, OperatingSystem::Mac);
        assert_eq!(caps[0], ["⌥", "1–4"]);
        assert!(Query::new("Option+3", OperatingSystem::Mac).matches(
            "切换顶部标签",
            keys.into_iter(),
            &caps
        ));
        let partial = FixedRow::Toolbar.keycaps(&keys[1..], OperatingSystem::Mac);
        assert_eq!(partial[0], ["⌥", "2"]);
    }
}
