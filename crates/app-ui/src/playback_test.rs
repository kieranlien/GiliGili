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
                check_volume(&main, &detail, cx).await?;
                check_touch(&detail, cx).await?;
            }
            #[cfg(target_os = "macos")]
            if let Some(root) = std::env::var_os("GILIGILI_PLAYBACK_OUTPUT") {
                check_picture(PathBuf::from(root), cx).await?;
            }
            check_audio_shortcuts(&main, &detail, cx).await?;
            return check_episode_shortcuts(&main, cx).await;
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

async fn wait_for_audio(
    detail: &Detail,
    cx: &mut AsyncWindowContext,
    step: &str,
    ready: impl Fn(&media_core::playback::Status) -> bool,
) -> gpui_kit::Result<()> {
    let start = Instant::now();
    loop {
        draw_frame(cx).await?;
        if detail.read_with(cx, |view, _| view.sample_status().is_some_and(&ready))? {
            return Ok(());
        }
        if start.elapsed() > Duration::from_secs(2) {
            let status = detail
                .read_with(cx, |view, _| view.sample_status().map(|s| (s.position, s.seek_revision)))?;
            return Err(io::Error::other(format!("{step}超时，播放状态 {status:?}")).into());
        }
    }
}

async fn check_volume(
    main: &WeakEntity<MainView>,
    detail: &Detail,
    cx: &mut AsyncWindowContext,
) -> gpui_kit::Result<()> {
    use gpui::{MouseMoveEvent, PlatformInput, ScrollDelta, ScrollEvent, ScrollSource, point, px};
    use crate::background_playback::AudioPanel;

    let audio = main.read_with(cx, |main, cx| main.background_audio(cx).is_some())?;
    let trigger = if audio {
        cx.update(|window, _| {
            let size = window.viewport_size();
            point(
                size.width - px(122.),
                size.height - px(crate::background_playback::AUDIO_HEIGHT / 2.),
            )
        })?
    } else {
        let rail = detail.update_in(cx, |view, window, cx| view.sample_controls(window, cx).timeline)?;
        point(rail.right() - px(132.), rail.center().y + px(24.))
    };
    let move_to = |position, cx: &mut AsyncWindowContext| {
        cx.update(|window, cx| {
            window.dispatch_event(
                PlatformInput::MouseMove(MouseMoveEvent { position, ..Default::default() }),
                cx,
            );
        })
    };
    let scroll = |position, delta, cx: &mut AsyncWindowContext| {
        cx.update(|window, cx| {
            window.dispatch_event(
                PlatformInput::Scroll(ScrollEvent {
                    position,
                    source: ScrollSource::Wheel,
                    delta: ScrollDelta::Lines(point(0., delta)),
                    ..Default::default()
                }),
                cx,
            );
        })
    };
    let level = |cx: &mut AsyncWindowContext| detail.read_with(cx, |view, _| view.sampled_volume().0);
    let open = |cx: &mut AsyncWindowContext| {
        if audio {
            main.read_with(cx, |main, _| main.audio_menu.is_open_for(AudioPanel::Volume))
        } else {
            detail.read_with(cx, |view, _| view.sampled_volume().1)
        }
    };
    let initial = level(cx)?;
    let step = ui_kit::ui::player::volume::STEP as u16;
    let direction = if initial >= step { -1. } else { 1. };
    if !cx.update(|window, _| window.is_window_active())? {
        return Err(io::Error::other("窗口失去焦点，音量悬停测试中断").into());
    }
    move_to(trigger, cx)?;
    draw_frame(cx).await?;
    draw_frame(cx).await?;
    if !open(cx)? {
        return Err(io::Error::other("悬停音量按钮未展开菜单").into());
    }
    scroll(trigger, direction, cx)?;
    draw_frame(cx).await?;
    if level(cx)?.abs_diff(initial) != step {
        return Err(io::Error::other("音量按钮滚轮调节步长错误").into());
    }
    let panel = trigger - point(px(0.), px(70.));
    move_to(panel, cx)?;
    draw_frame(cx).await?;
    cx.background_executor().timer(Duration::from_millis(320)).await;
    if !open(cx)? {
        return Err(io::Error::other("进入音量面板时菜单提前关闭").into());
    }
    scroll(panel, -direction, cx)?;
    draw_frame(cx).await?;
    if level(cx)? != initial {
        return Err(io::Error::other("音量面板内滚轮未恢复音量").into());
    }
    move_to(trigger - point(px(260.), px(120.)), cx)?;
    draw_frame(cx).await?;
    cx.background_executor().timer(Duration::from_millis(320)).await;
    if open(cx)? {
        return Err(io::Error::other("移出音量面板后菜单未关闭").into());
    }
    println!(
        "已验证{}音量悬停、跨面板移动、滚轮调节和移出关闭",
        if audio { "听视频" } else { "视频" }
    );
    Ok(())
}

