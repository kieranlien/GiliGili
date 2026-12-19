mod preview;
mod render;
mod scrub;

use ui_core::network::{Priority, ReadExecutor};
use preview::Stage;
use scrub::Scrub;

use std::{rc::Rc, time::Duration};

use app_core::{
    VideoDetail,
    pgc::{Season, SeasonLink, SeasonKind, FollowStatus},
    pgc_browse::FollowChange,
    streams::{PreviewTarget, PreviewProgress},
    accounts::Purpose,
    links::{Bvid, CommentAnchor, SpaceLink, VideoLink},
    original_image_url,
};
use gpui_kit::{
    App, ClipboardItem, Context, Entity, KeyDownEvent, MouseButton, Pixels, Point, Task, Window,
    prelude::*,
};
use ui_core::{
    accounts::{AccountChanges, VideoIdentity},
    actions::OpenSpace,
    feed::WatchLater,
    playback::PreviewStart,
    snapshot::{Read, publish_follow_change},
};

use super::{
    lightbox::Load, Lightbox, Save, CloseGallery, Gallery, VideoCardAction, VideoCreator,
    video_card::PlayCard,
};
use crate::ui::feedback::Feedback;

fn artwork_size(window: &Window) -> [f32; 2] {
    let viewport = window.viewport_size();
    let width = (f32::from(viewport.width) - 32.).clamp(3., 680.) - 2.;
    let height = (width / crate::ui::player::ASPECT_RATIO).min(f32::from(viewport.height) * 0.58);
    [width, height]
}

const HOLD: Duration = Duration::from_millis(500);
const HOLD_SLOP: f64 = 6.;

#[derive(Clone, PartialEq)]
enum CoverTarget {
    Video(VideoLink),
    Season(SeasonLink, PreviewProgress),
}

enum Detail {
    Video(Box<VideoDetail>),
    Season {
        season: Box<Season>,
        preview: Option<(String, PreviewTarget)>,
    },
}

#[derive(Clone, PartialEq)]
pub struct VideoCover {
    target: CoverTarget,
    pub(super) anchor: Option<CommentAnchor>,
    pub(super) play: Option<Entity<Rc<PlayCard>>>,
    title: String,
    url: String,
    creator: Option<VideoCreator>,
    pub(super) duration: Option<Duration>,
    pub(super) views: Option<u64>,
    pub(super) danmaku: Option<u64>,
    pub(super) in_watch_later: bool,
}

impl VideoCover {
    pub(super) fn card(&self) -> Option<app_core::VideoCard> {
        let CoverTarget::Video(link) = &self.target else {
            return None;
        };
        let mut card = ui_core::content_links::video_card_preview(
            link,
            &self.title,
            self.creator.as_ref().map_or("", |creator| &creator.name),
            self.creator.as_ref().map(|creator| creator.id),
            Some(&self.url),
        )?;
        card.duration = self.duration;
        card.views = self.views;
        Some(card)
    }

    pub(super) fn new(
        link: &VideoLink,
        title: &str,
        cover: Option<&str>,
        creator: Option<VideoCreator>,
    ) -> Option<Self> {
        Some(Self {
            target: CoverTarget::Video(link.clone()),
            anchor: None,
            play: None,
            title: title.to_owned(),
            url: original_image_url(cover?)?.to_string(),
            creator,
            duration: None,
            views: None,
            danmaku: None,
            in_watch_later: false,
        })
    }

    pub fn season(
        link: SeasonLink,
        progress: PreviewProgress,
        title: &str,
        cover: Option<&str>,
        play: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
        cx: &mut App,
    ) -> Option<Self> {
        Some(Self {
            target: CoverTarget::Season(link, progress),
            anchor: None,
            play: Some(cx.new(|_| Rc::new(play) as Rc<PlayCard>)),
            title: title.to_owned(),
            url: original_image_url(cover?)?.to_string(),
            creator: None,
            duration: None,
            views: None,
            danmaku: None,
            in_watch_later: false,
        })
    }

    fn video(&self) -> Option<&VideoLink> {
        match &self.target {
            CoverTarget::Video(link) => Some(link),
            CoverTarget::Season(..) => None,
        }
    }

    fn bvid(&self) -> Option<Bvid> {
        Some(self.video()?.id.bvid()?.into_owned())
    }
}

#[derive(gpui_kit::Action, Clone, PartialEq)]
#[action(no_json)]
pub enum CoverActivation {
    Open(VideoCover),
    Hold(VideoCover, Point<Pixels>),
}

