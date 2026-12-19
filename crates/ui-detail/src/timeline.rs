mod heat;

use ui_core::network::{Priority, ReadExecutor};
use std::{cell::Cell, num::NonZeroU64, rc::Rc, sync::Arc};

use gpui_kit::{
    Bounds, Context, DispatchPhase, Div, HitboxBehavior, IntoElement, MouseExitEvent, MouseMoveEvent,
    Pixels, Window, canvas,
    component::{
        button::Button,
        menu::{DropdownMenu, PopupMenuItem},
    },
    div, fill, point,
    prelude::*,
    px, rgb, size,
};
use ui_kit::ui::sprite_preview::SpritePreview;

use app_core::{
    Application,
    links::Bvid,
    segments::Behavior,
    timeline::{Chapter, Heatmap, Storyboard, TimeRange},
};

use media_core::playback::Status;

use super::progress::ProgressViews;
use heat::HeatLayer;

use ui_kit::ui::{player::vod, theme::player as color};

use super::{DetailView, Playback, timestamp};

#[derive(Default)]
pub(super) struct Timeline {
    video: Option<(Bvid, NonZeroU64)>,
    heat: Option<Rc<HeatLayer>>,
    chapters: Arc<[Chapter]>,
    preview: Option<SpritePreview>,
    hover: Option<Hover>,
    requests: Vec<gpui_kit::Task<()>>,
    deferred: Option<Rc<DeferredMetadata>>,
}

struct DeferredMetadata {
    aid: Option<NonZeroU64>,
    scheduled: Cell<bool>,
}

