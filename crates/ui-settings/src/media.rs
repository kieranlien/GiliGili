use app_core::streams::{
    AudioQuality, AudioQualityPreference, Codec, LiveQuality, LiveQualityPreference, VideoQuality,
    VideoQualityPreference,
};
use gpui_kit::{
    App, ClickEvent, Context, Div, Stateful, Task, Window,
    assets::IconName,
    component::{
        Disableable, Sizable,
        button::{Button, ButtonVariants},
    },
    div,
    prelude::*,
    rems,
};

use crate::{
    SettingsView,
    preferences::media::{EnhancementPrefs, EnhancementTier, MediaPrefs, StreamPrefs},
};
use media_core::playback::{
    Buffer, HardwareDecode, HdrOutput, Volume,
    interpolation::{ComponentAction, Components, Engine, Quality},
};

use crate::ui::{
    quality::ENHANCEMENT_TIERS,
    settings::{SECTION_GAP, SettingRow, hint, section},
};

use super::{
    Card, choice,
    controls::step_control,
    watching::{WatchRows, Row},
    segmented,
};

pub(super) const ENGINE: &str = "编码、解码与缓冲";
const INTERPOLATION: &str = "实时插帧（实验性）";
const INTERPOLATION_ENGINE: &str = "插帧引擎 · 2×";
const INTERPOLATION_QUALITY: &str = "插帧质量";
const COMPONENTS: &str = "插帧组件";
const LOSSLESS: &str = "Lossless Scaling";
const HARDWARE: &str = "硬件解码模式";
const VIDEO_QUALITY: &str = "默认画质";
const AUDIO_QUALITY: &str = "默认音质";
const LIVE_QUALITY: &str = "直播默认画质";
const CODEC: &str = "首选编码";
const DECODING: &str = "编码与解码";
const BUFFERING: &str = "网络缓冲";
const RESET_BUFFERS: &str = "恢复默认缓冲设置";
const CODEC_CHOICES: [Codec; 3] = [Codec::Av1, Codec::Hevc, Codec::Avc];

fn codec_choice(codec: Codec) -> (Codec, &'static str) {
    let label = match codec {
        Codec::Av1 => "AV1 优先",
        Codec::Hevc => "HEVC 优先",
        Codec::Avc => "AVC 兼容",
    };
    (codec, label)
}

fn codec_help(stream: &StreamPrefs) -> String {
    let order = stream
        .codecs
        .iter()
        .map(|codec| codec.label())
        .collect::<Vec<_>>()
        .join(" → ");
    format!(
        "同一画质下，按 {order} 的顺序选择可用编码。\n播放 AV1 卡顿时，可改用 HEVC。较旧的设备可选 AVC。"
    )
}

#[derive(Clone, Copy)]
struct BufferLabels {
    title: &'static str,
    help: &'static str,
    size: &'static str,
    duration: &'static str,
}

const VOD_BUFFER: BufferLabels = BufferLabels {
    title: "点播缓冲",
    help: "网络不稳定时可增加预读时长。缓冲大小限制预读数据量，调大后可能占用更多内存。",
    size: "点播缓冲大小",
    duration: "点播缓冲时长",
};
const LIVE_BUFFER: BufferLabels = BufferLabels {
    title: "直播缓冲",
    help: "直播频繁卡顿时可适当增加缓冲。缓冲过大可能增加内存占用和直播延迟。",
    size: "直播缓冲大小",
    duration: "直播缓冲时长",
};

fn engine_summary(prefs: &MediaPrefs) -> String {
    let hardware = match prefs.hardware {
        HardwareDecode::Off => "软件解码",
        HardwareDecode::Auto => "自动硬解",
        HardwareDecode::AutoCopy => "兼容硬解",
    };
    let codec = prefs.stream.codecs.first().copied().unwrap_or_default();
    let (_, label) = codec_choice(codec);
    format!("{label} · {hardware}")
}

