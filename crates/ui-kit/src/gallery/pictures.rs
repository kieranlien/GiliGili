use std::{io::Cursor, sync::Arc};

use app_core::{CoverSize, comments::Picture};
use gpui_kit::{
    AnyElement, App, Asset, AvailableSpace, Bounds, CursorStyle, ObjectFit, Pixels, Rems, RenderImage,
    RenderOnce, Window, canvas, div, img, prelude::*, px, rgb, rgba,
};
use image::{ImageDecoder, ImageFormat, codecs::gif::GifDecoder};

use crate::ui::raster::{self, Fit as Crop, Decoded as Preview};

use crate::{
    gallery::{Lightbox, OpenLightbox, export::Save},
    ui::{
        BASE_REM_SIZE, Palette, cover_size,
        image_cache::{ImageCache, ImageKey, PageImage},
        page::RowActions,
        rem,
    },
};

const THUMBNAIL_RADIUS: Rems = rem(8.);
const GIF_LIMITS: raster::AnimationLimits =
    raster::AnimationLimits { frames: 300, bytes: 24 * 1024 * 1024 };
const MAX_GIF_PIXELS: u64 = 4 * 1024 * 1024;

#[derive(IntoElement)]
pub struct Thumbnail {
    pub pictures: Arc<[Picture]>,
    pub index: usize,
}

pub fn open(pictures: Arc<[Picture]>, index: usize, window: &mut Window, cx: &mut App) {
    window.dispatch_action(Box::new(OpenLightbox { pictures, index }), cx);
}

pub fn actions(
    pictures: Arc<[Picture]>,
    index: usize,
    width: f32,
    height: f32,
    palette: Palette,
) -> Option<gpui_kit::Div> {
    use gpui_kit::assets::IconName;
    const GROUP: &str = "picture-actions";
    if width < 82. || height < 56. {
        return None;
    }
    let url = pictures.get(index)?.url.clone();
    let compact = width < 120. || height < 88.;
    let edge = if compact { 22. } else { 28. };
    let inset = px(if compact { 4. } else { 8. });
    let button = |id: &'static str, icon, label| RowActions::icon_button(id, icon, label).size(px(edge));
    let open = OpenLightbox { pictures, index };
    let fullscreen = open.clone();
    Some(
        div().absolute().inset_0().group(GROUP).child(
            div().absolute().top(inset).right(inset).child(
                RowActions::in_group(GROUP)
                    .on_card(palette)
                    .child(button("picture-download", IconName::Download, "下载原图").on_click(
                        move |_, window, cx| {
                            cx.stop_propagation();
                            Save::download(url.clone(), window, cx);
                        },
                    ))
                    .child(button("picture-window", IconName::ExternalLink, "在独立窗口打开").on_click(
                        move |_, window, cx| {
                            cx.stop_propagation();
                            Lightbox::open_independent(open.clone(), window, cx);
                        },
                    ))
                    .child(button("picture-fullscreen", IconName::Maximize, "全屏查看").on_click(
                        move |_, window, cx| {
                            cx.stop_propagation();
                            Lightbox::open_fullscreen(fullscreen.clone(), window, cx);
                        },
                    )),
            ),
        ),
    )
}

pub(crate) struct ThumbnailAsset;

#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) struct ThumbnailSource {
    url: Arc<str>,
    target: ThumbnailTarget,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum ThumbnailTarget {
    Grid(CoverSize),
    Single { dimensions: Option<(u32, u32)>, scale_bits: u32 },
}