impl Timeline {
    fn take_deferred(
        &mut self,
        expected: Option<&Rc<DeferredMetadata>>,
    ) -> Option<Rc<DeferredMetadata>> {
        self.deferred
            .take_if(|pending| expected.is_none_or(|expected| Rc::ptr_eq(pending, expected)))
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Appearance {
    #[default]
    Standard,
    Dock {
        hovered: bool,
    },
}

impl Appearance {
    fn wave_bottom(self) -> f32 {
        match self {
            Self::Standard => vod::WAVE_BOTTOM,
            Self::Dock { .. } => vod::RAIL_TOP,
        }
    }

    fn layer_bounds(self, wave: bool) -> (f32, f32) {
        let height = match (self, wave) {
            (Self::Standard, false) => return (vod::WATCHED_TOP, vod::WATCHED_HEIGHT),
            (Self::Standard, true) => return (vod::WAVE_TOP, vod::WAVE_HEIGHT),
            (Self::Dock { .. }, false) => vod::WATCHED_HEIGHT,
            (Self::Dock { hovered: false }, true) => 11.,
            (Self::Dock { hovered: true }, true) => 19.,
        };
        (self.wave_bottom() - height, height)
    }

    fn heat_finish(self) -> heat::Finish {
        match self {
            Self::Standard => heat::Finish::Standard,
            Self::Dock { .. } => heat::Finish::Dock,
        }
    }
}

#[derive(Default)]
pub(super) struct WatchedLayer {
    duration: f64,
    wave: Option<Rc<HeatLayer>>,
    ranges: Rc<[TimeRange]>,
    accent: u32,
    appearance: Appearance,
}

impl WatchedLayer {
    pub(super) fn sync(
        &mut self,
        detail: &DetailView,
        window: &mut Window,
        duration: f64,
        accent: u32,
        seconds_per_pixel: f64,
        cx: &mut Context<Self>,
    ) {
        let ranges = detail.watched_ranges(cx);
        let appearance = detail.timeline_appearance(window);
        let same_wave = match (&self.wave, &detail.timeline.heat) {
            (Some(current), Some(next)) => Rc::ptr_eq(current, next),
            (None, None) => true,
            _ => false,
        };
        if same_wave
            && self.duration == duration
            && self.accent == accent
            && self.appearance == appearance
            && !ranges_moved(&self.ranges, ranges, seconds_per_pixel)
        {
            return;
        }
        let resized = self.appearance != appearance
            || self.wave.is_some() != detail.timeline.heat.is_some()
            || (self.duration > 0.) != (duration > 0.);
        self.duration = duration;
        self.wave = detail.timeline.heat.clone();
        if self.ranges.as_ref() != ranges {
            self.ranges = Rc::from(ranges);
        }
        self.accent = accent;
        self.appearance = appearance;
        if resized || !window.repaint_region(cx.entity_id()) {
            cx.notify();
        }
    }
}

impl Render for WatchedLayer {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let duration = self.duration;
        div()
            .absolute()
            .w_full()
            .when(duration.is_finite() && duration > 0., |layer| {
                let (top, height) = self.appearance.layer_bounds(self.wave.is_some());
                let view = cx.weak_entity();
                layer.top(px(top)).h(px(height)).child(
                    canvas(
                        |_, _, _| {},
                        move |bounds, (), window, cx| {
                            window.paint_region(bounds, cx, move |window, cx| {
                                let Some(view) = view.upgrade() else { return false };
                                let layer = view.read(cx);
                                let accent = rgb(layer.accent);
                                let finish = layer.appearance.heat_finish();
                                match &layer.wave {
                                    Some(wave) => wave.paint(
                                        bounds,
                                        layer.duration,
                                        &layer.ranges,
                                        accent,
                                        finish,
                                        window,
                                    ),
                                    None => heat::paint_flat(
                                        bounds,
                                        layer.duration,
                                        &layer.ranges,
                                        accent,
                                        finish,
                                        window,
                                    ),
                                }
                                false
                            });
                        },
                    )
                    .size_full(),
                )
            })
    }
}

fn ranges_moved(previous: &[TimeRange], next: &[TimeRange], seconds_per_pixel: f64) -> bool {
    let edge_moved = |a: f64, b: f64| a != b && (a - b).abs() >= seconds_per_pixel;
    previous.len() != next.len()
        || previous
            .iter()
            .zip(next)
            .any(|(a, b)| edge_moved(a.start(), b.start()) || edge_moved(a.end(), b.end()))
}

#[cfg(test)]
#[test]
fn watched_layers_accumulate_changes_until_an_edge_moves_one_pixel() {
    let previous = [TimeRange::new(10., 20.).unwrap()];
    let subpixel = [TimeRange::new(10., 20.75).unwrap()];
    let pixel = [TimeRange::new(10., 21.).unwrap()];
    assert!(!ranges_moved(&previous, &subpixel, 1.));
    assert!(ranges_moved(&previous, &pixel, 1.));
    assert!(ranges_moved(&previous, &[], 1.));
}

#[cfg(test)]
#[test]
fn dock_wave_grows_upward_from_the_rail_without_moving_the_seam() {
    let (idle_top, idle_height) = (Appearance::Dock { hovered: false }).layer_bounds(true);
    let (hover_top, hover_height) = (Appearance::Dock { hovered: true }).layer_bounds(true);
    let (flat_top, flat_height) = (Appearance::Dock { hovered: true }).layer_bounds(false);
    assert_eq!(idle_top + idle_height, vod::RAIL_TOP);
    assert_eq!(hover_top + hover_height, vod::RAIL_TOP);
    assert_eq!(flat_top + flat_height, vod::RAIL_TOP);
    assert!(hover_height > idle_height);
}

enum Metadata {
    Heat(Heatmap),
    Chapters(Vec<Chapter>),
    Storyboard(Storyboard),
}

#[derive(Clone, Copy, PartialEq)]
struct Hover {
    fraction: f32,
    width: Pixels,
}

impl DetailView {
    fn timeline_appearance(&self, window: &Window) -> Appearance {
        if self.is_player_fullscreen(window) && !self.media.audio_only {
            Appearance::Dock { hovered: self.timeline.hover.is_some() }
        } else {
            Appearance::Standard
        }
    }

    pub(super) fn load_cached_timeline(&mut self, cx: &mut Context<Self>) {
        let Some(cached) = self.mode.cached() else {
            return;
        };
        let key = cached.playlist.current();
        let video = (key.bvid.clone(), key.cid);
        let chapters = cached
            .info
            .chapters
            .iter()
            .map(|chapter| Chapter {
                start: chapter.start,
                end: chapter.end,
                title: chapter.title.clone(),
            })
            .collect();
        self.select_timeline(video, cx);
        self.timeline.chapters = chapters;
    }

