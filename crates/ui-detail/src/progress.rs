use std::time::Duration;

use gpui_kit::{
    App, Bounds, Context, Entity, FocusHandle, Pixels, TextAlign, TextRun, Window,
    base::slider::{Slider, SliderIndicator, SliderState, SliderThumb, SliderTrack},
    canvas, div, fill, point, size,
    prelude::*,
    px, relative, rgb, white,
};
use media_core::playback::{Phase, ProgressStyle, Status};

use ui_kit::ui::{player::vod, tabular_numbers, theme::player as player_color};

use super::{DetailView, Load, Playback, Progress, timeline::WatchedLayer};

pub(super) const STRIP_INSET: f32 = 12.;

#[derive(Clone, Copy, Default)]
struct Sample {
    position: f64,
    duration: f64,
    buffer_end: f64,
    seekable: bool,
    dragging: bool,
}

impl Sample {
    fn for_playback(
        playback: &Playback,
        resume_position: Option<Duration>,
        part_duration: impl FnOnce() -> Option<Duration>,
    ) -> Self {
        let (position, duration) = match playback {
            Playback::Active { status, progress, initial, .. } => {
                if status.phase != Phase::Loading || initial.position.is_none() {
                    return Self::from((status.as_ref(), progress));
                }
                (initial.position, status.duration)
            }
            Playback::Idle => (resume_position, 0.),
            Playback::Resolving(start) | Playback::Failed { retry: Some(start), .. } => {
                (start.position, 0.)
            }
            Playback::Failed { retry: None, .. } => return Self::default(),
        };
        let Some(position) = position else {
            return Self::default();
        };
        Self {
            position: position.as_secs_f64(),
            duration: if duration > 0. {
                duration
            } else {
                part_duration().unwrap_or_default().as_secs_f64()
            },
            ..Self::default()
        }
    }

    fn fraction(self, seconds: f64) -> f32 {
        if self.duration > 0. && seconds.is_finite() {
            (seconds / self.duration).clamp(0., 1.) as f32
        } else {
            0.
        }
    }
}

impl From<(&Status, &Progress)> for Sample {
    fn from((status, progress): (&Status, &Progress)) -> Self {
        Self {
            position: progress.position(status.position),
            duration: status.duration,
            buffer_end: status.stats.buffer_end_seconds.unwrap_or_default(),
            seekable: super::seek::can_seek(status),
            dragging: matches!(progress, Progress::Dragging(_)),
        }
    }
}

pub(super) struct ProgressViews {
    pub(super) track: Entity<ProgressTrack>,
    pub(super) time: Entity<ProgressTime>,
    pub(super) watched: Entity<WatchedLayer>,
    latest: Sample,
    visible: bool,
    accent: u32,
}

impl ProgressViews {
    pub(super) fn new(slider: &Entity<SliderState>, focus: &FocusHandle, cx: &mut App) -> Self {
        Self {
            track: cx.new(|_| ProgressTrack {
                slider: slider.clone(),
                focus: focus.clone(),
                paint: Paint::default(),
                accent: player_color::INK,
                seekable: false,
                hovered: false,
            }),
            time: cx.new(|_| ProgressTime::default()),
            watched: cx.new(|_| WatchedLayer::default()),
            latest: Sample::default(),
            visible: false,
            accent: player_color::INK,
        }
    }

    pub(super) fn set_hovered(&self, hovered: bool, cx: &mut App) {
        if self.track.read(cx).hovered != hovered {
            self.track.update(cx, |track, cx| {
                track.hovered = hovered;
                cx.notify();
            });
        }
    }

    pub(super) fn set_compact(&self, compact: bool, cx: &mut App) {
        if self.time.read(cx).compact != compact {
            self.time.update(cx, |time, cx| {
                time.compact = compact;
                cx.notify();
            });
        }
    }

    pub(super) fn sync_watched(&self, detail: &DetailView, window: &mut Window, cx: &mut App) {
        if !self.visible {
            return;
        }
        let track = self.track.read(cx);
        let width = f32::from(track.slider.read(cx).bounds().size.width) * window.scale_factor();
        let duration = self.latest.duration;
        let seconds_per_pixel = if width > 0. {
            duration / f64::from(width)
        } else {
            0.
        };
        self.watched.update(cx, |layer, cx| {
            layer.sync(detail, window, duration, self.accent, seconds_per_pixel, cx);
        });
    }

