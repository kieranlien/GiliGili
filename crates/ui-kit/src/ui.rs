#[cfg(test)]
#[cfg(debug_assertions)]
mod placement_tests;

pub mod export;

use std::{
    num::NonZeroU16,
    ops::Range,
    sync::{Arc, LazyLock},
    time::Duration,
};

use gpui_kit::{
    App, Asset, AvailableSpace, Bounds, Div, ElementId, FontFeatures, FontWeight, HighlightStyle, Hsla,
    ImageSource, List, ListState, ObjectFit, Pixels, Rems, RenderImage, RenderOnce, ScrollEvent,
    ScrollHandle, SharedString, Stateful, StyledText, Window,
    assets::IconName,
    canvas, combine_highlights,
    component::{
        ActiveTheme, Disableable, Icon, Selectable, Sizable, WindowExt,
        button::{Button, ButtonVariants},
        dialog::{Dialog, DialogEntrance, DialogFooter},
        scroll::{Scrollbar, ScrollbarHandle},
        spinner::Spinner,
    },
    div, img,
    prelude::*,
    px, rems, rgb, size, svg,
};
pub(crate) mod raster;
pub use raster::render_cover;
use raster::Fit;

use app_core::{CoverSize, RequestError};

mod auth_gate;
pub mod browse;
pub mod cdn;
pub mod emote;
mod feed_cover;
pub mod feedback;
pub mod grid;
pub mod icons;
pub mod inline_text;
pub(crate) mod image_cache;
mod image_policy;
pub mod keycaps;
pub mod link_preview;
pub mod motion;
pub mod page;
pub mod picture_input;
pub mod player;
pub mod quality;
pub mod reveal;
pub mod scroll_latch;
mod scroll_motion;
pub mod search_picker;
pub mod secondary_sidebar;
pub mod settings;
pub mod split;
pub mod sprite_preview;
pub mod theme;
pub mod wallpaper;
pub mod width;
pub mod tick_slider;
pub mod toolbar;
pub use auth_gate::AuthGateEmptyState;
pub use feed_cover::{FeedCoverFrame, begin_feed_cover_frame, feed_cover, release_home_covers};
#[cfg(feature = "memory-soak")]
pub use feed_cover::take_painted_covers;
use image_cache::{ImageCache, ImageKey, PageImage};
pub use image_cache::{ImageClaimScope, begin_image_cache_frame, release_visit_images};
pub use theme::Palette;

const BASE_REM_PX: f32 = 14.;
pub const BASE_REM_SIZE: Pixels = px(BASE_REM_PX);

pub const fn rem(px_at_default: f32) -> Rems {
    rems(px_at_default / BASE_REM_PX)
}

pub const INLINE_OBJECT: char = '\u{fffc}';

pub fn inline_text(
    text: impl Into<SharedString>,
    highlights: Vec<(Range<usize>, HighlightStyle)>,
    widths: Vec<(usize, Pixels)>,
) -> StyledText {
    let styled = StyledText::new(text);
    if widths.is_empty() {
        return styled.with_highlights(highlights);
    }
    let hidden = widths.iter().map(|&(offset, _)| {
        (
            offset..offset + INLINE_OBJECT.len_utf8(),
            HighlightStyle { fade_out: Some(1.), ..Default::default() },
        )
    });
    styled
        .with_highlights(combine_highlights(highlights, hidden))
        .with_inline_widths(widths)
}

pub fn abbreviated_count(count: u64) -> String {
    match count {
        100_000_000.. => format!("{:.1}亿", count as f64 / 100_000_000.),
        10_000.. => format!("{:.1}万", count as f64 / 10_000.),
        _ => count.to_string(),
    }
}

pub fn format_bytes(value: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = KIB * 1024;
    const GIB: u64 = MIB * 1024;
    if value >= GIB {
        format!("{:.2} GiB", value as f64 / GIB as f64)
    } else if value >= MIB {
        format!("{:.1} MiB", value as f64 / MIB as f64)
    } else if value >= KIB {
        format!("{:.1} KiB", value as f64 / KIB as f64)
    } else {
        format!("{value} B")
    }
}

