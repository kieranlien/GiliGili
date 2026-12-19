use gpui_kit::{
    App, Context, Div, Entity, Render, StyleRefinement, Subscription, Task, Window, div, prelude::*, px,
    rgb,
};
use media_core::playback::OutputGate;

struct Spectrum {
    gate: OutputGate,
    samples: [f32; 8],
    accent: u32,
    stream: Option<Task<()>>,
    _visibility: Subscription,
}

impl Spectrum {
    fn listen(&mut self, visible: bool, cx: &mut Context<Self>) {
        if !visible || cx.reduce_motion() {
            self.stream = None;
            self.samples.fill(0.);
        } else if self.stream.is_none() {
            let rx = self.gate.subscribe_levels();
            self.stream = Some(cx.spawn(async move |view, cx| {
                while let Ok(level) = rx.recv().await {
                    if view
                        .update(cx, |view, cx| {
                            if cx.reduce_motion() {
                                view.stream = None;
                                cx.notify();
                                return;
                            }
                            if level == 0. && view.samples[0] == 0. {
                                return;
                            }
                            view.samples.rotate_right(1);
                            view.samples[0] = level;
                            cx.notify();
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            }));
        }
    }
}

impl Render for Spectrum {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        bars(self.accent, &self.samples, cx.reduce_motion())
    }
}

fn bars(accent: u32, samples: &[f32; 8], still: bool) -> Div {
    let count = 8;
    let peak = 18.;
    div()
        .flex()
        .items_center()
        .justify_center()
        .gap(px(2.))
        .size_full()
        .children((0..count).map(|i| {
            let weight = [0.48, 0.98, 0.68, 0.36, 0.79, 0.56, 0.92][i % 7];
            let energy = if still {
                0.68
            } else {
                let current = samples[0];
                let recent = samples[i];
                (current * 0.35 + recent * 0.65).min(current * 2.)
            };
            div()
                .w(px(2.))
                .h(px(2. + peak * weight * energy))
                .rounded_full()
                .bg(rgb(accent).opacity(0.8))
        }))
}

pub fn spectrum(gate: Option<OutputGate>, accent: u32, window: &mut Window, cx: &mut App) -> Div {
    let size = StyleRefinement::default().size_full();
    let frame = div().flex_none().w(px(30.)).h(px(20.));
    let Some(gate) = gate.filter(|_| !cx.reduce_motion()) else {
        return frame.child(bars(accent, &[0.; 8], cx.reduce_motion()));
    };
    let slot = window.use_keyed_state("audio-spectrum", cx, |window, cx| {
        cx.new(|cx| Spectrum {
            gate: gate.clone(),
            accent,
            samples: [0.; 8],
            stream: None,
            _visibility: cx.observe_window_visibility(
                window,
                |view: &mut Spectrum, visibility, _, cx| {
                    view.listen(visibility.is_visible(), cx);
                    cx.notify();
                },
            ),
        })
    });
    let child: Entity<Spectrum> = slot.read(cx).clone();
    child.update(cx, |view, cx| {
        if !view.gate.same_player(&gate) {
            view.stream = None;
            view.samples.fill(0.);
            view.gate = gate;
            cx.notify();
        }
        if view.accent != accent {
            view.accent = accent;
            cx.notify();
        }
        view.listen(window.is_visible(), cx);
    });
    frame.child(child.cached(size))
}
