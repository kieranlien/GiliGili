use gpui_kit::{Context, Div, Window, ObjectFit};
use media_core::playback::{OutputGate, Phase, Status};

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

    pub(super) fn audio_titles(&self) -> (String, Option<String>) {
        let (title, part) = self.playback_titles();
        let subtitle = audio_subtitle(&title, self.playback_owner(), part);
        (title, subtitle)
    }

    pub fn seek_audio(&mut self, fraction: f32, cx: &mut Context<Self>) {
        if let Playback::Active { status, .. } = &self.playback
            && super::seek::can_seek(status)
            && fraction.is_finite()
        {
            self.seek_to(status.duration * f64::from(fraction.clamp(0., 1.)));
            cx.notify();
        }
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

pub(super) fn buffered_until(status: &Status) -> Option<u64> {
    status.stats.buffer_end_seconds.map(|end| {
        if end >= status.duration {
            status.duration.ceil() as u64
        } else {
            end as u64
        }
    })
}

fn audio_subtitle(title: &str, owner: Option<&str>, part: Option<&str>) -> Option<String> {
    let owner = owner.filter(|owner| *owner != title);
    let part = part
        .map(str::trim)
        .filter(|part| !part.is_empty() && *part != title && Some(*part) != owner);
    match (owner, part) {
        (Some(owner), Some(part)) => Some(format!("{owner} · {part}")),
        (Some(label), None) | (None, Some(label)) => Some(label.to_owned()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{Status, audio_subtitle, buffered_until};

    #[test]
    fn buffer_follows_the_reported_endpoint_independently_of_the_playback_clock() {
        let mut status = Status { duration: 90.5, position: 10., ..Status::default() };
        status.stats.buffer_seconds = Some(20.);
        assert_eq!(buffered_until(&status), None);
        status.stats.buffer_end_seconds = Some(30.);
        assert_eq!(buffered_until(&status), Some(30));
        status.position = 11.;
        assert_eq!(buffered_until(&status), Some(30));
        status.stats.buffer_seconds = Some(19.);
        assert_eq!(buffered_until(&status), Some(30));
        status.stats.buffer_end_seconds = Some(91.);
        assert_eq!(buffered_until(&status), Some(91));
        status.position = 2.;
        status.stats.buffer_end_seconds = Some(16.);
        assert_eq!(buffered_until(&status), Some(16));
    }

    #[test]
    fn subtitle_only_displays_distinct_available_metadata() {
        assert_eq!(audio_subtitle("标题", None, None), None);
        assert_eq!(audio_subtitle("标题", None, Some(" 标题 ")), None);
        assert_eq!(audio_subtitle("标题", Some("作者"), Some("  ")).as_deref(), Some("作者"));
        assert_eq!(audio_subtitle("标题", None, Some("分集")).as_deref(), Some("分集"));
        assert_eq!(
            audio_subtitle("标题", Some("作者"), Some("分集")).as_deref(),
            Some("作者 · 分集")
        );
    }
}
