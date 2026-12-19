use std::{
    cell::{OnceCell, RefCell},
    num::NonZeroU64,
    rc::Rc,
};

use app_core::{
    Application, RequestError,
    accounts::Purpose,
    favorites::Folder,
    links::{CommentAnchor, LinkTarget, SpaceLink, VideoId, VideoLink},
    video::{VideoAccount, VideoTarget},
};
use gpui_kit::{
    Anchor, AnyElement, App, ClickEvent, Context, Div, Element, FocusHandle, IntoElement, RenderOnce,
    Stateful, WeakEntity, Window,
    assets::IconName,
    component::{
        Disableable,
        button::Button,
        menu::{ContextMenuExt, DropdownMenu, PopupMenu, PopupMenuItem},
    },
    div,
    prelude::*,
    px,
};

use ui_core::{
    accounts::{AccountChanges, VideoIdentity},
    feed::{VideoIntent, WatchLater},
    network::{Priority, ReadExecutor, ReadTask},
};

use crate::ui::{self, feedback::Feedback, page::RowActions};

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

#[derive(Clone)]
pub struct CardRemoval {
    label: &'static str,
    disabled: bool,
    click: Rc<PlayCard>,
}

impl CardRemoval {
    pub fn new(
        label: &'static str,
        disabled: bool,
        click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        Self { label, disabled, click: Rc::new(click) }
    }

    pub fn button(&self) -> Button {
        let click = self.click.clone();
        RowActions::icon_button("card-remove", IconName::Trash, self.label)
            .disabled(self.disabled)
            .on_click(move |event, window, cx| {
                cx.stop_propagation();
                click(event, window, cx);
            })
    }

    pub fn item(&self) -> PopupMenuItem {
        let click = self.click.clone();
        PopupMenuItem::new(self.label)
            .danger()
            .disabled(self.disabled)
            .on_click(move |event, window, cx| click(event, window, cx))
    }
}

#[derive(Clone)]
pub struct CardMenu {
    video: Option<Rc<VideoCardMenu>>,
    extra: Rc<CardItems>,
}

impl CardMenu {
    pub fn new(
        video: Option<VideoCardMenu>,
        extra: impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static,
    ) -> Self {
        Self { video: video.map(Rc::new), extra: Rc::new(extra) }
    }

    pub fn live(room: NonZeroU64) -> Self {
        Self::new(None, move |menu, _, _| {
            let link = format!("https://live.bilibili.com/{room}");
            let mut menu = menu;
            if let Ok(url) = url::Url::parse(&link) {
                menu = menu.menu("进入直播间", Box::new(ui_core::actions::OpenContentLink(url)));
            }
            menu.separator()
                .item(ui::feedback::copy_text_item("复制直播间链接", link))
                .item(ui::feedback::copy_text_item("复制房间号", room.to_string()))
        })
    }

    pub fn managed(
        video: Option<VideoCardMenu>,
        target: Option<&LinkTarget>,
        remove: Option<CardRemoval>,
    ) -> Option<Self> {
        let link = match target {
            Some(LinkTarget::Page(url) | LinkTarget::Short(url)) => Some(url.to_string()),
            _ => None,
        };
        let content = link.is_some() || video.is_some();
        if !content && remove.is_none() {
            return None;
        }
        Some(Self::new(video, move |mut menu, _, _| {
            if let Some(link) = &link {
                menu = menu.item(ui::feedback::copy_text_item("复制链接", link.clone()));
            }
            if let Some(remove) = &remove {
                if content {
                    menu = menu.separator();
                }
                menu = menu.item(remove.item());
            }
            menu
        }))
    }

    fn items(&self, menu: PopupMenu, window: &mut Window, cx: &mut Context<PopupMenu>) -> PopupMenu {
        let menu = match &self.video {
            Some(video) => video.items(menu, window, cx),
            None => menu,
        };
        (self.extra)(menu, window, cx)
    }

