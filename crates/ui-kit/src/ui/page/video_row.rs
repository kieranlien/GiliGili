use std::rc::Rc;

use gpui_kit::{
    App, Div, ElementId, IntoElement, SharedString, Stateful, Window,
    component::{Disableable, checkbox::Checkbox},
    div,
    prelude::*,
    px, rems, rgb, transparent_black,
};

use super::{MediaLayout, ROW, RowActions, interactive_row_with_hover};
use crate::gallery::CardMenu;
use crate::ui::{MediaRow, Palette, browse::CONTROL_HEIGHT, tabular_numbers};

type SelectionHandler = dyn Fn(&bool, &mut Window, &mut App);

pub struct RowSelection {
    checkbox: Checkbox,
    checked: bool,
    on_row_click: Option<Rc<SelectionHandler>>,
}

impl RowSelection {
    pub fn new(
        label: impl Into<SharedString>,
        checked: bool,
        disabled: bool,
        on_change: impl Fn(&bool, &mut Window, &mut App) + 'static,
    ) -> Self {
        let change: Rc<SelectionHandler> = Rc::new(on_change);
        let on_row_click = (!disabled).then(|| change.clone());
        let checkbox = Checkbox::new("select-video-row")
            .accessibility_label(label)
            .checked(checked)
            .disabled(disabled)
            .on_click(move |checked, window, cx| {
                cx.stop_propagation();
                change(checked, window, cx);
            });
        Self { checkbox, checked, on_row_click }
    }

    pub fn checkbox_only(checkbox: Checkbox, checked: bool) -> Self {
        Self { checkbox, checked, on_row_click: None }
    }
}

pub struct VideoRow {
    id: ElementId,
    layout: MediaLayout,
    metrics: MediaRow,
    palette: Palette,
    metadata: String,
    compact: bool,
    natural_title: bool,
    selection: Option<RowSelection>,
    actions: Option<RowActions>,
    menu: Option<CardMenu>,
}

impl VideoRow {
    pub fn new(
        id: impl Into<ElementId>,
        layout: MediaLayout,
        metrics: MediaRow,
        palette: Palette,
    ) -> Self {
        Self {
            id: id.into(),
            layout,
            metrics,
            palette,
            metadata: String::new(),
            compact: false,
            natural_title: false,
            selection: None,
            actions: None,
            menu: None,
        }
    }

    fn caption(palette: Palette, layout: MediaLayout) -> Div {
        crate::ui::caption(palette).when(layout == MediaLayout::Grid, |caption| {
            caption.text_color(rgb(palette.panel_muted()))
        })
    }

