use app_core::{
    links::SpaceLink,
    messages::{ShareCard, ShareSource},
};
use gpui_kit::{
    Anchor, Context, Div, FontWeight, Stateful, Window,
    assets::IconName,
    component::{
        Disableable, Icon, Sizable,
        button::{Button, ButtonVariants},
        menu::{DropdownMenu, PopupMenuItem},
    },
    div,
    prelude::*,
    px, rgb,
};

use ui_core::{
    actions::{OpenSpace, ShareMessage},
    playback::PlaybackTitlePlacement,
    snapshot::Load,
};
use ui_kit::ui::{
    self,
    feedback::{copy_button, copy_text_item},
    player::{
        self,
        input::focus_after_pointer,
        shell::{details_chevron, details_drawer, footer_action_row, footer_section},
    },
};

use super::{LiveView, anchor::Following};

const INLINE_ACTIONS_MIN_WIDTH: f32 = 500.;
const ACTION_HEIGHT: f32 = 32.;

impl LiveView {
    pub(super) fn room_information(&self, logical_width: f32, cx: &Context<Self>) -> Stateful<Div> {
        let palette = self.palette;
        let inline = logical_width >= INLINE_ACTIONS_MIN_WIDTH;
        let actions = div()
            .flex()
            .items_center()
            .flex_wrap()
            .gap_1()
            .when(inline, |row| row.flex_none().ml_auto())
            .child(self.room_like_button(cx))
            .child(self.room_share_button())
            .child(self.room_more_button(cx))
            .child(
                action_button("live-room-details")
                    .label("详情")
                    .accessibility_label(if self.details_open {
                        "收起详情"
                    } else {
                        "展开详情"
                    })
                    .aria_expanded(self.details_open)
                    .child(details_chevron(self.details_open))
                    .track_focus(&self.details_focus)
                    .on_click(cx.listener(|view, _, window, cx| {
                        if !view.close_room_details(window, cx) {
                            view.details_open = true;
                            cx.notify();
                        }
                    })),
            );
        footer_section()
            .id("live-interaction-region")
            .key_context("PlayerInteraction")
            .track_focus(&self.interaction_focus)
            .focus_visible(|region| region.border_1().border_color(rgb(palette.accent)))
            .min_w_0()
            .children((self.title_placement == PlaybackTitlePlacement::Page).then(|| {
                self.room_title_row()
                    .child(player::title(self.title(), self.palette).line_clamp(2))
            }))
            .child(
                footer_action_row(inline)
                    .when(inline, |row| row.justify_between())
                    .children(
                        self.anchor_byline(cx)
                            .map(|byline| byline.when(inline, |byline| byline.flex_1())),
                    )
                    .child(actions),
            )
            .child(self.room_metadata())
            .children(self.details_open.then(|| self.room_details()))
    }

    pub(super) fn room_title_row(&self) -> Div {
        div()
            .flex()
            .items_center()
            .gap_2()
            .child(self.room_status().badge(self.palette, 1.))
    }

    fn room_metadata(&self) -> Div {
        let room = self.canonical_room().to_string();
        let room_label = format!("房间 {room}");
        let population = self
            .info
            .as_ref()
            .and_then(|info| info.popularity)
            .map(|count| format!("{} 人气", ui::abbreviated_count(count)));
        let entries = self
            .info
            .as_ref()
            .and_then(|info| info.area_name.clone())
            .filter(|area| !area.trim().is_empty())
            .into_iter()
            .chain(population)
            .collect::<Vec<_>>();
        let room_label = if entries.is_empty() {
            room_label
        } else {
            format!(" · {room_label}")
        };
        let palette = self.palette;
        div()
            .flex()
            .items_center()
            .flex_wrap()
            .text_sm()
            .text_color(rgb(palette.muted))
            .children((!entries.is_empty()).then(|| entries.join(" · ")))
            .child(copy_button("live-copy-room", room_label.clone(), room, move |button| {
                button
                    .ghost()
                    .small()
                    .compact()
                    .h(px(22.))
                    .px_0()
                    .text_sm()
                    .text_color(rgb(palette.muted))
                    .tooltip("复制房间号")
                    .accessibility_label(format!("复制{}", room_label.trim_start_matches(" · ")))
            }))
    }

