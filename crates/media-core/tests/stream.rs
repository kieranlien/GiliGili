use std::time::{Duration, Instant};

use media_core::playback::{
    Command, Phase, Status,
    stream::{PositionSample, Retry, StreamError, StreamEvent, StreamState},
};

#[test]
fn split_audio_start_waits_for_progress_before_animating_danmaku() {
    let mut stream = StreamState::new(true, true);
    stream.observe(StreamEvent::Loaded);
    stream.observe(StreamEvent::Restarted);
    assert_eq!(stream.prepare(Duration::ZERO, true, || true), Ok(true));
    let mut status = Status { speed: 1., ..Status::default() };
    let start = Instant::now();
    let at = |ms| start + Duration::from_millis(ms);
    let sample = |position| PositionSample {
        position: Some(position),
        seeking: Some(false),
        ..PositionSample::default()
    };

    for ms in [0, 100, 200] {
        stream.update_status(&mut status, sample(12.), at(ms));
        assert!(stream.waiting_for_progress());
        assert!(status.phase == Phase::Playing);
        assert_eq!(status.confirmed_position, Some(Duration::from_secs(12)));
        assert_eq!(status.danmaku_clock.position(at(ms + 90)), Some((12., false)));
    }
    stream.update_status(&mut status, sample(12.08), at(350));
    assert!(!stream.waiting_for_progress());
    assert_eq!(status.danmaku_clock.position(at(350)), Some((12.08, true)));
    assert_eq!(status.danmaku_clock.position(at(400)), Some((12.08 + 0.05, true)));
}

#[test]
fn starts_after_file_restart_and_first_frame_even_at_deadline() {
    let mut stream = StreamState::new(true, false);
    let before_deadline = Duration::from_secs(11);
    let deadline = Duration::from_secs(12);

    assert!(stream.waiting_for_restart());
    assert_eq!(stream.prepare(before_deadline, true, || false), Ok(false));
    stream.observe(StreamEvent::Loaded);
    assert!(stream.loaded());
    assert!(stream.waiting_for_restart());
    assert!(stream.waiting_for_playback());
    assert!(stream.waiting_for_restart());
    assert_eq!(stream.prepare(before_deadline, true, || false), Ok(false));

    stream.observe(StreamEvent::Restarted);
    assert!(!stream.waiting_for_restart());
    assert_eq!(stream.prepare(before_deadline, false, || false), Ok(false));
    assert!(!stream.should_report(true));
    assert_eq!(stream.prepare(deadline, false, || false), Err(StreamError::Timeout));
    assert_eq!(stream.prepare(deadline, true, || false), Ok(true));
    assert!(stream.should_report(true));
    assert!(!stream.should_report(false));
    stream.observe(StreamEvent::Seeking);
    assert!(!stream.waiting_for_restart());
}

#[test]
fn selects_fallback_based_on_which_stage_failed() {
    let mut stream = StreamState::new(false, true);
    assert_eq!(stream.end(true), Ok(()));
    assert_eq!(stream.retry(), Retry::NextCandidate);
    stream.observe(StreamEvent::OpenFailed);
    assert_eq!(stream.retry(), Retry::NextUrl);

    let mut stream = StreamState::new(false, true);
    stream.observe(StreamEvent::Loaded);
    stream.observe(StreamEvent::OpenFailed);
    stream.observe(StreamEvent::Restarted);
    assert_eq!(stream.end(true), Err(StreamError::Interrupted));
    assert_eq!(
        stream.prepare(Duration::ZERO, false, || false),
        Err(StreamError::MissingAudio)
    );
    assert_eq!(stream.retry(), Retry::NextCandidate);
    assert_eq!(stream.prepare(Duration::ZERO, false, || true), Ok(true));
    assert_eq!(stream.end(false), Err(StreamError::Interrupted));
    assert_eq!(stream.retry(), Retry::Stop);
}

