use gpui_kit::component::tooltip::ManagedTooltipExt as _;
use std::{collections::HashMap, time::Duration};

use app_core::streams::{CdnEndpoint, is_pcdn_host};
use gpui_kit::{
    Context, Div, EventEmitter, Task,
    assets::IconName,
    component::{
        Disableable, Icon, Sizable,
        button::{Button, ButtonVariants},
        tooltip::Tooltip,
    },
    div,
    prelude::*,
    px, rgb,
};

use ui_core::{
    preferences::media::{CdnKind, MediaChange},
    services::application,
};

use crate::ui::{Palette, player, tabular_numbers};

const PROBES_AT_ONCE: usize = 4;

#[derive(Default)]
pub struct CdnProbe {
    lines: Vec<ProbeLine>,
    _task: Option<Task<()>>,
}

pub struct ProbeLine {
    host: String,
    latency: Latency,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Latency {
    Measured(Duration),
    Pending,
    Failed,
}

impl CdnProbe {
    pub fn start<V: 'static>(
        endpoints: Vec<CdnEndpoint>,
        current: impl Fn(&mut V) -> Option<&mut Self> + 'static,
        cx: &mut Context<V>,
    ) -> Self {
        let lines = endpoints
            .iter()
            .map(|endpoint| ProbeLine {
                host: endpoint.host.clone(),
                latency: Latency::Pending,
            })
            .collect();
        if endpoints.is_empty() {
            return Self::default();
        }
        let app = application(cx);
        let task = cx.spawn(async move |view, cx| {
            let mut endpoints = endpoints.into_iter().enumerate();
            loop {
                let (send, receive) = async_channel::bounded(PROBES_AT_ONCE);
                let tasks: Vec<_> = endpoints
                    .by_ref()
                    .take(PROBES_AT_ONCE)
                    .map(|(index, endpoint)| {
                        let app = app.clone();
                        let send = send.clone();
                        cx.background_executor().spawn(async move {
                            let latency = app
                                .streams()
                                .cdn_latency(&endpoint)
                                .map_or(Latency::Failed, Latency::Measured);
                            let _ = send.send((index, latency)).await;
                        })
                    })
                    .collect();
                if tasks.is_empty() {
                    break;
                }
                drop(send);
                while let Ok((index, latency)) = receive.recv().await {
                    let updated = view.update(cx, |view, cx| {
                        let Some(line) = current(view).and_then(|probe| probe.lines.get_mut(index))
                        else {
                            return false;
                        };
                        line.latency = latency;
                        cx.notify();
                        true
                    });
                    if !matches!(updated, Ok(true)) {
                        return;
                    }
                }
            }
        });
        Self { lines, _task: Some(task) }
    }

    pub fn lines(&self) -> &[ProbeLine] {
        &self.lines
    }

    fn latency(&self, host: &str) -> Latency {
        self.lines
            .iter()
            .find(|line| line.host == host)
            .map_or(Latency::Pending, |line| line.latency)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum LineKind {
    Cloud(&'static str),
    Pcdn,
    Other,
}

impl LineKind {
    fn from_host(host: &str) -> Self {
        let short = host.split('.').next().unwrap_or(host);
        if short.starts_with("upos-") {
            if short.starts_with("upos-sz-mirrorcos") {
                return Self::Cloud("腾讯云 · 深圳");
            }
            for (marker, name) in
                [("mirrorali", "阿里云"), ("mirrorhw", "华为云"), ("mirrorbd", "百度云")]
            {
                if short.contains(marker) {
                    return Self::Cloud(name);
                }
            }
        }
        if is_pcdn_host(host) {
            Self::Pcdn
        } else {
            Self::Other
        }
    }

    fn name(self, number: usize) -> String {
        match self {
            Self::Cloud(name) if number == 1 => name.into(),
            Self::Cloud(name) => format!("{name} {number}"),
            Self::Pcdn => format!("PCDN 节点 {number}"),
            Self::Other => format!("线路 {number}"),
        }
    }
}

struct CdnLine<'a> {
    host: &'a str,
    kind: LineKind,
    number: usize,
    latency: Latency,
}

#[derive(Clone, Copy)]
enum LineLayout {
    Regular,
    Compact,
}

impl LineLayout {
    fn preferred_marker(self, palette: Palette) -> Div {
        match self {
            Self::Regular => div()
                .rounded_sm()
                .bg(rgb(palette.info.tint))
                .px_1()
                .text_size(px(10.))
                .text_color(rgb(palette.info.ink))
                .child("首选"),
            Self::Compact => div()
                .flex()
                .child(Icon::new(IconName::Pin).size(px(10.)).text_color(rgb(palette.accent))),
        }
        .flex_none()
    }
}

impl CdnLine<'_> {
    fn choice(&self, selected: bool, preferred: bool, palette: Palette, layout: LineLayout) -> Button {
        let name = self.kind.name(self.number);
        let (milliseconds, latency) = match self.latency {
            Latency::Measured(duration) => {
                let milliseconds = duration.as_millis().max(1);
                (Some(milliseconds), format!("{milliseconds} ms"))
            }
            Latency::Pending => (None, "探测中…".into()),
            Latency::Failed => (None, "探测失败".into()),
        };
        let preference = if preferred { " · 首选" } else { "" };
        let accessible = format!("{name}{preference} · {latency}");
        let compact = matches!(layout, LineLayout::Compact);
        let failed = self.latency == Latency::Failed;
        let status_ink = rgb(palette.muted).opacity(if failed { 0.4 } else { 1. });
        player::menu_choice(
            self.host.to_owned(),
            selected,
            palette,
            div()
                .flex()
                .items_center()
                .gap_1()
                .when(compact, |row| row.gap_0p5())
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .when(compact, |text| text.text_xs())
                        .when(failed, |text| text.text_color(status_ink))
                        .child(name),
                )
                .when(preferred, |line| line.child(layout.preferred_marker(palette))),
        )
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap_1()
                .pr(px(2.))
                .text_xs()
                .text_color(status_ink)
                .font_features(tabular_numbers())
                .when_some(milliseconds, |status, milliseconds| {
                    let color = match milliseconds {
                        0..100 => palette.success.ink,
                        100..=300 => palette.warning.ink,
                        _ => palette.danger.ink,
                    };
                    status.child(div().size(px(6.)).rounded_full().bg(rgb(color)))
                })
                .child(latency),
        )
        .accessibility_label(accessible)
        .tooltip(self.host.to_owned())
    }
}

