use ui_core::network::{Priority, ReadExecutor};
use std::collections::{BTreeSet, HashSet};

use app_core::{
    RequestError,
    accounts::Identity,
    download::{Catalog, EpisodeIndex, Picker, Quality, Source, Streams},
    offline::{Kind, Options},
};
use gpui_kit::{
    App, Context, Div, ElementId, Entity, FocusHandle, Hsla, MouseButton, UniformListScrollHandle,
    ScrollStrategy, Subscription, Window,
    base::input::{InputEvent, InputState},
    component::{
        Disableable, Icon, Sizable, WindowExt,
        button::{Button, ButtonCustomVariant, ButtonVariants},
        checkbox::Checkbox,
        menu::{DropdownMenu, PopupMenuItem},
        scroll::Scrollbar,
        tab::Tab,
        tooltip::{ManagedTooltipExt, Tooltip},
    },
    div,
    prelude::*,
    px, rgb, uniform_list,
};

use ui_core::{actions::ShowOffline, services::application, snapshot::Read};
use ui_kit::ui::{self, Palette};

use crate::downloads;

const MODES: [(Kind, &str); 2] = [(Kind::Video, "视频"), (Kind::Audio, "仅音频")];
const EPISODE_COLUMNS: usize = 3;
const CELL_HEIGHT: f32 = 30.;
const CELL_GAP: f32 = 4.;
const GRID_INSET: f32 = 6.;
const GRID_MAX_HEIGHT: f32 = 176.;

struct EpisodeAvailability {
    available: BTreeSet<EpisodeIndex>,
    count: usize,
    can_select_all: bool,
}

impl EpisodeAvailability {
    fn load(picker: &Picker, kind: Kind, cx: &App) -> Result<Self, String> {
        let available = available(picker.catalog(), kind, cx)?;
        let mut result = Self { available, count: 0, can_select_all: false };
        result.update(picker);
        Ok(result)
    }

    fn update(&mut self, picker: &Picker) {
        self.count = picker.selected().intersection(&self.available).count();
        self.can_select_all = picker
            .visible()
            .iter()
            .any(|id| self.available.contains(id) && !picker.selected().contains(id));
    }
}

struct Selection {
    picker: Picker,
    availability: Result<EpisodeAvailability, String>,
    reference: EpisodeIndex,
    streams: Read<AvailableStreams>,
    video: Option<u32>,
    audio: Option<u32>,
}

struct AvailableStreams {
    account: Identity,
    streams: Streams,
}

impl Selection {
    fn options(&self, kind: Kind, play_info: bool) -> Option<Options> {
        match kind {
            Kind::Video => {
                self.video
                    .map(|video| Options::Video { video, audio: self.audio, play_info })
            }
            Kind::Audio => self.audio.map(|audio_quality| Options::Audio { audio_quality }),
        }
    }
}

pub struct DownloadPanel {
    source: Source,
    origin: Origin,
    selection: Read<Selection>,
    query: Entity<InputState>,
    _query_events: Subscription,
    episode_scroll: UniformListScrollHandle,
    _queue_events: Subscription,
    video_quality_focus: FocusHandle,
    audio_quality_focus: FocusHandle,
    group_focus: FocusHandle,
    play_info: bool,
    kind: Kind,
    notice: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    Playback,
    Comments,
}

impl DownloadPanel {
    pub fn new(source: Source, origin: Origin, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let query = cx.new(|cx| InputState::new(window, cx).placeholder("搜集数或标题"));
        let query_events = cx.subscribe(&query, |panel, query, event, cx| {
            if matches!(event, InputEvent::Change)
                && let Read::Ready(selection) = &mut panel.selection
                && selection.picker.filter(&query.read(cx).value())
            {
                panel.episode_scroll = UniformListScrollHandle::new();
                if let Ok(availability) = &mut selection.availability {
                    availability.update(&selection.picker);
                }
                cx.notify();
            }
        });
        let mut panel = Self {
            source,
            origin,
            selection: Read::Idle,
            query,
            _query_events: query_events,
            episode_scroll: UniformListScrollHandle::new(),
            _queue_events: cx.observe(&downloads::global(cx), |panel, _, cx| {
                panel.refresh_availability(cx);
            }),
            video_quality_focus: cx.focus_handle(),
            audio_quality_focus: cx.focus_handle(),
            group_focus: cx.focus_handle(),
            play_info: true,
            kind: Kind::Video,
            notice: None,
        };
        panel.load(cx);
        panel
    }