async fn check_audio_shortcuts(
    main: &WeakEntity<MainView>,
    detail: &Detail,
    cx: &mut AsyncWindowContext,
) -> gpui_kit::Result<()> {
    use crate::{navigation::Destination, shortcuts::GridCommand};
    use gpui::{point, px};

    let sample = |cx: &mut AsyncWindowContext| {
        detail.update_in(cx, |view, window, cx| view.sample_controls(window, cx))
    };
    let initial = sample(cx)?.revision;
    key("a", cx)?;
    draw_frame(cx).await?;
    main.update_in(cx, |main, window, cx| main.navigate(Destination::Home, window, cx))?;
    let start = Instant::now();
    loop {
        draw_frame(cx).await?;
        if main.read_with(cx, |main, cx| main.browse_grid_available(GridCommand::Right, cx))? {
            break;
        }
        if start.elapsed() > Duration::from_secs(3) {
            return Err(io::Error::other("首页卡片未就绪").into());
        }
    }
    key("right", cx)?;
    draw_frame(cx).await?;
    if sample(cx)?.revision != initial {
        return Err(io::Error::other("卡片导航触发了快进").into());
    }
    key(PLAYBACK_SPACE, cx)?;
    wait_for_audio(detail, cx, "首页空格暂停", |s| s.phase == Phase::Paused).await?;
    let origin = detail
        .read_with(cx, |view, _| view.sample_status().map(|s| s.position))?
        .ok_or_else(|| io::Error::other("未获得听视频进度"))?;
    let position = cx.update(|window, _| {
        let size = window.viewport_size();
        point(
            size.width - px(7.),
            size.height - px(crate::background_playback::AUDIO_HEIGHT / 2.),
        )
    })?;
    click(position, cx)?;
    draw_frame(cx).await?;
    if !main.update_in(cx, |main, window, cx| main.audio_focus.contains_focused(window, cx))? {
        return Err(io::Error::other("点击后底部栏未获得焦点").into());
    }
    key("right", cx)?;
    let step = f64::from(media_core::playback::SEEK_SECONDS);
    wait_for_audio(detail, cx, "底部栏右键快进", |s| {
        s.seek_revision == initial + 1 && (s.position - origin - step).abs() < 0.5
    })
    .await?;
    key("escape", cx)?;
    draw_frame(cx).await?;
    key("left", cx)?;
    if !main.update_in(cx, |main, window, cx| main.grid_focused(window, cx))?
        || sample(cx)?.revision != initial + 1
    {
        return Err(io::Error::other("退出控制栏后未恢复卡片导航").into());
    }
    main.update_in(cx, |main, window, cx| main.navigate(Destination::Settings, window, cx))?;
    draw_frame(cx).await?;
    key("left", cx)?;
    let revision = initial + 2;
    wait_for_audio(detail, cx, "设置页左键回退", |s| {
        s.seek_revision == revision && (s.position - origin).abs() < 0.5
    })
    .await?;
    key(PLAYBACK_SPACE, cx)?;
    wait_for_audio(detail, cx, "设置页空格继续", |s| s.phase == Phase::Playing).await?;
    #[cfg(target_os = "macos")]
    if let Some(path) = std::env::var_os("GG_SIDEBAR_PROOF") {
        let path = PathBuf::from(path);
        for state in ["on", "off"] {
            if state == "off" {
                let close = cx.update(|window, _| {
                    let size = window.viewport_size();
                    point(size.width - px(26.),size.height - px(24.))
                })?;
                click(close, cx)?;
            }
            for _ in 0..14 { draw_frame(cx).await?; }
            assert_eq!(main.read_with(cx, |main, cx| main.background_audio(cx).is_some())?, state == "on");
            let image = cx.update(|window, _| window.render_to_image())??;
            image.save(path.with_extension(format!("{state}.png")))?;
        }
        return Ok(());
    }
    let rate = |cx: &mut AsyncWindowContext| {
        detail.read_with(cx, |view, _| view.background_audio().and_then(|audio| audio.rate))
    };
    let normal = rate(cx)?;
    let keystroke = gpui::Keystroke::parse("right")?;
    cx.update(|window, cx| window.dispatch_keystroke(keystroke.clone(), cx))?;
    let start = Instant::now();
    while !sample(cx)?.holding {
        draw_frame(cx).await?;
        if start.elapsed() > Duration::from_secs(2) {
            return Err(io::Error::other("长按右键未加速").into());
        }
    }
    if rate(cx)? == normal {
        return Err(io::Error::other("底部栏未显示长按倍速").into());
    }
    cx.update(|window, cx| {
        window.dispatch_event(gpui::PlatformInput::KeyUp(gpui::KeyUpEvent { keystroke }), cx);
    })?;
    let start = Instant::now();
    while sample(cx)?.holding && start.elapsed() < Duration::from_secs(1) {
        draw_frame(cx).await?;
    }
    if sample(cx)?.holding || sample(cx)?.revision != revision || rate(cx)? != normal {
        return Err(io::Error::other("松开右键后仍在加速或额外快进").into());
    }
    if std::env::var_os("GILIGILI_PLAYBACK_TOUCH").is_some() {
        check_volume(main, detail, cx).await?;
    }
    key("m", cx)?;
    draw_frame(cx).await?;
    if !detail.read_with(cx, |view, _| view.background_audio().is_some_and(|audio| audio.volume == 0))? {
        return Err(io::Error::other("设置页无法静音").into());
    }
    main.update_in(cx, |main, window, cx| main.focus_settings_search(window, cx))?;
    draw_frame(cx).await?;
    if !cx.update(|window, _| window.context_stack().iter().any(|context| context.contains("Input")))? {
        return Err(io::Error::other("设置搜索框未获得焦点").into());
    }
    key(PLAYBACK_SPACE, cx)?;
    key("left", cx)?;
    key("right", cx)?;
    key("m", cx)?;
    draw_frame(cx).await?;
    if !detail.read_with(cx, |view, _| {
        view.background_audio().is_some_and(|audio| audio.volume == 0)
            && view
                .sample_status()
                .is_some_and(|s| s.phase == Phase::Playing && s.seek_revision == revision)
    })? {
        return Err(io::Error::other("卡片导航或搜索输入误触发了播放快捷键").into());
    }
    key("escape", cx)?;
    draw_frame(cx).await?;
    let rail = cx.update(|window, _| {
        let size = window.viewport_size();
        point(
            size.width * 0.55,
            size.height - px(crate::background_playback::AUDIO_HEIGHT - 7.),
        )
    })?;
    cx.update(|window, cx| {
        window.dispatch_event(
            gpui::PlatformInput::MouseMove(gpui::MouseMoveEvent {
                position: rail,
                ..Default::default()
            }),
            cx,
        );
    })?;
    draw_frame(cx).await?;
    click(rail, cx)?;
    wait_for_audio(detail, cx, "底部栏进度跳转", |s| {
        s.seek_revision == revision + 1 && (s.position / s.duration - 0.5).abs() < 0.12
    })
    .await?;
    let end = point(rail.x * 0.55, rail.y);
    cx.update(|window, cx| {
        use gpui::{MouseButton, MouseDownEvent, MouseMoveEvent, PlatformInput};
        window.dispatch_event(
            PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left,
                position: rail,
                click_count: 1,
                ..Default::default()
            }),
            cx,
        );
        for position in [point(rail.x - px(16.), rail.y), end] {
            window.dispatch_event(
                PlatformInput::MouseMove(MouseMoveEvent {
                    position,
                    pressed_button: Some(MouseButton::Left),
                    ..Default::default()
                }),
                cx,
            );
        }
    })?;
    draw_frame(cx).await?;
    if sample(cx)?.revision != revision + 1 {
        return Err(io::Error::other("拖动进度条时提前跳转").into());
    }
    cx.update(|window, cx| {
        window.dispatch_event(
            gpui::PlatformInput::MouseUp(gpui::MouseUpEvent {
                button: gpui::MouseButton::Left,
                position: end,
                click_count: 1,
                ..Default::default()
            }),
            cx,
        );
    })?;
    wait_for_audio(detail, cx, "底部栏拖动松手", |s| {
        s.seek_revision == revision + 2 && (s.position / s.duration - 0.25).abs() < 0.12
    })
    .await?;
    println!("已验证听视频暂停、继续、静音、快进快退、长按加速、卡片导航、搜索输入、进度点击和拖动");
    Ok(())
}

