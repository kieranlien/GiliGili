use app_core::search::Category;
use gpui_kit::{
    Context, Div, EntityId, KeyDownEvent, Modifiers, Stateful, Window,
    assets::IconName,
    component::{Disableable, Icon},
    div,
    prelude::*,
    px, rgb,
};
use ui_core::navigation::{Destination, FeedTab, FilmTab, HomeTab, LiveTab, MineTab, PgcMode};

use super::{
    Card, SettingsView,
    controls::{choice, nested_rows, segmented, toggle_chip, toggle_group},
    preferences::{NavigationLayout, NavigationPrefs, Placement},
    ui::{
        Palette,
        settings::{SettingRow, settings_switch},
    },
};

#[derive(Clone, Copy)]
struct ChipDrag<T> {
    owner: EntityId,
    source: T,
    index: usize,
}

struct ChipPreview {
    label: &'static str,
    visible: bool,
    palette: Palette,
}

impl Render for ChipPreview {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        toggle_chip("drag-preview", self.label, self.label, self.visible, self.palette)
    }
}

#[derive(Clone, Copy)]
enum ChipEdit<T> {
    Toggle(T),
    Move(T, T),
}

struct ChipGroup<T> {
    title: &'static str,
    label: fn(T) -> &'static str,
}

impl<T: Copy + Eq + 'static> ChipGroup<T> {
    fn controls<V: 'static>(
        &self,
        entries: &[&Placement<T>],
        can_toggle: impl Fn(T) -> bool,
        can_move: impl Fn(T) -> bool,
        palette: Palette,
        cx: &Context<V>,
        edit: impl Fn(&mut V, ChipEdit<T>, &mut Window, &mut Context<V>) + Copy + 'static,
    ) -> Div {
        let owner = cx.entity_id();
        toggle_group()
            .gap_x_0()
            .gap_y_1()
            .children(entries.iter().enumerate().map(|(index, entry)| {
                let item = entry.item;
                let visible = entry.visible;
                let label = (self.label)(item);
                let enabled = can_toggle(item);
                let movable = can_move(item);
                let chip =
                    toggle_chip("toggle", label, format!("{} · {label}", self.title), visible, palette)
                        .when(!visible, |chip| chip.icon(Icon::new(IconName::Check).opacity(0.)))
                        .tooltip(if !movable {
                            "点击切换显示，位置固定在设置上方"
                        } else if enabled {
                            "点击切换显示，拖拽或按 Shift + 方向键排序"
                        } else {
                            "至少保留一个首页标签"
                        })
                        .disabled(!enabled)
                        .on_click(cx.listener(move |view, _, window, cx| {
                            if !cx.has_active_drag() {
                                edit(view, ChipEdit::Toggle(item), window, cx);
                            }
                        }));
                let chip = div()
                    .id(label)
                    .debug_selector(|| label.to_owned())
                    .flex_none()
                    .px(px(2.))
                    .child(chip);
                if !movable {
                    return chip;
                }
                let previous = index
                    .checked_sub(1)
                    .map(|i| entries[i].item)
                    .filter(|item| can_move(*item));
                let next = entries
                    .get(index + 1)
                    .map(|entry| entry.item)
                    .filter(|item| can_move(*item));
                chip.on_drag(ChipDrag { owner, source: item, index }, move |_, _, _, cx| {
                    cx.new(|_| ChipPreview { label, visible, palette })
                })
                .drag_over::<ChipDrag<T>>(move |style, drag, _, _| {
                    if drag.owner != owner || drag.source == item {
                        return style;
                    }
                    let style = style.border_color(rgb(palette.accent));
                    if drag.index < index {
                        style.pr_0().border_r_2()
                    } else {
                        style.pl_0().border_l_2()
                    }
                })
                .on_drop(cx.listener(move |view, drag: &ChipDrag<T>, window, cx| {
                    if drag.owner == owner && drag.source != item {
                        edit(view, ChipEdit::Move(drag.source, item), window, cx);
                    }
                }))
                .on_key_down(cx.listener(
                    move |view, event: &KeyDownEvent, window, cx| {
                        if event.keystroke.modifiers != Modifiers::shift() {
                            return;
                        }
                        let target = match event.keystroke.key.as_str() {
                            "left" => previous,
                            "right" => next,
                            _ => return,
                        };
                        cx.stop_propagation();
                        if let Some(target) = target {
                            edit(view, ChipEdit::Move(item, target), window, cx);
                        }
                    },
                ))
            }))
    }
}

