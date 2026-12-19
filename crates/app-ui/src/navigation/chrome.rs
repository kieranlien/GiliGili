use std::{
    ops::RangeInclusive,
    time::{Duration, Instant},
};

use app_core::{accounts::Purpose, space::account::ProfileSummary};
use gpui_kit::{
    Anchor, App, Axis, Context, CursorStyle, Div, ElementId, Empty, FontWeight, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, Window,
    assets::IconName,
    base::{Transition, TransitionState, motion::Presence},
    canvas,
    component::{
        Disableable, Icon, Selectable,
        button::{Button, ButtonVariants},
        menu::{ContextMenuExt, DropdownMenu, PopupMenuItem},
    },
    div,
    prelude::*,
    px, rgb,
};

mod theater;
#[path = "titlebar.rs"]
mod titlebar;

pub(crate) use theater::TheaterView;
use platform::desktop::SidebarPrefs;
pub(crate) use ui_kit::ui::toolbar::{ToolbarButton, ToolbarTab};

use super::{Destination, PrimaryNavigationPosition};
use crate::{
    MainView, NavigatePrimary, account_view, messages_view,
    preferences::NavigationLayout,
    ui::{
        self, Palette,
        split::{HandleEdge, rail_handle},
    },
};

pub(crate) use ui_kit::ui::page::PAGE_INSET as INSET;
pub(crate) const BOTTOM_HEIGHT: f32 = 56.;
const SIDEBAR_TRANSITION: Duration = Duration::from_millis(160);
const RAIL: f32 = 56.;
const RAIL_BUTTON_SIZE: f32 = 40.;
const SIDEBAR_BUTTON_SIZE: f32 = 36.;
const SIDEBAR_ICON: f32 = 20.;
const SIDEBAR_BUTTON_INSET: f32 = 8.;
const SIDEBAR_DRAG_THRESHOLD: f64 = 2.;

#[derive(Default)]
pub(crate) struct PageFade {
    visit: Option<u64>,
    started: Option<Instant>,
}

impl PageFade {
    fn start(&mut self, visit: u64, enabled: bool, now: Instant) -> Option<Instant> {
        let changed = self.visit.replace(visit).is_some_and(|previous| previous != visit);
        if !enabled {
            self.started = None;
            return None;
        }
        if self
            .started
            .is_some_and(|start| now.duration_since(start) >= ui::motion::PAGE)
        {
            self.started = None;
        }
        if changed {
            self.started.get_or_insert(now);
        }
        self.started
    }

    pub(crate) fn layer(
        &mut self,
        visit: u64,
        enabled: bool,
        palette: Palette,
        cx: &App,
    ) -> Option<impl IntoElement + use<>> {
        let start = self.start(visit, enabled && !cx.reduce_motion(), cx.background_executor().now())?;
        Some(
            canvas(
                |_, _, _| (),
                move |bounds, (), window, cx| {
                    window.paint_region(bounds, cx, move |window, cx| {
                        let elapsed = cx.background_executor().now().saturating_duration_since(start);
                        if cx.reduce_motion() || elapsed >= ui::motion::PAGE {
                            return false;
                        }
                        let progress =
                            ui::motion::ease(elapsed.as_secs_f32() / ui::motion::PAGE.as_secs_f32());
                        let color = rgb(palette.background).opacity(0.25 * (1. - progress));
                        window.paint_quad(gpui_kit::fill(bounds, color));
                        true
                    });
                },
            )
            .absolute()
            .inset_0(),
        )
    }
}

pub(crate) struct SidebarLayout {
    pub(crate) width: f32,
    pub(crate) target: f32,
    label_reveal: f32,
    resizable: bool,
}

impl SidebarLayout {
    pub(crate) fn content_offset(&self) -> f32 {
        (self.target - self.width) / 2.
    }
}

