mod journey;
pub(crate) use journey::track_cover;
use std::{
    io,
    path::PathBuf,
    time::{Duration, Instant},
};
use app_core::{Application, NetworkPrefs, backup::LocalData, links::Bvid};
use media_core::playback::{Backend, Phase};
use gpui_kit::{AsyncWindowContext, WeakEntity};
use ui_core::shortcuts::PLAYBACK_SPACE;
pub use ui_detail::playback_test::{Sample, Step};
use super::{MainView, Route, Settings, VideoId, VideoLink, VideoOpen};

pub enum Input {
    File(PathBuf),
    Controls(PathBuf),
    Journey(PathBuf, PathBuf),
    Online(Bvid),
}

async fn measure(
    main: WeakEntity<MainView>,
    input: Input,
    cx: &mut AsyncWindowContext,
    report: impl Fn(Sample) -> bool,
) -> gpui_kit::Result<()> {
    match input {
        Input::Journey(first, second) => return journey::run(main, first, second, cx).await,
        Input::Controls(path) => {
            let detail = open_file(&main, path, cx)?;
            check_controls(&detail, cx).await?;
            if std::env::var_os("GILIGILI_PLAYBACK_TOUCH").is_some() {
                check_touch(&detail, cx).await?;
            }
            #[cfg(target_os = "macos")]
            if let Some(root) = std::env::var_os("GILIGILI_PLAYBACK_OUTPUT") {
                check_picture(PathBuf::from(root), cx).await?;
            }
            return Ok(());
        }
        Input::File(path) => {
            main.update_in(cx, |main, window, cx| main.open_local_video(path, window, cx))?
        }
        Input::Online(bvid) => main.update_in(cx, |main, window, cx| {
            main.open_detail(
                VideoLink { id: VideoId::Bv(bvid), part: None, start: None },
                VideoOpen { play_now: true, ..Default::default() },
                window,
                cx,
            )
        })?,
    }
    let detail = current(&main, cx)?;
    let mut passed = true;
    for step in [Step::Open, Step::Forward, Step::Backward, Step::Refresh] {
        if !matches!(step, Step::Open) {
            detail.update_in(cx, |view, window, cx| view.begin_sample(step, window, cx))??;
        }
        loop {
            draw_frame(cx).await?;
            if let Some(sample) = detail.update_in(cx, |view, _, _| view.take_sample())?? {
                passed &= report(sample);
                break;
            }
        }
    }
    if !passed {
        return Err(io::Error::other("播放指标未达标").into());
    }
    Ok(())
}

pub fn run(
    local: impl LocalData<Settings> + 'static,
    backend: impl Backend + 'static,
    connect: impl FnOnce(&NetworkPrefs) -> Result<Application, String> + Send + 'static,
    input: Input,
    report: impl Fn(Sample) -> bool + 'static,
) {
    let backend = move |_: app_core::Application| backend;
    let background =
        !matches!(input, Input::Controls(_)) || std::env::var_os("GILIGILI_PLAYBACK_TOUCH").is_none();
    crate::run_with(local, backend, connect, background, move |window, cx| {
        cx.spawn_in(window, async move |main, cx| {
            if let Err(error) = measure(main, input, cx, report).await {
                eprintln!("播放测试中止，{error:#}");
                std::process::exit(1);
            }
            let _ = cx.update(|_, cx| cx.quit());
        })
        .detach();
    });
}

#[cfg(target_os = "macos")]
async fn check_picture(root: PathBuf, cx: &mut AsyncWindowContext) -> gpui_kit::Result<()> {
    for (name, channel, other) in [("red", 0, 2), ("blue", 2, 0)] {
        let start = Instant::now();
        loop {
            draw_frame(cx).await?;
            let image = cx.update(|window, _| window.render_to_image())??;
            let (w, h) = image.dimensions();
            if w < 64 || h < 64 {
                return Err(io::Error::other("播放窗口过小，无法验证画面").into());
            }
            let mut matches = 0;
            for y in h / 2 - 32..h / 2 + 32 {
                for x in w / 2 - 32..w / 2 + 32 {
                    let pixel = image.get_pixel(x, y);
                    if pixel[channel].saturating_sub(pixel[other]) > 150 {
                        matches += 1;
                    }
                }
            }
            let found = matches > 3000;
            if found || start.elapsed() > Duration::from_secs(8) {
                let path = root.join(format!("{name}.png"));
                cx.background_executor().spawn(async move { image.save(path) }).await?;
                if !found {
                    return Err(io::Error::other(format!("未渲染预期画面 {name}")).into());
                }
                println!("已验证 {name} 画面");
                break;
            }
            cx.background_executor().timer(Duration::from_millis(200)).await;
        }
    }
    Ok(())
}