    pub fn trigger(&self, button: Button) -> Stateful<Div> {
        let menu = self.clone();
        div()
            .id("card-menu-trigger")
            .flex_none()
            .opacity(0.72)
            .hover(|trigger| trigger.opacity(1.))
            .in_focus(|trigger| trigger.opacity(1.))
            .on_mouse_down(gpui_kit::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(|_, _, cx| cx.stop_propagation())
            .child(button.dropdown_menu_with_anchor(Anchor::TopCenter, move |popup, window, cx| {
                menu.items(popup, window, cx)
            }))
    }

    pub fn more(&self) -> Stateful<Div> {
        self.trigger(ui::page::more_button("card-more").size(ui::rem(20.)).p_0())
    }

    pub fn attach(self, card: Stateful<Div>) -> AnyElement {
        let more = self.more().absolute().bottom_0().right_0();
        self.bind(card.relative().child(more))
    }

    pub fn bind(self, card: Stateful<Div>) -> AnyElement {
        BoundCard { card, menu: self }.into_any_element()
    }
}

#[derive(IntoElement)]
struct BoundCard {
    card: Stateful<Div>,
    menu: CardMenu,
}

impl RenderOnce for BoundCard {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self { card, menu } = self;
        let card = if let Some(video) = &menu.video {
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
            video.bind_cover(card.relative().children(badge))
        } else {
            card
        };
        card.context_menu(move |popup, window, cx| menu.items(popup, window, cx))
            .occlude(true)
    }
}

#[derive(Clone)]
pub struct VideoCardMenu {
    link: VideoLink,
    anchor: Option<CommentAnchor>,
    play: Option<Rc<PlayCard>>,
    aid: Option<NonZeroU64>,
    in_watch_later: bool,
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
            aid: None,
            in_watch_later: false,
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

    fn bind_cover(self: &Rc<Self>, card: Stateful<Div>) -> Stateful<Div> {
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

    fn quick_look_item(&self, menu: PopupMenu, cx: &mut App) -> PopupMenu {
        match self.quick_look_cover(cx) {
            Some(cover) => menu.menu("视频速览与封面", Box::new(CoverActivation::Open(cover))),
            None => menu,
        }
    }

    pub fn on_play(mut self, play: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.play = Some(Rc::new(play));
        self
    }

    pub fn with_watch_later(mut self, aid: Option<NonZeroU64>, cx: &App) -> (Self, LaterAction) {
        self.aid = aid;
        let later = self.later(cx);
        (self, later)
    }

    pub fn later(&self, cx: &App) -> LaterAction {
        LaterAction::new(&self.link.id, self.aid, cx)
    }

    pub fn in_watch_later(mut self) -> Self {
        self.in_watch_later = true;
        if let Some(cover) = &mut self.cover {
            cover.in_watch_later = true;
        }
        self
    }

    fn folder_menu(
        &self,
    ) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + use<> {
        let id = self.link.id.clone();
        let feedback = self.favorite.clone();
        move |menu, _, cx| {
            let id = id.clone();
            favorite_menu(menu, cx, feedback.borrow().clone(), move |cx| {
                let api = ui_core::services::application(cx);
                let id = id.clone();
                cx.background_executor().spawn_read(Priority::Interactive, async move {
                    let identity = VideoIdentity::required(&api)?;
                    favorite_folders(&api, &id, &identity.account())
                })
            })
        }
    }

    pub fn favorite_button(
        &self,
        quick_folder: Option<NonZeroU64>,
        disabled: bool,
        cx: &App,
    ) -> AnyElement {
        let button = RowActions::icon_button("card-favorite", IconName::Bookmark, "收藏");
        if disabled {
            return button.disabled(true).into_any_element();
        }
        let Some(folder) = quick_folder else {
            return button
                .dropdown_menu_with_anchor(Anchor::TopCenter, self.folder_menu())
                .into_any_element();
        };
        let revision = AccountChanges::revision(cx, Purpose::Main);
        let id = self.link.id.clone();
        let feedback = self.favorite.clone();
        button
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                window.dispatch_action(
                    Box::new(VideoCardAction::Write(
                        VideoCardWrite::QuickFavorite(id.clone(), folder),
                        revision,
                        feedback.borrow().clone(),
                    )),
                    cx,
                );
            })
            .into_any_element()
    }

    pub fn menu(self) -> CardMenu {
        CardMenu::new(Some(self), |menu, _, _| menu)
    }

    pub fn attach(self, card: Stateful<Div>, scale: f32, cx: &App) -> AnyElement {
        let later = self.later(cx).overlay(scale);
        self.menu()
            .attach(card.group(CardOverlay::GROUP).relative().child(later))
    }

    fn items(&self, menu: PopupMenu, window: &mut Window, cx: &mut Context<PopupMenu>) -> PopupMenu {
        let menu = if let Some(play) = &self.play {
            let play = play.clone();
            menu.item(PopupMenuItem::new("播放").on_click(move |event, window, cx| {
                play(event, window, cx);
            }))
        } else {
            menu.menu("播放", Box::new(VideoCardAction::Play(self.link.clone(), self.anchor)))
        };
        let mut menu = self.quick_look_item(menu, cx).separator();
        if !self.in_watch_later {
            menu = menu.item(self.later(cx).item());
        }
        menu = menu.submenu("收藏", window, cx, self.folder_menu()).separator();
        if let Some(creator) = &self.creator {
            menu = menu.menu(
                "打开 UP 主主页",
                Box::new(ui_core::actions::OpenSpace(SpaceLink::home(creator.id))),
            );
        }
        menu = menu.item(ui::feedback::copy_text_item("复制链接", self.link.to_url().to_string()));
        if let Some(bvid) = self.link.id.bvid() {
            menu = menu.item(ui::feedback::copy_text_item("复制 BV 号", bvid.to_string()));
        }
        menu.separator().menu(
            "本地屏蔽 UP 主",
            Box::new(VideoCardAction::Block(self.link.id.clone(), self.creator.clone())),
        )
    }
}