pub(crate) fn workspace_row(sidebar: Option<Div>, width: f32, offset: f32, body: Div) -> Div {
    div().flex().flex_1().min_h_0().children(sidebar).child(
        div()
            .flex()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .when(offset != 0., |clip| clip.overflow_hidden())
            .child(body.flex_none().w(px(width)).ml(px(offset))),
    )
}

struct SidebarDrag {
    origin: Point<Pixels>,
    start_width: f32,
    width: Option<f32>,
}

#[derive(Default)]
pub(crate) struct Sidebar {
    drag: Option<SidebarDrag>,
    motion: TransitionState<f32>,
    last_size: Option<(f32, f32)>,
}

impl Sidebar {
    fn control_scale(scale: f32) -> f32 {
        if cfg!(target_os = "macos") {
            scale.max(1.)
        } else {
            scale
        }
    }

    fn rail_width(scale: f32) -> f32 {
        RAIL * Self::control_scale(scale)
    }

    fn expanded_width_range(viewport: f32, scale: f32) -> Option<RangeInclusive<f32>> {
        let scale = Self::control_scale(scale);
        let minimum = f32::from(SidebarPrefs::MIN_WIDTH) * scale;
        let maximum = (viewport * 0.2).min(f32::from(SidebarPrefs::MAX_WIDTH) * scale);
        (maximum >= minimum).then_some(minimum..=maximum)
    }

    fn layout(
        &mut self,
        prefs: SidebarPrefs,
        viewport: f32,
        scale: f32,
        window: &mut Window,
        cx: &mut App,
    ) -> SidebarLayout {
        let rail = Self::rail_width(scale);
        let range = Self::expanded_width_range(viewport, scale);
        if prefs.hidden || range.is_none() {
            self.drag = None;
        }
        let target = if prefs.hidden {
            0.
        } else if let Some(range) = &range {
            if let Some(drag) = &self.drag {
                drag.width.unwrap_or(drag.start_width).clamp(rail, *range.end())
            } else if prefs.expanded {
                (f32::from(prefs.width) * Self::control_scale(scale)).clamp(*range.start(), *range.end())
            } else {
                rail
            }
        } else {
            rail
        };
        let size = (viewport, scale);
        let resized = self.last_size.replace(size) != Some(size);
        let duration = if resized || self.drag.is_some() {
            Duration::ZERO
        } else {
            SIDEBAR_TRANSITION
        };
        let width = self.motion.sample(target, Transition::new(duration), window, cx).value;
        SidebarLayout {
            width,
            target,
            label_reveal: range
                .as_ref()
                .map_or(0., |range| ((width - rail) / (*range.start() - rail)).clamp(0., 1.)),
            resizable: range.is_some() && !prefs.hidden && width >= rail,
        }
    }

    fn finish_drag(
        &mut self,
        prefs: &mut SidebarPrefs,
        event: &MouseUpEvent,
        viewport: f32,
        scale: f32,
    ) -> bool {
        let Some(SidebarDrag { origin, width, .. }) = self.drag.take() else {
            return false;
        };
        let Some(width) = width else {
            if event.click_count == 2 && (event.position - origin).magnitude() <= SIDEBAR_DRAG_THRESHOLD
            {
                *prefs = SidebarPrefs { expanded: true, ..SidebarPrefs::default() };
            }
            return true;
        };
        let Some(expanded) = Self::expanded_width_range(viewport, scale) else {
            return true;
        };
        let rail = Self::rail_width(scale);
        let (minimum, maximum) = expanded.into_inner();
        let width = width.clamp(rail, maximum);
        if width < (rail + minimum) / 2. {
            prefs.expanded = false;
        } else {
            prefs.expanded = true;
            prefs.width = (width.max(minimum) / Self::control_scale(scale)).round() as u16;
        }
        true
    }
}

