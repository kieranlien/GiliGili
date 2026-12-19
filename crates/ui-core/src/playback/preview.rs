use std::io;

use gpui_kit::{App, Window};
use media_core::{
    playback::{Mode, Options, Player, Start, SuperResolution, Updates, VideoOptions},
    source::Source,
};

use crate::{
    preferences::media::MediaPrefs,
    services::{application, playback_backend},
};

#[derive(Clone, Copy)]
pub enum PreviewStart {
    Play(Mode),
    PreloadVideo,
}

pub fn start_muted_preview(
    source: Source,
    title: String,
    intent: PreviewStart,
    [width, height]: [f32; 2],
    prefs: &MediaPrefs,
    window: &Window,
    cx: &App,
) -> io::Result<(Box<dyn Player>, Updates)> {
    let (mode, paused) = match intent {
        PreviewStart::Play(mode) => (mode, false),
        PreviewStart::PreloadVideo => (Mode::Video, true),
    };
    let mut output = prefs.output(matches!(mode, Mode::Live { .. }), SuperResolution::Off);
    output.volume.level = 0;
    output.hdr = media_core::playback::HdrOutput::Off;
    let options = Options {
        start: Start { paused, position: None },
        mode,
        video: VideoOptions::default(),
        output,
        target: window.video_target(),
        mode_switch: false,
        startup_trace: None,
    };
    let (player, updates) = playback_backend(cx).start_preview(
        source,
        title,
        options,
        application(cx).catalog().user_agent(),
    )?;
    player.output_gate().set_muted(true);
    player.resize(width, height, window.scale_factor());
    Ok((player, updates))
}
