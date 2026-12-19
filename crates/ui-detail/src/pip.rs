use ui_core::playback::{FrameOutput, PlaybackSurface};
use ui_kit::ui::player::{
    AudioTimeline, BackgroundAudio, MiniPlayerContent, MiniPlayerToggle, frame::render_frame,
};

use ui_core::shortcuts::Shortcut;
use ui_kit::ui::{
    self,
    player::{
        input::PressedKeys,
        pip::{PipAction, PipContent, PipKeyResult, PipPlayback, PipSource, PipTimeline, PlayerWindow},
        volume::VolumeAction,
    },
};
use gpui_kit::{
    App, Context, Div, FocusHandle, KeyDownEvent, KeyUpEvent, Window,
    base::slider::{SliderEvent, SliderValue},
    component::button::Button,
    div,
    prelude::*,
};

use media_core::playback::PictureFit;

use super::{DetailView, MediaCommand, Phase, Playback, TrackCommand};

impl DetailView {
    pub(super) fn player_pin_button(&self, cx: &Context<Self>) -> Option<Button> {
        let label = self.player_window.parent_pin_label(cx)?;
        let pin = ui::button("pin-player", label, false).on_click(cx.listener(|view, _, window, cx| {
            view.close_control_panel();
            view.toggle_player_pin(window, cx);
        }));
        Some(self.menu_row(pin, "arrow-up", None, cx))
    }

    pub fn player_pinned(&self) -> bool {
        self.player_window.is_pinned()
    }

    pub fn toggle_player_pin(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.player_window.toggle_parent_pin(window, cx);
        #[cfg(target_os = "macos")]
        if let Playback::Active { media_track, .. } = &self.playback {
            media_track
                .update_menu_controls(|controls| controls.pinned = self.player_window.is_pinned());
        }
        cx.notify();
    }

    pub(super) fn enter_pip(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.player_window.in_pip()
            || self.surface == PlaybackSurface::Embedded
            || self.is_player_fullscreen(window)
            || !matches!(self.playback, Playback::Active { .. })
        {
            return;
        }
        if self.pip_display_size(cx).is_some() {
            self.cancel_player_input(cx);
        }
        self.player_window.enter(window, cx);
    }

    pub(super) fn pip_placeholder(&self, cx: &Context<Self>) -> Div {
        self.player_window.placeholder(cx)
    }

    pub(super) fn player_window_notice(&self) -> Option<Div> {
        self.player_window.notice(self.palette.player())
    }

    pub(super) fn stop_player_window(&mut self, window: Option<&Window>, cx: &mut Context<Self>) {
        self.player_window.reset(window, cx);
    }

    pub fn mini_player(&self, available: [f32; 2], window: &Window, cx: &App) -> MiniPlayerContent {
        let notice = match &self.playback {
            Playback::Idle if self.play_on_load => Some("正在加载视频…"),
            Playback::Resolving(_) => Some("正在加载视频…"),
            Playback::Active { .. } if self.interaction_waiting() => Some("返回播放页继续互动"),
            Playback::Active { status, .. } => match status.phase {
                Phase::Loading => Some("正在加载视频…"),
                Phase::Buffering => Some("正在缓冲…"),
                Phase::Ended => Some("播放已结束"),
                Phase::Failed(_) => Some("无法播放视频"),
                Phase::Paused if self.media.audio_only => Some("音频已暂停"),
                Phase::Playing if self.media.audio_only => Some("正在播放音频"),
                _ => None,
            },
            Playback::Failed { .. } => Some("无法播放视频"),
            _ => None,
        };
        MiniPlayerContent {
            stage: self.compact_stage(
                available,
                self.video_options().fit,
                FrameOutput::Window(window),
                cx,
            ),
            notice,
            playback: self.mini_player_toggle(),
        }
    }

    pub fn rewind_audio(&mut self, cx: &mut Context<Self>) {
        self.seek(-self.settings.seek_seconds, cx);
    }

    pub fn previous_audio(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.step_episode(super::input::Direction::Backward, window, cx);
    }

    pub fn next_audio(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.step_episode(super::input::Direction::Forward, window, cx);
    }

