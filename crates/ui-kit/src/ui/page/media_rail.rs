use gpui_kit::{
    AnyElement, Context, Div, FontWeight, ScrollHandle, Stateful,
    assets::IconName,
    component::{
        Disableable, Icon, Sizable,
        button::{Button, ButtonVariants},
    },
    div,
    prelude::*,
    px,
};
use ui_core::preferences::Settings;
use super::{CardGrid, icon_button};

pub struct MediaRail<'a> {
    grid: CardGrid,
    scroll: &'a ScrollHandle,
    count: usize,
    scale: f32,
    reserve_overflow: bool,
}

impl<'a> MediaRail<'a> {
    pub fn new(width: f32, settings: &Settings, scroll: &'a ScrollHandle, count: usize) -> Self {
        let grid = CardGrid::media_rail(width, settings);
        Self::from_grid(grid, settings.scale(), scroll, count)
    }

    pub fn from_grid(grid: CardGrid, scale: f32, scroll: &'a ScrollHandle, count: usize) -> Self {
        Self {
            grid,
            scroll,
            count,
            scale,
            reserve_overflow: false,
        }
    }

    pub fn preview(width: f32, settings: &Settings, scroll: &'a ScrollHandle, count: usize) -> Self {
        Self {
            reserve_overflow: true,
            ..Self::new(width, settings, scroll, count)
        }
    }

    pub fn width(&self) -> f32 {
        if !self.reserve_overflow && self.count <= usize::from(self.grid.columns) {
            return self.grid.width;
        }
        let columns = f32::from(self.grid.columns);
        ((self.grid.width * columns - self.grid.gap) / (columns + 0.18)).max(1.)
    }

    fn height(&self) -> gpui_kit::Pixels {
        px(self.width() * 9. / 16. + 48. * self.scale)
    }

    pub fn placeholder(&self, cx: &gpui_kit::App) -> Div {
        use gpui_kit::component::ActiveTheme;
        let fill = cx.theme().skeleton;
        div()
            .w_full()
            .h(self.height())
            .flex_none()
            .flex()
            .gap_x(px(self.grid.gap))
            .overflow_hidden()
            .children((0..=self.grid.columns).map(|_| {
                div()
                    .flex_none()
                    .w(px(self.width()))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        crate::ui::cover_surface(crate::ui::COVER_RADIUS, cx)
                            .h(px(self.width() * 9. / 16.))
                            .flex_none(),
                    )
                    .child(div().w_4_5().h_3().rounded_sm().bg(fill))
                    .child(div().w_2_5().h_2().rounded_sm().bg(fill))
            }))
    }

    pub fn gap(&self) -> f32 {
        self.grid.gap
    }

    pub fn row(&self, items: impl IntoIterator<Item = impl IntoElement>) -> Stateful<Div> {
        let viewport = div()
            .id("viewport")
            .w_full()
            .flex()
            .gap_x(px(self.grid.gap))
            .children(items);
        crate::ui::browse::horizontal_strip(div().id("media-row").w_full(), viewport, self.scroll)
    }

    pub fn items<V: 'static>(
        &self,
        cx: &Context<V>,
        item: impl Fn(&V, usize, f32, &Context<V>) -> Option<AnyElement> + 'static,
    ) -> Stateful<Div> {
        let width = self.width();
        let grid = CardGrid { width, ..self.grid };
        let height = self.height();
        self.row([grid.horizontal_items(self.count, height, cx, move |view, index, cx| {
            item(view, index, width, cx)
        })])
    }

    pub fn on_near_end<V: 'static>(
        &self,
        section: Div,
        cx: &Context<V>,
        append: impl Fn(&mut V, &mut Context<V>) + Clone + 'static,
    ) -> Div {
        let view = cx.weak_entity();
        let scroll = self.scroll.clone();
        let empty = self.count == 0;
        section.on_children_prepainted(move |children, window, cx| {
            let Some(row) = children.last() else { return };
            if row.is_empty() || !row.intersects(&window.content_mask().bounds) {
                return;
            }
            if empty || scroll.max_offset().x + scroll.offset().x <= row.size.width {
                let view = view.clone();
                let append = append.clone();
                window.defer(cx, move |_, cx| {
                    let _ = view.update(cx, append);
                });
            }
        })
    }

    pub fn reveal(&self, position: usize) {
        let width = self.width();
        let left = px(position as f32 * (width + self.gap()));
        let viewport = px((self.grid.width + self.gap()) * f32::from(self.grid.columns) - self.gap());
        let mut offset = self.scroll.offset();
        offset.x = offset.x.clamp(-left, -left + (viewport - px(width)).max(px(0.)));
        self.scroll.set_offset(offset);
    }

    pub fn controls(&self, actions: Div) -> Div {
        let mut actions = actions.flex().items_center().gap_1();
        let columns = usize::from(self.grid.columns);
        if self.count > columns {
            let stride = self.width() + self.grid.gap;
            let step = px(stride * columns as f32);
            let end =
                px(stride * self.count as f32 - (self.grid.width + self.grid.gap) * columns as f32);
            let offset = -self.scroll.offset().x;
            for (id, icon, tooltip, delta, disabled) in [
                ("previous", IconName::ChevronLeft, "上一页", step, offset <= px(0.5)),
                ("next", IconName::ChevronRight, "下一页", -step, end - offset <= px(0.5)),
            ] {
                let scroll = self.scroll.clone();
                actions = actions.child(icon_button(id, icon, tooltip).disabled(disabled).on_click(
                    move |_, window, _| {
                        crate::ui::browse::scroll_by(&scroll, delta, window);
                    },
                ));
            }
        }
        actions
    }

    pub fn heading(&self, title: impl IntoElement, actions: Div, more: Button) -> Div {
        let actions = self.controls(actions);
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_1()
            .child(div().font_weight(FontWeight::SEMIBOLD).child(title))
            .child(
                actions.child(
                    more.ghost()
                        .small()
                        .child(Icon::new(IconName::ChevronRight).size(px(12. * self.scale))),
                ),
            )
    }
}