    pub fn content(&self, title: &str, subtitle: &str, cover: Option<Div>) -> Stateful<Div> {
        let content = div().id("video-row-content").flex().flex_1().min_w_0();
        let content = match self.layout {
            MediaLayout::List => content.items_center().gap_3(),
            MediaLayout::Grid => content.flex_col().gap_2(),
        };
        let accent = rgb(match self.layout {
            MediaLayout::Grid => self.palette.panel_accent(),
            MediaLayout::List => self.palette.accent,
        });
        content
            .children(cover.map(|cover| {
                match self.layout {
                    MediaLayout::List => self.metrics.thumbnail(cover),
                    MediaLayout::Grid => div()
                        .relative()
                        .flex_none()
                        .w_full()
                        .aspect_ratio(16. / 9.)
                        .child(div().absolute().inset_0().child(cover)),
                }
            }))
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .when(self.natural_title, |text| text.gap(crate::ui::rem(5.)))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(self.palette.title_weight())
                            .when(
                                self.layout == MediaLayout::Grid && self.palette.has_wallpaper(),
                                |title| title.text_color(rgb(self.palette.panel_ink())),
                            )
                            .when(self.layout == MediaLayout::Grid, |title| {
                                title
                                    .line_height(crate::ui::rem(super::GRID_TITLE_LINE))
                                    .when(!self.natural_title, |title| {
                                        title.h(crate::ui::rem(2. * super::GRID_TITLE_LINE))
                                    })
                            })
                            .line_clamp(2)
                            .group_hover(ROW, move |title| title.text_color(accent))
                            .child(title.to_owned()),
                    )
                    .when_some(self.menu.as_ref(), |text, menu| {
                        text.relative().child(menu.more().absolute().bottom_0().right_0())
                    })
                    .when(self.menu.is_some() && subtitle.is_empty(), |text| {
                        text.pr(crate::ui::rem(22.))
                    })
                    .when(!subtitle.is_empty(), |text| {
                        text.child(
                            Self::caption(self.palette, self.layout)
                                .when(self.menu.is_some(), |caption| caption.pr(crate::ui::rem(22.)))
                                .text_xs()
                                .truncate()
                                .child(subtitle.to_owned()),
                        )
                    }),
            )
    }

    pub fn menu(mut self, menu: Option<CardMenu>) -> Self {
        self.menu = menu;
        self
    }

    pub fn natural_title(mut self) -> Self {
        self.natural_title = true;
        self
    }

    pub fn compact(mut self, compact: bool) -> Self {
        self.compact = compact;
        self
    }

    pub fn metadata(mut self, labels: impl IntoIterator<Item = String>) -> Self {
        self.metadata = labels.into_iter().collect::<Vec<_>>().join(" · ");
        self
    }

    pub fn selection(mut self, selection: Option<RowSelection>) -> Self {
        self.selection = selection;
        self
    }

    pub fn actions(mut self, actions: Option<RowActions>) -> Self {
        self.actions = actions.map(|actions| actions.on_card(self.palette));
        self
    }

    pub fn render(self, content: Stateful<Div>) -> Stateful<Div> {
        let content = match self.menu {
            Some(menu) => menu.bind(content),
            None => content.into_any_element(),
        };
        let grid = self.layout == MediaLayout::Grid;
        let selected = self.selection.as_ref().is_some_and(|selection| selection.checked);
        let click = self
            .selection
            .as_ref()
            .and_then(|selection| selection.on_row_click.clone());
        let checkbox = self.selection.map(|selection| {
            div().flex_none().child(selection.checkbox).when(grid, |checkbox| {
                checkbox
                    .absolute()
                    .block_mouse_except_scroll()
                    .top_2()
                    .left_2()
                    .size(CONTROL_HEIGHT)
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_md()
                    .bg(self.palette.card_action_fill())
            })
        });
        let metadata = (!self.metadata.is_empty()).then(|| {
            Self::caption(self.palette, self.layout)
                .min_w_0()
                .truncate()
                .text_xs()
                .font_features(tabular_numbers())
                .child(self.metadata)
        });
        let colors = if grid && !selected {
            Some(self.palette.card_colors())
        } else {
            None
        };
        let hover = if selected {
            self.palette.selection_fill().into()
        } else {
            colors.map_or(self.palette.hover_fill().into(), |(_, hover)| {
                self.palette.card_material(hover)
            })
        };
        let row = interactive_row_with_hover(self.id, hover)
            .relative()
            .flex()
            .min_w_0()
            .p_2()
            .border_1()
            .border_color(transparent_black())
            .when_some(colors, |row, (fill, _)| {
                row.bg(self.palette.card_material(fill))
                    .border_color(self.palette.card_edge(fill))
            })
            .when(selected, |row| {
                row.bg(self.palette.selection_fill())
                    .border_color(rgb(self.palette.accent).opacity(0.35))
            })
            .when(!grid && !selected, |row| {
                row.child(
                    div()
                        .absolute()
                        .bottom_0()
                        .left_0()
                        .right_0()
                        .h(px(1.))
                        .bg(self.palette.panel_border())
                        .when(self.compact, |line| line.opacity(0.5)),
                )
            })
            .when_some(click, |row, click| {
                row.cursor_pointer().on_click(move |_, window, cx| {
                    click(&!selected, window, cx);
                })
            });
        if grid {
            let actions = self.actions.map(RowActions::overlay);
            row.flex_col()
                .gap_1()
                .child(content)
                .children(metadata)
                .children(checkbox)
                .children(actions)
        } else {
            let details = (metadata.is_some() || self.actions.is_some()).then(|| {
                div()
                    .self_stretch()
                    .min_w_0()
                    .max_w(rems(17.))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .items_end()
                    .child(div().flex_none().h(CONTROL_HEIGHT).children(self.actions))
                    .children(metadata.map(|metadata| metadata.text_right()))
            });
            row.items_center()
                .min_h(self.metrics.height)
                .gap_3()
                .children(checkbox)
                .child(content)
                .children(details)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selected_video_rows_register_hover_once() {
        for layout in [MediaLayout::List, MediaLayout::Grid] {
            let row = VideoRow::new("video", layout, MediaRow::new(720., 1.), Palette::DARK);
            let content = row.content("视频", "", None);
            let _row = row
                .selection(Some(RowSelection::new("选择视频", true, false, |_, _, _| {})))
                .render(content);
        }
    }

    #[test]
    fn batch_checkbox_keeps_the_card_action_surface_when_selected() {
        use gpui_kit::{Context, Render, TestAppContext, TestDispatcher, point};

        struct Grid(bool);

        impl Render for Grid {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let row =
                    VideoRow::new("video", MediaLayout::Grid, MediaRow::new(300., 1.), Palette::DARK);
                let content = row.content("视频", "", Some(div().size_full()));
                let checkbox = RowSelection::new(
                    "选择视频",
                    self.0,
                    false,
                    cx.listener(|view, checked: &bool, _, cx| {
                        view.0 = *checked;
                        cx.notify();
                    }),
                );
                div().w(px(300.)).child(row.selection(Some(checkbox)).render(content))
            }
        }

        let mut app = TestAppContext::build(TestDispatcher::new(0), None);
        app.update(gpui_kit::init);
        let (grid, cx) = app.add_window_view(|window, _| {
            window.set_rem_size(crate::ui::BASE_REM_SIZE);
            Grid(false)
        });
        for selected in [false, true] {
            cx.run_until_parked();
            grid.update(cx, |grid, _| assert_eq!(grid.0, selected));
            cx.update(|window, cx| {
                window.draw(cx).clear(cx);
                let edge = CONTROL_HEIGHT.to_pixels(window.rem_size());
                let size = gpui_kit::size(edge, edge).scale(window.scale_factor());
                assert!(window.painted_quads().iter().any(|quad| {
                    quad.bounds.size == size
                        && quad.background == Palette::DARK.card_action_fill().into()
                }));
            });
            cx.simulate_click(point(px(22.), px(22.)), Default::default());
        }
    }

    #[test]
    fn removal_stays_aligned_across_quick_actions_and_metadata() {
        use std::num::NonZeroU64;
        use app_core::links::{VideoId, VideoLink};
        use gpui_kit::{Context, Render, TestAppContext, TestDispatcher};
        use crate::gallery::{CardRemoval, VideoCardMenu};

        struct Rows(MediaLayout);

        impl Render for Rows {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let link = VideoLink {
                    id: VideoId::Av(NonZeroU64::MIN),
                    part: None,
                    start: None,
                };
                let video = VideoCardMenu::new(link, "视频", None, None);
                let remove = CardRemoval::new("移除", false, |_, _, _| {});
                let metrics = MediaRow::new(360., 1.);
                let rows = [
                    (
                        "history",
                        Some(video.later(cx).button().into_any_element()),
                        Some("12:34"),
                        true,
                    ),
                    ("later", Some(video.favorite_button(None, false, cx)), None, true),
                    (
                        "favorites",
                        Some(video.later(cx).button().into_any_element()),
                        Some("昨天 · 20播放"),
                        false,
                    ),
                    ("single", None, None, false),
                ];
                div().flex().flex_col().w(px(360.)).children(rows.into_iter().map(
                    |(id, quick, metadata, compact)| {
                        let row = VideoRow::new(id, self.0, metrics, Palette::DARK)
                            .compact(compact)
                            .metadata(metadata.map(str::to_owned));
                        let content = row.content("视频", "UP 主", Some(div().size_full()));
                        let actions = RowActions::default().children(quick).child(
                            div()
                                .debug_selector(move || format!("{id}-remove"))
                                .child(remove.button()),
                        );
                        row.actions(Some(actions))
                            .render(content)
                            .debug_selector(move || id.into())
                    },
                ))
            }
        }

        for layout in [MediaLayout::List, MediaLayout::Grid] {
            let mut app = TestAppContext::build(TestDispatcher::new(0), None);
            app.update(gpui_kit::init);
            let (_, cx) = app.add_window_view(|window, _| {
                window.set_rem_size(crate::ui::BASE_REM_SIZE);
                Rows(layout)
            });
            cx.run_until_parked();
            let mut offset = |id: &'static str, button: &'static str| {
                let row = cx.debug_bounds(id).unwrap();
                let remove = cx.debug_bounds(button).unwrap();
                (row.right() - remove.right(), remove.top() - row.top(), remove.size)
            };
            let later = offset("later", "later-remove");
            assert_eq!(offset("history", "history-remove"), later);
            assert_eq!(offset("favorites", "favorites-remove"), later);
            assert_eq!(offset("single", "single-remove"), later);
        }
    }

    #[test]
    fn grid_actions_stay_visible_under_the_pointer_and_block_the_underlying_video() {
        use gpui_kit::{
            Context, MouseButton, Render, TestAppContext, TestDispatcher, assets::IconName, point,
        };

        #[derive(Default)]
        struct Grid {
            actions: Vec<&'static str>,
            disabled: bool,
            presses: usize,
            opens: usize,
        }

        impl Render for Grid {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let mut palette = Palette::DARK;
                palette.popover = 0x123456;
                let row = VideoRow::new("video", MediaLayout::Grid, MediaRow::new(720., 1.), palette);
                let content = row
                    .content("视频", "", Some(div().size_full()))
                    .on_mouse_down(MouseButton::Left, cx.listener(|view, _, _, _| view.presses += 1))
                    .on_click(cx.listener(|view, _, _, _| view.opens += 1));
                let action = |id: &'static str, icon| {
                    div().debug_selector(move || id.into()).child(
                        RowActions::icon_button(id, icon, id)
                            .disabled(self.disabled)
                            .on_click(cx.listener(move |view, _, _, _| view.actions.push(id))),
                    )
                };
                let actions = RowActions::default()
                    .child(action("later", IconName::Clock))
                    .child(action("remove", IconName::Trash));
                div()
                    .w(px(300.))
                    .h(px(260.))
                    .child(row.actions(Some(actions)).render(content))
            }
        }

        let mut app = TestAppContext::build(TestDispatcher::new(0), None);
        app.update(gpui_kit::init);
        let (view, cx) = app.add_window_view(|_, _| Grid::default());
        cx.run_until_parked();
        let visible = |cx: &mut gpui_kit::VisualTestContext| {
            cx.update(|window, app| {
                window.draw(app).clear(app);
                window
                    .painted_quads()
                    .iter()
                    .any(|quad| quad.background == rgb(0x123456).opacity(0.65).into())
            })
        };
        let outside = point(px(340.), px(60.));
        let cover = point(px(60.), px(60.));
        cx.simulate_mouse_move(outside, None, Default::default());
        assert!(!visible(cx));
        cx.simulate_mouse_move(cover, None, Default::default());
        assert!(visible(cx));
        for id in ["later", "remove"] {
            let position = cx.debug_bounds(id).unwrap().center();
            cx.simulate_mouse_move(position, None, Default::default());
            assert!(visible(cx), "{id} disappeared on hover");
            cx.simulate_click(position, Default::default());
        }
        view.update(cx, |view, cx| {
            view.disabled = true;
            cx.notify();
        });
        cx.run_until_parked();
        let disabled = cx.debug_bounds("remove").unwrap().center();
        cx.simulate_click(disabled, Default::default());
        view.update(cx, |view, _| {
            assert_eq!(view.actions, ["later", "remove"]);
            assert_eq!((view.presses, view.opens), (0, 0));
        });
        cx.simulate_mouse_move(outside, None, Default::default());
        assert!(!visible(cx));
        cx.simulate_click(cover, Default::default());
        view.update(cx, |view, _| assert_eq!((view.presses, view.opens), (1, 1)));
    }
}
