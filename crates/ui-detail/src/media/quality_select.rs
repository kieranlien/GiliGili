use std::num::NonZeroU64;

use app_core::{
    space::account::Membership,
    streams::{AudioQuality, AudioQualityPreference, AudioTrack, QualityAvailability},
};
use gpui_kit::{
    AnyElement, App, Context, Entity, IntoElement, RenderOnce, SharedString, Subscription, WeakEntity,
    Window,
    accesskit::Role,
    assets::IconName,
    component::{
        ActiveTheme, Icon, IndexPath, Placement, Sizable,
        searchable_list::{SearchableListDelegate, SearchableListItem},
        select::{Select, SelectEvent, SelectState},
        tooltip::{Tooltip, tooltip_at},
    },
    div,
    prelude::*,
    rems, rgb, transparent_black,
};

use ui_kit::ui::quality::{audio_label, nominal_audio_bitrate, video_label};

use super::{DetailView, Palette, SelectedStreams, stream_track};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum QualityAction {
    Video(Option<u32>),
    Audio(AudioQualityPreference),
    Account(NonZeroU64),
}

#[derive(Clone, PartialEq)]
pub(super) struct QualityChoice {
    pub(super) action: QualityAction,
    pub(super) label: SharedString,
    audio: Option<AudioChoice>,
    pub(super) unavailable: bool,
}

#[derive(Clone, PartialEq)]
struct AudioChoice {
    trigger: SharedString,
    bitrate: Option<SharedString>,
}

impl SearchableListItem for QualityChoice {
    type Value = QualityAction;

    fn title(&self) -> SharedString {
        let Some(audio) = &self.audio else {
            return self.label.clone();
        };
        let label = if self.action == QualityAction::Audio(AudioQualityPreference::Automatic) {
            &audio.trigger
        } else {
            &self.label
        };
        audio
            .bitrate
            .as_ref()
            .map_or_else(|| label.clone(), |bitrate| format!("{label} · {bitrate}").into())
    }

    fn display_title(&self) -> Option<AnyElement> {
        let audio = self.audio.as_ref()?;
        Some(
            div()
                .id("quality-value")
                .min_w_0()
                .w_full()
                .truncate()
                .child(audio.trigger.clone())
                .when_some(audio.bitrate.clone(), |label, bitrate| {
                    tooltip_at(label, Placement::Top, move |window, cx| {
                        Tooltip::new(bitrate.clone()).build(window, cx)
                    })
                })
                .into_any_element(),
        )
    }

    fn render(&self, _: &mut Window, _: &mut App) -> impl IntoElement {
        self.title()
    }

    fn value(&self) -> &Self::Value {
        &self.action
    }

    fn disabled(&self) -> bool {
        self.unavailable
    }
}

#[derive(Clone, PartialEq)]
struct QualityChoices(Vec<QualityChoice>);

impl SearchableListDelegate for QualityChoices {
    type Item = QualityChoice;

    fn items_count(&self, section: usize) -> usize {
        self.0.items_count(section)
    }

    fn item(&self, ix: IndexPath) -> Option<&Self::Item> {
        self.0.item(ix)
    }

    fn position<V>(&self, value: &V) -> Option<IndexPath>
    where
        Self::Item: SearchableListItem<Value = V>,
        V: PartialEq,
    {
        self.0.position(value)
    }

    fn render_item(
        &self,
        _: IndexPath,
        item: &Self::Item,
        checked: bool,
        _: &mut Window,
        cx: &mut App,
    ) -> Option<AnyElement> {
        let audio = item.audio.as_ref()?;
        Some(
            div()
                .id("audio-quality-option")
                .role(Role::Label)
                .aria_label(item.title())
                .flex()
                .w_full()
                .min_w_0()
                .items_center()
                .gap_1()
                .child(
                    Icon::new(IconName::Check)
                        .xsmall()
                        .flex_none()
                        .when(!checked, |icon| icon.invisible()),
                )
                .child(div().flex_1().min_w_0().truncate().child(item.label.clone()))
                .when_some(audio.bitrate.clone(), |row, bitrate| {
                    row.child(
                        div()
                            .flex_none()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .font_features(ui_kit::ui::tabular_numbers())
                            .child(bitrate),
                    )
                })
                .into_any_element(),
        )
    }
}

pub(super) fn video_choices(
    streams: &SelectedStreams,
    view: &DetailView,
    cx: &App,
) -> Vec<QualityChoice> {
    let selected = streams.fixed_quality();
    let automatic = QualityChoice {
        action: QualityAction::Video(None),
        label: if selected.is_none() {
            let track = &streams.catalog.video[streams.selection.video];
            format!("自动 · {}", video_label(track.quality, &track.label)).into()
        } else {
            "自动".into()
        },
        audio: None,
        unavailable: false,
    };
    let options = streams.catalog.video_qualities();
    let member = matches!(view.catalog_membership(cx), Membership::Active { .. });
    let account_required = options.iter().any(|option| {
        matches!(
            option.availability,
            QualityAvailability::Membership | QualityAvailability::SignIn
        )
    });
    std::iter::once(automatic)
        .chain(options.into_iter().map(|option| {
            let label = video_label(option.quality, option.label);
            let reason = match option.availability {
                QualityAvailability::Playable => None,
                QualityAvailability::Membership if member => Some("未提供可播流"),
                QualityAvailability::Membership => Some("大会员"),
                QualityAvailability::SignIn => Some("取流需登录"),
                QualityAvailability::Unavailable => Some("未提供可播流"),
            };
            QualityChoice {
                action: QualityAction::Video(Some(option.quality)),
                label: reason
                    .map_or_else(|| label.to_owned(), |reason| format!("{label} · {reason}"))
                    .into(),
                audio: None,
                unavailable: reason.is_some(),
            }
        }))
        .chain(
            account_required
                .then(|| view.vip_playback_choices(cx))
                .into_iter()
                .flatten()
                .map(|(uid, name)| QualityChoice {
                    action: QualityAction::Account(uid),
                    label: format!("仅切换取流 · {name}").into(),
                    audio: None,
                    unavailable: false,
                }),
        )
        .collect()
}

