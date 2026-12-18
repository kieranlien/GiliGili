use std::{cell::RefCell, num::NonZeroU64, rc::Rc};

use app_core::{
    Application, RequestError,
    accounts::Purpose,
    favorites::Folder,
    links::{CommentAnchor, LinkTarget, VideoId, VideoLink},
    video::VideoTarget,
};
use gpui_kit::{
    AnyElement, App, ClickEvent, Context, Div, Element, IntoElement, RenderOnce, Stateful, WeakEntity,
    Window,
    component::{
        menu::{ContextMenuExt, PopupMenu, PopupMenuItem},
    },
    div,
    prelude::*,
};

use ui_core::{
    accounts::{AccountChanges, VideoIdentity},
    feed::VideoIntent,
};

use crate::ui::{self, feedback::Feedback};

use super::{CoverActivation, VideoCover};

#[derive(Clone, PartialEq)]
pub struct VideoCreator {
    pub id: NonZeroU64,
    pub name: String,
}

impl VideoCreator {
    pub fn known(id: Option<NonZeroU64>, name: &str) -> Option<Self> {
        Some(Self { id: id?, name: name.to_owned() })
    }
}

pub(super) type PlayCard = dyn Fn(&ClickEvent, &mut Window, &mut App);
type CardItems = dyn Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu;

#[derive(IntoElement)]
struct CardMenu {
    card: Stateful<Div>,
    video: VideoCardMenu,
    extra: Box<CardItems>,
}

impl RenderOnce for CardMenu {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self { card, video, extra } = self;
        let link = video.link.to_url().to_string();
        let id = Element::id(&card).unwrap_or_else(|| link.clone().into());
        let favorite = Feedback::for_control((id, link), window, cx);
        *video.favorite.borrow_mut() = Some(favorite.downgrade());
        let badge = favorite.read(cx).active().then(|| {
            let palette = ui::Palette::current(window, cx);
            div().absolute().top_2().left_2().child(ui::badge(
                palette,
                "✓ 已收藏",
                Some(palette.success),
                false,
            ))
        });
        video
            .bind_cover(card.relative().children(badge))
            .context_menu(move |menu, window, cx| extra(video.items(menu, cx), window, cx))
    }
}

#[derive(Clone)]
pub struct VideoCardMenu {
    link: VideoLink,
    anchor: Option<CommentAnchor>,
    play: Option<Rc<PlayCard>>,
    watch_later_item: Option<Rc<dyn Fn() -> PopupMenuItem>>,
    favorite: Rc<RefCell<Option<WeakEntity<Feedback>>>>,
    creator: Option<VideoCreator>,
    cover: Option<VideoCover>,
}

impl VideoCardMenu {
    pub fn new(
        link: VideoLink,
        title: &str,
        image: Option<&str>,
        creator: Option<VideoCreator>,
    ) -> Self {
        let cover = VideoCover::new(&link, title, image, creator.clone());
        Self {
            link,
            anchor: None,
            play: None,
            watch_later_item: None,
            favorite: Rc::default(),
            creator,
            cover,
        }
    }

    pub fn from_link(
        target: &LinkTarget,
        title: &str,
        image: Option<&str>,
        creator: Option<VideoCreator>,
    ) -> Option<Self> {
        let (link, anchor) = match target {
            LinkTarget::Video(link) => (link, None),
            LinkTarget::VideoComment(link, anchor) => (link, Some(*anchor)),
            _ => return None,
        };
        let mut video = Self::new(link.clone(), title, image, creator);
        video.anchor = anchor;
        Some(video)
    }

    pub fn metrics(
        mut self,
        duration: Option<std::time::Duration>,
        views: Option<u64>,
        danmaku: Option<u64>,
    ) -> Self {
        if let Some(cover) = &mut self.cover {
            cover.duration = duration;
            cover.views = views;
            cover.danmaku = danmaku;
        }
        self
    }

    fn quick_look_cover(&self, cx: &mut App) -> Option<VideoCover> {
        let mut cover = self.cover.clone()?;
        cover.anchor = self.anchor;
        cover.play = self.play.clone().map(|play| cx.new(|_| play));
        Some(cover)
    }

    pub fn quick_look(&self, window: &mut Window, cx: &mut App) -> bool {
        let Some(cover) = self.quick_look_cover(cx) else {
            return false;
        };
        window.prevent_default();
        window.dispatch_action(Box::new(CoverActivation::Open(cover)), cx);
        true
    }

    fn bind_cover(&self, card: Stateful<Div>) -> Stateful<Div> {
        let hover = self.clone();
        let video = self.clone();
        card.on_mouse_move(move |event, window, cx| {
            if event.pressed_button.is_none() {
                VideoIntent::aim(&hover.link.id, || hover.cover.as_ref()?.card(), false, window, cx);
            }
        })
        .on_mouse_down(gpui_kit::MouseButton::Left, move |event, window, cx| {
            VideoIntent::aim(&video.link.id, || video.cover.as_ref()?.card(), true, window, cx);
            if let Some(cover) = video.quick_look_cover(cx) {
                window.dispatch_action(Box::new(CoverActivation::Hold(cover, event.position)), cx);
            }
        })
    }

