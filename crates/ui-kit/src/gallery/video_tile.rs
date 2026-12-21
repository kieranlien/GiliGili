use std::time::Duration;

use chrono::{DateTime, Local, Utc};
use gpui_kit::{
    AnyElement, Div, FontWeight, Pixels, SharedString, TextOverflow, TextStyle, Window,
    assets::IconName,
    component::{
        Icon, Sizable, Size,
        button::{Button, ButtonVariants},
    },
    div,
    prelude::*,
    px, rgb, rgba,
};

use crate::ui::{self, Palette};

#[derive(Clone, Copy)]
pub struct VideoTile {
    pub width: f32,
    pub scale: f32,
    pub cover_height: Pixels,
    title_margin: Pixels,
    title_size: Pixels,
    pub title_line: Pixels,
    metadata_height: Pixels,
}

impl VideoTile {
    pub const TITLE_WEIGHT: FontWeight = FontWeight::SEMIBOLD;

    pub fn new(width: f32, scale: f32, window: &Window) -> Self {
        Self {
            width,
            scale,
            cover_height: window.pixel_snap(px(width * 9. / 16.)),
            title_margin: window.pixel_snap(px(6. * scale)),
            title_size: px(15. * scale),
            title_line: window.pixel_snap(px(22. * scale)),
            metadata_height: window.pixel_snap(px(28. * scale)),
        }
    }

    pub fn height_without_title(self) -> Pixels {
        self.cover_height + self.title_margin + self.metadata_height
    }

    pub fn title_wraps(self, title: &str, style: &TextStyle, window: &Window) -> bool {
        window
            .text_system()
            .shape_text(
                title.into(),
                self.title_size,
                &[style.to_run(title.len())],
                Some(px(self.width)),
                Some(2),
            )
            .is_ok_and(|lines| {
                lines.len() > 1
                    || lines
                        .first()
                        .is_some_and(|line| line.size(self.title_line).height > self.title_line)
            })
    }

    pub fn cover(
        self,
        image: Option<&str>,
        preview: Option<AnyElement>,
        duration: Option<Duration>,
    ) -> Div {
        self.cover_content(
            ui::reveal::CoverTile {
                image: ui::feed_cover(image),
                visual: ui::reveal::CoverVisual::SHOWN,
            },
            preview,
            duration,
        )
    }

    pub fn cover_content(
        self,
        cover: ui::reveal::CoverTile,
        preview: Option<AnyElement>,
        duration: Option<Duration>,
    ) -> Div {
        let scale = self.scale;
        div()
            .relative()
            .w_full()
            .h(self.cover_height)
            .rounded(ui::COVER_RADIUS)
            .overflow_hidden()
            .child(cover.image)
            .children(preview.map(|frame| div().absolute().inset_0().child(frame)))
            .child(ui::CoverOutline(ui::COVER_RADIUS))
            .children(duration.map(|time| {
                div()
                    .absolute()
                    .opacity(cover.visual.opacity)
                    .bottom(px(6. * scale))
                    .right(px(6. * scale))
                    .max_w_full()
                    .truncate()
                    .px(px(4. * scale))
                    .rounded(px(4.))
                    .text_size(px(11. * scale))
                    .line_height(px(14. * scale))
                    .bg(rgba(ui::theme::COVER_TIME))
                    .text_color(rgb(ui::theme::player::INK))
                    .child(ui::page::duration_label(time))
            }))
    }

    pub fn title(self, title: impl Into<SharedString>, height: Pixels, palette: Palette) -> Div {
        self.title_container(height, palette).child(title.into())
    }

    pub fn title_container(self, height: Pixels, palette: Palette) -> Div {
        div()
            .mt(self.title_margin)
            .w_full()
            .h(height)
            .overflow_hidden()
            .text_size(self.title_size)
            .text_color(rgb(palette.panel_ink()))
            .font_weight(Self::TITLE_WEIGHT)
            .line_height(self.title_line)
            .line_clamp(2)
            .text_overflow(TextOverflow::Truncate("...".into()))
    }

    pub fn metadata(self, palette: Palette) -> Div {
        div()
            .flex()
            .items_center()
            .min_w_0()
            .h(self.metadata_height)
            .gap(px(6. * self.scale))
            .text_size(px(12. * self.scale))
            .line_height(px(18. * self.scale))
            .text_color(rgb(palette.panel_muted()))
            .when(palette.has_wallpaper(), |row| row.font_weight(FontWeight::MEDIUM))
    }

    pub fn publication_date(date: DateTime<Utc>) -> Div {
        div()
            .flex_none()
            .child(date.with_timezone(&Local).format("%Y-%m-%d").to_string())
    }

    pub fn cover_metrics(self, views: Option<u64>, danmaku: Option<u64>) -> Option<Div> {
        if views.is_none() && danmaku.is_none() {
            return None;
        }
        let scale = self.scale;
        Some(
            div()
                .absolute()
                .bottom(px(6. * scale))
                .left(px(6. * scale))
                .flex()
                .items_center()
                .gap(px(6. * scale))
                .px(px(4. * scale))
                .rounded(px(4.))
                .text_size(px(11. * scale))
                .line_height(px(14. * scale))
                .bg(rgba(ui::theme::COVER_TIME))
                .text_color(rgb(ui::theme::player::INK))
                .children(views.map(|count| self.metric(IconName::Eye, count)))
                .children(danmaku.map(|count| self.metric(IconName::Captions, count))),
        )
    }

    fn metric(self, icon: IconName, count: u64) -> Div {
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(4. * self.scale))
            .child(Icon::new(icon).size(px(12. * self.scale)))
            .child(ui::abbreviated_count(count))
    }

    pub fn more_button(self, id: &'static str) -> Button {
        Button::new(id)
            .ghost()
            .with_size(Size::Size(self.metadata_height))
            .icon(IconName::Ellipsis)
            .accessibility_label("更多卡片操作")
            .tooltip("更多")
    }
}