    fn sync(
        &mut self,
        sample: Sample,
        visible: bool,
        force: bool,
        accent: u32,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.latest = sample;
        let was_visible = std::mem::replace(&mut self.visible, visible);
        let accent_changed = std::mem::replace(&mut self.accent, accent) != accent;
        if !was_visible && !visible && !force && !accent_changed {
            return;
        }
        self.refresh(force, window, cx);
    }

    fn refresh(&self, force: bool, window: &mut Window, cx: &mut App) {
        let sample = self.latest;
        let visible = self.visible;
        let accent = self.accent;
        let publish_value = window.is_a11y_active()
            && (force || self.time.read(cx).label.position != sample.position as u64);
        self.track.update(cx, |track, cx| {
            let width = f32::from(track.slider.read(cx).bounds().size.width) * window.scale_factor();
            let changed = track.paint.update(sample, width, visible, force || publish_value);
            let style_changed = track.seekable != sample.seekable || track.accent != accent;
            track.seekable = sample.seekable;
            track.accent = accent;
            let fraction = track.paint.fraction;
            let sync = (visible || force)
                && !sample.dragging
                && track.slider.read(cx).percentage().end != fraction;
            if !style_changed && !changed && !sync {
                return;
            }
            let repaint = !style_changed
                && !publish_value
                && !sample.dragging
                && !track.interactive(window)
                && window.repaint_region(cx.entity_id());
            if sync {
                track.slider.update(cx, |slider, cx| {
                    if repaint {
                        *slider = std::mem::replace(slider, SliderState::new()).default_value(fraction);
                    } else {
                        slider.set_value(fraction, window, cx);
                    }
                });
            }
            if !repaint {
                cx.notify();
            }
        });
        self.time.update(cx, |time, cx| {
            let previous = time.label;
            if (visible || force)
                && time.label.update(sample)
                && (previous.duration != time.label.duration
                    || previous.position_digits() != time.label.position_digits()
                    || !window.repaint_region(cx.entity_id()))
            {
                cx.notify();
            }
        });
    }
}

#[derive(Default)]
struct Paint {
    active: bool,
    fraction: f32,
    buffered: f32,
}

impl Paint {
    fn update(&mut self, sample: Sample, width: f32, active: bool, force: bool) -> bool {
        let revealed = active && !self.active;
        self.active = active;
        let fraction = sample.fraction(sample.position);
        let buffered = sample.fraction(sample.buffer_end);
        let moved = (fraction - self.fraction).abs().max((buffered - self.buffered).abs()) * width >= 1.;
        if !(force || revealed || active && moved) {
            return false;
        }
        let changed = self.fraction != fraction || self.buffered != buffered;
        self.fraction = fraction;
        self.buffered = buffered;
        changed
    }

    fn paint_buffer(&self, mut rail: Bounds<Pixels>, radius: Pixels, window: &mut Window) {
        if self.buffered > self.fraction {
            rail.size.width *= self.buffered;
            window.paint_quad(
                fill(rail, rgb(player_color::INK).opacity(vod::BUFFER_OPACITY)).corner_radii(radius),
            );
        }
    }
}

pub(super) struct ProgressTrack {
    slider: Entity<SliderState>,
    focus: FocusHandle,
    paint: Paint,
    accent: u32,
    seekable: bool,
    hovered: bool,
}

impl ProgressTrack {
    fn interactive(&self, window: &Window) -> bool {
        self.hovered || self.focus.is_focused(window)
    }
}

