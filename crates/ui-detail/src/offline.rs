use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    time::Duration,
};

use media_core::{
    playback::{PlaybackInfo, Status},
    playlist::{EndBehavior, Playlist},
};

use app_core::history::ResumePoint;
use app_core::offline::{Entry, Key, MediaAvailability, Metadata, Options, State, UpdateKind};
use app_core::{
    RequestError,
    download::Source,
    links::{SpaceLink, VideoId, VideoLink},
    streams::{AudioQuality, VideoQuality},
};
use gpui_kit::{
    App, Context, Div, ElementId, Entity, FocusHandle, FontWeight, Subscription, Task, Window,
    component::{
        Disableable, Icon, Sizable,
        button::{Button, ButtonVariants},
    },
    div,
    prelude::*,
    px, rgb,
};

use ui_core::snapshot::Load;
use ui_downloads::{self as downloads, DownloadPanel, Origin, RefreshRequest, Refreshed};
use ui_core::actions::OpenContentLink;
use ui_core::actions::OpenSpace;
use ui_kit::ui::{
    self,
    player::shell::{details_chevron, details_drawer, footer_section},
    scroll_latch::ScrollFrame,
};

use super::{
    DetailView, Playback, PlaybackKind, PlaybackMode, PlaybackStart, ReadyVideo, SidebarTab,
    episodes::{EpisodeListLayout, EpisodeList, QueueRows},
    join_metadata, timestamp,
};

pub(super) struct CachedPlayback {
    pub(super) playlist: Playlist<Key>,
    pub(super) completed: Vec<CachedEpisode>,
    pub(super) info: Metadata,
    pub(super) cover: Option<PathBuf>,
    pub(super) waiting_for_queue: bool,
    _events: [Subscription; 2],
}

impl CachedPlayback {
    pub(super) fn current_row(&self) -> Option<usize> {
        self.completed
            .binary_search_by_key(&self.playlist.current_index(), |entry| entry.index)
            .ok()
    }
}

pub(super) struct CachedEpisode {
    pub(super) index: usize,
    entry_index: usize,
    pub(super) title: String,
    pub(super) duration: Option<Duration>,
}

fn completed_episodes(playlist: &Playlist<Key>, entries: &[Entry]) -> Vec<CachedEpisode> {
    let ready: HashMap<_, _> = entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| entry.state == State::Complete)
        .map(|(i, entry)| (entry.key(), (i, &entry.episode)))
        .collect();
    playlist
        .entries()
        .iter()
        .enumerate()
        .filter_map(|(index, key)| {
            let &(entry_index, episode) = ready.get(key)?;
            let title = if episode.title.is_empty() {
                &episode.video_title
            } else {
                &episode.title
            };
            Some(CachedEpisode {
                index,
                entry_index,
                title: title.clone(),
                duration: (episode.duration_ms > 0).then(|| Duration::from_millis(episode.duration_ms)),
            })
        })
        .collect()
}

impl DetailView {
    pub fn offline(
        playlist: Playlist<Key>,
        timer: Entity<ui_kit::ui::player::shutdown::Timer>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut view = Self::build_offline(playlist, timer, window, cx);
        view.load_cached(cx);
        view.play_on_load = true;
        cx.defer_in(window, |view, window, cx| {
            if std::mem::take(&mut view.play_on_load) {
                view.play(window, cx);
            }
        });
        view
    }

