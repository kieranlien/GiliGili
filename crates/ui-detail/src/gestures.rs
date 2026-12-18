use std::time::Duration;

use gpui_kit::{
    ClickEvent, Context, Div, Task, Window, LongPressEvent, HitboxBehavior, TouchPhase, canvas, div,
    prelude::*,
};

use ui_core::services::LocalHistory;

use super::{DetailView, Playback, fullscreen::HoldTrigger, input::Direction};

const DOUBLE_CLICK_DELAY: Duration = Duration::from_millis(500);

pub(super) struct PendingStageClick {
    direction: Option<Direction>,
    _task: Task<()>,
}

impl DetailView {
    pub(super) fn refresh_settings(&mut self, cx: &Context<Self>) {
        match cx
            .global::<LocalHistory>()
            .store()
            .and_then(|store| store.playback_settings().map_err(|error| error.to_string()))
        {
            Ok(settings) => {
                self.settings = settings;
                self.settings_error = None;
            }
            Err(error) => self.settings_error = Some(format!("无法读取播放设置。{error}")),
        }
    }

    pub(super) fn stage_clicks(&self, cx: &Context<Self>) -> Div {
        let view = cx.weak_entity();
        let hold = canvas(
            |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
            move |_, hitbox, window, _| {
                window.on_mouse_event(move |event: &LongPressEvent, phase, window, cx| {
                    if !phase.bubble() {
                        return;
                    }
                    let Some(owner) = view.upgrade() else {
                        return;
                    };
                    match event.phase {
                        TouchPhase::Started
                            if !window.default_prevented() && hitbox.is_hovered(window) =>
                        {
                            owner.update(cx, |view, cx| {
                                view.pending_stage_click.take();
                                view.begin_speed_hold(HoldTrigger::Touch, window, cx);
                                if view.speed_hold.applied() {
                                    window.capture_long_press(&cx.entity());
                                    window.prevent_default();
                                    cx.stop_propagation();
                                }
                            });
                        }
                        TouchPhase::Ended | TouchPhase::Cancelled
                            if window.has_long_press_capture(&owner) =>
                        {
                            owner.update(cx, |view, cx| {
                                view.release_speed_hold_from(HoldTrigger::Touch, cx)
                            });
                        }
                        _ => {}
                    }
                });
            },
        )
        .absolute()
        .size_full();
        div().absolute().inset_0().flex().child(hold).children(
            [Some(Direction::Backward), None, Some(Direction::Forward)]
                .into_iter()
                .enumerate()
                .map(|(index, direction)| {
                    div().id(("video-stage", index)).h_full().flex_1().on_click(cx.listener(
                        move |view, event, window, cx| {
                            view.click_stage(direction, event, window, cx);
                        },
                    ))
                }),
        )
    }

    fn seek_stage(&mut self, direction: Direction, cx: &mut Context<Self>) {
        let seconds = match direction {
            Direction::Backward => -self.settings.seek_seconds,
            Direction::Forward => self.settings.seek_seconds,
        };
        self.seek(seconds, cx);
    }

    fn click_stage(
        &mut self,
        direction: Option<Direction>,
        event: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !event.standard_click() || self.controls_locked(window) || self.speed_hold.applied() {
            return;
        }
        let double_click = matches!(event, ClickEvent::Mouse(mouse) if mouse.up.click_count == 2);
        if window.last_input_was_touch()
            && !self.media.audio_only
            && matches!(self.playback, Playback::Active { .. })
        {
            self.pending_stage_click.take();
            if !double_click {
                self.tap_controls(window, cx);
            } else if let Some(direction) = direction {
                self.seek_stage(direction, cx);
            } else {
                self.toggle(window, cx);
            }
            return;
        }
        if double_click && self.pending_stage_click.is_none() {
            return;
        }
        if let Some(pending) = self.pending_stage_click.take() {
            if double_click {
                let seek_direction = direction.filter(|direction| {
                    Some(*direction) == pending.direction
                        && matches!(self.playback, Playback::Active { .. })
                });
                if let Some(direction) = seek_direction {
                    self.seek_stage(direction, cx);
                } else {
                    self.toggle_fullscreen(window, cx);
                }
                return;
            }
            self.toggle(window, cx);
        }
        if self.media.audio_only || !matches!(event, ClickEvent::Mouse(_)) {
            self.toggle(window, cx);
            return;
        }
        self.pending_stage_click = Some(PendingStageClick {
            direction,
            _task: cx.spawn_in(window, async move |view, cx| {
                cx.background_executor().timer(DOUBLE_CLICK_DELAY).await;
                let _ = view.update_in(cx, |view, window, cx| {
                    view.pending_stage_click.take();
                    if !view.controls_locked(window) && !view.speed_hold.applied() {
                        view.toggle(window, cx);
                    }
                });
            }),
        });
    }
}