    pub(super) fn audio_status(&self) -> Option<&'static str> {
        if !self.media.audio_only || self.player_window.in_pip() {
            return None;
        }
        Some(match &self.playback {
            Playback::Active { status, .. } => match status.phase {
                Phase::Loading => "加载中",
                Phase::Buffering => "缓冲中",
                Phase::Paused => "已暂停",
                Phase::Playing => "正在播放",
                Phase::Ended => "播放结束",
                Phase::Failed(_) => "播放失败",
            },
            Playback::Idle if self.play_on_load => "加载中",
            Playback::Resolving(_) => "加载中",
            _ => return None,
        })
    }

    pub fn background_audio(&self) -> Option<BackgroundAudio> {
        let status = self.audio_status()?;
        let (title, subtitle) = self.audio_titles();
        Some(BackgroundAudio {
            episode_label: self.audio_episode_label(),
            rate: Some(if self.speed_hold.applied() {
                self.hold_rate()
            } else {
                self.video_options().rate
            }),
            volume: self.player_volume().level,
            timeline: match &self.playback {
                Playback::Active { status, progress, .. } if status.duration > 0. => {
                    Some(AudioTimeline {
                        elapsed: progress.position(status.position) as u64,
                        total: status.duration.ceil() as u64,
                        buffered: super::audio::buffered_until(status),
                        step: self.settings.seek_seconds,
                        seekable: super::seek::can_seek(status),
                    })
                }
                _ => None,
            },
            episodes: self.media_episode_neighbors(),
            restore: self.can_toggle_audio(),
            title,
            subtitle,
            status,
            toggle: self.mini_player_toggle(),
        })
    }

    pub(super) fn mini_player_toggle(&self) -> Option<MiniPlayerToggle> {
        if self.interaction_waiting() {
            return None;
        }
        match &self.playback {
            Playback::Active { status, .. } => match status.phase {
                Phase::Paused | Phase::Ended => Some(MiniPlayerToggle::Resume),
                Phase::Playing | Phase::Buffering => Some(MiniPlayerToggle::Pause),
                _ => None,
            },
            _ => None,
        }
    }

    pub fn toggle_mini_player(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.mini_player_toggle().is_some() {
            self.toggle(window, cx);
        }
    }

    fn compact_stage(
        &self,
        available: [f32; 2],
        fit: PictureFit,
        output: FrameOutput<'_>,
        cx: &App,
    ) -> Div {
        let held = self.frame.read(cx).held(fit, available, output);
        let background =
            (!self.media.audio_only && held.is_none() && self.frame.read(cx).current.is_none())
                .then(|| self.player_poster(self.player_cover(), false));
        let stage = div()
            .size_full()
            .relative()
            .overflow_hidden()
            .children(held)
            .children(background);
        let Playback::Active { player, status, progress, .. } = &self.playback else {
            let failed = matches!(self.playback, Playback::Failed { .. })
                || matches!(self.detail, super::Load::Failed(_));
            return stage.when(failed, |stage| {
                stage.child(
                    div()
                        .absolute()
                        .inset_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .bg(gpui_kit::rgba(ui::theme::player::OVERLAY))
                        .text_sm()
                        .text_color(gpui_kit::rgb(ui::theme::player::INK))
                        .child("播放失败"),
                )
            });
        };
        let (frame, picture) =
            render_frame(player.as_ref(), fit, status.display_size, &self.frame, available, output, cx);
        stage.flex().items_center().justify_center().child(frame).children(
            self.danmaku_overlay(status, progress, false, picture, None, cx)
                .map(|overlay| div().absolute().inset_0().child(overlay)),
        )
    }
}

impl PipSource for DetailView {
    fn pip_activated(&self, window: &Window, cx: &mut Context<Self>) {
        self.focus_player(window, cx);
    }

    fn pip_changed(&mut self, window: &Window, cx: &App) {
        self.sync_playback_resources(window, cx);
        self.sync_menu_controls(window, cx);
    }

    fn pip_window(&self) -> &PlayerWindow<Self> {
        &self.player_window
    }

    fn pip_window_mut(&mut self) -> &mut PlayerWindow<Self> {
        &mut self.player_window
    }

    fn playback_page_visible(&self) -> bool {
        self.surface == PlaybackSurface::Page
    }

    fn pip_focus(&self) -> &FocusHandle {
        &self.focus
    }

    fn pip_display_size(&self, cx: &App) -> Option<[u32; 2]> {
        let Playback::Active { status, .. } = &self.playback else {
            return None;
        };
        self.frame.read(cx).current.as_ref()?;
        status.display_size
    }