    pub(super) fn build_offline(
        playlist: Playlist<Key>,
        timer: Entity<ui_kit::ui::player::shutdown::Timer>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let link = VideoLink {
            id: VideoId::Bv(playlist.current().bvid.clone()),
            part: None,
            start: None,
        };
        let queue = downloads::global(cx);
        let refreshed = cx.subscribe(&queue, |view, _, event: &Refreshed, cx| {
            if view
                .mode
                .cached()
                .is_none_or(|cached| *cached.playlist.current() != event.key)
            {
                return;
            }
            match event.kind {
                UpdateKind::Danmaku => view.load_cached_danmaku(cx),
                UpdateKind::PlayInfo | UpdateKind::Sponsor | UpdateKind::Volume => {
                    if let Some(info) = view
                        .cached_entry(cx)
                        .and_then(|entry| view.api.offline().metadata(entry).ok())
                    {
                        if let Some(cached) = view.mode.cached_mut() {
                            cached.info = info;
                        }
                        if event.kind == UpdateKind::PlayInfo {
                            view.load_cached_timeline(cx);
                        }
                    }
                }
                UpdateKind::Group => {}
            }
            cx.notify();
        });
        let completed = completed_episodes(&playlist, queue.read(cx).entries().unwrap_or_default());
        let observed = cx.observe_in(&queue, window, |view, queue, window, cx| {
            if let Some(playback) = view.mode.cached_mut() {
                let queue = queue.read(cx);
                playback.completed =
                    completed_episodes(&playback.playlist, queue.entries().unwrap_or_default());
                if playback.waiting_for_queue && !queue.opening() {
                    playback.waiting_for_queue = false;
                    view.activate(window, cx);
                }
                cx.notify();
            }
        });
        let mut view = Self::build(
            PlaybackMode::Offline {
                link,
                playback: CachedPlayback {
                    playlist,
                    completed,
                    info: Metadata::default(),
                    cover: None,
                    waiting_for_queue: false,
                    _events: [refreshed, observed],
                },
                info: LocalInfo::new(cx),
            },
            Default::default(),
            timer,
            window,
            cx,
        );
        view.media.audio_only = view.playback_kind() == PlaybackKind::OfflineAudio;
        if !view.media.audio_only
            && view
                .cached_entry(cx)
                .is_some_and(|entry| entry.episode.episode_id.is_some())
        {
            view.layout = super::LayoutChoice::Selected(view.media_prefs.layouts.bangumi);
        }
        view
    }

