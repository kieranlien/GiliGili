use gpui_kit::{
    AnyElement, Context, Div, Entity, FontWeight, IntoElement, SharedString, Window,
    assets::IconName,
    base::Button as BaseButton,
    component::{
        Sizable, Size,
        button::{Button, ButtonCustomVariant, ButtonVariants},
        input::Input,
    },
    div,
    prelude::*,
    px, rems, rgb, transparent_black,
};

use app_core::{
    links::LinkTarget,
    search::{Category, SearchItem, SearchVideo},
};

use ui_core::content_links::NativePageLink;

use ui_kit::{
    gallery::{CardMenu, CardOverlay, VideoCardMenu, VideoCreator, VideoTile},
    ui::{
        self,
        browse::{BrowseSections, StripPlacement, sub_tab, sub_tab_bar, sub_tab_row},
        grid::selection_outline,
    },
};
use chrono::Local;

use super::{
    BrowseHints, Results, ResultsState, SearchAccount, SearchView, cards::ResultCard,
    filters::SearchFilters, hints::BrowseHint, numeric_uid,
};

const EMPTY_RESULTS_HEIGHT: f32 = 192.;

impl Render for SearchView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let scale = f32::from(window.rem_size()) / 16.;
        let inset = self.layout.inset;
        let width = self.layout.width;
        let center_content = |content: Div| content.w(width).max_w_full().mx_auto();
        let uid = numeric_uid(self.input.read(cx).value().trim());
        let feedback = (uid.is_some() || self.notice.is_some()).then(|| {
            div()
                .flex_none()
                .bg(self.palette.surface_fill())
                .border_b_1()
                .border_color(self.palette.panel_border())
                .px(inset)
                .py_2()
                .child(
                    center_content(div())
                        .flex()
                        .flex_col()
                        .gap_2()
                        .children(uid.map(|uid| {
                            div()
                                .flex()
                                .child(ui::button("open-uid", "打开 UID 主页", false).on_click(
                                    cx.listener(move |view, _, _, cx| {
                                        view.open_target(
                                            LinkTarget::Page(LinkTarget::user_home(uid)),
                                            None,
                                            None,
                                            false,
                                            cx,
                                        );
                                    }),
                                ))
                        }))
                        .children(self.notice.as_ref().map(|notice| self.note(notice.clone()))),
                )
        });
        let suggestions = &self.suggestions.words;
        let sections = BrowseSections::new().leading((!suggestions.is_empty()).then(|| {
            self.panel().child(title("搜索联想")).child(self.word_buttons(
                "suggestions",
                suggestions,
                cx,
            ))
        }));
        let (header, body) = match &self.results {
            Some(results) => {
                (Some(self.results_header(window, cx)), self.results_body(results, window, cx))
            }
            None => (None, self.home_panel(f32::from(width) / scale, cx)),
        };
        let has_results = self.results.is_some();
        let show_actions = has_results && ui::browse::scroll_actions_visible(&self.scroll);
        let scroll = self.scroll.clone();
        let view = cx.weak_entity();
        let waiting = self
            .results
            .as_ref()
            .is_some_and(|results| matches!(results.state, ResultsState::Waiting(_)));
        div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .children(feedback)
            .children(header.map(|header| div().flex_none().px(inset).child(center_content(header))))
            .child(
                ui::scroll_area(
                    &self.scroll,
                    div()
                        .id("search-content")
                        .track_focus(&self.results_focus)
                        .px(inset)
                        .pb_2()
                        .child(center_content(sections.render()).child(body)),
                )
                .on_children_prepainted(move |_, window, cx| {
                    let changed =
                        has_results && ui::browse::scroll_actions_visible(&scroll) != show_actions;
                    let prefetch = waiting && ui::browse::near_scroll_end(&scroll);
                    if changed || prefetch {
                        let view = view.clone();
                        window.defer(cx, move |_, cx| {
                            let _ = view.update(cx, |view, cx| {
                                if prefetch {
                                    view.prefetch_next_page(cx);
                                }
                                if changed {
                                    cx.notify();
                                }
                            });
                        });
                    }
                }),
            )
            .when(show_actions, |root| {
                root.child(ui::browse::scroll_actions(
                    self.palette,
                    width,
                    None,
                    ui::browse::scroll_top_button("search-scroll-top")
                        .on_click(cx.listener(|view, _, _, cx| view.scroll_to_top(cx))),
                    cx,
                ))
            })
    }
}

