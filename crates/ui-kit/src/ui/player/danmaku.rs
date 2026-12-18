mod advanced;
mod color;
mod counter;
mod hover;
#[cfg(target_os = "macos")]
mod raster;

use std::{
    cell::RefCell,
    collections::VecDeque,
    num::{NonZeroU32, NonZeroU64},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use app_core::danmaku::{
    Advanced, Mode, Part,
    mask::{Coverage, Segment},
};
use gpui_kit::{
    AnyElement, App, Bounds, ContentMask, Context, Entity, EntityId, Font, FontWeight, Hsla,
    IntoElement, LineLayout, ObjectFit, RenderImage, ParentElement, Pixels, Point, Rgba, Size, Styled,
    TextRun, View, Window, canvas, div, point, px, quad, rgb, size,
};
use media_core::danmaku::Clock;
use smallvec::SmallVec;

use advanced::AdvancedText;
use counter::Counter;
use hover::Interaction;
use crate::ui::{Palette, emote};

const POSITION_TOLERANCE: f64 = 0.15;
const PRELOAD_LEAD: f64 = 2.;
const MAX_PREPARED_ADVANCED: usize = 64;

pub const HOVER_HEIGHT: Pixels = px(30.);

pub type JumpAction = Rc<dyn Fn(NonZeroU64, u64, &mut Window, &mut App)>;
pub type HoverActions = Rc<dyn Fn(NonZeroU64, &App) -> Option<AnyElement>>;

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Occurrence {
    pub id: NonZeroU64,
    pub delay: Duration,
}

#[derive(Clone, PartialEq)]
pub struct Cue {
    pub occurrences: SmallVec<[Occurrence; 1]>,
    pub position: f64,
    pub mode: Mode,
    pub font_size: Option<NonZeroU32>,
    pub color: u32,
    pub colorful: bool,
    pub parts: SmallVec<[Part; 1]>,
    pub advanced: Option<Arc<Advanced>>,
    pub own: bool,
}

#[derive(Clone, Copy, PartialEq)]
pub struct Style {
    pub font_size: f32,
    pub font_weight: u16,
    pub outline: f32,
    pub line_height: f32,
    pub opacity: f32,
    pub area: f32,
    pub scroll_duration: f32,
    pub fixed_duration: f32,
    pub massive: bool,
    pub fixed_to_scroll: bool,
    pub fixed_speed: bool,
}

#[derive(Default)]
pub struct Overlay {
    state: Rc<RefCell<State>>,
}

#[derive(Default)]
struct State {
    clock: Clock,
    paints: super::statistics::PaintRate,
    next_paint: Option<f64>,
    seek_revision: u64,
    layout: Option<Layout>,
    interaction: Interaction,
}

pub struct VideoInteraction {
    pub actions: HoverActions,
    pub jump: JumpAction,
}

pub enum Timeline {
    Video {
        duration: f64,
        picture: Size<Pixels>,
        seek_revision: u64,
        interaction: Option<VideoInteraction>,
        mask: Option<VideoMask>,
    },
    Live(Instant),
}

pub struct VideoOverlay {
    pub overlay: Entity<Overlay>,
    pub cues: Arc<Vec<Cue>>,
    pub style: Style,
    pub timeline: Timeline,
}

impl View for VideoOverlay {
    fn entity_id(&self) -> Option<EntityId> {
        Some(self.overlay.entity_id())
    }

    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        self.overlay.read(cx).element(self.cues, self.style, self.timeline)
    }
}

pub struct VideoMask {
    pub segments: [Option<Arc<Segment>>; 2],
    pub rotation: u16,
}

impl VideoMask {
    fn at(
        &self,
        position: f64,
        viewport: Bounds<Pixels>,
        picture: Size<Pixels>,
    ) -> Option<VisibleMask<'_>> {
        if picture.width <= px(0.) || picture.height <= px(0.) {
            return None;
        }
        let position = Duration::try_from_secs_f64(position).ok()?;
        let coverage = self
            .segments
            .iter()
            .flatten()
            .find_map(|segment| segment.at(position))?;
        Some(VisibleMask {
            coverage,
            picture: Bounds::centered_at(viewport.center(), picture),
            viewport,
            rotation: self.rotation,
        })
    }
}

struct VisibleMask<'a> {
    coverage: &'a Coverage,
    picture: Bounds<Pixels>,
    viewport: Bounds<Pixels>,
    rotation: u16,
}

impl VisibleMask<'_> {
    fn overlaps(&self, text: Bounds<Pixels>) -> bool {
        let text = text.intersect(&self.viewport);
        if text.size.width <= px(0.) || text.size.height <= px(0.) {
            return false;
        }
        let x = |point| (point - self.picture.left()) / self.picture.size.width;
        let y = |point| (point - self.picture.top()) / self.picture.size.height;
        let (left, top, right, bottom) =
            (x(text.left()), y(text.top()), x(text.right()), y(text.bottom()));
        let area = match self.rotation {
            90 => [top, 1. - right, bottom, 1. - left],
            180 => [1. - right, 1. - bottom, 1. - left, 1. - top],
            270 => [1. - bottom, left, 1. - top, right],
            _ => [left, top, right, bottom],
        };
        self.coverage.overlaps(area)
    }
}

impl Overlay {
    pub fn fps(&self) -> Option<f64> {
        self.state.borrow().paints.fps()
    }

    pub fn set_video_clock(&self, clock: Clock, window: &mut Window, cx: &mut Context<Self>) {
        let mut state = self.state.borrow_mut();
        if state.clock == clock && clock.position(Instant::now()).is_none_or(|(_, moving)| !moving) {
            return;
        }
        state.clock = clock;
        if state.next_paint.is_some_and(|next| {
            clock
                .position(Instant::now())
                .is_some_and(|(position, _)| position >= next)
        }) {
            state.next_paint = None;
            if !window.repaint_region(cx.entity_id()) {
                cx.notify();
            }
        }
    }

    pub fn clear(&self) {
        let mut state = self.state.borrow_mut();
        state.layout = None;
        state.next_paint = None;
        state.interaction.clear();
        state.paints = Default::default();
    }

    pub fn clear_hover(&self) {
        self.state.borrow_mut().interaction.clear();
    }

    pub fn is_hovering(&self, id: NonZeroU64) -> bool {
        self.state
            .borrow()
            .interaction
            .hover
            .is_some_and(|hover| hover.id == id)
    }