pub fn grouped_count(count: u64) -> String {
    let digits = count.to_string();
    let mut grouped = String::with_capacity(digits.len() + (digits.len() - 1) / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    grouped
}

pub fn reaction_count(count: u64) -> String {
    const WAN: u64 = 10_000;
    const YI: u64 = WAN * WAN;
    const TENTHS: u64 = 10;

    if count < WAN {
        return grouped_count(count);
    }

    let wan_tenths = count.div_ceil(WAN / TENTHS);
    let (tenths, unit) = if wan_tenths < YI / WAN * TENTHS {
        (wan_tenths, "万")
    } else {
        (count.div_ceil(YI / TENTHS), "亿")
    };
    format!("{}.{}{unit}", tenths / TENTHS, tenths % TENTHS)
}

pub fn virtual_list<V: 'static>(
    id: &'static str,
    state: &ListState,
    cx: &gpui_kit::Context<V>,
    row: impl Fn(&V, usize, &gpui_kit::Context<V>) -> Option<gpui_kit::AnyElement> + 'static,
) -> Div {
    virtual_list_with_window(id, state, cx, move |view, index, _, cx| row(view, index, cx))
}

pub fn virtual_list_with_window<V: 'static>(
    id: &'static str,
    state: &ListState,
    cx: &gpui_kit::Context<V>,
    row: impl Fn(&V, usize, &mut Window, &mut gpui_kit::Context<V>) -> Option<gpui_kit::AnyElement> + 'static,
) -> Div {
    let owner = cx.weak_entity();
    let rows = gpui_kit::list(state.clone(), move |index, window, cx| {
        let item = owner.update(cx, |view, cx| row(view, index, window, cx)).ok().flatten();
        div().id((id, index)).w_full().children(item).into_any_element()
    });
    with_vertical_scrollbar(
        div()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .child(scrolling_list(id, state, rows.size_full())),
        state,
        Some(id.into()),
    )
}

pub fn scrolling_list(id: &'static str, state: &ListState, rows: List) -> impl IntoElement + use<> {
    scroll_motion::routed_list(id.into(), state, rows, |_, hit, _, _| hit)
}

#[track_caller]
pub fn scroll_area(scroll: &ScrollHandle, content: Stateful<Div>) -> Div {
    scroll_viewport(scroll, content, true, None)
}

#[track_caller]
pub fn scroll_area_without_scrollbar(scroll: &ScrollHandle, content: Stateful<Div>) -> Div {
    scroll_viewport(scroll, content, false, None)
}

#[track_caller]
fn scroll_viewport(
    scroll: &ScrollHandle,
    content: Stateful<Div>,
    scrollbar: bool,
    consumed: Option<std::rc::Rc<std::cell::Cell<Pixels>>>,
) -> Div {
    let id = gpui_kit::Element::id(&content);
    let viewport = div()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .min_w_0()
        .relative()
        .child(scroll_motion::observe(
            id.clone().unwrap_or("viewport".into()),
            scroll,
            consumed,
        ))
        .child(content.flex_1().min_h_0().overflow_y_scroll().track_scroll(scroll));
    if scrollbar {
        with_vertical_scrollbar(viewport, scroll, id)
    } else {
        viewport
    }
}

pub fn nested_vertical_scroll(content: Stateful<Div>) -> Stateful<Div> {
    content.overflow_y_scroll().on_scroll(stop_vertical_scroll_propagation)
}

#[track_caller]
pub fn nested_list(
    state: &ListState,
    list: List,
    scrollbar: &(impl ScrollbarHandle + Clone),
    routing: Option<scroll_latch::NestedListRouting<'_>>,
) -> Div {
    let viewport = div().w_full().min_h_0().flex().flex_col();
    let viewport = match routing {
        Some(routing) => routing.frame.chain_list(
            routing.id,
            state,
            viewport,
            list,
            routing.pending,
            routing.overscroll,
        ),
        None => {
            let scroll = state.clone();
            viewport.child(scroll_motion::routed_list(
                "nested-list".into(),
                state,
                list,
                move |event, hit, window, cx| {
                    let delta = event.delta.pixel_delta(window.line_height()).y;
                    let accepts = hit && scroll_latch::list_can_scroll(&scroll, delta);
                    if accepts {
                        stop_vertical_scroll_propagation(event, window, cx);
                    }
                    accepts
                },
            ))
        }
    };
    with_vertical_scrollbar(viewport, scrollbar, None)
}

#[track_caller]
fn with_vertical_scrollbar(
    viewport: Div,
    scroll: &(impl ScrollbarHandle + Clone),
    content_id: Option<ElementId>,
) -> Div {
    viewport
        .relative()
        .child(Scrollbar::vertical(scroll).when_some(content_id, |bar, id| bar.id((id, "scrollbar"))))
}

