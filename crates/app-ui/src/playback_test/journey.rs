use super::{
    AsyncWindowContext, Detail, Duration, Instant, MainView, PathBuf, Phase, Route, VideoId, VideoLink,
    WeakEntity, check_controls, current, draw_frame, io, key, open_file,
};

#[derive(Debug, Clone, Copy)]
struct Progress {
    position: Duration,
    frames: usize,
    fullscreen: bool,
    revision: u64,
    duration: f64,
}

async fn playing(
    detail: &Detail,
    step: &str,
    cx: &mut AsyncWindowContext,
    ready: impl Fn(Progress) -> bool,
) -> gpui_kit::Result<Progress> {
    let start = Instant::now();
    loop {
        draw_frame(cx).await?;
        let sample = detail.update_in(cx, |view, window, _| {
            let status = view.sample_status()?;
            (status.phase == Phase::Playing).then_some(Progress {
                position: status.confirmed_position?,
                frames: view.sampled_frames(),
                fullscreen: view.is_player_fullscreen(window),
                revision: status.seek_revision,
                duration: status.duration,
            })
        })?;
        if let Some(p) = sample
            && p.frames > 0
            && ready(p)
        {
            println!("{step}，位置 {:?}，收到 {} 帧", p.position, p.frames);
            return Ok(p);
        }
        if start.elapsed() > Duration::from_secs(5) {
            return Err(io::Error::other(format!("{step}超时，播放状态 {sample:?}")).into());
        }
    }
}

fn stopped(detail: &Detail, cx: &mut AsyncWindowContext) -> gpui_kit::Result<()> {
    if let Some(view) = detail.upgrade()
        && view.read_with(cx, |view, _| view.player_running())
    {
        return Err(io::Error::other("离开页面后旧播放器仍在运行").into());
    }
    Ok(())
}

pub(super) async fn run(
    main: WeakEntity<MainView>,
    first: PathBuf,
    second: PathBuf,
    cx: &mut AsyncWindowContext,
) -> gpui_kit::Result<()> {
    home(&main, cx).await?;
    search(&main, cx).await?;
    let a = open_file(&main, first, cx)?;
    let start = check_controls(&a, cx).await?;
    let jump = Duration::from_secs(media_core::playback::SEEK_SECONDS as u64);
    key("right", cx)?;
    let mut last = playing(&a, "快进", cx, |p| {
        p.revision > 0 && p.position.abs_diff(start + jump) < Duration::from_millis(600)
    })
    .await?;
    for (shortcut, step, fullscreen) in [("f", "进入全屏", true), ("escape", "退出全屏", false)]
    {
        key(shortcut, cx)?;
        last = playing(&a, step, cx, |p| {
            p.fullscreen == fullscreen && p.position > last.position && p.frames > last.frames
        })
        .await?;
    }
    let b = open_file(&main, second, cx)?;
    playing(&b, "切换到 B", cx, |p| {
        p.frames >= 2 && p.position.as_secs() < 2 && (p.duration - 10.).abs() < 0.1
    })
    .await?;
    stopped(&a, cx)?;
    main.update_in(cx, |main, window, cx| main.travel(-1, window, cx))?;
    let restored = current(&main, cx)?;
    let resumed = playing(&restored, "返回续播 A", cx, |p| {
        p.frames >= 2
            && (p.duration - 20.).abs() < 0.1
            && p.position.abs_diff(last.position) < Duration::from_secs(1)
    })
    .await?;
    stopped(&b, cx)?;
    key("left", cx)?;
    playing(&restored, "回退", cx, |p| {
        p.revision > resumed.revision
            && p.position.abs_diff(resumed.position.saturating_sub(jump)) < Duration::from_millis(600)
    })
    .await?;
    Ok(())
}

#[derive(Default)]
struct Covers(Vec<(VideoId, gpui::Point<gpui::Pixels>)>);
impl gpui::Global for Covers {}

pub(crate) fn track_cover(element: gpui::Div, target: &app_core::feed::CardTarget) -> gpui::Div {
    let app_core::feed::CardTarget::Video(id) = target else {
        return element;
    };
    let id = id.clone();
    element.on_children_prepainted(move |bounds, _, cx| {
        if let Some(cover) = bounds.first()
            && cx.has_global::<Covers>()
        {
            cx.global_mut::<Covers>().0.push((id.clone(), cover.center()));
        }
    })
}

