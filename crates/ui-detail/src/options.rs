use gpui_kit::{
    Anchor, Context, Div,
    component::{
        button::{Button, ButtonVariants},
        menu::{DropdownMenu, PopupMenuItem},
    },
    div,
    prelude::*,
    rgb,
};
use media_core::{
    playback::{Command, PictureFit, PlayerOptions, VideoOptions},
    playlist::EndBehavior,
};

use ui_core::services::LocalHistory;
use ui_kit::ui;
use ui_core::playback::FITS;

use super::{DetailView, Playback};

#[derive(Clone, Copy, Default)]
pub(super) struct Picture {
    fit: PictureFit,
    rotation: u16,
    mirrored: bool,
}

impl DetailView {
    pub(super) fn reset_session_controls(&mut self) {
        self.picture = Picture::default();
        self.current_rate = None;
        self.media.reset_cdn();
        self.repeat_current = None;
    }

    pub(super) fn video_options(&self) -> VideoOptions {
        VideoOptions {
            rate: self.current_rate.unwrap_or(self.options.video.rate),
            fit: self.picture.fit,
            rotation: self.picture.rotation,
            mirrored: self.picture.mirrored,
        }
    }

    pub(super) fn refresh_options(&mut self, cx: &mut Context<Self>) {
        match cx
            .global::<LocalHistory>()
            .store()
            .and_then(|store| store.player_options().map_err(|error| error.to_string()))
        {
            Ok(options) => self.apply_options(options, cx),
            Err(error) => self.settings_error = Some(format!("无法读取播放设置。{error}")),
        }
    }

    pub(super) fn edit_options(
        &mut self,
        cx: &mut Context<Self>,
        edit: impl FnOnce(&mut PlayerOptions),
    ) {
        if ui_core::services::DataWork::busy(cx) {
            self.settings_error = Some("应用数据操作正在进行，请稍候。".into());
            cx.notify();
            return;
        }
        match cx.global::<LocalHistory>().update_player_options(edit) {
            Ok(options) => {
                self.settings_error = None;
                self.apply_options(options, cx);
            }
            Err(error) => self.settings_error = Some(format!("无法保存播放设置。{error}")),
        }
        cx.notify();
    }

    fn apply_options(&mut self, options: PlayerOptions, cx: &mut Context<Self>) {
        let before = self.video_options();
        let subtitle_policy_changed = self.options.subtitles.policy != options.subtitles.policy;
        self.options = options;
        #[cfg(target_os = "macos")]
        self.sync_repeat_menu();
        self.apply_video_options(before);
        if subtitle_policy_changed {
            self.sync_subtitles(cx);
        }
    }

    fn edit_picture(&mut self, cx: &mut Context<Self>, edit: impl FnOnce(&mut Picture)) {
        let before = self.video_options();
        edit(&mut self.picture);
        self.apply_video_options(before);
        cx.notify();
    }

    pub(super) fn step_rate(&mut self, direction: super::input::Direction, cx: &mut Context<Self>) {
        use super::input::Direction;

        let current = self.video_options().rate;
        let next = match direction {
            Direction::Backward => self.options.rates.iter().rev().find(|&&rate| rate < current),
            Direction::Forward => self.options.rates.iter().find(|&&rate| rate > current),
        };
        if let Some(&rate) = next {
            self.set_shortcut_rate(rate, cx);
        }
    }

    pub(super) fn set_shortcut_rate(&mut self, rate: u16, cx: &mut Context<Self>) {
        if self.speed_hold.applied() {
            return;
        }
        let before = self.video_options();
        self.current_rate = Some(rate);
        self.apply_video_options(before);
        cx.notify();
    }

    fn apply_video_options(&self, before: VideoOptions) {
        let after = self.video_options();
        if let Playback::Active { player, .. } = &self.playback {
            if before.rate != after.rate {
                player.send(Command::SetSpeed(f64::from(after.rate) / 100.));
            }
            if before.rotation != after.rotation {
                player.send(Command::Rotate(after.rotation));
            }
            if before.mirrored != after.mirrored {
                player.send(Command::SetMirror(after.mirrored));
            }
        }
    }

    pub(super) fn picture_options(&self, cx: &Context<Self>) -> Div {
        let video = self.video_options();
        let label = FITS
            .iter()
            .find_map(|(fit, label)| (*fit == video.fit).then_some(*label))
            .unwrap_or("自动");
        let view = cx.weak_entity();
        let fit = Button::new("picture-fit")
            .ghost()
            .label(label)
            .accessibility_label(format!("画面比例 · {label}"))
            .dropdown_menu_with_anchor(Anchor::BottomCenter, move |mut menu, _, _| {
                for (fit, label) in FITS {
                    let view = view.clone();
                    menu = menu.item(PopupMenuItem::new(label).checked(video.fit == fit).on_click(
                        move |_, _, cx| {
                            let _ = view.update(cx, |view, cx| {
                                view.edit_picture(cx, |picture| picture.fit = fit)
                            });
                        },
                    ));
                }
                menu
            });
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(self.option_row("画面比例").child(fit))
            .child(self.option_row("旋转画面").children([0, 90, 180, 270].map(|rotation| {
                ui::chip(
                    ("rotate", usize::from(rotation)),
                    format!("{rotation}°"),
                    video.rotation == rotation,
                    self.palette.player(),
                )
                .on_click(cx.listener(move |view, _, _, cx| {
                    view.edit_picture(cx, |picture| picture.rotation = rotation);
                }))
            })))
    }

    pub(super) fn rotate_clockwise(&mut self, cx: &mut Context<Self>) {
        self.edit_picture(cx, |picture| picture.rotation = (picture.rotation + 90) % 360);
    }

    pub(super) fn toggle_mirror(&mut self, cx: &mut Context<Self>) {
        self.edit_picture(cx, |picture| picture.mirrored = !picture.mirrored);
    }

    pub(super) fn end_behavior(&self) -> Option<EndBehavior> {
        let configured = self
            .options
            .end_behavior
            .or_else(|| self.media.audio_only.then_some(self.media_prefs.audio_end));
        match self.repeat_current {
            Some(true) => Some(EndBehavior::RepeatCurrent),
            Some(false) if configured == Some(EndBehavior::RepeatCurrent) => None,
            _ => configured,
        }
    }

    pub fn repeating(&self) -> bool {
        self.end_behavior() == Some(EndBehavior::RepeatCurrent)
    }

    #[cfg(target_os = "macos")]
    pub(super) fn repeat_menu_state(&self) -> Option<bool> {
        self.interaction.active_cid().is_none().then(|| self.repeating())
    }

    #[cfg(target_os = "macos")]
    fn sync_repeat_menu(&self) {
        if let Playback::Active { media_track, .. } = &self.playback {
            media_track.update_menu_controls(|controls| {
                controls.repeat = self.repeat_menu_state();
            });
        }
    }

    pub fn toggle_repeat(&mut self, cx: &mut Context<Self>) {
        self.repeat_current = Some(!self.repeating());
        #[cfg(target_os = "macos")]
        self.sync_repeat_menu();
        cx.notify();
    }

    pub(super) fn option_row(&self, label: &'static str) -> Div {
        div().flex().flex_wrap().items_center().gap_2().child(
            div()
                .text_sm()
                .text_color(rgb(self.palette.player().muted))
                .child(label),
        )
    }
}

pub(super) use ui_kit::ui::player::rate_label;
