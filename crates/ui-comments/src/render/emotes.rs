use gpui_kit::component::tooltip::ManagedTooltipExt as _;
use app_core::comments::{EmoteChoice, EmotePackage, EmoteSize};
use gpui_kit::{
    AnyElement, Context, Pixels, ScrollHandle, Window, component::tooltip::Tooltip, div, prelude::*, px,
    rgb,
};
use ui_core::snapshot::Read;
use ui_kit::ui::{self, browse::FilterBar, grid::CardGrid, rem};

use super::{CommentsView, Editor, nested_picker};
use crate::{compose::Picker, inline::emote_preview, scroll::Target};

impl CommentsView {
    pub(super) fn emote_reveal_marker(
        &self,
        editor: Editor,
        cx: &Context<Self>,
    ) -> gpui_kit::Canvas<()> {
        let input = self.composers[editor].input.entity_id();
        let scroll = self
            .inline_thread()
            .filter(|thread| {
                self.composers.for_editor(editor).is_some_and(|reply| {
                    reply.root == thread.root && !self.composers.replying_to(thread.root)
                })
            })
            .map_or_else(
                || self.scroll.active().target.clone(),
                |thread| Target::List(thread.list.clone()),
            );
        self.reveal_marker(scroll, cx, move |view, _| {
            let composer = &mut view.composers[editor];
            composer.input.entity_id() == input
                && composer.picker == Some(Picker::Emotes)
                && std::mem::take(&mut composer.reveal_emotes)
        })
    }

    pub(super) fn emote_picker(
        &self,
        editor: Editor,
        width: Pixels,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let packages = match &self.composers.emotes {
            Read::Ready(packages) => packages,
            Read::Failed(error) => {
                return self
                    .request_notice("表情加载失败", error, Self::fetch_emotes, cx)
                    .into_any_element();
            }
            _ => return ui::notice(self.palette, "正在加载表情…", None).into_any_element(),
        };
        let composer = &self.composers[editor];
        let selected = composer.emote_package;
        let Some(package) = packages.get(selected) else {
            return ui::notice(self.palette, "暂无可用表情", None).into_any_element();
        };
        let (grid_id, bar_id) = match editor {
            Editor::Main => ("comment-emote-grid", "comment-emote-packages"),
            Editor::Reply => ("reply-emote-grid", "reply-emote-packages"),
        };
        let palette = self.palette;
        let rem_size = window.rem_size();
        let available = width - px(2.) - rem(16.).to_pixels(rem_size);
        let (grid, height) = package_grid(package, available, rem_size);
        let items = grid.items(package.items.len(), height, cx, move |view, index, cx| {
            let Read::Ready(packages) = &view.composers.emotes else {
                return None;
            };
            let item = packages.get(selected)?.items.get(index)?;
            let choice = item.clone();
            let button = view
                .row_button(("emote-choice", index))
                .size_full()
                .min_w_0()
                .px_0()
                .justify_center()
                .disabled(view.work.is_some())
                .on_click(cx.listener(move |view, _, window, cx| {
                    view.insert_emote(editor, &choice, window, cx);
                }));
            let button = match item {
                EmoteChoice::Image(image) => {
                    let size = match image.size {
                        EmoteSize::Small => rem(26.),
                        EmoteSize::Large => rem(44.),
                    };
                    let preview = image.clone();
                    button
                        .accessibility_label(image.label.clone())
                        .managed_tooltip(move |_, cx| emote_preview(&preview, palette, cx))
                        .child(div().size(size).child(ui::emote::inline_image(
                            "emote",
                            ui::emote::inline_source(&image.url),
                        )))
                }
                EmoteChoice::Text(text) => {
                    let label = text.clone();
                    button
                        .accessibility_label(text.clone())
                        .managed_tooltip(move |window, cx| Tooltip::new(label.clone()).build(window, cx))
                        .child(div().min_w_0().truncate().child(text.clone()))
                }
            };
            Some(button.into_any_element())
        });
        let tabs = packages.iter().enumerate().map(|(index, package)| {
            let active = selected == index;
            let label = package.name.clone();
            self.row_button(("emote-package", index))
                .w(rem(40.))
                .h(rem(30.))
                .px_0()
                .justify_center()
                .accessibility_label(package.name.clone())
                .managed_tooltip(move |window, cx| Tooltip::new(label.clone()).build(window, cx))
                .when(active, |button| button.bg(palette.accent_fill(0.15)))
                .map(|button| match &package.cover {
                    Some(url) => button.child(
                        div()
                            .size(rem(23.))
                            .child(ui::emote::inline_image("cover", ui::emote::inline_source(url))),
                    ),
                    None => button.child(div().truncate().child(package.name.clone())),
                })
                .on_click(cx.listener(move |view, _, _, cx| {
                    let composer = &mut view.composers[editor];
                    composer.emote_package = index;
                    composer.emote_scroll = ScrollHandle::new();
                    cx.notify();
                }))
        });
        let viewport = rem(180.);
        div()
            .min_w_0()
            .border_t_1()
            .border_color(palette.panel_border())
            .child(
                div()
                    .px_2()
                    .py_1()
                    .text_sm()
                    .text_color(rgb(palette.muted))
                    .truncate()
                    .child(package.name.clone()),
            )
            .child(
                div().px_2().child(
                    nested_picker(
                        self.scroll.frame.as_ref(),
                        grid_id,
                        &composer.emote_scroll,
                        viewport,
                        items,
                    )
                    .h(viewport),
                ),
            )
            .child(
                div()
                    .mt_1()
                    .p_1()
                    .border_t_1()
                    .border_color(palette.panel_border())
                    .child(FilterBar::scrolling(bar_id, palette).filters(tabs)),
            )
            .into_any_element()
    }
}

fn package_grid(package: &EmotePackage, width: Pixels, rem_size: Pixels) -> (CardGrid, Pixels) {
    let (minimum, height) = match package.items.first() {
        Some(EmoteChoice::Text(_)) => (136., 30.),
        Some(EmoteChoice::Image(image)) if image.size == EmoteSize::Large => (56., 58.),
        _ => (36., 34.),
    };
    let gap = rem(2.).to_pixels(rem_size);
    let columns = ((width + gap) / (rem(minimum).to_pixels(rem_size) + gap))
        .floor()
        .max(1.) as u16;
    (
        CardGrid::fit(width.into(), gap.into(), columns),
        rem(height).to_pixels(rem_size),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use app_core::comments::Emote;

    #[test]
    fn emote_grid_adapts_to_package_size_sidebar_width_and_scale() {
        let image = |size| {
            EmoteChoice::Image(Emote {
                label: "三连".into(),
                token: "[热词系列_三连]".into(),
                url: "https://i0.hdslb.com/emote.png".into(),
                size,
            })
        };
        for (item, columns) in [
            (image(EmoteSize::Small), 7),
            (image(EmoteSize::Large), 4),
            (EmoteChoice::Text("( ゜- ゜)つロ".into()), 2),
        ] {
            let package = EmotePackage { name: "包".into(), cover: None, items: vec![item] };
            for scale in [1., 1.5] {
                let rem = ui::BASE_REM_SIZE * scale;
                let (grid, _) = package_grid(&package, px(280. * scale), rem);
                assert_eq!(grid.columns, columns);
                assert_eq!(package_grid(&package, px(28.), rem).0.columns, 1);
            }
        }
    }
}
