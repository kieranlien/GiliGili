use gpui_kit::component::tooltip::ManagedTooltipExt as _;
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    hash::{DefaultHasher, Hash, Hasher},
    ops::Range,
    rc::Rc,
    sync::Arc,
};

use gpui_kit::{
    AnyElement, AnyView, App, AvailableSpace, Bounds, CursorStyle, Element, ElementId, FocusHandle,
    GlobalElementId, HighlightStyle, Hitbox, HitboxBehavior, InspectorElementId, IntoElement, LayoutId,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ObjectFit, Pixels, Point, RenderImage,
    SharedString, StyledText, Subscription, TextLayout, Window,
    assets::IconName,
    base::{
        SelectableText, TextSelection, TextSelectionHandle, TextSelectionRegistration, TextSelectionRun,
    },
    component::Icon,
    div, point,
    prelude::*,
    px, quad, rgb, size, transparent_black,
};

use url::Url;

use super::{link_preview, INLINE_OBJECT, Palette, inline_text, load_contained_image};

const CLICK_SLOP: f64 = 4.;

type Activate = Rc<dyn Fn(usize, &mut Window, &mut App)>;
type ImageTooltip = Rc<dyn Fn(Palette, &mut Window, &mut App) -> AnyView>;

pub enum ImageSource {
    Url(SharedString),
    Emote(gpui_kit::ImageSource),
    Loaded(Arc<RenderImage>),
    Icon(IconName),
}

pub struct InlineImage {
    offset: usize,
    source: ImageSource,
    size: Pixels,
    padding: Pixels,
    rise: Pixels,
    copy_text: SharedString,
    tooltip: Option<ImageTooltip>,
}

impl InlineImage {
    pub fn new(offset: usize, source: ImageSource, size: Pixels, padding: Pixels) -> Self {
        Self {
            offset,
            source,
            size,
            padding,
            rise: px(0.),
            copy_text: SharedString::default(),
            tooltip: None,
        }
    }

    pub fn raised(mut self, rise: Pixels) -> Self {
        self.rise = rise;
        self
    }

    pub fn copy_as(mut self, text: impl Into<SharedString>) -> Self {
        self.copy_text = text.into();
        self
    }

    pub fn tooltip(
        mut self,
        build: impl Fn(Palette, &mut Window, &mut App) -> AnyView + 'static,
    ) -> Self {
        self.tooltip = Some(Rc::new(build));
        self
    }

    fn width(&self) -> (usize, Pixels) {
        (self.offset, self.size + self.padding * 2.)
    }

    fn bounds(&self, layout: &TextLayout, visible: &str) -> Option<Bounds<Pixels>> {
        let after = self.offset + INLINE_OBJECT.len_utf8();
        if visible
            .get(self.offset..after)
            .is_none_or(|text| !text.starts_with(INLINE_OBJECT))
        {
            return None;
        }
        let end = layout.position_for_index(after)?;
        Some(Bounds::new(
            point(
                end.x - self.size - self.padding,
                end.y + (layout.line_height() - self.size) / 2. - self.rise,
            ),
            size(self.size, self.size),
        ))
    }
}

pub fn exceeds_lines(
    text: &SharedString,
    rem_size: Pixels,
    images: &[InlineImage],
    width: Pixels,
    limit: usize,
    window: &Window,
) -> bool {
    if limit == 0 {
        return false;
    }
    let widths: Vec<_> = images.iter().map(InlineImage::width).collect();
    window
        .text_system()
        .shape_text_with_inline_widths(
            text.clone(),
            rem_size,
            &[window.text_style().to_run(text.len())],
            Some(width),
            Some(limit + 1),
            &widths,
        )
        .is_ok_and(|lines| {
            lines.iter().map(|line| line.wrap_boundaries().len() + 1).sum::<usize>() > limit
        })
}

pub struct InlineText {
    id: ElementId,
    text: SharedString,
    palette: Palette,
    highlights: Vec<(Range<usize>, HighlightStyle)>,
    images: Vec<InlineImage>,
    show_tooltips: bool,
    targets: Rc<[Range<usize>]>,
    activate: Option<Activate>,
    previews: BTreeMap<usize, Url>,
}