pub(super) fn matches_enhancement(title: &str, query: &str) -> bool {
    let keywords: &[&str] = match title {
        INTERPOLATION | INTERPOLATION_ENGINE | INTERPOLATION_QUALITY | COMPONENTS | LOSSLESS => &[
            "插帧",
            "补帧",
            "倍帧",
            "2×",
            "光流",
            "videotoolbox",
            "rife",
            "ncnn",
            "vulkan",
            "lossless scaling",
            "小黄鸭",
        ],
        "HDR 输出" => {
            return ["sdr 转 hdr", "edr", "dxgi", "hdr"]
                .iter()
                .any(|label| label.contains(query));
        }
        "番剧" => &["番剧超分辨率", "国创", "anime4k"],
        "通用" => &[
            "通用超分辨率",
            "影视超分",
            "纪录片",
            "课程",
            "直播",
            "artcnn",
            "fsrcnnx",
        ],
        _ => return false,
    };
    keywords
        .iter()
        .chain(["原画", "性能", "质量", "掉帧", "降级", "cfl"].iter())
        .any(|label| label.contains(query))
}

pub(super) fn matches_quality(title: &str, query: &str) -> bool {
    title == ENGINE
        && [
            DECODING,
            BUFFERING,
            RESET_BUFFERS,
            "首选编码顺序",
            HARDWARE,
            "硬解",
            "软件解码",
            "播放引擎",
            "高级",
            "解码缓冲",
            "解码与网络缓冲",
        ]
        .into_iter()
        .chain(CODEC_CHOICES.map(|codec| codec_choice(codec).1))
        .chain(
            [VOD_BUFFER, LIVE_BUFFER]
                .into_iter()
                .flat_map(|labels| [labels.title, labels.size, labels.duration]),
        )
        .any(|label| label.to_lowercase().contains(query))
}

impl SettingsView {
    pub(super) fn volume_limit_row(&self, cx: &Context<Self>) -> Row {
        (
            Card::PlaybackBehavior,
            "最高音量",
            "",
            Self::stepper(
                "volume-limit",
                "最高音量",
                |settings| &mut settings.media.volume.limit,
                self.settings.media.volume.limit,
                Volume::LIMIT_RANGE,
                "%",
                cx,
            )
            .into_any_element(),
        )
    }

    pub(super) fn quality_rows(&self, rows: &mut WatchRows, cx: &Context<Self>) {
        let prefs = &self.settings.media;
        let card = Card::PlaybackQuality;
        rows.extend(stream_rows(&prefs.stream, cx), cx);
        if rows.matches(card, ENGINE) {
            let entry =
                crate::SettingsDetail::Engine.entry(hint(engine_summary(prefs), cx).truncate(), cx);
            rows.push(card, div().id("playback-engine").child(entry));
        }
    }

    pub(super) fn enhancement_rows(&self, rows: &mut WatchRows, cx: &Context<Self>) {
        let [performance, quality] = ENHANCEMENT_TIERS.map(|(tier, label)| (Some(tier), label));
        let mut scene =
            |id, title, help, field: fn(&mut EnhancementPrefs) -> &mut Option<EnhancementTier>| {
                let mut prefs = self.settings.media.enhancement;
                rows.add(
                    (
                        Card::Enhancement,
                        title,
                        help,
                        segmented(
                            id,
                            [(None, "原画"), performance, quality],
                            *field(&mut prefs),
                            move |view, tier, window, cx| {
                                view.edit_settings(window, cx, |settings| {
                                    *field(&mut settings.media.enhancement) = tier;
                                })
                            },
                            cx,
                        )
                        .into_any_element(),
                    ),
                    cx,
                );
            };
        scene("anime-super-resolution", "番剧", "适用于番剧和国创。", |p| {
            &mut p.anime
        });
        scene(
            "general-super-resolution",
            "通用",
            "适用于其他视频和直播。质量档更适合放大录屏中的小字，显卡负载较高。",
            |p| &mut p.general,
        );
        rows.add((
            Card::Enhancement,
            "HDR 输出",
            "自动仅对 HDR 片源启用。选择 SDR 转 HDR 也会增强普通视频的高光。显示设备或系统不支持时使用 SDR。",
            segmented(
                "hdr-output",
                [(HdrOutput::Off, "关闭"), (HdrOutput::Auto, "自动"), (HdrOutput::Expand, "SDR 转 HDR")],
                self.settings.media.hdr,
                |view, value, window, cx| view.edit_settings(window, cx, |settings| settings.media.hdr = value),
                cx,
            ).into_any_element(),
        ), cx);
        self.interpolation_rows(rows, cx);
    }