pub fn stop_vertical_scroll_propagation(event: &ScrollEvent, window: &mut Window, cx: &mut App) {
    let delta = event.delta.pixel_delta(window.line_height());
    if (delta.x != px(0.) || delta.y != px(0.))
        && (!event.source.is_trackpad() || delta.y.abs() >= delta.x.abs())
    {
        cx.stop_propagation();
    }
}

pub fn soft_pill(
    id: impl Into<gpui_kit::ElementId>,
    label: impl Into<gpui_kit::SharedString>,
    palette: Palette,
) -> gpui_kit::base::Button {
    let accent: gpui_kit::Hsla = rgb(palette.accent).into();
    gpui_kit::base::Button::new(id)
        .h(px(26.))
        .px_2()
        .flex()
        .items_center()
        .rounded_full()
        .border_1()
        .border_color(gpui_kit::transparent_black())
        .bg(palette.subtle_fill())
        .text_color(rgb(palette.muted))
        .text_xs()
        .hover(move |pill| {
            pill.bg(accent.opacity(0.1))
                .border_color(accent.opacity(0.25))
                .text_color(accent)
        })
        .child(label.into())
}

pub fn append_loading(cx: &App) -> Div {
    loading_row(Spinner::new, cx)
}

pub fn append_loading_retained(cx: &App) -> Div {
    loading_row(|| RetainedSpinner, cx)
}

fn loading_row<E: IntoElement>(spinner: impl FnOnce() -> E, cx: &App) -> Div {
    div()
        .flex()
        .justify_center()
        .items_center()
        .gap_2()
        .py_2()
        .when(!cx.reduce_motion(), |row| row.child(spinner()))
        .child("加载中")
}

#[derive(IntoElement)]
struct RetainedSpinner;

impl RenderOnce for RetainedSpinner {
    fn render(self, window: &mut Window, _: &mut App) -> impl IntoElement {
        use gpui::{Easing, TimedTransformation, Transformation};

        let icon = svg()
            .size_4()
            .flex_shrink_0()
            .data(include_bytes!("../assets/iconoir/refresh.svg"))
            .text_color(window.text_style().color);
        div().child(icon.when(window.is_window_active() && window.is_visible(), |icon| {
            icon.with_timed_transformation(
                TimedTransformation::rotation(Duration::from_millis(800), Transformation::default())
                    .with_rotation_easing(Easing::EaseInOut),
            )
        }))
    }
}

#[cfg(test)]
mod loading_spinner_tests {
    use super::*;
    use gpui::{Context, Render, SpriteAnimationId, TestAppContext, TestDispatcher};

    struct Loading;

    impl Render for Loading {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            RetainedSpinner
        }
    }

    #[test]
    fn loading_spinner_animates_in_the_scene_and_respects_reduced_motion() {
        let mut app = TestAppContext::build(TestDispatcher::new(0), None);
        let (_, cx) = app.add_window_view(|_, _| Loading);
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        let check = |cx: &mut gpui::VisualTestContext, should_animate| {
            cx.update(|window, app| {
                window.draw(app).clear(app);
                let sprites = &window.rendered_scene().monochrome_sprites;
                assert_eq!(sprites.len(), 1);
                assert_eq!(sprites[0].animation != SpriteAnimationId::NONE, should_animate);
                assert_eq!(window.simulate_next_frame(app), 0);
            });
        };

        check(cx, true);
        cx.deactivate_window();
        check(cx, false);
        cx.update(|window, app| {
            window.activate_window();
            app.set_reduce_motion(true);
        });
        cx.run_until_parked();
        check(cx, false);
    }
}

struct CoverImage;

#[derive(Clone, Hash, PartialEq, Eq)]
pub struct CoverSource {
    url: Arc<str>,
    variant: CoverVariant,
}

#[derive(Clone, Copy, Hash, PartialEq, Eq)]
enum CoverVariant {
    Contained(CoverSize),
    Emote,
}

impl CoverVariant {
    fn source(self, url: &str) -> CoverSource {
        CoverSource { url: url.into(), variant: self }
    }
}

impl PageImage for CoverImage {
    fn key(source: &CoverSource) -> ImageKey {
        ImageKey::Cover(source.clone())
    }

    fn image(output: &Option<Arc<RenderImage>>) -> Option<&Arc<RenderImage>> {
        output.as_ref()
    }
}

pub fn decoded_image_cache_bytes(cx: &App) -> u64 {
    ImageCache::decoded_bytes(cx) + feed_cover::decoded_bytes(cx)
}

pub fn clear_cover_assets(window: &mut Window, cx: &mut App) {
    feed_cover::clear(window, cx);
    ImageCache::clear(window, cx);
    cx.refresh_windows();
}