    pub(super) fn load_timeline(
        &mut self,
        bvid: Bvid,
        cid: NonZeroU64,
        aid: Option<NonZeroU64>,
        cx: &mut Context<Self>,
    ) {
        self.select_timeline((bvid, cid), cx);
        self.timeline.deferred = Some(Rc::new(DeferredMetadata { aid, scheduled: Cell::new(false) }));
        if self.media.audio_only {
            self.load_deferred_timeline(None, Priority::Background, cx);
        }
    }

    pub(super) fn load_timeline_after_draw(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some(pending) = self.timeline.deferred.clone() else {
            return;
        };
        if pending.scheduled.replace(true) {
            return;
        }
        let view = cx.weak_entity();
        ui_kit::ui::after_next_draw(window, move |_, cx| {
            let _ = view.update(cx, |view, cx| {
                view.load_deferred_timeline(Some(&pending), Priority::Background, cx)
            });
        });
    }

    fn load_deferred_timeline(
        &mut self,
        expected: Option<&Rc<DeferredMetadata>>,
        preview_priority: Priority,
        cx: &mut Context<Self>,
    ) {
        let Some(pending) = self.timeline.take_deferred(expected) else {
            return;
        };
        let identity = ui_core::feed::BrowseIdentity::playback(cx);
        self.request_timeline(cx, Priority::Interactive, move |api, bvid, cid| {
            api.timeline()
                .video_chapters(bvid, cid, identity.cookie(api).ok()?.as_ref())
                .ok()
                .map(Metadata::Chapters)
        });
        if let Some(aid) = pending.aid {
            self.request_timeline(cx, Priority::Background, move |api, bvid, cid| {
                api.timeline()
                    .video_heat(bvid, cid, aid)
                    .ok()
                    .flatten()
                    .map(Metadata::Heat)
            });
        }
        self.request_timeline(cx, preview_priority, move |api, bvid, cid| {
            api.timeline()
                .video_storyboard(bvid, cid, identity.cookie(api).ok()?.as_ref())
                .map(Metadata::Storyboard)
        });
    }

    fn select_timeline(&mut self, video: (Bvid, NonZeroU64), cx: &mut Context<Self>) {
        self.clear_timeline(cx);
        self.timeline.video = Some(video);
    }

    pub(super) fn clear_timeline(&mut self, cx: &mut Context<Self>) {
        if let Some(preview) = self.timeline.preview.take() {
            preview.release(cx);
        }
        self.timeline = Timeline::default();
    }

    fn request_timeline(
        &mut self,
        cx: &mut Context<Self>,
        priority: Priority,
        fetch: impl FnOnce(&Application, &Bvid, NonZeroU64) -> Option<Metadata> + Send + 'static,
    ) {
        let Some((bvid, cid)) = self.timeline.video.clone() else {
            return;
        };
        let api = self.api.clone();
        self.timeline.requests.push(cx.spawn(async move |view, cx| {
            let data = cx
                .background_executor()
                .spawn_read(priority, async move { fetch(&api, &bvid, cid) })
                .await;
            let Some(data) = data else { return };
            let _ = view.update(cx, |view, cx| {
                match data {
                    Metadata::Heat(heat) => view.timeline.heat = Some(Rc::new(HeatLayer::new(heat))),
                    Metadata::Chapters(chapters) => view.timeline.chapters = chapters.into(),
                    Metadata::Storyboard(storyboard) => {
                        view.timeline.preview = Some(SpritePreview::new(storyboard));
                        view.load_hovered_sheet(cx);
                    }
                }
                cx.notify();
            });
        }));
    }

    fn load_hovered_sheet(&mut self, cx: &mut Context<Self>) {
        let Playback::Active { status, .. } = &self.playback else {
            return;
        };
        let Some(hover) = self.timeline.hover else {
            return;
        };
        let duration = status.duration;
        self.load_deferred_timeline(None, Priority::Interactive, cx);
        let Some(preview) = &mut self.timeline.preview else {
            return;
        };
        preview.seek(f64::from(hover.fraction) * duration, cx, |view| {
            view.timeline.preview.as_mut()
        });
    }

