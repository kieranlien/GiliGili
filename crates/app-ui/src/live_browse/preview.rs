use ui_core::network::{Priority, ReadExecutor};
use std::{num::NonZeroU64, rc::Rc, time::Duration};

use app_core::{
    Application,
    live_browse::LiveRoomCard,
    streams::{LiveQuality, LiveStream},
};
use gpui_kit::{
    AnimationExt, AppContext, Context, Div, Entity, EntityId, MouseMoveEvent, Stateful, Task, Window,
    div, prelude::*, px,
};
use media_core::{
    playback::{Mode, Phase, PictureFit, Player},
    source::{Media, Source},
};

use super::{PageState, Scope};
use ui_core::playback::{
    FrameOutput, PreviewStart, SuspendedPlayback, start_muted_preview, update_in_owner_window,
};
use ui_kit::ui::player::frame::{VideoFrame, render_frame};

use crate::{MainView, application, ui};

const PREVIEW_DELAY: Duration = Duration::from_millis(550);

pub(crate) struct LivePreview {
    pub(super) room: NonZeroU64,
    pub(super) frame: Entity<VideoFrame>,
    task: Option<Task<()>>,
    player: Option<Box<dyn Player>>,
    ready: bool,
}

impl LivePreview {
    fn stop_video(&mut self, window: Option<&mut Window>, cx: &mut Context<MainView>) {
        self.task.take();
        self.clear_player(window, cx);
    }

    fn clear_player(&mut self, window: Option<&mut Window>, cx: &mut Context<MainView>) {
        self.player.take();
        self.ready = false;
        self.frame.update(cx, |frame, cx| frame.clear(window, cx));
    }
}

impl MainView {
    pub(super) fn live_card_hover(
        element: Stateful<Div>,
        page: &Rc<PageState>,
        scope: Option<Scope>,
        card: &LiveRoomCard,
        size: [f32; 2],
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let room = card.room;
        let title = card.title.clone();
        let visit = Rc::downgrade(page);
        element
            .on_mouse_move(cx.listener(move |view, event: &MouseMoveEvent, window, cx| {
                if !event.dragging()
                    && view
                        .active_page(&visit)
                        .is_some_and(|page| page.live().borrow().scope() == scope)
                {
                    view.hover_live_room(room, &title, size, window, cx);
                }
            }))
            .on_hover(cx.listener(move |view, &hovered: &bool, window, cx| {
                if !hovered && view.live_preview_matches(room) {
                    view.stop_live_preview(Some(window), cx);
                }
            }))
    }

    fn hover_live_room(
        &mut self,
        room: NonZeroU64,
        title: &str,
        size: [f32; 2],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.live_preview_matches(room) || !window.is_window_active() || self.browse_resize.pressed()
        {
            return;
        }
        self.stop_live_preview(Some(window), cx);
        let frame = cx.new(|_| VideoFrame::default());
        let task = self.live_preview_can_play(window, cx).then(|| {
            let api = application(cx);
            let identity = ui_core::feed::BrowseIdentity::playback(cx);
            let id = frame.entity_id();
            let title = title.to_owned();
            cx.spawn_in(window, async move |view, cx| {
                let executor = cx.background_executor().clone();
                executor.timer(PREVIEW_DELAY).await;
                let eligible = update_in_owner_window(&view, cx, |view, window, cx| {
                    view.live_preview_is(id) && view.live_preview_can_play(window, cx)
                })
                .unwrap_or(false);
                if !eligible {
                    return;
                }
                let source = executor
                    .spawn_read(
                        Priority::Background,
                        async move { preview_source(&api, room, identity) },
                    )
                    .await;
                let Some(source) = source else { return };
                let updates = update_in_owner_window(&view, cx, |view, window, cx| {
                    if !view.live_preview_is(id) || !view.live_preview_can_play(window, cx) {
                        return None;
                    }
                    let (player, updates) = start_muted_preview(
                        source,
                        title,
                        PreviewStart::Play(Mode::Live { audio_only: false }),
                        size,
                        &view.settings.media,
                        window,
                        cx,
                    )
                    .map_err(|error| eprintln!("无法启动直播间 {room} 的悬停预览：{error}"))
                    .ok()?;
                    view.live_preview.as_mut()?.player = Some(player);
                    Some(updates)
                });
                let Ok(Some(mut updates)) = updates else {
                    return;
                };
                while let Some(update) = updates.next().await {
                    if update
                        .status
                        .is_some_and(|status| matches!(status.phase, Phase::Ended | Phase::Failed(_)))
                    {
                        break;
                    }
                    if let Some(frame) = update.frame {
                        let presented = update_in_owner_window(&view, cx, |view, window, cx| {
                            let Some(preview) = view
                                .live_preview
                                .as_mut()
                                .filter(|preview| preview.frame.entity_id() == id)
                            else {
                                return false;
                            };
                            preview
                                .frame
                                .update(cx, |video, cx| video.replace(Some(frame), window, cx));
                            if !preview.ready {
                                preview.ready = true;
                                cx.notify();
                            }
                            true
                        })
                        .unwrap_or(false);
                        if !presented {
                            return;
                        }
                    }
                }
                let _ = update_in_owner_window(&view, cx, |view, window, cx| {
                    if let Some(preview) = view
                        .live_preview
                        .as_mut()
                        .filter(|preview| preview.frame.entity_id() == id)
                    {
                        preview.clear_player(Some(window), cx);
                        cx.notify();
                    }
                });
            })
        });
        self.live_preview = Some(LivePreview { room, frame, task, player: None, ready: false });
        cx.notify();
    }

