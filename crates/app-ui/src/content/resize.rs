use gpui_kit::{Context, Div, ScrollHandle, Window, div, prelude::*, px};
use crate::{
    MainView,
    navigation::chrome::INSET,
    preferences::{BrowseWidth, Settings},
    ui::{
        Palette,
        theme::SCROLLBAR_TRACK_WIDTH,
        width::{
            WidthHost, WidthPane, WidthRails, WidthResize, WidthTarget, GRID_RAIL_OFFSET, HIT_WIDTH,
            MIN_READING_WIDTH,
        },
    },
};
use ui_dynamics::ReadingPage;
use super::CardGrid;

pub(crate) type BrowseResize = WidthResize<ResizeTarget>;
type BrowsePane = WidthPane<ResizeTarget>;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ResizeTarget {
    Grid,
    Reading(ReadingPage),
}

impl WidthTarget for ResizeTarget {
    fn delayed(self) -> bool {
        self == Self::Grid
    }
}

fn grid_pane(pane: f32, settings: &Settings) -> BrowsePane {
    let scale = settings.scale();
    let inset = (INSET * scale).max(SCROLLBAR_TRACK_WIDTH + HIT_WIDTH);
    let maximum = (pane - 2. * inset).max(1.);
    BrowsePane {
        target: ResizeTarget::Grid,
        viewport: pane,
        minimum: (f32::from(settings.home_card_width) * scale).min(maximum),
        maximum,
    }
}

fn reading_pane(page: ReadingPage, pane: f32, scale: f32) -> BrowsePane {
    let maximum = (pane - 2. * INSET * scale).max(1.);
    BrowsePane {
        target: ResizeTarget::Reading(page),
        viewport: pane,
        minimum: (MIN_READING_WIDTH * scale).min(maximum),
        maximum,
    }
}

fn saved_width(pane: BrowsePane, settings: &Settings) -> f32 {
    let width = match pane.target {
        ResizeTarget::Grid => return pane.fit(settings.feed_max_width),
        ResizeTarget::Reading(page) => page.preference(settings).map_or_else(
            || page.default_width(settings.scale()),
            |width| pane.viewport * width.fraction(),
        ),
    };
    width.clamp(pane.minimum, pane.maximum)
}

#[derive(Clone, Copy)]
pub(crate) struct GridPane<'a> {
    scroll: &'a ScrollHandle,
    geometry: BrowsePane,
    width: f32,
    interactive: bool,
}

impl GridPane<'_> {
    pub(crate) fn width(self) -> f32 {
        self.width
    }

    pub(super) fn column(self) -> Div {
        div().w_full().max_w(px(self.width)).mx_auto()
    }
}

impl MainView {
    pub(crate) fn cancel_browse_resize(&mut self) -> bool {
        self.browse_resize.cancel()
    }

    fn pane_width(&self, pane: BrowsePane) -> f32 {
        self.browse_resize
            .preview(pane)
            .map_or_else(|| saved_width(pane, &self.settings), |(width, _)| width)
    }

    pub(crate) fn grid_pane<'a>(
        &mut self,
        viewport: f32,
        scroll: &'a ScrollHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> GridPane<'a> {
        let geometry = grid_pane(viewport, &self.settings);
        let interactive = self.prepare_resize(geometry, window, cx);
        GridPane {
            scroll,
            geometry,
            width: self.pane_width(geometry),
            interactive,
        }
    }

    pub(crate) fn grid_surface(
        &mut self,
        pane: GridPane<'_>,
        grid: CardGrid,
        body: impl IntoElement,
        palette: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut surface = div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .child(body);
        if pane.interactive {
            surface = surface.child(self.grid_resize_overlay(pane, grid, palette, window, cx));
        }
        surface
    }

    fn grid_resize_overlay(
        &mut self,
        GridPane { geometry: pane, width, scroll, .. }: GridPane<'_>,
        grid: CardGrid,
        palette: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let gutter = pane.gutter(width);
        let rail_offset = (gutter - GRID_RAIL_OFFSET).max(SCROLLBAR_TRACK_WIDTH);
        let preview = self.browse_resize.preview(pane);
        let dragging = preview.is_some();

        let auto = self.settings.feed_max_width.is_auto();
        let hud = self.browse_resize.hud(
            dragging,
            preview.map_or(auto, |(_, fill)| fill),
            || format!("{} 列 · {:.0} px", grid.columns, width),
            window,
            cx,
        );
        self.width_overlay(
            pane,
            WidthRails { width, offset: rail_offset, scroll: Some(scroll) },
            palette,
            window,
            cx,
        )
        .children(hud)
    }