impl InlineText {
    pub fn new(id: impl Into<ElementId>, text: SharedString, palette: Palette) -> Self {
        Self {
            id: id.into(),
            text,
            palette,
            highlights: Vec::new(),
            images: Vec::new(),
            show_tooltips: false,
            targets: Rc::default(),
            activate: None,
            previews: BTreeMap::new(),
        }
    }

    pub fn highlights(mut self, highlights: Vec<(Range<usize>, HighlightStyle)>) -> Self {
        self.highlights = highlights;
        self
    }

    pub fn images(mut self, mut images: Vec<InlineImage>, show_tooltips: bool) -> Self {
        images.sort_unstable_by_key(|image| image.offset);
        images.dedup_by_key(|image| image.offset);
        images.retain(|image| {
            self.text
                .get(image.offset..image.offset.saturating_add(INLINE_OBJECT.len_utf8()))
                .is_some_and(|text| text.starts_with(INLINE_OBJECT))
        });
        self.images = images;
        self.show_tooltips = show_tooltips;
        self
    }

    pub fn link_previews<'a>(mut self, links: impl IntoIterator<Item = Option<&'a Url>>) -> Self {
        self.previews = links
            .into_iter()
            .enumerate()
            .filter_map(|(index, url)| {
                let url = url.filter(|url| link_preview::external(url))?;
                Some((index, url.clone()))
            })
            .collect();
        self
    }

    pub fn on_activate(
        mut self,
        ranges: Vec<Range<usize>>,
        handler: impl Fn(usize, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.targets = ranges.into();
        self.activate = Some(Rc::new(handler));
        self
    }

    pub fn build(self) -> AnyElement {
        if self.images.is_empty() && self.targets.is_empty() {
            return SelectableText::new(self.id, self.text)
                .highlights(self.highlights)
                .into_any_element();
        }
        let widths = self.images.iter().map(InlineImage::width).collect();
        let styled = inline_text(self.text.clone(), self.highlights, widths);
        TextElement {
            id: self.id,
            text: self.text,
            styled,
            images: self.images,
            show_tooltips: self.show_tooltips,
            targets: self.targets,
            activate: self.activate,
            previews: self.previews,
            palette: self.palette,
        }
        .into_any_element()
    }
}

struct TextElement {
    id: ElementId,
    text: SharedString,
    styled: StyledText,
    images: Vec<InlineImage>,
    show_tooltips: bool,
    targets: Rc<[Range<usize>]>,
    activate: Option<Activate>,
    previews: BTreeMap<usize, Url>,
    palette: Palette,
}

type LinkPress = (usize, Point<Pixels>);

#[derive(Clone)]
struct Selection {
    handle: TextSelectionHandle,
    text: Rc<RefCell<String>>,
    press: Rc<Cell<Option<LinkPress>>>,
    focus: Rc<RefCell<BTreeMap<usize, FocusHandle>>>,
    _refresh: Rc<Subscription>,
}

impl TextElement {
    fn copy_range(&self, range: Range<usize>) -> String {
        let mut text = String::new();
        let mut start = range.start;
        for image in self.images.iter().filter(|image| range.contains(&image.offset)) {
            text.push_str(&self.text[start..image.offset]);
            text.push_str(&image.copy_text);
            start = image.offset + INLINE_OBJECT.len_utf8();
        }
        text.push_str(&self.text[start..range.end]);
        text
    }

