use std::{
    cell::{Cell, RefCell},
    ops::Range,
    rc::Rc,
};

use gpui_kit::{
    Div, Stateful, HoverListenerMode, prelude::*, App, Bounds, FocusHandle, Pixels, ScrollHandle,
    Window, point, px,
};

use ui_core::shortcuts::GridCommand;

use super::{GridRow, GridRows};

#[derive(Clone)]
pub(super) struct KeyboardRows {
    pub(super) first: usize,
    pub(super) count: usize,
    pub(super) columns: usize,
    pub(super) rows: GridRows,
    pub(super) bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(super) scroll: ScrollHandle,
}

impl KeyboardRows {
    fn bounds(&self, row: usize) -> Option<(Pixels, Pixels)> {
        let top = self.bounds.get()?.top() + self.scroll.offset().y + self.rows.row(row).offset;
        Some((top, top + self.rows.row(row).height))
    }

    fn items(&self, row: usize) -> usize {
        (self.count - row * self.columns).min(self.columns)
    }
}

pub struct GridSelection<K> {
    active: Option<K>,
    hovered: Rc<RefCell<Option<K>>>,
    keys: Vec<K>,
    segments: Vec<KeyboardRows>,
    card_focus: Vec<(K, FocusHandle)>,
}

pub struct GridPrefix<'a, K> {
    pub first_remaining: &'a K,
    pub removed: usize,
    pub height: Pixels,
}

impl<K> Default for GridSelection<K> {
    fn default() -> Self {
        Self {
            active: None,
            hovered: Rc::default(),
            keys: Vec::new(),
            segments: Vec::new(),
            card_focus: Vec::new(),
        }
    }
}

impl<K: Clone + Eq> GridSelection<K> {
    pub fn layout(&mut self, keys: impl IntoIterator<Item = K>) {
        self.keys.clear();
        self.keys.extend(keys);
        self.active = self.active.take().filter(|key| self.keys.contains(key));
        self.card_focus.retain(|(key, _)| self.keys.contains(key));
        self.segments.clear();
    }

    pub fn track_hover(&self, card: Stateful<Div>, key: K) -> Stateful<Div>
    where
        K: 'static,
    {
        let hovered = self.hovered.clone();
        let current = hovered.clone();
        let moving = key.clone();
        card.on_mouse_move(move |_, _, _| {
            if current.borrow().as_ref() != Some(&moving) {
                current.replace(Some(moving.clone()));
            }
        })
        .hover_listener_mode(HoverListenerMode::InputModalityIndependent)
        .on_hover(move |inside, _, _| {
            if !inside && hovered.borrow().as_ref() == Some(&key) {
                hovered.take();
            }
        })
    }

    pub fn pointed_or_focused(&self, focused: Option<&K>) -> Option<K> {
        self.pointed_or(Some(focused?))
    }

    pub fn pointed_or_active(&self) -> Option<K> {
        self.pointed_or(self.active())
    }

    fn pointed_or(&self, fallback: Option<&K>) -> Option<K> {
        self.hovered
            .borrow()
            .as_ref()
            .filter(|key| self.keys.contains(key))
            .or(fallback)
            .cloned()
    }

    pub fn active(&self) -> Option<&K> {
        self.active.as_ref()
    }