async fn check_controls(detail: &Detail, cx: &mut AsyncWindowContext) -> gpui_kit::Result<Duration> {
    #[derive(Debug)]
    enum Check {
        Playing,
        Pausing,
        Paused(Duration),
        Resuming { position: Duration, frames: usize },
    }

    let mut check = Check::Playing;
    let mut start = Instant::now();
    loop {
        draw_frame(cx).await?;
        let (status, frames) = detail.update_in(cx, |view, _, _| {
            let status = view.sample_status().map(|s| {
                (
                    s.phase.clone(),
                    s.confirmed_position,
                    s.info.as_ref().is_some_and(|i| i.audio.is_some()),
                )
            });
            (status, view.sampled_frames())
        })?;
        if start.elapsed() > Duration::from_secs(6) {
            return Err(io::Error::other(format!(
                "{check:?} 超时，收到 {frames} 帧，位置 {:?}",
                status.and_then(|(_, p, _)| p)
            ))
            .into());
        }
        let Some((phase, Some(position), audio)) = status else {
            continue;
        };
        let elapsed = start.elapsed();
        match check {
            Check::Playing
                if phase == Phase::Playing
                    && audio
                    && frames >= 2
                    && position >= Duration::from_millis(200) =>
            {
                println!("播放 {elapsed:?}，位置 {position:?}，收到 {frames} 帧");
                check = Check::Pausing;
            }
            Check::Pausing if phase == Phase::Paused => {
                check = Check::Paused(position);
                start = Instant::now();
                continue;
            }
            Check::Paused(at) => {
                if phase != Phase::Paused || at != position {
                    return Err(io::Error::other("暂停后状态或进度改变").into());
                }
                if elapsed < Duration::from_millis(350) {
                    continue;
                }
                println!("暂停 {elapsed:?}，位置 {position:?}，收到 {frames} 帧");
                check = Check::Resuming { position, frames };
            }
            Check::Resuming { position: at, frames: before }
                if phase == Phase::Playing
                    && frames > before
                    && position >= at + Duration::from_millis(200) =>
            {
                detail.update_in(cx, |view, _, _| {
                    if let Some(video) = view
                        .sample_status()
                        .and_then(|s| s.info.as_ref())
                        .and_then(|i| i.video.as_ref())
                    {
                        println!(
                            "视频解码器 {:?}，硬件解码 {:?}",
                            video.decoder, video.hardware_decoder
                        );
                    }
                })?;
                println!("恢复 {elapsed:?}，位置 {position:?}，收到 {frames} 帧");
                return Ok(position);
            }
            _ => continue,
        }
        start = Instant::now();
        key(PLAYBACK_SPACE, cx)?;
    }
}