    fn prepaint_targets(
        &self,
        selection: &Selection,
        visible: &str,
        overlays: &mut Vec<AnyElement>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some(activate) = &self.activate else { return };
        let layout = self.styled.layout();
        let clip = window.content_mask().bounds;
        let accent = rgb(self.palette.accent);
        let mut focus = selection.focus.borrow_mut();
        focus.retain(|offset, _| self.targets.iter().any(|range| range.start == *offset));

        for (index, range) in self.targets.iter().enumerate() {
            if range.is_empty() || self.text.get(range.clone()).is_none() {
                continue;
            }
            let Some(lines) = range_bounds(layout, visible, range) else {
                continue;
            };
            let mut lines = lines
                .take_while(|line| line.top() < clip.bottom())
                .enumerate()
                .filter_map(|(row, line)| {
                    let bounds = line.intersect(&clip);
                    (bounds.size.width > px(0.) && bounds.size.height > px(0.)).then_some((row, bounds))
                })
                .peekable();
            let Some(&(_, bounds)) = lines.peek() else {
                continue;
            };
            if let Some(url) = self.previews.get(&index) {
                let palette = self.palette;
                let mut key = DefaultHasher::new();
                (range.start, url).hash(&mut key);
                let id = key.finish();
                for (row, bounds) in lines {
                    let url = url.clone();
                    let trigger = div()
                        .w(bounds.size.width)
                        .h(bounds.size.height)
                        .hover(move |style| style.border_b_1().border_color(accent));
                    let mut hover = link_preview::card(
                        id.wrapping_add(row as u64),
                        url,
                        palette,
                        bounds,
                        trigger,
                        window,
                    )
                    .into_any_element();
                    hover.prepaint_as_root(
                        bounds.origin,
                        bounds.size.map(AvailableSpace::Definite),
                        window,
                        cx,
                    );
                    overlays.push(hover);
                }
            }
            let handle = focus
                .entry(range.start)
                .or_insert_with(|| cx.focus_handle().tab_stop(true));
            let activate = activate.clone();
            let mut link = div()
                .id(("inline-target", range.start))
                .w(bounds.size.width)
                .h(bounds.size.height)
                .track_focus(handle)
                .role(gpui_kit::accesskit::Role::Link)
                .aria_label(self.copy_range(range.clone()))
                .border_1()
                .border_color(transparent_black())
                .rounded_sm()
                .focus_visible(move |style| style.border_color(accent))
                .on_key_down(move |event, window, cx| {
                    if !event.is_held
                        && !event.keystroke.modifiers.modified()
                        && matches!(event.keystroke.key.as_str(), "enter" | "space")
                    {
                        window.prevent_default();
                        cx.stop_propagation();
                        activate(index, window, cx);
                    }
                })
                .into_any_element();
            link.prepaint_as_root(bounds.origin, bounds.size.map(AvailableSpace::Definite), window, cx);
            overlays.push(link);
        }
    }

    fn paint_targets(&self, hitbox: &Hitbox, selection: &Selection, window: &mut Window) {
        let Some(activate) = &self.activate else { return };
        let layout = self.styled.layout();
        let hovered = target_at(hitbox, layout, &self.targets, window.mouse_position(), window);
        if hovered.is_some() {
            window.set_cursor_style(CursorStyle::PointingHand, hitbox);
        }
        window.on_mouse_event({
            let (hitbox, layout, targets, press) =
                (hitbox.clone(), layout.clone(), self.targets.clone(), selection.press.clone());
            move |event: &MouseDownEvent, phase, window, _| {
                if phase.capture() && event.button == MouseButton::Left {
                    let target = (event.click_count == 1 && !event.modifiers.shift)
                        .then(|| target_at(&hitbox, &layout, &targets, event.position, window))
                        .flatten();
                    press.set(target.map(|target| (target, event.position)));
                }
            }
        });
        window.on_mouse_event({
            let (hitbox, layout, targets, press) =
                (hitbox.clone(), layout.clone(), self.targets.clone(), selection.press.clone());
            move |event: &MouseMoveEvent, phase, window, _| {
                if !phase.bubble() {
                    return;
                }
                if press
                    .get()
                    .is_some_and(|(_, start)| (event.position - start).magnitude() > CLICK_SLOP)
                {
                    press.set(None);
                }
                if target_at(&hitbox, &layout, &targets, event.position, window) != hovered {
                    window.refresh();
                }
            }
        });
        window.on_mouse_event({
            let (hitbox, layout, targets, press, activate) = (
                hitbox.clone(),
                layout.clone(),
                self.targets.clone(),
                selection.press.clone(),
                activate.clone(),
            );
            move |event: &MouseUpEvent, phase, window, cx| {
                if !phase.bubble() || event.button != MouseButton::Left {
                    return;
                }
                let Some((target, start)) = press.take() else {
                    return;
                };
                if (event.position - start).magnitude() > CLICK_SLOP
                    || target_at(&hitbox, &layout, &targets, event.position, window) != Some(target)
                    || !TextSelection::selected_text(window, cx).is_empty()
                {
                    return;
                }
                TextSelection::end(window, cx);
                cx.stop_propagation();
                activate(target, window, cx);
            }
        });
    }
}

