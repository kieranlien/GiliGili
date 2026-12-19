use std::{fmt::Write as _, num::NonZeroU32};

use app_core::danmaku::Advanced;
use gpui::{Radians, Size, TransformationMatrix};
use gpui_kit::{App, Bounds, Font, Pixels, Point, Window, point, px, rgb, size};

use super::{
    Cue, Text, TextPart,
    color::{Artwork, Edge, STANDARD_OUTLINE, VIP, escape},
    shape,
};
use crate::ui::theme::InterfaceFonts;

fn advanced_font(requested: Option<&str>, installed: &[String], fallback: &Font) -> Font {
    let family = requested.and_then(|name| {
        let alternatives: &[&str] = match name.to_ascii_lowercase().as_str() {
            "simsun" | "nsimsun" | "宋体" => &["SimSun", "宋体", "Songti SC", "Noto Serif CJK SC"],
            "fangsong" | "仿宋" => &["FangSong", "仿宋", "STFangsong"],
            "simhei" | "黑体" => &["SimHei", "黑体", "PingFang SC", "Noto Sans CJK SC"],
            "microsoft yahei" | "microsoft yahei ui" | "微软雅黑" => &[
                "Microsoft YaHei",
                "Microsoft YaHei UI",
                "微软雅黑",
                "PingFang SC",
                "Noto Sans CJK SC",
            ],
            "kaiti" | "楷体" => &["KaiTi", "楷体", "Kaiti SC", "STKaiti"],
            _ => &[],
        };
        std::iter::once(name)
            .chain(alternatives.iter().copied())
            .find_map(|candidate| installed.iter().find(|s| s.eq_ignore_ascii_case(candidate)))
    });
    Font {
        family: family.map_or_else(|| fallback.family.clone(), |name| name.clone().into()),
        weight: gpui::FontWeight::BOLD,
        ..fallback.clone()
    }
}

pub(super) enum AdvancedText {
    Plain(Text),
    Vector(Box<VectorText>),
    Hidden([f32; 2]),
}

impl AdvancedText {
    pub(super) fn extent(&self) -> [f32; 2] {
        match self {
            Self::Hidden(extent) => *extent,
            Self::Plain(text) => [text.width.into(), text.height.into()],
            Self::Vector(text) => text.extent,
        }
    }

    pub(super) fn new(cue: &Cue, motion: &Advanced, fallback: &Font, window: &Window, cx: &App) -> Self {
        let installed = cx
            .try_global::<InterfaceFonts>()
            .map_or(&[][..], InterfaceFonts::installed_families);
        let font = advanced_font(motion.family.as_deref(), installed, fallback);
        let font_size = cue.font_size.map_or(36, NonZeroU32::get).min(256) as f32;
        let outline = if motion.outline { STANDARD_OUTLINE } else { 0. };
        let edge = Edge::new(font_size, outline, cue.color, cue.colorful);
        let line_height = px(font_size);
        let color = rgb(cue.color).into();
        let mut width = px(0.);
        let mut height = px(0.);
        let mut parts = Vec::new();
        for text in motion.text.lines() {
            let line = shape(text.to_owned(), font_size, &font, window);
            let baseline = (line_height + line.ascent - line.descent) / 2. + height;
            width = width.max(line.width);
            height += line_height;
            parts.push(TextPart {
                edge,
                gradient_width: cue.colorful.then_some(line.width),
                line,
                offset: point(px(0.), baseline),
                color,
                emote: None,
            });
        }
        let text = Text {
            #[cfg(target_os = "macos")]
            bitmap: Default::default(),
            jump: None,
            counter: None,
            parts,
            width,
            height,
            padding_x: px(0.),
            outline,
            own: false,
        };
        let transformed = motion.rotation != 0. || motion.horizontal_scale != 1.;
        let opaque = motion.alpha == (1., 1.);
        let extent = [text.width.into(), text.height.into()];
        if motion.horizontal_scale.abs() < f32::EPSILON || text.parts.is_empty() {
            return Self::Hidden(extent);
        }
        if transformed || (!opaque && motion.outline && !text.parts.iter().any(TextPart::has_emoji)) {
            let artwork = vector_artwork(&text, motion, &font, cue.color);
            return Self::Vector(Box::new(VectorText {
                extent,
                fallback: (!transformed).then_some(text),
                artwork,
            }));
        }
        Self::Plain(text)
    }

