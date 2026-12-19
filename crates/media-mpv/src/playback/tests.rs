pub(super) mod network;

use std::{
    future::Future,
    pin::pin,
    task::{Context, Poll, Waker},
};

use media_core::playback::{Buffer, HardwareDecode, OutputOptions, Start, Update};
use media_core::source::{LocalMedia, Media};

use super::*;

fn cached_player(paused: bool) -> Mpv {
    let (mpv, configured) = initialize_mpv(|init| {
        init.set_option("pause", paused)?;
        init.set_option("cache-secs", 37.0)?;
        init.set_option("demuxer-readahead-secs", 2.0)
    })
    .unwrap();
    configured.unwrap();
    mpv
}

fn cache_settings(mpv: &Mpv) -> (f64, f64, bool) {
    (
        mpv.get_property::<f64>("options/cache-secs").unwrap(),
        mpv.get_property::<f64>("options/demuxer-readahead-secs").unwrap(),
        read_flag(mpv, "pause").unwrap(),
    )
}

#[test]
fn audio_meter_tracks_real_pcm_and_detaches_without_changing_gain() {
    use std::io::{Seek, SeekFrom};
    let mut wav = audio();
    wav.seek(SeekFrom::Start(44)).unwrap();
    wav.write_all(&[160, 128, 96, 128].repeat(8000)).unwrap();
    let (mpv, configured) = initialize_mpv(|init| {
        init.set_option("vid", "no")?;
        init.set_option("volume-gain", -3_f64)
    })
    .unwrap();
    configured.unwrap();
    mpv.command("loadfile", &[wav.path().to_str().unwrap()]).unwrap();
    let deadline = Instant::now() + Duration::from_secs(6);
    while !matches!(mpv.wait_event(0.1), Some(Ok(Event::PlaybackRestart))) {
        assert!(Instant::now() < deadline);
    }
    assert_eq!(mpv.get_property::<String>("current-ao").unwrap(), "null");
    let gate = OutputGate::default();
    let mut meter = AudioMeter::default();
    assert!(meter.sample(&mpv, &gate, true).is_none());
    let rx = gate.subscribe_levels();
    let mut peak = 0_f32;
    while peak < 0.5 {
        assert!(Instant::now() < deadline, "no audio level from libmpv");
        meter.sample(&mpv, &gate, true);
        peak = peak.max(rx.try_recv().unwrap_or_default());
        std::thread::sleep(Duration::from_millis(20));
    }
    mpv.command("seek", &["5", "absolute+exact"]).unwrap();
    while meter.level > 0. {
        assert!(Instant::now() < deadline, "meter did not settle on silent PCM");
        meter.sample(&mpv, &gate, true);
        std::thread::sleep(Duration::from_millis(20));
    }
    drop(rx);
    assert!(meter.sample(&mpv, &gate, true).is_none());
    assert!(!gate.levels_requested());
    assert_eq!(mpv.get_property::<f64>("volume-gain").unwrap(), -3.);
    assert!(!mpv.get_property::<String>("af").unwrap().contains("gili-level"));
}

#[test]
fn closing_active_audio_releases_the_meter_on_reuse_and_shutdown() {
    let backend = MpvBackend::default();
    let wav = audio();
    let mut worker = None;
    for _ in 0..2 {
        let mut options = video_options(false);
        options.mode = Mode::Audio;
        let (player, mut updates) = backend
            .start(Source::File(wav.path().to_owned()), String::new(), options, "test")
            .unwrap();
        let id = backend.session.worker_id().unwrap();
        assert_eq!(*worker.get_or_insert(id), id);
        let levels = player.output_gate().subscribe_levels();
        next_matching(&mut updates, |u| {
            u.status
                .as_ref()
                .is_some_and(|s| s.phase == Phase::Playing && s.position > 0.25)
        });
        let deadline = Instant::now() + Duration::from_secs(2);
        complete(levels.recv(), deadline).unwrap();
        drop(player);
        while complete(levels.recv(), deadline).is_ok() {}
        assert!(complete(updates.next(), deadline).is_none());
    }
    backend.wait_for_stopped_players();
    assert!(backend.session.worker_id().is_none());
}

#[test]
fn fade_changes_only_gain_and_delays_pause_until_silent() {
    let mpv = cached_player(false);
    mpv.set_property("volume", 61_f64).unwrap();

    let mut pause = PlaybackPause::default();
    pause.begin_fade(&mpv, -4., false);
    let gain = || mpv.get_property::<f64>("volume-gain").unwrap();
    assert!(gain() <= -90.);
    assert!(pause.tick(&mpv, false).unwrap().is_none());
    assert!(pause.tick(&mpv, true).unwrap().is_some());
    pause.fade.as_mut().unwrap().last = Some(Instant::now() - Duration::from_millis(160));
    pause.tick(&mpv, true).unwrap();
    assert_eq!(gain(), -4.);
    pause.paused = true;
    pause.apply(&mpv).unwrap();
    assert!(!read_flag(&mpv, "pause").unwrap());
    pause.fade.as_mut().unwrap().last = Some(Instant::now() - Duration::from_millis(160));
    pause.tick(&mpv, true).unwrap();
    assert!(read_flag(&mpv, "pause").unwrap());
    assert!(gain() <= -90.);
    pause.resume(&mpv, false).unwrap();
    assert!(pause.tick(&mpv, true).unwrap().is_some());
    assert_eq!(mpv.get_property::<f64>("volume").unwrap(), 61.);
}