    pub fn element(
        &self,
        cues: Arc<Vec<Cue>>,
        style: Style,
        timeline: Timeline,
    ) -> impl IntoElement + use<> {
        let state = self.state.clone();
        let duration = match &timeline {
            Timeline::Video { duration, .. } => *duration,
            Timeline::Live(_) => 0.,
        };
        let callbacks = match &timeline {
            Timeline::Video { interaction, .. } => interaction.as_ref(),
            Timeline::Live(_) => None,
        };
        let interactive = callbacks.is_some();
        let jump = callbacks.map(|callbacks| callbacks.jump.clone());
        let controls =
            callbacks.map(|callbacks| hover::controls(self.state.clone(), callbacks.actions.clone()));
        let hitbox_state = state.clone();
        let content = canvas(
            move |bounds, window, _| {
                interactive.then(|| hitbox_state.borrow_mut().interaction.prepaint(bounds, window))
            },
            move |bounds, hitbox, window, cx| {
                if !window.is_visible() || bounds.intersect(&window.content_mask().bounds).is_empty() {
                    let mut state = state.borrow_mut();
                    state.layout = None;
                    state.interaction.clear();
                    return;
                }
                let font = Font {
                    weight: FontWeight(f32::from(style.font_weight)),
                    ..window.text_style().font()
                };
                let painting = state.clone();
                window.paint_region(bounds, cx, move |window, cx| {
                    let mut frame = painting.borrow_mut();
                    let State {
                        clock,
                        paints,
                        next_paint,
                        seek_revision: current_revision,
                        layout,
                        interaction,
                    } = &mut *frame;
                    if cues.is_empty()
                        || style.opacity <= 0.
                        || bounds.size.width <= px(0.)
                        || bounds.size.height <= px(0.)
                    {
                        *layout = None;
                        interaction.clear();
                        return false;
                    }

                    let frame_time = window.frame_time();
                    let (position, moving, mask, stabilize_scrolling, regular_size) = match timeline {
                        Timeline::Live(start) => (
                            frame_time.saturating_duration_since(start).as_secs_f64(),
                            true,
                            None,
                            false,
                            bounds.size,
                        ),
                        Timeline::Video { picture, seek_revision, ref mask, .. } => {
                            if *current_revision != seek_revision {
                                *current_revision = seek_revision;
                                *layout = None;
                                interaction.clear();
                            }
                            let Some((position, moving)) = clock.position(frame_time) else {
                                interaction.clear();
                                return false;
                            };
                            let mask = mask.as_ref().and_then(|mask| mask.at(position, bounds, picture));
                            let regular_size = size(
                                picture.width.min(bounds.size.width),
                                picture.height.min(bounds.size.height),
                            );
                            (position, moving, mask, true, regular_size)
                        }
                    };

                    let scale = window.scale_factor();
                    if layout.as_ref().is_none_or(|layout| {
                        layout.size != regular_size
                            || layout.scale != scale
                            || Style { opacity: style.opacity, ..layout.style } != style
                            || layout.font != font
                            || layout.duration != duration
                    }) {
                        *layout = Some(Layout::new(
                            cues.clone(),
                            style,
                            regular_size,
                            font.clone(),
                            duration,
                            scale,
                        ));
                        interaction.clear();
                    }
                    let Some(layout) = layout.as_mut() else {
                        return false;
                    };
                    if !Arc::ptr_eq(&layout.cues, &cues) {
                        layout.update_cues(cues.clone());
                    }
                    let hover = interaction.hover.filter(|_| interactive);
                    layout.update(position, hover.map(|hover| hover.id), window, cx);
                    let has_animation = layout.has_animation();
                    let animate = moving && has_animation;
                    let mut held = None;
                    if interactive {
                        interaction.begin_frame();
                    }
                    for item in layout.draw_cues(bounds, stabilize_scrolling) {
                        if hover.is_some_and(|hover| item.id == Some(hover.id)) {
                            held = Some(item);
                        } else {
                            item.paint(
                                bounds,
                                mask.as_ref(),
                                (interactive && (!animate || item.near_pointer(window)))
                                    .then_some(&mut *interaction),
                                window,
                                cx,
                            );
                        }
                    }
                    #[cfg(target_os = "macos")]
                    if let Some(Some(face)) = layout.raster.get() {
                        face.paint_upcoming(&layout.cues, window);
                    }
                    if let Some(item) = &held {
                        item.paint(
                            bounds,
                            mask.as_ref(),
                            interactive.then_some(&mut *interaction),
                            window,
                            cx,
                        );
                    }

                    if animate {
                        paints.record(frame_time);
                    }
                    *next_paint = match timeline {
                        Timeline::Video { .. } if !moving && has_animation => Some(position),
                        Timeline::Video { .. } if !has_animation => layout.next_visual_change(),
                        _ => None,
                    };
                    let changed = hitbox.clone().is_some_and(|hitbox| {
                        interaction.finish_frame(hover, held.is_some(), hitbox, window)
                    });
                    if changed {
                        window.request_animation_frame();
                    }
                    animate && !changed
                });
                if let Some(jump) = jump {
                    hover::listen(state, jump, window);
                }
            },
        );
        div()
            .size_full()
            .relative()
            .child(div().size_full().opacity(style.opacity).child(content.size_full()))
            .children(controls)
    }
}

struct Layout {
    #[cfg(target_os = "macos")]
    raster: std::cell::OnceCell<Option<raster::Face>>,
    cues: Arc<Vec<Cue>>,
    size: Size<Pixels>,
    style: Style,
    font: Font,
    duration: f64,
    position: f64,
    next: usize,
    warmed: usize,
    prepared: VecDeque<(usize, Option<AdvancedText>)>,
    scale: f32,
    animating_content: bool,
    active: Vec<Item>,
    advanced: Vec<AdvancedEntry>,
}

impl Layout {
    fn new(
        cues: Arc<Vec<Cue>>,
        style: Style,
        size: Size<Pixels>,
        font: Font,
        duration: f64,
        scale: f32,
    ) -> Self {
        Self {
            cues,
            size,
            style,
            font,
            duration,
            #[cfg(target_os = "macos")]
            raster: Default::default(),
            position: f64::NEG_INFINITY,
            next: 0,
            warmed: 0,
            prepared: VecDeque::new(),
            scale,
            animating_content: false,
            active: Vec::new(),
            advanced: Vec::new(),
        }
    }

    fn history(&self) -> f64 {
        let cycles = if self.style.fixed_speed { 10. } else { 2. };
        f64::from(self.style.scroll_duration * cycles).max(f64::from(self.style.fixed_duration) * 2.)
    }

    fn update_cues(&mut self, cues: Arc<Vec<Cue>>) {
        let mut from = self.position - self.history();
        if let Some(item) = self.active.first() {
            from = from.min(item.motion.start);
        }
        for entry in &self.advanced {
            from = from.min(entry.start);
        }
        let old = self.cues.partition_point(|cue| cue.position < from);
        let new = cues.partition_point(|cue| cue.position < from);
        let new_next = cues.partition_point(|cue| cue.position <= self.position);
        if self.cues.get(old..self.next) == Some(&cues[new..new_next]) {
            self.next = new_next;
        } else {
            self.position = f64::NEG_INFINITY;
        }
        self.warmed = 0;
        self.prepared.clear();
        #[cfg(target_os = "macos")]
        if let Some(Some(face)) = self.raster.get_mut() {
            face.reset();
        }
        self.cues = cues;
    }