fn range_bounds(
    layout: &TextLayout,
    visible: &str,
    range: &Range<usize>,
) -> Option<impl Iterator<Item = Bounds<Pixels>> + use<>> {
    let first = visible.get(range.start..)?.chars().next()?;
    let leading = layout.position_for_index(range.start)?;
    let trailing = layout.position_for_index(range.start + first.len_utf8())?;
    let end = layout.position_for_index(range.end.min(visible.len()))?;
    let bounds = layout.bounds();
    let height = layout.line_height();
    if height <= px(0.) {
        return None;
    }
    let start = if first != '\n' && trailing.y > leading.y {
        point(bounds.left(), trailing.y)
    } else {
        leading
    };
    Some(row_bounds(start, end, bounds, height))
}

fn row_bounds(
    start: Point<Pixels>,
    end: Point<Pixels>,
    bounds: Bounds<Pixels>,
    height: Pixels,
) -> impl Iterator<Item = Bounds<Pixels>> {
    let last = ((end.y - start.y) / height).round() as usize;
    (0..=last).map(move |row| {
        let left = if row == 0 { start.x } else { bounds.left() };
        let right = if row == last { end.x } else { bounds.right() };
        let top = if row == last {
            end.y
        } else {
            start.y + height * row as f32
        };
        Bounds::new(point(left, top), size(right - left, height))
    })
}

fn target_at(
    hitbox: &Hitbox,
    layout: &TextLayout,
    targets: &[Range<usize>],
    position: Point<Pixels>,
    window: &Window,
) -> Option<usize> {
    if !hitbox.is_hovered(window) {
        return None;
    }
    let index = layout.index_for_position(position).ok()?;
    targets.iter().position(|range| range.contains(&index))
}

impl Element for TextElement {
    type RequestLayoutState = Selection;
    type PrepaintState = (Hitbox, Vec<AnyElement>);

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn a11y_role(&self) -> Option<gpui_kit::accesskit::Role> {
        Some(gpui_kit::accesskit::Role::Label)
    }

    fn write_a11y_info(&self, node: &mut gpui_kit::accesskit::Node) {
        node.set_value(self.copy_range(0..self.text.len()));
    }