type FavoriteFolders = Result<(VideoTarget, Vec<Folder>), RequestError>;

fn favorite_folders(api: &Application, id: &VideoId, account: &VideoAccount<'_>) -> FavoriteFolders {
    let target = api
        .catalog()
        .detail_for_playback(id, Some(account.cookie), true)?
        .target()
        .ok_or_else(|| RequestError::Unavailable("无法识别要收藏的视频。".into()))?;
    let folders = api.video_actions().video_folders(&target, account)?;
    Ok((target, folders))
}

fn favorite_menu(
    menu: PopupMenu,
    cx: &Context<PopupMenu>,
    feedback: Option<WeakEntity<Feedback>>,
    load: impl Fn(&App) -> ReadTask<FavoriteFolders> + 'static,
) -> PopupMenu {
    let submenu = cx.weak_entity();
    let task = OnceCell::new();
    let loading = "正在加载收藏夹…";
    let item = PopupMenuItem::element(move |window, cx| {
        task.get_or_init(|| {
            let revision = AccountChanges::revision(cx, Purpose::Main);
            let submenu = submenu.clone();
            let feedback = feedback.clone();
            let folders = load(cx);
            window.spawn(cx, async move |cx| {
                let result = folders.await;
                let _ = submenu.update_in(cx, |menu, window, cx| {
                    menu.rebuild(window, cx, |menu, _, cx| {
                        if AccountChanges::revision(cx, Purpose::Main) != revision {
                            return menu.label("账号已切换，请重新打开菜单");
                        }
                        favorite_items(menu, result, revision, feedback)
                    });
                });
            })
        });
        div().child(loading)
    })
    .accessibility_label(loading)
    .disabled(true);
    menu.min_w(px(180.)).max_w(px(320.)).item(item)
}