    fn advance(&mut self, position: f64, hovered: Option<NonZeroU64>) -> std::ops::Range<usize> {
        let distance = position - self.position;
        let mut start = self.next;
        if !self.position.is_finite()
            || distance < -POSITION_TOLERANCE
            || (distance > self.history() && hovered.is_none() && !self.has_paused_cue())
        {
            #[cfg(target_os = "macos")]
            if let Some(Some(face)) = self.raster.get_mut() {
                face.reset();
            }
            self.active.clear();
            self.advanced.clear();
            self.warmed = 0;
            self.prepared.clear();
            let from = position - self.history();
            self.next = self.cues.partition_point(|cue| cue.position < from);
            start = 0;
        }
        let held = |id| hovered.is_some() && hovered == id;
        for item in &mut self.active {
            item.motion.time.sync(held(item.id), self.position, position);
        }
        self.advanced.retain_mut(|entry| {
            entry.time.sync(held(entry.id), self.position, position);
            entry.time.position(position) < entry.start + entry.motion.duration
        });
        self.position = position;
        let upcoming = &self.cues[self.next..];
        let mut end = self.next;
        if upcoming.first().is_some_and(|cue| cue.position <= position) {
            end += upcoming.partition_point(|cue| cue.position <= position);
        }
        start..end
    }

    fn has_paused_cue(&self) -> bool {
        self.active.iter().any(|item| item.motion.time.paused())
            || self.advanced.iter().any(|entry| entry.time.paused())
    }

    fn update(&mut self, position: f64, hovered: Option<NonZeroU64>, window: &mut Window, cx: &mut App) {
        let pending = self.advance(position, hovered);
        let end = pending.end;
        let previous_count = self.advanced.len();
        #[cfg(target_os = "macos")]
        let keep_since = self
            .raster
            .get()
            .and_then(Option::as_ref)
            .map_or(position, |face| face.keep_since(position) - POSITION_TOLERANCE);
        #[cfg(not(target_os = "macos"))]
        let keep_since = position;
        for index in pending {
            let cue = &self.cues[index];
            if let Some(motion) = &cue.advanced {
                let prepared = self.prepared.pop_front_if(|(at, _)| *at == index);
                if position < cue.position + motion.duration {
                    let text = prepared
                        .and_then(|(_, text)| text)
                        .unwrap_or_else(|| AdvancedText::new(cue, motion, &self.font, window, cx));
                    self.advanced.push(AdvancedEntry {
                        id: cue.occurrences.first().map(|entry| entry.id),
                        start: cue.position,
                        motion: motion.clone(),
                        time: CueTime::default(),
                        text,
                    });
                }
                continue;
            }
            if index < self.next {
                continue;
            }
            let Some(mut item) = self.regular(index, window) else {
                continue;
            };
            let cue = &self.cues[index];
            self.active
                .retain(|item| item.motion.expires() > cue.position.min(keep_since));
            if choose_lane(&mut item.motion, self.active.iter(), self.size.height, self.style, cue.own) {
                if cue.own && !self.style.massive {
                    self.active.retain(|other| {
                        other.motion.time.paused() || !item.motion.overlaps(&other.motion)
                    });
                }
                #[cfg(target_os = "macos")]
                if matches!(item.text.bitmap, raster::Bitmap::Native)
                    && item.motion.expires() > position
                    && let Some(Some(face)) = self.raster.get()
                    && face.matches(&item.text, &cue.parts)
                {
                    item.text.bitmap = raster::Bitmap::Pending;
                }
                self.active.push(item);
            }
        }
        if previous_count != self.advanced.len() {
            self.advanced.sort_by_key(|entry| entry.motion.layer);
        }
        self.next = self.next.max(end);
        self.active
            .retain(|item| item.motion.expires() > (position - POSITION_TOLERANCE).min(keep_since));

        #[cfg(target_os = "macos")]
        self.prepare_bitmaps(window);
        self.animating_content = false;
        let mut counter_accent = None;
        for item in &mut self.active {
            if item.motion.time.paused() || position >= item.motion.expires() {
                continue;
            }
            let position = item.motion.time.position(position);
            if let Some(counter) = &mut item.text.counter {
                let accent = *counter_accent
                    .get_or_insert_with(|| rgb(Palette::current(window, cx).player().accent));
                self.animating_content |= counter.update(position, cx.reduce_motion(), accent);
            }
            for part in &mut item.text.parts {
                if let Some(emote) = &mut part.emote {
                    let elapsed = Duration::from_secs_f64((position - item.motion.start).max(0.));
                    self.animating_content |= emote.update(elapsed, window, cx, emote::load);
                }
            }
        }
        self.preload(window, cx);
    }

    fn regular(&mut self, index: usize, window: &Window) -> Option<Item> {
        #[cfg(target_os = "macos")]
        {
            self.raster.get_or_init(|| raster::Face::new(&self.font));
            if let Some(Some(face)) = self.raster.get_mut()
                && let Some(item) = face.take(index)
            {
                return Some(item);
            }
        }
        Item::new(
            &self.cues[index],
            self.style,
            self.duration,
            &self.font,
            self.size.width,
            window,
        )
    }

    fn preload(&mut self, window: &mut Window, cx: &mut App) {
        let until = self.position + PRELOAD_LEAD;
        self.warmed = self.warmed.max(self.next);
        while let Some(cue) = self.cues.get(self.warmed).filter(|cue| cue.position <= until) {
            if cue.advanced.is_some() && self.prepared.len() < MAX_PREPARED_ADVANCED {
                self.prepared.push_back((self.warmed, None));
            }
            for part in &cue.parts {
                if let Part::Emote { url, .. } = part {
                    emote::warm(url, cx);
                }
            }
            self.warmed += 1;
        }
        if self.prepared.back().is_none_or(|(_, text)| text.is_some()) {
            return;
        }
        let pending = self.prepared.partition_point(|(_, text)| text.is_some());
        let (index, slot) = &mut self.prepared[pending];
        let cue = &self.cues[*index];
        if let Some(motion) = &cue.advanced {
            let text = AdvancedText::new(cue, motion, &self.font, window, cx);
            *slot = Some(text);
        }
        self.animating_content |= pending + 1 < self.prepared.len();
    }