impl ThumbnailTarget {
    fn decode(self, bytes: &[u8], longest_edge: Option<u32>) -> Option<Preview> {
        let dimensions = |raw| longest_edge.map_or(raw, |edge| scaled_dimensions(raw, edge));
        if image::guess_format(bytes).ok()? == ImageFormat::Gif {
            let decoder = GifDecoder::new(Cursor::new(bytes)).ok()?;
            let (width, height) = decoder.dimensions();
            if width.min(height) == 0 {
                return None;
            }
            if u64::from(width) * u64::from(height) <= MAX_GIF_PIXELS {
                let dimensions = dimensions((width, height));
                let single = matches!(self, Self::Single { .. });
                let (w, h, crop) = thumbnail_layout(single, Some(dimensions));
                let size = cover_size(px(w), px(h), 1.);
                let image = GIF_LIMITS.decode(decoder, |image| raster::resize(image, size, crop))?;
                return Some(Preview { image, dimensions, gif: true, has_alpha: true });
            }
        }
        let mut preview = raster::decode(bytes, |raw| match self {
            Self::Grid(size) => (size, Crop::Center),
            Self::Single { scale_bits, .. } => {
                let (width, height, crop) = thumbnail_layout(true, Some(dimensions(raw)));
                (cover_size(px(width), px(height), f32::from_bits(scale_bits)), crop)
            }
        })?;
        preview.dimensions = dimensions(preview.dimensions);
        Some(preview)
    }
}

fn is_gif_url(url: &str) -> bool {
    app_core::image_url(url).is_some_and(|url| {
        url.path()
            .split('@')
            .next()
            .is_some_and(|path| path.to_ascii_lowercase().ends_with(".gif"))
    })
}

impl PageImage for ThumbnailAsset {
    fn key(source: &ThumbnailSource) -> ImageKey {
        ImageKey::Thumbnail(source.clone())
    }

    fn image(output: &Option<Arc<Preview>>) -> Option<&Arc<RenderImage>> {
        output.as_ref().map(|preview| &preview.image)
    }
}

impl Asset for ThumbnailAsset {
    type Source = ThumbnailSource;
    type Output = Option<Arc<Preview>>;

    fn load(
        source: ThumbnailSource,
        cx: &mut App,
    ) -> impl Future<Output = Self::Output> + Send + 'static {
        let app = ui_core::services::application(cx);
        let context = ImageCache::read_context(&Self::key(&source), cx);
        ui_core::network::load_image(context, move || {
            let catalog = app.catalog();
            let decode = |bytes: Arc<[u8]>, longest_edge: Option<u32>| {
                source.target.decode(&bytes, longest_edge).map(Arc::new)
            };
            let original = || decode(catalog.original_cover(&source.url).ok()?, None);
            if is_gif_url(&source.url) {
                return original();
            }
            let (result, longest_edge) = match source.target {
                ThumbnailTarget::Grid(size) => {
                    let url = app_core::original_image_url(&source.url)?;
                    (catalog.sized_cover(url.as_str(), size), None)
                }
                ThumbnailTarget::Single { dimensions: Some(dimensions), scale_bits } => {
                    let width = single_request_width(dimensions, f32::from_bits(scale_bits));
                    (catalog.width_cover(&source.url, width), Some(dimensions.0.max(dimensions.1)))
                }
                ThumbnailTarget::Single { dimensions: None, .. } => return original(),
            };
            crate::ui::thumbnail_or_original(result, |bytes| decode(bytes, longest_edge), original)
        })
    }
}

fn single_request_width((width, height): (u32, u32), scale: f32) -> std::num::NonZeroU16 {
    const MAX_DERIVATIVE_WIDTH: f32 = 2048.;
    let (upright_width, _, _) = thumbnail_layout(true, Some((width, height)));
    let (turned_width, _, _) = thumbnail_layout(true, Some((height, width)));
    let turned_raw_width = turned_width * width as f32 / height as f32;
    let upright_raw_width = upright_width * height as f32 / width as f32;
    let width = upright_width
        .max(turned_width)
        .max(turned_raw_width)
        .max(upright_raw_width);
    let physical = (width * scale).ceil().min(MAX_DERIVATIVE_WIDTH) as u16;
    std::num::NonZeroU16::new(physical).unwrap_or(std::num::NonZeroU16::MIN)
}

fn scaled_dimensions((width, height): (u32, u32), longest_edge: u32) -> (u32, u32) {
    let scale = f64::from(longest_edge) / f64::from(width.max(height));
    let resize = |edge| (f64::from(edge) * scale).round().max(1.) as u32;
    (resize(width), resize(height))
}