async fn check_episode_shortcuts(
    main: &WeakEntity<MainView>,
    cx: &mut AsyncWindowContext,
) -> gpui_kit::Result<()> {
    use media_core::playlist::{Order, Playlist};
    use std::num::NonZeroU64;

    let episodes = [NonZeroU64::MIN, NonZeroU64::MIN.saturating_add(1)].map(|id| app_core::Episode {
        link: VideoLink { id: VideoId::Av(id), part: None, start: None },
        cid: None,
        title: format!("测试第 {id} 集"),
        duration: None,
        cover: None,
    });
    let visit = main.update_in(cx, |main, window, cx| {
        main.open_detail(
            episodes[0].link.clone(),
            VideoOpen {
                playlist: Playlist::new(episodes.to_vec(), 0, Order::Forward),
                play_now: true,
                audio_only: true,
                ..Default::default()
            },
            window,
            cx,
        );
        main.history.current_visit_id()
    })?;
    let (previous, next) = if cfg!(target_os = "macos") {
        ("cmd-[", "cmd-]")
    } else {
        ("ctrl-[", "ctrl-]")
    };
    draw_frame(cx).await?;
    for (shortcut, index) in [(previous, 0), (next, 1), (next, 1), (previous, 0)] {
        key(shortcut, cx)?;
        draw_frame(cx).await?;
        let selected = main.read_with(cx, |main, cx| {
            let Route::Detail { view, .. } = main.history.current() else {
                return false;
            };
            main.history.current_visit_id() == visit
                && view.read(cx).sampled_video() == Some(&episodes[index].link.id)
                && main
                    .background_audio(cx)
                    .and_then(|a| a.episodes)
                    .is_some_and(|neighbors| {
                        neighbors.previous == (index == 1) && neighbors.next == (index == 0)
                    })
        })?;
        if !selected {
            return Err(io::Error::other(format!("{shortcut} 未停留在第 {} 集", index + 1)).into());
        }
    }
    println!("已验证听视频切集、列表边界与页面历史");
    Ok(())
}

fn click(position: gpui::Point<gpui::Pixels>, cx: &mut AsyncWindowContext) -> gpui_kit::Result<()> {
    use gpui::{MouseButton, MouseDownEvent, MouseUpEvent, MouseMoveEvent, PlatformInput};
    cx.update(|window, cx| {
        window.dispatch_event(
            PlatformInput::MouseMove(MouseMoveEvent { position, ..Default::default() }),
            cx,
        );
        window.dispatch_event(
            PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left,
                position,
                click_count: 1,
                ..Default::default()
            }),
            cx,
        );
        window.dispatch_event(
            PlatformInput::MouseUp(MouseUpEvent {
                button: MouseButton::Left,
                position,
                click_count: 1,
                ..Default::default()
            }),
            cx,
        );
    })?;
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