    fn room_details(&self) -> Div {
        let room = self.canonical_room().to_string();
        details_drawer(self.palette)
            .min_w_0()
            .rounded(px(6.))
            .child(div().font_weight(FontWeight::MEDIUM).child(self.title()))
            .children(self.anchor_intro())
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_1()
                    .child(copy_button(
                        "live-details-copy-room",
                        format!("房间 {room}"),
                        room,
                        |button| {
                            button
                                .small()
                                .ghost()
                                .icon(IconName::Copy)
                                .accessibility_label("复制房间号")
                        },
                    ))
                    .child(copy_button(
                        "live-details-copy-link",
                        "复制直播间链接",
                        self.url(),
                        |button| button.small().ghost().icon(IconName::Link),
                    )),
            )
    }

    pub(super) fn close_room_details(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !std::mem::take(&mut self.details_open) {
            return false;
        }
        window.focus(&self.details_focus, cx);
        cx.notify();
        true
    }

    fn room_more_button(&self, cx: &Context<Self>) -> impl IntoElement {
        let view = cx.weak_entity();
        let address = self.url();
        room_tool_button("live-room-more", "more-horiz", "更多操作").dropdown_menu_with_anchor(
            Anchor::TopCenter,
            move |menu, _, _| {
                let address = address.clone();
                let view = view.clone();
                menu.item(PopupMenuItem::new("重新连接").on_click(move |_, window, cx| {
                    let _ = view.update(cx, |view, cx| view.load(window, cx));
                }))
                .item(PopupMenuItem::new("在浏览器中打开").on_click(
                    move |_, _, cx| {
                        cx.open_url(&address);
                    },
                ))
            },
        )
    }

    pub(super) fn anchor_name(&self) -> Option<&str> {
        self.anchor
            .as_ref()?
            .profile
            .as_ref()
            .map(|profile| profile.name.trim())
            .filter(|name| !name.is_empty())
    }

    fn anchor_byline(&self, cx: &Context<Self>) -> Option<Div> {
        let row = div().flex().items_center().gap_1().min_w_0();
        let anchor = self.anchor.as_ref()?;
        let uid = anchor.uid;
        let profile = anchor.profile.as_ref();
        let name = self.anchor_name().unwrap_or("主播主页");
        let follow = match &anchor.following {
            Load::Ready(Following::Unavailable) | Load::Loading => None,
            Load::Ready(Following::Guest) => {
                Some(action_button("live-anchor-follow").label("关注").primary().on_click(
                    |_, window, cx| {
                        ui_account::open_guest_login(app_core::accounts::Purpose::Main, window, cx);
                    },
                ))
            }
            Load::Ready(Following::Signed { follows, .. }) => Some(
                action_button("live-anchor-follow")
                    .label(if *follows { "已关注" } else { "关注" })
                    .when(!*follows, ButtonVariants::primary)
                    .when(*follows, |button| {
                        button
                            .bg(self.palette.soft_fill(0.15))
                            .text_color(rgb(self.palette.selection_ink()))
                    })
                    .disabled(anchor.follow_request.is_some())
                    .toggled(*follows)
                    .on_click(cx.listener(|view, event, window, cx| {
                        focus_after_pointer(event, &view.focus, window, cx);
                        view.toggle_anchor_follow(window, cx);
                    })),
            ),
            Load::Failed(error) => Some(
                ui::page::icon_button("live-anchor-follow", IconName::RefreshCw, "重试关注状态")
                    .tooltip(error.to_string())
                    .on_click(cx.listener(|view, event, window, cx| {
                        focus_after_pointer(event, &view.focus, window, cx);
                        view.refresh_anchor_follow(cx);
                    })),
            ),
        };
        Some(
            row.child(
                action_button("live-anchor")
                    .px_0()
                    .min_w_0()
                    .accessibility_label(name.to_owned())
                    .child(
                        div()
                            .size(px(28.))
                            .flex_none()
                            .rounded_full()
                            .overflow_hidden()
                            .flex()
                            .items_center()
                            .justify_center()
                            .bg(self.palette.subtle_fill())
                            .child(
                                if let Some(url) = profile.and_then(|profile| profile.avatar.as_ref()) {
                                    ui::avatar(Some(url)).into_any_element()
                                } else {
                                    Icon::new(IconName::CircleUser).size(px(18.)).into_any_element()
                                },
                            ),
                    )
                    .child(div().min_w_0().truncate().child(name.to_owned()))
                    .on_click(cx.listener(move |view, event, window, cx| {
                        focus_after_pointer(event, &view.focus, window, cx);
                        window.dispatch_action(Box::new(OpenSpace(SpaceLink::home(uid))), cx);
                    })),
            )
            .child(ui::badge(self.palette, "主播", None, false))
            .children(follow.map(|button| button.flex_none())),
        )
    }

    fn anchor_intro(&self) -> Option<Div> {
        let description = self
            .anchor
            .as_ref()
            .and_then(|anchor| anchor.profile.as_ref())
            .map(|profile| profile.description.trim())
            .filter(|description| !description.is_empty())?;
        Some(
            div()
                .border_t_1()
                .border_color(self.palette.panel_border())
                .pt_2()
                .text_sm()
                .text_color(rgb(self.palette.muted))
                .flex()
                .flex_col()
                .gap_1()
                .child("主播简介")
                .child(div().text_color(rgb(self.palette.ink)).child(description.to_owned())),
        )
    }

    fn room_share_button(&self) -> impl IntoElement {
        let card = self.room_share_card();
        let address = card.url.clone();
        let text = format!("{}\n{}", card.title, card.url);
        room_tool_button("live-share", "share-ios", "分享").dropdown_menu_with_anchor(
            Anchor::TopCenter,
            move |menu, _, _| {
                let address = address.clone();
                let text = text.clone();
                let card = card.clone();
                menu.item(copy_text_item("复制直播间链接", address))
                    .item(copy_text_item("复制分享文案", text))
                    .item(PopupMenuItem::new("分享至站内私信").on_click(move |_, window, cx| {
                        window.dispatch_action(Box::new(ShareMessage(card.clone())), cx);
                    }))
            },
        )
    }

    pub(super) fn room_share_card(&self) -> ShareCard {
        ShareCard {
            title: self.title(),
            description: String::new(),
            cover: self.info.as_ref().and_then(|info| info.cover.clone()),
            url: self.url(),
            source: ShareSource::Live,
        }
    }
}

fn room_tool_button(id: &'static str, icon: &'static str, label: &'static str) -> Button {
    Button::new(id)
        .ghost()
        .small()
        .size(px(28.))
        .p_0()
        .rounded(px(6.))
        .flex_none()
        .child(Icon::empty().path(format!("iconoir/{icon}.svg")).size(px(18.)))
        .tooltip(label)
        .accessibility_label(label)
}

pub(super) fn action_button(id: &'static str) -> Button {
    Button::new(id)
        .ghost()
        .small()
        .h(px(ACTION_HEIGHT))
        .rounded(px(ACTION_HEIGHT / 2.))
        .px_2()
        .text_sm()
}