fn favorite_items(
    menu: PopupMenu,
    result: FavoriteFolders,
    revision: u64,
    feedback: Option<WeakEntity<Feedback>>,
) -> PopupMenu {
    let (target, folders) = match result {
        Ok((_, folders)) if folders.is_empty() => return menu.label("当前账号没有收藏夹"),
        Ok(data) => data,
        Err(error) if error.needs_sign_in() => {
            return menu.menu("登录主账号", Box::new(VideoCardAction::Login));
        }
        Err(error) => {
            eprintln!("加载视频收藏夹失败：{}", error.diagnostic());
            return menu.label("加载失败，请重新打开菜单");
        }
    };
    folders.into_iter().fold(menu, |menu, folder| {
        let full = folder.is_full();
        let label = if full && !folder.contains_video {
            format!("{} · 已满", folder.title)
        } else {
            folder.title
        };
        let action = VideoCardAction::Write(
            VideoCardWrite::AddToFolder(target.clone(), folder.id),
            revision,
            feedback.clone(),
        );
        menu.menu_with_check_and_disabled(
            label,
            folder.contains_video,
            Box::new(action),
            full || folder.contains_video,
        )
    })
}

#[derive(gpui_kit::Action, Clone, PartialEq)]
#[action(no_json)]
pub enum VideoCardAction {
    Play(VideoLink, Option<CommentAnchor>),
    Login,
    Write(VideoCardWrite, u64, Option<WeakEntity<Feedback>>),
    Block(VideoId, Option<VideoCreator>),
}

impl VideoCardAction {
    pub fn watch_later(id: VideoId, aid: Option<NonZeroU64>, add: bool, cx: &App) -> Self {
        Self::Write(
            VideoCardWrite::WatchLater { id, aid, add },
            AccountChanges::revision(cx, Purpose::Main),
            None,
        )
    }
}

#[derive(Clone, PartialEq)]
pub enum VideoCardWrite {
    WatchLater { id: VideoId, aid: Option<NonZeroU64>, add: bool },
    QuickFavorite(VideoId, NonZeroU64),
    AddToFolder(VideoTarget, NonZeroU64),
}

pub enum WriteResult {
    WatchLater(bool),
    Favorited,
}

impl VideoCardWrite {
    pub fn submit(
        self,
        api: &Application,
        identity: &VideoIdentity,
    ) -> Result<WriteResult, RequestError> {
        let account = identity.account();
        match self {
            Self::WatchLater { id, aid, add } => {
                api.set_watch_later(&id, aid, &account, add)?;
                Ok(WriteResult::WatchLater(add))
            }
            Self::QuickFavorite(id, folder) => {
                let (target, folders) = favorite_folders(api, &id, &account)?;
                let folder = folders
                    .iter()
                    .find(|item| item.id == folder)
                    .ok_or_else(|| RequestError::Unavailable("默认收藏夹已移除，请重新选择。".into()))?;
                Self::add_to_folder(api, &target, &account, folder)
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
        account: &VideoAccount<'_>,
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

#[derive(Clone)]
pub struct LaterAction {
    added: bool,
    pending: bool,
    action: VideoCardAction,
}

impl LaterAction {
    pub const GROUP: &str = "watch-later-cover";

    fn new(id: &VideoId, aid: Option<NonZeroU64>, cx: &App) -> Self {
        let (added, pending) = WatchLater::status(id, cx);
        let action = VideoCardAction::watch_later(id.clone(), aid, !added, cx);
        Self { added, pending, action }
    }

    pub fn overlay(self, scale: f32) -> CardOverlay {
        CardOverlay::new(self.button(), scale)
    }

    fn label(&self) -> &'static str {
        if self.added {
            "移出稍后再看"
        } else {
            "加入稍后再看"
        }
    }

    pub fn button(self) -> Button {
        let icon = if self.added {
            IconName::Check
        } else {
            IconName::Clock
        };
        RowActions::icon_button("watch-later", icon, self.label())
            .disabled(self.pending)
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                window.dispatch_action(Box::new(self.action.clone()), cx);
            })
    }

    fn item(&self) -> PopupMenuItem {
        PopupMenuItem::new(self.label())
            .disabled(self.pending)
            .action(Box::new(self.action.clone()))
    }
}

#[derive(IntoElement)]
pub struct CardOverlay {
    button: Button,
    selected: bool,
    scale: f32,
    focus: Option<(FocusHandle, FocusHandle)>,
}

impl CardOverlay {
    pub const GROUP: &'static str = "card-overlay";