    pub(super) fn pending(&mut self) -> Option<&mut Artwork> {
        match self {
            Self::Vector(text) if text.artwork.pending() => Some(&mut text.artwork),
            _ => None,
        }
    }

    pub(super) fn bounds(&self, origin: Point<Pixels>) -> Bounds<Pixels> {
        match self {
            Self::Plain(text) => text.bounds(origin),
            Self::Hidden(_) => Bounds::default(),
            Self::Vector(text) if text.artwork.failed() => text
                .fallback
                .as_ref()
                .map_or_else(Bounds::default, |text| text.bounds(origin)),
            Self::Vector(text) => text.artwork.bounds + origin,
        }
    }

    pub(super) fn overlaps(&self, origin: Point<Pixels>, mask: &super::VisibleMask<'_>) -> bool {
        match self {
            Self::Vector(text) if !text.artwork.failed() => text
                .artwork
                .tiles(origin, mask.viewport)
                .any(|tile| mask.overlaps(tile)),
            _ => mask.overlaps(self.bounds(origin)),
        }
    }

    pub(super) fn paint(&self, origin: Point<Pixels>, opacity: f32, window: &mut Window, cx: &mut App) {
        let bounds = self.bounds(origin);
        if opacity <= 0. || !bounds.intersects(&window.content_mask().bounds) {
            return;
        }
        let paint = |window: &mut Window| match self {
            Self::Hidden(_) => (),
            Self::Plain(text) => text.paint(origin, 1., false, window),
            Self::Vector(text) => {
                if text.artwork.failed() {
                    if let Some(fallback) = &text.fallback {
                        fallback.paint(origin, 1., false, window);
                    }
                } else {
                    text.artwork.paint(origin, window);
                }
            }
        };
        if opacity >= 1. {
            paint(window);
        } else {
            let mut fade = gpui::Interactivity::default();
            fade.base_style.opacity = Some(opacity);
            fade.paint(None, None, bounds, None, window, cx, |_, window, _| paint(window));
        }
    }
}

pub(super) struct VectorText {
    extent: [f32; 2],
    fallback: Option<Text>,
    artwork: Artwork,
}

fn repeated_glyph<'a>(text: &Text, label: &'a str) -> Option<(&'a str, usize)> {
    let [part] = text.parts.as_slice() else {
        return None;
    };
    let [run] = part.line.runs.as_slice() else {
        return None;
    };
    let count = run.glyphs.len();
    if count < 2 || part.gradient_width.is_some() {
        return None;
    }
    let first = label.chars().next()?;
    let advance = part.line.width / count as f32;
    let glyph = &run.glyphs[0];
    if glyph.is_emoji
        || advance <= px(0.)
        || label.len() != first.len_utf8() * count
        || !label.chars().all(|c| c == first)
        || !run.glyphs.iter().enumerate().all(|(index, g)| {
            g.id == glyph.id
                && g.index == index * first.len_utf8()
                && g.position.y == px(0.)
                && (g.position.x - advance * index as f32).abs() < px(0.01)
        })
    {
        return None;
    }
    Some((&label[..first.len_utf8()], count))
}