#[test]
fn preview_limits_read_ahead_until_playback_starts() {
    let mpv = cached_player(true);
    let mut pause = PlaybackPause::new(&mpv, true, Some(PREVIEW_READ_AHEAD));
    assert_eq!(cache_settings(&mpv), (PREVIEW_READ_AHEAD.as_secs_f64(), 2.0, true));
    pause.set_startup_hold(&mpv, true).unwrap();
    pause.resume(&mpv, false).unwrap();
    assert_eq!(cache_settings(&mpv), (PREVIEW_READ_AHEAD.as_secs_f64(), 2.0, true));
    pause.set_startup_hold(&mpv, false).unwrap();
    assert_eq!(cache_settings(&mpv), (37.0, 2.0, false));
}

#[test]
fn suspension_restores_the_configured_read_ahead_and_pause() {
    let mpv = cached_player(false);
    let mut pause = PlaybackPause::default();
    pause.suspend(&mpv).unwrap();
    pause.suspend(&mpv).unwrap();
    assert_eq!(cache_settings(&mpv), (0.0, 0.0, true));
    pause.resume(&mpv, false).unwrap();
    assert_eq!(cache_settings(&mpv), (37.0, 2.0, false));
}

#[test]
fn playing_video_reports_timing_samples_and_clears_them_when_paused() {
    let backend = MpvBackend::default();
    let video = video();
    let (player, mut updates) = start(&backend, video.path(), false);
    let measured = next_matching(&mut updates, |update| {
        update.status.as_ref().is_some_and(|status| {
            status.stats.render_call.is_some() && status.stats.delivery_interval.is_some()
        })
    });
    let timings = measured.status.unwrap().stats;
    assert!(timings.render_call.is_some_and(|t| t.samples > 0 && t.p95 >= t.p50));
    assert!(timings.delivery_interval.is_some_and(|t| t.p95 > Duration::ZERO));
    player.send(Command::SetPaused(true));
    let paused = next_matching(&mut updates, |update| {
        update
            .status
            .as_ref()
            .is_some_and(|status| status.phase == Phase::Paused)
    });
    let stats = paused.status.unwrap().stats;
    assert!(stats.render_call.is_none() && stats.delivery_interval.is_none());
    drop(player);
    backend.wait_for_stopped_players();
}

#[test]
#[ignore = "requires GPU rendering"]
fn changing_the_shader_restarts_profiling_before_the_next_sample() {
    use media_core::playback::{EnhancementState, SuperResolution};

    let backend = MpvBackend::default();
    let video = video();
    let mut options = video_options(false);
    options.output.hardware = HardwareDecode::Auto;
    let (player, mut updates) = backend
        .start(Source::File(video.path().to_owned()), String::new(), options, "GiliGili test")
        .unwrap();
    player.resize(64., 64., 1.);
    for mode in [SuperResolution::Fsr, SuperResolution::Anime4kS] {
        player.send(Command::SetSuperResolution(mode));
        let switching = next_matching(&mut updates, |update| {
            update.status.as_ref().is_some_and(|status| {
                status.super_resolution.selected == mode && status.phase == Phase::Playing
            })
        });
        let stats = switching.status.unwrap().stats;
        assert!(stats.delivery_interval.is_none() && stats.render_call.is_none());
        let measured = next_matching(&mut updates, |update| {
            update
                .status
                .as_ref()
                .is_some_and(|status| status.stats.render_call.is_some())
        });
        let status = measured.status.unwrap();
        assert_eq!(status.super_resolution.selected, mode);
        assert_eq!(status.super_resolution.state, EnhancementState::Submitted);
        assert!(status.stats.delivery_interval.is_some());
    }
    drop(player);
    backend.wait_for_stopped_players();
}

#[test]
fn hidden_video_advances_without_frames_and_repaints_a_paused_seek_on_return() {
    let backend = MpvBackend::default();
    let video = video();
    let (player, mut updates) = start(&backend, video.path(), false);
    next_matching(&mut updates, |update| update.frame.is_some());
    let gate = player.output_gate();
    gate.set_video_visible(false);
    player.send(Command::SetVolume(12));
    let hidden = next_matching(&mut updates, |update| {
        update.status.as_ref().is_some_and(|status| status.volume == Some(12))
    });
    assert!(hidden.frame.is_none());
    let start = hidden.status.unwrap().position;
    next_matching(&mut updates, |update| {
        assert!(update.frame.is_none());
        update
            .status
            .as_ref()
            .is_some_and(|status| status.phase == Phase::Playing && status.position > start)
    });
    player.send(Command::SetPaused(true));
    player.send(Command::SeekTo { position: 4., revision: 1 });
    next_matching(&mut updates, |update| {
        assert!(update.frame.is_none());
        update
            .status
            .as_ref()
            .is_some_and(|status| status.phase == Phase::Paused && status.seek_revision == 1)
    });
    gate.set_video_visible(true);
    next_matching(&mut updates, |update| update.frame.is_some());
    player.send(Command::SetPaused(false));
    next_matching(&mut updates, |update| {
        update
            .status
            .as_ref()
            .is_some_and(|status| status.phase == Phase::Playing && status.position > 4.)
    });
    drop(player);
    backend.wait_for_stopped_players();
}