#[test]
fn end_overrides_pause_and_uses_duration_as_final_position() {
    let mut stream = StreamState::new(false, true);
    stream.observe(StreamEvent::Loaded);
    stream.observe(StreamEvent::Restarted);
    assert_eq!(stream.prepare(Duration::ZERO, false, || true), Ok(true));

    let mut status = Status::default();
    for (ended, paused, buffering, expected) in [
        (false, false, false, Phase::Playing),
        (false, false, true, Phase::Buffering),
        (false, true, true, Phase::Paused),
        (true, true, true, Phase::Ended),
    ] {
        stream.update_status(
            &mut status,
            PositionSample {
                ended,
                paused,
                buffering,
                seeking: Some(false),
                position: Some(1.25),
                duration: 2.5,
            },
            Instant::now(),
        );
        assert!(status.phase == expected);
    }
    assert_eq!(status.confirmed_position, Some(Duration::from_millis(2500)));
}

#[test]
fn acknowledges_seek_and_replay_only_after_position_is_confirmed() {
    let mut stream = StreamState::new(false, true);
    stream.observe(StreamEvent::Loaded);
    stream.observe(StreamEvent::Restarted);
    assert_eq!(stream.prepare(Duration::ZERO, false, || true), Ok(true));
    let mut status = Status { speed: 1., ..Status::default() };
    let now = Instant::now();
    let at = |position, seeking| PositionSample {
        position: Some(position),
        seeking,
        ..PositionSample::default()
    };

    stream.update_status(&mut status, at(29.5, Some(false)), now);
    assert_eq!(
        status.danmaku_clock.position(now + Duration::from_millis(10)),
        Some((29.51, true))
    );

    stream.command(&Command::SeekTo { position: 30., revision: 7 }, now);
    stream.update_status(&mut status, at(29.5, Some(false)), now);
    assert_eq!(status.seek_revision, 0);
    assert_eq!(status.confirmed_position, None);
    assert_eq!(status.danmaku_clock.position(now), None);

    stream.observe(StreamEvent::Seeking);
    stream.update_status(&mut status, at(30., Some(false)), now);
    assert_eq!(status.confirmed_position, None);
    stream.observe(StreamEvent::Restarted);
    assert!(stream.should_report(false));
    stream.update_status(&mut status, at(30.2505, Some(false)), now);
    assert_eq!(status.seek_revision, 7);
    assert_eq!(status.confirmed_position, Some(Duration::from_millis(30250)));
    assert_eq!(status.danmaku_clock.position(now), Some((30.2505, true)));

    stream.begin_poll();
    stream.command(&Command::Replay { revision: 8 }, now);
    stream.update_status(&mut status, at(0., Some(false)), now);
    assert_eq!(status.seek_revision, 7);
    stream.observe(StreamEvent::Seeking);
    stream.observe(StreamEvent::Restarted);
    stream.update_status(&mut status, at(0., None), now);
    assert_eq!(status.seek_revision, 7);
    assert_eq!(status.confirmed_position, None);
    stream.update_status(&mut status, at(0., Some(false)), now);
    assert_eq!(status.seek_revision, 8);
    assert_eq!(status.confirmed_position, Some(Duration::ZERO));
}

#[test]
fn stalled_stream_retries_once_until_playback_advances() {
    let mut stream = StreamState::new(true, true);
    let start = Instant::now();
    let at = |seconds| start + Duration::from_secs(seconds);
    let position = Duration::from_secs(23);
    let mut status = Status {
        phase: Phase::Playing,
        confirmed_position: Some(position),
        ..Status::default()
    };
    assert_eq!(stream.stalled_position(&status, at(0), None), Ok(None));
    status.confirmed_position = None;
    assert_eq!(
        stream.stalled_position(&status, start + Duration::from_millis(3999), None),
        Ok(None)
    );
    assert_eq!(
        stream.stalled_position(&status, start + Duration::from_millis(4000), None),
        Ok(Some(position))
    );
    stream.reopen(true);
    status.phase = Phase::Buffering;
    assert_eq!(stream.stalled_position(&status, at(10), None), Ok(None));
    assert_eq!(stream.stalled_position(&status, at(15), None), Ok(None));
    assert_eq!(stream.stalled_position(&status, at(22), None), Err(StreamError::Timeout));

    status.phase = Phase::Playing;
    status.confirmed_position = Some(Duration::from_secs(25));
    assert_eq!(stream.stalled_position(&status, at(23), None), Ok(None));
    status.phase = Phase::Buffering;
    assert_eq!(stream.stalled_position(&status, at(28), None), Ok(status.confirmed_position));
}