    pub(super) fn engine_controls(&self, cx: &Context<Self>) -> Div {
        let prefs = &self.settings.media;
        let codec = segmented(
            "preferred-codec",
            CODEC_CHOICES.map(codec_choice),
            prefs.stream.codecs.first().copied().unwrap_or_default(),
            |view, value, window, cx| {
                view.edit_settings(window, cx, |settings| {
                    settings.media.stream.codecs = value.preference_order().to_vec();
                });
            },
            cx,
        );
        let hardware = segmented(
            "hardware-decode",
            HardwareDecode::ALL.map(|mode| (mode, mode.label())),
            prefs.hardware,
            |view, value, window, cx| {
                view.edit_settings(window, cx, |settings| settings.media.hardware = value)
            },
            cx,
        );
        let decoding = [
            SettingRow::new(CODEC, codec).help(codec_help(&prefs.stream)),
            SettingRow::new(HARDWARE, hardware).help(
                "自动模式会尝试用显卡解码。出现绿屏或花屏时，可切换到兼容模式，仍有问题再关闭硬件解码。",
            ),
        ];
        let buffers = [
            SettingRow::new(
                VOD_BUFFER.title,
                buffer_control(VOD_BUFFER, prefs.vod_buffer, |prefs| &mut prefs.vod_buffer, cx),
            )
            .help(VOD_BUFFER.help),
            SettingRow::new(
                LIVE_BUFFER.title,
                buffer_control(LIVE_BUFFER, prefs.live_buffer, |prefs| &mut prefs.live_buffer, cx),
            )
            .help(LIVE_BUFFER.help),
        ];
        let reset = buffer_reset(
            prefs,
            cx.listener(|view, _, window, cx| {
                view.edit_settings(window, cx, |settings| settings.media.reset_buffers());
            }),
        );
        div()
            .flex()
            .flex_col()
            .gap(SECTION_GAP)
            .child(section(DECODING, None, decoding.map(|row| row.render(cx)), cx))
            .child(section(
                BUFFERING,
                Some(reset.into_any_element()),
                buffers.map(|row| row.render(cx)),
                cx,
            ))
    }
}

fn buffer_reset(
    prefs: &MediaPrefs,
    reset: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
    div().h(rems(22. / 14.)).when(prefs.has_custom_buffers(), |slot| {
        slot.child(
            Button::new("reset-buffers")
                .ghost()
                .small()
                .h_full()
                .icon(IconName::RotateCcw)
                .label("恢复默认")
                .accessibility_label(RESET_BUFFERS)
                .debug_selector(|| RESET_BUFFERS.into())
                .on_click(reset),
        )
    })
}

fn buffer_control(
    labels: BufferLabels,
    buffer: Buffer,
    access: fn(&mut MediaPrefs) -> &mut Buffer,
    cx: &Context<SettingsView>,
) -> Stateful<Div> {
    let field = |label, control| {
        div()
            .max_w_full()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1()
            .child(div().text_sm().child(label))
            .child(control)
    };
    div()
        .id(labels.title)
        .min_w_0()
        .max_w_full()
        .flex()
        .flex_wrap()
        .justify_end()
        .gap_2()
        .child(field(
            "大小",
            step_control(
                "size",
                labels.size,
                buffer.mib,
                Buffer::MIB_RANGE,
                format!("{} MiB", buffer.mib),
                move |view, value, window, cx| {
                    view.edit_settings(window, cx, |settings| access(&mut settings.media).mib = value)
                },
                cx,
            ),
        ))
        .child(field(
            "时长",
            step_control(
                "duration",
                labels.duration,
                buffer.seconds,
                Buffer::SECONDS_RANGE,
                format!("{} 秒", buffer.seconds),
                move |view, value, window, cx| {
                    view.edit_settings(window, cx, |settings| {
                        access(&mut settings.media).seconds = value
                    })
                },
                cx,
            ),
        ))
}