    fn refresh_availability(&mut self, cx: &mut Context<Self>) {
        if let Read::Ready(selection) = &mut self.selection {
            selection.availability = EpisodeAvailability::load(&selection.picker, self.kind, cx);
            cx.notify();
        }
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let source = self.source.clone();
        let api = application(cx);
        let task = cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn_read(Priority::Interactive, async move {
                    let account = api.playback_account()?;
                    api.downloads().download_catalog(&source, account.cookie.as_ref())
                })
                .await;
            let _ = this.update(cx, |panel, cx| {
                panel.selection = result
                    .map(|catalog| {
                        let reference = catalog.selected;
                        let picker = Picker::new(catalog);
                        reveal_current(&panel.episode_scroll, &picker);
                        Selection {
                            availability: EpisodeAvailability::load(&picker, panel.kind, cx),
                            picker,
                            reference,
                            streams: Read::Idle,
                            video: None,
                            audio: None,
                        }
                    })
                    .into();
                panel.load_qualities(cx);
                cx.notify();
            });
        });
        self.selection = Read::Loading { _task: task };
        cx.notify();
    }

    fn load_qualities(&mut self, cx: &mut Context<Self>) {
        let Read::Ready(selection) = &mut self.selection else {
            return;
        };
        let reference = selection.reference;
        let candidates = std::iter::once(reference)
            .chain(
                selection
                    .picker
                    .selected()
                    .iter()
                    .copied()
                    .filter(|&index| index != reference),
            )
            .filter_map(|index| {
                selection
                    .picker
                    .catalog()
                    .episode(index)
                    .cloned()
                    .map(|episode| (index, episode))
            })
            .collect::<Vec<_>>();
        let api = application(cx);
        let task = cx.spawn(async move |this, cx| {
            let executor = cx.background_executor();
            let mut selected = reference;
            let account_api = api.clone();
            let result = match executor.spawn(async move { account_api.playback_account() }).await {
                Ok(account) => {
                    let identity = account.uid.map_or(Identity::Guest, Identity::Saved);
                    let mut result =
                        Err(RequestError::Unavailable("所选分集没有可缓存的视频流。".into()));
                    for (index, episode) in candidates {
                        let api = api.clone();
                        let cookie = account.cookie.clone();
                        result = executor
                            .spawn_read(Priority::Interactive, async move {
                                api.downloads().download_streams(&episode, 127, cookie.as_ref())
                            })
                            .await;
                        if result.is_ok() {
                            selected = index;
                            break;
                        }
                    }
                    result.map(|streams| AvailableStreams { account: identity, streams })
                }
                Err(error) => Err(error),
            };
            let _ = this.update(cx, |panel, cx| {
                if let Read::Ready(selection) = &mut panel.selection {
                    if let Ok(available) = &result {
                        selection.reference = selected;
                        selection.video = choice(&available.streams.video, selection.video);
                        selection.audio = choice(&available.streams.audio, selection.audio);
                    } else {
                        selection.video = None;
                        selection.audio = None;
                    }
                    selection.streams = result.into();
                }
                cx.notify();
            });
        });
        selection.streams = Read::Loading { _task: task };
        cx.notify();
    }

    fn change_selection(
        &mut self,
        prefer: Option<EpisodeIndex>,
        edit: impl FnOnce(&mut Picker, &BTreeSet<EpisodeIndex>) -> bool,
        cx: &mut Context<Self>,
    ) {
        let Read::Ready(selection) = &mut self.selection else {
            return;
        };
        let Ok(availability) = &mut selection.availability else {
            return;
        };
        if !edit(&mut selection.picker, &availability.available) {
            return;
        }
        availability.update(&selection.picker);
        let available = &availability.available;
        let selected = selection.picker.selected();
        if (!selected.contains(&selection.reference) || !matches!(selection.streams, Read::Ready(_)))
            && let Some(next) = prefer
                .filter(|id| selected.contains(id) && available.contains(id))
                .or_else(|| selected.intersection(available).next().copied())
        {
            selection.reference = next;
            self.load_qualities(cx);
        }
        self.notice = None;
        cx.notify();
    }

    fn change_scope(
        &mut self,
        edit: impl FnOnce(&mut Picker) -> bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Read::Ready(selection) = &mut self.selection else {
            return;
        };
        if !edit(&mut selection.picker) {
            return;
        }
        if let Ok(availability) = &mut selection.availability {
            availability.update(&selection.picker);
        }
        reveal_current(&self.episode_scroll, &selection.picker);
        self.query.update(cx, |query, cx| query.set_value("", window, cx));
        self.notice = None;
        cx.notify();
    }

    fn enqueue(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Read::Ready(selection) = &mut self.selection else {
            return;
        };
        let Read::Ready(streams) = &selection.streams else {
            return;
        };
        let account = streams.account;
        let Some(options) = selection.options(self.kind, self.play_info) else {
            return;
        };
        let Ok(available) = available(selection.picker.catalog(), self.kind, cx) else {
            return;
        };
        let episodes = selection
            .picker
            .selected()
            .iter()
            .filter(|index| available.contains(index))
            .filter_map(|&index| selection.picker.catalog().episode(index))
            .cloned()
            .collect::<Vec<_>>();
        if episodes.is_empty() {
            return;
        }
        self.notice = None;
        match downloads::global(cx).update(cx, |queue, cx| queue.enqueue(episodes, options, account, cx))
        {
            Ok(0) => window.push_notification("所选分集已在离线缓存中。", cx),
            Ok(count) => {
                selection.picker.clear();
                self.refresh_availability(cx);
                window.push_notification(format!("已将 {count} 集加入下载队列。"), cx);
            }
            Err(error) => self.notice = Some(format!("无法加入下载队列。{error}")),
        }
        cx.notify();
    }

    fn ready(&self, selection: &Selection, palette: Palette, cx: &Context<Self>) -> Div {
        let picker = &selection.picker;
        let catalog = picker.catalog();
        let availability = match &selection.availability {
            Ok(availability) => availability,
            Err(message) => return ui::notice(palette, message, None),
        };
        let count = availability.count;
        let can_queue = count > 0
            && selection.options(self.kind, self.play_info).is_some()
            && matches!(selection.streams, Read::Ready(_));
        let show_episodes = catalog.parts.len() > 1 || !catalog.groups.is_empty();
        let accent: Hsla = rgb(palette.accent).into();
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(self.parameters(selection, palette, cx))
            .when(show_episodes, |panel| {
                panel.child(self.episodes(picker, availability, palette, cx))
            })
            .children(
                self.notice
                    .as_ref()
                    .map(|notice| div().text_sm().text_color(rgb(palette.muted)).child(notice.clone())),
            )
            .child(
                flow()
                    .when(self.kind == Kind::Video, |row| {
                        row.child(
                            Checkbox::new("cache-play-info")
                                .small()
                                .label("缓存字幕与分段信息")
                                .checked(self.play_info)
                                .on_change(cx.listener(|panel, checked: &bool, _, cx| {
                                    panel.play_info = *checked;
                                    cx.notify();
                                })),
                        )
                    })
                    .child(
                        flow()
                            .ml_auto()
                            .justify_end()
                            .when(show_episodes, |row| {
                                row.child(
                                    div()
                                        .text_sm()
                                        .text_color(rgb(palette.muted))
                                        .child(format!("已选 {count} 项")),
                                )
                                .child(
                                    text_button("cache-none", "清空")
                                        .disabled(picker.selected().is_empty())
                                        .on_click(cx.listener(|panel, _, _, cx| {
                                            panel.change_selection(None, |picker, _| picker.clear(), cx);
                                        })),
                                )
                            })
                            .child(
                                Button::new("enqueue-cache")
                                    .small()
                                    .custom(
                                        ButtonCustomVariant::new(cx)
                                            .color(accent)
                                            .foreground(accent)
                                            .hover(accent.opacity(0.26))
                                            .active(accent.opacity(0.32)),
                                    )
                                    .disabled(!can_queue)
                                    .label(format!("开始缓存 · {count} 集"))
                                    .on_click(
                                        cx.listener(|panel, _, window, cx| panel.enqueue(window, cx)),
                                    ),
                            ),
                    ),
            )
    }

    fn parameters(&self, selection: &Selection, palette: Palette, cx: &Context<Self>) -> Div {
        let row = div().flex().min_w_0().items_center().gap_2().child(
            ui::page::segmented_filter("cache-kind")
                .flex_none()
                .last_empty_space(div())
                .children(MODES.map(|(_, label)| Tab::from(label)))
                .selected_index(usize::from(self.kind == Kind::Audio))
                .on_click(cx.listener(|panel, &index: &usize, _, cx| {
                    let kind = MODES[index].0;
                    if panel.kind != kind {
                        panel.kind = kind;
                        panel.notice = None;
                        panel.refresh_availability(cx);
                    }
                })),
        );
        let row = match &selection.streams {
            Read::Idle | Read::Loading { .. } => row.child(
                div()
                    .text_sm()
                    .text_color(rgb(palette.muted))
                    .child("正在读取缓存格式…"),
            ),
            Read::Failed(error) => {
                row.flex_wrap().child(div().text_sm().child(error.to_string())).child(
                    text_button("reload-cache-formats", "重试")
                        .on_click(cx.listener(|panel, _, _, cx| panel.load_qualities(cx))),
                )
            }
            Read::Ready(available) => row
                .when(self.kind == Kind::Video, |row| {
                    row.child(self.quality(Kind::Video, selection, &available.streams, palette, cx))
                })
                .child(self.quality(Kind::Audio, selection, &available.streams, palette, cx)),
        };
        row.child(
            text_button("view-offline-cache", "离线缓存")
                .flex_none()
                .ml_auto()
                .child(Icon::empty().path("iconoir/external-link.svg").size(px(12.)))
                .on_click(|_, window, cx| window.dispatch_action(Box::new(ShowOffline), cx)),
        )
    }

    fn quality(
        &self,
        kind: Kind,
        selection: &Selection,
        streams: &Streams,
        palette: Palette,
        cx: &Context<Self>,
    ) -> Div {
        let (id, label, qualities, selected, empty, focus) = match kind {
            Kind::Video => (
                "cache-video-quality",
                "画质",
                &streams.video,
                selection.video,
                "无可用画质",
                &self.video_quality_focus,
            ),
            Kind::Audio => (
                "cache-audio-quality",
                "音质",
                &streams.audio,
                selection.audio,
                if self.kind == Kind::Video {
                    "随视频流"
                } else {
                    "无独立音轨"
                },
                &self.audio_quality_focus,
            ),
        };
        let (value, detail) = qualities
            .iter()
            .find(|quality| Some(quality.id) == selected)
            .map_or((empty, None), |quality| quality_text(kind, quality));
        let trigger = soft_picker(id, value, palette, cx)
            .tooltip(detail.unwrap_or(value).to_owned())
            .accessibility_label(format!("{label} · {value}"))
            .track_focus(focus);
        let row = div().flex().min_w_0().items_center().gap_1().child(
            div()
                .flex_none()
                .text_sm()
                .text_color(rgb(palette.muted))
                .whitespace_nowrap()
                .child(label),
        );
        if qualities.is_empty() {
            return row.child(trigger.disabled(true));
        }
        let choices = qualities
            .iter()
            .map(|quality| {
                let (name, detail) = quality_text(kind, quality);
                (quality.id, name.to_owned(), detail.map(str::to_owned))
            })
            .collect::<Vec<_>>();
        let view = cx.weak_entity();
        let focus = focus.clone();
        let dropdown = trigger
            .on_mouse_down(MouseButton::Left, move |_, window, cx| window.focus(&focus, cx))
            .dropdown_menu_with_anchor(gpui_kit::Anchor::TopCenter, move |mut menu, _, _| {
                for (id, name, detail) in &choices {
                    let id = *id;
                    let view = view.clone();
                    menu = menu.item(
                        quality_option(id, name, detail.as_deref())
                            .checked(selected == Some(id))
                            .on_click(move |_, _, cx| {
                                let _ = view.update(cx, |panel, cx| {
                                    if let Read::Ready(selection) = &mut panel.selection {
                                        let quality = match kind {
                                            Kind::Video => &mut selection.video,
                                            Kind::Audio => &mut selection.audio,
                                        };
                                        *quality = Some(id);
                                        cx.notify();
                                    }
                                });
                            }),
                    );
                }
                menu
            });
        row.child(div().min_w_0().child(dropdown))
    }

    fn episodes(
        &self,
        picker: &Picker,
        availability: &EpisodeAvailability,
        palette: Palette,
        cx: &Context<Self>,
    ) -> Div {
        let current = picker.catalog().selected;
        let available = &availability.available;
        let can_select_all = availability.can_select_all;
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                flow()
                    .child(self.scope_selector(picker, palette, cx))
                    .when(picker.needs_search(), |row| {
                        row.child(ui::page::search_input(&self.query, cx).w(px(144.)))
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .ml_auto()
                            .text_sm()
                            .text_color(rgb(palette.muted))
                            .child(
                                text_button("cache-current", "仅当前集")
                                    .disabled(!available.contains(&current))
                                    .on_click(cx.listener(move |panel, _, _, cx| {
                                        panel.change_selection(Some(current), Picker::only_current, cx);
                                    })),
                            )
                            .child("·")
                            .child(
                                text_button("cache-all", "全选本组")
                                    .tooltip("只选择本组中当前显示的分集")
                                    .disabled(!can_select_all)
                                    .on_click(cx.listener(|panel, _, _, cx| {
                                        panel.change_selection(None, Picker::check_visible, cx);
                                    })),
                            ),
                    ),
            )
            .child(self.episode_grid(picker.visible().len(), palette, cx))
    }

    fn episode_grid(&self, len: usize, palette: Palette, cx: &Context<Self>) -> Div {
        let panel = div()
            .relative()
            .rounded_md()
            .bg(palette.chrome_fill())
            .pt(px(GRID_INSET))
            .pb(px(GRID_INSET - CELL_GAP))
            .pl(px(GRID_INSET))
            .pr(px(ui::theme::SCROLLBAR_TRACK_WIDTH));
        if len == 0 {
            return panel.child(
                div()
                    .p_2()
                    .text_sm()
                    .text_color(rgb(palette.muted))
                    .child("没有匹配的分集"),
            );
        }
        let count = len.div_ceil(EPISODE_COLUMNS);
        let height =
            ((CELL_HEIGHT + CELL_GAP) * count as f32).min(GRID_MAX_HEIGHT - 2. * GRID_INSET + CELL_GAP);
        let owner = cx.weak_entity();
        let rows = uniform_list("cache-episode-picker", count, move |range, _, cx| {
            owner
                .update(cx, |panel, cx| panel.episode_rows(range, palette, cx))
                .unwrap_or_default()
        })
        .w_full()
        .h(px(height))
        .track_scroll(&self.episode_scroll)
        .on_scroll(ui::stop_vertical_scroll_propagation);
        panel
            .child(rows)
            .child(Scrollbar::vertical(&self.episode_scroll).id("cache-episode-scrollbar"))
    }

    fn episode_rows(
        &self,
        range: std::ops::Range<usize>,
        palette: Palette,
        cx: &Context<Self>,
    ) -> Vec<Div> {
        let Read::Ready(selection) = &self.selection else {
            return Vec::new();
        };
        let Ok(availability) = &selection.availability else {
            return Vec::new();
        };
        let picker = &selection.picker;
        let visible = picker.visible();
        let start = (range.start * EPISODE_COLUMNS).min(visible.len());
        let end = (range.end * EPISODE_COLUMNS).min(visible.len());
        visible[start..end]
            .chunks(EPISODE_COLUMNS)
            .map(|ids| {
                div()
                    .grid()
                    .grid_cols(EPISODE_COLUMNS as u16)
                    .w_full()
                    .h(px(CELL_HEIGHT + CELL_GAP))
                    .pb(px(CELL_GAP))
                    .gap(px(CELL_GAP))
                    .children(ids.iter().filter_map(|&id| {
                        self.episode_cell(picker, id, availability.available.contains(&id), palette, cx)
                    }))
            })
            .collect()
    }

    fn scope_selector(&self, picker: &Picker, palette: Palette, cx: &Context<Self>) -> Div {
        let catalog = picker.catalog();
        let parts_title = format!("当前分 P ({})", catalog.parts.len());
        let mut row = div().flex().items_center().gap_2().max_w_full();
        if picker.has_parts() && !catalog.groups.is_empty() {
            row = row.child(
                ui::page::segmented_filter("cache-scope")
                    .last_empty_space(div())
                    .child(Tab::from(parts_title))
                    .child(Tab::from("合集"))
                    .selected_index(usize::from(!picker.in_parts()))
                    .on_click(cx.listener(|panel, &index: &usize, window, cx| {
                        panel.change_scope(
                            |picker| {
                                if index == 0 {
                                    picker.show_parts()
                                } else {
                                    picker.group().is_some_and(|group| picker.show_group(group))
                                }
                            },
                            window,
                            cx,
                        );
                    })),
            );
        } else if picker.in_parts() {
            row = row.child(div().text_sm().child(parts_title));
        }
        if picker.in_parts() {
            return row;
        }
        let Some(index) = picker.group() else {
            return row;
        };
        let labels: Vec<_> = catalog
            .groups
            .iter()
            .map(|group| format!("{} ({})", group.title, group.episodes.len()))
            .collect();
        let label = &labels[index];
        if labels.len() == 1 {
            return row.child(div().min_w_0().truncate().text_sm().child(label.clone()));
        }
        let view = cx.weak_entity();
        let focus = self.group_focus.clone();
        row.child(
            soft_picker("cache-group", label, palette, cx)
                .max_w(px(180.))
                .tooltip(label.clone())
                .accessibility_label(format!("合集 · {label}"))
                .track_focus(&self.group_focus)
                .on_mouse_down(MouseButton::Left, move |_, window, cx| window.focus(&focus, cx))
                .dropdown_menu_with_anchor(gpui_kit::Anchor::TopCenter, move |mut menu, _, _| {
                    for (group, label) in labels.iter().enumerate() {
                        let view = view.clone();
                        menu = menu.item(
                            PopupMenuItem::new(label.clone()).checked(index == group).on_click(
                                move |_, window, cx| {
                                    let _ = view.update(cx, |panel, cx| {
                                        panel.change_scope(
                                            |picker| picker.show_group(group),
                                            window,
                                            cx,
                                        );
                                    });
                                },
                            ),
                        );
                    }
                    menu.scrollable(true).max_h(px(288.))
                }),
        )
    }

    fn episode_cell(
        &self,
        picker: &Picker,
        id: EpisodeIndex,
        enabled: bool,
        palette: Palette,
        cx: &Context<Self>,
    ) -> Option<Checkbox> {
        let catalog = picker.catalog();
        let episode = catalog.episode(id)?;
        let playing = self.origin == Origin::Playback && id == catalog.selected;
        let checked = enabled && picker.selected().contains(&id);
        let mut title = if episode.title.is_empty() {
            episode.video_title.clone()
        } else {
            episode.title.clone()
        };
        if !enabled {
            title.push_str(" · 已添加");
        }
        let accessibility_label = if playing {
            format!("{title} · 播放中")
        } else {
            title.clone()
        };
        Some(
            Checkbox::new(("cache-episode", id.get()))
                .h(px(CELL_HEIGHT))
                .min_w_0()
                .px_2()
                .items_center()
                .rounded(px(4.))
                .text_sm()
                .accessibility_label(accessibility_label)
                .tooltip(title.clone())
                .checked(checked)
                .disabled(!enabled)
                .when(checked, |row| row.bg(palette.selection_fill()))
                .when(enabled && !checked, |row| row.hover(move |row| row.bg(palette.hover_fill())))
                .child(
                    div()
                        .flex()
                        .min_w_0()
                        .items_center()
                        .gap_1()
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .when(!enabled, |title| title.text_color(rgb(palette.muted)))
                                .child(title),
                        )
                        .when(playing, |row| {
                            row.child(
                                div()
                                    .flex_none()
                                    .rounded(px(4.))
                                    .px_1()
                                    .bg(palette.accent_fill(0.10))
                                    .text_xs()
                                    .text_color(rgb(palette.muted))
                                    .child("播放中"),
                            )
                        }),
                )
                .on_change(cx.listener(move |panel, &checked, window, cx| {
                    let extend = window.modifiers().shift;
                    panel.change_selection(
                        Some(id),
                        |picker, available| picker.check(id, checked, extend, available),
                        cx,
                    );
                })),
        )
    }
}