pub struct CoverPress {
    origin: Point<Pixels>,
    _task: Task<()>,
}

impl CoverPress {
    pub fn start<T: 'static>(
        cover: VideoCover,
        origin: Point<Pixels>,
        window: &Window,
        cx: &mut Context<T>,
        complete: impl FnOnce(&mut T, Option<VideoCover>, &mut Window, &mut Context<T>) + 'static,
    ) -> Self {
        let task = cx.spawn_in(window, async move |view, cx| {
            cx.background_executor().timer(HOLD).await;
            let _ = view.update_in(cx, |view, window, cx| {
                let confirmed = window.is_window_active()
                    && (window.mouse_position() - origin).magnitude() <= HOLD_SLOP;
                complete(view, confirmed.then_some(cover), window, cx);
            });
        });
        Self { origin, _task: task }
    }

    pub fn should_cancel(&self, event: &gpui_kit::MouseMoveEvent) -> bool {
        event.pressed_button != Some(MouseButton::Left)
            || (event.position - self.origin).magnitude() > HOLD_SLOP
    }
}

pub(super) struct Panel {
    cover: VideoCover,
    detail: Read<Detail>,
    image: Load,
    scrub: Scrub,
    stage: Stage,
    fraction: Option<f32>,
    later_revision: u64,
    later_error: Option<String>,
    follow: Read<FollowStatus>,
    following: bool,
    copied: Option<(CopyKind, Entity<Feedback>)>,
    copying: Option<Task<()>>,
    copy_failed: bool,
}

impl Panel {
    fn later_status(&self, cx: &App) -> (bool, bool) {
        let Some(link) = self.cover.video() else {
            return (false, false);
        };
        let (added, pending) = WatchLater::status(&link.id, cx);
        let from_library = self.cover.in_watch_later
            && self.later_revision == AccountChanges::revision(cx, Purpose::Main);
        (added || from_library, pending)
    }

    pub(super) fn new(cover: VideoCover, window: &Window, cx: &mut Context<Gallery>) -> Self {
        cx.observe_global::<WatchLater>(|_, cx| cx.notify()).detach();
        let image = Self::fetch_image(&cover.url, cx);
        let mut panel = Self {
            image,
            scrub: Scrub::Idle,
            stage: Stage::Cover,
            fraction: None,
            cover,
            detail: Read::Idle,
            later_revision: AccountChanges::revision(cx, Purpose::Main),
            later_error: None,
            follow: Read::Idle,
            following: false,
            copied: None,
            copying: None,
            copy_failed: false,
        };
        panel.fetch_detail(window, cx);
        panel
    }

    fn fetch_image(url: &str, cx: &mut Context<Gallery>) -> Load {
        Load::start(url.to_owned(), cx, |view, load| view.panel.image = load)
    }

    pub(super) fn release(&mut self, cx: &mut Context<Gallery>) {
        self.detail = Read::Idle;
        self.stop_preview(cx);
        std::mem::take(&mut self.scrub).release(cx);
        if let Some(photo) = self.image.photo() {
            let image = photo.pixels.clone();
            cx.defer(move |cx| cx.drop_image(image, None));
        }
    }

    fn fetch_detail(&mut self, window: &Window, cx: &mut Context<Gallery>) {
        let api = ui_core::services::application(cx);
        let target = self.cover.target.clone();
        let identity = ui_core::feed::BrowseIdentity::playback(cx);
        let task = cx.spawn_in(window, async move |gallery, cx| {
            let result = cx
                .background_executor()
                .spawn_read(Priority::Interactive, async move {
                    match target {
                        CoverTarget::Season(link, progress) => {
                            let account = identity.playback_account(&api)?;
                            api.seasons().season(link, account.cookie.as_ref()).map(|season| {
                                let preview = season.preview_target(progress);
                                Detail::Season { season: Box::new(season), preview }
                            })
                        }
                        CoverTarget::Video(link) => identity.detail(&api, &link.id).and_then(|detail| {
                            if detail.matches_id(&link.id) {
                                Ok(Detail::Video(Box::new(detail)))
                            } else {
                                Err(app_core::RequestError::InvalidResponse("视频信息不匹配。".into()))
                            }
                        }),
                    }
                })
                .await;
            let _ = gallery.update_in(cx, |gallery, window, cx| {
                gallery.panel.detail = result.into();
                if matches!(gallery.panel.detail, Read::Ready(Detail::Season { .. })) {
                    gallery.panel.fetch_follow(cx);
                }
                if matches!(gallery.panel.stage, Stage::Waiting) {
                    gallery.panel.prepare_preview(
                        PreviewStart::Play(media_core::playback::Mode::Video),
                        window,
                        cx,
                    );
                } else if gallery.inspection.is_none() && matches!(gallery.panel.stage, Stage::Cover) {
                    gallery.panel.seek(cx);
                    if window.is_window_active() {
                        gallery.panel.prepare_preview(PreviewStart::PreloadVideo, window, cx);
                    }
                }
                cx.notify();
            });
        });
        self.detail = Read::Loading { _task: task };
    }