#[test]
fn a_speculative_position_does_not_cancel_paused_seek_recovery() {
    let mut stream = StreamState::new(false, true);
    stream.observe(StreamEvent::Loaded);
    stream.observe(StreamEvent::Restarted);
    assert_eq!(stream.prepare(Duration::ZERO, false, || true), Ok(true));
    let now = Instant::now();
    let mut status = Status::default();
    stream.command(&Command::SeekTo { position: 20., revision: 2 }, now);
    stream.update_status(
        &mut status,
        PositionSample {
            paused: true,
            position: Some(20.),
            seeking: Some(false),
            ..Default::default()
        },
        now,
    );
    assert_eq!(status.seek_revision, 0);
    assert_eq!(status.confirmed_position, None);
    stream.observe(StreamEvent::Seeking);
    assert_eq!(
        stream.stalled_position(&status, now + Duration::from_secs(4), None),
        Ok(Some(Duration::from_secs(20)))
    );
}

#[test]
fn only_an_outstanding_seek_allows_recovery_while_paused() {
    let mut stream = StreamState::new(true, true);
    let start = Instant::now();
    let at = |seconds| start + Duration::from_secs(seconds);
    let status = Status { phase: Phase::Paused, ..Status::default() };
    assert_eq!(stream.stalled_position(&status, at(0), None), Ok(None));
    assert_eq!(stream.stalled_position(&status, at(20), None), Ok(None));
    stream.command(&Command::SeekTo { position: 30., revision: 1 }, at(21));
    assert_eq!(stream.stalled_position(&status, at(21), None), Ok(None));
    stream.command(&Command::SeekTo { position: 12., revision: 2 }, at(25));
    assert_eq!(stream.stalled_position(&status, at(25), None), Ok(None));
    assert_eq!(stream.stalled_position(&status, at(26), None), Ok(None));
    assert_eq!(
        stream.stalled_position(&status, at(25) + Duration::from_millis(4000), None),
        Ok(Some(Duration::from_secs(12)))
    );
}

#[test]
fn playing_without_forward_progress_triggers_recovery_despite_timestamp_jitter() {
    let mut stream = StreamState::new(true, true);
    let start = Instant::now();
    let mut status = Status { phase: Phase::Playing, ..Status::default() };
    for (elapsed, position) in [(0, 5000), (1000, 4990), (2000, 5000)] {
        status.confirmed_position = Some(Duration::from_millis(position));
        assert_eq!(
            stream.stalled_position(&status, start + Duration::from_millis(elapsed), None),
            Ok(None)
        );
    }
    assert_eq!(
        stream.stalled_position(&status, start + Duration::from_millis(4000), None),
        Ok(Some(Duration::from_secs(5)))
    );
}

#[test]
fn reopening_a_seek_keeps_the_last_target_and_original_deadline() {
    let mut stream = StreamState::new(true, true);
    let status = Status::default();
    let start = Instant::now();
    let at = |ms| start + Duration::from_millis(ms);
    stream.command(&Command::SeekTo { position: 42., revision: 3 }, start);
    assert_eq!(stream.stalled_position(&status, start, None), Ok(None));
    assert_eq!(stream.reopen(true), Some(Duration::from_secs(42)));
    assert_eq!(stream.stalled_position(&status, at(3999), None), Ok(None));
    assert_eq!(
        stream.stalled_position(&status, at(4000), None),
        Ok(Some(Duration::from_secs(42)))
    );
    stream.reopen(true);
    assert_eq!(stream.stalled_position(&status, at(4001), None), Ok(None));
    assert_eq!(stream.stalled_position(&status, at(8000), None), Ok(None));
    assert_eq!(stream.seek_deadline(), Some(at(16000)));
    assert_eq!(stream.stalled_position(&status, at(16000), None), Err(StreamError::Timeout));
}
