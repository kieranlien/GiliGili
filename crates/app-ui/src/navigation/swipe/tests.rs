use gpui_kit::{TouchPhase::*, point};

use super::*;

fn event(phase: TouchPhase, x: f32, y: f32) -> ScrollEvent {
    ScrollEvent {
        delta: ScrollDelta::Pixels(point(px(x), px(y))),
        touch_phase: phase,
        source: ScrollSource::Trackpad,
        ..ScrollEvent::default()
    }
}

fn step(swipe: &mut HistorySwipe, phase: TouchPhase, x: f32, y: f32) -> Option<Update> {
    let event = event(phase, x, y);
    assert!(!swipe.capture(&event).suppress);
    swipe.observe(&event, true, |_| true)
}

fn preview(direction: Direction, distance: f32, armed: bool) -> Preview {
    Preview { direction, distance: px(distance), armed }
}

#[test]
fn reveals_on_first_horizontal_pixel_and_waits_for_diagonal_intent() {
    let mut swipe = HistorySwipe::default();
    assert_eq!(
        step(&mut swipe, Started, 1., 0.),
        Some(Update::Following(Some(preview(Direction::Back, 1., false))))
    );
    assert_eq!(step(&mut swipe, Started, 8., 7.), None);
    assert_eq!(step(&mut swipe, Moved, 2., 1.), None);
    assert_eq!(
        step(&mut swipe, Moved, 1., 0.),
        Some(Update::Following(Some(preview(Direction::Back, 11., false))))
    );
    assert_eq!(step(&mut swipe, Started, 7., 8.), None);
    assert_eq!(step(&mut swipe, Moved, 0., 1.), None);
    assert_eq!(step(&mut swipe, Moved, 100., 0.), None);
    assert_eq!(step(&mut swipe, Ended, 0., 0.), None);
}

#[test]
fn arms_at_fifty_holds_above_forty_two_and_confirms_once() {
    let mut swipe = HistorySwipe::default();
    let back = Direction::Back;
    assert_eq!(
        step(&mut swipe, Started, 49., 0.),
        Some(Update::Following(Some(preview(back, 49., false))))
    );
    assert_eq!(step(&mut swipe, Moved, 1., 0.), Some(Update::Armed(preview(back, 50., true))));
    assert_eq!(
        step(&mut swipe, Moved, -7., 0.),
        Some(Update::Following(Some(preview(back, 43., true))))
    );
    assert_eq!(
        step(&mut swipe, Ended, 0., 0.),
        Some(Update::Confirmed(preview(back, 43., true)))
    );
    assert_eq!(step(&mut swipe, Ended, 100., 0.), None);

    step(&mut swipe, Started, 50., 0.);
    assert_eq!(
        step(&mut swipe, Moved, -8., 0.),
        Some(Update::Following(Some(preview(back, 42., false))))
    );
    assert_eq!(step(&mut swipe, Ended, 0., 0.), Some(Update::Cancelled));
}

#[test]
fn rearms_after_recoil_and_can_switch_directions() {
    let mut swipe = HistorySwipe::default();
    step(&mut swipe, Started, 50., 0.);
    step(&mut swipe, Moved, -8., 0.);
    assert_eq!(
        step(&mut swipe, Moved, 8., 0.),
        Some(Update::Armed(preview(Direction::Back, 50., true)))
    );
    assert_eq!(
        step(&mut swipe, Moved, -100., 0.),
        Some(Update::Armed(preview(Direction::Forward, 50., true)))
    );
    assert_eq!(
        step(&mut swipe, Ended, 0., 0.),
        Some(Update::Confirmed(preview(Direction::Forward, 50., true)))
    );
}

#[test]
fn includes_final_delta_without_emitting_an_arm_event() {
    let mut swipe = HistorySwipe::default();
    step(&mut swipe, Started, -45., 0.);
    assert_eq!(
        step(&mut swipe, Ended, -5., 0.),
        Some(Update::Confirmed(preview(Direction::Forward, 50., true)))
    );
    step(&mut swipe, Started, -50., 0.);
    assert_eq!(step(&mut swipe, Ended, 8., 0.), Some(Update::Cancelled));
}