    pub(super) fn cached_entry<'a>(&self, cx: &'a Context<Self>) -> Option<&'a Entry> {
        let cached = self.mode.cached()?;
        let key = cached.playlist.current();
        let queue = downloads::global(cx).read(cx);
        cached
            .current_row()
            .and_then(|row| queue.entries().ok()?.get(cached.completed[row].entry_index))
            .filter(|entry| entry.has_key(key))
            .or_else(|| queue.get(key))
            .filter(|entry| entry.state == State::Complete)
    }

    pub(super) fn load_cached(&mut self, cx: &mut Context<Self>) {
        if let Some(info) = self.mode.local_info_mut() {
            info.panel = None;
            info.bytes = None;
            info.measure = None;
        }
        let Some(entry) = self.cached_entry(cx).cloned() else {
            let message = downloads::global(cx)
                .read(cx)
                .entries()
                .err()
                .unwrap_or("本集缓存已删除。");
            self.detail = Load::Failed(RequestError::Unavailable(message.into()));
            cx.notify();
            return;
        };
        let link = VideoLink {
            id: VideoId::Bv(entry.episode.bvid.clone()),
            part: Some(entry.episode.part),
            start: None,
        };
        let detail = entry.episode.local_detail();
        let position = self.read_cached_position(cx);
        let start = PlaybackStart::resolve(&detail, &link, position);
        if let PlaybackMode::Offline { link: selected, playback, .. } = &mut self.mode {
            *selected = link;
            playback.cover = self.api.offline().cover(&entry);
            playback.info = self.api.offline().metadata(&entry).unwrap_or_default();
        }
        self.detail = Load::Ready(ReadyVideo {
            metadata_saved: None,
            saved_revision: ui_core::accounts::AccountChanges::revision(
                cx,
                app_core::accounts::Purpose::History,
            ),
            detail: std::sync::Arc::new(detail),
            start,
            saved: Ok(position),
        });
        let api = self.api.clone();
        self.measure_local_media(cx, move || match api.offline().media_availability(&entry) {
            MediaAvailability::Available { bytes } if bytes > 0 => Some(bytes),
            _ => None,
        });
        self.load_cached_danmaku(cx);
        self.reset_session_controls();
        cx.notify();
    }

    pub(super) fn read_cached_position(&self, cx: &Context<Self>) -> Option<ResumePoint> {
        if self.restart_is_private() || cx.global::<ui_core::incognito::Incognito>().is_enabled() {
            return None;
        }
        let entry = self.cached_entry(cx)?;
        resume(entry, entry.position_ms)
    }

    pub(super) fn save_cached_position(
        &mut self,
        position: Duration,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        let entry = self.cached_entry(cx)?;
        let key = entry.key();
        let millis = u64::try_from(position.as_millis()).unwrap_or(u64::MAX);
        let point = resume(entry, millis);
        let result = downloads::global(cx).update(cx, |queue, cx| queue.save_position(&key, millis, cx));
        let error = result.as_ref().err().cloned();
        if let Load::Ready(video) = &mut self.detail {
            video.saved = result.map(|()| point);
        }
        error
    }

    pub(super) fn select_cached(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(cached) = self.mode.cached() else {
            return;
        };
        if index == cached.playlist.current_index() {
            return;
        }
        self.history_pending = false;
        self.return_playback = None;
        self.timer.update(cx, |timer, cx| timer.cancel_waiting(cx));
        self.stop_for_episode_switch(false, window, cx);
        if let Some(cached) = self.mode.cached_mut() {
            cached.playlist.select(index);
        }
        if self.playback_kind() == PlaybackKind::OfflineAudio {
            self.media.audio_only = true;
        }
        self.load_cached(cx);
        self.play(window, cx);
    }

    pub(super) fn finish_cached_episode(
        &mut self,
        behavior: Option<EndBehavior>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(cached) = self.mode.cached_mut() else {
            return false;
        };
        let entity = downloads::global(cx);
        let queue = entity.read(cx);
        cached.completed = completed_episodes(&cached.playlist, queue.entries().unwrap_or_default());
        let Some(previous) = cached.current_row() else {
            return false;
        };
        if cached.completed.len() != cached.playlist.entries().len() {
            let entries = cached
                .completed
                .iter()
                .map(|row| cached.playlist.entries()[row.index].clone())
                .collect();
            let Some(playlist) = Playlist::new(entries, previous, cached.playlist.order()) else {
                return false;
            };
            cached.playlist = playlist;
            for (index, row) in cached.completed.iter_mut().enumerate() {
                row.index = index;
            }
        }
        if cached
            .playlist
            .on_finished(behavior.unwrap_or(EndBehavior::Stop))
            .is_none()
        {
            return false;
        }
        let next = cached.playlist.current_index();
        cached.playlist.select(previous);
        if next == previous {
            self.toggle(window, cx);
        } else {
            self.select_cached(next, window, cx);
        }
        true
    }

    pub(super) fn download_source(&self) -> Option<Source> {
        let Load::Ready(video) = &self.detail else {
            return None;
        };
        if !self.playback_kind().supports_download_panel() || video.detail.interactive {
            return None;
        }
        Some(match self.bangumi_episode() {
            Some(id) => Source::Episode(id),
            None => Source::Video(VideoLink {
                id: VideoId::Bv(video.detail.bvid.clone()),
                part: self.selected_part(),
                start: None,
            }),
        })
    }

    pub(super) fn open_download_panel(
        &mut self,
        source: Source,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.download_panel.is_none() {
            self.download_panel =
                Some(cx.new(|cx| DownloadPanel::new(source, Origin::Playback, window, cx)));
            cx.notify();
        }
    }

    pub(super) fn download_button(&self, cx: &Context<Self>) -> Option<Button> {
        let source = self.download_source()?;
        let label = if self.download_panel.is_some() {
            "收起缓存面板"
        } else if matches!(source, Source::Episode(_)) {
            "缓存番剧"
        } else {
            "缓存视频"
        };
        Some(
            self.tool_button("cache-video", "download", label, self.download_panel.is_some())
                .size(px(28.))
                .rounded(px(6.))
                .on_click(cx.listener(move |view, _, window, cx| {
                    if view.download_panel.take().is_none() {
                        view.open_download_panel(source.clone(), window, cx);
                    }
                    cx.notify();
                })),
        )
    }

    pub(super) fn cached_information(&self, cx: &Context<Self>) -> Option<Div> {
        let cached = self.mode.cached()?;
        let info = self.mode.local_info()?;
        let entry = self.cached_entry(cx)?;
        let link = self.external_video_link()?.to_url();
        let entity = downloads::global(cx);
        let queue = entity.read(cx);
        let key = cached.playlist.current().clone();
        let notice = queue.player_refresh_notice(&key).map(str::to_owned);
        let has_clips = !cached.info.clips.is_empty();
        let audio = self.playback_kind() == PlaybackKind::OfflineAudio;
        let specifications = cache_specifications(entry.options);
        let size = info.bytes.map(ui::format_bytes);
        let media = media_information(self.local_status());
        let metadata = join_metadata([
            specifications.clone(),
            media.summary(),
            size.clone(),
            (self.danmaku.cached_count() > 0)
                .then(|| format!("已缓存 {} 条弹幕", self.danmaku.cached_count())),
            has_clips.then(|| format!("{} 个空降片段", cached.info.clips.len())),
            notice,
        ]);
        let actions = flow()
            .gap_1()
            .when(!audio, |actions| {
                actions.child(
                    ui::chip("refresh-cached-danmaku", "更新弹幕", false, self.palette)
                        .disabled(queue.refreshing())
                        .on_click(cx.listener(move |_, _, _, cx| {
                            downloads::global(cx).update(cx, |queue, cx| {
                                queue.refresh(RefreshRequest::PlayerDanmaku(&key), cx)
                            });
                        })),
                )
            })
            .when(has_clips, |actions| {
                actions.child(self.local_disclosure(LocalPanel::Clips, info, cx))
            })
            .child(ui::chip("cached-online", "在线查看", false, self.palette).on_click(
                move |_, window, cx| {
                    window.dispatch_action(Box::new(OpenContentLink(link.clone())), cx);
                },
            ))
            .child(self.local_disclosure(LocalPanel::Details, info, cx));
        let badge = if audio { "离线音频" } else { "离线缓存" };
        let bar = information_bar(
            flow().child(self.local_badge(badge)).children(self.cached_author()),
            actions,
        );
        Some(
            footer_section()
                .child(bar)
                .children(metadata.map(|text| self.information_caption(text)))
                .children(match info.panel {
                    Some(LocalPanel::Details) => {
                        let title = if entry.episode.video_title.trim().is_empty() {
                            entry.episode.title.clone()
                        } else {
                            entry.episode.video_title.clone()
                        };
                        Some(
                            self.local_panel(title)
                                .children(
                                    (!entry.episode.title.trim().is_empty()
                                        && entry.episode.title != entry.episode.video_title
                                        && !entry.episode.video_title.trim().is_empty())
                                    .then(|| self.local_field("分集", entry.episode.title.clone())),
                                )
                                .children(specifications.map(|text| self.local_field("媒体规格", text)))
                                .children(size.map(|text| self.local_field("缓存大小", text)))
                                .child(
                                    self.local_field(
                                        "缓存目录",
                                        entry.directory().display().to_string(),
                                    ),
                                )
                                .child(self.copy_field(
                                    "cached-bvid",
                                    "BV 号",
                                    "复制 BV 号",
                                    entry.episode.bvid.to_string(),
                                )),
                        )
                    }
                    Some(LocalPanel::Clips) if has_clips => Some(
                        details_drawer(self.palette)
                            .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child("空降片段"))
                            .child(flow().children(cached.info.clips.iter().enumerate().map(
                                |(index, marker)| {
                                    let start = marker.start;
                                    ui::chip(
                                        ("cached-clip", index),
                                        format!(
                                            "{} · {} 至 {}",
                                            marker.title,
                                            timestamp(start),
                                            timestamp(marker.end)
                                        ),
                                        false,
                                        self.palette,
                                    )
                                    .on_click(cx.listener(
                                        move |view, _, _, cx| {
                                            view.seek_to(start);
                                            cx.notify();
                                        },
                                    ))
                                },
                            ))),
                    ),
                    _ => None,
                }),
        )
    }

    fn cached_author(&self) -> Option<Div> {
        let Load::Ready(video) = &self.detail else {
            return None;
        };
        let name = video.detail.owner.trim();
        if name.is_empty() {
            return None;
        }
        let name = name.to_owned();
        Some(match video.detail.owner_id {
            Some(owner) => {
                div()
                    .min_w_0()
                    .child(ui::chip("cached-owner", name, false, self.palette).on_click(
                        move |_, window, cx| {
                            window.dispatch_action(Box::new(OpenSpace(SpaceLink::home(owner))), cx);
                        },
                    ))
            }
            None => div().min_w_0().text_sm().font_weight(FontWeight::SEMIBOLD).child(name),
        })
    }

    pub(super) fn cached_has_lists(&self) -> bool {
        self.has_cached_danmaku() || self.mode.cached().is_some_and(|cached| cached.completed.len() > 1)
    }

    fn has_cached_danmaku(&self) -> bool {
        !self.media.audio_only && self.danmaku.cached_count() > 0
    }

    pub(super) fn cached_lists(
        &mut self,
        frame: &ScrollFrame<ElementId>,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let playlist = self.mode.cached()?.completed.len() > 1;
        let danmaku = self.has_cached_danmaku();
        let selected = CachedList::visible(playlist, danmaku, self.sidebar_tab)?;
        if selected == CachedList::Danmaku {
            self.ensure_cached_danmaku_list(cx);
        }
        let tabs = ui::player::sidebar_tabs(self.palette).children(
            [(CachedList::Playlist, playlist), (CachedList::Danmaku, danmaku)]
                .into_iter()
                .filter(|&(_, available)| available)
                .map(|(tab, _)| {
                    let label = match tab {
                        CachedList::Playlist => "播放列表",
                        CachedList::Danmaku => "弹幕列表",
                    };
                    ui::chip(label, label, selected == tab, self.palette).on_click(cx.listener(
                        move |view, _, _, cx| {
                            view.sidebar_tab = match tab {
                                CachedList::Playlist => None,
                                CachedList::Danmaku => Some(SidebarTab::Danmaku),
                            };
                            cx.notify();
                        },
                    ))
                }),
        );
        let body = match selected {
            CachedList::Playlist => Some(self.episode_choices(
                QueueRows::offline(self.mode.cached()?),
                EpisodeListLayout::Bounded {
                    height: 224.,
                    frame,
                    tab: SidebarTab::Episodes(EpisodeList::Playlist),
                },
                None,
                cx,
            )),
            CachedList::Danmaku => self
                .sidebar_danmaku_list(Some(224.), false, frame, cx)
                .map(IntoElement::into_any_element),
        };
        Some(div().flex().flex_col().gap_2().child(tabs).children(body))
    }

    pub(super) fn init_file_information(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.mode.file_path().map(Path::to_owned) else {
            return;
        };
        self.measure_local_media(cx, move || {
            std::fs::metadata(path)
                .ok()
                .filter(|item| item.is_file())
                .map(|file| file.len())
        });
    }

    fn measure_local_media(
        &mut self,
        cx: &mut Context<Self>,
        measure: impl FnOnce() -> Option<u64> + Send + 'static,
    ) {
        let Some(info) = self.mode.local_info_mut() else {
            return;
        };
        info.measure = Some(cx.spawn(async move |view, cx| {
            let bytes = cx.background_executor().spawn(async move { measure() }).await;
            let _ = view.update(cx, |view, cx| {
                if let Some(info) = view.mode.local_info_mut() {
                    info.bytes = bytes;
                    info.measure.take();
                    cx.notify();
                }
            });
        }));
    }

    pub(super) fn expand_audio_details(&mut self) {
        if self.mode.file_path().is_none() {
            return;
        }
        let media = media_information(self.local_status());
        if let Some(info) = self.mode.local_info_mut() {
            info.video = media.video();
            info.panel = Some(LocalPanel::Details);
        }
    }

    pub(super) fn file_information(&self, path: &Path, cx: &Context<Self>) -> Option<Div> {
        let info = self.mode.local_info()?;
        let media = media_information(self.local_status());
        let size = info.bytes.map(ui::format_bytes);
        let summary = join_metadata([media.summary(), size.clone()]);
        let name = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy();
        let reveal = path.to_owned();
        let reveal_label = if cfg!(target_os = "macos") {
            "在访达中显示"
        } else {
            "打开所在文件夹"
        };
        let actions = flow()
            .gap_1()
            .child(ui::chip("file-reveal", reveal_label, false, self.palette).on_click(
                move |_, _, cx| {
                    if cfg!(target_os = "macos") {
                        cx.reveal_path(&reveal);
                    } else if let Some(parent) = reveal.parent() {
                        cx.open_with_system(parent);
                    }
                },
            ))
            .child(self.local_disclosure(LocalPanel::Details, info, cx));
        Some(
            footer_section()
                .gap_2()
                .child(information_bar(
                    flow()
                        .min_w_0()
                        .child(self.local_badge("本地文件"))
                        .children(summary.map(|text| self.information_caption(text))),
                    actions,
                ))
                .when(info.panel == Some(LocalPanel::Details), |content| {
                    content.child(
                        self.local_panel(name.into_owned())
                            .child(self.copy_field(
                                "local-file-path",
                                "完整路径",
                                "复制路径",
                                path.display().to_string(),
                            ))
                            .children(size.map(|text| self.local_field("文件大小", text)))
                            .children(
                                media
                                    .video()
                                    .or_else(|| info.video.clone())
                                    .map(|text| self.local_field("视频轨道", text)),
                            )
                            .children(media.audio().map(|text| self.local_field("音频轨道", text))),
                    )
                }),
        )
    }

    pub(super) fn dismiss_local_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(info) = self.mode.local_info_mut() else {
            return false;
        };
        let Some(panel) = info.panel.take() else {
            return false;
        };
        window.focus(info.trigger(panel), cx);
        cx.notify();
        true
    }

    fn local_status(&self) -> Option<&Status> {
        match &self.playback {
            Playback::Active { status, .. } => Some(status),
            _ => None,
        }
    }

    fn local_badge(&self, label: &'static str) -> Div {
        ui::badge(self.palette, label, Some(self.palette.info), true)
    }

    fn local_disclosure(&self, panel: LocalPanel, info: &LocalInfo, cx: &Context<Self>) -> Button {
        let (id, label) = match panel {
            LocalPanel::Details => ("local-playback-details", "详情"),
            LocalPanel::Clips => ("cached-clips", "空降片段"),
        };
        let open = info.panel == Some(panel);
        ui::chip(id, label, open, self.palette)
            .aria_expanded(open)
            .track_focus(info.trigger(panel))
            .child(details_chevron(open))
            .on_click(cx.listener(move |view, _, window, cx| {
                if let Some(info) = view.mode.local_info_mut() {
                    info.panel = (info.panel != Some(panel)).then_some(panel);
                    window.focus(info.trigger(panel), cx);
                    cx.notify();
                }
            }))
    }

    fn local_panel(&self, title: impl Into<gpui_kit::SharedString>) -> Div {
        details_drawer(self.palette).gap_0().p_0().child(
            div()
                .px_3()
                .py_2()
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .child(title.into()),
        )
    }

    fn local_field(&self, label: &'static str, value: String) -> Div {
        div()
            .flex()
            .items_start()
            .gap_2()
            .min_w_0()
            .px_3()
            .py(px(6.))
            .text_sm()
            .line_height(px(22.))
            .border_t_1()
            .border_color(self.palette.panel_border())
            .child(
                div()
                    .w(px(76.))
                    .flex_none()
                    .text_color(rgb(self.palette.muted))
                    .child(label),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .font_features(ui::tabular_numbers())
                    .child(value),
            )
    }

    fn copy_field(
        &self,
        id: &'static str,
        label: &'static str,
        action: &'static str,
        value: String,
    ) -> Div {
        self.local_field(label, value.clone()).child(
            ui::feedback::copy_button(id, "复制", value, move |button| {
                button.small().ghost().flex_none().h(px(22.)).w(px(84.)).tooltip(action)
            })
            .icon(Icon::empty().path("iconoir/copy.svg").size(px(14.))),
        )
    }

    fn information_caption(&self, text: String) -> Div {
        ui::caption(self.palette)
            .min_w_0()
            .text_sm()
            .text_color(rgb(self.palette.meta))
            .font_features(ui::tabular_numbers())
            .child(text)
    }
}

