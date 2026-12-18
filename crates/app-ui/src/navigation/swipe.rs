mod feedback;

use gpui_kit::{
    Context, Pixels, Point, ScrollDelta, ScrollEvent, ScrollSource, TouchPhase, Window,
    component::WindowExt as _, px,
};

pub(crate) use feedback::SwipeCue;

use super::Route;
use crate::MainView;

const PULL_DISTANCE: Pixels = px(76.);

impl HistorySwipe {
    pub(crate) fn pull_label(&self) -> Option<&'static str> {
        self.pull.map(|d| {
            if d >= PULL_DISTANCE {
                "松开刷新"
            } else {
                "下拉刷新"
            }
        })
    }
}

const AXIS_BIAS: f32 = 1.25;
const ARM_DISTANCE: Pixels = px(50.);
const DISARM_DISTANCE: Pixels = px(42.);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Direction {
    Back,
    Forward,
}

impl Direction {
    fn from_delta(delta: Pixels) -> Option<Self> {
        if delta > px(0.) {
            Some(Self::Back)
        } else if delta < px(0.) {
            Some(Self::Forward)
        } else {
            None
        }
    }

    fn edge(event: &ScrollEvent, width: Pixels) -> Option<Self> {
        let ScrollDelta::Pixels(delta) = event.delta else {
            return None;
        };
        let x = event.position.x;
        if x <= px(36.) && delta.x > px(0.) {
            Some(Self::Back)
        } else if x >= width - px(36.) && delta.x < px(0.) {
            Some(Self::Forward)
        } else {
            None
        }
    }