pub(crate) fn thumbnail_or_original<T>(
    result: Result<Arc<[u8]>, RequestError>,
    decode: impl FnOnce(Arc<[u8]>) -> Option<T>,
    original: impl FnOnce() -> Option<T>,
) -> Option<T> {
    match result {
        Ok(bytes) => decode(bytes).or_else(original),
        Err(RequestError::Unavailable(_) | RequestError::InvalidResponse(_)) => original(),
        Err(_) => None,
    }
}

impl Asset for CoverImage {
    type Source = CoverSource;
    type Output = Option<Arc<RenderImage>>;

    fn load(source: CoverSource, cx: &mut App) -> impl Future<Output = Self::Output> + Send + 'static {
        let app = ui_core::services::application(cx);
        let context = ImageCache::read_context(&Self::key(&source), cx);
        ui_core::network::load_image(context, move || {
            let catalog = app.catalog();
            let decode = |bytes: Arc<[u8]>, size, fit| {
                raster::decode(&bytes, |_| (size, fit)).map(|decoded| decoded.image)
            };
            let resized = |result, size, fit| {
                thumbnail_or_original(
                    result,
                    |bytes| decode(bytes, size, fit),
                    || decode(catalog.original_cover(&source.url).ok()?, size, fit),
                )
            };
            match source.variant {
                CoverVariant::Contained(size) => {
                    resized(catalog.width_cover(&source.url, size.width), size, Fit::Inside)
                }
                CoverVariant::Emote => emote::decode(&catalog.original_cover(&source.url).ok()?),
            }
        })
    }
}

pub const COVER_RADIUS: Pixels = px(4.);

#[derive(IntoElement)]
pub struct CoverOutline(pub Pixels);

impl RenderOnce for CoverOutline {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        div()
            .absolute()
            .inset_0()
            .rounded(self.0)
            .border_1()
            .border_color(if cx.theme().is_dark() {
                gpui_kit::white().opacity(0.06)
            } else {
                gpui_kit::black().opacity(0.06)
            })
    }
}

pub fn video_cover(url: Option<&String>) -> Div {
    outline_cover(cover(url, ObjectFit::Cover))
}

pub fn collection_cover(url: Option<&String>, palette: Palette) -> Div {
    let url = url.cloned();
    deferred_cover(move |bounds, window, cx| {
        let image = url.as_deref().and_then(|url| {
            let size = cover_size(bounds.size.width, bounds.size.height, window.scale_factor());
            load_sized_cover(url, size, window, cx)
        });
        let cover = match image {
            Some(image) => present_cover(Some(image), reveal::CoverVisual::SHOWN, COVER_RADIUS, cx),
            None => cover_surface(COVER_RADIUS, cx)
                .flex()
                .items_center()
                .justify_center()
                .child(
                    Icon::new(IconName::Tv)
                        .size(rems(2.5))
                        .text_color(rgb(palette.muted).opacity(0.6)),
                ),
        };
        outline_cover(cover)
    })
}

pub fn cover_overlay(url: &str) -> impl IntoElement {
    display_picture(url.into(), ObjectFit::Cover, COVER_RADIUS, None)
}

pub fn finished_recommendation_cover(
    url: Option<&String>,
    duration: Option<std::time::Duration>,
    palette: Palette,
) -> Div {
    page::thumbnail(player_cover(url), duration, None, palette)
}

pub fn warm_finished_recommendation_cover(url: &str, cx: &mut App) {
    feed_cover::warm_recommendation(url, cx);
}

pub fn related_cover(url: Option<&String>, window: &Window) -> Div {
    sidebar_cover(url, px(96.), px(54.), window)
}

pub fn sidebar_cover(url: Option<&String>, width: Pixels, height: Pixels, window: &Window) -> Div {
    let size = cover_size(width, height, window.scale_factor());
    div()
        .w(width)
        .h(height)
        .flex_none()
        .rounded_md()
        .overflow_hidden()
        .child(outline_cover(sized_cover_with_radius(url, size, COVER_RADIUS)))
}

pub fn cover_size(width: Pixels, height: Pixels, scale: f32) -> CoverSize {
    let physical = |value: Pixels| {
        NonZeroU16::new((f32::from(value) * scale).ceil() as u16).unwrap_or(NonZeroU16::MIN)
    };
    CoverSize { width: physical(width), height: physical(height) }
}

fn outline_cover(cover: Div) -> Div {
    cover.relative().child(CoverOutline(COVER_RADIUS))
}

