use chrono::{DateTime, Local};
use gpui_kit::{
    Anchor, Div, FontWeight, ObjectFit, Pixels,
    assets::IconName,
    base::{ElementExt, SelectableText},
    component::{
        Disableable, Selectable, Sizable,
        button::{Button, ButtonVariants, DropdownButton},
        menu::PopupMenuItem,
    },
    div, img, px, rgb, rgba,
};

use super::*;
use crate::ui::{self, Palette};

impl Gallery {
    pub(in crate::gallery) fn cover_panel(
        &self,
        panel: &Panel,
        window: &Window,
        cx: &Context<Self>,
    ) -> Div {
        let viewport = window.viewport_size();
        let [width, height] = artwork_size(window).map(px);
        let palette = Palette::current(window, cx);
        div()
            .absolute()
            .inset_0()
            .occlude()
            .key_context("Modal VideoQuickLook")
            .track_focus(&self.focus)
            .capture_key_down(cx.listener(Self::capture_navigation))
            .capture_key_up(cx.listener(|gallery, event: &gpui_kit::KeyUpEvent, window, cx| {
                if event.keystroke.key == "space"
                    && !event.keystroke.modifiers.modified()
                    && !gallery.nested_control(window)
                {
                    window.prevent_default();
                    cx.stop_propagation();
                }
            }))
            .on_key_down(cx.listener(Self::key_down))
            .flex()
            .items_center()
            .justify_center()
            .bg(rgba(0x090b10cc))
            .child(
                div()
                    .id("quick-look-backdrop")
                    .absolute()
                    .inset_0()
                    .on_click(|_, window, cx| {
                        window.dispatch_action(Box::new(CloseGallery), cx);
                    }),
            )
            .child(
                div()
                    .id("video-cover")
                    .relative()
                    .occlude()
                    .flex()
                    .flex_col()
                    .w(width + px(2.))
                    .max_h(viewport.height - px(32.))
                    .overflow_y_scroll()
                    .rounded(px(10.))
                    .shadow_xl()
                    .border_1()
                    .border_color(rgb(palette.border))
                    .bg(rgb(palette.surface))
                    .text_color(rgb(palette.ink))
                    .child(self.artwork(height, palette, cx))
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .px_4()
                            .py_3()
                            .border_t_1()
                            .border_color(rgb(palette.border))
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_size(px(16.))
                                    .line_height(px(23.))
                                    .child(SelectableText::new(
                                        "video-cover-title",
                                        panel.cover.title.clone(),
                                    )),
                            )
                            .child(self.metadata(palette, cx))
                            .children(panel.description().and_then(|text| {
                                let description = text.trim();
                                (!description.is_empty()
                                    && description != "-"
                                    && description != panel.cover.title)
                                    .then(|| {
                                        div()
                                            .text_color(rgb(palette.muted))
                                            .text_size(px(13.))
                                            .line_height(px(19.))
                                            .line_clamp(2)
                                            .text_overflow(gpui_kit::TextOverflow::Truncate("…".into()))
                                            .overflow_hidden()
                                            .child(
                                                description
                                                    .split_whitespace()
                                                    .collect::<Vec<_>>()
                                                    .join(" "),
                                            )
                                    })
                            }))
                            .when(matches!(panel.detail, Read::Failed(_)), |body| {
                                body.child(
                                    Button::new("retry-video-info")
                                        .ghost()
                                        .small()
                                        .label("视频信息加载失败，重试")
                                        .on_click(cx.listener(|gallery, _, window, cx| {
                                            gallery.panel.fetch_detail(window, cx);
                                            cx.notify();
                                        })),
                                )
                            })
                            .child(self.actions(palette, cx))
                            .when_some(
                                match &panel.follow {
                                    Read::Failed(error) => Some(error.to_string()),
                                    _ => None,
                                },
                                |body, message| body.child(ui::notice(palette, &message, None)),
                            )
                            .when(panel.copy_failed, |body| {
                                body.child(ui::notice(palette, "复制封面图片失败，请重试", None))
                            })
                            .children(
                                self.saving.message().map(|message| ui::notice(palette, message, None)),
                            )
                            .children(
                                panel
                                    .later
                                    .error
                                    .as_ref()
                                    .map(|error| ui::notice(palette, "无法更新稍后再看", Some(error))),
                            ),
                    ),
            )
    }

    fn artwork(&self, height: Pixels, palette: Palette, cx: &Context<Self>) -> Div {
        let showing_video = self.panel.stage.showing_video();
        let body = match &self.panel.stage {
            Stage::Cover | Stage::Preloading(_) => {
                self.cover_artwork(height, palette, cx).into_any_element()
            }
            Stage::Waiting => div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_color(rgb(ui::theme::player::INK))
                .child("正在加载预览…")
                .into_any_element(),
            Stage::Video(preview) => preview.clone().into_any_element(),
        };
        div()
            .relative()
            .h(height)
            .flex_none()
            .overflow_hidden()
            .bg(rgb(0x08090b))
            .child(body)
            .child(
                div()
                    .absolute()
                    .top_2()
                    .right_2()
                    .occlude()
                    .flex()
                    .items_center()
                    .rounded_md()
                    .bg(rgba(ui::theme::COVER_TIME))
                    .when(showing_video, |controls| {
                        controls.child(
                            ui::page::icon_button(
                                "return-cover",
                                IconName::Image,
                                "停止预览并返回封面 (Esc)",
                            )
                            .text_color(rgb(ui::theme::player::INK))
                            .on_click(
                                cx.listener(|gallery, _, window, cx| gallery.stop_preview(window, cx)),
                            ),
                        )
                    })
                    .child(
                        ui::page::icon_button("inspect-cover", IconName::Search, "查看原图 (Z)")
                            .text_color(rgb(ui::theme::player::INK))
                            .disabled(self.panel.image.photo().is_none())
                            .on_click(cx.listener(|gallery, _, window, cx| gallery.inspect(window, cx))),
                    )
                    .child(
                        ui::page::icon_button(
                            "close-cover",
                            IconName::X,
                            if showing_video {
                                "关闭速览"
                            } else {
                                "关闭速览 (Esc)"
                            },
                        )
                        .text_color(rgb(ui::theme::player::INK))
                        .on_click(|_, window, cx| window.dispatch_action(Box::new(CloseGallery), cx)),
                    ),
            )
    }

    fn cover_artwork(&self, height: Pixels, palette: Palette, cx: &Context<Self>) -> Div {
        let frame = self.panel.frame(height);
        let position = frame.as_ref().map(|frame| frame.position);
        let bounds = Rc::new(std::cell::Cell::new(gpui_kit::Bounds::default()));
        let measured = bounds.clone();
        let playable =
            !matches!(self.panel.detail, Read::Ready(_)) || self.panel.preview_target().is_some();
        let artwork = div()
            .id("quick-look-image")
            .absolute()
            .inset_0()
            .when(playable, |area| {
                area.cursor_pointer()
                    .role(gpui_kit::accesskit::Role::Button)
                    .aria_label("播放预览 (Space)")
                    .on_click(cx.listener(|gallery, event: &gpui_kit::ClickEvent, window, cx| {
                        if let gpui_kit::ClickEvent::Mouse(mouse) = event
                            && (mouse.up.position - mouse.down.position).magnitude() > HOLD_SLOP
                        {
                            return;
                        }
                        gallery.toggle_preview(window, cx);
                    }))
            })
            .on_prepaint(move |rect, _, _| measured.set(rect))
            .on_mouse_move(cx.listener(move |gallery, event: &gpui_kit::MouseMoveEvent, _, cx| {
                let Some(fraction) = Scrub::fraction(bounds.get(), event) else {
                    return;
                };
                if gallery.panel.fraction != Some(fraction) {
                    gallery.panel.fraction = Some(fraction);
                    gallery.panel.seek(cx);
                    cx.notify();
                }
            }))
            .on_hover(cx.listener(|gallery, hovered: &bool, _, cx| {
                if !*hovered && gallery.panel.fraction.take().is_some() {
                    cx.notify();
                }
            }))
            .child(match &self.panel.image {
                Load::Ready(photo) => img(photo.pixels.clone())
                    .absolute()
                    .inset_0()
                    .size_full()
                    .object_fit(ObjectFit::Contain)
                    .into_any_element(),
                _ => div()
                    .absolute()
                    .inset_0()
                    .child(ui::feed_cover(Some(&self.panel.cover.url)))
                    .into_any_element(),
            })
            .children(frame.map(|frame| {
                div()
                    .absolute()
                    .inset_0()
                    .when_some(frame.picture, |layer, picture| layer.bg(rgb(0x08090b)).child(picture))
                    .child(
                        div()
                            .absolute()
                            .bottom_0()
                            .left_0()
                            .w_full()
                            .h(px(2.))
                            .bg(rgba(0xffffff33))
                            .child(
                                div()
                                    .h_full()
                                    .w(gpui_kit::relative(frame.fraction))
                                    .bg(rgb(palette.accent)),
                            ),
                    )
            }))
            .children(self.panel.image.photo().map(|photo| {
                let size = photo.pixels.size(0).map(u32::from);
                div()
                    .absolute()
                    .top_2()
                    .left_2()
                    .px_1()
                    .rounded(px(4.))
                    .text_xs()
                    .line_height(px(18.))
                    .font_features(ui::tabular_numbers())
                    .bg(rgba(ui::theme::COVER_TIME))
                    .text_color(rgb(ui::theme::player::INK))
                    .child(format!("{} × {}", size.width, size.height))
            }))
            .children(self.panel.duration().map(|duration| {
                div()
                    .absolute()
                    .bottom_2()
                    .right_2()
                    .px_1()
                    .rounded(px(4.))
                    .text_xs()
                    .line_height(px(18.))
                    .font_features(ui::tabular_numbers())
                    .bg(rgba(ui::theme::COVER_TIME))
                    .text_color(rgb(ui::theme::player::INK))
                    .child(position.map_or_else(
                        || ui::page::duration_label(duration),
                        |position| {
                            format!(
                                "{} / {}",
                                ui::page::duration_label(position),
                                ui::page::duration_label(duration)
                            )
                        },
                    ))
            }));
        let root = div().relative().size_full().child(artwork);
        if let Load::Failed(error) = &self.panel.image {
            return root.child(
                div().absolute().bottom_3().left_3().occlude().child(
                    Button::new("cover-retry")
                        .label("原图加载失败，重试")
                        .tooltip(error.clone())
                        .on_click(cx.listener(|gallery, _, _, cx| {
                            gallery.panel.image = Panel::fetch_image(&gallery.panel.cover.url, cx);
                            cx.notify();
                        })),
                ),
            );
        }
        root
    }

    fn metadata(&self, palette: Palette, cx: &Context<Self>) -> Div {
        let panel = &self.panel;
        if let Read::Ready(Detail::Season { season, preview }) = &panel.detail {
            let mut items = Vec::new();
            if let Some(rating) = season.rating {
                items.push(format!("{:.1} 分", rating.score));
            }
            items.extend(season.areas.iter().chain(&season.styles).take(4).cloned());
            items.extend(season.update.clone());
            items.push(
                preview
                    .as_ref()
                    .map_or_else(|| "暂无可用预览".into(), |(title, _)| format!("预览 · {title}")),
            );
            return div()
                .text_sm()
                .text_color(rgb(palette.muted))
                .child(items.join("  ·  "));
        }
        let detail = panel.detail();
        let stats = detail.and_then(|detail| detail.stats.as_ref());
        let creator = detail
            .and_then(|info| VideoCreator::known(info.owner_id, &info.owner))
            .or_else(|| panel.cover.creator.clone());
        let items = [
            stats
                .and_then(|s| s.views)
                .or(panel.cover.views)
                .map(|n| format!("{} 播放", ui::abbreviated_count(n))),
            stats
                .and_then(|s| s.danmaku)
                .or(panel.cover.danmaku)
                .map(|n| format!("{} 弹幕", ui::abbreviated_count(n))),
            detail
                .and_then(|d| i64::try_from(d.published_at?).ok())
                .and_then(|t| DateTime::from_timestamp(t, 0))
                .map(|date| date.with_timezone(&Local).format("%Y-%m-%d").to_string()),
        ];
        let stats = items.into_iter().flatten().collect::<Vec<_>>().join("  ·  ");
        div()
            .flex()
            .flex_wrap()
            .gap_2()
            .items_center()
            .text_xs()
            .line_height(px(18.))
            .font_features(ui::tabular_numbers())
            .text_color(rgb(palette.muted))
            .when_else(
                creator.is_some(),
                |row| {
                    row.children(creator.map(|owner| {
                        Button::new("cover-owner")
                            .ghost()
                            .compact()
                            .p_0()
                            .h(px(20.))
                            .max_w(px(175.))
                            .tooltip(format!("打开 {} 的主页", owner.name))
                            .child(div().min_w_0().truncate().child(format!("{} ↗", owner.name)))
                            .on_click(move |_, window, cx| {
                                window.dispatch_action(Box::new(CloseGallery), cx);
                                window
                                    .dispatch_action(Box::new(OpenSpace(SpaceLink::home(owner.id))), cx);
                            })
                    }))
                },
                |row| row.children(detail.map(|info| info.owner.clone())),
            )
            .when(!stats.is_empty(), |row| row.child(stats))
            .child(div().flex_1())
            .children(panel.cover.bvid().map(|bvid| {
                let copied = panel
                    .copied
                    .as_ref()
                    .is_some_and(|(kind, pulse)| *kind == CopyKind::Bvid && pulse.read(cx).active());
                Button::new("cover-bvid")
                    .ghost()
                    .compact()
                    .p_0()
                    .h(px(20.))
                    .text_color(rgb(palette.muted))
                    .tooltip("复制 BV 号 (B)")
                    .label(bvid.to_string())
                    .icon(if copied { IconName::Check } else { IconName::Copy })
                    .on_click(cx.listener(|gallery, _, _, cx| gallery.copy(CopyKind::Bvid, cx)))
            }))
    }

    fn follow_button(&self, cx: &Context<Self>) -> Option<Button> {
        let Read::Ready(Detail::Season { season, .. }) = &self.panel.detail else {
            return None;
        };
        let anime = season.kind == SeasonKind::Anime;
        let followed =
            matches!(self.panel.follow, Read::Ready(status) if status != FollowStatus::Unfollowed);
        let label = match (&self.panel.follow, self.panel.following) {
            (_, true) => "处理中…",
            (Read::Failed(_), _) => "重试",
            _ if followed && anime => "已追番",
            _ if followed => "已追剧",
            _ if anime => "追番",
            _ => "追剧",
        };
        Some(
            Button::new("cover-follow")
                .ghost()
                .label(label)
                .when(followed, |button| button.icon(IconName::Check))
                .disabled(
                    followed
                        || self.panel.following
                        || matches!(self.panel.follow, Read::Loading { .. }),
                )
                .on_click(cx.listener(|gallery, _, _, cx| gallery.follow_season(cx))),
        )
    }

    fn actions(&self, palette: Palette, cx: &Context<Self>) -> Div {
        let season = self.panel.cover.video().is_none();
        let preferred = CopyKind::preferred(cx, &self.panel.cover);
        let copied = self
            .panel
            .copied
            .as_ref()
            .filter(|(_, pulse)| pulse.read(cx).active())
            .map(|(kind, _)| *kind);
        let copying = self.panel.copying.is_some();
        let ready = self.panel.image.photo().is_some();
        let weak = cx.weak_entity();
        let copy = DropdownButton::new("copy-cover")
            .ghost()
            .button(
                Button::new("copy-default")
                    .icon(if copied.is_some() {
                        IconName::Check
                    } else {
                        IconName::Copy
                    })
                    .label(match copied {
                        Some(CopyKind::Image) => "已复制图片",
                        Some(CopyKind::Bvid) => "已复制 BV 号",
                        Some(_) => "已复制",
                        None if copying => "复制中…",
                        None => preferred.label(),
                    })
                    .disabled(copying || (preferred == CopyKind::Image && !ready))
                    .tooltip(format!("{} (C)", preferred.label()))
                    .on_click(cx.listener(move |gallery, _, _, cx| gallery.copy(preferred, cx))),
            )
            .menu_accessibility_label("选择复制内容")
            .dropdown_menu_with_anchor(Anchor::BottomCenter, move |mut menu, _, _| {
                for kind in CopyKind::ALL {
                    if season && kind == CopyKind::Bvid {
                        continue;
                    }
                    let weak = weak.clone();
                    menu = menu.item(
                        PopupMenuItem::new(kind.label())
                            .checked(kind == preferred)
                            .disabled(kind == CopyKind::Image && !ready)
                            .on_click(move |_, _, cx| {
                                let _ = weak.update(cx, |gallery, cx| {
                                    cx.set_global(kind);
                                    gallery.copy(kind, cx);
                                });
                            }),
                    );
                }
                menu
            });
        let later = &self.panel.later;
        div()
            .mt_1()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(copy)
                    .child(
                        Button::new("save-cover")
                            .ghost()
                            .icon(IconName::Download)
                            .label(if self.saving.pending() {
                                "保存中…"
                            } else {
                                "保存封面"
                            })
                            .tooltip("保存封面 (S) · 按住 Shift 另存为 (Shift+S)")
                            .disabled(!ready || self.saving.pending())
                            .on_click(cx.listener(
                                |gallery, event: &gpui_kit::ClickEvent, window, cx| {
                                    gallery.save_cover(event.modifiers().shift, window, cx);
                                },
                            )),
                    )
                    .when_some(
                        match &self.saving {
                            crate::gallery::SaveStatus::Saved(path) => Some(path.clone()),
                            _ => None,
                        },
                        |group, path| {
                            group.child(
                                Button::new("reveal-cover")
                                    .ghost()
                                    .compact()
                                    .icon(IconName::FolderOpen)
                                    .label("已保存")
                                    .tooltip(format!("在文件夹中显示 {}", path.display()))
                                    .on_click(move |_, _, cx| cx.reveal_path(&path)),
                            )
                        },
                    ),
            )
            .child(div().flex_1())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .children(self.follow_button(cx))
                    .when(!season, |group| {
                        group.child(
                            Button::new("cover-watch-later")
                                .ghost()
                                .selected(later.added)
                                .when(later.added, |button| {
                                    button.custom(ui::page::soft_accent_colors(palette, cx))
                                })
                                .icon(if later.added {
                                    IconName::Check
                                } else {
                                    IconName::Clock
                                })
                                .label(if later.pending {
                                    "处理中…"
                                } else if later.added {
                                    "已加入"
                                } else {
                                    "稍后再看"
                                })
                                .tooltip(if later.added {
                                    "移出稍后再看 (W)"
                                } else {
                                    "加入稍后再看 (W)"
                                })
                                .disabled(later.pending)
                                .on_click(cx.listener(|gallery, _, _, cx| gallery.toggle_later(cx))),
                        )
                    })
                    .child(
                        Button::new("cover-play")
                            .primary()
                            .icon(IconName::Play)
                            .label(
                                if matches!(
                                    self.panel.cover.target,
                                    CoverTarget::Season(_, PreviewProgress::Watching { .. })
                                ) {
                                    "继续观看"
                                } else {
                                    "立即播放"
                                },
                            )
                            .tooltip("打开播放器 (Enter)")
                            .on_click(cx.listener(|gallery, _, window, cx| gallery.play(window, cx))),
                    ),
            )
    }
}