    fn request_layout(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Selection) {
        let selection =
            window.with_optional_element_state(id, |state: Option<Option<Selection>>, window| {
                let has_id = state.is_some();
                let selection = state.flatten().unwrap_or_else(|| {
                    let handle = TextSelectionHandle::new(self.text.clone(), cx);
                    let text = Rc::new(RefCell::new(String::new()));
                    let copied = text.clone();
                    handle.copy_with(move |_| copied.borrow().clone(), cx);
                    Selection {
                        _refresh: Rc::new(handle.refresh_window_on_change(window, cx)),
                        handle,
                        text,
                        press: Rc::default(),
                        focus: Rc::default(),
                    }
                });
                (selection.clone(), has_id.then_some(selection))
            });
        (self.styled.request_layout(id, inspector, window, cx).0, selection)
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        selection: &mut Selection,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        self.styled.prepaint(id, inspector, bounds, &mut (), window, cx);
        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
        let registration = TextSelectionRegistration::new(hitbox.clone(), bounds)
            .with_text_bounds(vec![bounds])
            .with_rendered_element(&selection.handle, window, cx);
        selection.handle.register(registration, window, cx);
        let clip = window.content_mask().bounds;
        let palette = self.palette;
        let layout = self.styled.layout();
        let visible_text = layout.text();
        let mut overlays = self
            .images
            .iter()
            .filter_map(|image| {
                let bounds = image.bounds(layout, &visible_text)?;
                let visible = bounds.intersect(&clip);
                if visible.size.width <= px(0.) || visible.size.height <= px(0.) {
                    return None;
                }
                let (mut element, bounds) = match &image.source {
                    ImageSource::Icon(name) => (
                        Icon::new(*name)
                            .size(image.size)
                            .text_color(rgb(palette.accent))
                            .into_any_element(),
                        bounds,
                    ),
                    ImageSource::Emote(source) => {
                        let mut element = div()
                            .id(("inline-emote", image.offset))
                            .size(image.size)
                            .child(super::emote::inline_image("picture", source.clone()));
                        if self.show_tooltips
                            && let Some(tooltip) = image.tooltip.clone()
                        {
                            element =
                                element.managed_tooltip(move |window, cx| tooltip(palette, window, cx));
                        }
                        (element.into_any_element(), bounds)
                    }
                    _ if self.show_tooltips => {
                        let tooltip = image.tooltip.clone()?;
                        let hover = div()
                            .id(("inline-image", image.offset))
                            .w(visible.size.width)
                            .h(visible.size.height)
                            .managed_tooltip(move |window, cx| tooltip(palette, window, cx));
                        (hover.into_any_element(), visible)
                    }
                    _ => return None,
                };
                element.prepaint_as_root(
                    bounds.origin,
                    bounds.size.map(AvailableSpace::Definite),
                    window,
                    cx,
                );
                Some(element)
            })
            .collect();
        self.prepaint_targets(selection, &visible_text, &mut overlays, window, cx);
        (hitbox, overlays)
    }

    fn paint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        selection: &mut Selection,
        (hitbox, overlays): &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let layout = self.styled.layout();
        let projection = selection
            .handle
            .update_runs(&[TextSelectionRun::new(self.text.clone(), layout.clone(), bounds)], cx);
        let range = projection.ranges().first().and_then(Clone::clone);
        *selection.text.borrow_mut() =
            range.clone().map_or_else(String::new, |range| self.copy_range(range));
        if let Some(range) = range
            && let Some(lines) = range_bounds(layout, &self.text, &range)
        {
            for line in lines.filter(|line| line.size.width > px(0.)) {
                window.paint_quad(quad(
                    line,
                    px(0.),
                    rgb(self.palette.selection),
                    px(0.),
                    transparent_black(),
                    gpui_kit::BorderStyle::Solid,
                ));
            }
        }
        self.styled.paint(id, inspector, bounds, &mut (), &mut (), window, cx);
        let clip = window.content_mask().bounds;
        let layout = self.styled.layout();
        let visible = layout.text();
        for image in &self.images {
            let Some(bounds) = image.bounds(layout, &visible).filter(|bounds| bounds.intersects(&clip))
            else {
                continue;
            };
            let loaded = match &image.source {
                ImageSource::Url(url) => load_contained_image(url, bounds.size, window, cx),
                ImageSource::Loaded(image) => Some(image.clone()),
                ImageSource::Icon(_) | ImageSource::Emote(_) => continue,
            };
            if let Some(image) = loaded {
                let image_bounds = ObjectFit::Contain.get_bounds(bounds, image.size(0));
                super::ImageCache::paint(bounds, image_bounds, px(0.), image, window, cx);
            }
        }
        if !self.targets.is_empty() {
            self.paint_targets(hitbox, selection, window);
        }
        for element in overlays {
            element.paint(window, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dragging_across_lines_copies_only_the_selected_prefix_of_the_last_line() {
        use gpui_kit::{Context, Modifiers, Render, TestAppContext, TestDispatcher, component::Root};

        struct Message;

        impl Render for Message {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().w(px(55.)).whitespace_normal().line_height(px(22.4)).child(
                    InlineText::new("message", "一二三四五六七八九十".into(), Palette::LIGHT)
                        .on_activate(vec![0..6, 9..15], |_, _, _| {})
                        .build(),
                )
            }
        }

        let mut app = TestAppContext::build(TestDispatcher::new(0), None);
        app.update(gpui_kit::init);
        let (_, cx) = app.add_window_view(|window, cx| {
            let view = cx.new(|_| Message);
            Root::new(view, window, cx)
        });
        cx.run_until_parked();
        let start = point(px(1.), px(10.));
        let end = point(px(18.), px(33.));
        for (from, to) in [(start, end), (end, start)] {
            cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
            cx.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::default());
            cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
            cx.run_until_parked();
            let copied = cx.update(TextSelection::selected_text);
            assert_eq!(copied, "一二三四五六七");
        }
    }