fn thumbnail_layout(single: bool, dimensions: Option<(u32, u32)>) -> (f32, f32, Crop) {
    let Some((width, height)) = dimensions.filter(|_| single) else {
        return (96., 96., Crop::Center);
    };
    let ratio = height as f32 / width as f32;
    if ratio > 2.2 {
        (140., 220., Crop::Top)
    } else if ratio < 64. / 240. {
        (240., 64., Crop::Center)
    } else {
        let largest_width = 240_f32.min(220. / ratio);
        let smallest_width = 64_f32.max(64. / ratio).min(largest_width);
        let width = (width as f32).clamp(smallest_width, largest_width);
        (width, width * ratio, Crop::Center)
    }
}

fn prepaint_preview(
    mut preview: Option<Arc<Preview>>,
    gif_url: bool,
    tall: bool,
    bounds: Bounds<Pixels>,
    window: &mut Window,
    cx: &mut App,
) -> (Option<Arc<Preview>>, Option<AnyElement>) {
    let label = if gif_url || preview.as_ref().is_some_and(|preview| preview.gif) {
        Some("GIF")
    } else if tall {
        Some("长图")
    } else {
        None
    };
    let animation = preview.take_if(|preview| preview.image.frame_count() > 1 && !cx.reduce_motion());
    if animation.is_none() && label.is_none() {
        return (preview, None);
    }
    let mut overlay = div()
        .relative()
        .size_full()
        .children(animation.map(|preview| {
            img(preview.image.clone())
                .id("animated-thumbnail")
                .size_full()
                .object_fit(ObjectFit::Cover)
                .rounded(THUMBNAIL_RADIUS)
        }))
        .children(label.map(|label| {
            div()
                .absolute()
                .right_1()
                .bottom_1()
                .rounded(rem(4.))
                .bg(rgba(0x0a0c10a6))
                .px_1()
                .text_xs()
                .text_color(rgb(Palette::DARK.ink))
                .child(label)
        }))
        .into_any_element();
    overlay.prepaint_as_root(bounds.origin, bounds.size.map(AvailableSpace::Definite), window, cx);
    (preview, Some(overlay))
}