async fn check_touch(detail: &Detail, cx: &mut AsyncWindowContext) -> gpui_kit::Result<()> {
    use gpui::{TouchEvent, TouchId, TouchPhase::*, PlatformInput, px, point};
    let sample = |cx: &mut AsyncWindowContext| {
        detail.update_in(cx, |view, window, cx| view.sample_controls(window, cx))
    };
    let send = |id, phase, position, cx: &mut AsyncWindowContext| {
        cx.update(|window, cx| {
            window.dispatch_event(
                PlatformInput::Touch(TouchEvent {
                    id: TouchId(id),
                    phase,
                    position,
                    ..Default::default()
                }),
                cx,
            );
        })
    };
    let start = Instant::now();
    let initial = loop {
        draw_frame(cx).await?;
        let controls = sample(cx)?;
        if controls.shown
            && cx.update(|window, _| {
                window.visibility().is_visible() && !window.is_fullscreen_transitioning()
            })?
            && controls.timeline.size.width > px(0.)
        {
            break controls;
        }
        if start.elapsed() > Duration::from_secs(2) {
            return Err(io::Error::other("未显示播放器控制栏").into());
        }
    };
    let bounds = initial.timeline;
    let center = bounds.center();
    let stage = center - point(px(0.), px(100.));
    for (from, to) in [(40., 80.), (80., 40.)] {
        for (phase, radius) in [(Started, from), (Moved, to), (Ended, to)] {
            let offset = point(px(radius), px(0.));
            send(10, phase, stage - offset, cx)?;
            send(11, phase, stage + offset, cx)?;
        }
        draw_frame(cx).await?;
        let controls = sample(cx)?;
        if controls.revision != initial.revision || controls.shown != initial.shown {
            return Err(io::Error::other("双指捏合误触播放控制").into());
        }
    }
    send(1, Started, center, cx)?;
    send(1, Moved, center + point(px(30.), px(0.)), cx)?;
    draw_frame(cx).await?;
    if !sample(cx)?.dragging {
        return Err(io::Error::other("触摸进度条未开始拖动").into());
    }
    send(1, Cancelled, center, cx)?;
    draw_frame(cx).await?;
    if sample(cx)?.revision != initial.revision || sample(cx)?.dragging {
        return Err(io::Error::other("取消触摸拖动后仍提交了跳转").into());
    }
    let shown = sample(cx)?.shown;
    send(2, Started, stage, cx)?;
    send(2, Ended, stage, cx)?;
    draw_frame(cx).await?;
    if sample(cx)?.shown == shown {
        return Err(io::Error::other("轻触画面未切换控制栏").into());
    }
    let hold = stage - point(px(0.), px(50.));
    send(3, Started, hold, cx)?;
    let start = Instant::now();
    while !sample(cx)?.holding {
        if !cx.update(|window, _| window.visibility().is_visible())? {
            return Err(io::Error::other("窗口被遮挡，长按测试中断").into());
        }
        if start.elapsed() > Duration::from_secs(2) {
            return Err(io::Error::other("长按画面未触发倍速").into());
        }
        draw_frame(cx).await?;
    }
    send(3, Cancelled, hold, cx)?;
    if sample(cx)?.holding {
        return Err(io::Error::other("触摸取消后未恢复倍速").into());
    }
    let left = stage - point(bounds.size.width * 0.3, px(0.));
    for id in [4, 5] {
        send(id, Started, left, cx)?;
        send(id, Ended, left, cx)?;
        draw_frame(cx).await?;
    }
    if sample(cx)?.revision != initial.revision + 1 {
        return Err(io::Error::other("双击左侧未执行一次快退").into());
    }
    let start = Instant::now();
    while !sample(cx)?.shown
        || !detail.update_in(cx, |view, _, _| {
            view.sample_status()
                .is_some_and(|s| s.phase == Phase::Playing && s.seek_revision > initial.revision)
        })?
    {
        if start.elapsed() > Duration::from_secs(2) {
            return Err(io::Error::other("双击后未恢复播放").into());
        }
        draw_frame(cx).await?;
    }
    send(6, Started, center, cx)?;
    send(6, Moved, center + point(px(30.), px(0.)), cx)?;
    send(6, Ended, center + point(px(30.), px(0.)), cx)?;
    draw_frame(cx).await?;
    if sample(cx)?.revision != initial.revision + 2 || sample(cx)?.dragging {
        return Err(io::Error::other("正常松手未执行一次跳转").into());
    }
    println!("已验证触屏控制栏、双击快退、长按倍速、进度拖动与取消");
    Ok(())
}

fn key(name: &'static str, cx: &mut AsyncWindowContext) -> gpui_kit::Result<()> {
    let keystroke = gpui::Keystroke::parse(name)?;
    cx.update(|window, cx| {
        window.dispatch_keystroke(keystroke.clone(), cx);
        window.dispatch_event(gpui::PlatformInput::KeyUp(gpui::KeyUpEvent { keystroke }), cx);
    })?;
    Ok(())
}

async fn draw_frame(cx: &mut AsyncWindowContext) -> gpui_kit::Result<()> {
    cx.background_executor().timer(Duration::from_millis(16)).await;
    cx.update(|window, cx| window.draw(cx).clear(cx))?;
    Ok(())
}

type Detail = WeakEntity<ui_detail::DetailView>;

fn open_file(
    main: &WeakEntity<MainView>,
    path: PathBuf,
    cx: &mut AsyncWindowContext,
) -> gpui_kit::Result<Detail> {
    main.update_in(cx, |main, window, cx| main.open_local_video(path, window, cx))?;
    current(main, cx)
}

fn current(main: &WeakEntity<MainView>, cx: &mut AsyncWindowContext) -> gpui_kit::Result<Detail> {
    Ok(main.update_in(cx, |main, window, cx| {
        let Route::Detail { view, .. } = main.history.current() else {
            return Err(io::Error::other("未进入播放页"));
        };
        view.update(cx, |view, cx| view.begin_sample(Step::Open, window, cx))?;
        Ok(view.downgrade())
    })??)
}
