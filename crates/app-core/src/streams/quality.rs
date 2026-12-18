use serde::{Deserialize, Serialize};

use super::{LiveQuality, VideoQuality};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoQualityPreference {
    #[default]
    Automatic,
    Fixed(VideoQuality),
}

impl VideoQualityPreference {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Automatic => "自动",
            Self::Fixed(quality) => quality.label(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveQualityPreference {
    #[default]
    Automatic,
    Fixed(LiveQuality),
}

impl LiveQualityPreference {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Automatic => "自动",
            Self::Fixed(quality) => quality.label(),
        }
    }

    pub const fn code(self) -> Option<u32> {
        match self {
            Self::Automatic => None,
            Self::Fixed(quality) => Some(quality.code()),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioQualityPreference {
    #[default]
    Automatic,
    Fixed(u32),
}