pub fn cover(url: Option<&String>, fit: ObjectFit) -> Div {
    display_cover(url.map(String::as_str), fit, COVER_RADIUS)
}

pub fn display_cover(url: Option<&str>, fit: ObjectFit, radius: Pixels) -> Div {
    let image = url.map(|url| display_picture(url.into(), fit, radius, None));
    DisplayCover::container(image, radius)
}

#[derive(IntoElement)]
struct DisplayCover {
    image: Option<gpui_kit::AnyElement>,
    radius: Pixels,
}

impl DisplayCover {
    fn container(image: Option<gpui_kit::AnyElement>, radius: Pixels) -> Div {
        div().size_full().overflow_hidden().child(Self { image, radius })
    }
}

impl RenderOnce for DisplayCover {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        cover_surface(self.radius, cx).children(self.image)
    }
}

fn display_picture(
    url: Arc<str>,
    fit: ObjectFit,
    radius: Pixels,
    target: Option<CoverSize>,
) -> gpui_kit::AnyElement {
    canvas(
        move |bounds, window, cx| {
            let actual = cover_size(bounds.size.width, bounds.size.height, window.scale_factor());
            let size = target
                .filter(|limit| limit.width <= actual.width || limit.height <= actual.height)
                .unwrap_or(actual);
            if matches!(fit, ObjectFit::Cover) {
                let visibility = image_policy::Visibility::for_window(bounds, window, cx);
                return feed_cover::load(url, size, visibility, window, cx).map(|image| (image, fit));
            }
            let source = CoverSource { url, variant: CoverVariant::Contained(size) };
            if !ImageCache::visible::<CoverImage>(&source, bounds, window, cx) {
                return None;
            }
            let image = ImageCache::cover(&source, window, cx)?;
            Some((image, fit))
        },
        move |bounds, loaded, window, cx| {
            if let Some((image, fit)) = loaded {
                let image_bounds = fit.get_bounds(bounds, image.size(0));
                ImageCache::paint(bounds, image_bounds, radius, image, window, cx);
            }
        },
    )
    .size_full()
    .into_any_element()
}

fn load_sized_cover(
    url: &str,
    size: CoverSize,
    window: &mut Window,
    cx: &mut App,
) -> Option<Arc<RenderImage>> {
    feed_cover::load(url.into(), size, image_policy::Visibility::Visible, window, cx)
}

pub fn load_contained_image(
    url: &str,
    size: gpui_kit::Size<Pixels>,
    window: &mut Window,
    cx: &mut App,
) -> Option<Arc<RenderImage>> {
    let size = cover_size(size.width, size.height, window.scale_factor());
    ImageCache::cover(&CoverVariant::Contained(size).source(url), window, cx)
}

fn present_cover(
    image: Option<Arc<RenderImage>>,
    visual: reveal::CoverVisual,
    radius: Pixels,
    cx: &App,
) -> Div {
    let surface = cover_surface(radius, cx);
    let Some(image) = image.filter(|_| visual.opacity > 0.) else {
        return surface;
    };
    let picture = canvas(
        move |_, _, _| image,
        move |bounds, image, window, cx| {
            let scaled = if visual.scale == 1. {
                bounds
            } else {
                let inset = (1. - visual.scale) * 0.5;
                let origin = bounds.origin
                    + gpui_kit::point(bounds.size.width * inset, bounds.size.height * inset);
                Bounds::new(
                    origin,
                    size(bounds.size.width * visual.scale, bounds.size.height * visual.scale),
                )
            };
            let image_bounds = ObjectFit::Cover.get_bounds(scaled, image.size(0));
            ImageCache::paint(scaled, image_bounds, radius, image, window, cx);
        },
    )
    .size_full();
    if visual.opacity == 1. {
        surface.child(picture)
    } else {
        surface.child(div().size_full().opacity(visual.opacity).child(picture))
    }
}

pub fn deferred_cover(
    cover: impl FnOnce(Bounds<Pixels>, &mut Window, &mut App) -> Div + 'static,
) -> Div {
    div().size_full().child(
        canvas(
            move |bounds, window, cx| {
                if bounds.is_empty() || !bounds.intersects(&window.content_mask().bounds) {
                    return None;
                }
                let mut element = cover(bounds, window, cx).into_any_element();
                let available = size(
                    AvailableSpace::Definite(bounds.size.width),
                    AvailableSpace::Definite(bounds.size.height),
                );
                element.prepaint_as_root(bounds.origin, available, window, cx);
                Some(element)
            },
            |_, element, window, cx| {
                if let Some(mut element) = element {
                    element.paint(window, cx);
                }
            },
        )
        .size_full(),
    )
}