impl MainView {
    pub(crate) fn scale_hud(&self, fullscreen: bool, window: &mut Window, cx: &mut App) -> Option<Div> {
        let active = self.scale_feedback.read(cx).active();
        let fade = if active {
            Duration::ZERO
        } else {
            Duration::from_millis(150)
        };
        let presence = Presence::new("interface-scale-hud", active)
            .transition(Transition::new(fade))
            .sample(window, cx);
        presence.should_render().then(|| {
            let top = if fullscreen { 0. } else { self.toolbar_height() };
            ui::feedback::hud_capsule()
                .absolute()
                .top(px(top + 12.))
                .right(px(16.))
                .h(px(32.))
                .px(px(12.))
                .flex()
                .items_center()
                .gap(px(6.))
                .text_size(px(14.))
                .line_height(px(18.))
                .font_weight(FontWeight::MEDIUM)
                .font_features(ui::tabular_numbers())
                .opacity(presence.progress)
                .child(Icon::new(IconName::Search).size(px(16.)))
                .child(format!("{}%", self.settings.scale))
        })
    }

    pub(crate) fn sidebar_layout(
        &mut self,
        visible: bool,
        viewport: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<SidebarLayout> {
        if !visible || self.settings.navigation.layout != NavigationLayout::Sidebar {
            self.sidebar.drag = None;
            self.sidebar.last_size = None;
            return None;
        }
        let layout = self.sidebar.layout(
            self.settings.window.sidebar,
            viewport,
            self.settings.scale(),
            window,
            cx,
        );
        (layout.width > 0. || layout.target > 0.).then_some(layout)
    }

    pub(crate) fn finish_sidebar_drag(
        &mut self,
        event: &MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut prefs = self.settings.window.sidebar;
        if self.sidebar.finish_drag(
            &mut prefs,
            event,
            f32::from(gpui_kit::component::window_content_size(window).width),
            self.settings.scale(),
        ) {
            if prefs != self.settings.window.sidebar {
                self.edit_settings(window, cx, |settings| settings.window.sidebar = prefs);
            }
            cx.notify();
        }
    }

    pub(crate) fn cancel_sidebar_drag(&mut self, cx: &mut Context<Self>) {
        if self.sidebar.drag.take().is_some() {
            cx.notify();
        }
    }

    pub(crate) fn toggle_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings.navigation.layout == NavigationLayout::Sidebar {
            self.sidebar.drag = None;
            self.edit_settings(window, cx, |settings| {
                let prefs = &mut settings.window.sidebar;
                prefs.expanded = !prefs.expanded;
                prefs.hidden = false;
            });
        }
    }

    pub(crate) fn toggle_sidebar_visibility(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings.navigation.layout == NavigationLayout::Sidebar {
            self.sidebar.drag = None;
            self.edit_settings(window, cx, |settings| {
                let prefs = &mut settings.window.sidebar;
                prefs.hidden = !prefs.hidden;
            });
        }
    }

    fn move_sidebar_drag(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some(drag) = &mut self.sidebar.drag else {
            return;
        };
        if event.pressed_button != Some(MouseButton::Left) {
            self.cancel_sidebar_drag(cx);
            return;
        }
        let delta = event.position - drag.origin;
        if drag.width.is_none() && delta.magnitude() <= SIDEBAR_DRAG_THRESHOLD {
            return;
        }
        let width = Some(drag.start_width + f32::from(delta.x));
        if drag.width != width {
            drag.width = width;
            cx.notify();
        }
    }