    fn fetch_follow(&mut self, cx: &mut Context<Gallery>) {
        let Read::Ready(Detail::Season { season, .. }) = &self.detail else {
            return;
        };
        let id = season.id;
        let api = ui_core::services::application(cx);
        let revision = AccountChanges::revision(cx, Purpose::Main);
        let task = cx.spawn(async move |gallery, cx| {
            let result = cx
                .background_executor()
                .spawn_read(Priority::Interactive, async move {
                    let Some(identity) = VideoIdentity::selected(&api)? else {
                        return Ok(FollowStatus::Unfollowed);
                    };
                    api.seasons().season_follow(id, &identity.account())
                })
                .await;
            let _ = gallery.update(cx, |gallery, cx| {
                if revision == AccountChanges::revision(cx, Purpose::Main) {
                    gallery.panel.follow = result.into();
                } else {
                    gallery.panel.fetch_follow(cx);
                }
                cx.notify();
            });
        });
        self.follow = Read::Loading { _task: task };
    }

    fn detail(&self) -> Option<&VideoDetail> {
        match &self.detail {
            Read::Ready(Detail::Video(detail)) => Some(detail),
            _ => None,
        }
    }

    fn description(&self) -> Option<&str> {
        match &self.detail {
            Read::Ready(Detail::Season { season, .. }) => Some(&season.description),
            _ => self.detail().map(|d| d.description.as_str()),
        }
    }

    fn preview_target(&self) -> Option<PreviewTarget> {
        if let Read::Ready(Detail::Season { preview, .. }) = &self.detail {
            return preview.as_ref().map(|(_, target)| target.clone());
        }
        let detail = self.detail()?;
        let part = detail.part(self.cover.video()?.part).ok()?;
        Some(PreviewTarget::Video(detail.bvid.clone(), part.cid))
    }

    fn duration(&self) -> Option<Duration> {
        self.detail()
            .and_then(|detail| detail.part(self.cover.video()?.part).ok()?.duration)
            .or(self.cover.duration)
    }
}

#[derive(Clone, Copy, PartialEq, Default)]
enum CopyKind {
    #[default]
    Link,
    Image,
    Bvid,
    Title,
    TitleAndLink,
    Markdown,
    CoverUrl,
}

impl gpui_kit::Global for CopyKind {}

impl CopyKind {
    const ALL: [Self; 7] = [
        Self::Link,
        Self::Image,
        Self::Bvid,
        Self::Title,
        Self::TitleAndLink,
        Self::Markdown,
        Self::CoverUrl,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Link => "复制链接",
            Self::Image => "复制封面图片",
            Self::Bvid => "复制 BV 号",
            Self::Title => "复制标题",
            Self::TitleAndLink => "标题与链接",
            Self::Markdown => "Markdown",
            Self::CoverUrl => "复制封面链接",
        }
    }

    fn text(self, cover: &VideoCover) -> Option<String> {
        let title = &cover.title;
        let url = || match &cover.target {
            CoverTarget::Video(link) => link.to_url().to_string(),
            CoverTarget::Season(link, _) => link.address(),
        };
        Some(match self {
            Self::Link => url(),
            Self::Image => return None,
            Self::Bvid => cover.bvid()?.to_string(),
            Self::Title => title.clone(),
            Self::TitleAndLink => format!("{title}\n{}", url()),
            Self::Markdown => {
                let escaped = title
                    .replace('\\', "\\\\")
                    .replace('[', "\\[")
                    .replace(']', "\\]")
                    .replace(['\r', '\n'], " ");
                format!("[{escaped}]({})", url())
            }
            Self::CoverUrl => cover.url.clone(),
        })
    }

    fn preferred(cx: &App, cover: &VideoCover) -> Self {
        match cx.try_global::<Self>().copied().unwrap_or_default() {
            Self::Bvid if cover.video().is_none() => Self::Link,
            preferred => preferred,
        }
    }
}