impl Render for ProgressTrack {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let accent = rgb(self.accent);
        let interactive = self.interactive(window);
        let track = cx.weak_entity();
        let disabled = !self.seekable;
        let percent = self.slider.read(cx).percentage().end.clamp(0., 1.);
        let focused = self.focus.is_focused(window);
        let thumb_outline = 1.5;
        let thumb_diameter = if self.hovered { 11. } else { 8. };
        let thumb_size = thumb_diameter + 2. * thumb_outline;
        Slider::new(&self.slider)
            .accessibility_label("播放进度")
            .track_focus(&self.focus.clone().tab_stop(!disabled || focused))
            .disabled(disabled)
            .h(px(vod::TIMELINE_HEIGHT))
            .w_full()
            .child(
                SliderTrack::new(&self.slider)
                    .disabled(disabled)
                    .relative()
                    .size_full()
                    .child(
                        SliderIndicator::new(&self.slider)
                            .absolute()
                            .top(px(vod::RAIL_TOP))
                            .w_full()
                            .h(px(vod::RAIL_HEIGHT))
                            .rounded(px(vod::RAIL_HEIGHT / 2.))
                            .bg(rgb(player_color::TRACK))
                            .when(interactive && self.paint.buffered > percent, |rail| {
                                rail.child(
                                    div()
                                        .absolute()
                                        .left_0()
                                        .w(relative(self.paint.buffered))
                                        .h_full()
                                        .rounded(px(vod::RAIL_HEIGHT / 2.))
                                        .bg(rgb(player_color::INK).opacity(vod::BUFFER_OPACITY)),
                                )
                            })
                            .when(interactive, |rail| {
                                rail.child(
                                    div()
                                        .w(relative(percent))
                                        .h_full()
                                        .rounded(px(vod::RAIL_HEIGHT / 2.))
                                        .bg(accent),
                                )
                            })
                            .when(interactive && !disabled, |track| {
                                track.child(
                                    SliderThumb::new(&self.slider)
                                        .absolute()
                                        .left(relative(percent))
                                        .top(px((vod::RAIL_HEIGHT - thumb_size) / 2.))
                                        .ml(px(-thumb_size / 2.))
                                        .size(px(thumb_size))
                                        .rounded_full()
                                        .bg(rgb(player_color::STRIP))
                                        .child(
                                            div()
                                                .absolute()
                                                .inset(px(thumb_outline))
                                                .rounded_full()
                                                .bg(accent),
                                        )
                                        .when(focused, |thumb| {
                                            thumb.child(
                                                div()
                                                    .absolute()
                                                    .inset(px(-3.))
                                                    .rounded_full()
                                                    .border_1()
                                                    .border_color(rgb(player_color::INK)),
                                            )
                                        }),
                                )
                            }),
                    )
                    .when(!interactive, |bar| {
                        bar.child(
                            canvas(
                                |_, _, _| (),
                                move |bounds, _, window, cx| {
                                    let clip = bounds.dilate(px(thumb_size / 2.));
                                    window.paint_region(clip, cx, move |window, cx| {
                                        let Some(track) = track.upgrade() else {
                                            return false;
                                        };
                                        let track = track.read(cx);
                                        let percent =
                                            track.slider.read(cx).percentage().end.clamp(0., 1.);
                                        let mut rail = Bounds::new(
                                            point(bounds.left(), bounds.top() + px(vod::RAIL_TOP)),
                                            size(bounds.size.width, px(vod::RAIL_HEIGHT)),
                                        );
                                        let radius = px(vod::RAIL_HEIGHT / 2.);
                                        track.paint.paint_buffer(rail, radius, window);
                                        rail.size.width *= percent;
                                        window.paint_quad(fill(rail, accent).corner_radii(radius));
                                        if !disabled {
                                            let center = point(rail.right(), rail.center().y);
                                            let circle = |diameter: f32, color| {
                                                let diameter = px(diameter);
                                                fill(
                                                    Bounds::centered_at(
                                                        center,
                                                        size(diameter, diameter),
                                                    ),
                                                    color,
                                                )
                                                .corner_radii(diameter / 2.)
                                            };
                                            window.paint_quad(circle(
                                                thumb_size,
                                                rgb(player_color::STRIP),
                                            ));
                                            window.paint_quad(circle(thumb_diameter, accent));
                                        }
                                        false
                                    });
                                },
                            )
                            .absolute()
                            .size_full(),
                        )
                    }),
            )
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct TimeLabel {
    position: u64,
    duration: u64,
}

impl TimeLabel {
    fn position_digits(self) -> u32 {
        if self.duration >= 3600 {
            (self.position / 3600).max(1).ilog10() + 1
        } else {
            (self.position / 60).max(10).ilog10() + 1
        }
    }

