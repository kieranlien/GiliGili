use gpui_kit::{Context, Div, Window, ObjectFit};
use media_core::playback::{OutputGate, Phase};

use super::{DetailView, Playback};

impl DetailView {
    pub fn audio_meter(&self) -> Option<OutputGate> {
        match &self.playback {
            Playback::Active { player, status, .. }
                if self.media.audio_only && status.phase == Phase::Playing =>
            {
                Some(player.output_gate())
            }
            _ => None,
        }
    }

    pub fn audio_cover(&self) -> Option<Div> {
        if let Some(path) = self.mode.cached().and_then(|item| item.cover.clone()) {
            return Some(ui_downloads::cache_cover(Some(path), ObjectFit::Cover));
        }
        self.player_cover().map(|url| self.player_cover_image(Some(url)))
    }

    pub fn seek_audio(&mut self, fraction: f32, cx: &mut Context<Self>) {
        if let Playback::Active { status, .. } = &self.playback
            && status.duration > 0.
            && fraction.is_finite()
        {
            self.seek_to(status.duration * f64::from(fraction.clamp(0., 1.)));
            cx.notify();
        }
    }

    pub fn audio_volume(&self, cx: &Context<Self>) -> Div {
        self.volume.inline(self.media_prefs.volume, Self::on_volume_action, cx)
    }

    pub fn close_audio(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.can_toggle_audio()
            && let Some(mut start) = self.selection_start()
        {
            self.media.audio_only = false;
            start.paused = true;
            self.restart_at(start, None, window, cx);
        } else {
            self.play_on_load = false;
            self.stop_for_restart(Some(window), cx);
            self.media.audio_only = !self.can_toggle_audio();
        }
        self.scroll.set_offset(Default::default());
        cx.notify();
    }
}