    fn offset(self) -> isize {
        match self {
            Self::Back => -1,
            Self::Forward => 1,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Preview {
    direction: Direction,
    distance: Pixels,
    armed: bool,
}

#[derive(Debug, PartialEq)]
enum Update {
    Following(Option<Preview>),
    Armed(Preview),
    Cancelled,
    Confirmed(Preview),
}

#[derive(Default)]
pub(crate) struct HistorySwipe {
    pull: Option<Pixels>,
    motion: Motion,
    awaiting_bubble: bool,
    suppress_momentum: bool,
}

#[derive(Default)]
enum Motion {
    #[default]
    Idle,
    Undecided(Point<Pixels>),
    Horizontal {
        total: Pixels,
        armed: Option<Direction>,
    },
}

struct Capture {
    cancelled: bool,
    suppress: bool,
}

impl HistorySwipe {
    fn is_tracking(&self) -> bool {
        !matches!(self.motion, Motion::Idle)
    }

    fn cancel(&mut self) -> bool {
        self.awaiting_bubble = false;
        !matches!(std::mem::take(&mut self.motion), Motion::Idle)
    }

    fn capture(&mut self, event: &ScrollEvent) -> Capture {
        match event.source {
            ScrollSource::Trackpad => {
                let cancelled =
                    (self.awaiting_bubble || event.touch_phase == TouchPhase::Started) && self.cancel();
                self.awaiting_bubble = true;
                self.suppress_momentum = false;
                Capture { cancelled, suppress: false }
            }
            ScrollSource::TrackpadMomentum => {
                let capture = Capture {
                    cancelled: self.cancel(),
                    suppress: self.suppress_momentum,
                };
                if matches!(event.touch_phase, TouchPhase::Ended | TouchPhase::Cancelled) {
                    self.suppress_momentum = false;
                }
                capture
            }
            _ => {
                self.suppress_momentum = false;
                Capture { cancelled: self.cancel(), suppress: false }
            }
        }
    }

    fn observe(
        &mut self,
        event: &ScrollEvent,
        available: bool,
        has_destination: impl Fn(Direction) -> bool,
    ) -> Option<Update> {
        if event.source != ScrollSource::Trackpad {
            return None;
        }
        self.awaiting_bubble = false;
        let ScrollDelta::Pixels(delta) = event.delta else {
            return self.cancel().then_some(Update::Cancelled);
        };
        if !available || event.modifiers.modified() || event.touch_phase == TouchPhase::Cancelled {
            return self.cancel().then_some(Update::Cancelled);
        }
        if event.touch_phase == TouchPhase::Started {
            self.motion = Motion::Undecided(Point::default());
        }
        let update = self.advance(delta, has_destination);
        if event.touch_phase != TouchPhase::Ended {
            return update;
        }
        let tracked = self.cancel();
        match update {
            Some(Update::Following(Some(preview)) | Update::Armed(preview)) if preview.armed => {
                self.suppress_momentum = true;
                Some(Update::Confirmed(preview))
            }
            _ => tracked.then_some(Update::Cancelled),
        }
    }

    fn advance(
        &mut self,
        delta: Point<Pixels>,
        has_destination: impl Fn(Direction) -> bool,
    ) -> Option<Update> {
        let (total, previous_arm) = match self.motion {
            Motion::Idle => return None,
            Motion::Undecided(total) => {
                let total = total + delta;
                let x = total.x.abs();
                let y = total.y.abs();
                if x <= y * AXIS_BIAS {
                    self.motion = if y > x * AXIS_BIAS {
                        Motion::Idle
                    } else {
                        Motion::Undecided(total)
                    };
                    return None;
                }
                (total.x, None)
            }
            Motion::Horizontal { total, armed } => (total + delta.x, armed),
        };
        let distance = total.abs();
        let preview = Direction::from_delta(total)
            .filter(|&direction| has_destination(direction))
            .map(|direction| Preview {
                direction,
                distance,
                armed: distance >= ARM_DISTANCE
                    || (previous_arm == Some(direction) && distance > DISARM_DISTANCE),
            });
        let armed = preview.filter(|preview| preview.armed);
        let armed_direction = armed.map(|preview| preview.direction);
        self.motion = Motion::Horizontal { total, armed: armed_direction };
        if armed_direction != previous_arm
            && let Some(preview) = armed
        {
            Some(Update::Armed(preview))
        } else {
            Some(Update::Following(preview))
        }
    }
}

impl MainView {
    pub(crate) fn cancel_history_swipe(&mut self, cx: &mut Context<Self>) {
        if self.history_swipe.cancel() {
            self.swipe_cue.update(cx, SwipeCue::cancel);
        }
    }

    pub(crate) fn clear_history_swipe_for_page_change(&mut self, cx: &mut Context<Self>) {
        self.history_swipe.pull = None;
        self.history_swipe.cancel();
        self.swipe_cue.update(cx, SwipeCue::clear_unconfirmed);
    }

    fn capture_pull(
        &mut self,
        event: &ScrollEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        use super::{Page, Destination};
        let ScrollDelta::Pixels(delta) = event.delta else {
            return false;
        };
        if event.touch_phase == TouchPhase::Started {
            if self.history_swipe.pull.take().is_some() {
                cx.notify();
            }
            if delta.y <= delta.x.abs() * AXIS_BIAS || !self.history_swipe_available(window, cx) {
                return false;
            }
            let at_top = match self.history.current() {
                Route::List(Page::Home(_) | Page::Section(Destination::Live), page) => {
                    page.scroll.offset().y >= px(0.) && page.scroll.bounds().contains(&event.position)
                }
                Route::Dynamics { view, .. } => view.read(cx).can_pull_to_refresh(event.position),
                _ => false,
            };
            if !at_top {
                return false;
            }
            self.cancel_history_swipe(cx);
            self.history_swipe.pull = Some(px(0.));
            cx.notify();
        }
        let Some(distance) = self.history_swipe.pull.as_mut() else {
            return false;
        };
        let armed = *distance >= PULL_DISTANCE;
        *distance = (*distance + delta.y).max(px(0.));
        let ready = *distance >= PULL_DISTANCE;
        window.prevent_default();
        if matches!(event.touch_phase, TouchPhase::Ended | TouchPhase::Cancelled) {
            self.history_swipe.pull = None;
            cx.notify();
            if ready
                && event.touch_phase == TouchPhase::Ended
                && self.history_swipe_available(window, cx)
                && self.page_can_refresh(cx)
            {
                self.refresh_page(window, cx);
            }
        } else if armed != ready {
            cx.notify();
        }
        true
    }

    pub(crate) fn capture_history_swipe(
        &mut self,
        event: &ScrollEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if event.source == ScrollSource::Touch && self.capture_pull(event, window, cx) {
            return true;
        }
        let pair = event.source == ScrollSource::Trackpad && window.last_input_was_touch();
        if pair || event.source == ScrollSource::Touch {
            let edge = Direction::edge(event, window.viewport_size().width);
            if event.touch_phase == TouchPhase::Started {
                self.cancel_history_swipe(cx);
                if !pair && edge.is_none() {
                    return false;
                }
            } else if !self.history_swipe.is_tracking() {
                return pair;
            }
            if !self.history_swipe_available(window, cx) {
                self.cancel_history_swipe(cx);
                return pair;
            }
            let event = ScrollEvent { source: ScrollSource::Trackpad, ..event.clone() };
            self.swipe_history(&event, window, cx);
            window.prevent_default();
            return true;
        }
        let capture = self.history_swipe.capture(event);
        if capture.cancelled {
            self.swipe_cue.update(cx, SwipeCue::cancel);
        }
        if self.history_swipe.awaiting_bubble && self.history_swipe.is_tracking() {
            let view = cx.weak_entity();
            cx.defer(move |cx| {
                let _ = view.update(cx, |view, cx| {
                    if view.history_swipe.awaiting_bubble {
                        view.cancel_history_swipe(cx);
                    }
                });
            });
        }
        capture.suppress
    }

    pub(crate) fn cancel_unavailable_history_swipe(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.history_swipe.is_tracking() && !self.history_swipe_available(window, cx) {
            self.cancel_history_swipe(cx);
        }
    }

    fn history_swipe_available(&self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        window.is_window_active()
            && !window.is_fullscreen()
            && self.gallery.is_none()
            && self.lightbox.is_none()
            && !window.has_active_dialog(cx)
            && !window.has_active_sheet(cx)
            && match self.history.current() {
                Route::Detail { view, .. } => !view.read(cx).is_player_fullscreen(window),
                Route::Live { view, .. } => !view.read(cx).is_player_fullscreen(window),
                Route::Article { view, .. } => !view.read(cx).has_overlay(cx),
                Route::Dynamics { view, .. } => !view.read(cx).has_overlay(cx),
                _ => true,
            }
    }

    pub(crate) fn swipe_history(
        &mut self,
        event: &ScrollEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.source != ScrollSource::Trackpad {
            return;
        }
        let available = (event.touch_phase == TouchPhase::Started || self.history_swipe.is_tracking())
            && !window.default_prevented()
            && self.history_swipe_available(window, cx);
        let Some(update) = self.history_swipe.observe(event, available, |direction| {
            self.history.route_at_offset(direction.offset()).is_some()
        }) else {
            return;
        };
        match update {
            Update::Following(preview) => {
                self.swipe_cue.update(cx, |cue, cx| cue.follow(preview, cx));
            }
            Update::Armed(preview) => {
                self.swipe_cue.update(cx, |cue, cx| cue.arm(preview, cx));
                if !window.last_input_was_touch() {
                    platform::desktop::trackpad_alignment_feedback();
                }
            }
            Update::Cancelled => self.swipe_cue.update(cx, SwipeCue::cancel),
            Update::Confirmed(preview) => {
                self.swipe_cue.update(cx, |cue, cx| cue.confirm(preview, cx));
                self.travel(preview.direction.offset(), window, cx);
            }
        }
    }
}

#[cfg(test)]
mod tests;