    pub(crate) fn sidebar_bar(
        &self,
        active: Option<Destination>,
        layout: SidebarLayout,
        audio: bool,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let scale = self.settings.scale();
        let SidebarLayout { width, label_reveal, resizable, .. } = layout;
        let rail = Sidebar::rail_width(scale);
        let horizontal_inset = (rail - RAIL_BUTTON_SIZE * scale) / 2.;
        let gap = (12. - 4. * label_reveal) * scale;
        let vertical_inset = (16. - 4. * label_reveal) * scale;
        let expanded = self.settings.window.sidebar.expanded;
        let main = self.settings.navigation.primary_destinations();
        let tools = self.settings.navigation.sidebar_tools();
        let sidebar = div()
            .flex()
            .flex_none()
            .flex_col()
            .min_h_0()
            .w(px(width.max(rail)))
            .ml(px((width - rail).min(0.)))
            .relative()
            .bg(palette.navigation_material(Axis::Vertical))
            .children(ui::wallpaper::navigation_grain(palette))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .py(px(vertical_inset))
                    .px(px(horizontal_inset))
                    .child(div().id("sidebar-scroll").flex_1().min_h_0().overflow_y_scroll().child(
                        div().flex().flex_col().gap(px(gap)).children(main.map(|destination| {
                            self.navigation_item(destination, active, Some(label_reveal), palette, cx)
                        })),
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .flex_col()
                            .mt(px(10. * scale))
                            .pt(px(10. * scale))
                            .gap(px(gap))
                            .border_t_1()
                            .border_color(palette.panel_border())
                            .children(tools.map(|destination| {
                                self.navigation_item(
                                    destination,
                                    active,
                                    Some(label_reveal),
                                    palette,
                                    cx,
                                )
                            })),
                    )
                    .context_menu(move |menu, _, _| {
                        menu.when(resizable, |menu| {
                            let label = if expanded {
                                "折叠侧边栏"
                            } else {
                                "展开侧边栏"
                            };
                            menu.menu(label, Box::new(crate::ToggleSidebar))
                        })
                        .menu("隐藏侧边栏", Box::new(crate::ToggleSidebarVisibility))
                    }),
            );
        let divider = palette.navigation_divider();
        let sidebar = sidebar.when(divider.a > 0., |sidebar| {
            let bottom = if audio {
                crate::background_playback::AUDIO_HEIGHT
            } else {
                0.
            };
            sidebar.child(
                div()
                    .absolute()
                    .right_0()
                    .top_0()
                    .bottom(px(bottom))
                    .w(px(1.))
                    .bg(divider),
            )
        });
        if !resizable {
            return sidebar;
        }
        sidebar
            .child(
                rail_handle::<(), Empty>(
                    "sidebar-divider",
                    Axis::Horizontal,
                    HandleEdge::Trailing,
                    palette,
                    false,
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |view, event: &MouseDownEvent, _, cx| {
                        if !cx.has_active_drag() {
                            view.sidebar.drag = Some(SidebarDrag {
                                origin: event.position,
                                start_width: width,
                                width: None,
                            });
                            cx.notify();
                        }
                    }),
                ),
            )
            .child(
                canvas(|_, _, _| {}, {
                    let dragging = matches!(self.sidebar.drag, Some(SidebarDrag { width: Some(_), .. }));
                    let move_drag = cx.listener(|view, event, _, cx| view.move_sidebar_drag(event, cx));
                    move |_, (), window, _| {
                        if dragging {
                            window.set_window_cursor_style(CursorStyle::ResizeLeftRight);
                        }
                        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                            if phase.capture() {
                                move_drag(event, window, cx);
                            }
                        });
                    }
                })
                .absolute()
                .inset_0(),
            )
    }

    pub(crate) fn bottom_navigation_bar(
        &self,
        active: Option<Destination>,
        palette: Palette,
        cx: &Context<Self>,
    ) -> Div {
        let scale = self.settings.scale();
        let mut destinations: Vec<_> = self
            .settings
            .navigation
            .destinations
            .iter()
            .filter(|entry| entry.visible)
            .map(|entry| entry.item)
            .collect();
        let overflow = if destinations.len() > 5 {
            destinations.split_off(4)
        } else {
            Vec::new()
        };
        let overflow_selected = active.is_some_and(|active| overflow.contains(&active));
        let weak = cx.weak_entity();
        div()
            .flex()
            .flex_none()
            .relative()
            .bg(palette.navigation_material(Axis::Horizontal))
            .children(ui::wallpaper::navigation_grain(palette))
            .border_color(palette.navigation_divider())
            .w_full()
            .h(px(BOTTOM_HEIGHT * scale))
            .border_t_1()
            .track_focus(&self.bottom_navigation_focus)
            .children(
                destinations
                    .into_iter()
                    .map(|destination| self.navigation_item(destination, active, None, palette, cx)),
            )
            .when(!overflow.is_empty(), |bar| {
                bar.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .relative()
                        .child(
                            nav_button(
                                "navigation-more",
                                Icon::new(IconName::Ellipsis).size(px(16. * scale)),
                                "更多",
                                overflow_selected,
                                None,
                                scale,
                                palette,
                            )
                            .dropdown_menu_with_anchor(
                                Anchor::BottomCenter,
                                move |mut menu, _, _| {
                                    for &destination in &overflow {
                                        let weak = weak.clone();
                                        menu = menu.item(
                                            PopupMenuItem::new(destination.label())
                                                .icon(destination.icon())
                                                .on_click(move |_, window, cx| {
                                                    let _ = weak.update(cx, |view, cx| {
                                                        view.navigate_sidebar(destination, window, cx)
                                                    });
                                                }),
                                        );
                                    }
                                    menu
                                },
                            ),
                        )
                        .children(overflow_selected.then(|| bottom_marker(scale, palette))),
                )
            })
    }

    fn navigation_item(
        &self,
        destination: Destination,
        active: Option<Destination>,
        sidebar_label_reveal: Option<f32>,
        palette: Palette,
        cx: &Context<Self>,
    ) -> Div {
        let scale = self.settings.scale();
        let selected = active == Some(destination);
        let bottom = sidebar_label_reveal.is_none();
        let compact_badge = sidebar_label_reveal.is_some_and(|reveal| reveal < 1.);
        let unread = if destination == Destination::Messages {
            self.messages.read(cx).badge(self.settings.messages)
        } else {
            0
        };
        let me = destination == Destination::Me;
        let account = me.then(|| self.main_account(cx));
        let icon_size = px(if bottom { 16. } else { SIDEBAR_ICON } * scale);
        let avatar = account
            .as_ref()
            .and_then(|(_, summary)| summary.and_then(|summary| summary.avatar.as_ref()));
        let icon = match avatar {
            Some(url) => ui::avatar(Some(url))
                .size(icon_size)
                .flex_none()
                .rounded_full()
                .into_any_element(),
            None => {
                let icon = if bottom {
                    Icon::new(destination.icon())
                } else {
                    ui::icons::sidebar_icon(destination.icon())
                };
                icon.size(icon_size).into_any_element()
            }
        };
        let label = if let Some((name, _)) = account {
            format!("{} · {name}", destination.label())
        } else {
            messages_view::count_label(destination.label(), unread)
        };
        let position = PrimaryNavigationPosition::of(destination, &self.settings.navigation);
        let hint = match destination {
            Destination::Settings => self.guide.hints.get(crate::shortcuts::Shortcut::PlayerSettings),
            Destination::Search => self.guide.hints.get(crate::shortcuts::Shortcut::Search),
            _ => position.and_then(|position| self.guide.hints.primary(position)),
        };
        let (icon, trailing) = match hint {
            Some(key) if bottom || compact_badge => (
                div()
                    .size(icon_size)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(ui::keycaps::hint_cap(key, scale, cx))
                    .into_any_element(),
                None,
            ),
            key => (icon, key),
        };
        let button = nav_button(
            ("navigate", destination as usize),
            icon,
            destination.label(),
            selected,
            sidebar_label_reveal,
            scale,
            palette,
        )
        .when_some(position, |button, position| {
            button.tooltip_with_action(destination.label(), &NavigatePrimary(position), Some("Global"))
        })
        .when(me, |button| button.tooltip(label.clone()))
        .accessibility_label(label)
        .on_click(
            cx.listener(move |view, _, window, cx| view.navigate_sidebar(destination, window, cx)),
        );
        let button = if me {
            let anchor = if bottom {
                Anchor::BottomCenter
            } else {
                Anchor::LeftCenter
            };
            account_view::switcher(
                self.account_view.clone(),
                button,
                anchor,
                MouseButton::Right,
                scale,
                palette,
            )
            .into_any_element()
        } else {
            button.into_any_element()
        };
        div()
            .relative()
            .when(bottom, |item| item.flex_1().min_w_0().h_full())
            .when(!bottom, |item| {
                item.w_full()
                    .flex_none()
                    .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            })
            .child(button)
            .children(trailing.map(|key| {
                div()
                    .absolute()
                    .right(px(10. * scale))
                    .top_0()
                    .h_full()
                    .flex()
                    .items_center()
                    .child(ui::keycaps::hint_cap(key, scale, cx))
            }))
            .children((selected && bottom).then(|| bottom_marker(scale, palette)))
            .children((unread > 0).then(|| {
                Self::message_badge(unread, compact_badge, if bottom { 1. } else { scale }, palette)
            }))
    }

    pub(crate) fn main_account<'a>(&self, cx: &'a App) -> (String, Option<&'a ProfileSummary>) {
        let accounts = self.account_view.read(cx);
        match accounts.snapshot() {
            Ok(saved) => {
                let identity = saved.selected(Purpose::Main);
                (saved.label(identity), accounts.summary(identity))
            }
            Err(_) => ("账号不可用".into(), None),
        }
    }

    fn message_badge(count: u64, compact: bool, scale: f32, palette: Palette) -> Div {
        let max_count = if compact { 9 } else { 99 };
        let height = if compact { 12. } else { 16. };
        div()
            .absolute()
            .top_0()
            .right_0()
            .min_w(px(height * scale))
            .px(px(if compact { 2. } else { 4. } * scale))
            .rounded(px(4.))
            .bg(rgb(palette.primary_fill()))
            .text_size(px(if compact { 9. } else { 11. } * scale))
            .line_height(px(height * scale))
            .text_center()
            .text_color(rgb(palette.on_accent()))
            .child(if count > max_count {
                format!("{max_count}+")
            } else {
                count.to_string()
            })
    }
}