    pub fn quick_look_item(&self, menu: PopupMenu, cx: &mut App) -> PopupMenu {
        match self.quick_look_cover(cx) {
            Some(cover) => menu.menu("视频速览与封面", Box::new(CoverActivation::Open(cover))),
            None => menu,
        }
    }

    pub fn on_play(mut self, play: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.play = Some(Rc::new(play));
        self
    }

    pub fn watch_later_item(mut self, added: bool, item: impl Fn() -> PopupMenuItem + 'static) -> Self {
        if let Some(cover) = &mut self.cover {
            cover.in_watch_later = added;
        }
        self.watch_later_item = Some(Rc::new(item));
        self
    }

    pub fn bind(card: Stateful<Div>, video: Option<Self>) -> AnyElement {
        if video.is_none() {
            return card.into_any_element();
        }
        Self::bind_with_menu(card, video, |menu, _, _| menu)
    }

    pub fn bind_with_menu(
        card: Stateful<Div>,
        video: Option<Self>,
        extra: impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static,
    ) -> AnyElement {
        let Some(video) = video else {
            return card.context_menu(extra).into_any_element();
        };
        CardMenu { card, video, extra: Box::new(extra) }.into_any_element()
    }

    pub fn items(&self, menu: PopupMenu, cx: &mut App) -> PopupMenu {
        let menu = if let Some(play) = &self.play {
            let play = play.clone();
            menu.item(PopupMenuItem::new("播放").on_click(move |event, window, cx| {
                play(event, window, cx);
            }))
        } else {
            menu.menu("播放", Box::new(VideoCardAction::Play(self.link.clone(), self.anchor)))
        };
        let menu = self.quick_look_item(menu, cx);
        let link = self.link.to_url().to_string();
        let revision = AccountChanges::revision(cx, Purpose::Main);
        let menu = if let Some(item) = &self.watch_later_item {
            menu.item(item())
        } else {
            menu.menu(
                "加入稍后再看",
                Box::new(VideoCardAction::Write(
                    VideoCardWrite::WatchLater(self.link.id.clone()),
                    revision,
                    None,
                )),
            )
        };
        menu.menu(
            "收藏",
            Box::new(VideoCardAction::Write(
                VideoCardWrite::Favorite(self.link.id.clone()),
                revision,
                self.favorite.borrow().clone(),
            )),
        )
        .item(crate::ui::feedback::copy_text_item("复制链接", link))
        .menu(
            "本地屏蔽 UP 主",
            Box::new(VideoCardAction::Block(self.link.id.clone(), self.creator.clone())),
        )
    }
}

#[derive(gpui_kit::Action, Clone, PartialEq)]
#[action(no_json)]
pub enum VideoCardAction {
    Play(VideoLink, Option<CommentAnchor>),
    Write(VideoCardWrite, u64, Option<WeakEntity<Feedback>>),
    Block(VideoId, Option<VideoCreator>),
}

#[derive(Clone, PartialEq)]
pub enum VideoCardWrite {
    WatchLater(VideoId),
    Favorite(VideoId),
    AddToFolder(VideoTarget, NonZeroU64),
}

pub enum WriteResult {
    WatchLater,
    Favorited,
    ChooseFolder(VideoTarget, Vec<Folder>),
}

impl VideoCardWrite {
    pub fn submit(
        self,
        api: &Application,
        identity: &VideoIdentity,
        preferred_folder: Option<NonZeroU64>,
    ) -> Result<WriteResult, RequestError> {
        let account = identity.account();
        match self {
            Self::WatchLater(id) => {
                let csrf = account.csrf.ok_or_else(|| {
                    RequestError::SignIn("当前登录缺少 CSRF 凭据，请重新登录。".into())
                })?;
                api.add_watch_later(account.mid, account.cookie, csrf, &id)?;
                Ok(WriteResult::WatchLater)
            }
            Self::Favorite(id) => {
                let target = api
                    .catalog()
                    .detail_for_playback(&id, Some(account.cookie), true)?
                    .target()
                    .ok_or_else(|| RequestError::Unavailable("无法识别要收藏的视频。".into()))?;
                let folders = api.video_actions().video_folders(&target, &account)?;
                match preferred_folder {
                    Some(id) => {
                        let folder = folders.iter().find(|folder| folder.id == id).ok_or_else(|| {
                            RequestError::Unavailable("默认收藏夹已移除，请重新选择。".into())
                        })?;
                        Self::add_to_folder(api, &target, &account, folder)
                    }
                    None => Ok(WriteResult::ChooseFolder(target, folders)),
                }
            }
            Self::AddToFolder(target, id) => {
                let folders = api.video_actions().video_folders(&target, &account)?;
                let folder = folders
                    .iter()
                    .find(|folder| folder.id == id)
                    .ok_or_else(|| RequestError::Unavailable("该收藏夹已移除。".into()))?;
                Self::add_to_folder(api, &target, &account, folder)
            }
        }
    }

    fn add_to_folder(
        api: &Application,
        target: &VideoTarget,
        account: &app_core::video::VideoAccount<'_>,
        folder: &Folder,
    ) -> Result<WriteResult, RequestError> {
        if !folder.contains_video {
            if folder.is_full() {
                return Err(RequestError::Unavailable(format!("收藏夹「{}」已满。", folder.title)));
            }
            api.set_video_folders(target, account, &[folder.id], &[])?;
        }
        Ok(WriteResult::Favorited)
    }
}