impl SearchView {
    pub fn toolbar_input(&self, view: &Entity<Self>, scale: f32, window: &Window) -> Input {
        ui::page::titlebar_search_input(&self.input, scale, self.palette).prefix(
            Button::new("submit-search")
                .ghost()
                .with_size(Size::Size(px(20. * scale)))
                .icon(IconName::Search)
                .accessibility_label("搜索")
                .tooltip("搜索")
                .on_click(window.listener_for(view, |view, _, window, cx| view.submit(window, cx))),
        )
    }

    fn home_panel(&self, width: f32, cx: &Context<Self>) -> Div {
        let accent = rgb(self.palette.accent);
        let history = match &self.history {
            Ok(history) if history.terms.is_empty() => None,
            Ok(history) => Some(
                self.panel()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(title("搜索历史"))
                            .child(
                                Button::new("clear-search-history")
                                    .ghost()
                                    .small()
                                    .label("清空")
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.change_history(|store| store.clear_search_history(), cx);
                                    })),
                            ),
                    )
                    .child(div().flex().flex_wrap().gap_2().children(
                        history.terms.iter().enumerate().map(|(index, term)| {
                            let keyword = term.clone();
                            let removed = term.clone();
                            div()
                                .id(("history-pill", index))
                                .flex()
                                .items_center()
                                .h(px(26.))
                                .rounded_full()
                                .border_1()
                                .border_color(transparent_black())
                                .bg(self.palette.subtle_fill())
                                .text_color(rgb(self.palette.muted))
                                .hover(move |pill| {
                                    pill.bg(accent.opacity(0.1))
                                        .border_color(accent.opacity(0.25))
                                        .text_color(accent)
                                })
                                .child(
                                    BaseButton::new(("history-word", index))
                                        .h_full()
                                        .pl_2()
                                        .justify_start()
                                        .min_w_0()
                                        .text_xs()
                                        .focus_visible(|button| button.underline())
                                        .child(
                                            div()
                                                .min_w_0()
                                                .max_w(px(204.))
                                                .truncate()
                                                .child(term.clone()),
                                        )
                                        .on_click(cx.listener(move |view, _, window, cx| {
                                            view.search_term(keyword.clone(), window, cx);
                                        })),
                                )
                                .child(
                                    Button::new(("remove-history", index))
                                        .custom(
                                            ButtonCustomVariant::new(cx).hover_foreground(accent.into()),
                                        )
                                        .rounded_full()
                                        .h_full()
                                        .label("×")
                                        .px_2()
                                        .accessibility_label(format!("删除搜索历史 {term}"))
                                        .tooltip("删除搜索历史")
                                        .on_click(cx.listener(move |view, _, _, cx| {
                                            view.change_history(
                                                |store| store.remove_search(&removed),
                                                cx,
                                            );
                                        })),
                                )
                        }),
                    )),
            ),
            Err(error) => Some(
                self.panel()
                    .child(title("搜索历史"))
                    .child(self.note(format!("无法读取本地搜索历史。{error}"))),
            ),
        };

        let hints = BrowseHints::entity(cx).read(cx);
        let hot = hints.hot.as_ref();
        let discovery = hints.discovery.as_ref();
        let side_by_side = width >= 880. && hot.is_some() && discovery.is_some();
        let hot_columns = if width >= 560. { 2 } else { 1 };

        div().flex().flex_col().gap_4().children(history).child(
            div()
                .grid()
                .grid_cols(if side_by_side { 3 } else { 1 })
                .items_start()
                .gap_4()
                .children(hot.map(|hint| {
                    self.panel()
                        .min_w_0()
                        .child(title("热搜"))
                        .child(self.hint_body(hint, |words| self.hot_words(words, hot_columns, cx)))
                        .when(side_by_side, |panel| panel.col_span(2))
                }))
                .children(discovery.map(|hint| {
                    self.panel()
                        .min_w_0()
                        .child(title("搜索发现"))
                        .child(self.hint_body(hint, |words| self.word_buttons("搜索发现", words, cx)))
                })),
        )
    }

    fn hint_body(&self, hint: &BrowseHint<Vec<String>>, content: impl FnOnce(&[String]) -> Div) -> Div {
        match hint {
            BrowseHint::Ready(words)
            | BrowseHint::Loading { snapshot: Some(words), .. }
            | BrowseHint::Failed(Some(words))
                if !words.is_empty() =>
            {
                content(words)
            }
            BrowseHint::Ready(_) => self.note("暂无内容"),
            BrowseHint::Loading { .. } => self.note("正在加载…"),
            BrowseHint::Failed(_) => self.note("加载失败"),
        }
    }

    fn hot_words(&self, words: &[String], columns: u16, cx: &Context<Self>) -> Div {
        ui::page::ranked_columns(words, columns, |index, word| {
            let word = word.clone();
            ui::page::ranked_row(("hot-search", index), index + 1, word.clone(), self.palette).on_click(
                cx.listener(move |view, _, window, cx| {
                    view.search_text(&word, window, cx);
                }),
            )
        })
    }

    fn word_buttons(&self, id: &'static str, words: &[String], cx: &Context<Self>) -> Div {
        div()
            .flex()
            .flex_wrap()
            .gap_2()
            .children(words.iter().enumerate().map(|(index, word)| {
                let word = word.clone();
                ui::soft_pill((id, index), word.clone(), self.palette)
                    .max_w(px(260.))
                    .overflow_hidden()
                    .on_click(
                        cx.listener(move |view, _, window, cx| view.search_text(&word, window, cx)),
                    )
            }))
    }

    fn results_header(&self, window: &Window, cx: &Context<Self>) -> Div {
        let tabs = sub_tab_bar(
            "search-category-tabs",
            Category::ALL.map(|category| {
                sub_tab(
                    category.label(),
                    category.label(),
                    None,
                    category == self.category,
                    self.palette,
                )
                .on_click(cx.listener(
                    move |view, event: &gpui_kit::ClickEvent, _, cx| {
                        if ui::browse::scroll_reselected_tab(
                            view.category == category,
                            event.click_count(),
                            || view.scroll_to_top(cx),
                        ) {
                            cx.stop_propagation();
                        } else {
                            view.select_category(category, cx);
                        }
                    },
                ))
            }),
            self.palette,
            StripPlacement::Standalone,
        );
        let header = if SearchFilters::available(self.category) {
            let controls = self.filters.render(self.category, self.palette, cx);
            let rem = window.rem_size();
            if self.layout.width >= self.filters.inline_width(self.category).to_pixels(rem) {
                let leading = sub_tab_row()
                    .flex_none()
                    .child(div().w(SearchFilters::TAB_WIDTH).child(tabs))
                    .child(
                        div()
                            .h(rems(1.))
                            .w(px(1.))
                            .bg(self.palette.panel_border().opacity(0.65)),
                    );
                div().child(controls.leading_filter(leading))
            } else {
                div().flex().flex_col().gap_2().child(tabs).child(controls)
            }
        } else {
            div().child(tabs)
        };
        BrowseSections::tabbed(header, self.palette).render()
    }

    fn results_body(&self, results: &Results, window: &Window, cx: &Context<Self>) -> Div {
        match &results.state {
            ResultsState::InvalidFilters(message) => {
                return self.results_error(results, message, false, cx);
            }
            ResultsState::Failed { error, .. } if results.ready.items.is_empty() => {
                return self.results_error(results, &error.to_string(), error.can_retry(), cx);
            }
            _ => {}
        }
        let interactive = results.key.account == SearchAccount::current(cx);
        let empty = results.ready.visible_items(self.visibility()).next().is_none();
        div()
            .flex()
            .flex_col()
            .gap_3()
            .when(!empty, |body| body.child(self.results_grid(results, interactive, window, cx)))
            .when(empty && matches!(results.state, ResultsState::End), |body| {
                body.child(ui::notice(self.palette, "暂无搜索结果", None))
            })
            .child(self.results_footer(&results.state, empty, cx))
    }

    fn results_footer(&self, state: &ResultsState, empty: bool, cx: &Context<Self>) -> Div {
        let footer = ui::browse::pagination_footer(self.palette);
        let loading = || {
            if self.embedded_player_visible {
                ui::append_loading(cx)
            } else {
                ui::append_loading_retained(cx)
            }
        };
        match state {
            ResultsState::Loading { delay, .. } if empty => footer
                .min_h(px(EMPTY_RESULTS_HEIGHT))
                .when(delay.is_none(), |footer| footer.child(loading())),
            ResultsState::Loading { delay: None, .. } => footer.child(loading()),
            ResultsState::Failed { error, .. } => footer
                .child(self.note(format!("加载失败 · {error}")))
                .when(error.can_retry(), |footer| {
                    footer.child(
                        ui::button("retry-search-page", "点击重试", false)
                            .on_click(cx.listener(|view, _, _, cx| view.retry_page(cx))),
                    )
                }),
            ResultsState::End if !empty => footer.child("— 已显示全部结果 —"),
            _ => footer,
        }
    }

    fn results_error(
        &self,
        results: &Results,
        message: &str,
        can_retry: bool,
        cx: &Context<Self>,
    ) -> Div {
        let query = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("keyword", &results.key.keyword)
            .finish();
        let url = format!("https://search.bilibili.com/all?{query}");
        let actions = div()
            .flex()
            .flex_wrap()
            .justify_center()
            .gap_2()
            .when(can_retry, |row| {
                row.child(
                    ui::button("retry-search", "点击重试", true)
                        .on_click(cx.listener(|view, _, _, cx| view.retry_page(cx))),
                )
            })
            .child(
                ui::button("open-search-web", "在浏览器中搜索", false)
                    .on_click(move |_, _, cx| cx.open_url(url.as_str())),
            );
        let label = if matches!(results.state, ResultsState::InvalidFilters(_)) {
            "请检查筛选条件"
        } else {
            "加载失败"
        };
        ui::notice(self.palette, label, Some(message)).child(actions)
    }

    pub(super) fn video_menu(
        index: usize,
        item: &SearchItem,
        video: &SearchVideo,
        cx: &Context<Self>,
    ) -> Option<VideoCardMenu> {
        let target = item.target.clone();
        let creator = VideoCreator::known(item.uid, video.author.as_deref().unwrap_or_default());
        let menu = VideoCardMenu::from_link(&target, &item.title, item.cover.as_deref(), creator)?;
        Some(
            menu.metrics(video.duration, video.views, None)
                .on_play(cx.listener(move |view, _, _, cx| view.open_result(index, &target, true, cx))),
        )
    }

    pub(super) fn video_result(
        &self,
        result: ResultCard<'_>,
        video: &SearchVideo,
        tile: VideoTile,
        cx: &Context<Self>,
    ) -> AnyElement {
        let ResultCard { index, item, keyword, ref focus, selected } = result;
        let palette = self.palette;
        let menu = focus.as_ref().and_then(|_| Self::video_menu(index, item, video, cx));
        let cover = tile.cover(item.cover.as_deref(), None, video.duration);
        let title = tile
            .title_container(tile.title_line * 2., palette)
            .child(self.highlighted_title(&item.title, keyword));
        let later = menu
            .as_ref()
            .map(|video| video.later(cx).overlay(tile.scale).selected(selected));
        let menu = menu.map(VideoCardMenu::menu);
        let card = div()
            .id(("search-video", index))
            .group(CardOverlay::GROUP)
            .relative()
            .w_full()
            .min_w_0()
            .child(cover)
            .children(later)
            .child(title)
            .child(
                tile.metadata(palette)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(palette.ink))
                            .children(video.author.clone()),
                    )
                    .children(video.views.map(|count| tile.metric(IconName::Eye, count)))
                    .children(video.published.map(|date| {
                        let date = date.with_timezone(&Local).format("%Y-%m");
                        let label = if video.views.is_some() {
                            format!("· {date}")
                        } else {
                            date.to_string()
                        };
                        div().flex_none().child(label)
                    }))
                    .children(
                        menu.as_ref()
                            .map(|menu| menu.trigger(tile.more_button("search-video-more"))),
                    ),
            )
            .when(selected, |card| card.child(selection_outline(palette)));
        let card = card.when_some(self.results.as_ref(), |card, results| {
            results.ready.keyboard.borrow().track_hover(card, index)
        });
        let card = self.open_card(card, result, cx);
        match menu {
            Some(menu) => menu.bind(card),
            None => card.into_any_element(),
        }
    }

    pub(super) fn result_row(
        &self,
        result: ResultCard<'_>,
        subtitle: &str,
        cx: &Context<Self>,
    ) -> AnyElement {
        let ResultCard { index, item, keyword, ref focus, selected } = result;
        let external = matches!(&item.target, LinkTarget::Page(url)
            if NativePageLink::from_url(url).is_none());
        let width = self.layout.grid.width;
        let stacked = width < 320.;
        let accent = self.palette.accent;
        let element = div()
            .w_full()
            .min_w_0()
            .flex()
            .items_center()
            .gap_3()
            .p_2()
            .rounded_lg()
            .bg(self.palette.surface_fill())
            .border_1()
            .border_color(if selected {
                rgb(accent)
            } else {
                self.palette.panel_border()
            })
            .when(stacked, |row| row.flex_col().items_start())
            .children(item.cover.as_ref().map(|cover| {
                div()
                    .flex_none()
                    .when(stacked, |cover| cover.w_full().h(px((width * 9. / 16.).min(160.))))
                    .when(!stacked, |cover| cover.w(px(108.)).h(px(64.)))
                    .rounded_md()
                    .overflow_hidden()
                    .child(ui::video_cover(Some(cover)))
            }))
            .child(
                div()
                    .when(stacked, |details| details.w_full())
                    .when(!stacked, |details| details.flex_1())
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .line_clamp(2)
                            .child(self.highlighted_title(&item.title, keyword)),
                    )
                    .when(!subtitle.is_empty(), |details| {
                        details.child(self.note(subtitle.to_owned()).truncate())
                    }),
            )
            .when(external, |row| row.child(self.note("↗")));
        let card = element
            .id(("search-result", index))
            .when(!subtitle.is_empty(), |row| row.aria_description(subtitle.to_owned()))
            .when(focus.is_some(), |row| row.hover(move |row| row.border_color(rgb(accent))));
        let menu = focus
            .as_ref()
            .and_then(|_| CardMenu::managed(None, Some(&item.target), None));
        let card = self.open_card(card, result, cx);
        match menu {
            Some(menu) => menu.attach(card.pr(ui::rem(26.))),
            None => card.into_any_element(),
        }
    }

    fn panel(&self) -> Div {
        div()
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .rounded_lg()
            .border_1()
            .border_color(self.palette.panel_border())
            .bg(self.palette.surface_fill())
    }

    fn note(&self, label: impl Into<SharedString>) -> Div {
        ui::caption(self.palette).text_sm().child(label.into())
    }
}

fn title(label: &'static str) -> Div {
    div().font_weight(FontWeight::SEMIBOLD).child(label)
}