    pub fn new(button: Button, scale: f32) -> Self {
        Self { button, scale, selected: false, focus: None }
    }

    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    pub fn with_focus(mut self, card: &FocusHandle, action: &FocusHandle) -> Self {
        self.focus = Some((card.clone(), action.clone()));
        self
    }
}

impl RenderOnce for CardOverlay {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let palette = ui::Palette::current(window, cx);
        let (card_focused, focus) = match self.focus {
            Some((card, action)) => (card.is_focused(window), action),
            None => {
                let focus = window
                    .use_keyed_state("card-overlay-focus", cx, |_, cx| cx.focus_handle().tab_stop(true));
                (false, focus.read(cx).clone())
            }
        };
        let visible = window.last_input_was_touch()
            || window.last_input_was_keyboard()
                && (self.selected || card_focused || focus.is_focused(window));
        let button = self
            .button
            .when(window.last_input_was_touch(), |button| button.min_w(px(36.)).min_h(px(36.)))
            .track_focus(&focus);
        let inset = px(6. * self.scale);
        div()
            .absolute()
            .top(inset)
            .right(inset)
            .rounded_md()
            .bg(palette.card_action_fill())
            .when(!visible, |overlay| {
                overlay
                    .opacity(0.)
                    .group_hover(CardOverlay::GROUP, |style| style.opacity(1.))
                    .hover(|style| style.opacity(1.))
            })
            .on_mouse_down(gpui_kit::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(button)
    }
}

#[test]
fn watch_later_is_visible_without_preview_and_does_not_open_cover() {
    check_watch_later_overlay(false);
}

#[test]
fn watch_later_does_not_open_enclosing_video_or_post() {
    check_watch_later_overlay(true);
}

#[cfg(test)]
fn check_watch_later_overlay(nested: bool) {
    use gpui_kit::{Render, TestAppContext, TestDispatcher, point};

    struct CardView {
        nested: bool,
        focus: FocusHandle,
        writes: Vec<bool>,
        opened: usize,
        parent_clicks: usize,
        holds: usize,
    }

    impl Render for CardView {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let link = VideoLink {
                id: VideoId::Av(NonZeroU64::MIN),
                part: None,
                start: None,
            };
            let (menu, later) = VideoCardMenu::new(link, "video", None, None).with_watch_later(None, cx);
            let card = div()
                .id("media")
                .relative()
                .group(CardOverlay::GROUP)
                .size(px(100.))
                .on_mouse_down(
                    gpui_kit::MouseButton::Left,
                    cx.listener(|view, _, _, _| view.holds += 1),
                );
            let open = cx.listener(|view, _, _, cx| {
                cx.stop_propagation();
                view.opened += 1;
            });
            let card = if self.nested {
                card.on_click(open)
                    .child(div().relative().size_full().child(later.overlay(1.)))
            } else {
                card.child(Button::new("play-card").size_full().on_click(open))
                    .child(later.overlay(1.).with_focus(&self.focus, &cx.focus_handle()))
            };
            div()
                .id("post")
                .track_focus(&self.focus)
                .on_click(cx.listener(|view, _, _, _| view.parent_clicks += 1))
                .on_action(cx.listener(|view, action: &VideoCardAction, _, cx| {
                    let VideoCardAction::Write(VideoCardWrite::WatchLater { id, add, .. }, _, _) =
                        action
                    else {
                        panic!("unexpected card action");
                    };
                    view.writes.push(*add);
                    assert!(WatchLater::begin(id, cx));
                }))
                .child(menu.menu().bind(card))
        }
    }