#[test]
fn only_previews_and_arms_directions_with_history() {
    let mut swipe = HistorySwipe::default();
    let started = event(Started, 60., 0.);
    swipe.capture(&started);
    assert_eq!(
        swipe.observe(&started, true, |direction| direction == Direction::Forward),
        Some(Update::Following(None))
    );
    let moved = event(Moved, -110., 0.);
    swipe.capture(&moved);
    assert_eq!(
        swipe.observe(&moved, true, |direction| direction == Direction::Forward),
        Some(Update::Armed(preview(Direction::Forward, 50., true)))
    );
    let ended = event(Ended, 0., 0.);
    swipe.capture(&ended);
    assert_eq!(swipe.observe(&ended, true, |_| false), Some(Update::Cancelled));
    assert!(!swipe.suppress_momentum);
}

#[test]
fn leaves_owned_and_interrupted_sequences_with_content() {
    let mut swipe = HistorySwipe::default();
    let initial = event(Started, 100., 0.);
    swipe.capture(&initial);
    assert_eq!(swipe.observe(&initial, false, |_| true), None);
    assert_eq!(step(&mut swipe, Ended, 0., 0.), None);

    step(&mut swipe, Started, 100., 0.);
    swipe.capture(&event(Moved, 1., 0.));
    assert_eq!(step(&mut swipe, Ended, 0., 0.), None);

    step(&mut swipe, Started, 100., 0.);
    swipe.cancel();
    assert_eq!(step(&mut swipe, Ended, 0., 0.), None);

    step(&mut swipe, Started, 100., 0.);
    assert_eq!(step(&mut swipe, Cancelled, 0., 0.), Some(Update::Cancelled));
    assert_eq!(step(&mut swipe, Ended, 100., 0.), None);

    step(&mut swipe, Started, 100., 0.);
    let mut modified = event(Moved, 0., 0.);
    modified.modifiers.shift = true;
    swipe.capture(&modified);
    assert_eq!(swipe.observe(&modified, true, |_| true), Some(Update::Cancelled));
    assert_eq!(step(&mut swipe, Ended, 0., 0.), None);
}

#[test]
fn ignores_wheel_and_unclaimed_touchscreen_swipes() {
    for source in [ScrollSource::Pointer, ScrollSource::Touch] {
        let mut swipe = HistorySwipe::default();
        for (phase, distance) in [(Started, 100.), (Ended, 0.)] {
            let mut event = event(phase, distance, 0.);
            event.source = source;
            assert!(!swipe.capture(&event).suppress);
            assert_eq!(swipe.observe(&event, true, |_| true), None);
        }
    }
}

#[test]
fn momentum_cannot_complete_a_swipe_and_is_swallowed_only_after_travel() {
    let mut swipe = HistorySwipe::default();
    let mut inertial = event(Started, 150., 0.);
    inertial.source = ScrollSource::TrackpadMomentum;
    step(&mut swipe, Started, 40., 0.);
    let capture = swipe.capture(&inertial);
    assert!(capture.cancelled);
    assert!(!capture.suppress);
    assert_eq!(swipe.observe(&inertial, true, |_| true), None);
    assert_eq!(step(&mut swipe, Ended, 50., 0.), None);

    step(&mut swipe, Started, 100., 0.);
    assert_eq!(
        step(&mut swipe, Ended, 0., 0.),
        Some(Update::Confirmed(preview(Direction::Back, 100., true)))
    );
    assert!(!swipe.cancel());
    assert!(swipe.capture(&inertial).suppress);
    inertial.touch_phase = Ended;
    assert!(swipe.capture(&inertial).suppress);
    assert!(!swipe.capture(&inertial).suppress);
}

#[test]
fn touch_navigation_requires_an_inward_swipe_from_the_edge() {
    let edge = |x, dx| {
        let mut e = event(Started, dx, 0.);
        e.position.x = px(x);
        Direction::edge(&e, px(800.))
    };
    assert_eq!(edge(16., 16.), Some(Direction::Back));
    assert_eq!(edge(783., -16.), Some(Direction::Forward));
    assert_eq!(edge(16., -16.), None);
    assert_eq!(edge(400., 16.), None);
    assert_eq!(edge(799., 0.), None);
}