    pub fn prefix_above(&self, keep: impl Fn(&K) -> bool) -> Option<GridPrefix<'_, K>> {
        let first = self.segments.first()?;
        let (start, _) = first.bounds(0)?;
        let top = first.scroll.bounds().top();
        for segment in &self.segments {
            for row in 0..segment.rows.len() {
                let (row_top, _) = segment.bounds(row)?;
                if row_top > top {
                    return None;
                }
                let index = segment.first + row * segment.columns;
                let key = self.keys.get(index)?;
                if keep(key) {
                    return Some(GridPrefix {
                        first_remaining: key,
                        removed: index,
                        height: row_top - start,
                    });
                }
            }
        }
        None
    }

    pub fn has_items(&self) -> bool {
        !self.keys.is_empty()
    }

    pub fn clear(&mut self) {
        self.hovered.take();
        self.active = None;
    }

    pub fn select(&mut self, key: &K) {
        if self.keys.contains(key) {
            self.active = Some(key.clone());
        }
    }

    pub fn focused(&self, window: &Window) -> Option<&K> {
        self.card_focus
            .iter()
            .find(|(_, focus)| focus.is_focused(window))
            .map(|(key, _)| key)
    }

    pub fn sync_focus(&mut self, window: &Window) {
        if let Some(key) = self.focused(window) {
            self.active = Some(key.clone());
        }
    }

    pub fn retain_visible_focus(&mut self, visible: Range<usize>, window: &Window) {
        retain_focus(&mut self.card_focus, &self.keys[visible], |handle| handle.is_focused(window));
    }

    pub fn retain_segment_focus(
        &mut self,
        segment: Range<usize>,
        visible: Range<usize>,
        window: &Window,
    ) {
        self.card_focus.retain(|(key, handle)| {
            self.keys[visible.clone()].contains(key)
                || self.keys[..segment.start].contains(key)
                || self.keys[segment.end..].contains(key)
                || handle.is_focused(window)
        });
    }

    pub fn card_focus(&mut self, key: &K, cx: &App) -> FocusHandle {
        if let Some((_, focus)) = self.card_focus.iter().find(|(card, _)| card == key) {
            return focus.clone();
        }
        let focus = cx.focus_handle().tab_stop(true);
        self.card_focus.push((key.clone(), focus.clone()));
        focus
    }

    pub fn navigate(&mut self, command: GridCommand) -> Option<K> {
        self.hovered.take();
        let active = self
            .active
            .as_ref()
            .and_then(|active| self.keys.iter().position(|key| key == active));
        let position = match command {
            GridCommand::Left | GridCommand::Down | GridCommand::Up | GridCommand::Right => match active
            {
                Some(index) => self.adjacent(index, command).unwrap_or(index),
                None => self.first_visible(),
            },
            _ => active.unwrap_or_else(|| self.first_visible()),
        };
        let key = self.keys.get(position)?.clone();
        self.active = Some(key.clone());
        self.reveal(position);
        Some(key)
    }

    fn first_visible(&self) -> usize {
        self.segments
            .iter()
            .find_map(|segment| {
                let top = segment.scroll.bounds().top();
                (0..segment.rows.len())
                    .find(|&row| segment.bounds(row).is_some_and(|(_, bottom)| bottom > top))
                    .map(|row| segment.first + row * segment.columns)
            })
            .unwrap_or(0)
    }

    fn position(&self, index: usize) -> Option<(usize, usize, usize)> {
        let segment = self
            .segments
            .iter()
            .position(|segment| (segment.first..segment.first + segment.count).contains(&index))?;
        let layout = &self.segments[segment];
        let index = index - layout.first;
        Some((segment, index / layout.columns, index % layout.columns))
    }

    fn adjacent(&self, index: usize, command: GridCommand) -> Option<usize> {
        let (segment, row, column) = self.position(index)?;
        let current = &self.segments[segment];
        let (target, row, column) = match command {
            GridCommand::Left if column > 0 => (current, row, column - 1),
            GridCommand::Right if column + 1 < current.items(row) => (current, row, column + 1),
            GridCommand::Up if row > 0 => (current, row - 1, column),
            GridCommand::Up => {
                let previous = self.segments.get(segment.checked_sub(1)?)?;
                (previous, previous.rows.len() - 1, column)
            }
            GridCommand::Down if row + 1 < current.rows.len() => (current, row + 1, column),
            GridCommand::Down => (self.segments.get(segment + 1)?, 0, column),
            _ => return None,
        };
        Some(target.first + row * target.columns + column.min(target.items(row) - 1))
    }

    fn reveal(&self, index: usize) {
        let Some((segment, row, _)) = self.position(index) else {
            return;
        };
        let layout = &self.segments[segment];
        let Some((top, bottom)) = layout.bounds(row) else {
            return;
        };
        let scroll = &layout.scroll;
        let viewport = scroll.bounds();
        let delta = if top < viewport.top() {
            viewport.top() - top
        } else if bottom > viewport.bottom() {
            (viewport.bottom() - bottom).max(viewport.top() - top)
        } else {
            return;
        };
        let offset = scroll.offset();
        scroll.set_offset(point(offset.x, (offset.y + delta).clamp(-scroll.max_offset().y, px(0.))));
    }

    pub fn track_measured_segment(
        &mut self,
        start: usize,
        columns: usize,
        scroll: &ScrollHandle,
        bounds: &[Bounds<Pixels>],
    ) {
        let Some(first) = bounds.first() else { return };
        let mut origin = first.origin;
        origin.y -= scroll.offset().y;
        let segment = KeyboardRows {
            first: start,
            count: bounds.len(),
            columns,
            rows: bounds
                .chunks(columns)
                .map(|row| {
                    let top = row.iter().fold(row[0].top(), |top, item| top.min(item.top()));
                    let bottom = row
                        .iter()
                        .fold(row[0].bottom(), |bottom, item| bottom.max(item.bottom()));
                    GridRow { offset: top - first.top(), height: bottom - top }
                })
                .collect(),
            bounds: Rc::new(Cell::new(Some(Bounds::new(origin, first.size)))),
            scroll: scroll.clone(),
        };
        match self.segments.binary_search_by_key(&start, |rows| rows.first) {
            Ok(index) => self.segments[index] = segment,
            Err(index) => self.segments.insert(index, segment),
        }
    }

    pub(super) fn track(&mut self, segment: KeyboardRows) {
        self.segments.push(segment);
    }
}