    let mut app = TestAppContext::build(TestDispatcher::new(0), None);
    app.update(|cx| {
        gpui_kit::init(cx);
        cx.set_global(ui::Palette::LIGHT);
        cx.set_global(ui_core::incognito::Incognito::Temporary);
    });
    let (view, cx) = app.add_window_view(|window, cx| {
        window.set_rem_size(ui::BASE_REM_SIZE);
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        cx.observe_global::<WatchLater>(|_, cx| cx.notify()).detach();
        CardView {
            nested,
            focus,
            writes: Vec::new(),
            opened: 0,
            parent_clicks: 0,
            holds: 0,
        }
    });
    cx.run_until_parked();
    cx.deactivate_window();
    let visible = |cx: &mut gpui_kit::VisualTestContext| {
        cx.update(|window, app| {
            window.draw(app).clear(app);
            let bounds = gpui_kit::Bounds::new(point(px(66.), px(6.)), gpui_kit::size(px(28.), px(28.)))
                .scale(window.scale_factor());
            window.painted_quads().iter().any(|quad| {
                quad.bounds == bounds && quad.background == ui::Palette::LIGHT.card_action_fill().into()
            })
        })
    };
    cx.simulate_mouse_move(point(px(-10.), px(-10.)), None, Default::default());
    assert!(!visible(cx));
    cx.simulate_mouse_move(point(px(80.), px(20.)), None, Default::default());
    assert!(visible(cx));
    cx.simulate_mouse_move(point(px(110.), px(20.)), None, Default::default());
    assert!(!visible(cx));
    cx.update(|window, _| window.activate_window());
    cx.simulate_click(point(px(80.), px(20.)), Default::default());
    cx.run_until_parked();
    cx.simulate_click(point(px(80.), px(20.)), Default::default());
    view.update(cx, |view, cx| {
        assert_eq!(view.writes, [true]);
        WatchLater::finish(&VideoId::Av(NonZeroU64::MIN), 0, true, true, cx);
    });
    cx.run_until_parked();
    cx.simulate_click(point(px(80.), px(20.)), Default::default());
    view.update(cx, |view, _| {
        assert_eq!(view.writes, [true, false]);
        assert_eq!((view.opened, view.parent_clicks, view.holds), (0, 0, 0));
    });
    cx.simulate_click(point(px(30.), px(20.)), Default::default());
    view.update(cx, |view, _| assert_eq!(view.opened, 1));
}

#[test]
fn more_and_context_menu_run_the_same_command_without_opening_the_card() {
    use gpui_kit::{MouseButton, Render, TestAppContext, TestDispatcher, component::Root, point};

    #[derive(Default)]
    struct Card {
        opens: usize,
        actions: usize,
    }

    impl Render for Card {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let remove = CardRemoval::new("移除", false, cx.listener(|view, _, _, _| view.actions += 1));
            let menu = CardMenu::managed(None, None, Some(remove)).unwrap();
            let card = div()
                .id("entry")
                .size(px(160.))
                .on_mouse_down(MouseButton::Left, cx.listener(|view, _, _, _| view.opens += 1))
                .on_click(cx.listener(|view, _, _, _| view.opens += 1));
            menu.attach(card)
        }
    }

    let mut app = TestAppContext::build(TestDispatcher::new(0), None);
    app.update(gpui_kit::init);
    let card = app.update(|cx| cx.new(|_| Card::default()));
    let view = card.clone();
    let (_, cx) = app.add_window_view(|window, cx| Root::new(view, window, cx));
    cx.run_until_parked();
    cx.simulate_click(point(px(150.), px(150.)), Default::default());
    cx.run_until_parked();
    cx.simulate_keystrokes("down enter");
    cx.run_until_parked();
    card.update(cx, |card, _| assert_eq!((card.actions, card.opens), (1, 0)));
    let at = point(px(50.), px(50.));
    cx.simulate_mouse_down(at, MouseButton::Right, Default::default());
    cx.simulate_mouse_up(at, MouseButton::Right, Default::default());
    cx.run_until_parked();
    cx.simulate_keystrokes("down enter");
    cx.run_until_parked();
    card.update(cx, |card, _| assert_eq!((card.actions, card.opens), (2, 0)));
}

