use std::num::NonZeroU64;

use media_core::source::Source;

use super::{
    AudioQuality, AudioQualityPreference, Codec, Selection, StreamCatalog, StreamOptions, VideoQuality,
    VideoQualityPreference, CatalogRequest, PlaybackRestriction,
};
use crate::{
    Application, RequestError,
    links::Bvid,
    pgc::{Season, SeasonEpisode, EpisodeSection, PlaybackEpisode},
    pgc_browse::FollowPosition,
};

#[derive(Clone)]
pub enum PreviewTarget {
    Video(Bvid, NonZeroU64),
    Episode {
        bvid: Bvid,
        cid: NonZeroU64,
        episode: PlaybackEpisode,
        restriction: Option<PlaybackRestriction>,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PreviewProgress {
    Unknown,
    Watching {
        episode: Option<NonZeroU64>,
        position: Option<FollowPosition>,
    },
    Finished,
}

impl Season {
    pub fn preview_target(&self, progress: PreviewProgress) -> Option<(String, PreviewTarget)> {
        let ep = select_episode(&self.sections, self.resume.map(|r| r.episode), progress)?;
        Some((
            ep.title.clone(),
            PreviewTarget::Episode {
                bvid: ep.bvid.clone()?,
                cid: ep.cid?,
                episode: ep.playback(self.kind)?,
                restriction: ep.restriction,
            },
        ))
    }
}

fn select_episode(
    sections: &[EpisodeSection],
    resume: Option<NonZeroU64>,
    progress: PreviewProgress,
) -> Option<&SeasonEpisode> {
    let main = sections
        .iter()
        .find(|s| s.title == "正片")
        .map_or(&[][..], |s| s.episodes.as_slice());
    let playable = |ep: &&SeasonEpisode| ep.bvid.is_some() && ep.cid.is_some();
    if progress != PreviewProgress::Finished {
        let (history, position) = match progress {
            PreviewProgress::Watching { episode, position } => (episode, position),
            _ => (None, None),
        };
        if let Some(current) = resume
            .into_iter()
            .chain(history)
            .find_map(|id| main.iter().find(|ep| ep.id == id).filter(playable))
            .or_else(|| main.get(position?.episode.get() as usize - 1).filter(playable))
        {
            return Some(current);
        }
    }
    let trailer = |text: &str| {
        text.contains("预告") || text.as_bytes().windows(2).any(|pair| pair.eq_ignore_ascii_case(b"PV"))
    };
    sections
        .iter()
        .flat_map(|section| {
            let trailers_only = trailer(&section.title)
                && !section.title.contains("花絮")
                && !section.title.contains("其他");
            section.episodes.iter().filter(move |ep| {
                trailer(&ep.title) || ep.badge.as_deref().is_some_and(trailer) || trailers_only
            })
        })
        .filter(playable)
        .min_by_key(|ep| ep.id)
        .or_else(|| main.first().filter(playable))
}

#[derive(Clone, Copy)]
pub enum VideoPreview {
    Hover,
    QuickLook,
}

impl VideoPreview {
    fn selection(self, catalog: &StreamCatalog) -> Selection {
        let quality = match self {
            Self::Hover => VideoQuality::P360,
            Self::QuickLook => VideoQuality::P720,
        };
        let mut selection = catalog.default_selection(
            VideoQualityPreference::Fixed(quality),
            AudioQualityPreference::Fixed(AudioQuality::Kbps132.code()),
            &[Codec::Avc],
        );
        if matches!(self, Self::Hover) {
            selection.audio = None;
        }
        selection
    }
}

impl Application {
    pub fn preview_source(
        &self,
        target: &PreviewTarget,
        preview: VideoPreview,
        account: &crate::accounts::PlaybackAccount,
    ) -> Result<Source, RequestError> {
        let catalog = match target {
            PreviewTarget::Episode { bvid, cid, episode, restriction } => CatalogRequest {
                bvid: bvid.clone(),
                cid: *cid,
                episode: Some(*episode),
                episode_restriction: *restriction,
                account: account.clone(),
                translation: None,
            }
            .fetch(self.streams())?,
            PreviewTarget::Video(bvid, cid) => self.streams().stream_catalog(
                bvid,
                *cid,
                None,
                StreamOptions {
                    guest_1080: false,
                    authenticated: account.authenticated,
                    cookie: account.cookie.as_ref(),
                    translation: None,
                },
            )?,
        };
        let media = self.vod_media(&catalog, preview.selection(&catalog), None, false);
        if media.candidates.is_empty() {
            return Err(RequestError::Unavailable("该视频没有可用的预览。".into()));
        }
        Ok(Source::Online(media))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::streams::{AudioTrack, AudioTranslation, PlaybackAccess, VideoTrack};

    fn episode(id: u64, title: &str) -> SeasonEpisode {
        let id = NonZeroU64::new(id).unwrap();
        SeasonEpisode {
            id,
            title: title.into(),
            cover: None,
            badge: None,
            restriction: None,
            preview: None,
            aid: Some(id),
            bvid: Bvid::from_aid(id),
            cid: Some(id),
            duration_ms: 0,
        }
    }

    #[test]
    fn season_preview_uses_progress_then_trailer_then_first_episode() {
        let mut sections = vec![
            EpisodeSection {
                title: "正片".into(),
                episodes: vec![episode(1, "第一话"), episode(2, "第二话"), episode(3, "第三话")],
            },
            EpisodeSection {
                title: "预告与花絮".into(),
                episodes: vec![episode(4, "幕后"), episode(5, "官方PV")],
            },
        ];
        let current = NonZeroU64::new(2);
        let selected =
            |resume, progress| select_episode(&sections, resume, progress).map(|ep| ep.id.get());
        assert_eq!(selected(current, PreviewProgress::Unknown), Some(2));
        assert_eq!(
            selected(None, PreviewProgress::Watching { episode: current, position: None }),
            Some(2)
        );
        assert_eq!(selected(current, PreviewProgress::Finished), Some(5));
        assert_eq!(selected(None, PreviewProgress::Unknown), Some(5));
        sections[1].episodes[1].cid = None;
        assert_eq!(
            select_episode(&sections, None, PreviewProgress::Unknown)
                .unwrap()
                .id
                .get(),
            1
        );
        sections[0].episodes[0].bvid = None;
        assert!(select_episode(&sections, None, PreviewProgress::Unknown).is_none());
    }

    #[test]
    fn quick_look_keeps_audio_and_falls_back_below_720p() {
        let mut catalog = StreamCatalog {
            volume: None,
            video: [
                VideoQuality::P1080,
                VideoQuality::P480,
                VideoQuality::P360,
                VideoQuality::P720,
            ]
            .map(|quality| VideoTrack {
                quality: quality.code(),
                label: String::new(),
                codec: Some(Codec::Avc),
                separate_audio: true,
                sources: vec![],
            })
            .into(),
            audio: vec![AudioTrack {
                key: None,
                quality: AudioQuality::Kbps132.code(),
                label: String::new(),
                bitrate_bps: None,
                urls: vec![],
            }],
            translations: vec![],
            translation: AudioTranslation::Off,
            access: PlaybackAccess::Full,
            advertised_formats: vec![],
            account_uid: None,
            pgc_segments: vec![],
            resume_position: None,
            referer: String::new(),
        };
        let quick = VideoPreview::QuickLook.selection(&catalog);
        assert_eq!(quick.video, 3);
        assert_eq!(quick.audio, Some(0));
        let hover = VideoPreview::Hover.selection(&catalog);
        assert_eq!(hover.video, 2);
        assert_eq!(hover.audio, None);
        catalog.video.pop();
        assert_eq!(VideoPreview::QuickLook.selection(&catalog).video, 1);
    }
}