async fn home(main: &WeakEntity<MainView>, cx: &mut AsyncWindowContext) -> gpui_kit::Result<()> {
    use gpui::px;
    let deadline = Instant::now() + Duration::from_secs(5);
    cx.update(|_, cx| cx.set_global(Covers::default()))?;
    let (visit, offset, id, position) = loop {
        draw_frame(cx).await?;
        let card = main.update_in(cx, |main, _, cx| {
            let page = main.current_page()?;
            let bounds = page.scroll.bounds();
            if page.scroll.max_offset().y < px(240.) {
                return None;
            }
            if page.scroll.offset().y == px(0.) {
                cx.global_mut::<Covers>().0.clear();
                page.scroll.set_offset(gpui::point(px(0.), px(-240.)));
                cx.notify();
                return None;
            }
            let (id, pos) = cx
                .global::<Covers>()
                .0
                .iter()
                .find(|(_, p)| bounds.contains(p) && p.y > bounds.top() + px(40.))?;
            Some((main.history.current_visit_id(), page.scroll.offset(), id.clone(), *pos))
        })?;
        if let Some(card) = card {
            break card;
        }
        if Instant::now() > deadline {
            return Err(io::Error::other("首页未显示测试卡片").into());
        }
    };
    cx.update(|_, cx| cx.remove_global::<Covers>())?;
    super::click(position, cx)?;
    draw_frame(cx).await?;
    main.update_in(cx, |main, window, cx| {
        let Route::Detail { view, .. } = main.history.current() else {
            return Err(io::Error::other(format!("点击 {position:?} 未进入视频页")));
        };
        if view.read(cx).sampled_video() != Some(&id) {
            return Err(io::Error::other(format!("点击 {position:?} 未打开 {id:?}")));
        }
        main.travel(-1, window, cx);
        Ok(())
    })??;
    draw_frame(cx).await?;
    main.update_in(cx, |main, _, _| {
        if main.history.current_visit_id() != visit
            || !main.current_page().is_some_and(|p| p.scroll.offset() == offset)
        {
            return Err(io::Error::other("首页滚动位置未恢复"));
        }
        Ok(())
    })??;
    println!("首页点击 {id:?} 并返回，恢复 {offset:?}");
    Ok(())
}

async fn search(main: &WeakEntity<MainView>, cx: &mut AsyncWindowContext) -> gpui_kit::Result<()> {
    use ui_core::network::{Priority, ReadExecutor};
    use app_core::search::{SearchPage, SearchItem, SearchKind};
    use std::num::NonZeroU64;
    let (send, requests) = async_channel::bounded(1);
    let executor = cx.background_executor().clone();
    let search = main.update_in(cx, |main, window, cx| {
        cx.set_global(ui_search::SearchFixture(Box::new(move |term| {
            let (reply, rx) = async_channel::bounded(1);
            let _ = send.try_send((term.to_owned(), reply));
            executor.spawn_read(Priority::Interactive, async move {
                rx.recv()
                    .await
                    .map_err(|_| app_core::RequestError::Unavailable("测试请求已关闭".into()))
            })
        })));
        main.open_search(window, cx);
        main.current_search()
            .cloned()
            .ok_or_else(|| io::Error::other("未进入搜索页"))
    })??;
    let mut pending = Vec::new();
    for (i, word) in ["alpha", "beta", "gamma"].into_iter().enumerate() {
        cx.update(|window, cx| search.update(cx, |view, cx| view.search_text(word, window, cx)))?;
        let (term, reply) = requests.try_recv()?;
        if term != word {
            return Err(io::Error::other("搜索请求关键词错误").into());
        }
        let item = SearchItem {
            target: app_core::links::LinkTarget::Video(VideoLink {
                id: VideoId::Av(NonZeroU64::MIN.saturating_add(i as u64)),
                part: None,
                start: None,
            }),
            title: term,
            kind: SearchKind::Video(app_core::search::SearchVideo {
                author: None,
                duration: None,
                views: None,
                published: None,
            }),
            cover: None,
            uid: None,
        };
        pending.push((reply, SearchPage { items: vec![item], has_next: false }));
    }
    let latest = || io::Error::other("搜索结果未保留最后的关键词和卡片");
    let (reply, page) = pending.pop().ok_or_else(latest)?;
    reply.try_send(page).map_err(|_| latest())?;
    let valid = |cx: &mut AsyncWindowContext| {
        cx.update(|_, cx| {
            matches!(search.read(cx).completed_search(), Some(("gamma", [item])) if item.title == "gamma")
        })
    };
    let start = Instant::now();
    while !valid(cx)? {
        if start.elapsed() > Duration::from_secs(3) {
            return Err(latest().into());
        }
        draw_frame(cx).await?;
    }
    for (reply, page) in pending.into_iter().rev() {
        let stale = reply.try_send(page);
        draw_frame(cx).await?;
        if stale.is_ok() || !valid(cx)? {
            return Err(latest().into());
        }
    }
    cx.update(|_, cx| cx.remove_global::<ui_search::SearchFixture>())?;
    println!("连续搜索 alpha、beta、gamma，仅保留 gamma");
    Ok(())
}