    fn draw_cues(
        &self,
        viewport: Bounds<Pixels>,
        stabilize_scrolling: bool,
    ) -> impl Iterator<Item = DrawCue<'_>> {
        let position = self.position;
        let regular_viewport = Bounds::centered_at(viewport.center(), self.size);
        let regular = self.active.iter().filter_map(move |item| {
            let motion = &item.motion;
            let visible = position >= motion.start && position < motion.expires();
            if !visible && !item.text.has_bitmap() {
                return None;
            }
            Some(DrawCue {
                id: item.id.filter(|_| visible),
                placement: Placement {
                    origin: regular_viewport.origin + point(px(motion.x(position) as f32), px(motion.y)),
                    opacity: if visible { 1. } else { 0. },
                },
                text: DrawText::Regular {
                    viewport: regular_viewport,
                    text: &item.text,
                    stable_glyphs: stabilize_scrolling && motion.velocity != 0.,
                },
            })
        });
        let advanced = self.advanced.iter().filter_map(move |item| {
            let elapsed = item.time.position(position) - item.start;
            if elapsed < 0. {
                return None;
            }
            let ([x, y], opacity) = item.motion.sample(
                elapsed,
                [viewport.size.width.into(), viewport.size.height.into()],
                item.text.extent(),
            );
            Some(DrawCue {
                id: item.id,
                placement: Placement {
                    origin: viewport.origin + point(px(x), px(y)),
                    opacity,
                },
                text: DrawText::Advanced(&item.text),
            })
        });
        regular.chain(advanced)
    }

    fn next_visual_change(&self) -> Option<f64> {
        self.cues
            .get(self.next)
            .map(|cue| cue.position)
            .into_iter()
            .chain(self.cues.get(self.warmed).map(|cue| cue.position - PRELOAD_LEAD))
            .chain(self.active.iter().map(|item| item.motion.expires()))
            .chain(self.advanced.iter().map(|item| {
                let elapsed = item.time.position(self.position) - item.start;
                let next = item
                    .motion
                    .movement_start()
                    .filter(|start| *start > elapsed)
                    .unwrap_or(item.motion.duration);
                item.time.deadline(item.start + next)
            }))
            .chain(self.active.iter().filter_map(|item| {
                Some(item.motion.time.deadline(item.text.counter.as_ref()?.next_change()?))
            }))
            .filter(|next| next.is_finite() && *next > self.position)
            .reduce(f64::min)
    }

    fn has_animation(&self) -> bool {
        self.animating_content
            || self.active.iter().any(|item| {
                item.motion.velocity != 0.
                    && !item.motion.time.paused()
                    && item.motion.expires() > self.position
            })
            || self.advanced.iter().any(|item| {
                !item.time.paused()
                    && item.motion.animating(item.time.position(self.position) - item.start)
            })
            || self
                .cues
                .get(self.next)
                .is_some_and(|cue| cue.position - self.position < 0.2)
    }
}

struct Item {
    id: Option<NonZeroU64>,
    text: Text,
    motion: Motion,
}

impl Item {
    fn new(
        cue: &Cue,
        style: Style,
        duration: f64,
        font: &Font,
        width: Pixels,
        window: &Window,
    ) -> Option<Self> {
        let mode = match cue.mode {
            Mode::Top | Mode::Bottom if style.fixed_to_scroll => Mode::Scroll,
            Mode::Top | Mode::Bottom | Mode::Scroll | Mode::Reverse => cue.mode,
            Mode::Advanced | Mode::Other(_) => return None,
        };
        let font_size = cue_size(cue, style);
        let mut text = Text::regular(cue, font_size, style.outline, duration, |text, size| {
            shape(text, size, font, window)
        });
        if cue.occurrences.len() > 1 {
            let counter_font = Font {
                features: crate::ui::tabular_numbers(),
                weight: FontWeight::MEDIUM,
                ..font.clone()
            };
            text.add_counter(cue, font_size, |label, size| shape(label, size, &counter_font, window));
        }
        let motion = Motion::new(cue.position, mode, &text, width, style);
        if let Some(counter) = &mut text.counter {
            counter.fit_duration(motion.start, motion.end);
        }
        Some(Self {
            id: cue.occurrences.first().map(|entry| entry.id),
            text,
            motion,
        })
    }
}

#[derive(Clone, Copy)]
struct Placement {
    origin: Point<Pixels>,
    opacity: f32,
}

struct DrawCue<'a> {
    id: Option<NonZeroU64>,
    placement: Placement,
    text: DrawText<'a>,
}

enum DrawText<'a> {
    Regular {
        viewport: Bounds<Pixels>,
        text: &'a Text,
        stable_glyphs: bool,
    },
    Advanced(&'a AdvancedText),
}

impl DrawCue<'_> {
    fn near_pointer(&self, window: &Window) -> bool {
        let DrawText::Regular { text, stable_glyphs: true, .. } = self.text else {
            return true;
        };
        text.bounds(self.placement.origin)
            .dilate(text.height)
            .contains(&window.mouse_position())
    }

    fn paint(
        &self,
        viewport: Bounds<Pixels>,
        mask: Option<&VisibleMask<'_>>,
        interaction: Option<&mut Interaction>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Placement { origin, opacity } = self.placement;
        let text_bounds = match self.text {
            DrawText::Regular { viewport, text, .. } => {
                if opacity <= 0.
                    || origin.x >= viewport.right()
                    || origin.x + text.width <= viewport.left()
                    || origin.y >= viewport.bottom()
                    || origin.y + text.height <= viewport.top()
                {
                    #[cfg(target_os = "macos")]
                    if let raster::Bitmap::Visible(line) = &text.bitmap {
                        line.park(window);
                    }
                    return;
                }
                text.bounds(origin)
            }
            DrawText::Advanced(_) if opacity <= 0. => return,
            DrawText::Advanced(text) => text.bounds(origin),
        };
        if mask.is_some_and(|mask| mask.overlaps(text_bounds)) {
            #[cfg(target_os = "macos")]
            if let DrawText::Regular { text, .. } = self.text
                && let raster::Bitmap::Visible(line) = &text.bitmap
            {
                line.park(window);
            }
            return;
        }
        let mut paint = |window: &mut Window| match self.text {
            DrawText::Regular { viewport: bounds, text, stable_glyphs } => {
                window.with_content_mask(
                    (bounds != viewport).then_some(ContentMask { bounds }),
                    |window| text.paint(origin, opacity, stable_glyphs, window),
                );
            }
            DrawText::Advanced(text) => text.paint(origin, opacity, window, cx),
        };
        if let Some(interaction) = interaction {
            let target = match self.text {
                DrawText::Regular { text, .. } => text.jump.as_ref().map(|jump| jump.seconds),
                DrawText::Advanced(_) => None,
            };
            interaction.record(self.id, target, window, paint);
        } else {
            paint(window);
        }
    }
}

#[derive(Default)]
struct CueTime {
    delay: f64,
    paused_at: Option<f64>,
}

impl CueTime {
    fn sync(&mut self, hovered: bool, previous: f64, position: f64) {
        if hovered {
            self.paused_at.get_or_insert(previous - self.delay);
        } else if let Some(paused_at) = self.paused_at.take() {
            self.delay = position - paused_at;
        }
    }

    fn paused(&self) -> bool {
        self.paused_at.is_some()
    }

    fn position(&self, position: f64) -> f64 {
        self.paused_at.unwrap_or(position - self.delay)
    }

    fn deadline(&self, position: f64) -> f64 {
        if self.paused() {
            f64::INFINITY
        } else {
            position + self.delay
        }
    }
}

struct Motion {
    time: CueTime,
    mode: Mode,
    start: f64,
    end: f64,
    left: f64,
    velocity: f64,
    width: f64,
    y: f32,
    height: f32,
}

impl Motion {
    fn new(start: f64, mode: Mode, text: &Text, viewport: Pixels, style: Style) -> Self {
        let viewport = f64::from(viewport);
        let width = f64::from(text.width);
        let mut duration = f64::from(style.scroll_duration).max(0.01);
        let distance = viewport + width;
        let speed = if style.fixed_speed { viewport } else { distance } / duration;
        let (left, velocity) = match mode {
            Mode::Scroll => (viewport, -speed),
            Mode::Reverse => (-width, speed),
            _ => ((viewport - width) / 2., 0.),
        };
        if velocity == 0. {
            duration = f64::from(style.fixed_duration).max(0.01);
        } else {
            duration = distance / speed;
        }
        Self {
            time: CueTime::default(),
            mode,
            start,
            end: start + duration,
            left,
            velocity,
            width,
            y: 0.,
            height: f32::from(text.height),
        }
    }