    fn update(&mut self, sample: Sample) -> bool {
        let current = Self {
            position: sample.position as u64,
            duration: sample.duration as u64,
        };
        if *self == current {
            return false;
        }
        *self = current;
        true
    }
}

#[derive(Default)]
pub(super) struct ProgressTime {
    label: TimeLabel,
    compact: bool,
}

impl Render for ProgressTime {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let hours = self.label.duration >= 3600;
        let position = display_time(self.label.position, hours);
        let position = if window.is_a11y_active() {
            div()
                .text_color(white().opacity(0.92))
                .child(position)
                .into_any_element()
        } else {
            let mut run = TextRun {
                len: position.len(),
                font: window.text_style().font(),
                color: white().opacity(0.92),
                ..Default::default()
            };
            run.font.features = tabular_numbers();
            let width = window
                .text_system()
                .shape_line(position.into(), px(11.), std::slice::from_ref(&run), None)
                .width;
            let time = cx.weak_entity();
            canvas(
                |_, _, _| (),
                move |bounds, _, window, cx| {
                    window.paint_region(bounds, cx, move |window, cx| {
                        let Some(time) = time.upgrade() else { return false };
                        let text = display_time(time.read(cx).label.position, hours);
                        let line = window.text_system().shape_line(
                            text.into(),
                            px(11.),
                            std::slice::from_ref(&run),
                            None,
                        );
                        let _ = line.paint(
                            bounds.origin,
                            bounds.size.height,
                            TextAlign::Left,
                            None,
                            window,
                            cx,
                        );
                        false
                    });
                },
            )
            .w(width.ceil())
            .h(px(16.))
            .flex_none()
            .into_any_element()
        };
        let duration = display_time(self.label.duration, hours);
        div()
            .min_w_0()
            .flex()
            .items_center()
            .gap_1()
            .text_size(px(11.))
            .font_features(tabular_numbers())
            .line_height(px(16.))
            .whitespace_nowrap()
            .child(position)
            .when(!self.compact, |time| {
                time.child(div().text_color(white().opacity(0.30)).child("/")).child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_color(white().opacity(0.55))
                        .child(duration),
                )
            })
    }
}

fn display_time(seconds: u64, hours: bool) -> String {
    if hours {
        format!("{}:{:02}:{:02}", seconds / 3600, seconds / 60 % 60, seconds % 60)
    } else {
        format!("{:02}:{:02}", seconds / 60, seconds % 60)
    }
}

pub(super) struct ProgressMeter {
    paint: Paint,
    style: ProgressStyle,
}

impl Default for ProgressMeter {
    fn default() -> Self {
        Self {
            paint: Paint::default(),
            style: ProgressStyle::Hidden,
        }
    }
}

impl Render for ProgressMeter {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let height = if self.style == ProgressStyle::Thin { 2. } else { 4. };
        let meter = cx.weak_entity();
        canvas(
            |_, _, _| (),
            move |bounds, _, window, cx| {
                window.paint_region(bounds, cx, move |window, cx| {
                    if let Some(meter) = meter.upgrade() {
                        let paint = &meter.read(cx).paint;
                        paint.paint_buffer(bounds, px(0.), window);
                        let mut filled = bounds;
                        filled.size.width *= paint.fraction;
                        window.paint_quad(fill(filled, rgb(player_color::INK)));
                    }
                    false
                });
            },
        )
        .w_full()
        .h(px(height))
        .bg(rgb(player_color::TRACK))
    }
}