impl RenderOnce for Thumbnail {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let picture = &self.pictures[self.index];
        let single = self.pictures.len() == 1;
        let rem_size = window.rem_size();
        let radius = THUMBNAIL_RADIUS.to_pixels(rem_size);
        let raster_scale = window.scale_factor() * (rem_size / BASE_REM_SIZE);
        let dimensions =
            (picture.width > 0 && picture.height > 0).then_some((picture.width, picture.height));
        let url: Arc<str> = picture.url.as_str().into();
        let single_source = single.then(|| ThumbnailSource {
            url: url.clone(),
            target: ThumbnailTarget::Single { dimensions, scale_bits: raster_scale.to_bits() },
        });
        let dimensions = single_source
            .as_ref()
            .and_then(|source| cx.peek_asset::<ThumbnailAsset>(source).flatten())
            .map(|preview| preview.dimensions)
            .or(dimensions);
        let (width, height, crop) = thumbnail_layout(single, dimensions);
        let tall = crop == Crop::Top;
        let gif_url = is_gif_url(&picture.url);
        div()
            .id(("picture", self.index))
            .relative()
            .w(rem(width))
            .h(rem(height))
            .max_w_full()
            .flex_none()
            .rounded(THUMBNAIL_RADIUS)
            .overflow_hidden()
            .cursor(CursorStyle::ZoomIn)
            .group("comment-picture")
            .role(gpui_kit::accesskit::Role::Button)
            .aria_label(format!("查看第 {} 张图片", self.index + 1))
            .child(
                canvas(
                    move |bounds, window, cx| {
                        let source = single_source.unwrap_or_else(|| {
                            let size =
                                cover_size(bounds.size.width, bounds.size.height, window.scale_factor());
                            ThumbnailSource { url, target: ThumbnailTarget::Grid(size) }
                        });
                        if !ImageCache::visible::<ThumbnailAsset>(&source, bounds, window, cx) {
                            return (None, None);
                        }
                        let preview =
                            ImageCache::use_image::<ThumbnailAsset>(&source, window, cx).flatten();
                        prepaint_preview(preview, gif_url, tall, bounds, window, cx)
                    },
                    move |bounds, (preview, overlay), window, cx| {
                        if let Some(preview) = preview {
                            let mut image_bounds =
                                ObjectFit::Cover.get_bounds(bounds, preview.image.size(0));
                            if tall {
                                image_bounds.origin.y = bounds.origin.y;
                            }
                            ImageCache::paint(
                                bounds,
                                image_bounds,
                                radius,
                                preview.image.clone(),
                                window,
                                cx,
                            );
                        }
                        if let Some(mut overlay) = overlay {
                            overlay.paint(window, cx);
                        }
                    },
                )
                .size_full(),
            )
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .rounded(THUMBNAIL_RADIUS)
                    .border_1()
                    .border_color(rgba(0xffffff1a))
                    .group_hover("comment-picture", |style| style.bg(rgba(0xffffff16))),
            )
            .children(actions(
                self.pictures.clone(),
                self.index,
                rem(width).to_pixels(rem_size).into(),
                rem(height).to_pixels(rem_size).into(),
                Palette::current(window, cx),
            ))
            .on_click(move |_, window, cx| {
                open(self.pictures.clone(), self.index, window, cx);
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{Context, TestAppContext, TestDispatcher};
    use image::{
        Delay, DynamicImage, Frame, GenericImageView, ImageEncoder as _, Rgba, RgbaImage,
        codecs::{gif::GifEncoder, jpeg::JpegEncoder},
    };

    #[test]
    fn picture_actions_share_one_hover_surface_and_keep_clicks_off_the_image() {
        use gpui_kit::{MouseButton, point};

        struct View {
            presses: usize,
            opens: usize,
        }

        impl Render for View {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let photos = Arc::from([Picture {
                    url: "https://i0.hdslb.com/test.jpg".into(),
                    width: 320,
                    height: 240,
                    motion: None,
                }]);
                div()
                    .id("image")
                    .relative()
                    .size(px(96.))
                    .children(actions(photos, 0, 96., 96., Palette::LIGHT))
                    .on_mouse_down(MouseButton::Left, cx.listener(|view, _, _, _| view.presses += 1))
                    .on_click(cx.listener(|view, _, _, _| view.opens += 1))
            }
        }

        let mut app = TestAppContext::build(TestDispatcher::new(0), None);
        app.update(gpui_kit::init);
        let (view, cx) = app.add_window_view(|window, _| {
            window.set_rem_size(BASE_REM_SIZE);
            View { presses: 0, opens: 0 }
        });
        cx.run_until_parked();
        let visible = |cx: &mut gpui_kit::VisualTestContext| {
            cx.update(|window, cx| {
                window.draw(cx).clear(cx);
                let bar = Bounds::new(point(px(19.), px(4.)), gpui_kit::size(px(73.), px(22.)))
                    .scale(window.scale_factor());
                window.painted_quads().iter().any(|quad| {
                    quad.bounds == bar && quad.background == Palette::LIGHT.card_action_fill().into()
                })
            })
        };
        let image = point(px(45.), px(55.));
        let gap = point(px(43.), px(15.));
        cx.simulate_mouse_move(image, None, Default::default());
        assert!(visible(cx));
        cx.simulate_mouse_move(gap, None, Default::default());
        assert!(visible(cx));
        cx.simulate_click(gap, Default::default());
        view.update(cx, |view, _| assert_eq!((view.presses, view.opens), (0, 0)));
        cx.simulate_click(image, Default::default());
        view.update(cx, |view, _| assert_eq!((view.presses, view.opens), (1, 1)));
        cx.simulate_mouse_move(point(px(110.), px(55.)), None, Default::default());
        assert!(!visible(cx));
    }

    fn gif() -> Vec<u8> {
        let mut bytes = Vec::new();
        GifEncoder::new(&mut bytes)
            .encode_frames([(40, [255, 0, 0, 255]), (80, [0, 0, 255, 255])].map(|(ms, color)| {
                Frame::from_parts(
                    RgbaImage::from_pixel(320, 180, Rgba(color)),
                    0,
                    0,
                    Delay::from_numer_denom_ms(ms, 1),
                )
            }))
            .unwrap();
        bytes
    }

    #[test]
    fn gif_thumbnails_preserve_frames_and_timing_at_display_size() {
        let gif = gif();
        assert!(is_gif_url("//i0.hdslb.com/bfs/test.GIF@480w.webp"));
        let single = ThumbnailTarget::Single { dimensions: None, scale_bits: 2_f32.to_bits() };
        let grid = ThumbnailTarget::Grid(cover_size(px(96.), px(96.), 2.));
        for (target, pixels) in [(single, 240 * 135), (grid, 96 * 96)] {
            let preview = target.decode(&gif, None).unwrap();
            assert!(preview.gif);
            assert_eq!(preview.dimensions, (320, 180));
            assert_eq!(preview.image.frame_count(), 2);
            for (index, ms, bgra) in [(0, 40, [0, 0, 255, 255]), (1, 80, [255, 0, 0, 255])] {
                let data = preview.image.as_bytes(index).unwrap();
                assert_eq!(data.len(), pixels * 4);
                assert_eq!(data[..4], bgra);
                assert_eq!(std::time::Duration::from(preview.image.delay(index)).as_millis(), ms);
            }
        }
    }

    #[test]
    fn gif_preview_autoplays_unless_motion_is_reduced() {
        struct View(Arc<Preview>);

        impl Render for View {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let preview = self.0.clone();
                canvas(
                    move |bounds, window, cx| {
                        prepaint_preview(Some(preview), true, false, bounds, window, cx)
                    },
                    |_, (still, overlay), window, cx| {
                        assert_eq!(still.is_some(), cx.reduce_motion());
                        if let Some(mut element) = overlay {
                            element.paint(window, cx);
                        }
                    },
                )
                .size(px(96.))
            }
        }

        let grid = ThumbnailTarget::Grid(cover_size(px(96.), px(96.), 1.));
        let preview = Arc::new(grid.decode(&gif(), None).unwrap());
        for reduced in [false, true] {
            let mut app = TestAppContext::build(TestDispatcher::new(0), None);
            app.update(|cx| cx.set_reduce_motion(reduced));
            let (_, cx) = app.add_window_view(|_, _| View(preview.clone()));
            cx.update(|window, _| window.activate_window());
            cx.run_until_parked();
            cx.update(|window, _| {
                assert!(window.is_window_active());
                window.refresh();
            });
            cx.run_until_parked();
            let requests = cx.update(|window, cx| window.simulate_next_frame(cx));
            assert_eq!(requests > 0, !reduced);
        }
    }

    #[test]
    fn exif_rotated_single_thumbnail_uses_oriented_long_image_geometry() {
        let mut jpeg = Vec::new();
        let mut encoder = JpegEncoder::new(&mut jpeg);
        encoder
            .set_exif_metadata(vec![
                73, 73, 42, 0, 8, 0, 0, 0, 1, 0, 0x12, 1, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0, 0, 0, 0, 0,
            ])
            .unwrap();
        encoder.encode_image(&DynamicImage::new_rgb8(56, 14)).unwrap();

        let image = raster::decode(&jpeg, |_| (cover_size(px(14.), px(56.), 1.), Crop::Center)).unwrap();
        assert_eq!(image.dimensions, (14, 56));
        let dimensions = scaled_dimensions(image.dimensions, 4000);
        assert_eq!(dimensions, (1000, 4000));
        let (width, height, crop) = thumbnail_layout(true, Some(dimensions));
        assert_eq!((width, height), (140., 220.));
        assert!(matches!(crop, Crop::Top));
        assert_eq!(single_request_width((4000, 1000), 1.).get(), 560);
    }

    #[test]
    fn tall_preview_keeps_top_pixels_and_only_stores_the_visible_extent() {
        let image = RgbaImage::from_fn(6, 18, |_, y| {
            Rgba(if y < 6 { [255, 0, 0, 255] } else { [0, 0, 255, 255] })
        });
        let size = cover_size(px(3.), px(3.), 1.);
        let tall = raster::resize(image.clone().into(), size, Crop::Top);
        let centered = raster::resize(image.into(), size, Crop::Center);
        assert_eq!(tall.dimensions(), (3, 3));
        assert_eq!(centered.dimensions(), (3, 3));
        assert_eq!(tall.get_pixel(0, 0), Rgba([255, 0, 0, 255]));
        assert_eq!(centered.get_pixel(0, 0), Rgba([0, 0, 255, 255]));
    }
}