    fn expires(&self) -> f64 {
        self.time.deadline(self.end)
    }

    fn x(&self, position: f64) -> f64 {
        self.left + (self.time.position(position) - self.start) * self.velocity
    }

    fn overlaps(&self, other: &Self) -> bool {
        let start = self.start.max(other.start);
        let end = self.expires().min(other.expires());
        if start >= end || self.y >= other.y + other.height || other.y >= self.y + self.height {
            return false;
        }
        let at_start = self.x(start) - other.x(start);
        let at_end = self.x(end) - other.x(end);
        at_start.max(at_end) > -self.width - 2. && at_start.min(at_end) < other.width + 2.
    }
}

fn choose_lane<'a>(
    motion: &mut Motion,
    active: impl Iterator<Item = &'a Item> + Clone,
    height: Pixels,
    style: Style,
    own: bool,
) -> bool {
    let area = f32::from(height) * style.area;
    let step = (style.font_size * style.line_height).max(motion.height);
    if motion.height > area {
        return false;
    }
    let mut best = (usize::MAX, 0.);
    for row in 0..=((area - motion.height) / step) as usize {
        let offset = row as f32 * step;
        motion.y = if motion.mode == Mode::Bottom {
            area - motion.height - offset
        } else {
            offset
        };
        let conflicts = active
            .clone()
            .filter(|other| motion.overlaps(&other.motion))
            .take(if own || (style.massive && motion.velocity != 0.) {
                best.0
            } else {
                1
            })
            .count();
        if conflicts == 0 {
            return true;
        }
        if conflicts < best.0 {
            best = (conflicts, motion.y);
        }
    }
    motion.y = best.1;
    own || (style.massive && motion.velocity != 0.)
}

struct Jump {
    seconds: u64,
    underline: Bounds<Pixels>,
    color: Hsla,
}

fn jump_time(text: &str, duration: f64) -> Option<(std::ops::Range<usize>, u64)> {
    if duration <= 0. || !text.contains([':', '：']) {
        return None;
    }
    let (range, seconds) = ui_core::content_links::danmaku_timecode(text)?;
    ((seconds as f64) < duration).then_some((range, seconds))
}

struct Text {
    #[cfg(target_os = "macos")]
    bitmap: raster::Bitmap,
    jump: Option<Jump>,
    counter: Option<Box<Counter>>,
    parts: Vec<TextPart>,
    width: Pixels,
    height: Pixels,
    padding_x: Pixels,
    outline: f32,
    own: bool,
}

struct TextPart {
    line: Arc<LineLayout>,
    offset: Point<Pixels>,
    color: Hsla,
    gradient_width: Option<Pixels>,
    edge: color::Edge,
    emote: Option<Box<Emote>>,
}

struct Emote {
    url: Arc<str>,
    bounds: Bounds<Pixels>,
    image: Option<Arc<RenderImage>>,
    frame: usize,
}

impl TextPart {
    fn has_emoji(&self) -> bool {
        self.line
            .runs
            .iter()
            .any(|run| run.glyphs.iter().any(|glyph| glyph.is_emoji))
    }
}

impl Emote {
    fn update(
        &mut self,
        elapsed: Duration,
        window: &mut Window,
        cx: &mut App,
        load: impl FnOnce(&Arc<str>, &mut Window, &mut App) -> Option<Arc<RenderImage>>,
    ) -> bool {
        if self.image.is_none() {
            self.image = load(&self.url, window, cx);
        }
        self.frame = 0;
        let Some(image) = &self.image else { return false };
        if image.frame_count() <= 1 || cx.reduce_motion() {
            return false;
        }
        self.frame = emote::frame_at(image, elapsed);
        true
    }

    fn paint(&self, origin: Point<Pixels>, window: &mut Window) -> bool {
        let Some(image) = &self.image else { return false };
        let bounds = Bounds::new(origin + self.bounds.origin, self.bounds.size);
        if !bounds.intersects(&window.content_mask().bounds) {
            return true;
        }
        let fit = ObjectFit::Contain.get_bounds(bounds, image.size(self.frame));
        window
            .paint_image(bounds, fit, Default::default(), image.clone(), self.frame, false)
            .is_ok()
    }
}

impl Text {
    fn has_bitmap(&self) -> bool {
        #[cfg(target_os = "macos")]
        {
            matches!(self.bitmap, raster::Bitmap::Visible(_))
        }
        #[cfg(not(target_os = "macos"))]
        {
            false
        }
    }

    fn regular(
        cue: &Cue,
        font_size: f32,
        outline: f32,
        duration: f64,
        mut layout: impl FnMut(String, f32) -> Arc<LineLayout>,
    ) -> Self {
        let color: Hsla = rgb(cue.color).into();
        let padding_x = px(outline + if cue.own { 2. } else { 0. });
        let mut width = px(0.);
        let mut height = px(font_size);
        let mut parts = Vec::with_capacity(cue.parts.len());
        let mut jump = None;
        for part in &cue.parts {
            let (text, url) = match part {
                Part::Text(text) => (text.as_str(), None),
                Part::Emote { label, url } if label.is_empty() && cue.parts.len() == 1 => {
                    ("[表情]", Some(url))
                }
                Part::Emote { label, url } => (label.as_str(), Some(url)),
            };
            let mut line = layout(text.replace(['\n', '\r'], " "), font_size);
            let mut offset = point(width, px(0.));
            let emote = if let Some(url) = url {
                let side = px(font_size * 1.35);
                let slot = line.width.clamp(side, side * 1.6);
                let bounds = Bounds::new(point(width, px(0.)), size(slot, side));
                if line.width > slot {
                    line = layout(text.replace(['\n', '\r'], " "), font_size * (slot / line.width));
                }
                offset.x += (slot - line.width) / 2.;
                height = height.max(side);
                width += slot;
                Some(Box::new(Emote { url: url.clone(), bounds, image: None, frame: 0 }))
            } else {
                if let Some((range, seconds)) = jump_time(text, duration) {
                    let start = line.x_for_index(range.start);
                    let end = line.x_for_index(range.end);
                    jump = Some(Jump {
                        seconds,
                        underline: Bounds::new(
                            point(padding_x + width + start, px(0.)),
                            size(end - start, px((font_size / 16.).max(1.))),
                        ),
                        color,
                    });
                }
                width += line.width;
                None
            };
            height = height.max(line.ascent + line.descent);
            parts.push(TextPart {
                edge: color::Edge::new(line.font_size.into(), outline, cue.color, cue.colorful),
                line,
                offset,
                color,
                gradient_width: None,
                emote,
            });
        }
        let center = height / 2. + px(outline);
        for part in &mut parts {
            part.gradient_width = cue.colorful.then_some(width);
            part.offset.y = center + (part.line.ascent - part.line.descent) / 2.;
            if let Some(emote) = &mut part.emote {
                emote.bounds.origin.y = center - emote.bounds.size.height / 2.;
            }
        }
        if let Some(jump) = &mut jump {
            jump.underline.origin.y = center + px(font_size * 0.45);
        }
        Self {
            #[cfg(target_os = "macos")]
            bitmap: Default::default(),
            jump,
            counter: None,
            parts,
            width: width + padding_x * 2.,
            height: height + px(outline * 2.),
            padding_x,
            outline,
            own: cue.own,
        }
    }