pub(super) fn audio_short_label(track: &AudioTrack) -> &str {
    match AudioQuality::from_code(track.quality) {
        Some(AudioQuality::HiRes) => "Hi-Res",
        Some(AudioQuality::Dolby | AudioQuality::Dolby30255) => "杜比",
        Some(AudioQuality::Kbps192) => "高",
        Some(AudioQuality::Kbps132) => "标准",
        Some(AudioQuality::Kbps64) => "省流",
        None => &track.label,
    }
}

fn audio_bitrate(track: &AudioTrack) -> Option<SharedString> {
    if let Some(bitrate) = track.bitrate_bps {
        let kbps = (bitrate.get().saturating_add(500) / 1_000).max(1);
        return Some(format!("{kbps} kbps").into());
    }
    nominal_audio_bitrate(track.quality).map(Into::into)
}

fn audio_choices(streams: &SelectedStreams, automatic: Option<&AudioTrack>) -> QualityChoices {
    QualityChoices(
        std::iter::once(QualityChoice {
            action: QualityAction::Audio(AudioQualityPreference::Automatic),
            label: "自动".into(),
            audio: Some(AudioChoice {
                trigger: automatic.map_or_else(
                    || "自动".into(),
                    |track| format!("自动 · {}", audio_label(track.quality, &track.label)).into(),
                ),
                bitrate: automatic.and_then(audio_bitrate),
            }),
            unavailable: false,
        })
        .chain(streams.catalog.audio.iter().map(|track| QualityChoice {
            action: QualityAction::Audio(AudioQualityPreference::Fixed(track.quality)),
            label: audio_label(track.quality, &track.label).to_owned().into(),
            audio: Some(AudioChoice {
                trigger: audio_short_label(track).to_owned().into(),
                bitrate: audio_bitrate(track),
            }),
            unavailable: false,
        }))
        .collect(),
    )
}

enum QualityKind {
    Video,
    Audio,
}

struct QualityPicker {
    choices: QualityChoices,
    select: Entity<SelectState<QualityChoices>>,
    _subscription: Subscription,
}

#[derive(IntoElement)]
pub(super) struct QualitySelect {
    kind: QualityKind,
    choices: QualityChoices,
    selected: QualityAction,
    palette: Palette,
    view: WeakEntity<DetailView>,
}

impl QualitySelect {
    pub(super) fn video(
        streams: &SelectedStreams,
        view: &DetailView,
        palette: Palette,
        cx: &Context<DetailView>,
    ) -> Self {
        Self {
            kind: QualityKind::Video,
            choices: QualityChoices(video_choices(streams, view, cx)),
            selected: QualityAction::Video(streams.fixed_quality()),
            palette,
            view: cx.weak_entity(),
        }
    }

    pub(super) fn audio(
        streams: &SelectedStreams,
        track: &AudioTrack,
        palette: Palette,
        cx: &Context<DetailView>,
    ) -> Self {
        let automatic = streams.audio_preference == AudioQualityPreference::Automatic;
        let selected = if automatic {
            AudioQualityPreference::Automatic
        } else {
            AudioQualityPreference::Fixed(track.quality)
        };
        Self {
            kind: QualityKind::Audio,
            choices: audio_choices(streams, automatic.then_some(track)),
            selected: QualityAction::Audio(selected),
            palette,
            view: cx.weak_entity(),
        }
    }
}

impl RenderOnce for QualitySelect {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let (picker_id, select_id, label) = match self.kind {
            QualityKind::Video => ("stream-quality-picker", "stream-quality-select", "画质"),
            QualityKind::Audio => ("stream-audio-picker", "stream-audio-select", "音质"),
        };
        let picker = window.use_keyed_state(picker_id, cx, |window, cx| {
            let index = self.choices.position(&self.selected);
            let select = cx.new(|cx| SelectState::new(self.choices.clone(), index, window, cx));
            let view = self.view;
            let subscription = window.subscribe(&select, cx, move |_, event, window, cx| {
                if let SelectEvent::Confirm(Some(action)) = event {
                    let _ = view.update(cx, |view, cx| {
                        view.apply_quality_action(*action, window, cx);
                    });
                }
            });
            QualityPicker {
                choices: self.choices.clone(),
                select,
                _subscription: subscription,
            }
        });
        let select = picker.read(cx).select.clone();
        if picker.read(cx).choices != self.choices {
            select.update(cx, |select, cx| {
                select.set_items(self.choices.clone(), window, cx);
            });
            picker.update(cx, |picker, _| picker.choices = self.choices);
        }
        if select.read(cx).selected_value() != Some(&self.selected) {
            select.update(cx, |select, cx| {
                select.set_selected_value(&self.selected, window, cx);
            });
        }
        stream_track(div(), self.palette).child(
            div().h_6().w_full().child(
                Select::new(&select)
                    .id(select_id)
                    .accessibility_label(label)
                    .small()
                    .menu_max_h(rems(13.))
                    .bg(self.palette.field_fill())
                    .border_color(transparent_black())
                    .rounded_sm()
                    .text_color(rgb(self.palette.ink)),
            ),
        )
    }
}