pub fn sized_cover_with_radius(url: Option<&String>, size: CoverSize, radius: Pixels) -> Div {
    let image =
        url.map(|url| display_picture(url.as_str().into(), ObjectFit::Cover, radius, Some(size)));
    DisplayCover::container(image, radius)
}

pub fn decoded_poster(url: &str, cx: &App) -> Option<Arc<RenderImage>> {
    feed_cover::decoded(url, cx)
}

pub fn player_cover(url: Option<&String>) -> Div {
    sized_cover_with_radius(url, CoverSize::VIDEO, COVER_RADIUS)
}

pub fn fitted_image(url: &str, fit: ObjectFit) -> Div {
    display_cover(Some(url), fit, px(0.))
}

pub fn avatar(url: Option<&String>) -> Div {
    display_cover(url.map(String::as_str), ObjectFit::Cover, px(64.))
}

pub fn comment_avatar(url: Option<&String>, diameter: Pixels, window: &Window) -> Div {
    let size = cover_size(diameter, diameter, window.scale_factor());
    sized_cover_with_radius(url, size, px(64.))
}

pub fn original_avatar(url: Option<&String>) -> Div {
    display_cover(url.map(String::as_str), ObjectFit::Contain, px(64.))
}

fn cover_image(source: Option<CoverSource>, fit: ObjectFit, radius: gpui_kit::Pixels) -> Div {
    let image = source.map(move |source| {
        cover_picture(
            ImageSource::Custom(Arc::new(move |window, cx| {
                ImageCache::cover(&source, window, cx).map(Ok)
            })),
            fit,
            radius,
        )
        .into_any_element()
    });
    DisplayCover::container(image, radius)
}

fn cover_picture(source: ImageSource, fit: ObjectFit, radius: Pixels) -> gpui_kit::Img {
    img(source).size_full().object_fit(fit).rounded(radius)
}

fn cover_surface(radius: Pixels, cx: &App) -> Div {
    div().size_full().bg(cx.theme().skeleton).rounded(radius)
}

pub fn caption(palette: Palette) -> Div {
    div()
        .text_color(rgb(palette.muted))
        .when(palette.has_wallpaper(), |text| text.font_weight(FontWeight::MEDIUM))
}

pub fn tabular_numbers() -> FontFeatures {
    static TABULAR: LazyLock<FontFeatures> =
        LazyLock::new(|| FontFeatures(Arc::new(vec![("tnum".into(), 1)])));
    TABULAR.clone()
}

pub fn button(id: impl Into<ElementId>, label: &str, primary: bool) -> Button {
    Button::new(id)
        .label(label.to_owned())
        .when(primary, |button| button.primary())
        .min_h(px(32.))
        .max_w_full()
        .flex_none()
        .text_size(px(13.))
        .line_height(px(18.))
}

pub fn chip(
    id: impl Into<ElementId>,
    label: impl Into<gpui_kit::SharedString>,
    selected: bool,
    palette: Palette,
) -> Button {
    let label = label.into();
    Button::new(id)
        .small()
        .ghost()
        .when(!label.is_empty(), |button| button.label(label))
        .selected(selected)
        .when(selected, |chip| {
            chip.bg(palette.soft_fill(0.15))
                .text_color(rgb(palette.selection_ink()))
                .when(palette.has_wallpaper(), |chip| chip.font_weight(FontWeight::SEMIBOLD))
        })
}

pub fn submit_button(id: &'static str, label: &str, disabled: bool) -> Button {
    Button::new(id).label(label.to_owned()).primary().disabled(disabled)
}

pub fn badge(
    palette: Palette,
    label: impl Into<gpui_kit::SharedString>,
    tone: Option<theme::StatusColor>,
    account: bool,
) -> Div {
    let (background, foreground) =
        tone.map_or((palette.surface, palette.muted), |tone| (tone.tint, tone.ink));
    div()
        .flex()
        .items_center()
        .flex_none()
        .min_h(px(if account { 20. } else { 18. }))
        .px(px(4.))
        .rounded(px(4.))
        .bg(rgb(background).opacity(palette.interface_alpha()))
        .text_color(rgb(foreground))
        .text_size(px(if account { 12. } else { 11. }))
        .line_height(px(16.))
        .child(label.into())
}

#[derive(Clone, Copy)]
pub enum Notice {
    Empty,
    Error,
    SignIn,
}

pub fn notice(palette: Palette, title: &str, message: Option<&str>) -> Div {
    status(palette, Notice::Empty, title, message)
}