    fn bounds(&self, origin: Point<Pixels>) -> Bounds<Pixels> {
        Bounds::new(origin, size(self.width, self.height)).dilate(px(self.outline + 1.))
    }

    fn paint(&self, origin: Point<Pixels>, opacity: f32, stable_glyphs: bool, window: &mut Window) {
        if opacity <= 0. {
            return;
        }
        if self.own {
            window.paint_quad(quad(
                Bounds::new(origin, size(self.width, self.height)),
                px(2.),
                gpui_kit::transparent_black(),
                px(self.outline.max(1.)),
                rgb(0x49d687).opacity(opacity),
                gpui_kit::BorderStyle::Solid,
            ));
        }
        if let Some(jump) = &self.jump {
            window.paint_quad(gpui_kit::fill(
                Bounds::new(origin + jump.underline.origin, jump.underline.size),
                jump.color.opacity(opacity),
            ));
        }
        if stable_glyphs {
            window.with_glyph_translation(point(origin.x, px(0.)), |window| {
                self.paint_text(point(px(0.), origin.y), origin.x, opacity, window);
            });
        } else {
            self.paint_text(origin, px(0.), opacity, window);
        }
    }

    fn paint_text(&self, origin: Point<Pixels>, offset_x: Pixels, opacity: f32, window: &mut Window) {
        let mask = window.content_mask().bounds;
        if let Some(counter) = &self.counter {
            counter.paint(origin, offset_x, opacity, window);
        }
        #[cfg(target_os = "macos")]
        if let raster::Bitmap::Visible(line) = &self.bitmap
            && line.paint(origin + point(offset_x, px(0.)), window)
        {
            return;
        }
        for part in &self.parts {
            if let Some(emote) = &part.emote
                && emote.paint(origin + point(self.padding_x + offset_x, px(0.)), window)
            {
                continue;
            }
            let origin = origin + part.offset + point(self.padding_x, px(0.));
            let line = &part.line;
            if origin.y < mask.top() - line.font_size || origin.y > mask.bottom() + line.font_size {
                continue;
            }
            let left = mask.left() - line.font_size - offset_x;
            let right = mask.right() + line.font_size - offset_x;
            let glyphs = || {
                line.runs.iter().flat_map(|run| {
                    run.glyphs.iter().filter_map(move |glyph| {
                        let at = origin + glyph.position;
                        (at.x >= left && at.x <= right).then_some((run.font_id, glyph, at))
                    })
                })
            };
            let glyph_color = |position: Pixels| {
                let color = if let Some(span) = part.gradient_width {
                    vip_color((part.offset.x + position + line.font_size * 0.5) / span.max(px(1.)))
                } else {
                    part.color
                };
                color.opacity(opacity)
            };
            if self.outline > 0. {
                let edge = part.edge;
                window.paint_layer(|window| {
                    for (font, glyph, at) in glyphs().filter(|(_, glyph, _)| !glyph.is_emoji) {
                        if edge.halo {
                            let halo = Hsla::from(rgb(0xffffff)).opacity(edge.stroke_alpha * opacity);
                            for (x, y) in [(-1., 0.), (1., 0.), (0., -1.), (0., 1.)] {
                                let offset = point(px(edge.width * x), px(edge.width * y));
                                let _ = window.paint_glyph(
                                    at + offset,
                                    font,
                                    glyph.id,
                                    line.font_size,
                                    halo,
                                );
                            }
                        } else {
                            let _ = window.paint_glyph_outline(
                                at,
                                font,
                                glyph.id,
                                line.font_size,
                                px(edge.width),
                                glyph_color(glyph.position.x).opacity(edge.stroke_alpha),
                            );
                        }
                    }
                });
            }
            window.paint_layer(|window| {
                for (font, glyph, at) in glyphs() {
                    if glyph.is_emoji {
                        let _ = window.paint_emoji(at, font, glyph.id, line.font_size);
                        continue;
                    }
                    let color = glyph_color(glyph.position.x);
                    let _ = window.paint_glyph(at, font, glyph.id, line.font_size, color);
                }
            });
        }
    }
}

fn shape(text: String, size: f32, font: &Font, window: &Window) -> Arc<LineLayout> {
    let run = TextRun {
        len: text.len(),
        font: font.clone(),
        ..Default::default()
    };
    window.text_system().layout_line(text, px(size), &[run], None)
}

fn cue_size(cue: &Cue, style: Style) -> f32 {
    let size = cue.font_size.map_or(25, NonZeroU32::get);
    (style.font_size * (size as f32 / 25.)).clamp(1., 256.)
}

pub fn vip_color(fraction: f32) -> Hsla {
    let [pink, violet, blue] = color::VIP.map(rgb);
    let (start, end, fraction) = if fraction < 0.5 {
        (pink, violet, fraction * 2.)
    } else {
        (violet, blue, fraction * 2. - 1.)
    };
    let t = fraction.clamp(0., 1.);
    let mix = |a: f32, b: f32| a * (1. - t) + b * t;
    Rgba {
        r: mix(start.r, end.r),
        g: mix(start.g, end.g),
        b: mix(start.b, end.b),
        a: 1.,
    }
    .into()
}

struct AdvancedEntry {
    id: Option<NonZeroU64>,
    start: f64,
    time: CueTime,
    motion: Arc<Advanced>,
    text: AdvancedText,
}

#[cfg(test)]
mod tests {
    use super::*;
    use app_core::danmaku::{Coordinate, Layer, Trajectory};

    #[cfg(target_os = "macos")]
    pub(super) fn apple_app() -> gpui::TestAppContext {
        gpui::TestAppContext::build_with_text_system(
            gpui::TestDispatcher::new(0),
            None,
            Arc::new(gpui_platform_macos::AppleTextSystem::new()),
        )
    }

    #[cfg(target_os = "macos")]
    pub(super) fn fading_vip() -> Cue {
        let center = [Coordinate::Relative(0.5); 2];
        Cue {
            occurrences: Default::default(),
            position: 0.,
            mode: Mode::Advanced,
            font_size: None,
            color: 0xffffff,
            colorful: true,
            parts: Default::default(),
            own: false,
            advanced: Some(Arc::new(Advanced {
                layer: Layer { segment: 1, order: 0 },
                text: "VIP MWMW".into(),
                family: None,
                trajectory: Trajectory::Line { from: center, to: center },
                alpha: (1., 0.),
                duration: 6.,
                travel: 0.,
                delay: 0.,
                ease_in: false,
                outline: true,
                rotation: 225.,
                horizontal_scale: -0.8,
            })),
        }
    }