fn stream_rows(stream: &StreamPrefs, cx: &Context<SettingsView>) -> [Row; 3] {
    [
        (
            Card::PlaybackQuality,
            VIDEO_QUALITY,
            "",
            choice(
                "video-quality",
                VIDEO_QUALITY,
                std::iter::once(VideoQualityPreference::Automatic)
                    .chain(VideoQuality::ALL.iter().copied().map(VideoQualityPreference::Fixed))
                    .map(|value| (value, value.label())),
                (stream.video_quality, stream.video_quality.label()),
                |view, value, window, cx| {
                    view.edit_settings(window, cx, |settings| {
                        settings.media.stream.video_quality = value;
                    })
                },
                cx,
            )
            .into_any_element(),
        ),
        (
            Card::PlaybackQuality,
            LIVE_QUALITY,
            "",
            choice(
                "live-quality",
                LIVE_QUALITY,
                std::iter::once(LiveQualityPreference::Automatic)
                    .chain(LiveQuality::ALL.iter().copied().map(LiveQualityPreference::Fixed))
                    .map(|value| (value, value.label())),
                (stream.live, stream.live.label()),
                |view, value, window, cx| {
                    view.edit_settings(window, cx, |settings| {
                        settings.media.stream.live = value;
                    })
                },
                cx,
            )
            .into_any_element(),
        ),
        (
            Card::PlaybackQuality,
            AUDIO_QUALITY,
            "",
            choice(
                "audio-quality",
                AUDIO_QUALITY,
                std::iter::once(AudioQualityPreference::Automatic)
                    .chain(
                        AudioQuality::ALL
                            .iter()
                            .map(|quality| AudioQualityPreference::Fixed(quality.code())),
                    )
                    .map(|value| (value, audio_label(value))),
                (stream.audio, audio_label(stream.audio)),
                |view, value, window, cx| {
                    view.edit_settings(window, cx, |settings| {
                        settings.media.stream.audio = value;
                    })
                },
                cx,
            )
            .into_any_element(),
        ),
    ]
}

fn audio_label(preference: AudioQualityPreference) -> String {
    let AudioQualityPreference::Fixed(code) = preference else {
        return "自动".to_owned();
    };
    match AudioQuality::from_code(code) {
        Some(quality @ (AudioQuality::Dolby | AudioQuality::Dolby30255)) => {
            format!("{} ({code})", quality.label())
        }
        Some(quality) => quality.label().to_owned(),
        None => code.to_string(),
    }
}

#[derive(Default)]
pub(super) struct InterpolationSettings {
    pub(super) info: Option<Components>,
    notice: Option<String>,
    task: Option<Task<()>>,
}