impl Render for DownloadPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::current(window, cx);
        div()
            .rounded_lg()
            .border_1()
            .border_color(palette.panel_border())
            .bg(palette.surface_fill())
            .p_3()
            .child(match &self.selection {
                Read::Ready(selection) => self.ready(selection, palette, cx),
                Read::Idle | Read::Loading { .. } => ui::notice(palette, "正在读取缓存分集…", None),
                Read::Failed(error) => ui::request_notice(
                    palette,
                    "无法读取缓存分集",
                    error,
                    Button::new("retry-download-catalog")
                        .label("重试")
                        .on_click(cx.listener(|panel, _, _, cx| panel.load(cx))),
                ),
            })
    }
}

fn choice(qualities: &[Quality], previous: Option<u32>) -> Option<u32> {
    previous
        .filter(|id| qualities.iter().any(|quality| quality.id == *id))
        .or_else(|| qualities.first().map(|quality| quality.id))
}

fn quality_text(kind: Kind, quality: &Quality) -> (&str, Option<&str>) {
    let description = quality.label.as_str();
    match kind {
        Kind::Video => {
            let name = ui::quality::video_label(quality.id, description);
            (name, (!description.is_empty() && name != description).then_some(description))
        }
        Kind::Audio => (
            ui::quality::audio_label(quality.id, description),
            ui::quality::nominal_audio_bitrate(quality.id),
        ),
    }
}

