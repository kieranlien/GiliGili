use std::num::NonZeroU64;

use app_core::{
    Episode, VideoCard,
    links::{Bvid, CommentAnchor},
    pgc::PlaybackEpisode,
    streams::Codec,
};
use gpui_kit::{AsyncWindowContext, Context, WeakEntity, Window};
use media_core::{
    playback::{Phase, PictureFit},
    playlist::Playlist,
};

pub use app_core::list::ListAction;

use crate::{navigation::Page, services::LocalHistory};

mod preview;
mod suspended;

pub use preview::{PreviewStart, start_muted_preview};
pub use suspended::{ResumeScope, SuspendedPlayback, SuspendedVisit};

pub fn update_in_owner_window<T: 'static, R>(
    view: &WeakEntity<T>,
    cx: &mut AsyncWindowContext,
    update: impl FnOnce(&mut T, &mut Window, &mut Context<T>) -> R,
) -> gpui_kit::Result<R> {
    cx.update(|window, cx| view.update(cx, |view, cx| update(view, window, cx)))?
}

pub struct PlaybackWindow {
    #[cfg(target_os = "linux")]
    owner: Option<platform::desktop::WaylandOwner>,
}

impl PlaybackWindow {
    pub fn new(_window: &Window, _cx: &gpui_kit::App) -> Self {
        Self {
            #[cfg(target_os = "linux")]
            owner: platform::desktop::WaylandOwner::for_window(_window, _cx),
        }
    }

    pub async fn reattach(&mut self, _cx: &mut AsyncWindowContext) {
        #[cfg(target_os = "linux")]
        if let Some(owner) = &mut self.owner {
            owner.reattach(_cx).await;
        }
    }

    pub(crate) fn reveal(&self, _cx: &gpui_kit::AsyncApp) {
        #[cfg(target_os = "linux")]
        if let Some(owner) = &self.owner {
            owner.reveal(_cx);
        }
    }
}

#[derive(Clone)]
pub struct CdnSample {
    pub bvid: Bvid,
    pub cid: NonZeroU64,
    pub episode: Option<PlaybackEpisode>,
    pub title: String,
    pub quality: u32,
    pub codec: Option<Codec>,
}

pub const FITS: [(PictureFit, &str); 9] = [
    (PictureFit::Auto, "自动"),
    (PictureFit::Stretch, "拉伸"),
    (PictureFit::Crop, "裁剪"),
    (PictureFit::Width, "等宽"),
    (PictureFit::Height, "等高"),
    (PictureFit::Original, "原始"),
    (PictureFit::ScaleDown, "限制"),
    (PictureFit::FourThree, "4:3"),
    (PictureFit::SixteenNine, "16:9"),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Departure {
    Other,
    HomeMiniPlayer,
    Playback,
    FullscreenPlayback,
    Closing,
    SameView,
}

impl Departure {
    pub fn to_page(page: Page, enabled: bool) -> Self {
        if enabled && matches!(page, Page::Home(_)) {
            Self::HomeMiniPlayer
        } else {
            Self::Other
        }
    }

    pub fn presentation(self, external: bool, can_embed: bool) -> Option<Presentation> {
        if matches!(self, Self::Playback | Self::FullscreenPlayback | Self::Closing) {
            None
        } else if external {
            Some(Presentation::External)
        } else if self == Self::HomeMiniPlayer && can_embed {
            Some(Presentation::Embedded)
        } else {
            None
        }
    }

    pub fn allows_suspend(self) -> bool {
        matches!(self, Self::Other | Self::HomeMiniPlayer)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Presentation {
    External,
    Embedded,
}

#[derive(Default)]
pub struct AutoFullscreen {
    pending: bool,
}

impl AutoFullscreen {
    pub fn new(enabled: bool) -> Self {
        Self { pending: enabled }
    }

    pub fn cancel(&mut self) {
        self.pending = false;
    }

    pub fn take_on_start(&mut self, phase: &Phase) -> bool {
        matches!(phase, Phase::Playing | Phase::Paused | Phase::Buffering)
            && std::mem::take(&mut self.pending)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PlaybackSurface {
    Page,
    Embedded,
    Hidden,
}

impl PlaybackSurface {
    pub fn on_departure(presentation: Option<Presentation>) -> Self {
        match presentation {
            Some(Presentation::Embedded) => Self::Embedded,
            _ => Self::Hidden,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PlaybackTitlePlacement {
    TitleBar,
    Page,
}

#[derive(Clone, Copy)]
pub enum FrameOutput<'a> {
    Window(&'a Window),
    Preserve(&'a Window),
}

#[derive(Clone, Default)]
pub struct VideoOpen {
    pub card: Option<VideoCard>,
    pub playlist: Option<Playlist<Episode>>,
    pub anchor: Option<CommentAnchor>,
    pub play_now: bool,
    pub audio_only: bool,
}

#[derive(Clone)]
pub struct ListPlayback {
    pub audio_only: bool,
    playlist: Playlist<Episode>,
    from_beginning: bool,
}

impl ListPlayback {
    pub fn playlist(&self) -> &Playlist<Episode> {
        &self.playlist
    }

    pub fn from_beginning(&self) -> bool {
        self.from_beginning
    }

    pub fn new(entries: Vec<Episode>, action: ListAction, cx: &gpui_kit::App) -> Option<Self> {
        let start = action.start(&entries, LocalHistory::recent_playback(cx))?;
        Some(Self {
            audio_only: action == ListAction::Audio,
            playlist: Playlist::new(entries, start.index, start.order)?,
            from_beginning: start.from_beginning,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{AutoFullscreen, Departure, Phase, Presentation};
    use crate::navigation::{Destination, HomeTab, Page};

    #[test]
    fn fullscreen_waits_for_playback_and_never_reopens_on_the_next_status() {
        for phase in [Phase::Playing, Phase::Paused, Phase::Buffering] {
            let mut fullscreen = AutoFullscreen::new(true);
            assert!(!fullscreen.take_on_start(&Phase::Loading));
            assert!(fullscreen.take_on_start(&phase));
            assert!(!fullscreen.take_on_start(&Phase::Playing));
        }
    }

    #[test]
    fn disabled_or_cancelled_fullscreen_leaves_the_page_layout_in_place() {
        let mut fullscreen = AutoFullscreen::new(false);
        assert!(!fullscreen.take_on_start(&Phase::Playing));
        let mut fullscreen = AutoFullscreen::new(true);
        fullscreen.cancel();
        assert!(!fullscreen.take_on_start(&Phase::Playing));
    }

    #[test]
    fn only_an_enabled_departure_to_home_opens_the_mini_player() {
        let home = Page::Home(HomeTab::Recommend);
        let other = Page::Section(Destination::Search);
        assert_eq!(
            Departure::to_page(home, true).presentation(false, true),
            Some(Presentation::Embedded)
        );
        assert_eq!(Departure::to_page(home, false).presentation(false, true), None);
        assert_eq!(Departure::to_page(other, true).presentation(false, true), None);
        assert_eq!(Departure::to_page(home, true).presentation(false, false), None);
    }

    #[test]
    fn opening_another_player_does_not_keep_the_previous_presentation() {
        for departure in [Departure::Playback, Departure::FullscreenPlayback] {
            assert_eq!(departure.presentation(true, true), None);
        }
    }

    #[test]
    fn external_playback_continues_without_opening_the_mini_player() {
        for departure in [Departure::HomeMiniPlayer, Departure::Other] {
            assert_eq!(departure.presentation(true, true), Some(Presentation::External));
            assert_eq!(departure.presentation(true, false), Some(Presentation::External));
        }
    }
}