pub(super) struct LocalInfo {
    panel: Option<LocalPanel>,
    details: FocusHandle,
    clips: FocusHandle,
    video: Option<String>,
    bytes: Option<u64>,
    measure: Option<Task<()>>,
}

impl LocalInfo {
    pub(super) fn new(cx: &App) -> Self {
        Self {
            panel: None,
            details: cx.focus_handle().tab_stop(true),
            clips: cx.focus_handle().tab_stop(true),
            video: None,
            bytes: None,
            measure: None,
        }
    }

    fn trigger(&self, panel: LocalPanel) -> &FocusHandle {
        match panel {
            LocalPanel::Details => &self.details,
            LocalPanel::Clips => &self.clips,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LocalPanel {
    Details,
    Clips,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CachedList {
    Playlist,
    Danmaku,
}

impl CachedList {
    fn visible(playlist: bool, danmaku: bool, requested: Option<SidebarTab>) -> Option<Self> {
        match (playlist, danmaku, requested) {
            (_, true, Some(SidebarTab::Danmaku)) | (false, true, _) => Some(Self::Danmaku),
            (true, _, _) => Some(Self::Playlist),
            _ => None,
        }
    }
}

fn cache_specifications(options: Options) -> Option<String> {
    let (video, audio) = match options {
        Options::Video { video, audio, .. } => (Some(video), audio),
        Options::Audio { audio_quality } => (None, Some(audio_quality)),
    };
    join_metadata([
        video
            .and_then(VideoQuality::from_code)
            .map(|quality| format!("缓存画质 {}", quality.label())),
        audio
            .and_then(AudioQuality::from_code)
            .map(|quality| format!("缓存音质 {}", quality.label())),
    ])
}

#[derive(Default)]
struct MediaInformation {
    resolution: Option<String>,
    fps: Option<String>,
    video_codec: Option<String>,
    pixel_format: Option<String>,
    bit_depth: Option<String>,
    audio_codec: Option<String>,
    sample_rate: Option<String>,
    channels: Option<String>,
}

impl MediaInformation {
    fn summary(&self) -> Option<String> {
        join_metadata([
            self.resolution.clone(),
            self.fps.clone(),
            self.video_codec.clone(),
            self.audio_codec.clone(),
        ])
    }

    fn video(&self) -> Option<String> {
        join_metadata([
            self.resolution.clone(),
            self.fps.clone(),
            self.video_codec.clone(),
            self.pixel_format.clone(),
            self.bit_depth.clone(),
        ])
    }

    fn audio(&self) -> Option<String> {
        join_metadata([
            self.audio_codec.clone(),
            self.sample_rate.clone(),
            self.channels.clone(),
        ])
    }
}

fn media_information(status: Option<&Status>) -> MediaInformation {
    let Some(status) = status else {
        return MediaInformation::default();
    };
    let (video, audio) = status
        .info
        .as_deref()
        .map_or((None, None), |PlaybackInfo { video, audio, .. }| {
            (video.as_ref(), audio.as_ref())
        });
    MediaInformation {
        resolution: video
            .and_then(|video| video.resolution)
            .or(status.display_size)
            .filter(|&[width, height]| width > 0 && height > 0)
            .map(|[width, height]| format!("{width}×{height}")),
        fps: video
            .and_then(|video| video.source_fps)
            .filter(|fps| fps.is_finite() && *fps > 0.)
            .map(|fps| format!("{} fps", ui::player::statistics::source_fps(fps))),
        video_codec: video.and_then(|video| codec_label(video.codec.as_deref())),
        pixel_format: video.and_then(|video| video.color.pixel_format.clone()),
        bit_depth: video
            .and_then(|video| video.color.bit_depth)
            .filter(|&depth| depth > 0)
            .map(|depth| format!("{depth}-bit")),
        audio_codec: audio.and_then(|audio| codec_label(audio.codec.as_deref())),
        sample_rate: audio
            .and_then(|audio| audio.sample_rate)
            .filter(|&rate| rate > 0)
            .map(|rate| format!("{rate} Hz")),
        channels: audio.and_then(|audio| {
            audio
                .channels
                .as_ref()
                .filter(|text| !text.trim().is_empty())
                .cloned()
                .or_else(|| {
                    audio
                        .channel_count
                        .filter(|&count| count > 0)
                        .map(|count| format!("{count} 声道"))
                })
        }),
    }
}

fn codec_label(codec: Option<&str>) -> Option<String> {
    Some(
        match codec?.trim() {
            "" => return None,
            "h264" => "H.264",
            "hevc" => "HEVC",
            "av1" => "AV1",
            "vp9" => "VP9",
            "aac" => "AAC",
            "flac" => "FLAC",
            codec => codec,
        }
        .to_owned(),
    )
}

fn information_bar(identity: Div, actions: Div) -> Div {
    flow()
        .justify_between()
        .child(identity.flex_auto().min_w_0().max_w_full())
        .child(actions.ml_auto().max_w_full())
}

fn resume(entry: &Entry, millis: u64) -> Option<ResumePoint> {
    (millis > 0).then_some(ResumePoint {
        cid: entry.episode.cid,
        part: entry.episode.part,
        position: Duration::from_millis(millis),
    })
}

fn flow() -> Div {
    div().flex().flex_wrap().items_center().gap_2()
}

#[cfg(test)]
mod tests {
    use super::*;
    use media_core::playback::{AudioStreamInfo, VideoStreamInfo};

    #[test]
    fn completed_rows_preserve_playlist_indices_across_removed_and_pending_entries() {
        use std::num::{NonZeroU32, NonZeroU64};
        use app_core::{accounts::Identity, download::Episode, links::Bvid};
        let entry = |id| {
            let mut entry = Entry::new(
                Episode {
                    bvid: Bvid::from_aid(NonZeroU64::MIN).unwrap(),
                    aid: None,
                    cid: NonZeroU64::new(id).unwrap(),
                    part: NonZeroU32::MIN,
                    episode_id: None,
                    video_title: format!("视频 {id}"),
                    title: String::new(),
                    cover: None,
                    duration_ms: id * 1000,
                    group: None,
                },
                Options::Audio { audio_quality: 30280 },
                Identity::Guest,
                PathBuf::new(),
            );
            entry.state = State::Complete;
            entry
        };
        let mut entries = [entry(1), entry(2), entry(3)];
        entries[1].state = State::Queued;
        let playlist = Playlist::new(
            vec![entries[2].key(), entry(4).key(), entries[1].key(), entries[0].key()],
            0,
            media_core::playlist::Order::Reverse,
        )
        .unwrap();
        let rows = completed_episodes(&playlist, &entries);
        assert_eq!(rows.len(), 2);
        assert_eq!((rows[0].index, rows[0].entry_index), (0, 2));
        assert_eq!((rows[1].index, rows[1].entry_index), (3, 0));
        assert_eq!(rows[0].title, "视频 3");
        assert_eq!(rows[0].duration, Some(Duration::from_secs(3)));
    }

    #[test]
    fn cached_lists_only_show_available_content() {
        use CachedList::{Danmaku, Playlist};

        assert_eq!(CachedList::visible(false, false, None), None);
        assert_eq!(CachedList::visible(true, false, Some(SidebarTab::Danmaku)), Some(Playlist));
        assert_eq!(CachedList::visible(false, true, None), Some(Danmaku));
        assert_eq!(CachedList::visible(true, true, None), Some(Playlist));
        assert_eq!(CachedList::visible(true, true, Some(SidebarTab::Danmaku)), Some(Danmaku));
    }

    #[test]
    fn local_track_summary_uses_available_stream_properties() {
        let status = Status {
            display_size: Some([1280, 720]),
            info: Some(
                PlaybackInfo {
                    video: Some(VideoStreamInfo {
                        resolution: Some([1920, 1080]),
                        source_fps: Some(24000. / 1001.),
                        codec: Some("hevc".into()),
                        ..Default::default()
                    }),
                    audio: Some(AudioStreamInfo {
                        codec: Some("aac".into()),
                        sample_rate: Some(48000),
                        channel_count: Some(2),
                        ..Default::default()
                    }),
                    ..Default::default()
                }
                .into(),
            ),
            ..Default::default()
        };

        let media = media_information(Some(&status));
        assert_eq!(media.summary().as_deref(), Some("1920×1080 · 23.976 fps · HEVC · AAC"));
        assert_eq!(media.audio().as_deref(), Some("AAC · 48000 Hz · 2 声道"));
        assert!(media_information(None).summary().is_none());
    }

    #[test]
    fn audio_cache_specs_omit_video_quality_and_unknown_options() {
        let audio = Options::Audio { audio_quality: AudioQuality::Kbps192.code() };
        assert_eq!(cache_specifications(audio).as_deref(), Some("缓存音质 192 kbps"));
        assert!(cache_specifications(Options::Audio { audio_quality: 0 }).is_none());
    }
}
