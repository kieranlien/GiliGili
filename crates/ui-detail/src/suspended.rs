use gpui_kit::{Context, Window};
use media_core::playback::{Command, Phase};

use ui_core::playback::ResumeScope;

use super::{DetailView, Playback, PlaybackSurface, Progress, RestartPlayback};

impl DetailView {
    pub(super) fn suspend_for_history(
        &mut self,
        restart: RestartPlayback,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.playback_kind().is_offline()
            || self.media.is_preview()
            || self.previewing_segment()
            || self.playback_scope != Some(ResumeScope::read(cx))
        {
            return false;
        }
        let Playback::Active {
            player,
            media_track,
            status,
            checkpoint,
            progress: Progress::Following,
            quality_switch,
            ..
        } = &mut self.playback
        else {
            return false;
        };
        if !player.is_running()
            || status.confirmed_position.is_none()
            || !matches!(status.phase, Phase::Playing | Phase::Paused)
        {
            return false;
        }
        let position = checkpoint.latest;
        media_track.suspend();
        *quality_switch = None;
        player.send(Command::Suspend);
        self.watched.break_continuity();
        self.detach_player_surface(Some(window), cx);
        self.danmaku.clear_overlay(cx);
        self.frame.update(cx, |frame, cx| frame.clear(Some(window), cx));
        self.return_playback = Some(restart);
        if let Some(watch) = &mut self.watch {
            watch.flush(cx);
        }
        if let Some(position) = position
            && let Some(error) = self.save_position(position, cx)
        {
            eprintln!("{error}");
        }
        true
    }

    pub(super) fn waiting_in_hot_slot(&self) -> bool {
        self.surface == PlaybackSurface::Hidden
            && self.return_playback.is_some()
            && matches!(self.playback, Playback::Active { .. })
    }

    pub fn is_suspended_for_history(&self) -> bool {
        self.waiting_in_hot_slot()
            && matches!(&self.playback,
            Playback::Active { player, .. } if player.is_running())
    }

    pub fn resume_suspended(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some(restart) = self.return_playback.take() else {
            return;
        };
        if let Playback::Active { player, media_track, .. } = &mut self.playback {
            media_track.resume(window, cx);
            player.send(Command::Resume { paused: restart.start.paused });
            self.surface = PlaybackSurface::Page;
        }
    }
}