impl SettingsView {
    pub(super) fn manage_interpolation(&mut self, action: ComponentAction, cx: &mut Context<Self>) {
        if self.interpolation.task.is_some() {
            return;
        }
        let backend = ui_core::services::playback_backend(cx);
        self.interpolation.notice = None;
        self.interpolation.task = Some(cx.spawn(async move |view, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { backend.interpolation_components(action) })
                .await;
            let _ = view.update(cx, |view, cx| {
                let panel = &mut view.interpolation;
                panel.task = None;
                match result {
                    Ok(info) => {
                        panel.info = Some(info);
                        if action == ComponentAction::ClearCache {
                            panel.notice = Some("已清理闲置缓存".into());
                        }
                    }
                    Err(error) => panel.notice = Some(error),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn interpolation_rows(&self, rows: &mut WatchRows, cx: &Context<Self>) {
        let info = self.interpolation.info.unwrap_or_default();
        let prefs = self.settings.media.interpolation;
        let ready = info.native || info.installed;
        let available = if cfg!(target_os = "macos") {
            Engine::VideoToolbox
        } else {
            Engine::Rife
        };
        let help = if cfg!(target_os = "macos") && self.interpolation.info.is_some() && !info.native {
            "需要支持低延迟插帧的 Mac 和 macOS 26 或更新版本。"
        } else if cfg!(target_os = "macos") {
            "自动硬解下，为正常倍速、1080p 及以下的 15–30 fps SDR 点播视频生成中间帧。"
        } else {
            "需要 Vulkan 显卡和 RIFE 组件。仅用于正常倍速、1080p 及以下的 15–30 fps SDR 点播视频。"
        };
        let switch = self
            .settings_toggle(
                "interpolation",
                INTERPOLATION,
                prefs.enabled,
                |s| &mut s.media.interpolation.enabled,
                cx,
            )
            .disabled(!ready && !prefs.enabled);
        rows.add((Card::Enhancement, INTERPOLATION, help, switch.into_any_element()), cx);
        if prefs.enabled || ready && !rows.query.is_empty() {
            let engines = [(Engine::Auto, "自动"), (available, available.label())];
            rows.add(
                (
                    Card::Enhancement,
                    INTERPOLATION_ENGINE,
                    "仅提供 2× 插帧，保留原始帧。设备或片源不支持时使用原画。",
                    choice(
                        "interpolation-engine",
                        INTERPOLATION_ENGINE,
                        engines,
                        (prefs.engine, "当前平台不支持"),
                        |view, engine, window, cx| {
                            view.edit_settings(window, cx, |s| s.media.interpolation.engine = engine)
                        },
                        cx,
                    )
                    .dropdown(rems(15.))
                    .into_any_element(),
                ),
                cx,
            );
            let help = if cfg!(target_os = "macos") {
                "画质模式最高按 720p 推理，性能模式最高按 960×544 推理。负载过高时自动降级或暂停插帧。"
            } else {
                "画质、均衡、性能分别以原宽高、1/2 和 1/4 宽高计算光流，均按原尺寸合成。"
            };
            let change = |view: &mut Self, value, window: &mut Window, cx: &mut Context<Self>| {
                view.edit_settings(window, cx, |s| s.media.interpolation.quality = value)
            };
            let quality = if cfg!(target_os = "macos") {
                segmented(
                    "interpolation-quality",
                    [
                        (Quality::Adaptive, "自动"),
                        (Quality::Performance, "性能"),
                        (Quality::High, "画质"),
                    ],
                    prefs.quality,
                    change,
                    cx,
                )
            } else {
                segmented(
                    "interpolation-quality",
                    [
                        (Quality::Adaptive, "自动"),
                        (Quality::Performance, "性能"),
                        (Quality::Balanced, "均衡"),
                        (Quality::High, "画质"),
                    ],
                    prefs.quality,
                    change,
                    cx,
                )
            };
            rows.add(
                (Card::Enhancement, INTERPOLATION_QUALITY, help, quality.into_any_element()),
                cx,
            );
        }
        if !cfg!(target_os = "macos") {
            let mut controls = crate::ui::settings::action_flow();
            let button = |label: &'static str, action| {
                Button::new(label)
                    .small()
                    .label(label)
                    .on_click(cx.listener(move |view, _, _, cx| view.manage_interpolation(action, cx)))
            };
            if self.interpolation.task.is_some() {
                controls = controls.child(hint("处理中…", cx));
            } else {
                if let Some(notice) = &self.interpolation.notice {
                    controls = controls.child(hint(notice.clone(), cx));
                }
                if info.downloadable {
                    controls = controls.child(button(
                        if info.installed {
                            "重新安装"
                        } else if info.package_present {
                            "更新组件"
                        } else {
                            "安装组件"
                        },
                        ComponentAction::Install,
                    ));
                } else {
                    controls = controls.child(hint("此构建未提供签名组件", cx));
                }
                if info.package_present {
                    controls = controls.child(button("卸载", ComponentAction::Uninstall));
                }
                controls = controls.child(button("清理缓存", ComponentAction::ClearCache));
            }
            let help =
                "按需下载 ncnn 和 RIFE 4.6，更新应用后可能需要重新安装。清理缓存会保留正在使用的文件。";
            rows.add((Card::Enhancement, COMPONENTS, help, controls.into_any_element()), cx);
            if info.lossless_scaling {
                let action = if cfg!(windows) {
                    Button::new("open-lossless-scaling")
                        .small()
                        .label("在 Steam 中启动")
                        .on_click(|_, _, cx| cx.open_url("steam://run/993090"))
                        .into_any_element()
                } else if info.lsfg_settings {
                    button("打开 lsfg-vk 设置", ComponentAction::ConfigureLosslessScaling)
                        .into_any_element()
                } else {
                    hint("已检测到模型，缺少 lsfg-vk 设置工具", cx).into_any_element()
                };
                rows.add(
                    (
                        Card::Enhancement,
                        LOSSLESS,
                        "外部应用独立控制整窗插帧，可能影响弹幕和界面。使用前请关闭客户端插帧。",
                        action,
                    ),
                    cx,
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_summary_reflects_codec_and_decoder_changes() {
        let mut prefs = MediaPrefs::default();
        assert_eq!(engine_summary(&prefs), "AVC 兼容 · 自动硬解");
        prefs.stream.codecs = Codec::Av1.preference_order().to_vec();
        assert_eq!(engine_summary(&prefs), "AV1 优先 · 自动硬解");
        prefs.hardware = HardwareDecode::Off;
        assert_eq!(engine_summary(&prefs), "AV1 优先 · 软件解码");
        assert!(matches_quality(ENGINE, "av1"));
        assert!(matches_quality(ENGINE, "硬件解码"));
        assert!(!matches_quality(ENGINE, "音视频同步"));
    }

    #[test]
    fn help_reflects_saved_order_until_a_codec_is_selected() {
        let mut stream = StreamPrefs {
            codecs: vec![Codec::Av1, Codec::Avc, Codec::Hevc],
            ..StreamPrefs::default()
        };
        assert!(codec_help(&stream).contains("AV1 → AVC → HEVC"));
        stream.codecs = Codec::Hevc.preference_order().to_vec();
        assert!(codec_help(&stream).contains("HEVC → AVC → AV1"));
        assert!(matches_quality(ENGINE, "首选编码顺序"));
    }
}

#[cfg(all(test, debug_assertions))]
mod interaction_tests {
    use super::*;
    use gpui_kit::{Modifiers, TestAppContext, TestDispatcher, component::Root, px};

    #[derive(Default)]
    struct Buffers(MediaPrefs);

    impl Render for Buffers {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let reset = buffer_reset(
                &self.0,
                cx.listener(|view, _, _, cx| {
                    view.0.reset_buffers();
                    cx.notify();
                }),
            );
            div().w(px(720.)).child(section(
                BUFFERING,
                Some(reset.into_any_element()),
                [SettingRow::new(VOD_BUFFER.title, div()).render(cx)],
                cx,
            ))
        }
    }

    #[test]
    fn buffer_reset_only_appears_for_changes_and_leaves_decoder_and_codec_intact() {
        let mut app = TestAppContext::build(TestDispatcher::new(0), None);
        app.update(gpui_kit::init);
        let buffers = app.update(|cx| cx.new(|_| Buffers::default()));
        let (_, cx) = app.add_window_view(|window, cx| Root::new(buffers.clone(), window, cx));
        cx.run_until_parked();
        let row = cx.debug_bounds(VOD_BUFFER.title).unwrap();
        assert!(cx.debug_bounds(RESET_BUFFERS).is_none());
        for live in [true, false] {
            buffers.update(cx, |view, cx| {
                view.0.hardware = HardwareDecode::Off;
                view.0.stream.codecs = Codec::Av1.preference_order().to_vec();
                if live {
                    view.0.live_buffer.seconds += 1;
                } else {
                    view.0.vod_buffer.mib += 8;
                }
                cx.notify();
            });
            cx.run_until_parked();
            assert_eq!(cx.debug_bounds(VOD_BUFFER.title).unwrap(), row);
            let reset = cx.debug_bounds(RESET_BUFFERS).unwrap();
            cx.simulate_click(reset.center(), Modifiers::default());
            cx.run_until_parked();
            assert!(cx.debug_bounds(RESET_BUFFERS).is_none());
            cx.read(|cx| {
                let prefs = &buffers.read(cx).0;
                assert_eq!(prefs.vod_buffer, Buffer::VOD);
                assert_eq!(prefs.live_buffer, Buffer::LIVE);
                assert_eq!(prefs.hardware, HardwareDecode::Off);
                assert_eq!(prefs.stream.codecs, Codec::Av1.preference_order());
            });
        }
    }
}