#[test]
fn a_suspended_player_repaints_after_resuming_paused() {
    let backend = MpvBackend::default();
    let video = video();
    let (player, mut updates) = start(&backend, video.path(), false);
    let first = next_matching(&mut updates, |update| update.frame.is_some());
    assert!(first.status.is_some_and(|status| status.phase == Phase::Playing));

    player.send(Command::Suspend);
    player.send(Command::SetVolume(12));
    let hidden = next_matching(&mut updates, |update| {
        update.status.as_ref().is_some_and(|status| status.volume == Some(12))
    });
    assert!(hidden.frame.is_none());
    assert!(hidden.status.is_some_and(|status| status.phase == Phase::Paused));

    player.send(Command::Resume { paused: true });
    let visible = next_matching(&mut updates, |update| update.frame.is_some());
    assert!(visible.status.is_none_or(|status| status.phase == Phase::Paused));

    player.send(Command::SetPaused(false));
    next_matching(&mut updates, |update| {
        update
            .status
            .as_ref()
            .is_some_and(|status| status.phase == Phase::Playing)
    });

    drop(player);
    backend.wait_for_stopped_players();
}

#[cfg(target_os = "macos")]
#[test]
fn an_enqueued_capture_survives_session_replacement() {
    let backend = MpvBackend::default();
    let video = video();
    let (player, mut updates) = start(&backend, video.path(), true);
    let first = next_matching(&mut updates, |update| update.frame.is_some());
    if std::env::var_os("GILIGILI_TEST_STOCK_LIBMPV").is_some() {
        let Some(media_core::playback::Frame::Pixels(pixels)) = first.frame else {
            panic!("expected software output")
        };
        assert_eq!(pixels.into_bgra().dimensions(), (16, 16));
        drop(player);
        backend.wait_for_stopped_players();
        return;
    }
    let media_core::playback::Frame::Shared(frame) = first.frame.unwrap() else {
        panic!("CoreVideo shared frame unavailable");
    };

    let capture = player.capture(frame);
    let (replacement, mut updates) = start(&backend, video.path(), true);
    assert_eq!(
        complete(capture, Instant::now() + Duration::from_secs(5))
            .unwrap()
            .into_bgra()
            .dimensions(),
        (16, 16)
    );
    next_matching(&mut updates, |update| update.frame.is_some());
    assert!(!player.is_running());

    drop(replacement);
    backend.wait_for_stopped_players();
}

pub(super) fn video() -> tempfile::NamedTempFile {
    solid_video(128)
}

fn solid_video(luma: u8) -> tempfile::NamedTempFile {
    let mut video = tempfile::Builder::new().suffix(".y4m").tempfile().unwrap();
    video.write_all(b"YUV4MPEG2 W16 H16 F10:1 Ip A1:1 C420jpeg\n").unwrap();
    for _ in 0..80 {
        video.write_all(b"FRAME\n").unwrap();
        video.write_all(&[luma; 256]).unwrap();
        video.write_all(&[128; 128]).unwrap();
    }
    video
}

#[test]
fn local_video_formats_decode_both_picture_and_audio() {
    let backend = MpvBackend::default();
    for (suffix, data) in [
        (".avi", include_bytes!("tests/mpeg4.avi").as_slice()),
        (".mpg", include_bytes!("tests/mpeg2.mpg").as_slice()),
        (".wmv", include_bytes!("tests/wmv2.wmv").as_slice()),
        (".mkv", include_bytes!("tests/dts.mkv").as_slice()),
        (".mov", include_bytes!("tests/qtrle.mov").as_slice()),
    ] {
        let mut file = tempfile::Builder::new().suffix(suffix).tempfile().unwrap();
        file.write_all(data).unwrap();
        let (player, mut updates) = start(&backend, file.path(), true);
        let update = next_matching(&mut updates, |update| update.frame.is_some());
        let info = update.status.unwrap().info.unwrap();
        assert!(info.audio.is_some(), "missing audio for {suffix}");
        drop(player);
        backend.wait_for_stopped_players();
    }
}

fn audio() -> tempfile::NamedTempFile {
    let mut audio = tempfile::Builder::new().suffix(".wav").tempfile().unwrap();
    audio
        .write_all(b"RIFF\x24\xfa\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0")
        .unwrap();
    audio
        .write_all(b"\x40\x1f\0\0\x40\x1f\0\0\x01\0\x08\0data\0\xfa\0\0")
        .unwrap();
    audio.write_all(&[128; 64_000]).unwrap();
    audio
}

