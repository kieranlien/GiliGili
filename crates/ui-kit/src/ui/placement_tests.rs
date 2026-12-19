use std::time::Duration;
use gpui_kit::{
    Anchor, Context, Modifiers, MouseButton, TestAppContext, TestDispatcher, Window,
    component::{Root, button::Button, popover::Popover, tooltip::ManagedTooltipExt},
    div, point,
    prelude::*,
    px,
};

struct Hint;

impl Render for Hint {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().debug_selector(|| "hint".into()).w(px(100.)).h(px(20.))
    }
}

struct Trigger {
    anchor: Option<Anchor>,
    edge: f32,
    near_bottom: bool,
}

impl Render for Trigger {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let x = (window.viewport_size().width - px(40.)) * self.edge;
        let trigger = div()
            .absolute()
            .left(x)
            .top(if self.near_bottom {
                window.viewport_size().height - px(44.)
            } else {
                px(150.)
            })
            .debug_selector(|| "trigger".into());
        div().size_full().child(match self.anchor {
            Some(anchor) => trigger
                .child(
                    Popover::new("test-popup")
                        .anchor(anchor)
                        .appearance(false)
                        .open(true)
                        .trigger(Button::new("open").size(px(40.)))
                        .child(div().debug_selector(|| "popup".into()).w(px(100.)).h(px(20.))),
                )
                .into_any_element(),
            None => trigger
                .id("tip")
                .size(px(40.))
                .managed_tooltip(|_, cx| cx.new(|_| Hint).into())
                .into_any_element(),
        })
    }
}

fn verify(anchor: Option<Anchor>, near_bottom: bool) {
    for edge in [0., 0.5, 1.] {
        let mut app = TestAppContext::build(TestDispatcher::new(0), None);
        app.update(gpui_kit::init);
        let view = app.update(|cx| cx.new(|_| Trigger { anchor, edge, near_bottom }));
        let executor = app.executor();
        let (_, cx) = app.add_window_view(|window, cx| Root::new(view, window, cx));
        cx.run_until_parked();
        let trigger = cx.debug_bounds("trigger").unwrap();
        let pointer = point(trigger.left() + px(3.), trigger.center().y);
        if anchor.is_none() {
            cx.simulate_mouse_move(pointer, None, Modifiers::default());
        }
        executor.advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        });
        let content = cx
            .debug_bounds(if anchor.is_some() { "popup" } else { "hint" })
            .unwrap();
        let margin = if anchor.is_some() { px(8.) } else { px(4.) };
        let width = cx.update(|window, _| window.viewport_size().width);
        assert_eq!(
            content.left(),
            (trigger.center().x - px(50.)).clamp(margin, width - margin - px(100.))
        );
        if anchor.is_none() {
            if near_bottom {
                assert!(content.bottom() <= trigger.top());
            } else {
                assert!(content.top() >= trigger.bottom());
            }
            cx.simulate_mouse_down(pointer, MouseButton::Left, Modifiers::default());
            cx.run_until_parked();
            assert!(cx.debug_bounds("hint").is_none());
        }
    }
}

#[test]
fn popovers_center_and_clamp_at_both_edges() {
    verify(Some(Anchor::BottomCenter), false);
    verify(Some(Anchor::TopCenter), false);
}

#[test]
fn tooltips_center_on_trigger_clamp_and_dismiss_on_press() {
    verify(None, false);
    verify(None, true);
}