fn nav_button(
    id: impl Into<ElementId>,
    icon: impl IntoElement,
    label: &'static str,
    selected: bool,
    sidebar_label_reveal: Option<f32>,
    scale: f32,
    palette: Palette,
) -> Button {
    let bottom = sidebar_label_reveal.is_none();
    let (height, radius) = match sidebar_label_reveal {
        None => (BOTTOM_HEIGHT, 0.),
        Some(reveal) => (
            RAIL_BUTTON_SIZE + (SIDEBAR_BUTTON_SIZE - RAIL_BUTTON_SIZE) * reveal,
            6. - 2. * reveal,
        ),
    };
    let content = div()
        .flex()
        .w_full()
        .min_w_0()
        .items_center()
        .gap(px(if bottom { 2. } else { 8. } * scale))
        .when(bottom, |content| content.flex_col())
        .when(!bottom, |content| {
            let inset = (RAIL_BUTTON_SIZE - SIDEBAR_ICON) / 2. - SIDEBAR_BUTTON_INSET;
            content.pl(px(inset * scale))
        })
        .child(icon)
        .when(sidebar_label_reveal != Some(0.), |content| {
            content.child(
                div()
                    .text_size(px(13. * scale))
                    .line_height(px(18. * scale))
                    .whitespace_nowrap()
                    .when_some(sidebar_label_reveal, |label, reveal| {
                        label.min_w_0().overflow_hidden().opacity(reveal)
                    })
                    .child(label),
            )
        });
    Button::new(id)
        .ghost()
        .selected(selected)
        .w_full()
        .h(px(height * scale))
        .px(px(if bottom { 0. } else { SIDEBAR_BUTTON_INSET } * scale))
        .rounded(px(radius))
        .when(selected, |button| {
            button
                .bg(palette.selection_fill())
                .active(|button| button.bg(palette.pressed_fill()))
                .text_color(rgb(palette.chrome_accent()))
                .when(palette.has_wallpaper(), |button| button.font_weight(FontWeight::SEMIBOLD))
        })
        .tooltip_show_delay(std::time::Duration::from_millis(400))
        .tooltip(label)
        .accessibility_label(label)
        .child(content)
}