fn quality_option(id: u32, name: &str, detail: Option<&str>) -> PopupMenuItem {
    let Some(detail) = detail else {
        return PopupMenuItem::new(name.to_owned());
    };
    let accessible = format!("{name} · {detail}");
    let name = name.to_owned();
    let detail = detail.to_owned();
    PopupMenuItem::element(move |_, _| {
        let detail = detail.clone();
        div()
            .id(("cache-quality-option", id as usize))
            .flex_1()
            .min_w_0()
            .truncate()
            .child(name.clone())
            .managed_tooltip(move |window, cx| Tooltip::new(detail.clone()).build(window, cx))
    })
    .accessibility_label(accessible)
}

fn flow() -> Div {
    div().flex().flex_wrap().items_center().gap_2()
}

fn soft_picker(id: impl Into<ElementId>, label: &str, palette: Palette, cx: &App) -> Button {
    ui::browse::filter_select(
        id,
        ui::browse::FilterSelection::ValueOnly { placeholder: label, selected: None },
        palette,
        cx,
    )
    .h(px(24.))
    .min_w_0()
    .max_w_full()
}

fn reveal_current(scroll: &UniformListScrollHandle, picker: &Picker) {
    let position = picker
        .visible()
        .iter()
        .position(|&id| id == picker.catalog().selected)
        .unwrap_or(0);
    scroll.0.borrow().base_handle.set_offset(Default::default());
    scroll.scroll_to_item(position / EPISODE_COLUMNS, ScrollStrategy::Nearest);
}