    fn pip_content(&self, available: [f32; 2], window: &mut Window, cx: &App) -> PipContent {
        let waiting = self.interaction_waiting();
        let (playback, volume, timeline) = match &self.playback {
            Playback::Active { status, progress, .. } => (
                match status.phase {
                    Phase::Playing | Phase::Buffering if !waiting => Some(PipPlayback::Playing),
                    Phase::Paused | Phase::Ended if !waiting => Some(PipPlayback::Paused),
                    _ => None,
                },
                Some(self.player_volume().level),
                (!waiting && super::seek::can_seek(status))
                    .then(|| PipTimeline::new(progress.position(status.position), status.duration)),
            ),
            Playback::Failed { error, .. } if error.can_retry() => {
                (Some(PipPlayback::Retry), None, None)
            }
            Playback::Idle if matches!(&self.detail, super::Load::Failed(error) if error.can_retry()) => {
                (Some(PipPlayback::Retry), None, None)
            }
            _ => (None, None, None),
        };
        PipContent {
            stage: self.compact_stage(
                available,
                PictureFit::Stretch,
                self.player_window.pip_output(window),
                cx,
            ),
            playback,
            danmaku: Some(self.danmaku_enabled()),
            volume,
            timeline,
            can_refresh: false,
        }
    }

    fn pip_action(&mut self, action: PipAction, window: &mut Window, cx: &mut Context<Self>) {
        match action {
            PipAction::PlayPause if matches!(self.playback, Playback::Active { .. }) => {
                self.toggle(window, cx)
            }
            PipAction::Pause => {
                if matches!(&self.playback, Playback::Active { status, .. } if matches!(status.phase, Phase::Playing | Phase::Buffering))
                {
                    self.media_command(TrackCommand::System(MediaCommand::Pause), window, cx);
                }
            }
            PipAction::Skip(seconds) => {
                if matches!(&self.playback, Playback::Active { status, .. } if super::seek::can_seek(status))
                    && self.seek_relative(seconds, cx).is_some()
                {
                    self.sync_progress(true, window, cx);
                }
            }
            PipAction::Seek(fraction) => {
                if matches!(&self.playback, Playback::Active { status, .. } if super::seek::can_seek(status))
                {
                    self.scrub(&SliderEvent::Release(SliderValue::Single(fraction)), cx);
                    self.sync_progress(true, window, cx);
                }
            }
            PipAction::Refresh if matches!(self.detail, super::Load::Failed(_)) => {
                self.fetch_detail(window, cx)
            }
            PipAction::Refresh if matches!(self.playback, Playback::Failed { .. }) => {
                self.play(window, cx)
            }
            PipAction::ToggleDanmaku => self.toggle_danmaku(cx),
            PipAction::ToggleMute => self.on_volume_action(VolumeAction::ToggleMute, window, cx),
            PipAction::VolumeStep(delta) => self.on_volume_action(VolumeAction::Step(delta), window, cx),
            _ => {}
        }
    }

    fn pip_fullscreen(&self, window: &Window) -> bool {
        self.is_player_fullscreen(window)
    }

    fn pip_key_down(
        &mut self,
        shortcut: Shortcut,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> PipKeyResult {
        match shortcut {
            _ if !self.player_window.in_pip() && self.playback_key(shortcut, event, window, cx) => {
                PipKeyResult::Handled
            }
            Shortcut::ComposeDanmaku
                if !event.is_held && !self.playback_kind().is_offline() && !self.media.audio_only =>
            {
                PipKeyResult::RestoreParent
            }
            Shortcut::PreviousEpisode | Shortcut::NextEpisode if !event.is_held => {
                let parent = window.window_handle();
                let entity = cx.weak_entity();
                let event = event.clone();
                cx.defer(move |cx| {
                    let _ = parent.update(cx, |_, window, cx| {
                        let _ = entity
                            .update(cx, |view, cx| view.playback_key(shortcut, &event, window, cx));
                    });
                });
                PipKeyResult::Handled
            }
            Shortcut::Coin | Shortcut::Favorite if !event.is_held => PipKeyResult::RestoreParent,
            _ if self.playback_key(shortcut, event, window, cx) => PipKeyResult::Handled,
            _ => PipKeyResult::Ignored,
        }
    }

    fn pip_keys(&mut self) -> &mut PressedKeys {
        &mut self.pressed_keys
    }

    fn pip_key_up(&mut self, event: &KeyUpEvent, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.on_key_up(event, window, cx)
    }

    fn pip_cancel_input(&mut self, cx: &mut Context<Self>) {
        self.cancel_player_input(cx);
    }
}