    pub(super) fn timeline(
        &self,
        status: &Status,
        progress: &ProgressViews,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let duration = status.duration;
        progress.set_hovered(self.timeline.hover.is_some(), cx);
        progress.sync_watched(self, window, cx);
        let has_duration = duration.is_finite() && duration > 0.;
        let view = cx.weak_entity();
        let cursor = canvas(
            |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
            move |bounds, hitbox, window, _| {
                let cancel = view.clone();
                ui_kit::ui::player::input::on_touch_drag_cancel(window, move |window, cx| {
                    let _ = cancel.update(cx, |view, cx| {
                        if let Playback::Active { progress, .. } = &mut view.playback
                            && matches!(progress, super::Progress::Dragging(_))
                        {
                            *progress = super::Progress::Following;
                            view.sync_progress(true, window, cx);
                            view.refresh_controls(window, cx);
                            cx.notify();
                        }
                    });
                });
                let moving = view.clone();
                window.on_mouse_event(move |_: &MouseExitEvent, phase, _, cx| {
                    if phase == DispatchPhase::Capture {
                        let _ = view.update(cx, |view, cx| {
                            if view.timeline.hover.take().is_some() {
                                cx.notify();
                            }
                        });
                    }
                });
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                    if phase != DispatchPhase::Capture {
                        return;
                    }
                    let width = bounds.size.width;
                    let hover = (width > px(0.) && hitbox.is_hovered(window)).then(|| Hover {
                        fraction: ((event.position.x - bounds.left()) / width).clamp(0., 1.),
                        width,
                    });
                    let _ = moving.update(cx, |view, cx| {
                        if view.timeline.hover != hover {
                            view.timeline.hover = hover;
                            view.load_hovered_sheet(cx);
                            cx.notify();
                        }
                    });
                });
            },
        )
        .absolute()
        .size_full();

