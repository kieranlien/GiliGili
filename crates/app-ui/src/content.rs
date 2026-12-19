use std::rc::{Rc, Weak};

mod cover;
mod feed;
mod resize;
mod video_card;

pub(crate) use feed::{HomeFeed, HomeFeeds};
pub(crate) use ui_kit::ui::grid::{
    BrowseCardLayout, CardGrid, GridSelection, adjacent_category, selection_outline,
};
pub(crate) use ui_kit::ui::page::PaginationTrigger;
pub(crate) use resize::BrowseResize;

use gpui_kit::{
    App, Context, Div, ScrollEvent, Window, assets::IconName, component::menu::PopupMenu, div,
    prelude::*, px,
};

use crate::{
    MainView, PageContent, PageState,
    navigation::{Destination, HomeTab, Page, Route, chrome::INSET},
    shortcuts::{GridCommand, PLAYBACK_SPACE, Shortcut},
    ui::{self, Palette},
};

pub(crate) fn plain_browse_grid(scale: f32) -> Div {
    div().flex().flex_col().pt(px(INSET * scale))
}

pub(crate) fn copy_link_menu(
    link: impl Fn() -> String + 'static,
) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu {
    move |menu, _, _| menu.item(ui::feedback::copy_text_item("复制链接", link()))
}

impl MainView {
    pub(crate) fn browse_grid_available(&self, command: GridCommand, cx: &App) -> bool {
        if command == GridCommand::QuickLook
            && self
                .settings
                .shortcuts
                .keys(Shortcut::PlayPause, &[PLAYBACK_SPACE])
                .any(|key| key == PLAYBACK_SPACE)
            && self.background_audio(cx).is_some()
        {
            return false;
        }
        if let Some(kind) = self.history.current().pgc_kind() {
            return self.pgc_grid_available(kind, command);
        }
        if command == GridCommand::QuickLook
            && !matches!(
                self.history.current(),
                Route::List(Page::Home(_) | Page::Section(Destination::Search), _)
            )
        {
            return false;
        }
        match self.history.current() {
            Route::List(Page::Home(tab), _) => self.home_grid_available(*tab, command),
            Route::List(Page::Section(Destination::Live), _) => self.live_grid_available(command),
            Route::List(Page::Section(Destination::Search), page) => {
                matches!(&page.content, PageContent::Search { view, .. } if view.read(cx).grid_available(command, cx))
            }
            _ => false,
        }
    }

    pub(crate) fn navigate_browse_grid(
        &mut self,
        command: GridCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if command == GridCommand::QuickLook && !self.browse_grid_available(command, cx) {
            return false;
        }
        if let Some(kind) = self.history.current().pgc_kind() {
            return self.navigate_pgc_grid(kind, command, window, cx);
        }
        match self.history.current() {
            Route::List(Page::Home(tab), _) => self.navigate_home_feed(*tab, command, window, cx),
            Route::List(Page::Section(Destination::Live), _) => {
                self.navigate_live_grid(command, window, cx)
            }
            Route::List(Page::Section(Destination::Search), page) => {
                let PageContent::Search { view, .. } = &page.content else {
                    return false;
                };
                view.update(cx, |view, cx| view.navigate_grid(command, window, cx))
            }
            _ => false,
        }
    }

    pub(crate) fn active_page(&self, visit: &Weak<PageState>) -> Option<Rc<PageState>> {
        visit
            .upgrade()
            .filter(|page| self.current_page().is_some_and(|active| Rc::ptr_eq(active, page)))
    }

    pub(crate) fn on_list_near_bottom(
        &self,
        list: Div,
        trigger: PaginationTrigger,
        cx: &Context<Self>,
        append: impl FnOnce(&mut Self, &Rc<PageState>, &mut Context<Self>) + Clone + 'static,
    ) -> Div {
        let Some(page) = self.current_page() else {
            return list;
        };
        let visit = Rc::downgrade(page);
        let view = cx.weak_entity();
        let bottom_threshold = px(24. * self.settings.scale());
        ui::page::on_list_near_bottom(list, trigger, bottom_threshold, move |cx| {
            let _ = view.update(cx, |view, cx| {
                if let Some(page) = view.active_page(&visit) {
                    append(view, &page, cx);
                }
            });
        })
    }