#[test]
fn favorite_submenu_loads_once_on_open_and_skips_unavailable_folders() {
    use std::cell::Cell;
    use gpui_kit::{
        Render, TestAppContext, TestDispatcher, component::Root, point, size, MouseButton,
        base::test_support::find,
    };

    struct Card {
        focus: FocusHandle,
        loads: Rc<Cell<usize>>,
        writes: Vec<NonZeroU64>,
    }

    impl Render for Card {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let loads = self.loads.clone();
            let menu = CardMenu::new(None, move |menu, window, cx| {
                let loads = loads.clone();
                menu.submenu("收藏", window, cx, move |menu, _, cx| {
                    let loads = loads.clone();
                    favorite_menu(menu, cx, None, move |_| {
                        loads.set(loads.get() + 1);
                        let aid = NonZeroU64::MIN;
                        let target = VideoTarget {
                            aid,
                            bvid: app_core::links::Bvid::from_aid(aid).unwrap(),
                        };
                        let folders = (1..=3)
                            .map(|id| Folder {
                                id: NonZeroU64::new(id).unwrap(),
                                owner: None,
                                title: format!("收藏夹 {id}"),
                                intro: String::new(),
                                cover: None,
                                media_count: if id == 2 { 1_000 } else { 1 },
                                contains_video: id == 1,
                                subscribed: None,
                                default_folder: false,
                                public: false,
                            })
                            .collect();
                        ReadTask::ready(Ok((target, folders)))
                    })
                })
            });
            div()
                .track_focus(&self.focus)
                .on_action(cx.listener(|view, action: &VideoCardAction, _, _| {
                    let VideoCardAction::Write(VideoCardWrite::AddToFolder(_, id), 0, _) = action else {
                        panic!("expected a specific folder");
                    };
                    view.writes.push(*id);
                }))
                .child(menu.attach(div().id("entry").w_full().h(px(160.))))
        }
    }

    let mut app = TestAppContext::build(TestDispatcher::new(0), None);
    app.update(gpui_kit::init);
    let loads = Rc::new(Cell::new(0));
    let card = app.update(|cx| {
        cx.new(|cx| Card {
            focus: cx.focus_handle(),
            loads: loads.clone(),
            writes: Vec::new(),
        })
    });
    let (_, cx) = app.add_window_view(|window, cx| {
        card.read(cx).focus.clone().focus(window, cx);
        Root::new(card.clone(), window, cx)
    });
    cx.simulate_resize(size(px(800.), px(600.)));
    cx.run_until_parked();
    for (index, left) in [false, true].into_iter().enumerate() {
        if left {
            cx.simulate_click(point(px(790.), px(150.)), Default::default());
        } else {
            let at = point(px(50.), px(50.));
            cx.simulate_mouse_down(at, MouseButton::Right, Default::default());
            cx.simulate_mouse_up(at, MouseButton::Right, Default::default());
        }
        cx.run_until_parked();
        assert_eq!(loads.get(), index);
        let parent = cx.update(|window, _| find(window, &[], &"popup-menu".into()).unwrap().bounds());
        cx.simulate_click(parent.center(), Default::default());
        cx.run_until_parked();
        let child = cx.update(|window, _| find(window, &[], &"submenu".into()).unwrap().bounds());
        if left {
            assert!(child.right() <= parent.left() && child.left() >= px(0.));
        } else {
            assert!(child.left() >= parent.right() && child.right() <= px(800.));
        }
        assert_eq!(loads.get(), index + 1);
        cx.simulate_keystrokes("down enter");
        cx.run_until_parked();
        assert_eq!(loads.get(), index + 1);
        card.update(cx, |view, _| {
            assert_eq!(view.writes, vec![NonZeroU64::new(3).unwrap(); index + 1])
        });
    }
}