    #[test]
    fn jumps_only_to_a_single_time_inside_the_video() {
        for (text, label, expected) in [
            ("前方高能，空降 02:35", "02:35", 155),
            ("指路1：02：03！", "1：02：03", 3723),
            ("00:00", "00:00", 0),
            ("123:45", "123:45", 7425),
        ] {
            let (range, seconds) = jump_time(text, 7500.).unwrap();
            assert_eq!((&text[range], seconds), (label, expected));
        }
        for text in [
            "01:25 到 02:32",
            "1:60",
            "1:02:64",
            "1：02：64",
            "1：60：01",
            "1234:56",
            "空降 155",
            "https://example.com/0:12",
            "2:30",
            "2:31",
        ] {
            assert_eq!(jump_time(text, 150.), None, "{text}");
        }
        assert_eq!(jump_time("0:00", 0.), None);
    }

    pub(super) fn layout() -> Layout {
        let style = Style {
            font_size: 20.,
            font_weight: 400,
            outline: 0.,
            line_height: 1.,
            opacity: 1.,
            area: 1.,
            scroll_duration: 6.,
            fixed_duration: 4.,
            massive: false,
            fixed_to_scroll: false,
            fixed_speed: false,
        };
        let mut layout =
            Layout::new(Arc::default(), style, size(px(500.), px(200.)), Font::default(), 0., 1.);
        layout.position = 2.;
        layout
    }

    #[test]
    fn scrolling_overlay_leaves_stationary_controls_untouched_and_stops_when_paused() {
        use gpui_kit::{AppContext, Render, TestAppContext, TestDispatcher, ViewElement};

        struct Player {
            overlay: Entity<Overlay>,
            cues: Arc<Vec<Cue>>,
            renders: usize,
        }

        impl Render for Player {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                self.renders += 1;
                div()
                    .size_full()
                    .children((0..300).map(|i| div().id(i).absolute().size(px(8.)).bg(rgb(0x123456))))
                    .child(ViewElement::new(VideoOverlay {
                        overlay: self.overlay.clone(),
                        cues: self.cues.clone(),
                        style: Style { outline: color::STANDARD_OUTLINE, ..layout().style },
                        timeline: Timeline::Video {
                            duration: 120.,
                            picture: size(px(500.), px(200.)),
                            seek_revision: 0,
                            interaction: None,
                            mask: None,
                        },
                    }))
            }
        }