fn vector_artwork(text: &Text, motion: &Advanced, font: &Font, color: u32) -> Artwork {
    let part = &text.parts[0];
    let edge = part.edge;
    let font_size = f32::from(part.line.font_size);
    let repeat = repeated_glyph(text, &motion.text);
    let count = repeat.map_or(1, |(_, count)| count);
    let extent = [f32::from(text.width) / count as f32, f32::from(text.height)];
    let padding = (font_size * 0.2).ceil();
    let width = (extent[0] + padding * 2.).ceil();
    let height = (extent[1] + padding * 2.).ceil();
    let canvas = size(px(width), px(height));
    let transform = TransformationMatrix::unit()
        .rotate(Radians(motion.rotation.to_radians()))
        .scale(size(motion.horizontal_scale, 1.));
    let step = transform.apply(point(px(extent[0]), px(0.)));
    let offset = transform.apply(point(px(-padding), px(-padding)));
    let transform = TransformationMatrix {
        translation: [offset.x.into(), offset.y.into()],
        ..transform
    };
    let bounds = transformed_bounds(canvas, transform).dilate(px(edge.padding()));
    let mut lines = String::new();
    let label = repeat.map_or(motion.text.as_str(), |(glyph, _)| glyph);
    for (line, part) in label.lines().zip(&text.parts) {
        let baseline = f32::from(part.offset.y) + padding;
        let length = part.line.width / count as f32;
        let label = escape(&line.replace(char::is_control, " "));
        let _ = write!(
            lines,
            r#"<text x="{padding}" y="{baseline}" textLength="{length}" lengthAdjust="spacingAndGlyphs">{label}</text>"#
        );
    }
    let family = escape(&font.family);
    let weight = font.weight.0;
    let [[a, c], [b, d]] = transform.rotation_scale;
    let [x, y] = transform.translation;
    let x = x - f32::from(bounds.left());
    let y = y - f32::from(bounds.top());
    let width = f32::from(bounds.size.width);
    let height = f32::from(bounds.size.height);
    let effects = edge.svg(Bounds::new(Point::default(), bounds.size));
    let (gradient, fill) = if part.gradient_width.is_some() {
        let [pink, violet, blue] = VIP;
        (
            format!(
                r##"<linearGradient id="vip"><stop stop-color="#{pink:06x}"/><stop offset=".5" stop-color="#{violet:06x}"/><stop offset="1" stop-color="#{blue:06x}"/></linearGradient>"##
            ),
            "url(#vip)".to_owned(),
        )
    } else {
        (String::new(), format!("#{color:06x}"))
    };
    let svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="{width}" height="{height}"><defs>{gradient}<g id="label" transform="matrix({a} {b} {c} {d} {x} {y})" font-family="{family}, sans-serif" font-size="{font_size}" font-weight="{weight}" xml:space="preserve">{lines}</g></defs>{effects}<use xlink:href="#label" fill="{fill}"/></svg>"##
    );
    Artwork::new(svg, bounds, &font.family).repeated(step, count)
}

