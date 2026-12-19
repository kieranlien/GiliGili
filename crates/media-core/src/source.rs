use std::{num::NonZeroU64, path::PathBuf, sync::Arc};

use serde::{Deserialize, Serialize};

pub type RelayFactory = fn(&Media) -> Option<Box<dyn PlaybackRelay>>;

pub trait PlaybackRelay {
    fn candidate(&self) -> MediaCandidate;
    fn upstream(&self) -> (&str, Option<&str>);
    fn cancel_pending(&self);
    fn retry_video_range(&self) -> bool;
    fn exhausted(&self) -> bool;
}

pub enum Source {
    Online(Media),
    Local(LocalMedia),
    File(PathBuf),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AudioResourceKey {
    pub video: String,
    pub part: NonZeroU64,
    pub quality: u32,
    pub codec: String,
    pub codec_id: Option<u32>,
    pub language: String,
}

#[derive(Clone)]
pub struct Media {
    pub audio_key: Option<AudioResourceKey>,
    pub volume: Option<TrackVolume>,
    pub candidates: Vec<MediaCandidate>,
    pub referer: String,
}

#[derive(Clone)]
pub struct MediaCandidate {
    pub url: String,
    pub audio: Option<Arc<AudioCandidates>>,
}

pub struct AudioCandidates {
    pub primary: String,
    pub backups: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TrackVolume {
    pub measured_i: f64,
    pub measured_tp: f64,
    pub target_i: f64,
    pub target_tp: f64,
}

impl TrackVolume {
    pub fn gain(&self) -> f64 {
        (self.target_i - self.measured_i)
            .min(self.target_tp - self.measured_tp)
            .clamp(-96., 12.)
    }
}

pub struct LocalMedia {
    pub tracks: LocalTracks,
    pub volume: Option<TrackVolume>,
}

pub enum LocalTracks {
    Video {
        parts: Vec<(PathBuf, u64)>,
        audio: Option<PathBuf>,
    },
    Audio(PathBuf),
}
