use std::{cell::RefCell, rc::Rc};
use app_core::accounts::Purpose;
use gpui_kit::{
    AnyElement, Context, Div, Entity, FontWeight, Subscription, Window,
    assets::IconName,
    component::{
        Icon, Sizable,
        button::{Button, ButtonVariants},
    },
    div,
    prelude::*,
    px, rgb,
};
use ui_library::library_view::{LibraryList, LibraryView};
use super::AccountPage;
use crate::{
    MainView, PageContent, PageState, downloads,
    navigation::{MineTab, Page, Subpage},
    offline_view::OfflinePreview,
    space_view::SpaceSubpage,
    ui::{self, Palette},
};

pub(crate) struct MediaPage {
    account: RefCell<Option<AccountPage>>,
    pub(super) history: Entity<LibraryView>,
    pub(super) later: Entity<LibraryView>,
    offline: Rc<OfflinePreview>,
    _events: [Subscription; 3],
}

impl PageContent {
    pub(crate) fn mine_account(&self) -> Option<&RefCell<Option<AccountPage>>> {
        match self {
            Self::MineAccount(account) => Some(account),
            Self::Media(media) => Some(&media.account),
            _ => None,
        }
    }
}

impl MediaPage {
    pub(super) fn new(window: &mut Window, cx: &mut Context<MainView>) -> Self {
        let history = cx.new(|cx| LibraryView::preview(LibraryList::History, window, cx));
        let later = cx.new(|cx| LibraryView::preview(LibraryList::WatchLater, window, cx));
        let offline = Rc::new(OfflinePreview::default());
        let preview = offline.clone();
        let events = [
            MainView::subscribe_library(&history, true, window, cx),
            MainView::subscribe_library(&later, false, window, cx),
            cx.observe(&downloads::global(cx), move |view, _, cx| {
                preview.invalidate();
                if view.history.current().mine_tab() == Some(MineTab::Media) {
                    cx.notify();
                }
            }),
        ];
        Self {
            account: RefCell::default(),
            history,
            later,
            offline,
            _events: events,
        }
    }

    pub(super) fn activate(&self, entering: bool, cx: &mut Context<MainView>) {
        if entering {
            downloads::global(cx).update(cx, |queue, cx| queue.check_media(cx));
        }
        for list in [&self.history, &self.later] {
            list.update(cx, |view, cx| view.activate_preview(entering, cx));
        }
    }

    pub(super) fn refresh(&self, cx: &mut Context<MainView>) {
        downloads::global(cx).update(cx, |queue, cx| queue.check_media(cx));
        for list in [&self.history, &self.later] {
            list.update(cx, |view, cx| {
                if view.can_refresh() {
                    view.refresh(cx);
                }
            });
        }
    }
}

impl MainView {
    pub(super) fn media_detail(
        &self,
        title: &'static str,
        body: impl IntoElement,
        palette: Palette,
        cx: &Context<Self>,
    ) -> AnyElement {
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_4()
                    .pt_2()
                    .child(
                        Button::new("back-to-media")
                            .ghost()
                            .small()
                            .icon(IconName::ArrowLeft)
                            .label("返回媒体库")
                            .on_click(cx.listener(|view, _, window, cx| {
                                if view.history.route_at_offset(-1).and_then(|route| route.list_page())
                                    == Some(Page::Mine(MineTab::Media))
                                {
                                    view.travel(-1, window, cx);
                                } else {
                                    view.open_page(Page::Mine(MineTab::Media), window, cx);
                                }
                            })),
                    )
                    .child(div().w_px().h_4().bg(palette.panel_border()))
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(title)),
            )
            .child(body)
            .into_any_element()
    }

    pub(super) fn media_page(
        &self,
        media: &MediaPage,
        page: &PageState,
        width: f32,
        palette: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let profile = self.mine_profile();
        let scale = self.settings.scale();
        let inset = ui::page::PAGE_INSET * scale;
        let account = media.account.borrow();
        let guest = matches!(account.as_ref().map(|account| &account.view), Some(Ok(None)));
        let mut body_width = (width - 2. * inset).max(1.);
        if guest {
            body_width = body_width.min(1120. * scale);
        }
        if let Some(profile) = &profile {
            profile.update(cx, |view, cx| view.set_layout(width, palette, &self.settings, cx));
            if let Some(Subpage::Space(SpaceSubpage::Content { kind, .. })) = self.history.subpage() {
                return self.media_detail(kind.label(), profile.clone(), palette, cx);
            }
        }
        let saved = self.account_view.read(cx).snapshot();

        let mut body = div()
            .flex()
            .flex_col()
            .min_w_0()
            .w_full()
            .gap_4()
            .when(guest, |body| body.max_w(px(body_width)).mx_auto().gap_6());
        let (header, activity) = if let Some(profile) = profile {
            profile.update(cx, |view, cx| view.media_sections(window, cx))
        } else if guest {
            let first_login = saved.is_ok_and(|accounts| accounts.accounts.is_empty());
            (media_login(palette, first_login, body_width / scale < 480.), None)
        } else if account.is_some() {
            (ui::notice(palette, "无法读取主账号", None), None)
        } else {
            (ui::notice(palette, "正在读取主账号…", None), None)
        };
        body = body.child(header);
        for list in [Some(&media.history), (!guest).then_some(&media.later)]
            .into_iter()
            .flatten()
        {
            list.update(cx, |view, cx| view.set_layout(body_width, palette, cx));
            body = body.child(list.clone());
        }
        ui::scroll_area(
            &page.scroll,
            div()
                .id("media-library")
                .restrict_scroll_to_axis()
                .px(px(inset))
                .py_4()
                .child(body.children(activity).child(self.offline_preview(
                    &media.offline,
                    body_width,
                    palette,
                    cx,
                ))),
        )
        .into_any_element()
    }
}

fn media_login(palette: Palette, first_login: bool, compact: bool) -> Div {
    let description = if first_login {
        "同步观看进度、稍后再看和收藏。"
    } else {
        "查看主账号的稍后再看和收藏。"
    };
    div()
        .flex()
        .items_center()
        .gap_4()
        .p_3()
        .rounded_lg()
        .border_1()
        .border_color(palette.panel_border())
        .bg(palette.surface_fill())
        .when(compact, |card| card.flex_col().text_center())
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size_8()
                .rounded_full()
                .bg(palette.field_fill())
                .child(
                    Icon::new(IconName::CircleUser)
                        .size(px(26.))
                        .text_color(rgb(palette.muted)),
                ),
        )
        .child(
            div()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_1()
                .when(!compact, |text| text.flex_1())
                .child(div().font_weight(FontWeight::SEMIBOLD).child("登录哔哩哔哩"))
                .child(ui::caption(palette).text_sm().child(description)),
        )
        .child(
            ui::button("login-media", "登录主账号", true)
                .px_4()
                .on_click(|_, window, cx| {
                    crate::account_view::open_guest_login(Purpose::Main, window, cx)
                }),
        )
}