        let chapters = self.timeline.chapters.clone();
        let segments = self.segment_markers(duration).collect::<Vec<_>>();
        let marker = rgb(color::INK);
        let appearance = self.timeline_appearance(window);
        let preview_clear = self.control_menu.active().is_none()
            && (appearance == Appearance::Standard || !self.fullscreen_reaction_feedback_visible());
        div()
            .relative()
            .w_full()
            .flex()
            .flex_col()
            .child(cursor)
            .child(progress.watched.clone())
            .when(has_duration && (!chapters.is_empty() || !segments.is_empty()), move |bar| {
                bar.child(
                    canvas(
                        |_, _, _| {},
                        move |bounds, (), window, _| {
                            for segment in &segments {
                                let [start, end] = segment.behavior.times(duration);
                                let x = bounds.left() + bounds.size.width * (start / duration) as f32;
                                let width =
                                    (bounds.size.width * ((end - start) / duration) as f32).max(px(2.));
                                let (y, height) = match segment.behavior {
                                    Behavior::Skip(_) | Behavior::Mute(_) => {
                                        (bounds.bottom() - px(3.), px(2.))
                                    }
                                    Behavior::Full => (bounds.top(), px(2.)),
                                    Behavior::Poi(_) => (bounds.bottom() - px(6.), px(6.)),
                                };
                                let left = x.min(bounds.right() - px(2.)).max(bounds.left());
                                window.paint_quad(fill(
                                    Bounds::new(
                                        point(left, y),
                                        size(width.min(bounds.right() - left), height),
                                    ),
                                    segment.color,
                                ));
                            }
                            for chapter in chapters.iter().filter(|chapter| chapter.start < duration) {
                                let x = bounds.left()
                                    + bounds.size.width * (chapter.start / duration) as f32;
                                window.paint_quad(fill(
                                    Bounds::new(
                                        point(x, bounds.bottom() - px(5.)),
                                        size(px(2.), px(5.)),
                                    ),
                                    marker,
                                ));
                            }
                        },
                    )
                    .absolute()
                    .top_0()
                    .w_full()
                    .h(px(appearance.wave_bottom())),
                )
            })
            .child(progress.track.clone())
            .children(preview_clear.then(|| self.timeline_preview(duration)).flatten())
    }

    pub(super) fn chapter_button(
        &self,
        status: &Status,
        cx: &Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let duration = status.duration;
        let chapters = self.timeline.chapters.clone();
        if !chapters.iter().any(|chapter| chapter.start < duration) {
            return None;
        }
        let view = cx.weak_entity();
        let video = self.timeline.video.clone();
        Some(
            self.menu_row(Button::new("video-chapters").label("视频分段"), "list-video", None, cx)
                .dropdown_menu_with_anchor(gpui_kit::Anchor::TopCenter, move |mut menu, _, _| {
                    for chapter in chapters.iter().filter(|chapter| chapter.start < duration) {
                        let start = chapter.start;
                        let view = view.clone();
                        let video = video.clone();
                        menu = menu.item(
                            PopupMenuItem::new(format!("{} · {}", timestamp(start), chapter.title))
                                .on_click(move |_, window, cx| {
                                    let _ = view.update(cx, |view, cx| {
                                        if view.timeline.video == video {
                                            view.close_control_panel();
                                            view.seek_to(start);
                                            window.focus(&view.focus, cx);
                                            cx.notify();
                                        }
                                    });
                                }),
                        );
                    }
                    menu.max_h(px(300.)).scrollable(true)
                }),
        )
    }

    fn timeline_preview(&self, duration: f64) -> Option<Div> {
        let hover = self.timeline.hover?;
        let position = f64::from(hover.fraction) * duration;
        let mut caption = timestamp(position);
        if let Some(chapter) = self
            .timeline
            .chapters
            .iter()
            .rev()
            .find(|chapter| chapter.start <= position && position < chapter.end)
        {
            caption.push_str(" · ");
            caption.push_str(&chapter.title);
        }
        if let Some(segment) = self.segment_markers(duration).find(|segment| match segment.behavior {
            Behavior::Skip(interval) | Behavior::Mute(interval) => interval.contains(position),
            Behavior::Poi(point) => (position - point).abs() < duration * 0.005,
            Behavior::Full => false,
        }) {
            caption.push_str(" · ");
            caption.push_str(segment.label);
        }
        let width = px(160.).min(hover.width);
        let left = (hover.width * hover.fraction - width * 0.5).clamp(px(0.), hover.width - width);
        let picture = self
            .timeline
            .preview
            .as_ref()
            .and_then(|preview| preview.picture(position, None));
        Some(
            div()
                .absolute()
                .bottom_full()
                .left(left)
                .mb_1()
                .w(width)
                .overflow_hidden()
                .rounded_md()
                .border_1()
                .border_color(rgb(self.palette.player().border))
                .bg(rgb(self.palette.player().surface))
                .shadow_md()
                .children(picture)
                .child(
                    div()
                        .px_2()
                        .py_1()
                        .text_xs()
                        .text_color(rgb(self.palette.player().ink))
                        .truncate()
                        .child(caption),
                ),
        )
    }
}

#[cfg(test)]
#[test]
fn a_replaced_timeline_ignores_the_previous_frames_deferred_requests() {
    let previous = Rc::new(DeferredMetadata { aid: None, scheduled: Cell::new(true) });
    let current = Rc::new(DeferredMetadata {
        aid: Some(NonZeroU64::MIN),
        scheduled: Cell::new(false),
    });
    let mut timeline = Timeline {
        deferred: Some(current.clone()),
        ..Timeline::default()
    };
    assert!(timeline.take_deferred(Some(&previous)).is_none());
    let pending = timeline.take_deferred(Some(&current)).unwrap();
    assert_eq!(pending.aid, Some(NonZeroU64::MIN));
    assert!(timeline.take_deferred(Some(&current)).is_none());
}

#[cfg(test)]
#[test]
fn timeline_hover_consumes_pending_metadata_before_the_first_frame_callback() {
    let pending = Rc::new(DeferredMetadata { aid: None, scheduled: Cell::new(true) });
    let mut timeline = Timeline {
        deferred: Some(pending.clone()),
        ..Timeline::default()
    };
    assert!(timeline.take_deferred(None).is_some());
    assert!(timeline.take_deferred(Some(&pending)).is_none());
}