pub fn media_card(
    id: impl Into<gpui_kit::ElementId>,
    title: &str,
    subtitle: String,
    cover: Div,
    width: f32,
    palette: super::Palette,
) -> Stateful<Div> {
    div()
        .id(id)
        .w(px(width))
        .flex_none()
        .overflow_hidden()
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .relative()
                .w_full()
                .aspect_ratio(16. / 9.)
                .child(div().absolute().inset_0().child(cover)),
        )
        .child(
            div()
                .text_sm()
                .font_weight(palette.title_weight())
                .truncate()
                .child(title.to_owned()),
        )
        .child(
            crate::ui::caption(palette)
                .text_xs()
                .pr(crate::ui::rem(22.))
                .truncate()
                .child(subtitle),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_narrow_rail_reveals_keyboard_selection_without_wrapping() {
        use gpui_kit::{TestAppContext, TestDispatcher, Window};

        struct Page(ScrollHandle);
        impl Render for Page {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let rail = MediaRail::from_grid(CardGrid::fit(340., 16., 1), 1., &self.0, 4);
                let cards = div()
                    .flex()
                    .flex_none()
                    .gap_x(px(rail.gap()))
                    .children((0..4).map(|_| div().flex_none().w(px(rail.width())).h(px(180.))));
                div().w(px(340.)).child(rail.row([cards]))
            }
        }

        let mut app = TestAppContext::build(TestDispatcher::new(0), None);
        app.update(gpui_kit::init);
        let scroll = ScrollHandle::new();
        let (_, cx) = app.add_window_view(|_, _| Page(scroll.clone()));
        cx.run_until_parked();
        assert_eq!(scroll.bounds().size.height, px(180.));
        let rail = MediaRail::from_grid(CardGrid::fit(340., 16., 1), 1., &scroll, 4);
        assert!(scroll.max_offset().x > px(2. * rail.width()));
        rail.reveal(3);
        assert!((scroll.offset().x + scroll.max_offset().x).abs() < px(1.));
        rail.reveal(0);
        assert_eq!(scroll.offset().x, px(0.));
    }

    #[test]
    fn wheel_scrolls_the_rail_until_each_edge_and_trackpad_keeps_its_axis() {
        use gpui_kit::{
            ScrollDelta, ScrollEvent, ScrollSource, TestAppContext, TestDispatcher, TouchPhase, Window,
            point,
        };

        struct Page(ScrollHandle, ScrollHandle, usize);
        impl Render for Page {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let rail = MediaRail::from_grid(CardGrid::fit(650., 16., 2), 1., &self.1, self.2);
                div()
                    .id("page")
                    .w(px(650.))
                    .h(px(300.))
                    .overflow_y_scroll()
                    .track_scroll(&self.0)
                    .child(rail.items(cx, |_, _, width, _| {
                        Some(div().w(px(width)).flex_none().into_any_element())
                    }))
                    .child(div().h(px(600.)))
            }
        }

        let mut app = TestAppContext::build(TestDispatcher::new(0), None);
        app.update(gpui_kit::init);
        let page = ScrollHandle::new();
        let rail = ScrollHandle::new();
        let (view, cx) = app.add_window_view(|_, _| Page(page.clone(), rail.clone(), 15));
        cx.run_until_parked();
        let mut scroll = |source, delta| {
            cx.simulate_event(ScrollEvent {
                position: point(px(50.), px(60.)),
                source,
                delta,
                touch_phase: TouchPhase::Moved,
                ..Default::default()
            });
            cx.run_until_parked();
        };
        let down = ScrollDelta::Lines(point(0., -1.));
        scroll(ScrollSource::Wheel, down);
        let first = rail.offset().x;
        assert!(first < px(0.));
        assert_eq!(page.offset().y, px(0.));
        scroll(ScrollSource::Wheel, ScrollDelta::Pixels(point(px(0.), px(-10.))));
        assert_eq!(rail.offset().x, first - px(10.));
        assert_eq!(page.offset().y, px(0.));
        scroll(ScrollSource::Trackpad, ScrollDelta::Pixels(point(px(0.), px(-5.))));
        assert_eq!(rail.offset().x, first - px(10.));
        assert_eq!(page.offset().y, px(-5.));
        let top = page.offset().y;
        scroll(ScrollSource::Wheel, ScrollDelta::Lines(point(-1., 0.)));
        assert!(rail.offset().x < first - px(10.));
        assert_eq!(page.offset().y, top);
        scroll(ScrollSource::Wheel, ScrollDelta::Lines(point(0., -1000.)));
        assert_eq!(rail.offset().x, -rail.max_offset().x);
        assert_eq!(page.offset().y, top);
        scroll(ScrollSource::Wheel, down);
        assert!(page.offset().y < top);
        assert_eq!(rail.offset().x, -rail.max_offset().x);
        let top = page.offset().y;
        scroll(ScrollSource::Wheel, ScrollDelta::Lines(point(0., 1000.)));
        assert_eq!(rail.offset().x, px(0.));
        assert_eq!(page.offset().y, top);
        scroll(ScrollSource::Wheel, ScrollDelta::Lines(point(0., 1.)));
        assert!(page.offset().y > top);
        assert_eq!(rail.offset().x, px(0.));
        view.update(cx, |view, cx| {
            view.2 = 1;
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(rail.max_offset().x, px(0.));
        let top = page.offset().y;
        cx.simulate_event(ScrollEvent {
            position: rail.bounds().center(),
            source: ScrollSource::Wheel,
            delta: down,
            touch_phase: TouchPhase::Moved,
            ..Default::default()
        });
        cx.run_until_parked();
        assert!(page.offset().y < top);
    }

    #[test]
    fn trackpad_and_arrows_prefetch_before_the_end_without_moving_existing_cards() {
        use gpui_kit::{
            Modifiers, ScrollDelta, ScrollEvent, ScrollSource, TestAppContext, TestDispatcher,
            TouchPhase, Window, component::Root, point,
        };
        use std::{cell::Cell, rc::Rc};

        struct Page {
            scroll: ScrollHandle,
            count: usize,
            next: Rc<Cell<gpui_kit::Point<gpui_kit::Pixels>>>,
        }

        impl Render for Page {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let rail =
                    MediaRail::from_grid(CardGrid::fit(650., 16., 2), 1., &self.scroll, self.count);
                let next = self.next.clone();
                let controls = rail.controls(div()).on_children_prepainted(move |buttons, _, _| {
                    next.set(buttons.last().unwrap().center());
                });
                let section =
                    div()
                        .w(px(650.))
                        .child(controls)
                        .child(rail.items(cx, |_, _, width, _| {
                            Some(div().w(px(width)).flex_none().into_any_element())
                        }));
                rail.on_near_end(section, cx, |page, cx| {
                    page.count += 6;
                    cx.notify();
                })
            }
        }

        let mut app = TestAppContext::build(TestDispatcher::new(0), None);
        app.update(gpui_kit::init);
        let scroll = ScrollHandle::new();
        let next = Rc::new(Cell::default());
        let page = app.update(|cx| {
            cx.new(|_| Page {
                scroll: scroll.clone(),
                count: 6,
                next: next.clone(),
            })
        });
        let (_, cx) = app.add_window_view(|window, cx| Root::new(page.clone(), window, cx));
        cx.run_until_parked();
        assert_eq!(cx.update(|_, cx| page.read(cx).count), 6);
        let target = scroll.max_offset().x - px(400.);
        cx.simulate_event(ScrollEvent {
            position: scroll.bounds().center(),
            source: ScrollSource::Trackpad,
            delta: ScrollDelta::Pixels(point(-target, px(0.))),
            touch_phase: TouchPhase::Moved,
            ..Default::default()
        });
        cx.run_until_parked();
        assert_eq!(cx.update(|_, cx| page.read(cx).count), 12);
        assert_eq!(scroll.offset().x, -target);
        for expected in [12, 12, 18] {
            cx.simulate_click(next.get(), Modifiers::default());
            cx.run_until_parked();
            assert_eq!(cx.update(|_, cx| page.read(cx).count), expected);
        }
    }

    #[test]
    fn preview_keeps_card_width_and_following_section_position_while_loading() {
        use gpui_kit::{TestAppContext, TestDispatcher, Window, component::Root};

        #[derive(Default)]
        struct View {
            scroll: ScrollHandle,
            next: ScrollHandle,
            count: usize,
            width: f32,
        }
        impl Render for View {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let rail =
                    MediaRail::preview(self.width, &Settings::default(), &self.scroll, self.count);
                let heading = rail.heading("继续观看", div(), Button::new("more").label("查看全部"));
                let row = if self.count == 0 {
                    rail.placeholder(cx).into_any_element()
                } else {
                    rail.items(cx, |_, index, width, _| {
                        Some(
                            media_card(
                                ("item", index),
                                "视频",
                                "作者".into(),
                                div(),
                                width,
                                super::super::Palette::LIGHT,
                            )
                            .into_any_element(),
                        )
                    })
                    .into_any_element()
                };
                div()
                    .flex()
                    .flex_col()
                    .w(px(self.width))
                    .gap_1()
                    .child(heading)
                    .child(row)
                    .child(div().id("next-section").h_2().track_scroll(&self.next))
            }
        }
        let mut app = TestAppContext::build(TestDispatcher::new(0), None);
        app.update(gpui_kit::init);
        let mut entity = None;
        let (_, cx) = app.add_window_view(|window, cx| {
            let view = cx.new(|_| View { width: 650., ..View::default() });
            entity = Some(view.clone());
            Root::new(view, window, cx)
        });
        let entity = entity.unwrap();
        for width in [340., 650., 1574.] {
            let mut baseline = None;
            for count in [0, 1, 3, 40] {
                cx.update(|_, cx| {
                    entity.update(cx, |view, cx| {
                        view.width = width;
                        view.count = count;
                        cx.notify();
                    })
                });
                cx.run_until_parked();
                cx.update(|_, cx| {
                    let view = entity.read(cx);
                    let top = view.next.bounds().top();
                    assert!(top > px(100.));
                    let rail = MediaRail::preview(width, &Settings::default(), &view.scroll, count);
                    let layout = (top, rail.width());
                    assert_eq!(*baseline.get_or_insert(layout), layout, "width {width}, count {count}");
                });
            }
        }
    }

    #[test]
    fn rail_builds_visible_cards_and_preloads_half_a_viewport_ahead() {
        use std::cell::RefCell;
        use gpui_kit::{TestAppContext, TestDispatcher, Window, component::Root, point};

        #[derive(Default)]
        struct View {
            scroll: ScrollHandle,
            built: RefCell<Vec<usize>>,
        }
        impl Render for View {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let rail = MediaRail::from_grid(CardGrid::fit(650., 16., 6), 1., &self.scroll, 150);
                div().w(px(650.)).child(rail.items(cx, |view, index, width, _| {
                    view.built.borrow_mut().push(index);
                    Some(div().w(px(width)).flex_none().into_any_element())
                }))
            }
        }
        let mut app = TestAppContext::build(TestDispatcher::new(0), None);
        app.update(gpui_kit::init);
        let mut entity = None;
        let (_, cx) = app.add_window_view(|window, cx| {
            let view = cx.new(|_| View::default());
            entity = Some(view.clone());
            Root::new(view, window, cx)
        });
        let entity = entity.unwrap();
        for (offset, expected) in [(0., 0..10), (-1500., 13..24), (-30000., 142..150)] {
            cx.update(|_, cx| {
                entity.update(cx, |view, cx| {
                    view.built.get_mut().clear();
                    view.scroll.set_offset(point(px(offset), px(0.)));
                    cx.notify();
                })
            });
            cx.run_until_parked();
            cx.update(|_, cx| {
                let mut built = entity.read(cx).built.borrow().clone();
                built.sort_unstable();
                built.dedup();
                assert_eq!(built, expected.collect::<Vec<_>>());
            });
        }
    }

    #[test]
    fn rails_show_a_hint_of_the_next_card_only_when_scrollable() {
        let scroll = ScrollHandle::new();
        for (width, columns) in [(340., 1), (650., 2), (1574., 5)] {
            let grid = CardGrid::fit(width, 16., columns);
            let count = usize::from(columns);
            let full = MediaRail::from_grid(grid, 1., &scroll, count);
            assert_eq!(full.width(), grid.width);
            let long = MediaRail::from_grid(grid, 1., &scroll, count + 1);
            let peek = width - f32::from(columns) * (long.width() + long.gap());
            assert!((0.15..=0.20).contains(&(peek / long.width())));
        }
    }
}