fn bottom_marker(scale: f32, palette: Palette) -> Div {
    div()
        .absolute()
        .bg(rgb(palette.primary_fill()))
        .top(px(4. * scale))
        .left_1_2()
        .ml(px(-12. * scale))
        .w(px(24. * scale))
        .h(px(2. * scale))
}

pub(crate) fn workspace_size(window: &Window, toolbar_height: f32, player_fullscreen: bool) -> [f32; 2] {
    let size = gpui_kit::component::window_content_size(window);
    let toolbar = if player_fullscreen { 0. } else { toolbar_height };
    [f32::from(size.width), (f32::from(size.height) - toolbar).max(1.)]
}

#[test]
fn theater_controls_fit_inside_the_window_frame() {
    use gpui_kit::{Decorations, TestAppContext, TestDispatcher, Tiling, component::Root};

    struct Theater;

    impl Render for Theater {
        fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let [width, height] = workspace_size(window, 45., false);
            div()
                .size_full()
                .flex()
                .flex_col()
                .child(div().h(px(45.)).flex_none())
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .overflow_hidden()
                        .debug_selector(|| "available".into())
                        .child(
                            ui::player::stage(height, false).w(px(width)).child(
                                ui::player::strip(ui::player::VOD_STRIP, false)
                                    .absolute()
                                    .bottom_0()
                                    .debug_selector(|| "controls".into()),
                            ),
                        ),
                )
        }
    }

    let mut app = TestAppContext::build(TestDispatcher::new(0), None);
    app.update(gpui_kit::init);
    let (_, cx) = app.add_window_view(|window, cx| Root::new(cx.new(|_| Theater), window, cx));
    let handle = cx.update(|window, _| window.window_handle());
    for decorations in [
        Decorations::Client { tiling: Tiling::default() },
        Decorations::Client {
            tiling: Tiling { top: true, left: true, ..Default::default() },
        },
        Decorations::Client { tiling: Tiling::tiled() },
        Decorations::Server,
    ] {
        cx.simulate_window_decorations_change(handle, decorations);
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        let available = cx.debug_bounds("available").unwrap();
        let controls = cx.debug_bounds("controls").unwrap();
        assert_eq!(controls.bottom(), available.bottom(), "{decorations:?}");
        assert_eq!(controls.right(), available.right(), "{decorations:?}");
    }
}