fn transformed_bounds(canvas: Size<Pixels>, transform: TransformationMatrix) -> Bounds<Pixels> {
    let rect = Bounds::new(Point::default(), canvas);
    let start = transform.apply(rect.origin);
    let mut min = start;
    let mut max = start;
    for corner in [rect.top_right(), rect.bottom_left(), rect.bottom_right()] {
        let at = transform.apply(corner);
        min = min.min(&at);
        max = max.max(&at);
    }
    Bounds::from_corners(min, max)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_os = "macos")]
    use std::{cell::RefCell, rc::Rc, sync::Arc};

    fn sample_motion() -> Advanced {
        use app_core::danmaku::{Coordinate, Layer, Trajectory};
        Advanced {
            layer: Layer { segment: 1, order: 0 },
            text: "哈".repeat(25),
            family: None,
            trajectory: Trajectory::Line {
                from: [Coordinate::Relative(0.5); 2],
                to: [Coordinate::Relative(0.5); 2],
            },
            alpha: (1., 1.),
            duration: 6.,
            travel: 0.,
            delay: 0.,
            ease_in: false,
            outline: true,
            rotation: 225.,
            horizontal_scale: 1.,
        }
    }

    #[cfg(target_os = "macos")]
    struct Fan(Rc<RefCell<super::super::Layout>>);

    #[cfg(target_os = "macos")]
    impl Fan {
        fn new() -> Self {
            let mut layout = super::super::tests::layout();
            layout.font = gpui::font("PingFang SC");
            layout.cues = Arc::new(
                (220..360)
                    .step_by(5)
                    .chain([270, 270, 325, 330, 345, 350, 355, 0])
                    .enumerate()
                    .map(|(index, angle)| {
                        let mut cue = super::super::tests::fading_vip();
                        cue.position = 96.;
                        cue.font_size = NonZeroU32::new(44);
                        cue.colorful = false;
                        cue.color = if index <= 10 {
                            0x222222
                        } else if index == 28 {
                            0x9b9b9b
                        } else {
                            0xffffff
                        };
                        let mut motion = sample_motion();
                        motion.rotation = angle as f32;
                        motion.layer.order = index;
                        cue.advanced = Some(Arc::new(motion));
                        cue
                    })
                    .collect(),
            );
            Self(Rc::new(RefCell::new(layout)))
        }
    }

    #[cfg(target_os = "macos")]
    impl gpui::Render for Fan {
        fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl gpui::IntoElement {
            use gpui::Styled;
            let fan = self.0.clone();
            gpui::canvas(
                |_, _, _| (),
                move |bounds, _, window, cx| {
                    let mut layout = fan.borrow_mut();
                    layout.update(100.5, None, window, cx);
                    for cue in layout.draw_cues(bounds, false) {
                        cue.paint(bounds, None, None, window, cx);
                    }
                },
            )
            .size_full()
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn fan_keeps_all_rotations_and_renders_each_spoke() {
        let mut app = super::super::tests::apple_app();
        let (fan, cx) = app.add_window_view(|_, _| Fan::new());
        for expected_tiles in [25, 1] {
            cx.run_until_parked();
            cx.update(|window, cx| {
                let layout = fan.read(cx).0.borrow();
                assert_eq!(layout.advanced.len(), 36);
                for entry in &layout.advanced {
                    if entry.motion.rotation == 0. {
                        assert!(matches!(entry.text, AdvancedText::Plain(_)));
                        continue;
                    }
                    let AdvancedText::Vector(vector) = &entry.text else {
                        panic!("lost rotation")
                    };
                    assert!(vector.artwork.uploaded(window));
                    assert_eq!(
                        vector.artwork.tiles(Point::default(), vector.artwork.bounds).count(),
                        expected_tiles
                    );
                }
            });
            if expected_tiles == 25 {
                cx.update(|_, cx| {
                    fan.update(cx, |fan, cx| {
                        let mut layout = fan.0.borrow_mut();
                        let mut cues = layout.cues.clone();
                        for cue in Arc::make_mut(&mut cues) {
                            Arc::make_mut(cue.advanced.as_mut().unwrap()).text.push('!');
                        }
                        layout.update_cues(cues);
                        cx.notify();
                    })
                });
            }
        }
    }

    #[test]
    fn transformed_text_preserves_tint_and_mirrored_bounds() {
        let mut app = gpui_kit::TestAppContext::build(gpui_kit::TestDispatcher::new(0), None);
        app.add_empty_window().update(|window, _| {
            let mut motion = sample_motion();
            let font = Font { family: "Helvetica".into(), ..Font::default() };
            let mut text = Text {
                #[cfg(target_os = "macos")]
                bitmap: Default::default(),
                jump: None,
                counter: None,
                width: px(500.),
                height: px(44.),
                padding_x: px(0.),
                outline: STANDARD_OUTLINE,
                own: false,
                parts: vec![TextPart {
                    edge: Edge::new(44., STANDARD_OUTLINE, 0xffffff, false),
                    gradient_width: None,
                    line: shape(motion.text.clone(), 44., &font, window),
                    offset: point(px(0.), px(35.)),
                    color: rgb(0xffffff).into(),
                    emote: None,
                }],
            };
            let first = vector_artwork(&text, &motion, &font, 0xffffff);
            motion.rotation = 270.;
            motion.horizontal_scale = -0.5;
            motion.alpha = (1., 0.);
            let second = vector_artwork(&text, &motion, &font, 0x222222);
            assert_ne!(first.bounds, second.bounds);
            assert!(second.source.contains("#222222"));
            assert!(second.source.contains("matrix("));
            motion.text = "MWMWMW".into();
            text.parts[0].gradient_width = Some(text.width);
            let gradient = vector_artwork(&text, &motion, &font, 0xffffff);
            assert!(gradient.source.contains("url(#vip)"));
            #[cfg(target_os = "macos")]
            {
                let image =
                    super::super::color::rasterize(&gradient.source, "Helvetica", 128, 640).unwrap();
                let pixels = image.as_bytes(0).unwrap().as_chunks::<4>().0;
                assert!(pixels.iter().any(|p| p[3] > 245 && p[0] > p[2]));
                assert!(pixels.iter().any(|p| p[3] > 245 && p[0] < p[2]));
            }
        });
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn fading_vip_uses_native_glyphs_after_async_raster_failure() {
        use gpui::{Context, IntoElement, Render, Styled, canvas};
        use std::{rc::Rc, cell::Cell};

        struct Effect {
            text: Rc<RefCell<Option<AdvancedText>>>,
            painted: Rc<Cell<bool>>,
        }
        impl Render for Effect {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let text = self.text.clone();
                let painted = self.painted.clone();
                canvas(
                    |_, _, _| (),
                    move |bounds, _, window, cx| {
                        let mut state = text.borrow_mut();
                        let origin = bounds.center();
                        let text = state.get_or_insert_with(|| {
                            let cue = super::super::tests::fading_vip();
                            let mut motion = (**cue.advanced.as_ref().unwrap()).clone();
                            motion.rotation = 0.;
                            motion.horizontal_scale = 1.;
                            let font = Font { family: "Helvetica".into(), ..Default::default() };
                            let mut text = AdvancedText::new(&cue, &motion, &font, window, cx);
                            let AdvancedText::Vector(vector) = &mut text else {
                                panic!("missing vector")
                            };
                            assert!(vector.fallback.as_ref().unwrap().parts[0].gradient_width.is_some());
                            vector.artwork =
                                Artwork::new("<svg".into(), vector.artwork.bounds, "Helvetica");
                            assert!(vector.artwork.start(window, cx, 1));
                            assert_ne!(
                                vector.artwork.bounds + origin,
                                vector.fallback.as_ref().unwrap().bounds(origin)
                            );
                            text
                        });
                        let AdvancedText::Vector(vector) = text else {
                            unreachable!()
                        };
                        if vector.artwork.failed() {
                            let expected = vector.fallback.as_ref().unwrap().bounds(origin);
                            assert_eq!(text.bounds(origin), expected);
                            let mut sprites = Vec::new();
                            window.with_sprite_bounds(&mut sprites, |window| {
                                text.paint(origin, 0.5, window, cx)
                            });
                            painted.set(sprites.iter().any(|sprite| sprite.intersects(&expected)));
                        }
                    },
                )
                .size_full()
            }
        }
        let mut app = super::super::tests::apple_app();
        let painted = Rc::new(Cell::new(false));
        let (_, cx) =
            app.add_window_view(|_, _| Effect { text: Default::default(), painted: painted.clone() });
        cx.run_until_parked();
        assert!(painted.get());
    }

    #[test]
    fn rotated_and_mirrored_bounds_follow_the_text_origin() {
        let transform = TransformationMatrix::unit()
            .rotate(Radians(std::f32::consts::FRAC_PI_2))
            .scale(size(-0.5, 1.));
        let bounds = transformed_bounds(size(px(200.), px(30.)), transform);
        assert!((f32::from(bounds.left()) + 30.).abs() < 0.001);
        assert!(f32::from(bounds.right()).abs() < 0.001);
        assert!((f32::from(bounds.top()) + 100.).abs() < 0.001);
        assert!(f32::from(bounds.bottom()).abs() < 0.001);
    }

    #[test]
    fn resolves_advanced_families_before_falling_back_to_the_interface_font() {
        let fallback = Font::default();
        let installed = ["Songti SC", "SimHei", "PingFang SC", "Kaiti SC"].map(str::to_owned);
        let resolve = |name| advanced_font(Some(name), &installed, &fallback);
        assert_eq!(resolve("simhei").family.as_ref(), "SimHei");
        assert_eq!(resolve("SimSun").family.as_ref(), "Songti SC");
        assert_eq!(resolve("Microsoft YaHei").family.as_ref(), "PingFang SC");
        assert_eq!(resolve("kaiti").family.as_ref(), "Kaiti SC");
        assert_eq!(resolve("missing").family, fallback.family);
        assert_eq!(resolve("missing").weight, gpui::FontWeight::BOLD);
    }
}