    pub fn page_view(
        &mut self,
        page: Page,
        state: &PageState,
        width: f32,
        palette: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        if let Page::Mine(tab) = page {
            return self.mine_page(tab, state, width, palette, window, cx);
        }
        if matches!(page, Page::Settings(_)) {
            let view = self.settings_view(window, cx);
            view.update(cx, |settings, cx| settings.set_width(width, cx));
            return view.into_any_element();
        }
        let pgc = page.pgc_kind();
        if pgc.is_none() && !matches!(page, Page::Home(_) | Page::Section(Destination::Live)) {
            return div().into_any_element();
        }

        let inset = px(INSET * self.settings.scale());
        let pane = self.grid_pane(width, &state.scroll, window, cx);
        let inner = pane.width();
        let grid = match (pgc, &state.content) {
            (Some(_), _) => CardGrid::pgc(inner, &self.settings),
            (_, PageContent::HomeFeed(feed)) => feed.borrow_mut().grid(inner, &self.settings),
            _ => CardGrid::browse(inner, &self.settings),
        };
        let body = match (pgc, page) {
            (Some(kind), _) => self.pgc_contents(kind, grid, palette, window, cx).into_any_element(),
            (_, Page::Home(tab)) => self
                .feed_contents(tab, grid, inner, palette, window, cx)
                .into_any_element(),
            (_, Page::Section(Destination::Live)) => {
                self.live_browse_contents(grid, palette, window, cx).into_any_element()
            }
            _ => unreachable!(),
        };
        let recommended = page == Page::Home(HomeTab::Recommend);
        let scroll = div()
            .id(format!("{page:?}"))
            .pb(inset)
            .when(matches!(page, Page::Home(_)), |scroll| {
                scroll.on_scroll(cx.listener(move |view, event: &ScrollEvent, _, cx| {
                    let delta = event.delta.pixel_delta(px(24.)).y;
                    let Some(state) = view.current_page() else {
                        return;
                    };
                    let hide = state.scroll.max_offset().y > px(16.) && delta <= px(-2.);
                    if (hide || delta >= px(2.)) && state.chrome_hidden.get() != hide {
                        state.chrome_hidden.set(hide);
                        cx.notify();
                    }
                }))
            })
            .child(pane.column().child(body));
        let show_actions = recommended && ui::browse::scroll_actions_visible(&state.scroll);
        let scroll_area = ui::scroll_area(&state.scroll, scroll).when(recommended, |scroll_area| {
            let scroll = state.scroll.clone();
            let view = cx.entity_id();
            scroll_area.on_children_prepainted(move |_, window, _| {
                if ui::browse::scroll_actions_visible(&scroll) != show_actions {
                    window.on_next_frame(move |_, cx| cx.notify(view));
                }
            })
        });
        let content = div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(scroll_area)
            .when(show_actions, |content| {
                content.child(ui::browse::scroll_actions(
                    palette,
                    px(inner),
                    Some(
                        ui::browse::scroll_button(
                            "refresh-recommendations",
                            IconName::RefreshCw,
                            "换一批",
                        )
                        .on_click(
                            cx.listener(|view, _, _, cx| view.refresh_home_tab(HomeTab::Recommend, cx)),
                        ),
                    ),
                    ui::browse::scroll_top_button("feed-scroll-top").on_click(cx.listener(
                        |view, _, _, cx| {
                            if let Some(page) = view.current_page() {
                                page.reset_scroll();
                            }
                            cx.notify();
                        },
                    )),
                    cx,
                ))
            })
            .children(pgc.and_then(|kind| self.follow_feedback(kind, palette, cx)));
        self.grid_surface(pane, grid, content, palette, window, cx)
            .into_any_element()
    }
}