    #[test]
    fn multiline_highlight_stops_at_the_last_character_with_fractional_line_heights() {
        let bounds = Bounds::new(point(px(10.), px(0.)), size(px(300.), px(200.)));
        let height = px(22.4);
        for rows in [0, 1, 2, 7] {
            let start = point(px(35.), px(11.3));
            let end = point(px(80.), start.y + height * rows as f32);
            let lines = row_bounds(start, end, bounds, height).collect::<Vec<_>>();
            assert_eq!(lines.len(), rows + 1);
            assert_eq!(lines[0].left(), start.x);
            assert!(lines[..rows].iter().all(|line| line.right() == bounds.right()));
            assert_eq!(lines[rows].top_right(), end);
            assert_eq!(lines[rows].left(), if rows == 0 { start.x } else { bounds.left() });
        }
    }

    #[test]
    fn an_inline_emote_requests_animation_only_when_motion_is_allowed() {
        use gpui_kit::{Context, Render, TestAppContext, TestDispatcher};
        use image::{Frame, RgbaImage, Delay};

        struct Message(Arc<RenderImage>);

        impl Render for Message {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let frames = self.0.clone();
                let source =
                    gpui_kit::ImageSource::Custom(Arc::new(move |_, _| Some(Ok(frames.clone()))));
                let emote =
                    InlineImage::new(0, ImageSource::Emote(source), px(20.), px(1.)).copy_as("[表情]");
                div().line_height(px(24.)).child(
                    InlineText::new("message", INLINE_OBJECT.to_string().into(), Palette::LIGHT)
                        .images(vec![emote], false)
                        .build(),
                )
            }
        }

        let frame = || Frame::from_parts(RgbaImage::new(1, 1), 0, 0, Delay::from_numer_denom_ms(80, 1));
        for reduced in [false, true] {
            let mut app = TestAppContext::build(TestDispatcher::new(0), None);
            app.update(|cx| cx.set_reduce_motion(reduced));
            let (_, cx) = app.add_window_view(|_, _| {
                Message(Arc::new(RenderImage::new(smallvec::smallvec![frame(), frame()])))
            });
            cx.update(|window, _| window.activate_window());
            cx.run_until_parked();
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
            let requests = cx.update(|window, cx| window.simulate_next_frame(cx));
            assert_eq!(requests > 0, !reduced);
        }
    }

    #[test]
    fn copying_through_inline_objects_preserves_emote_tokens_and_omits_decorative_icons() {
        let text: SharedString = format!("前{INLINE_OBJECT}后{INLINE_OBJECT}标题").into();
        let emote = InlineImage::new("前".len(), ImageSource::Url("emoji".into()), px(20.), px(1.))
            .copy_as("[表情]");
        let icon = InlineImage::new(
            "前后".len() + INLINE_OBJECT.len_utf8(),
            ImageSource::Icon(IconName::CirclePlay),
            px(14.),
            px(1.),
        );
        let text = TextElement {
            id: "inline-test".into(),
            styled: StyledText::new(text.clone()),
            text,
            images: vec![emote, icon],
            show_tooltips: false,
            targets: Rc::default(),
            activate: None,
            previews: BTreeMap::new(),
            palette: Palette::LIGHT,
        };
        assert_eq!(text.copy_range("前".len()..text.text.len()), "[表情]后标题");
    }
}