#[test]
fn rapid_navigation_keeps_one_fade_and_playback_cancels_it() {
    let mut fade = PageFade::default();
    let now = Instant::now();
    assert_eq!(fade.start(1, true, now), None);
    assert_eq!(fade.start(2, true, now), Some(now));
    assert_eq!(fade.start(1, true, now + ui::motion::PAGE / 2), Some(now));
    assert_eq!(fade.start(1, true, now + ui::motion::PAGE), None);
    let next = now + ui::motion::PAGE * 2;
    assert_eq!(fade.start(3, true, next), Some(next));
    assert_eq!(fade.start(4, false, next), None);
    assert_eq!(fade.start(4, true, next), None);
}

#[test]
fn sidebar_respects_content_space_and_restores_width_after_snapping() {
    assert!(Sidebar::expanded_width_range(500., 1.).is_none());
    assert_eq!(Sidebar::expanded_width_range(600., 1.), Some(104. ..=120.));
    assert_eq!(Sidebar::expanded_width_range(1600., 1.), Some(104. ..=144.));
    let mut sidebar = Sidebar::default();
    let mut prefs = SidebarPrefs { expanded: true, width: 130, hidden: false };
    let mut finish = |width, click_count, prefs: &mut SidebarPrefs| {
        sidebar.drag = Some(SidebarDrag { origin: Point::default(), start_width: 130., width });
        sidebar.finish_drag(prefs, &MouseUpEvent { click_count, ..Default::default() }, 1440., 1.);
    };
    finish(Some(60.), 1, &mut prefs);
    assert!(!prefs.expanded);
    assert_eq!(prefs.width, 130);
    finish(Some(90.), 1, &mut prefs);
    assert!(prefs.expanded);
    assert_eq!(prefs.width, 104);
    finish(Some(220.), 1, &mut prefs);
    assert_eq!(prefs.width, 144);
    finish(None, 2, &mut prefs);
    assert_eq!(prefs.width, SidebarPrefs::default().width);
    assert!(prefs.expanded);
}