impl DetailView {
    pub(super) fn sync_progress(&self, force: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.surface != super::PlaybackSurface::Page
            || self.player_window.shows_placeholder()
            || !window.visibility().is_visible()
        {
            return;
        }
        let sample = Sample::for_playback(
            &self.playback,
            self.return_playback.and_then(|resume| resume.start.position),
            || {
                let Load::Ready(video) = &self.detail else {
                    return None;
                };
                let start = video.start.as_ref().ok()?;
                video.detail.part(Some(start.part)).ok()?.duration
            },
        );
        let force = force
            || !matches!(&self.playback, Playback::Active { status, progress: Progress::Following, .. } if status.phase == super::Phase::Playing);
        let scale = window.scale_factor();
        let accent = self.palette.player().accent;
        let visible = self.controls_shown(window);
        let style = self.options.progress_style;
        let meter = !visible && style != ProgressStyle::Hidden && sample.duration > 0.;
        let width = if self.is_player_fullscreen(window) {
            f32::from(gpui_kit::component::window_content_size(window).width)
        } else {
            self.controls.read(cx).width
        };
        self.controls.update(cx, |controls, cx| {
            controls
                .progress
                .sync(sample, visible, force && visible, accent, window, cx);
            controls.progress.sync_watched(self, window, cx);
        });
        self.progress_meter.update(cx, |meter_view, cx| {
            let moved = meter_view.paint.update(sample, width * scale, meter, meter && force);
            if meter_view.style != style || moved && !window.repaint_region(cx.entity_id()) {
                meter_view.style = style;
                cx.notify();
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::{Duration, Paint, Playback, Sample, TimeLabel};
    use media_core::playback::Start;

    #[test]
    fn playback_updates_slider_and_time_without_building_the_control_strip() {
        use super::*;
        use gpui_kit::{AppContext, TestAppContext, TestDispatcher};

        struct Strip {
            views: ProgressViews,
            renders: usize,
            track_updates: usize,
        }

        impl Render for Strip {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                self.renders += 1;
                div()
                    .w(px(500.))
                    .child(self.views.track.clone())
                    .child(self.views.time.clone())
            }
        }

        let mut app = TestAppContext::build(TestDispatcher::new(0), None);
        let (strip, cx) = app.add_window_view(|window, cx| {
            let slider = cx.new(|_| SliderState::new().max(1.).step(0.));
            let mut views = ProgressViews::new(&slider, &cx.focus_handle(), cx);
            views.sync(
                Sample {
                    duration: 100.,
                    seekable: true,
                    ..Default::default()
                },
                true,
                true,
                0x123456,
                window,
                cx,
            );
            cx.observe(&views.track, |strip: &mut Strip, _, _| strip.track_updates += 1)
                .detach();
            Strip { views, renders: 0, track_updates: 0 }
        });
        cx.run_until_parked();
        let renders = cx.update(|_, cx| strip.read(cx).renders);
        for position in [1., 1.5, 50., 99., 99.5, 99.99, 100.] {
            if position == 99.5 {
                cx.simulate_accessibility_activation();
                cx.run_until_parked();
            }
            let (previous, updates) =
                cx.update(|_, cx| (strip.read(cx).renders, strip.read(cx).track_updates));
            cx.update(|window, cx| {
                strip.update(cx, |strip, cx| {
                    strip.views.sync(
                        Sample {
                            position,
                            duration: 100.,
                            buffer_end: 75.,
                            seekable: true,
                            dragging: false,
                        },
                        true,
                        false,
                        0x123456,
                        window,
                        cx,
                    );
                })
            });
            cx.run_until_parked();
            cx.update(|window, cx| {
                let strip = strip.read(cx);
                let track = strip.views.track.read(cx);
                assert_eq!(track.paint.buffered, 0.75);
                assert_eq!(track.slider.read(cx).percentage().end, (position / 100.) as f32);
                assert_eq!(strip.views.time.read(cx).label.position, position as u64);
                if position >= 99.5 {
                    assert!(window.is_a11y_active());
                    assert_eq!(strip.track_updates > updates, position == 100.);
                    if position < 100. {
                        assert_eq!(strip.renders, previous);
                    }
                } else {
                    assert_eq!(strip.renders, renders);
                }
                assert_eq!(window.simulate_next_frame(cx), 0);
            });
        }
        for dragging in [true, false] {
            cx.update(|window, cx| {
                strip.update(cx, |strip, cx| {
                    let sample = Sample {
                        position: 25.,
                        duration: 100.,
                        buffer_end: 65.,
                        seekable: true,
                        dragging,
                    };
                    strip.views.sync(sample, true, false, 0x123456, window, cx);
                    let track = strip.views.track.read(cx);
                    assert_eq!(track.paint.buffered, 0.65);
                    assert_eq!(track.slider.read(cx).percentage().end, if dragging { 1. } else { 0.25 });
                    assert_eq!(strip.views.time.read(cx).label.position, 25);
                })
            });
            cx.run_until_parked();
        }
    }

    #[test]
    fn cold_history_progress_is_visible_before_and_during_resolution() {
        let start = Start {
            position: Some(Duration::from_secs(29)),
            paused: true,
        };
        let duration = || Some(Duration::from_secs(212));
        let mut time = TimeLabel::default();
        for (playback, resume_position) in
            [(Playback::Idle, start.position), (Playback::Resolving(start), None)]
        {
            let sample = Sample::for_playback(&playback, resume_position, duration);
            time.update(sample);
            assert_eq!((time.position, time.duration), (29, 212));
            assert!(!sample.seekable);
        }
    }

    #[test]
    fn retry_keeps_the_failed_position_without_enabling_seek() {
        let playback = Playback::Failed {
            error: app_core::RequestError::Retryable("interrupted".into()),
            retry: Some(Start {
                position: Some(Duration::from_secs(29)),
                paused: true,
            }),
        };
        let sample = Sample::for_playback(&playback, None, || Some(Duration::from_secs(212)));
        assert_eq!((sample.position, sample.duration), (29., 212.));
        assert!(!sample.seekable);
    }

    #[test]
    fn idle_player_without_a_pending_resume_stays_at_zero() {
        let sample = Sample::for_playback(&Playback::Idle, None, || Some(Duration::from_secs(212)));
        assert_eq!((sample.position, sample.duration), (0., 0.));
        assert!(!sample.seekable);
    }

    #[test]
    fn buffer_repaints_independently_and_resets_on_seek_or_missing_data() {
        use super::{Progress, Status};
        let mut status = Status {
            position: 10.,
            duration: 100.,
            ..Default::default()
        };
        let mut paint = Paint::default();
        let sample = |status: &Status| Sample::from((status, &Progress::Following));
        assert!(paint.update(sample(&status), 500., true, false));
        assert_eq!(paint.buffered, 0.);
        status.stats.buffer_end_seconds = Some(40.);
        assert!(paint.update(sample(&status), 500., true, false));
        assert_eq!((paint.fraction, paint.buffered), (0.1, 0.4));
        status.position = 11.;
        assert!(paint.update(sample(&status), 500., true, false));
        assert_eq!(paint.buffered, 0.4);
        status.stats.buffer_end_seconds = Some(101.);
        assert!(paint.update(sample(&status), 500., true, false));
        assert_eq!(paint.buffered, 1.);
        status.position = 2.;
        status.stats.buffer_end_seconds = Some(15.);
        assert!(paint.update(sample(&status), 500., true, false));
        assert_eq!(paint.buffered, 0.15);
        status.stats.buffer_end_seconds = None;
        assert!(paint.update(sample(&status), 500., true, false));
        assert_eq!(paint.buffered, 0.);
    }

    fn at(position: f64) -> Sample {
        Sample { position, duration: 1., ..Default::default() }
    }

    #[test]
    fn hidden_progress_keeps_its_visual_position_until_revealed() {
        let mut paint = Paint::default();
        assert!(paint.update(at(0.25), 128., true, false));
        assert!(!paint.update(at(0.5), 128., false, false));
        assert_eq!(paint.fraction, 0.25);
        assert!(paint.update(at(0.5), 128., true, false));
        assert_eq!(paint.fraction, 0.5);
    }

    #[test]
    fn routine_motion_repaints_after_one_physical_pixel() {
        let mut paint = Paint::default();
        assert!(paint.update(at(0.5), 128., true, false));
        assert!(!paint.update(at(0.5 + 1. / 256.), 128., true, false));
        assert!(paint.update(at(0.5 + 1. / 128.), 128., true, false));
    }

    #[test]
    fn routine_time_updates_only_when_the_displayed_second_changes() {
        let mut time = TimeLabel::default();
        let mut sample = Sample {
            position: 42.1,
            duration: 100.,
            ..Sample::default()
        };
        assert!(time.update(sample));
        sample.position = 42.9;
        assert!(!time.update(sample));
        sample.position = 43.;
        assert!(time.update(sample));
    }
}
