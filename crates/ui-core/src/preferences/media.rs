use app_core::{pgc::SeasonKind, system_media::MediaTrackButtons};

use serde::{Deserialize, Serialize};

use app_core::streams::{
    AudioQuality, AudioQualityPreference, Codec, LiveQuality, LiveQualityPreference,
    VideoQualityPreference,
};
use media_core::playlist::EndBehavior;

pub use media_core::playback::{EnhancementPreset, EnhancementTier};
use media_core::playback::{
    Buffer, HdrOutput, Interpolation, HardwareDecode, OutputOptions, SuperResolution, Volume,
};

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(from = "StoredStreamPrefs")]
pub struct StreamPrefs {
    pub video_quality: VideoQualityPreference,
    pub audio: AudioQualityPreference,
    pub codecs: Vec<Codec>,
    pub live: LiveQualityPreference,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum SavedAudioPreference {
    Current(AudioQualityPreference),
    Legacy(AudioQuality),
}

#[derive(Deserialize)]
#[serde(untagged)]
enum SavedLivePreference {
    Current(LiveQualityPreference),
    Legacy(LiveQuality),
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum LegacyNetwork {
    Automatic,
    Regular,
    Cellular,
}

#[derive(Deserialize)]
struct StoredStreamPrefs {
    #[serde(flatten)]
    current: SavedStreamPrefs,
    network: Option<LegacyNetwork>,
    regular: Option<SavedStreamPrefs>,
    cellular: Option<SavedStreamPrefs>,
}

impl From<StoredStreamPrefs> for StreamPrefs {
    fn from(stored: StoredStreamPrefs) -> Self {
        let defaults = match stored.network {
            Some(LegacyNetwork::Cellular) => {
                let defaults = Self {
                    audio: AudioQualityPreference::Fixed(AudioQuality::Kbps64.code()),
                    live: LiveQualityPreference::Fixed(LiveQuality::Fluent),
                    ..Self::default()
                };
                stored
                    .cellular
                    .unwrap_or_default()
                    .restore(defaults, AudioQuality::Kbps64)
            }
            _ => stored
                .regular
                .unwrap_or_default()
                .restore(Self::default(), AudioQuality::Kbps192),
        };
        stored.current.restore(defaults, AudioQuality::Kbps192)
    }
}

#[derive(Default, Deserialize)]
struct SavedStreamPrefs {
    video_quality: Option<VideoQualityPreference>,
    audio: Option<SavedAudioPreference>,
    codecs: Option<Vec<Codec>>,
    live: Option<SavedLivePreference>,
}

impl SavedStreamPrefs {
    fn restore(self, defaults: StreamPrefs, old_default: AudioQuality) -> StreamPrefs {
        let audio = match self.audio {
            Some(SavedAudioPreference::Current(preference)) => preference,
            Some(SavedAudioPreference::Legacy(quality)) if quality != old_default => {
                AudioQualityPreference::Fixed(quality.code())
            }
            _ => defaults.audio,
        };
        let live = match self.live {
            Some(SavedLivePreference::Current(preference)) => preference,
            Some(SavedLivePreference::Legacy(quality)) => LiveQualityPreference::Fixed(quality),
            None => defaults.live,
        };
        StreamPrefs {
            video_quality: self.video_quality.unwrap_or(defaults.video_quality),
            audio,
            codecs: self.codecs.unwrap_or(defaults.codecs),
            live,
        }
    }
}

impl Default for StreamPrefs {
    fn default() -> Self {
        Self {
            video_quality: VideoQualityPreference::Automatic,
            audio: AudioQualityPreference::Automatic,
            codecs: Codec::default().preference_order().to_vec(),
            live: LiveQualityPreference::Automatic,
        }
    }
}

impl StreamPrefs {
    fn normalize(&mut self) {
        for &codec in Codec::ALL {
            if !self.codecs.contains(&codec) {
                self.codecs.push(codec);
            }
        }
        let mut seen = Vec::new();
        self.codecs.retain(|codec| {
            if seen.contains(codec) {
                return false;
            }
            seen.push(*codec);
            true
        });
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PlaybackLayout {
    #[default]
    Standard,
    Theater,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct PlaybackLayouts {
    pub video: PlaybackLayout,
    pub bangumi: PlaybackLayout,
    pub live: PlaybackLayout,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct EnhancementPrefs {
    pub anime: Option<EnhancementTier>,
    pub general: Option<EnhancementTier>,
}

impl EnhancementPrefs {
    pub fn preset(self, kind: Option<SeasonKind>) -> EnhancementPreset {
        match kind {
            Some(SeasonKind::Anime) => self.anime.map(EnhancementPreset::Anime),
            _ => self.general.map(EnhancementPreset::General),
        }
        .unwrap_or(EnhancementPreset::Original)
    }

    pub fn resolve(
        self,
        kind: Option<SeasonKind>,
        temporary: Option<EnhancementPreset>,
    ) -> SuperResolution {
        temporary.unwrap_or_else(|| self.preset(kind)).mode()
    }
}

fn enhancement_prefs<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<EnhancementPrefs, D::Error> {
    use EnhancementTier::*;

    #[derive(Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum Bangumi {
        Off,
        Efficiency,
        Quality,
    }

    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Stored {
        Current(EnhancementPrefs),
        Legacy(Bangumi),
    }

    Ok(match Stored::deserialize(deserializer)? {
        Stored::Current(prefs) => prefs,
        Stored::Legacy(value) => EnhancementPrefs {
            anime: match value {
                Bangumi::Off => None,
                Bangumi::Efficiency => Some(Performance),
                Bangumi::Quality => Some(Quality),
            },
            ..Default::default()
        },
    })
}

mod vod_buffer {
    use super::*;

    #[derive(Deserialize, Serialize)]
    struct Stored {
        #[serde(flatten)]
        buffer: Buffer,
        #[serde(default)]
        custom: bool,
    }

    pub(super) fn is_default(value: &Buffer) -> bool {
        *value == Buffer::VOD
    }

    pub(super) fn serialize<S: serde::Serializer>(
        value: &Buffer,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        Stored { buffer: *value, custom: true }.serialize(serializer)
    }

    pub(super) fn deserialize<'de, D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Buffer, D::Error> {
        Ok(match Stored::deserialize(deserializer)? {
            Stored {
                buffer: Buffer { mib: 64, seconds: 30 },
                custom: false,
            } => Buffer::VOD,
            stored => stored.buffer,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct MediaPrefs {
    pub layouts: PlaybackLayouts,
    #[serde(flatten)]
    pub stream: StreamPrefs,
    pub hardware: HardwareDecode,
    #[serde(alias = "bangumi_super_resolution", deserialize_with = "enhancement_prefs")]
    pub enhancement: EnhancementPrefs,
    pub hdr: HdrOutput,
    pub interpolation: Interpolation,
    pub cdn_host: Option<String>,
    pub live_cdn: Option<String>,
    pub live_display: LiveDisplay,
    #[serde(with = "vod_buffer", skip_serializing_if = "vod_buffer::is_default")]
    pub vod_buffer: Buffer,
    pub live_buffer: Buffer,
    pub volume: Volume,
    pub audio_end: EndBehavior,
    pub playlist_covers: bool,
    pub system_media: SystemMedia,
    pub home_mini_player: bool,
    pub scroll_mini_player: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mini_player_width: Option<MiniPlayerWidth>,
    #[serde(rename = "fullscreen_sidebar_width")]
    pub player_sidebar_width: PlayerSidebarWidth,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(from = "u16", into = "u16")]
pub struct MiniPlayerWidth(u16);

impl MiniPlayerWidth {
    pub const MIN: u16 = 200;
    pub const MAX: u16 = 640;
}

impl From<u16> for MiniPlayerWidth {
    fn from(width: u16) -> Self {
        Self(width.clamp(Self::MIN, Self::MAX))
    }
}

impl From<MiniPlayerWidth> for u16 {
    fn from(width: MiniPlayerWidth) -> Self {
        width.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(from = "u16", into = "u16")]
pub struct PlayerSidebarWidth(u16);

impl PlayerSidebarWidth {
    pub const MIN: u16 = 320;
    pub const MAX: u16 = 520;

    fn limit(viewport: f32) -> f32 {
        (viewport * 0.5).min(f32::from(Self::MAX))
    }

    pub fn fits(self, viewport: f32) -> f32 {
        f32::from(self.0).min(Self::limit(viewport))
    }

    pub fn can_resize(viewport: f32) -> bool {
        Self::limit(viewport).floor() > f32::from(Self::MIN)
    }

    pub fn dragged(width: f32, viewport: f32) -> Self {
        Self::from(width.round().min(Self::limit(viewport).floor()) as u16)
    }
}

impl Default for PlayerSidebarWidth {
    fn default() -> Self {
        Self(360)
    }
}

impl From<u16> for PlayerSidebarWidth {
    fn from(width: u16) -> Self {
        Self(width.clamp(Self::MIN, Self::MAX))
    }
}

impl From<PlayerSidebarWidth> for u16 {
    fn from(width: PlayerSidebarWidth) -> Self {
        width.0
    }
}

#[derive(Clone, Copy)]
pub enum CdnKind {
    Video,
    Live,
}

impl CdnKind {
    pub fn preferred(self, prefs: &MediaPrefs) -> Option<&str> {
        match self {
            Self::Video => prefs.cdn_host.as_deref(),
            Self::Live => prefs.live_cdn.as_deref(),
        }
    }

    fn set_preferred(self, prefs: &mut MediaPrefs, host: Option<String>) {
        match self {
            Self::Video => prefs.cdn_host = host,
            Self::Live => prefs.live_cdn = host,
        }
    }
}

#[derive(Clone, Default)]
pub enum CdnChoice {
    #[default]
    Preferred,
    Automatic,
    Host(String),
}

impl CdnChoice {
    pub fn host<'a>(&'a self, preferred: Option<&'a str>) -> Option<&'a str> {
        match self {
            Self::Preferred => preferred,
            Self::Automatic => None,
            Self::Host(host) => Some(host),
        }
    }
}

pub enum MediaChange {
    Volume(u16),
    PreferredCdn(CdnKind, Option<String>),
    LiveDisplay(LiveDisplay),

    PlaylistCovers(bool),
    PlayerSidebarWidth(PlayerSidebarWidth),
}

impl MediaChange {
    pub fn apply(&self, prefs: &mut MediaPrefs) {
        match self {
            Self::Volume(level) => prefs.volume.level = (*level).min(prefs.volume.limit),
            Self::PreferredCdn(kind, host) => kind.set_preferred(prefs, host.clone()),
            Self::LiveDisplay(display) => prefs.live_display = *display,

            Self::PlaylistCovers(show) => prefs.playlist_covers = *show,
            Self::PlayerSidebarWidth(width) => prefs.player_sidebar_width = *width,
        }
    }
}

impl Default for MediaPrefs {
    fn default() -> Self {
        Self {
            layouts: PlaybackLayouts::default(),
            stream: StreamPrefs::default(),
            hardware: HardwareDecode::Auto,
            enhancement: EnhancementPrefs::default(),
            hdr: HdrOutput::default(),
            interpolation: Interpolation::default(),
            cdn_host: None,
            live_cdn: None,
            live_display: LiveDisplay::default(),
            vod_buffer: Buffer::VOD,
            live_buffer: Buffer::LIVE,
            volume: Volume::default(),
            audio_end: EndBehavior::Advance,
            playlist_covers: true,
            system_media: SystemMedia::default(),
            home_mini_player: false,
            scroll_mini_player: true,
            mini_player_width: None,
            player_sidebar_width: PlayerSidebarWidth::default(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct SystemMedia {
    pub enabled: bool,
    pub hide_metadata: bool,
    pub track_buttons: MediaTrackButtons,
    pub pause_on_disconnect: bool,
}

impl Default for SystemMedia {
    fn default() -> Self {
        Self {
            enabled: true,
            hide_metadata: false,
            track_buttons: MediaTrackButtons::Episodes,
            pause_on_disconnect: true,
        }
    }
}

impl MediaPrefs {
    pub fn has_custom_buffers(&self) -> bool {
        self.vod_buffer != Buffer::VOD || self.live_buffer != Buffer::LIVE
    }

    pub fn reset_buffers(&mut self) {
        self.vod_buffer = Buffer::VOD;
        self.live_buffer = Buffer::LIVE;
    }

    pub fn output(&self, live: bool, super_resolution: SuperResolution) -> OutputOptions {
        OutputOptions {
            hardware: self.hardware,
            super_resolution,
            hdr: self.hdr,
            interpolation: if live {
                Interpolation::default()
            } else {
                self.interpolation
            },
            buffer: if live { self.live_buffer } else { self.vod_buffer },
            volume: self.volume,
        }
    }

    pub fn normalize(&mut self) {
        self.stream.normalize();
        self.vod_buffer.normalize();
        self.live_buffer.normalize();
        self.live_display.normalize();
        self.volume.normalize();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct LiveDisplay {
    pub danmaku: bool,
    pub chat_medals: ChatMedals,
    pub auto_wear_medal: bool,
    pub danmaku_opacity: u16,
    pub danmaku_size: u16,
    pub danmaku_area: u16,
    pub danmaku_duration: u16,
    pub super_chat: SuperChatDisplay,
    pub super_chat_fullscreen: bool,
    pub super_chat_width: u16,
    pub super_chat_opacity: u16,
    pub super_chat_scale: u16,
}

impl Default for LiveDisplay {
    fn default() -> Self {
        Self {
            danmaku: true,
            chat_medals: ChatMedals::All,
            auto_wear_medal: false,
            danmaku_opacity: 80,
            danmaku_size: 22,
            danmaku_area: 50,
            danmaku_duration: 7,
            super_chat: SuperChatDisplay::Active,
            super_chat_fullscreen: true,
            super_chat_width: 280,
            super_chat_opacity: 90,
            super_chat_scale: 100,
        }
    }
}

impl LiveDisplay {
    fn normalize(&mut self) {
        self.danmaku_opacity = self.danmaku_opacity.min(100);
        self.danmaku_size = self.danmaku_size.clamp(12, 36);
        self.danmaku_area = self.danmaku_area.clamp(10, 100);
        self.danmaku_duration = self.danmaku_duration.clamp(3, 15);
        self.super_chat_width = self.super_chat_width.clamp(160, 420);
        self.super_chat_opacity = self.super_chat_opacity.min(100);
        self.super_chat_scale = self.super_chat_scale.clamp(70, 160);
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatMedals {
    #[default]
    All,
    Lit,
    Hidden,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SuperChatDisplay {
    #[default]
    Active,
    Keep,
    Hidden,
}

impl SuperChatDisplay {
    pub const ALL: [(Self, &'static str); 3] =
        [(Self::Active, "限时"), (Self::Keep, "常驻"), (Self::Hidden, "关闭")];
}

#[cfg(test)]
mod tests {
    use super::{
        AudioQuality, AudioQualityPreference, Buffer, CdnKind, LiveQuality, LiveQualityPreference,
        MediaChange, MediaPrefs, MiniPlayerWidth, PlaybackLayout, PlaybackLayouts, PlayerSidebarWidth,
    };

    #[test]
    fn vod_defaults_migrate_without_resetting_custom_limits() {
        let load = |mib: u16, seconds: u16| {
            serde_json::from_value::<MediaPrefs>(serde_json::json!({
                "vod_buffer": { "mib": mib, "seconds": seconds }
            }))
            .unwrap()
        };
        assert_eq!(Buffer::VOD, Buffer { mib: 32, seconds: 16 });
        assert_eq!(load(16, 12).vod_buffer, Buffer { mib: 16, seconds: 12 });
        let mut prefs = load(64, 30);
        assert_eq!(prefs.vod_buffer, Buffer::VOD);
        assert_eq!(load(64, 60).vod_buffer, Buffer { mib: 64, seconds: 60 });
        assert_eq!(load(32, 30).vod_buffer, Buffer { mib: 32, seconds: 30 });
        for buffer in [Buffer::VOD, Buffer { mib: 64, seconds: 30 }] {
            prefs.vod_buffer = buffer;
            let saved = serde_json::to_value(&prefs).unwrap();
            assert_eq!(saved.get("vod_buffer").is_some(), buffer != Buffer::VOD);
            prefs = serde_json::from_value(saved).unwrap();
            assert_eq!(prefs.output(false, Default::default()).buffer, buffer);
            assert_eq!(prefs.output(true, Default::default()).buffer, Buffer::LIVE);
        }
        assert!(prefs.has_custom_buffers());
        prefs.live_buffer = Buffer::VOD;
        prefs.reset_buffers();
        assert!(!prefs.has_custom_buffers());
        assert_eq!(prefs.output(false, Default::default()).buffer, Buffer::VOD);
        assert_eq!(prefs.output(true, Default::default()).buffer, Buffer::LIVE);
    }

    #[test]
    fn enhancement_defaults_and_overrides_reach_playback() {
        use super::{EnhancementPreset::*, EnhancementTier::*, SeasonKind, SuperResolution as Mode};
        let mut prefs = MediaPrefs::default();
        let anime = Some(SeasonKind::Anime);
        let policy = prefs.enhancement;
        assert_eq!(policy.resolve(anime, None), Mode::Off);
        for kind in [None, Some(SeasonKind::Film), Some(SeasonKind::Course)] {
            assert_eq!(policy.resolve(kind, None), Mode::Off);
        }
        assert_eq!(policy.resolve(anime, Some(General(Quality))), Mode::ArtCnnC4F16);
        assert_eq!(policy.resolve(None, Some(Anime(Performance))), Mode::Anime4kS);
        assert_eq!(policy.resolve(anime, Some(Original)), Mode::Off);
        assert_eq!(prefs.enhancement, policy);
        prefs.enhancement.general = Some(Quality);
        prefs.enhancement.anime = Some(Quality);
        let saved = serde_json::to_value(&prefs).unwrap();
        let policy = serde_json::from_value::<MediaPrefs>(saved).unwrap().enhancement;
        assert_eq!(policy.resolve(anime, None), Mode::Anime4kM);
        assert_eq!(policy.resolve(None, None), Mode::ArtCnnC4F16);
        assert_eq!(
            prefs.output(true, policy.resolve(None, None)).super_resolution,
            Mode::ArtCnnC4F16
        );
    }

    #[test]
    fn released_bangumi_preferences_keep_the_selected_tier() {
        use super::{SeasonKind::Anime, SuperResolution as Mode};
        for (value, mode) in [
            ("off", Mode::Off),
            ("efficiency", Mode::Anime4kS),
            ("quality", Mode::Anime4kM),
        ] {
            let prefs: MediaPrefs = serde_json::from_value(serde_json::json!({
                "bangumi_super_resolution": value
            }))
            .unwrap();
            assert_eq!(prefs.enhancement.resolve(Some(Anime), None), mode);
            assert_eq!(prefs.enhancement.resolve(None, None), Mode::Off);
            let saved = serde_json::to_value(&prefs).unwrap();
            assert!(saved.get("bangumi_super_resolution").is_none());
            assert_eq!(serde_json::from_value::<MediaPrefs>(saved).unwrap(), prefs);
        }
    }

    #[test]
    fn obsolete_guest_quality_switch_does_not_override_playback() {
        let prefs: MediaPrefs = serde_json::from_str(r#"{"guest_1080":false}"#).unwrap();
        assert_eq!(prefs, MediaPrefs::default());
        assert!(serde_json::to_value(prefs).unwrap().get("guest_1080").is_none());
    }

    #[test]
    fn playback_layouts_are_independent_and_default_to_standard() {
        use PlaybackLayout::{Standard, Theater};

        let mut prefs: MediaPrefs = serde_json::from_str("{}").unwrap();
        assert_eq!(
            prefs.layouts,
            PlaybackLayouts { video: Standard, bangumi: Standard, live: Standard }
        );
        for layouts in [
            PlaybackLayouts { video: Theater, bangumi: Standard, live: Standard },
            PlaybackLayouts { video: Standard, bangumi: Theater, live: Standard },
            PlaybackLayouts { video: Standard, bangumi: Standard, live: Theater },
        ] {
            prefs.layouts = layouts;
            let saved = serde_json::to_string(&prefs).unwrap();
            assert_eq!(serde_json::from_str::<MediaPrefs>(&saved).unwrap().layouts, layouts);
        }
    }

    #[test]
    fn missing_system_media_settings_use_playback_defaults() {
        use super::MediaTrackButtons;

        let prefs: MediaPrefs = serde_json::from_str("{}").unwrap();
        assert!(prefs.system_media.enabled);
        assert!(!prefs.system_media.hide_metadata);
        assert_eq!(prefs.system_media.track_buttons, MediaTrackButtons::Episodes);
        assert!(prefs.system_media.pause_on_disconnect);

        let prefs: MediaPrefs =
            serde_json::from_str(r#"{"system_media":{"enabled":false,"track_buttons":"seek"}}"#)
                .unwrap();
        assert!(!prefs.system_media.enabled);
        assert_eq!(prefs.system_media.track_buttons, MediaTrackButtons::Seek);
        assert!(prefs.system_media.pause_on_disconnect);
    }

    #[test]
    fn playlists_default_to_covers_and_restore_text_mode() {
        let mut prefs: MediaPrefs = serde_json::from_str("{}").unwrap();
        assert!(prefs.playlist_covers);
        MediaChange::PlaylistCovers(false).apply(&mut prefs);
        let saved = serde_json::to_string(&prefs).unwrap();
        assert!(!serde_json::from_str::<MediaPrefs>(&saved).unwrap().playlist_covers);
    }

    #[test]
    fn player_sidebar_width_persists_without_overwriting_the_narrow_viewport_cap() {
        let defaults: MediaPrefs = serde_json::from_str("{}").unwrap();
        assert_eq!(u16::from(defaults.player_sidebar_width), 360);
        let mut prefs: MediaPrefs = serde_json::from_str(r#"{"fullscreen_sidebar_width":620}"#).unwrap();
        assert_eq!(prefs.player_sidebar_width.fits(640.), 320.);
        assert_eq!(prefs.player_sidebar_width.fits(1440.), 520.);
        let width = PlayerSidebarWidth::dragged(480., 1280.);
        MediaChange::PlayerSidebarWidth(width).apply(&mut prefs);
        let saved = serde_json::to_value(prefs).unwrap();
        assert_eq!(saved["fullscreen_sidebar_width"].as_u64(), Some(480));
        let restored: MediaPrefs = serde_json::from_value(saved).unwrap();
        assert_eq!(u16::from(restored.player_sidebar_width), 480);
        assert_eq!(u16::from(PlayerSidebarWidth::dragged(250., 1280.)), 320);
    }

    #[test]
    fn legacy_network_choices_keep_the_selected_stream_preferences() {
        use app_core::streams::{Codec, VideoQuality, VideoQualityPreference};

        for network in ["automatic", "regular", "cellular"] {
            let prefs: MediaPrefs = serde_json::from_value(serde_json::json!({
                "network": network,
                "regular": {
                    "video_quality": {"fixed": "P1080"},
                    "audio": "Kbps132",
                    "live": "Original",
                    "codecs": ["Av1", "Avc", "Hevc"]
                },
                "cellular": {
                    "video_quality": {"fixed": "P480"},
                    "audio": "Kbps192",
                    "live": "BluRay",
                    "codecs": ["Hevc", "Av1", "Avc"]
                }
            }))
            .unwrap();
            let (video, audio, live, codecs) = if network == "cellular" {
                (
                    VideoQuality::P480,
                    AudioQuality::Kbps192,
                    LiveQuality::BluRay,
                    [Codec::Hevc, Codec::Av1, Codec::Avc],
                )
            } else {
                (
                    VideoQuality::P1080,
                    AudioQuality::Kbps132,
                    LiveQuality::Original,
                    [Codec::Av1, Codec::Avc, Codec::Hevc],
                )
            };
            assert_eq!(prefs.stream.video_quality, VideoQualityPreference::Fixed(video));
            assert_eq!(prefs.stream.audio, AudioQualityPreference::Fixed(audio.code()));
            assert_eq!(prefs.stream.live, LiveQualityPreference::Fixed(live));
            assert_eq!(prefs.stream.codecs, codecs);
            let saved = serde_json::to_value(&prefs).unwrap();
            for key in ["network", "regular", "cellular"] {
                assert!(saved.get(key).is_none());
            }
            assert_eq!(serde_json::from_value::<MediaPrefs>(saved).unwrap(), prefs);
        }
    }

    #[test]
    fn unified_playback_settings_survive_a_full_settings_round_trip() {
        use crate::preferences::Settings;
        use app_core::streams::Codec;

        let mut settings: Settings = serde_json::from_value(serde_json::json!({
            "network": {"retry_count": 1},
            "media": {
                "network": "cellular",
                "cellular": {"codecs": ["Hevc", "Hevc", "Av1"]}
            }
        }))
        .unwrap();
        settings.normalize();
        assert_eq!(settings.media.stream.codecs, [Codec::Hevc, Codec::Av1, Codec::Avc]);
        settings.media.stream.audio = AudioQualityPreference::Automatic;
        settings.media.stream.live = LiveQualityPreference::Automatic;
        let saved = serde_json::to_value(&settings).unwrap();
        assert!(saved["media"].get("network").is_none());
        let restored: Settings = serde_json::from_value(saved).unwrap();
        assert_eq!(restored.network.retry_count, 1);
        assert_eq!(restored.media, settings.media);
    }

    #[test]
    fn legacy_defaults_are_distinct_from_explicit_quality_choices() {
        let regular: MediaPrefs = serde_json::from_str(r#"{"regular":{"audio":"Kbps192"}}"#).unwrap();
        assert_eq!(regular, MediaPrefs::default());
        let cellular: MediaPrefs = serde_json::from_str(r#"{"network":"cellular"}"#).unwrap();
        assert_eq!(
            cellular.stream.audio,
            AudioQualityPreference::Fixed(AudioQuality::Kbps64.code())
        );
        assert_eq!(cellular.stream.live, LiveQualityPreference::Fixed(LiveQuality::Fluent));
        let explicit: MediaPrefs = serde_json::from_str(
            r#"{"network":"cellular","cellular":{"audio":{"fixed":30280},"live":"automatic"}}"#,
        )
        .unwrap();
        assert_eq!(
            explicit.stream.audio,
            AudioQualityPreference::Fixed(AudioQuality::Kbps192.code())
        );
        assert_eq!(explicit.stream.live, LiveQualityPreference::Automatic);
        let saved = serde_json::to_value(&explicit).unwrap();
        assert_eq!(serde_json::from_value::<MediaPrefs>(saved).unwrap(), explicit);
    }

    #[test]
    fn mini_player_width_defaults_to_responsive_and_round_trips_the_preferred_width() {
        let default: MediaPrefs = serde_json::from_str("{}").unwrap();
        assert_eq!(default.mini_player_width, None);
        let prefs: MediaPrefs = serde_json::from_str(r#"{"mini_player_width":500}"#).unwrap();
        assert_eq!(prefs.mini_player_width, Some(MiniPlayerWidth::from(500)));
        let saved = serde_json::to_string(&prefs).unwrap();
        let restored: MediaPrefs = serde_json::from_str(&saved).unwrap();
        assert_eq!(restored.mini_player_width, prefs.mini_player_width);
    }

    #[test]
    fn mini_player_width_normalizes_restored_out_of_range_preferences() {
        let tiny: MediaPrefs = serde_json::from_str(r#"{"mini_player_width":20}"#).unwrap();
        let huge: MediaPrefs = serde_json::from_str(r#"{"mini_player_width":800}"#).unwrap();
        assert_eq!(tiny.mini_player_width.map(u16::from), Some(200));
        assert_eq!(huge.mini_player_width.map(u16::from), Some(640));
    }

    #[test]
    fn home_mini_player_is_opt_in_and_persists() {
        let mut prefs: MediaPrefs = serde_json::from_str("{}").unwrap();
        assert!(!prefs.home_mini_player);

        prefs.home_mini_player = true;
        let saved = serde_json::to_string(&prefs).unwrap();
        let restored: MediaPrefs = serde_json::from_str(&saved).unwrap();
        assert!(restored.home_mini_player);
    }

    #[test]
    fn volume_balance_defaults_on_for_existing_levels_and_saves_opt_out() {
        let mut prefs: MediaPrefs =
            serde_json::from_str(r#"{"volume":{"level":72,"limit":150}}"#).unwrap();
        assert!(prefs.volume.balance);
        prefs.volume.balance = false;
        let saved: MediaPrefs = serde_json::from_value(serde_json::to_value(&prefs).unwrap()).unwrap();
        assert_eq!(saved.volume, prefs.volume);
        assert_eq!(saved.output(false, Default::default()).volume.level, 72);
        assert!(!saved.output(false, Default::default()).volume.balance);
    }

    #[test]
    fn obsolete_window_audio_preferences_are_ignored() {
        let prefs: MediaPrefs = serde_json::from_str(
            r#"{"sync":"desync","wheel_volume":false,"window_wheel_volume":true,"window_audio":"mix"}"#,
        )
        .unwrap();
        assert_eq!(prefs, MediaPrefs::default());
        assert!(prefs.scroll_mini_player);
        let saved = serde_json::to_value(prefs).unwrap();
        assert!(saved.get("sync").is_none());
        assert!(saved.get("wheel_volume").is_none());
        assert!(saved.get("window_wheel_volume").is_none());
        assert!(saved.get("window_audio").is_none());
    }

    #[test]
    fn clearing_a_preferred_cdn_only_affects_its_playback_kind() {
        let mut prefs = MediaPrefs {
            cdn_host: Some("video.example".into()),
            live_cdn: Some("live.example".into()),
            ..MediaPrefs::default()
        };

        MediaChange::PreferredCdn(CdnKind::Video, None).apply(&mut prefs);
        assert_eq!(prefs.cdn_host, None);
        assert_eq!(prefs.live_cdn.as_deref(), Some("live.example"));

        MediaChange::PreferredCdn(CdnKind::Video, Some("other-video.example".into())).apply(&mut prefs);
        MediaChange::PreferredCdn(CdnKind::Live, None).apply(&mut prefs);
        assert_eq!(prefs.cdn_host.as_deref(), Some("other-video.example"));
        assert_eq!(prefs.live_cdn, None);
    }

    #[test]
    fn interpolation_is_opt_in_and_never_applied_to_live_video() {
        use media_core::playback::{SuperResolution, interpolation::Quality};
        let mut prefs: MediaPrefs = serde_json::from_str("{}").unwrap();
        assert!(!prefs.output(false, SuperResolution::Off).interpolation.enabled);
        prefs.interpolation.enabled = true;
        prefs.interpolation.quality = Quality::Performance;
        let saved = serde_json::to_string(&prefs).unwrap();
        let restored: MediaPrefs = serde_json::from_str(&saved).unwrap();
        assert_eq!(
            restored.output(false, SuperResolution::Off).interpolation,
            prefs.interpolation
        );
        assert!(!restored.output(true, SuperResolution::Off).interpolation.enabled);
    }
}