fn available(catalog: &Catalog, kind: Kind, cx: &App) -> Result<BTreeSet<EpisodeIndex>, String> {
    let entity = downloads::global(cx);
    let queue = entity.read(cx);
    let entries = match queue.entries() {
        Ok(entries) => entries,
        Err(message) if queue.opening() => return Err(message.to_owned()),
        Err(_) => &[],
    };
    let queued: HashSet<_> = entries
        .iter()
        .filter(|entry| entry.options.kind() == kind)
        .map(|entry| (&entry.episode.bvid, entry.episode.cid))
        .collect();
    Ok(catalog
        .entries()
        .filter_map(|(id, episode)| (!queued.contains(&(&episode.bvid, episode.cid))).then_some(id))
        .collect())
}

fn text_button(id: &'static str, label: &'static str) -> Button {
    Button::new(id).text().small().label(label)
}

#[cfg(test)]
mod tests {
    use std::num::{NonZeroU32, NonZeroU64};
    use app_core::{download::Episode, links::Bvid};
    use super::*;

    #[test]
    fn filtering_changes_select_all_without_losing_hidden_selections() {
        let bvid = Bvid::from_aid(NonZeroU64::MIN).unwrap();
        let entries = (1..=100)
            .map(|part| Episode {
                bvid: bvid.clone(),
                aid: None,
                cid: NonZeroU64::new(u64::from(part)).unwrap(),
                part: NonZeroU32::new(part).unwrap(),
                episode_id: None,
                video_title: String::new(),
                title: String::new(),
                cover: None,
                duration_ms: 0,
                group: None,
            })
            .collect();
        let mut picker = Picker::new(Catalog::new(entries, vec![], (&bvid, NonZeroU64::MIN)).unwrap());
        let mut availability = EpisodeAvailability {
            available: picker.visible().iter().copied().collect(),
            count: 0,
            can_select_all: false,
        };
        assert!(picker.filter("p100"));
        availability.update(&picker);
        assert_eq!(availability.count, 1);
        assert!(availability.can_select_all);
        assert!(picker.check_visible(&availability.available));
        availability.update(&picker);
        assert_eq!(availability.count, 2);
        assert!(!availability.can_select_all);
        assert!(picker.filter(""));
        availability.update(&picker);
        assert!(availability.can_select_all);
        assert_eq!(availability.count, 2);
    }
}