#[test]
fn backup_audio_wakes_the_worker_and_finishes_with_configured_output() {
    let video = video();
    let audio = audio();
    let (mpv, configured) = initialize_mpv(|init| {
        init.set_option("vo", "null")?;
        init.set_option("pause", true)
    })
    .unwrap();
    configured.unwrap();
    mpv.command("loadfile", &[video.path().to_str().unwrap()]).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !matches!(mpv.wait_event(0.1), Some(Ok(Event::PlaybackRestart))) {
        assert!(Instant::now() < deadline);
    }

    let wake = Wake::new();
    let (_sender, commands) = mpsc::channel();
    let missing = audio.path().with_extension("missing");
    let mut failed = AudioAdd::start(&mpv, &wake, missing.to_str().unwrap()).unwrap();
    loop {
        wake.wait(&commands, Some(deadline), || false).unwrap();
        assert!(wake.take_events());
        if let Some(attached) = failed.poll() {
            assert!(!attached);
            break;
        }
    }
    drop(failed);
    let mut backup = AudioAdd::start(&mpv, &wake, audio.path().to_str().unwrap()).unwrap();
    loop {
        if let Some(attached) = backup.poll() {
            assert!(attached);
            break;
        }
        assert!(Instant::now() < deadline);
        mpv.wait_event(0.1);
    }
    assert_eq!(mpv.get_property::<i64>("audio-params/samplerate").unwrap(), 8000);
    assert!(mpv.get_property::<i64>("audio-out-params/samplerate").unwrap() > 0);
}

#[test]
fn split_audio_recovery_keeps_the_first_frame_paused_until_audio_is_selected() {
    let backend = MpvBackend::default();
    let video = video();
    let audio = audio();
    let missing = audio.path().with_extension("missing").to_string_lossy().into_owned();
    let source = Source::Online(Media {
        audio_key: None,
        volume: None,
        candidates: vec![MediaCandidate {
            url: video.path().to_string_lossy().into_owned(),
            audio: Some(Arc::new(AudioCandidates {
                primary: missing.clone(),
                backups: vec![missing, audio.path().to_string_lossy().into_owned()],
            })),
        }],
        referer: "https://example.org/".into(),
    });
    let (player, mut updates) = backend
        .start(source, String::new(), video_options(true), "GiliGili test")
        .unwrap();
    let first = next_matching(&mut updates, |update| update.frame.is_some());
    let status = first.status.unwrap();
    assert!(status.phase == Phase::Paused);
    assert!(status.info.unwrap().audio.is_some());
    drop(player);
    backend.wait_for_stopped_players();
}

#[test]
fn cached_video_with_volume_gain_starts_at_the_requested_position() {
    let backend = MpvBackend::default();
    let video = video();
    let mut options = video_options(true);
    let position = Duration::from_secs(2);
    options.start.position = Some(position);
    let source = Source::Local(LocalMedia {
        tracks: LocalTracks::Video {
            parts: vec![(video.path().to_owned(), 8_000)],
            audio: None,
        },
        volume: Some(TrackVolume {
            measured_i: -15.,
            measured_tp: -1.,
            target_i: -18.,
            target_tp: -1.,
        }),
    });
    let (player, mut updates) = backend.start(source, String::new(), options, "GiliGili test").unwrap();
    let first = next_matching(&mut updates, |update| update.frame.is_some());
    let status = first.status.unwrap();
    assert!(status.phase == Phase::Paused);
    assert_eq!(status.confirmed_position, Some(position));
    drop(player);
    backend.wait_for_stopped_players();
}

#[test]
fn preview_volume_and_session_do_not_replace_regular_playback() {
    let backend = MpvBackend::default();
    let video = video();
    let (regular, mut regular_updates) = start(&backend, video.path(), true);
    next_matching(&mut regular_updates, |update| update.frame.is_some());
    let mut options = video_options(true);
    options.output.volume.level = 0;
    let (preview, mut updates) = backend
        .start_preview(Source::File(video.path().to_owned()), String::new(), options, "GiliGili test")
        .unwrap();
    preview.output_gate().set_muted(true);
    let first = next_matching(&mut updates, |update| update.frame.is_some());
    assert!(
        first
            .status
            .is_some_and(|status| status.phase == Phase::Paused && status.position == 0.)
    );
    preview.send(Command::SetPaused(false));
    next_matching(&mut updates, |update| {
        update
            .status
            .as_ref()
            .is_some_and(|status| status.phase == Phase::Playing && status.position > 0.)
    });
    assert!(regular.is_running() && !regular.output_gate().muted());
    preview.send(Command::SetVolume(28));
    preview.output_gate().set_muted(false);
    next_matching(&mut updates, |update| {
        update.status.as_ref().is_some_and(|status| status.volume == Some(28))
    });
    drop(preview);
    backend.wait_for_stopped_players();
    assert!(regular.is_running());
    regular.send(Command::SetPaused(false));
    next_matching(&mut regular_updates, |update| {
        update
            .status
            .as_ref()
            .is_some_and(|status| status.phase == Phase::Playing)
    });
    drop(regular);
    backend.wait_for_stopped_players();
}

pub(super) fn video_options(paused: bool) -> Options {
    Options {
        start: Start { position: None, paused },
        mode: Mode::Video,
        video: Default::default(),
        output: OutputOptions {
            hardware: HardwareDecode::Off,
            super_resolution: Default::default(),
            hdr: Default::default(),
            interpolation: Default::default(),
            buffer: Buffer::VOD,
            volume: Default::default(),
        },
        #[cfg(target_os = "macos")]
        target: Some(media_core::playback::Target::CoreVideo),
        #[cfg(not(target_os = "macos"))]
        target: None,
        mode_switch: false,
        startup_trace: None,
    }
}