#[test]
fn sidebar_motion_keeps_content_centered_and_commits_width_once() {
    use gpui_kit::{TestAppContext, TestDispatcher};
    struct Panel {
        sidebar: Sidebar,
        prefs: SidebarPrefs,
        viewport: f32,
        width: f32,
    }

    impl Render for Panel {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let layout = self.sidebar.layout(self.prefs, self.viewport, 1., window, cx);
            self.width = layout.width;
            let sidebar = div()
                .flex_none()
                .w(px(layout.width.max(RAIL)))
                .ml(px((layout.width - RAIL).min(0.)));
            div().flex().w(px(self.viewport)).h(px(200.)).child(workspace_row(
                Some(sidebar),
                self.viewport - layout.target,
                layout.content_offset(),
                div().debug_selector(|| "content".into()),
            ))
        }
    }

    let mut app = TestAppContext::build(TestDispatcher::new(0), None);
    let executor = app.executor();
    let (view, cx) = app.add_window_view(|_, _| Panel {
        sidebar: Sidebar::default(),
        prefs: SidebarPrefs::default(),
        viewport: 800.,
        width: 0.,
    });
    let sample = |cx: &mut gpui_kit::VisualTestContext, prefs, viewport, elapsed, target| {
        executor.advance_clock(elapsed);
        view.update(cx, |panel, cx| {
            panel.prefs = prefs;
            panel.viewport = viewport;
            cx.notify();
        });
        let width = cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            view.read(cx).width
        });
        let body = cx.debug_bounds("content").unwrap();
        assert_eq!(body.size.width, px(viewport - target));
        assert!((f32::from(body.center().x) - (viewport + width) / 2.).abs() <= 1.);
        width
    };
    let mut prefs = SidebarPrefs::default();
    let now = Duration::ZERO;
    let duration = SIDEBAR_TRANSITION;
    assert_eq!(sample(cx, prefs, 800., now, RAIL), RAIL);
    prefs.expanded = true;
    assert_eq!(sample(cx, prefs, 800., now, 110.), RAIL);
    let midway = sample(cx, prefs, 800., duration / 2, 110.);
    assert!(midway > RAIL && midway < 110.);
    prefs.expanded = false;
    assert_eq!(sample(cx, prefs, 800., now, RAIL), midway);
    assert_eq!(sample(cx, prefs, 800., duration, RAIL), RAIL);
    prefs.hidden = true;
    assert_eq!(sample(cx, prefs, 800., now, 0.), RAIL);
    assert!(sample(cx, prefs, 800., duration / 2, 0.) < RAIL);
    assert_eq!(sample(cx, prefs, 800., duration, 0.), 0.);
    prefs.hidden = false;
    prefs.expanded = true;
    assert_eq!(sample(cx, prefs, 800., now, 110.), 0.);
    assert_eq!(sample(cx, prefs, 800., duration, 110.), 110.);
    prefs.width = 144;
    assert_eq!(sample(cx, prefs, 600., now, 120.), 120.);
    assert_eq!(sample(cx, prefs, 500., now, RAIL), RAIL);
    assert_eq!(sample(cx, prefs, 800., now, 144.), 144.);
    cx.update(|_, cx| cx.set_reduce_motion(true));
    prefs.expanded = false;
    assert_eq!(sample(cx, prefs, 800., now, RAIL), RAIL);
}