    fn live_preview_can_play(&self, window: &Window, cx: &Context<Self>) -> bool {
        !cx.reduce_motion()
            && window.is_window_active()
            && window.is_window_hovered()
            && !self.browse_resize.pressed()
            && self.background_playback.is_none()
            && !SuspendedPlayback::has_entry(cx)
    }

    pub(super) fn live_preview_is(&self, id: EntityId) -> bool {
        self.live_preview
            .as_ref()
            .is_some_and(|preview| preview.frame.entity_id() == id)
    }

    fn live_preview_matches(&self, room: NonZeroU64) -> bool {
        self.live_preview.as_ref().is_some_and(|preview| preview.room == room)
    }

    pub(crate) fn stop_live_preview(&mut self, window: Option<&mut Window>, cx: &mut Context<Self>) {
        if let Some(mut preview) = self.live_preview.take() {
            preview.stop_video(window, cx);
            cx.notify();
        }
    }

    pub(crate) fn reduce_live_preview_motion(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(preview) = self.live_preview.as_mut()
            && preview.task.is_some()
        {
            preview.stop_video(Some(window), cx);
        }
    }

    pub(super) fn live_card_cover(
        &self,
        card: &LiveRoomCard,
        cover: ui::reveal::CoverTile,
        size: [f32; 2],
        window: &Window,
        cx: &gpui_kit::App,
    ) -> ui::reveal::CoverTile {
        let preview = self
            .live_preview
            .as_ref()
            .filter(|preview| card.live && preview.room == card.room);
        let snapshot = preview.and_then(|_| hover_snapshot(card));
        let video = preview.filter(|preview| preview.ready).and_then(|preview| {
            let player = preview.player.as_deref()?;
            Some(
                render_frame(
                    player,
                    PictureFit::Stretch,
                    None,
                    &preview.frame,
                    size,
                    FrameOutput::Window(window),
                    cx,
                )
                .0,
            )
        });
        let image = div()
            .relative()
            .w_full()
            .h(px(size[1]))
            .rounded(ui::COVER_RADIUS)
            .overflow_hidden()
            .child(cover.image)
            .children(snapshot.map(|url| div().absolute().inset_0().child(ui::cover_overlay(url))))
            .children(video.map(|frame| {
                div().absolute().inset_0().child(frame).with_animation(
                    "live-preview-fade",
                    ui::motion::animation(ui::motion::HOVER),
                    |layer, progress| layer.opacity(progress),
                )
            }))
            .child(ui::CoverOutline(ui::COVER_RADIUS));
        ui::reveal::CoverTile { image, visual: cover.visual }
    }
}

fn hover_snapshot(card: &LiveRoomCard) -> Option<&str> {
    let cover = card.cover.as_deref()?;
    card.first_frame.as_deref().filter(|&url| url != cover)
}

fn preview_source(
    api: &Application,
    room: NonZeroU64,
    identity: ui_core::feed::BrowseIdentity,
) -> Option<Source> {
    let account = identity
        .playback_account(api)
        .map_err(|_| eprintln!("无法读取直播间 {room} 悬停预览的播放账号"))
        .ok()?;
    let stream = api
        .streams()
        .live_room(room, Some(LiveQuality::Fluent.code()), false, account.cookie.as_ref())
        .map_err(|_| eprintln!("无法解析直播间 {room} 的悬停预览流"))
        .ok()?
        .stream?;
    preview_media(stream).map(Source::Online)
}

fn preview_media(stream: LiveStream) -> Option<Media> {
    if stream.quality >= LiveQuality::Original.code() {
        return None;
    }
    let mut media = stream.into_media(None);
    media.candidates.truncate(1);
    (!media.candidates.is_empty()).then_some(media)
}

#[cfg(test)]
mod tests {
    use media_core::source::MediaCandidate;

    use super::*;

    #[test]
    fn hover_snapshot_only_replaces_a_distinct_main_cover() {
        let mut card = LiveRoomCard {
            room: NonZeroU64::MIN,
            title: String::new(),
            streamer: None,
            area: None,
            cover: Some("cover".into()),
            first_frame: Some("snapshot".into()),
            live: true,
            online: None,
        };
        assert_eq!(hover_snapshot(&card), Some("snapshot"));
        card.cover = card.first_frame.clone();
        assert_eq!(hover_snapshot(&card), None);
        card.cover = None;
        assert_eq!(hover_snapshot(&card), None);
        card.cover = Some("cover".into());
        card.first_frame = None;
        assert_eq!(hover_snapshot(&card), None);
    }

    #[test]
    fn preview_uses_one_candidate_and_does_not_open_an_original_quality_fallback() {
        let stream = |quality: LiveQuality| {
            LiveStream::new(
                quality.code(),
                vec![],
                Media {
                    audio_key: None,
                    volume: None,
                    referer: "https://live.bilibili.com/1".into(),
                    candidates: ["https://primary.example/live", "https://mirror.example/live"]
                        .map(|url| MediaCandidate { url: url.into(), audio: None })
                        .into(),
                },
            )
        };
        let media = preview_media(stream(LiveQuality::Fluent)).unwrap();
        assert_eq!(media.candidates.len(), 1);
        assert_eq!(media.candidates[0].url, "https://primary.example/live");
        assert!(preview_media(stream(LiveQuality::Original)).is_none());
    }
}