const STARTUP: &str = "默认启动页";

fn with_last_tab<T>(
    tabs: impl IntoIterator<Item = (T, &'static str)>,
) -> impl Iterator<Item = (Option<T>, &'static str)> {
    tabs.into_iter()
        .map(|(tab, label)| (Some(tab), label))
        .chain([(None, "上次选择")])
}

fn start_row<T: Copy + Eq + 'static>(
    title: &'static str,
    tabs: impl IntoIterator<Item = (T, &'static str)>,
    current: T,
    set: fn(&mut NavigationPrefs, T),
    matches: &impl Fn(Card, &str) -> bool,
    cx: &Context<SettingsView>,
) -> Option<SettingRow> {
    let tabs: Vec<_> = tabs.into_iter().collect();
    if !matches(Card::Navigation, title)
        && !tabs.iter().any(|(_, label)| matches(Card::Navigation, label))
        && !matches(Card::Navigation, STARTUP)
    {
        return None;
    }
    let controls = segmented(
        title,
        tabs,
        current,
        move |view, value, window, cx| {
            view.edit_settings(window, cx, |settings| set(&mut settings.navigation, value));
        },
        cx,
    );
    Some(SettingRow::new(title, controls))
}

impl SettingsView {
    pub(super) fn navigation_rows(
        &self,
        matches: &impl Fn(Card, &str) -> bool,
        palette: Palette,
        cx: &Context<Self>,
    ) -> Vec<(Card, Stateful<Div>)> {
        let navigation = &self.settings.navigation;
        let bottom = navigation.layout == NavigationLayout::Bottom;
        let mut rows = Vec::new();
        let card = Card::Navigation;
        let row = |title: &'static str, row: SettingRow| (card, row.render(cx).id(title));
        let title = "导航布局";
        if matches(card, title) || bottom && matches(card, "首页滚动时收起底栏") {
            let layout = segmented(
                "navigation-layout",
                [
                    (NavigationLayout::Sidebar, "左侧栏"),
                    (NavigationLayout::Bottom, "底部导航"),
                ],
                navigation.layout,
                |view, layout, window, cx| {
                    view.edit_settings(window, cx, |settings| settings.navigation.layout = layout)
                },
                cx,
            );
            let controls = toggle_group()
                .gap_3()
                .when(bottom, |controls| {
                    let label = "首页滚动时收起底栏";
                    controls.child(
                        div().flex().gap_2().items_center().text_sm().child(label).child(
                            settings_switch(
                                "hide-bottom",
                                label,
                                self.settings.hide_bottom_on_scroll,
                                cx,
                            )
                            .on_change(cx.listener(
                                |view, &enabled, window, cx| {
                                    view.edit_settings(window, cx, |settings| {
                                        settings.hide_bottom_on_scroll = enabled
                                    })
                                },
                            )),
                        ),
                    )
                })
                .child(layout);
            rows.push(row(title, SettingRow::new(title, controls)));
        }

        let title = STARTUP;
        let children = [
            start_row(
                "首页默认子页",
                with_last_tab(
                    navigation
                        .home_views
                        .iter()
                        .filter(|entry| entry.visible)
                        .map(|entry| (entry.item, entry.item.label())),
                ),
                navigation.home_start,
                |prefs, tab| prefs.home_start = tab,
                matches,
                cx,
            ),
            start_row(
                "搜索默认分类",
                Category::ALL.map(|tab| (tab, tab.label())),
                navigation.search_start,
                |prefs, tab| prefs.search_start = tab,
                matches,
                cx,
            ),
            start_row(
                "动态默认子页",
                with_last_tab(FeedTab::TABS),
                navigation.dynamics_start,
                |prefs, tab| prefs.dynamics_start = tab,
                matches,
                cx,
            ),
            start_row(
                "直播默认子页",
                with_last_tab(LiveTab::TABS),
                navigation.live_start,
                |prefs, tab| prefs.live_start = tab,
                matches,
                cx,
            ),
            start_row(
                "番剧默认子页",
                with_last_tab(PgcMode::ANIME_TABS),
                navigation.anime_start,
                |prefs, tab| prefs.anime_start = tab,
                matches,
                cx,
            ),
            start_row(
                "影视默认子页",
                with_last_tab(FilmTab::tabs(FilmTab::DEFAULT_CATEGORY)),
                navigation.film_start,
                |prefs, tab| prefs.film_start = tab,
                matches,
                cx,
            ),
            start_row(
                "“我的”默认子页",
                MineTab::all().map(|tab| (tab, tab.label())),
                navigation.mine_start,
                |prefs, tab| prefs.mine_start = tab,
                matches,
                cx,
            ),
        ];
        let has_children = children.iter().any(Option::is_some);
        if has_children || matches(card, "上次会话") {
            let startup = choice(
                "startup-page",
                title,
                std::iter::once((None, "上次会话")).chain(
                    Destination::ALL
                        .into_iter()
                        .filter(|item| item.can_start())
                        .map(|item| (Some(item), item.label())),
                ),
                if navigation.resume_session {
                    (None, "上次会话")
                } else {
                    (Some(navigation.startup), navigation.startup.label())
                },
                |view, destination, window, cx| {
                    view.edit_settings(window, cx, |settings| {
                        settings.navigation.resume_session = destination.is_none();
                        if let Some(destination) = destination {
                            settings.navigation.startup = destination;
                        }
                    })
                },
                cx,
            );
            rows.push(row(
                title,
                SettingRow::new(title, startup).help("选择启动 GiliGili 时默认打开的页面。"),
            ));
            if has_children {
                rows.push((card, nested_rows(children.into_iter().flatten(), cx).id("startup-tabs")));
            }
        }

        let destinations: Vec<_> = navigation.editable_destinations().collect();
        let title = if bottom { "底栏显示" } else { "侧栏显示" };
        if matches(card, title) || destinations.iter().any(|entry| matches(card, entry.item.label())) {
            let group = ChipGroup { title, label: Destination::label };
            let controls = group.controls(
                &destinations,
                |_| true,
                |item| item.reorderable_in(navigation.layout),
                palette,
                cx,
                |view, edit, window, cx| {
                    view.edit_settings(window, cx, |settings| match edit {
                        ChipEdit::Toggle(item) => settings.navigation.toggle_destination(item),
                        ChipEdit::Move(source, target) => {
                            settings.navigation.move_destination(source, target)
                        }
                    });
                },
            );
            rows.push(row(title, SettingRow::new(title, controls)));
        }

        let title = "首页标签";
        if matches(card, title)
            || navigation
                .home_views
                .iter()
                .any(|entry| matches(card, entry.item.label()))
        {
            let tabs: Vec<_> = navigation.home_views.iter().collect();
            let group = ChipGroup { title, label: HomeTab::label };
            let controls = group.controls(
                &tabs,
                |tab| navigation.can_toggle_home_tab(tab),
                |_| true,
                palette,
                cx,
                |view, edit, window, cx| {
                    view.edit_settings(window, cx, |settings| match edit {
                        ChipEdit::Toggle(tab) => settings.navigation.toggle_home_tab(tab),
                        ChipEdit::Move(source, target) => {
                            settings.navigation.move_home_tab(source, target)
                        }
                    });
                },
            );
            rows.push(row(title, SettingRow::new(title, controls)));
        }

        rows
    }
}

#[cfg(all(test, debug_assertions))]
mod tests {
    use super::*;
    use gpui_kit::{MouseButton, TestAppContext, TestDispatcher, component::Root, point};
    use ui_core::preferences::NavigationPrefs;

    #[test]
    fn last_choice_follows_the_visible_tabs_in_their_configured_order() {
        let tabs = [(HomeTab::Popular, "热门"), (HomeTab::Recommend, "推荐")];
        assert_eq!(
            with_last_tab(tabs).collect::<Vec<_>>(),
            [
                (Some(HomeTab::Popular), "热门"),
                (Some(HomeTab::Recommend), "推荐"),
                (None, "上次选择")
            ]
        );
    }

    #[derive(Default)]
    struct Navigation(NavigationPrefs);

    impl Render for Navigation {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let group = ChipGroup { title: "侧栏显示", label: Destination::label };
            let entries = self.0.editable_destinations().collect::<Vec<_>>();
            div().w(px(540.)).child(group.controls(
                &entries,
                |_| true,
                |item| item.reorderable_in(self.0.layout),
                Palette::LIGHT,
                cx,
                |view, edit, _, cx| {
                    match edit {
                        ChipEdit::Toggle(item) => view.0.toggle_destination(item),
                        ChipEdit::Move(source, target) => view.0.move_destination(source, target),
                    }
                    cx.notify();
                },
            ))
        }
    }

    #[test]
    fn dragging_a_chip_reorders_without_toggling_and_clicking_changes_visibility() {
        let mut app = TestAppContext::build(TestDispatcher::new(0), None);
        app.update(gpui_kit::init);
        let nav = app.update(|cx| cx.new(|_| Navigation::default()));
        let (_, cx) = app.add_window_view(|window, cx| Root::new(nav.clone(), window, cx));
        cx.run_until_parked();
        let start = cx.debug_bounds("首页").unwrap().center();
        let end = cx.debug_bounds("影视").unwrap().center();
        let messages = cx.debug_bounds("消息").unwrap().center();
        assert!(messages.x > end.x);
        assert_eq!(start.y, end.y);
        let modifiers = Modifiers::default();
        cx.simulate_mouse_move(start, None, modifiers);
        cx.simulate_mouse_down(start, MouseButton::Left, modifiers);
        cx.simulate_mouse_move(start + point(px(8.), px(0.)), MouseButton::Left, modifiers);
        cx.simulate_mouse_up(start, MouseButton::Left, modifiers);
        cx.run_until_parked();
        cx.update(|_, cx| {
            assert_eq!(nav.read(cx).0.primary_destinations().next(), Some(Destination::Home))
        });
        cx.simulate_mouse_down(start, MouseButton::Left, modifiers);
        cx.simulate_mouse_move(start + point(px(8.), px(0.)), MouseButton::Left, modifiers);
        cx.simulate_mouse_move(end, MouseButton::Left, modifiers);
        cx.simulate_mouse_up(end, MouseButton::Left, modifiers);
        cx.run_until_parked();
        cx.update(|_, cx| {
            let mut visible = nav.read(cx).0.primary_destinations();
            assert_eq!(visible.next(), Some(Destination::Dynamics));
            assert_eq!(visible.last(), Some(Destination::Home));
        });
        cx.simulate_click(messages, modifiers);
        cx.run_until_parked();
        cx.update(|_, cx| {
            assert_eq!(nav.read(cx).0.sidebar_tools().next(), Some(Destination::Settings));
        });
        let current = cx.debug_bounds("首页").unwrap().center();
        cx.simulate_click(current, modifiers);
        cx.run_until_parked();
        cx.update(|_, cx| {
            assert!(
                !nav.read(cx)
                    .0
                    .primary_destinations()
                    .any(|item| item == Destination::Home)
            )
        });
    }
}