        use gpui_kit::InteractiveElement;
        let mut app = TestAppContext::build(TestDispatcher::new(0), None);
        let (player, cx) = app.add_window_view(|_, cx| Player {
            overlay: cx.new(|_| {
                let overlay = Overlay::default();
                overlay.state.borrow_mut().clock.observe(1., true, 1., Instant::now());
                overlay
            }),
            cues: Arc::new(vec![Cue {
                occurrences: Default::default(),
                position: 0.,
                mode: Mode::Scroll,
                font_size: None,
                color: 0xffffff,
                colorful: true,
                parts: smallvec::smallvec![Part::Text("moving".into())],
                advanced: None,
                own: false,
            }]),
            renders: 0,
        });
        cx.run_until_parked();
        let (overlay, initial) = cx.update(|_, cx| {
            let player = player.read(cx);
            (player.overlay.clone(), player.renders)
        });
        let line = cx.update(|_, cx| {
            let state = overlay.read(cx).state.borrow();
            let part = &state.layout.as_ref().unwrap().active[0].text.parts[0];
            assert_eq!(part.gradient_width, Some(part.line.width));
            part.line.clone()
        });
        for tick in 1..=60 {
            cx.update(|window, cx| {
                let mut clock = Clock::default();
                clock.observe(1. + f64::from(tick) / 60., tick < 60, 1., Instant::now());
                overlay.update(cx, |overlay, cx| overlay.set_video_clock(clock, window, cx));
                assert_eq!(window.simulate_next_frame(cx), 1);
            });
            cx.run_until_parked();
        }
        cx.update(|window, cx| {
            assert_eq!(window.simulate_next_frame(cx), 0);
            let state = overlay.read(cx).state.borrow();
            let layout = state.layout.as_ref().unwrap();
            assert_eq!(layout.position, 2.);
            assert!(Arc::ptr_eq(&line, &layout.active[0].text.parts[0].line));
            assert_eq!(player.read(cx).renders - initial, 0);
        });
    }

    fn sample_text() -> Text {
        Text {
            #[cfg(target_os = "macos")]
            bitmap: Default::default(),
            jump: None,
            counter: None,
            parts: Vec::new(),
            width: px(100.),
            height: px(20.),
            padding_x: px(0.),
            outline: 0.,
            own: false,
        }
    }

    #[test]
    fn hover_pauses_only_the_target_and_preserves_its_remaining_travel() {
        let mut layout = layout();
        let target = NonZeroU64::new(1);
        let viewport = Bounds::new(Point::default(), layout.size);
        for id in [target, NonZeroU64::new(2)] {
            let text = sample_text();
            let motion = Motion::new(0., Mode::Scroll, &text, layout.size.width, layout.style);
            layout.active.push(Item { id, text, motion });
        }
        let positions = |layout: &Layout| {
            layout
                .draw_cues(viewport, true)
                .map(|cue| cue.placement.origin.x)
                .collect::<Vec<_>>()
        };
        layout.advance(3., target);
        assert_eq!(positions(&layout), [px(300.), px(200.)]);
        layout.advance(7., target);
        assert_eq!(positions(&layout), [px(300.)]);
        assert!(!layout.has_animation());
        assert_eq!(layout.next_visual_change(), None);
        layout.advance(60., None);
        assert_eq!(positions(&layout), [px(300.)]);
        assert!(layout.has_animation());
        layout.advance(61., None);
        assert_eq!(positions(&layout), [px(200.)]);
        layout.advance(62., target);
        layout.advance(65., None);
        assert_eq!(positions(&layout), [px(200.)]);
        assert_eq!(layout.next_visual_change(), Some(68.));
        layout.advance(68., None);
        assert!(positions(&layout).is_empty());
    }

    fn advanced_entry(id: Option<NonZeroU64>) -> AdvancedEntry {
        AdvancedEntry {
            id,
            start: 0.,
            time: CueTime::default(),
            motion: Arc::new(Advanced {
                layer: Layer { segment: 1, order: 0 },
                text: "测试".into(),
                family: None,
                trajectory: Trajectory::Line {
                    from: [Coordinate::Absolute(0.); 2],
                    to: [Coordinate::Relative(1.), Coordinate::Absolute(0.)],
                },
                alpha: (1., 0.),
                duration: 8.,
                travel: 8.,
                delay: 0.,
                ease_in: false,
                outline: false,
                rotation: 0.,
                horizontal_scale: 1.,
            }),
            text: AdvancedText::Plain(sample_text()),
        }
    }

    #[test]
    fn advanced_preload_is_bounded_and_discarded_when_the_timeline_changes() {
        let mut app = gpui_kit::TestAppContext::build(gpui_kit::TestDispatcher::new(0), None);
        let cx = app.add_empty_window();
        cx.draw(Point::default(), size(px(500.), px(200.)), |_, _| {
            canvas(
                |_, _, _| (),
                |_, _, window, cx| {
                    let mut layout = layout();
                    let mut motion = advanced_entry(None).motion;
                    Arc::make_mut(&mut motion).alpha = (1., 1.);
                    let cue = Cue {
                        occurrences: Default::default(),
                        position: 3.,
                        mode: Mode::Advanced,
                        font_size: None,
                        color: 0xffffff,
                        colorful: false,
                        parts: Default::default(),
                        advanced: Some(motion),
                        own: false,
                    };
                    layout.cues = Arc::new(vec![cue; MAX_PREPARED_ADVANCED + 1]);
                    layout.update(2., None, window, cx);
                    assert_eq!(layout.prepared.len(), MAX_PREPARED_ADVANCED);
                    assert!(layout.prepared[0].1.is_some());
                    assert!(layout.prepared[1].1.is_none());
                    assert!(layout.has_animation());
                    layout.update_cues(layout.cues.clone());
                    assert!(layout.prepared.is_empty());
                    layout.update(2., None, window, cx);
                    layout.update(3., None, window, cx);
                    assert_eq!(layout.advanced.len(), MAX_PREPARED_ADVANCED + 1);
                    assert!(layout.prepared.is_empty());
                    layout.update(2., None, window, cx);
                    assert!(!layout.prepared.is_empty());
                    layout.advance(0., None);
                    assert!(layout.prepared.is_empty());
                },
            )
        });
    }

    #[test]
    fn advanced_refresh_tracks_delay_motion_fade_and_hover_expiry() {
        let mut layout = layout();
        let id = NonZeroU64::new(1);
        let mut entry = advanced_entry(id);
        let motion = Arc::make_mut(&mut entry.motion);
        motion.alpha = (1., 1.);
        motion.delay = 3.;
        motion.travel = 1.;
        layout.advanced.push(entry);
        assert!(!layout.has_animation());
        assert_eq!(layout.next_visual_change(), Some(3.));
        layout.advance(3., None);
        assert!(layout.has_animation());
        layout.advance(4., None);
        assert!(!layout.has_animation());
        assert_eq!(layout.next_visual_change(), Some(8.));
        layout.advance(5., id);
        assert_eq!(layout.next_visual_change(), None);
        layout.advance(6., None);
        assert_eq!(layout.next_visual_change(), Some(10.));
        Arc::make_mut(&mut layout.advanced[0].motion).alpha = (1., 0.);
        assert!(layout.has_animation());
        layout.advance(10., None);
        assert!(!layout.has_animation());
        assert!(layout.advanced.is_empty());
    }

    #[test]
    fn fixed_and_advanced_cues_keep_their_remaining_time_after_hover() {
        let mut layout = layout();
        let fixed = NonZeroU64::new(1);
        let advanced = NonZeroU64::new(2);
        let text = sample_text();
        let motion = Motion::new(0., Mode::Top, &text, layout.size.width, layout.style);
        layout.active.push(Item { id: fixed, motion, text });
        layout.advanced.push(advanced_entry(advanced));
        let stage = Bounds::new(point(px(10.), px(20.)), size(px(500.), px(400.)));
        let positions: Vec<_> = layout.draw_cues(stage, true).map(|cue| cue.placement.origin).collect();
        assert_eq!(positions, [point(px(210.), px(120.)), point(px(228.75), px(20.))]);
        let viewport = Bounds::new(Point::default(), layout.size);
        layout.advance(6., fixed);
        assert_eq!(layout.draw_cues(viewport, true).count(), 2);
        layout.advance(7., advanced);
        assert_eq!(layout.next_visual_change(), Some(9.));
        layout.advance(20., advanced);
        let frame = layout.draw_cues(viewport, true).next().unwrap().placement;
        assert_eq!(frame.origin.x, px(468.75));
        assert_eq!(frame.opacity, 0.25);
        layout.advance(21., None);
        layout.advance(22., None);
        assert_eq!(layout.draw_cues(viewport, true).next().unwrap().placement.opacity, 0.125);
        layout.advance(23., None);
        assert!(layout.advanced.is_empty());
    }

    #[test]
    fn static_emote_paints_on_load_and_reuses_the_same_image() {
        use gpui::{TestAppContext, TestDispatcher};
        let mut app = TestAppContext::build(TestDispatcher::new(0), None);
        let cx = app.add_empty_window();
        cx.draw(Default::default(), size(px(100.), px(100.)), |_, _| {
            canvas(
                |_, _, _| (),
                |bounds, _, window, cx| {
                    let mut emote = Emote { url: "local".into(), bounds, image: None, frame: 0 };
                    let image = Arc::new(RenderImage::new([image::Frame::new(
                        image::RgbaImage::from_pixel(8, 8, image::Rgba([255; 4])),
                    )]));
                    assert!(!emote.update(Duration::ZERO, window, cx, |_, _, _| None));
                    assert!(!emote.paint(Default::default(), window));
                    assert!(!emote.update(Duration::ZERO, window, cx, |_, _, _| Some(image.clone())));
                    assert!(emote.paint(Default::default(), window));
                    assert!(window.has_image_atlas_entry(&image));
                    assert!(
                        !emote.update(Duration::from_secs(1), window, cx, |_, _, _| panic!(
                            "loaded twice"
                        ))
                    );
                    assert!(Arc::ptr_eq(emote.image.as_ref().unwrap(), &image));
                },
            )
            .size_full()
        });
    }

    #[test]
    fn counts_follow_body_and_emotes_and_contribute_to_lane_width() {
        let cue = Cue {
            occurrences: [1, 2]
                .into_iter()
                .filter_map(NonZeroU64::new)
                .map(|id| Occurrence { id, delay: Duration::ZERO })
                .collect(),
            position: 0.,
            mode: Mode::Scroll,
            font_size: None,
            color: 0xffffff,
            colorful: false,
            parts: smallvec::smallvec![
                Part::Text("妈妈！".into()),
                Part::Emote {
                    label: "喵".into(),
                    url: "https://i0.hdslb.com/cat".into()
                },
            ],
            advanced: None,
            own: false,
        };
        let mut shaped = Vec::new();
        let mut layout = |label: String, size: f32| {
            let line = LineLayout {
                font_size: px(size),
                width: px(size * label.chars().count() as f32),
                ascent: px(size * 0.8),
                descent: px(size * 0.2),
                runs: Vec::new(),
                len: label.len(),
            };
            shaped.push(label);
            Arc::new(line)
        };
        let mut text = Text::regular(&cue, 20., 1., 0., &mut layout);
        let body_width = text.width;
        text.add_counter(&cue, 20., layout);
        assert_eq!(shaped, ["妈妈！", "喵", "×", "2"]);
        let image = text.parts[1].emote.as_ref().unwrap();
        assert_eq!(image.bounds.left(), text.parts[0].line.width);
        assert!(text.width > body_width);
        assert_eq!(body_width, image.bounds.right() + px(2.));
        assert!(text.height >= image.bounds.size.height);
    }
}