fn start(backend: &MpvBackend, path: &Path, paused: bool) -> (Box<dyn Player>, Updates) {
    backend
        .start(
            Source::File(path.to_owned()),
            String::new(),
            video_options(paused),
            "GiliGili test",
        )
        .unwrap()
}

fn next_matching(updates: &mut Updates, mut matches: impl FnMut(&Update) -> bool) -> Update {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let update = complete(updates.next(), deadline).expect("playback closed");
        if let Some(Phase::Failed(error)) = update.status.as_ref().map(|status| &status.phase) {
            panic!("playback failed: {error}");
        }
        if matches(&update) {
            return update;
        }
    }
}

fn complete<F: Future>(future: F, deadline: Instant) -> F::Output {
    struct Unpark(thread::Thread);

    impl std::task::Wake for Unpark {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }

    let waker = Waker::from(Arc::new(Unpark(thread::current())));
    let mut context = Context::from_waker(&waker);
    let mut future = pin!(future);
    loop {
        if let Poll::Ready(value) = future.as_mut().poll(&mut context) {
            return value;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(!remaining.is_zero(), "timed out waiting for playback");
        thread::park_timeout(remaining);
    }
}

pub(super) fn online(path: &Path) -> Source {
    Source::Online(Media {
        audio_key: None,
        volume: None,
        candidates: vec![MediaCandidate {
            url: path.to_string_lossy().into_owned(),
            audio: None,
        }],
        referer: "https://example.org/".into(),
    })
}

fn first_picture(player: &dyn Player, updates: &mut Updates) -> (u8, Status) {
    let update = next_matching(updates, |update| update.frame.is_some());
    let image = match update.frame.unwrap() {
        media_core::playback::Frame::Pixels(image) => image,
        media_core::playback::Frame::Shared(frame) => {
            complete(player.capture(frame), Instant::now() + Duration::from_secs(5)).unwrap()
        }
    };
    (image.into_bgra().get_pixel(8, 8)[0], update.status.unwrap())
}

#[test]
fn prepared_worker_switches_paused_frames_and_isolates_the_old_controller() {
    let backend = MpvBackend::default();
    let dark = solid_video(60);
    let light = solid_video(200);
    let agent = "GiliGili test";
    backend.prepare_video(video_options(false), agent).unwrap();
    let prepared = backend.session.worker_id().unwrap();
    let (first, mut updates) = backend
        .start(online(dark.path()), "one".into(), video_options(true), agent)
        .unwrap();
    let (luma, status) = first_picture(first.as_ref(), &mut updates);
    assert!((20..100).contains(&luma), "dark frame: {luma}");
    assert!(status.phase == Phase::Paused);
    assert_eq!(backend.session.worker_id(), Some(prepared));
    first.send(Command::Suspend);
    first.send(Command::SetVolume(18));
    next_matching(&mut updates, |u| {
        u.status.as_ref().is_some_and(|status| status.volume == Some(18))
    });
    let mut options = video_options(true);
    options.video.rate = 150;
    options.start.position = Some(Duration::from_secs(2));
    let (second, mut replacement) = backend
        .start(online(light.path()), "two".into(), options, agent)
        .unwrap();
    assert_eq!(backend.session.worker_id(), Some(prepared));
    assert!(!first.is_running());
    first.send(Command::SetPaused(false));
    drop(first);
    assert!(complete(updates.next(), Instant::now() + Duration::from_secs(2)).is_none());
    let (luma, status) = first_picture(second.as_ref(), &mut replacement);
    assert!(luma > 150, "light frame: {luma}");
    assert!(second.is_running() && status.phase == Phase::Paused);
    assert_eq!(status.confirmed_position, Some(Duration::from_secs(2)));
    assert_eq!((status.volume, status.speed), (Some(100), 1.5));
    drop(second);
    backend.wait_for_stopped_players();
    assert!(backend.session.worker_id().is_none());
}

#[test]
fn failed_load_can_retry_and_changed_buffer_settings_replace_the_worker() {
    let backend = MpvBackend::default();
    let video = video();
    let agent = "GiliGili test";
    let (player, mut updates) = backend
        .start(
            online(&video.path().with_extension("missing")),
            String::new(),
            video_options(true),
            agent,
        )
        .unwrap();
    let worker = backend.session.worker_id().unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let update = complete(updates.next(), deadline).unwrap();
        if matches!(update.status.map(|s| s.phase), Some(Phase::Failed(_))) {
            break;
        }
    }
    drop(player);
    let (retry, mut updates) = backend
        .start(online(video.path()), String::new(), video_options(true), agent)
        .unwrap();
    assert!(first_picture(retry.as_ref(), &mut updates).0 > 70);
    assert_eq!(backend.session.worker_id(), Some(worker));
    let mut changed = video_options(true);
    changed.output.buffer.seconds += 1;
    backend.prepare_video(changed, agent).unwrap();
    assert!(retry.is_running());
    let mut options = video_options(true);
    options.output.buffer.seconds += 1;
    let (replacement, mut updates) = backend
        .start(online(video.path()), String::new(), options, agent)
        .unwrap();
    assert_ne!(backend.session.worker_id(), Some(worker));
    assert!(!retry.is_running());
    assert!(first_picture(replacement.as_ref(), &mut updates).0 > 70);
    drop(replacement);
    backend.wait_for_stopped_players();
}

