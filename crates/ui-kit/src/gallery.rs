mod cover;
mod export;
mod lightbox;
pub mod pictures;
mod video_card;
mod video_tile;
mod season_card;

use gpui_kit::{Context, FocusHandle, Window, prelude::*};

pub use cover::{CoverActivation, CoverPress, VideoCover};
use export::{Save, SaveStatus};
pub use lightbox::{Lightbox, OpenLightbox};
pub use video_card::{
    CardMenu, CardOverlay, CardRemoval, LaterAction, VideoCardAction, VideoCardMenu, VideoCardWrite,
    VideoCreator, WriteResult,
};
pub use video_tile::VideoTile;
pub use season_card::SeasonAction;

gpui_kit::actions!(gallery, [CloseGallery]);

pub fn bind_keys(cx: &mut gpui_kit::App) {
    lightbox::bind_keys(cx);
    let context = Some("VideoQuickLook && !PopupMenu && !PopoverContent && !Input");
    cx.bind_keys(
        ["escape", "space"].map(|key| gpui_kit::KeyBinding::new(key, gpui_kit::NoAction, context)),
    );
}

pub struct Gallery {
    panel: cover::Panel,
    saving: SaveStatus,
    inspection: Option<gpui_kit::Entity<Lightbox>>,
    focus: FocusHandle,
    previous_focus: Option<FocusHandle>,
}

impl Gallery {
    pub fn new(cover: VideoCover, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let previous_focus = window.focused(cx);
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        Self {
            panel: cover::Panel::new(cover, window, cx),
            saving: SaveStatus::Ready,
            inspection: None,
            focus,
            previous_focus,
        }
    }

    pub fn close(&mut self, mut window: Option<&mut Window>, cx: &mut Context<Self>) {
        if let Some(inspection) = self.inspection.take() {
            inspection.update(cx, |view, cx| view.close(window.as_deref_mut(), cx));
        }
        self.panel.release(cx);
        if let (Some(window), Some(focus)) = (window, self.previous_focus.take()) {
            focus.focus(window, cx);
        }
    }

    fn save(&mut self, save: Save, window: &Window, cx: &mut Context<Self>) {
        if self.saving.pending() {
            return;
        }
        self.saving = SaveStatus::Pending;
        save.start(window, cx, |view, status, _| view.saving = status);
        cx.notify();
    }
}

impl Render for Gallery {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(inspection) = &self.inspection {
            return gpui_kit::div()
                .absolute()
                .inset_0()
                .key_context("Modal InspectCover")
                .on_action(cx.listener(|gallery, _: &CloseGallery, window, cx| {
                    if let Some(inspection) = gallery.inspection.take() {
                        inspection.update(cx, |view, cx| view.close(Some(window), cx));
                    }
                    gallery.focus.focus(window, cx);
                    cx.notify();
                }))
                .child(inspection.clone());
        }
        self.cover_panel(&self.panel, window, cx)
    }
}