pub struct CdnLines<'a> {
    lines: Vec<CdnLine<'a>>,
    layout: LineLayout,
}

impl<'a> CdnLines<'a> {
    pub fn new(hosts: impl IntoIterator<Item = &'a str>, probe: &CdnProbe) -> Self {
        let mut counts = HashMap::new();
        let lines = hosts
            .into_iter()
            .map(|host| {
                let kind = LineKind::from_host(host);
                let count = counts.entry(kind).or_insert(0);
                *count += 1;
                CdnLine {
                    host,
                    kind,
                    number: *count,
                    latency: probe.latency(host),
                }
            })
            .collect();
        Self { lines, layout: LineLayout::Regular }
    }

    pub fn compact(mut self) -> Self {
        self.layout = LineLayout::Compact;
        self
    }

    pub fn name(&self, host: &str) -> String {
        if let Some(line) = self.lines.iter().find(|line| line.host == host) {
            return line.kind.name(line.number);
        }
        let kind = LineKind::from_host(host);
        let count = self.lines.iter().filter(|line| line.kind == kind).count();
        kind.name(count + 1)
    }

    pub fn choices(
        &self,
        selected: Option<&str>,
        preferred: Option<&str>,
        palette: Palette,
    ) -> impl Iterator<Item = (&'a str, Button)> {
        let mut lines: Vec<_> = self.lines.iter().collect();
        lines.sort_by_key(|line| line.latency);
        let layout = self.layout;
        lines.into_iter().map(move |line| {
            let host = Some(line.host);
            (line.host, line.choice(selected == host, preferred == host, palette, layout))
        })
    }

    pub fn current_line<V: EventEmitter<MediaChange> + 'static>(
        &self,
        current: Option<&str>,
        preferred: Option<&str>,
        kind: CdnKind,
        palette: Palette,
        cx: &Context<V>,
    ) -> Div {
        let name = current.map_or_else(|| "未连接".into(), |host| self.name(host));
        let action = if let Some(host) = preferred {
            Button::new("clear-preferred-cdn")
                .label("清除首选")
                .tooltip(host.to_owned())
                .on_click(cx.listener(move |_, _, _, cx| {
                    cx.emit(MediaChange::PreferredCdn(kind, None));
                }))
        } else {
            let host = current.map(str::to_owned);
            Button::new("set-preferred-cdn")
                .label("设为首选")
                .disabled(host.is_none())
                .on_click(cx.listener(move |_, _, _, cx| {
                    if let Some(host) = &host {
                        cx.emit(MediaChange::PreferredCdn(kind, Some(host.clone())));
                    }
                }))
        };
        div()
            .flex()
            .items_center()
            .gap_1()
            .border_t_1()
            .border_color(palette.panel_border())
            .pt_1()
            .child(
                div()
                    .id("cdn-summary")
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .text_color(rgb(palette.muted))
                    .child(format!("当前：{name}"))
                    .when_some(current.map(str::to_owned), |summary, host| {
                        summary
                            .aria_description(host.clone())
                            .managed_tooltip(move |window, cx| {
                                Tooltip::new(host.clone()).build(window, cx)
                            })
                    }),
            )
            .child(
                action
                    .ghost()
                    .small()
                    .flex_none()
                    .when(matches!(self.layout, LineLayout::Compact), |action| action.px_1()),
            )
    }
}

pub fn playing_cdn(status: &media_core::playback::Status, audio_only: bool) -> Option<&str> {
    use media_core::playback::Phase;

    if matches!(status.phase, Phase::Loading | Phase::Failed(_)) {
        return None;
    }
    let info = status.info.as_ref()?;
    let endpoint = if audio_only {
        info.audio_cdn.as_ref()
    } else {
        info.video_cdn.as_ref()
    }?;
    Some(&endpoint.host)
}
