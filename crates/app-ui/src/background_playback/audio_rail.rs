use gpui_kit::{
    Context, Div, Entity, Render, StyleRefinement, Subscription, Window,
    base::slider::{
        Slider, SliderEvent, SliderIndicator, SliderState, SliderThumb, SliderTrack, SliderValue,
    },
    div,
    prelude::*,
    px, relative, rgb,
};

use crate::{
    MainView,
    navigation::Route,
    ui::{self, Palette, page, player},
};
use player::AudioTimeline;

const HIT_HEIGHT: f32 = 10.;

struct Rail {
    slider: Entity<SliderState>,
    timeline: AudioTimeline,
    palette: Palette,
    adjusting: bool,
    hover: bool,
    _events: Subscription,
}

impl MainView {
    pub(super) fn audio_rail(
        &self,
        timeline: AudioTimeline,
        palette: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let Some(Route::Detail { view, .. }) = self.playback_route() else {
            return div();
        };
        let owner = view.downgrade();
        let slot = window.use_keyed_state(("audio-rail", view.entity_id()), cx, |_, cx| {
            cx.new(|cx| {
                let slider = cx.new(|_| SliderState::new().max(1.).step(0.));
                let events = cx.subscribe(&slider, move |rail: &mut Rail, _, event, cx| {
                    rail.adjusting = matches!(event, SliderEvent::Change(_));
                    if let SliderEvent::Release(value) = event
                        && rail.timeline.seekable
                    {
                        let _ = owner.update(cx, |view, cx| view.seek_audio(value.end(), cx));
                    }
                    cx.notify();
                });
                Rail {
                    slider,
                    timeline,
                    palette,
                    adjusting: false,
                    hover: false,
                    _events: events,
                }
            })
        });
        let rail: Entity<Rail> = slot.read(cx).clone();
        rail.update(cx, |rail, cx| {
            if rail.timeline != timeline || rail.palette != palette {
                rail.timeline = timeline;
                rail.palette = palette;
                cx.notify();
            }
        });
        div()
            .absolute()
            .top_0()
            .left_0()
            .w_full()
            .h(px(HIT_HEIGHT))
            .child(rail.cached(StyleRefinement::default().size_full()))
    }
}

impl Render for Rail {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let timeline = self.timeline;
        let total = timeline.total.max(1) as f32;
        let position = (timeline.elapsed as f32 / total).min(1.);
        if !self.adjusting && self.slider.read(cx).value() != SliderValue::Single(position) {
            self.slider
                .update(cx, |slider, cx| slider.set_value(position, window, cx));
        }
        let expanded = timeline.seekable && (self.hover || self.adjusting);
        let progress =
            player::presence("audio-rail-hover", expanded, cx.reduce_motion(), window, cx).progress;
        let height = 2. + 2. * progress;
        let fraction = self.slider.read(cx).percentage().end.clamp(0., 1.);
        let accent = rgb(self.palette.accent);
        let indicator = SliderIndicator::new(&self.slider)
            .absolute()
            .top_0()
            .w_full()
            .h(px(height))
            .bg(rgb(self.palette.ink).opacity(0.09))
            .when_some(timeline.buffered, |rail, buffered| {
                rail.child(
                    div()
                        .absolute()
                        .left_0()
                        .h_full()
                        .w(relative((buffered as f32 / total).min(1.)))
                        .bg(rgb(self.palette.ink).opacity(player::vod::BUFFER_OPACITY)),
                )
            })
            .child(div().h_full().w(relative(fraction)).bg(accent))
            .when(progress > 0., |rail| {
                rail.child(
                    SliderThumb::new(&self.slider)
                        .absolute()
                        .left(relative(fraction))
                        .ml(px(-6.))
                        .top(px(height / 2. - 6.))
                        .size(px(12.))
                        .rounded_full()
                        .opacity(progress)
                        .bg(rgb(self.palette.chrome))
                        .child(div().absolute().inset(px(1.)).rounded_full().bg(accent)),
                )
            });
        let bounds = self.slider.read(cx).bounds();
        let width = bounds.size.width;
        div()
            .id("audio-rail-hotspot")
            .relative()
            .size_full()
            .on_hover(cx.listener(|rail, hover: &bool, _, cx| {
                rail.hover = *hover;
                cx.notify();
            }))
            .on_mouse_move(cx.listener(|rail, _, _, cx| {
                if rail.hover && !rail.adjusting {
                    cx.notify();
                }
            }))
            .child(
                Slider::new(&self.slider)
                    .horizontal()
                    .size_full()
                    .disabled(!timeline.seekable)
                    .accessibility_label("播放进度")
                    .child(
                        SliderTrack::new(&self.slider)
                            .relative()
                            .size_full()
                            .disabled(!timeline.seekable)
                            .when(timeline.seekable, |track| track.cursor_pointer())
                            .child(indicator),
                    ),
            )
            .when(expanded && width > px(0.), |rail| {
                let at = if self.adjusting {
                    fraction
                } else {
                    ((window.mouse_position().x - bounds.left()) / width).clamp(0., 1.)
                };
                let label = page::duration_label(std::time::Duration::from_secs((at * total) as u64));
                let bubble = px(24. + 8. * label.len() as f32).min(width);
                let left = (width * at - bubble / 2.).clamp(px(0.), width - bubble);
                rail.child(
                    div()
                        .absolute()
                        .bottom_full()
                        .mb_2()
                        .left(left)
                        .w(bubble)
                        .rounded_md()
                        .shadow_md()
                        .bg(rgb(self.palette.popover))
                        .border_1()
                        .border_color(self.palette.panel_border())
                        .text_color(rgb(self.palette.ink))
                        .text_xs()
                        .text_center()
                        .py_1()
                        .font_features(ui::tabular_numbers())
                        .child(label),
                )
            })
    }
}