pub fn request_notice(
    palette: Palette,
    title: &str,
    error: &RequestError,
    retry: impl IntoElement,
) -> Div {
    let message = error.to_string();
    if error.can_retry() {
        notice(palette, title, Some(&message)).child(retry)
    } else {
        let state = if error.needs_sign_in() {
            Notice::SignIn
        } else {
            Notice::Empty
        };
        status(palette, state, message.trim_end_matches('。'), None)
    }
}

pub fn status(palette: Palette, state: Notice, title: &str, message: Option<&str>) -> Div {
    let (icon, tint) = match state {
        Notice::Empty => (IconName::Inbox, palette.muted),
        Notice::Error => (IconName::CircleAlert, palette.danger.ink),
        Notice::SignIn => (IconName::CircleUser, palette.accent),
    };
    status_panel(palette, icon, rgb(tint).into(), title, message)
}

pub fn status_panel(
    palette: Palette,
    icon: IconName,
    tint: Hsla,
    title: &str,
    message: Option<&str>,
) -> Div {
    div()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(8.))
        .p(px(24.))
        .min_h(px(192.))
        .min_w_0()
        .text_center()
        .child(Icon::new(icon).size(px(24.)).text_color(tint))
        .child(
            div()
                .text_size(px(16.))
                .line_height(px(24.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(palette.ink))
                .child(title.to_owned()),
        )
        .children(message.map(|message| {
            div()
                .max_w(px(400.))
                .text_size(px(14.))
                .line_height(px(22.))
                .text_color(rgb(palette.muted))
                .child(message.to_owned())
        }))
}

#[derive(Clone, Copy)]
pub enum DialogSize {
    Small,
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    Large,
}

impl DialogSize {
    const PADDING: f32 = 24.;

    pub fn content_width(self, window: &Window) -> f32 {
        (f32::from(self.width(window)) - Self::PADDING * 2.).max(0.)
    }

    fn width(self, window: &Window) -> Pixels {
        let width = match self {
            Self::Small => 420.,
            #[cfg(any(target_os = "linux", target_os = "macos", windows))]
            Self::Large => 720.,
        };
        px(width).min((window.viewport_size().width - px(48.)).max(px(1.)))
    }
}

fn dialog_surface<E: Styled>(surface: E) -> E {
    surface.p(px(DialogSize::PADDING)).rounded(px(6.)).border_1()
}

pub fn dialog(dialog: Dialog, window: &Window, size: DialogSize) -> Dialog {
    dialog_surface(
        dialog
            .centered()
            .entrance(DialogEntrance::Fade)
            .width(size.width(window))
            .max_h((window.viewport_size().height - px(48.)).max(px(1.))),
    )
}