#[test]
fn one_shot_worker_delivers_terminal_error_before_closing() {
    let backend = MpvBackend::default();
    let video = video();
    let (_player, mut updates) = backend
        .start_preview(
            online(&video.path().with_extension("missing")),
            String::new(),
            video_options(true),
            "test",
        )
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while backend.preview.worker_id().is_some() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(5));
    }
    let update = complete(updates.next(), deadline).unwrap();
    assert!(matches!(update.status.map(|s| s.phase), Some(Phase::Failed(_))));
    backend.wait_for_stopped_players();
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires VideoToolbox and a 24 fps SDR motion clip with audio"]
fn interpolation_keeps_original_pts_and_recovers_from_speed_changes_and_seeks() {
    use media_core::playback::{
        Frame, SharedFrame,
        interpolation::{State, Quality},
    };
    let backend = MpvBackend::default();
    let mut options = video_options(false);
    options.output.hardware = HardwareDecode::Auto;
    options.output.interpolation.enabled = true;
    let mut prefs = options.output.interpolation;
    let source = || Source::File(std::env::var_os("GILIGILI_INTERPOLATION_CLIP").unwrap().into());
    let (player, mut updates) = backend
        .start(source(), String::new(), options, "GiliGili test")
        .unwrap();
    let captions = backend
        .prepare_vtt(
            "WEBVTT\n\n00:00:00.000 --> 00:00:07.000\nBefore\n\n00:00:08.000 --> 00:00:14.000\nAfter\n",
        )
        .unwrap();
    player.send(Command::SetSubtitle { file: Some(captions), revision: 1 });
    let mut pts = Vec::new();
    let mut samples = 0;
    let mut last_fps = None;
    loop {
        let update = next_matching(&mut updates, |_| true);
        if let Some(Frame::Shared(SharedFrame::CoreVideo(frame))) = update.frame
            && let Some(yuv) = frame.yuv()
        {
            pts.push(yuv.pts);
        }
        if let Some(status) = update.status {
            if let Some(fps) = status.stats.render_fps
                && last_fps != Some(fps)
            {
                last_fps = Some(fps);
                samples += 1;
                eprintln!(
                    "t={:.2} fps={fps:.2} {:?} p95={:?} av={:?} drops={:?}",
                    status.position,
                    status.interpolation,
                    status.stats.delivery_interval,
                    status.stats.av_offset_seconds,
                    status.stats.output_dropped_frames
                );
                if samples >= 3 && fps > 45. && status.interpolation.state == State::Active {
                    assert!(status.stats.av_offset_seconds.unwrap().abs() < 0.05);
                    assert_eq!(status.subtitle_text.as_deref(), Some("Before"));
                    let (clock, playing) = status.danmaku_clock.position(Instant::now()).unwrap();
                    assert!(playing && (clock - status.position).abs() < 0.1);
                    break;
                }
            }
            assert!(status.position < 7., "{:?}", status.info);
        }
    }
    assert!(
        pts.windows(3)
            .filter(|p| (p[0] * 24. - (p[0] * 24.).round()).abs() < 0.001
                && (p[2] - p[0] - 1. / 24.).abs() < 0.001
                && (p[1] - (p[0] + p[2]) * 0.5).abs() < 0.00001)
            .count()
            > 16
    );
    player.send(Command::SetSpeed(1.5));
    next_matching(&mut updates, |u| {
        u.status.as_ref().is_some_and(|s| s.interpolation.state == State::Speed)
    });
    player.send(Command::SeekTo { position: 8., revision: 1 });
    prefs.quality = Quality::Performance;
    player.send(Command::SetInterpolation(prefs));
    player.send(Command::SetSpeed(1.));
    let resumed = next_matching(&mut updates, |u| {
        u.status.as_ref().is_some_and(|s| {
            s.seek_revision == 1
                && s.interpolation.state == State::Active
                && s.interpolation.quality == Quality::Performance
        })
    });
    let status = resumed.status.unwrap();
    assert!(status.position >= 8.);
    assert_eq!(status.subtitle_text.as_deref(), Some("After"));
    let (clock, _) = status.danmaku_clock.position(Instant::now()).unwrap();
    assert!(clock >= 8. && (clock - status.position).abs() < 0.1);
    prefs.enabled = false;
    player.send(Command::SetInterpolation(prefs));
    next_matching(&mut updates, |u| {
        u.status.as_ref().is_some_and(|s| s.interpolation.state == State::Off)
    });
    prefs.enabled = true;
    player.send(Command::SetInterpolation(prefs));
    next_matching(&mut updates, |u| {
        u.status
            .as_ref()
            .is_some_and(|s| s.interpolation.state == State::Active)
    });
    let worker = backend.session.worker_id().unwrap();
    let mut options = video_options(false);
    options.output.hardware = HardwareDecode::Auto;
    let (next, mut replacement) = backend
        .start(source(), String::new(), options, "GiliGili test")
        .unwrap();
    assert_eq!(backend.session.worker_id(), Some(worker));
    drop(player);
    let mut original_count = 0;
    while original_count < 10 {
        let update = next_matching(&mut replacement, |_| true);
        if let Some(status) = update.status {
            assert_eq!(status.interpolation.state, State::Off);
            assert!(status.position < 2.);
        }
        if let Some(Frame::Shared(SharedFrame::CoreVideo(frame))) = update.frame
            && let Some(yuv) = frame.yuv()
        {
            assert!((0.0..2.).contains(&yuv.pts));
            assert!((yuv.pts * 24. - (yuv.pts * 24.).round()).abs() < 0.001);
            original_count += 1;
        }
    }
    drop(next);
    backend.wait_for_stopped_players();
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires DMA-BUF and native fence support"]
fn paused_mirror_stays_shared_and_import_failure_recovers_without_playing() {
    use media_core::playback::{Frame, Target};
    let mut video = tempfile::Builder::new().suffix(".y4m").tempfile().unwrap();
    video.write_all(b"YUV4MPEG2 W64 H32 F24:1 Ip A1:1 C420jpeg\n").unwrap();
    for _ in 0..8 {
        video.write_all(b"FRAME\n").unwrap();
        for _ in 0..32 {
            video.write_all(&[32; 32]).unwrap();
            video.write_all(&[224; 32]).unwrap();
        }
        video.write_all(&[128; 1024]).unwrap();
    }
    let backend = MpvBackend::default();
    let mut options = video_options(true);
    options.target = Some(Target::DmaBuf(video_frame::linux::Target {
        render_node: "/dev/dri/renderD128".into(),
        hdr: false,
    }));
    let (player, mut updates) = backend
        .start(Source::File(video.path().into()), String::new(), options, "GiliGili test")
        .unwrap();
    player.resize(128., 64., 1.);
    let shared = |updates: &mut Updates| {
        let update = next_matching(updates, |u| u.frame.is_some());
        let Some(Frame::Shared(frame)) = update.frame else {
            panic!("expected DMA-BUF")
        };
        assert_eq!(frame.size(), [64, 32]);
        frame
    };
    let first = shared(&mut updates);
    let capture = |frame| {
        complete(player.capture(frame), Instant::now() + Duration::from_secs(5))
            .unwrap()
            .into_bgra()
    };
    let normal = capture(first);
    assert!(normal.get_pixel(8, 8)[0] < normal.get_pixel(56, 8)[0]);
    player.send(Command::SetMirror(true));
    let mirrored = shared(&mut updates);
    let image = capture(mirrored.clone());
    assert!(image.get_pixel(8, 8)[0] > image.get_pixel(56, 8)[0]);
    mirrored.reject_import(|| "test import failure".into());
    let fallback = next_matching(&mut updates, |u| matches!(u.frame, Some(Frame::Pixels(_))));
    let Some(Frame::Pixels(image)) = fallback.frame else {
        unreachable!()
    };
    let image = image.into_bgra();
    assert!(image.get_pixel(8, 8)[0] > image.get_pixel(image.width() - 8, 8)[0]);
    drop(player);
    backend.wait_for_stopped_players();
}

#[test]
fn rapid_online_seeks_only_dispatch_the_latest_target_without_blocking_controls() {
    for interval in [16, 50] {
        let mut queue = SeekQueue::default();
        let start = Instant::now();
        for revision in 1..=20 {
            let now = start + Duration::from_millis(revision * interval);
            assert!(queue.update(None, now).is_none());
            let command = Command::SeekTo { position: revision as f64 * 5., revision };
            assert!(queue.update(Some(command), now).is_none());
        }
        let deadline = queue.deadline().unwrap();
        assert!(matches!(
            queue.update(Some(Command::SetPaused(true)), deadline),
            Some(Command::SetPaused(true))
        ));
        assert!(matches!(
            queue.update(None, deadline),
            Some(Command::SeekTo { position: 100., revision: 20 })
        ));
        assert!(queue.update(None, deadline).is_none());
    }
}

#[test]
fn slower_seek_repeats_extend_the_window_and_replay_cancels_the_target() {
    let mut queue = SeekQueue::default();
    let start = Instant::now();
    let seek = |revision| Some(Command::SeekTo { position: 5., revision });
    queue.update(seek(1), start);
    assert!(matches!(
        queue.update(None, start + SEEK_COALESCE),
        Some(Command::SeekTo { revision: 1, .. })
    ));
    for revision in 2..=5 {
        let now = start + Duration::from_millis((revision - 1) * 125);
        assert!(queue.update(None, now).is_none());
        queue.update(seek(revision), now);
    }
    assert!(matches!(
        queue.update(Some(Command::Replay { revision: 6 }), start + Duration::from_millis(520)),
        Some(Command::Replay { revision: 6 })
    ));
    assert!(queue.deadline().is_none());
}

#[test]
fn paused_file_switches_tracks_without_replacing_the_player() {
    check_paused_switch(".avi", include_bytes!("tests/mpeg4.avi"), 0);
    check_paused_switch(".mov", include_bytes!("tests/qtrle.mov"), 120);
}

fn check_paused_switch(suffix: &str, data: &[u8], start_ms: u64) {
    let mut file = tempfile::Builder::new().suffix(suffix).tempfile().unwrap();
    file.write_all(data).unwrap();
    let backend = MpvBackend::default();
    let mut options = video_options(true);
    options.start.position = (start_ms > 0).then(|| Duration::from_millis(start_ms));
    let (player, mut updates) = backend
        .start(Source::File(file.path().to_owned()), String::new(), options, "test")
        .unwrap();
    let first = next_matching(&mut updates, |u| u.frame.is_some()).status.unwrap();
    let levels = player.output_gate().subscribe_levels();
    for _ in 0..2 {
        assert!(player.switch_audio_only(true));
        next_matching(&mut updates, |u| {
            u.status
                .as_ref()
                .is_some_and(|s| s.info.as_ref().is_some_and(|i| i.video.is_none()))
        });
        complete(levels.recv(), Instant::now() + Duration::from_secs(2)).unwrap();
        assert!(player.switch_audio_only(false));
        let mut saw_frame = false;
        let mut saw_video = false;
        next_matching(&mut updates, |u| {
            saw_frame |= u.frame.is_some();
            if let Some(s) = &u.status {
                assert!(s.phase == Phase::Paused);
                assert!(
                    (s.position - first.position).abs() < 0.05,
                    "paused position changed from {} to {}",
                    first.position,
                    s.position
                );
                saw_video = s.info.as_ref().is_some_and(|info| info.video.is_some());
            }
            saw_frame && saw_video
        });
        let _ = levels.try_recv();
        thread::sleep(Duration::from_millis(100));
        assert!(levels.is_empty());
    }
    for audio in [true, false, true, false] {
        assert!(player.switch_audio_only(audio));
    }
    next_matching(&mut updates, |u| u.frame.is_some());
    drop(player);
    backend.wait_for_stopped_players();
}

#[test]
fn switching_modes_starts_at_compensated_gain_and_preserves_mute_and_rate() {
    let mpv = cached_player(false);
    mpv.set_property("mute", true).unwrap();
    mpv.set_property("speed", 1.25f64).unwrap();
    let mut pause = PlaybackPause::new(&mpv, false, None);
    pause.begin_fade(&mpv, -3., true);
    assert!(pause.tick(&mpv, true).unwrap().is_none());
    assert_eq!(mpv.get_property::<f64>("volume-gain").unwrap(), -3.);
    assert!(read_flag(&mpv, "mute").unwrap());
    assert_eq!(mpv.get_property::<f64>("speed").unwrap(), 1.25);
}

#[test]
fn playing_file_keeps_its_clock_and_output_during_track_switches() {
    let mut file = tempfile::Builder::new().suffix(".avi").tempfile().unwrap();
    file.write_all(include_bytes!("tests/mpeg4.avi")).unwrap();
    let backend = MpvBackend::default();
    let mut options = video_options(false);
    options.video.rate = 25;
    options.output.volume.level = 35;
    let (player, mut updates) = backend
        .start(Source::File(file.path().to_owned()), String::new(), options, "test")
        .unwrap();
    next_matching(&mut updates, |u| u.frame.is_some());
    for _ in 0..2 {
        assert!(player.switch_audio_only(true));
        let status = next_matching(&mut updates, |u| {
            u.status
                .as_ref()
                .is_some_and(|s| s.info.as_ref().is_some_and(|i| i.audio.is_some() && i.video.is_none()))
        })
        .status
        .unwrap();
        let audio = next_matching(&mut updates, |u| {
            assert!(u.frame.is_none());
            u.status.as_ref().is_some_and(|s| s.position > status.position)
        })
        .status
        .unwrap();
        assert_eq!(audio.speed, 0.25);
        assert_eq!(audio.volume, Some(35));
        assert!(player.switch_audio_only(false));
        next_matching(&mut updates, |u| {
            if let Some(s) = &u.status {
                assert!(s.position + 0.05 >= audio.position);
                assert_eq!(s.speed, 0.25);
                assert_eq!(s.volume, Some(35));
            }
            u.frame.is_some()
        });
    }
    drop(player);
    backend.wait_for_stopped_players();
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires a single-layer Dolby Vision HEVC clip and VideoToolbox"]
fn dolby_vision_uses_native_hdr_and_sdr_output() {
    use media_core::playback::{Frame, SharedFrame, HdrOutput};
    use video_frame::macos::Transfer;

    let backend = MpvBackend::default();
    for hardware in [HardwareDecode::Auto, HardwareDecode::AutoCopy, HardwareDecode::Off] {
        let mut options = video_options(true);
        options.output.hardware = hardware;
        let source = Source::File(std::env::var_os("GILIGILI_DOVI_CLIP").unwrap().into());
        let (player, mut updates) =
            backend.start(source, String::new(), options, "GiliGili test").unwrap();
        let mut next = |expected| {
            let mut pts = None;
            next_matching(&mut updates, |update| {
                let Some(frame) = &update.frame else { return false };
                let Frame::Shared(SharedFrame::CoreVideo(frame)) = frame else {
                    panic!("Dolby Vision fell back to software output");
                };
                let yuv = frame.yuv().unwrap();
                pts = (yuv.color.transfer == expected).then_some(yuv.pts);
                pts.is_some()
            });
            pts.unwrap()
        };
        let pts = next(Transfer::Pq);
        player.send(Command::SetHdrOutput(HdrOutput::Off));
        assert_eq!(next(Transfer::Bt1886), pts);
        player.send(Command::SetHdrOutput(HdrOutput::Auto));
        assert_eq!(next(Transfer::Pq), pts);
        drop(player);
        backend.wait_for_stopped_players();
    }
}