    pub(crate) fn reading_width_and_rails(
        &mut self,
        page: ReadingPage,
        available: f32,
        scroll: Option<&ScrollHandle>,
        palette: Palette,
        window: &mut Window,
        cx: &mut Context<MainView>,
    ) -> (f32, Div) {
        let pane = reading_pane(page, available, self.settings.scale());
        let available = self.prepare_resize(pane, window, cx);
        let width = self.pane_width(pane);

        let overlay = if available {
            self.width_overlay(
                pane,
                WidthRails {
                    width,
                    offset: pane.gutter(width) - HIT_WIDTH / 2.,
                    scroll,
                },
                palette,
                window,
                cx,
            )
        } else {
            div().absolute().inset_0()
        };
        (width, overlay)
    }
}

impl WidthHost for MainView {
    type Target = ResizeTarget;

    fn resize_state(&mut self) -> &mut BrowseResize {
        &mut self.browse_resize
    }

    fn resize_allowed(&self) -> bool {
        self.gallery.is_none()
    }

    fn resize_started(&mut self, target: ResizeTarget, window: &mut Window, cx: &mut Context<Self>) {
        if target == ResizeTarget::Grid {
            self.stop_card_previews(Some(window), cx);
        }
    }

    fn commit_width(
        &mut self,
        pane: BrowsePane,
        value: Option<(f32, bool)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match pane.target {
            ResizeTarget::Grid => {
                let current = self.settings.feed_max_width;
                let next = current.resized(value);
                if current != next {
                    self.edit_settings(window, cx, |settings| settings.feed_max_width = next);
                } else {
                    cx.notify();
                }
            }
            ResizeTarget::Reading(page) => {
                let next = value.map(|(width, fill)| {
                    if fill {
                        BrowseWidth::FILL
                    } else {
                        BrowseWidth::from_fraction(width / pane.viewport)
                    }
                });
                if page.preference(&self.settings) != next {
                    self.edit_settings(window, cx, |settings| page.save(settings, next));
                } else {
                    cx.notify();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::preferences::FeedWidth;

    #[test]
    fn grid_width_clamps_to_the_viewport_without_losing_the_saved_width() {
        let mut settings = Settings {
            feed_max_width: FeedWidth::fixed(900.),
            ..Settings::default()
        };
        let wide = grid_pane(1400., &settings);
        let narrow = grid_pane(700., &settings);
        assert_eq!(saved_width(wide, &settings), 900.);
        assert_eq!(saved_width(narrow, &settings), 652.);

        settings.feed_max_width = settings.feed_max_width.with_auto(true);
        assert_eq!(saved_width(wide, &settings), 1352.);
        assert_eq!(saved_width(narrow, &settings), 652.);

        settings.feed_max_width = settings.feed_max_width.with_auto(false);
        assert_eq!(saved_width(wide, &settings), 900.);
    }

    #[test]
    fn reading_width_scales_defaults_and_respects_available_space() {
        let mut settings = Settings::default();
        let page = ReadingPage::DynamicsFeed;
        let baseline = saved_width(reading_pane(page, 1200., settings.scale()), &settings);
        settings.scale = 130;
        let scale = settings.scale();
        let wide = reading_pane(page, 1200., scale);
        let narrow = reading_pane(page, 620., scale);

        assert_eq!(saved_width(wide, &settings), baseline * scale);
        assert_eq!(saved_width(narrow, &settings), 620. - 2. * INSET * scale);

        page.save(&mut settings, Some(BrowseWidth::from_fraction(0.75)));
        assert_eq!(saved_width(wide, &settings), 900.);
        page.save(&mut settings, Some(BrowseWidth::FILL));
        assert_eq!(saved_width(narrow, &settings), 620. - 2. * INSET * scale);
    }

    #[test]
    fn grid_types_compute_their_columns_from_the_same_width() {
        let settings = Settings::default();
        let width = saved_width(grid_pane(1400., &settings), &settings);
        assert_eq!(CardGrid::browse(width, &settings).columns, 4);
        assert_eq!(CardGrid::list(width, &settings).columns, 4);
        assert_eq!(CardGrid::pgc(width, &settings).columns, 6);
    }
}