fn retain_focus<K: Eq, F>(handles: &mut Vec<(K, F)>, visible: &[K], focused: impl Fn(&F) -> bool) {
    handles.retain(|(key, handle)| visible.contains(key) || focused(handle));
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::size;

    #[test]
    fn long_scroll_releases_old_focus_handles_but_keeps_keyboard_focus_and_overlap() {
        let handles: Vec<_> = (0..16).map(|key| (key, Rc::new(key))).collect();
        let focused = Rc::downgrade(&handles[0].1);
        let departed = Rc::downgrade(&handles[1].1);
        let overlap = Rc::downgrade(&handles[8].1);
        let mut handles = handles;
        let keys: Vec<_> = (0..4096).collect();
        for start in (8..=keys.len() - 16).step_by(8) {
            let visible = &keys[start..start + 16];
            retain_focus(&mut handles, visible, |handle| **handle == 0);
            if start == 8 {
                assert!(departed.upgrade().is_none());
                assert!(overlap.upgrade().is_some());
            }
            for &key in visible {
                if !handles.iter().any(|(existing, _)| *existing == key) {
                    handles.push((key, Rc::new(key)));
                }
            }
            assert_eq!(handles.len(), visible.len() + 1);
            assert!(focused.upgrade().is_some());
        }
        retain_focus(&mut handles, &[], |_| false);
        assert!(focused.upgrade().is_none());
        assert!(handles.is_empty());
    }

    #[test]
    fn dropping_a_prefix_keeps_the_visible_row_and_offsets_the_removed_marker() {
        let mut selection = GridSelection::default();
        let scroll = ScrollHandle::new();
        selection.layout(0..8);
        for (first, top) in [(0, 0.), (4, 250.)] {
            selection.track(KeyboardRows {
                first,
                count: 4,
                columns: 2,
                rows: [0., 117.]
                    .map(|offset| GridRow { offset: px(offset), height: px(100.) })
                    .into_iter()
                    .collect(),
                bounds: Rc::new(Cell::new(Some(Bounds::new(
                    point(px(0.), px(top)),
                    size(px(200.), px(217.)),
                )))),
                scroll: scroll.clone(),
            });
        }
        scroll.set_offset(point(px(0.), px(-310.)));
        let prefix = selection.prefix_above(|&key| key >= 3).unwrap();
        assert_eq!((*prefix.first_remaining, prefix.removed), (4, 4));
        assert_eq!(scroll.offset().y + prefix.height, px(-60.));

        scroll.set_offset(point(px(0.), px(-220.)));
        assert!(selection.prefix_above(|&key| key >= 3).is_none());
    }

    fn track(selection: &mut GridSelection<usize>, first: usize, count: usize, columns: usize) {
        let height = px(100.);
        selection.track(KeyboardRows {
            first,
            count,
            columns,
            rows: (0..count.div_ceil(columns))
                .map(|row| GridRow { offset: height * row as f32, height })
                .collect(),
            bounds: Rc::new(Cell::new(Some(Bounds::new(
                point(px(0.), px(0.)),
                size(px(200.), px(300.)),
            )))),
            scroll: ScrollHandle::new(),
        });
    }

    #[test]
    fn measured_results_keep_their_order_around_virtual_video_rows() {
        let mut selection = GridSelection::default();
        selection.layout(10..19);
        track(&mut selection, 2, 5, 3);
        let scroll = ScrollHandle::new();
        let bounds = |x, y| Bounds::new(point(px(x), px(y)), size(px(100.), px(90.)));
        selection.track_measured_segment(0, 2, &scroll, &[bounds(0., 0.), bounds(110., 0.)]);
        selection.track_measured_segment(7, 2, &scroll, &[bounds(0., 320.), bounds(110., 320.)]);
        selection.select(&11);
        assert_eq!(selection.navigate(GridCommand::Down), Some(13));
        assert_eq!(selection.navigate(GridCommand::Down), Some(16));
        assert_eq!(selection.navigate(GridCommand::Down), Some(18));
        assert_eq!(selection.navigate(GridCommand::Up), Some(16));
    }

    #[test]
    fn vertical_navigation_crosses_retained_marker_without_wrapping_the_column() {
        let mut selection = GridSelection::default();
        selection.layout(0..11);
        track(&mut selection, 0, 5, 3);
        track(&mut selection, 5, 6, 3);
        assert_eq!(selection.navigate(GridCommand::Right), Some(0));
        assert_eq!(selection.navigate(GridCommand::Right), Some(1));
        assert_eq!(selection.navigate(GridCommand::Down), Some(4));
        assert_eq!(selection.navigate(GridCommand::Down), Some(6));
        assert_eq!(selection.navigate(GridCommand::Up), Some(4));
    }

    #[test]
    fn quick_look_prefers_hover_over_restored_card_focus() {
        let mut selection = GridSelection::default();
        selection.layout(0..4);
        selection.select(&0);
        assert_eq!(selection.pointed_or_focused(Some(&1)), Some(1));
        selection.hovered.replace(Some(3));
        assert_eq!(selection.pointed_or_focused(Some(&1)), Some(3));
        assert_eq!(selection.pointed_or_focused(None), None);
    }

    #[test]
    fn quick_look_prefers_pointer_until_keyboard_navigation() {
        let mut selection = GridSelection::default();
        selection.layout(0..4);
        track(&mut selection, 0, 4, 2);
        assert_eq!(selection.pointed_or_active(), None);
        selection.select(&0);
        selection.hovered.replace(Some(3));
        assert_eq!(selection.pointed_or_active(), Some(3));
        selection.navigate(GridCommand::Right);
        assert_eq!(selection.pointed_or_active(), Some(1));
        selection.hovered.replace(Some(3));
        selection.layout(0..2);
        assert_eq!(selection.pointed_or_active(), Some(1));
    }

    #[test]
    fn navigation_preserves_result_identity_across_reflow_and_removal() {
        let mut selection = GridSelection::default();
        selection.layout(0..7);
        track(&mut selection, 0, 7, 3);
        selection.navigate(GridCommand::Right);
        assert_eq!(selection.navigate(GridCommand::Down), Some(3));
        selection.layout(1..7);
        track(&mut selection, 0, 6, 2);
        assert_eq!(selection.navigate(GridCommand::Down), Some(5));
        selection.layout(1..5);
        track(&mut selection, 0, 4, 2);
        assert_eq!(selection.navigate(GridCommand::Open), Some(1));
    }
}