pub enum ConfirmAction {
    Danger(&'static str),
    Primary(&'static str),
}

pub fn confirm_collection_unsubscribe(
    window: &mut Window,
    cx: &mut App,
) -> async_channel::Receiver<bool> {
    confirm(
        window,
        cx,
        "取消订阅这个合集？",
        Some("取消后，该合集将从订阅列表中移除。".into()),
        ConfirmAction::Danger("取消订阅"),
    )
}

pub fn confirm(
    window: &mut Window,
    cx: &mut App,
    title: impl Into<SharedString>,
    detail: Option<SharedString>,
    action: ConfirmAction,
) -> async_channel::Receiver<bool> {
    let title = title.into();
    let (answer, response) = async_channel::bounded(1);
    let cancel_focus = cx.focus_handle();
    let submit_focus = cx.focus_handle();
    window.open_alert_dialog(cx, move |dialog, window, cx| {
        let cancel = answer.clone();
        let submit = answer.clone();
        let dismiss = answer.clone();
        let keyboard = answer.clone();
        let cancel_key = cancel_focus.clone();
        let submit_key = submit_focus.clone();
        let submit_button = match action {
            ConfirmAction::Danger(label) => button("confirm-submit", label, false).danger(),
            ConfirmAction::Primary(label) => button("confirm-submit", label, true),
        }
        .track_focus(&submit_focus);
        dialog_surface(
            dialog
                .centered()
                .entrance(DialogEntrance::Fade)
                .width(DialogSize::Small.width(window))
                .bg(cx.theme().tokens.popover)
                .title(title.clone())
                .when_some(detail.clone(), |dialog, detail| dialog.description(detail))
                .on_ok(move |_, window, _| {
                    let confirmed = if cancel_key.is_focused(window) {
                        false
                    } else if submit_key.is_focused(window) {
                        true
                    } else {
                        return false;
                    };
                    let _ = keyboard.try_send(confirmed);
                    true
                })
                .on_close(move |_, _, _| {
                    let _ = dismiss.try_send(false);
                })
                .footer(
                    DialogFooter::new()
                        .child(
                            button("confirm-cancel", "取消", false)
                                .ghost()
                                .track_focus(&cancel_focus)
                                .on_click(move |_, window, cx| {
                                    let _ = cancel.try_send(false);
                                    window.close_dialog(cx);
                                }),
                        )
                        .child(submit_button.on_click(move |_, window, cx| {
                            let _ = submit.try_send(true);
                            window.close_dialog(cx);
                        })),
                ),
        )
    });
    response
}

#[derive(Clone, Copy)]
pub struct MediaRow {
    pub cover: gpui_kit::Size<gpui_kit::Pixels>,
    pub height: gpui_kit::Pixels,
}

impl MediaRow {
    pub fn new(width: f32, scale: f32) -> Self {
        let (cover, height) = if width < 520. { (96., 80.) } else { (128., 96.) };
        Self {
            cover: gpui_kit::size(px(cover * scale), px(cover * scale * 9. / 16.)),
            height: px(height * scale),
        }
    }

    pub fn thumbnail(self, image: impl gpui_kit::IntoElement) -> Div {
        div().w(self.cover.width).h(self.cover.height).flex_none().child(image)
    }
}
pub fn after_next_draw(window: &Window, callback: impl FnOnce(&mut Window, &mut App) + 'static) {
    window.on_next_frame(move |window, _| window.on_next_frame(callback));
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::DynamicImage;

    #[test]
    fn thumbnail_fallback_skips_network_and_permission_failures() {
        use app_core::network::NetworkFailure;
        for error in [
            RequestError::Network(NetworkFailure::Offline),
            RequestError::Network(NetworkFailure::Timeout),
            RequestError::Retryable("rate limited".into()),
            RequestError::PermissionDenied,
        ] {
            assert_eq!(thumbnail_or_original(Err(error), |_| Some(1), || Some(2)), None);
        }
        assert_eq!(
            thumbnail_or_original(
                Err(RequestError::Unavailable("missing".into())),
                |_| Some(1),
                || Some(2)
            ),
            Some(2)
        );
    }

    #[test]
    fn display_images_keep_their_aspect_and_never_enlarge_small_sources() {
        let bounds = cover_size(px(48.), px(48.), 1.5);
        let portrait = raster::resize(DynamicImage::new_rgba8(120, 240), bounds, Fit::Inside);
        assert_eq!((portrait.width(), portrait.height()), (36, 72));
        let landscape = raster::resize(DynamicImage::new_rgb8(240, 120), bounds, Fit::Inside);
        assert_eq!((landscape.width(), landscape.height()), (72, 36));
        let icon = raster::resize(DynamicImage::new_rgba8(24, 16), bounds, Fit::Inside);
        assert_eq!((icon.width(), icon.height()), (24, 16));
    }

    #[test]
    fn poster_crop_keeps_the_center_and_limits_the_uploaded_pixels() {
        let image = image::RgbaImage::from_fn(320, 160, |x, _| {
            if (100..220).contains(&x) {
                image::Rgba([255, 0, 0, 255])
            } else {
                image::Rgba([0, 0, 255, 255])
            }
        });
        let size = cover_size(px(30.), px(40.), 2.);
        let image = render_cover(raster::resize(DynamicImage::ImageRgba8(image), size, Fit::Center));
        let pixels = image.as_bytes(0).unwrap();
        assert_eq!(pixels.len(), 60 * 80 * 4);
        assert!(pixels.as_chunks::<4>().0.iter().all(|&bgra| bgra == [0, 0, 255, 255]));
    }

    #[test]
    fn comment_avatar_decode_bounds_follow_display_scale() {
        let root = cover_size(px(32.), px(32.), 2.);
        assert_eq!((root.width.get(), root.height.get()), (64, 64));
        let reply = cover_size(px(24.), px(24.), 2.);
        assert_eq!((reply.width.get(), reply.height.get()), (48, 48));
        let fractional = cover_size(px(24.), px(24.), 1.3);
        assert_eq!((fractional.width.get(), fractional.height.get()), (32, 32));

        let image = raster::resize(DynamicImage::new_rgba8(512, 512), root, Fit::Center);
        assert_eq!((image.width(), image.height()), (64, 64));
        assert_eq!(19 * image.as_bytes().len(), 311_296);
    }
}