impl Gallery {
    fn copy(&mut self, kind: CopyKind, cx: &mut Context<Self>) {
        self.panel.copy_failed = false;
        self.panel.copying.take();
        self.panel.copied.take();
        if kind == CopyKind::Image {
            let Some(photo) = self.panel.image.photo().cloned() else {
                return;
            };
            self.panel.copying = Some(cx.spawn(async move |gallery, cx| {
                let image = cx
                    .background_executor()
                    .spawn(async move { photo.clipboard_image() })
                    .await;
                let _ = gallery.update(cx, |gallery, cx| {
                    gallery.panel.copying.take();
                    if let Some(image) = image {
                        cx.write_to_clipboard(ClipboardItem::new_image(&image));
                        gallery.panel.copied = Some((kind, Feedback::pulse(cx)));
                    } else {
                        gallery.panel.copy_failed = true;
                    }
                    cx.notify();
                });
            }));
        } else if let Some(text) = kind.text(&self.panel.cover) {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            self.panel.copied = Some((kind, Feedback::pulse(cx)));
        }
        cx.notify();
    }

    fn inspect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(photo) = self.panel.image.photo().cloned() else {
            return;
        };
        self.panel.stop_preview(cx);
        self.panel.fraction = None;
        self.inspection =
            Some(cx.new(|cx| Lightbox::inspect(self.panel.cover.url.clone(), photo, window, cx)));
        cx.notify();
    }

    fn save_cover(&mut self, prompt: bool, window: &Window, cx: &mut Context<Self>) {
        let Some(photo) = self.panel.image.photo() else {
            return;
        };
        let image = photo.original.clone();
        let stem = self
            .panel
            .cover
            .bvid()
            .map_or_else(|| "bilibili".to_string(), |id| id.to_string());
        let name = format!("{stem}-cover.{}", image.format().extension());
        self.save(Save::Cover { name, image, prompt }, window, cx);
    }

    fn play(&self, window: &mut Window, cx: &mut Context<Self>) {
        let cover = &self.panel.cover;
        window.dispatch_action(Box::new(CloseGallery), cx);
        if let Some(play) = &cover.play {
            let play = play.read(cx).clone();
            window.defer(cx, move |window, cx| play(&Default::default(), window, cx));
        } else if let Some(link) = cover.video() {
            window.dispatch_action(Box::new(VideoCardAction::Play(link.clone(), cover.anchor)), cx);
        }
    }

    fn follow_season(&mut self, cx: &mut Context<Self>) {
        let Read::Ready(Detail::Season { season, .. }) = &self.panel.detail else {
            return;
        };
        if self.panel.following {
            return;
        }
        if !matches!(self.panel.follow, Read::Ready(FollowStatus::Unfollowed)) {
            self.panel.fetch_follow(cx);
            cx.notify();
            return;
        }
        let api = ui_core::services::application(cx);
        let identity = match VideoIdentity::required(&api) {
            Ok(identity) => identity,
            Err(error) => {
                self.panel.follow = Read::Failed(error);
                cx.notify();
                return;
            }
        };
        let revision = AccountChanges::revision(cx, Purpose::Main);
        let id = season.id;
        let snapshot = api.snapshots().revision();
        let change = FollowChange::for_season(identity.mid(), season, FollowStatus::Watching);
        self.panel.following = true;
        cx.notify();
        cx.spawn(async move |gallery, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    api.seasons().set_season_follow(
                        id,
                        FollowStatus::Unfollowed,
                        FollowStatus::Watching,
                        &identity.account(),
                    )
                })
                .await;
            if result.is_ok() {
                cx.update(|cx| publish_follow_change(cx, change, snapshot));
            }
            let _ = gallery.update(cx, |gallery, cx| {
                gallery.panel.following = false;
                if revision == AccountChanges::revision(cx, Purpose::Main) {
                    gallery.panel.follow = result.map(|_| FollowStatus::Watching).into();
                } else {
                    gallery.panel.fetch_follow(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn toggle_later(&mut self, cx: &mut Context<Self>) {
        let Some(link) = self.panel.cover.video() else {
            return;
        };
        let revision = AccountChanges::revision(cx, Purpose::Main);
        let (added, pending) = self.panel.later_status(cx);
        if pending {
            return;
        }
        let api = ui_core::services::application(cx);
        let identity = match VideoIdentity::required(&api) {
            Ok(identity) => identity,
            Err(error) => {
                self.panel.later_error = Some(error.to_string());
                cx.notify();
                return;
            }
        };
        let id = link.id.clone();
        let aid = self.panel.detail().and_then(VideoDetail::aid);
        let add = !added;
        if !WatchLater::begin(&id, cx) {
            return;
        }
        self.panel.later_error = None;
        cx.spawn(async move |view, cx| {
            let video = id.clone();
            let result = cx
                .background_executor()
                .spawn(async move { api.set_watch_later(&video, aid, &identity.account(), add) })
                .await;
            cx.update(|cx| WatchLater::finish(&id, revision, add, result.is_ok(), cx));
            let _ = view.update(cx, |view, cx| {
                if revision == AccountChanges::revision(cx, Purpose::Main) {
                    match result {
                        Ok(()) => view.panel.cover.in_watch_later = false,
                        Err(error) => view.panel.later_error = Some(error.to_string()),
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn capture_navigation(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = &event.keystroke;
        if key.modifiers.modified()
            || !matches!(key.key.as_str(), "space" | "escape")
            || self.nested_control(window)
        {
            return;
        }
        window.prevent_default();
        cx.stop_propagation();
        if event.is_held {
            return;
        }
        if key.key == "space" {
            self.toggle_preview(window, cx);
        } else if self.panel.stage.showing_video() {
            self.stop_preview(window, cx);
        } else {
            window.dispatch_action(Box::new(CloseGallery), cx);
        }
    }

    fn nested_control(&self, window: &Window) -> bool {
        window.context_stack().iter().any(|context| {
            context.contains("PopupMenu")
                || context.contains("PopoverContent")
                || context.contains("Input")
        })
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = &event.keystroke;
        let modifiers = key.modifiers;
        if modifiers.platform
            || modifiers.control
            || modifiers.alt
            || (key.key == "enter" && !self.focus.is_focused(window))
            || self.nested_control(window)
        {
            return;
        }
        cx.stop_propagation();
        if !modifiers.shift
            && self.focus.is_focused(window)
            && matches!(key.key.as_str(), "left" | "right" | "up" | "down")
            && let Stage::Video(preview) = &self.panel.stage
        {
            window.prevent_default();
            preview.update(cx, |preview, cx| preview.playback_key(&key.key, window, cx));
            return;
        }
        if event.is_held {
            return;
        }
        match (key.key.as_str(), modifiers.shift) {
            ("enter", false) => self.play(window, cx),
            ("w", false) => self.toggle_later(cx),
            ("b", false) => self.copy(CopyKind::Bvid, cx),
            ("c", false) => self.copy(CopyKind::preferred(cx, &self.panel.cover), cx),
            ("c", true) => self.copy(CopyKind::Image, cx),
            ("s", prompt) => self.save_cover(prompt, window, cx),
            ("z", false) => self.inspect(window, cx),
            ("m", false) => {
                if let Stage::Video(preview) = &self.panel.stage {
                    preview.update(cx, |preview, cx| preview.playback_key(&key.key, window, cx));
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_uses_the_original_cover_and_preserves_video_coordinates() {
        let link = VideoLink::parse("https://www.bilibili.com/video/BV1B7411m7LV?p=2&t=12.25").unwrap();
        let cover =
            VideoCover::new(&link, "标题", Some("//i0.hdslb.com/test.jpg@160w.webp"), None).unwrap();
        let url = link.to_url().to_string();
        assert_eq!(CopyKind::Link.text(&cover), Some(url.clone()));
        assert_eq!(CopyKind::TitleAndLink.text(&cover), Some(format!("标题\n{url}")));
        assert_eq!(
            CopyKind::CoverUrl.text(&cover).as_deref(),
            Some("https://i0.hdslb.com/test.jpg")
        );
        assert_eq!(CopyKind::Bvid.text(&cover).as_deref(), Some("BV1B7411m7LV"));
        assert_eq!(CopyKind::Image.text(&cover), None);
    }

    #[test]
    fn markdown_escapes_brackets_and_handles_av_links() {
        let link = VideoLink::parse("av64831882").unwrap();
        let cover =
            VideoCover::new(&link, "[PV] A\\B", Some("https://i0.hdslb.com/test.png"), None).unwrap();
        assert_eq!(
            CopyKind::Markdown.text(&cover),
            Some(format!(r"[\[PV\] A\\B]({})", link.to_url()))
        );
        assert_eq!(
            CopyKind::Bvid.text(&cover),
            Some(Bvid::from_aid(64831882.try_into().unwrap()).unwrap().to_string())
        );
    }
}
