use std::rc::Rc;

use app_core::{
    RequestError,
    accounts::Purpose,
    pgc::SeasonLink,
    pgc_browse::{BrowseKind, PgcCard},
};
use gpui_kit::{
    App, Window,
    assets::IconName,
    component::{Disableable, WindowExt, menu::PopupMenuItem},
    prelude::*,
    rgb,
};
use ui_core::{
    accounts::AccountChanges,
    card_follow::{CardFollows, FollowState, FollowTarget},
};
use crate::ui;
use super::CardOverlay;

#[derive(Clone)]
pub struct SeasonAction {
    target: FollowTarget,
    card: Rc<PgcCard>,
    revision: u64,
    label: &'static str,
    followed: bool,
    saving: bool,
    error: Option<String>,
}

impl SeasonAction {
    pub const GROUP: &str = "season-card";

    pub fn new(card: &PgcCard, kind: BrowseKind, known_followed: bool, cx: &App) -> Option<Self> {
        let id = match card.target {
            SeasonLink::Season(id) => id,
            SeasonLink::Episode(_) | SeasonLink::Media(_) => card.season_id?,
            _ => return None,
        };
        let target = FollowTarget::Season(id, kind);
        let state = CardFollows::state(target, cx);
        let followed = state.map_or(known_followed, FollowState::followed);
        let label = match (kind, followed) {
            (BrowseKind::Anime, false) => "追番",
            (BrowseKind::Anime, true) => "取消追番",
            (BrowseKind::Film, false) => "追剧",
            (BrowseKind::Film, true) => "取消追剧",
        };
        Some(Self {
            target,
            card: Rc::new(card.clone()),
            revision: AccountChanges::revision(cx, Purpose::Main),
            label,
            followed,
            saving: matches!(state, Some(FollowState::Saving)),
            error: match state {
                Some(FollowState::Failed { error, .. }) => Some(error.to_string()),
                _ => None,
            },
        })
    }

    fn run(&self, window: &mut Window, cx: &mut App) {
        if self.revision != AccountChanges::revision(cx, Purpose::Main)
            || CardFollows::state(self.target, cx).is_some_and(|state| state.followed() != self.followed)
        {
            return;
        }
        let write = CardFollows::toggle(self.target, Some((*self.card).clone()), self.followed, cx);
        let action = self.clone();
        window
            .spawn(cx, async move |cx| {
                let Some(result) = write.await else { return };
                let _ = cx.update(|window, cx| action.notify(result, window, cx));
            })
            .detach();
    }

    fn notify(&self, result: Result<(), RequestError>, window: &mut Window, cx: &mut App) {
        if self.revision != AccountChanges::revision(cx, Purpose::Main) {
            return;
        }
        let message = match result {
            Ok(()) => format!("已{}《{}》", self.label, self.card.title),
            Err(error) => format!("{}失败：{error}", self.label),
        };
        window.push_notification(message, cx);
    }

    pub fn item(&self) -> PopupMenuItem {
        let action = self.clone();
        PopupMenuItem::new(self.label)
            .disabled(self.saving)
            .on_click(move |_, window, cx| action.run(window, cx))
    }

    pub fn overlay(self, palette: ui::Palette, scale: f32) -> CardOverlay {
        let icon = if self.followed {
            IconName::Check
        } else {
            IconName::Plus
        };
        let button = ui::toolbar::icon_button("season-follow", icon, self.label, 28. * scale)
            .disabled(self.saving)
            .when_some(self.error.clone(), |button, error| {
                button.tooltip(error).text_color(rgb(palette.danger.ink))
            })
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                self.run(window, cx);
            });
        CardOverlay::new(button, scale)
    }
}

#[test]
fn season_results_notify_only_the_current_account_without_opening_a_dialog() {
    use std::num::NonZeroU64;
    use gpui_kit::{Empty, TestAppContext, TestDispatcher, component::Root};

    let mut app = TestAppContext::build(TestDispatcher::new(0), None);
    app.update(gpui_kit::init);
    let (_, cx) = app.add_window_view(|window, cx| Root::new(cx.new(|_| Empty), window, cx));
    cx.update(|window, cx| {
        let card = PgcCard {
            target: SeasonLink::Season(NonZeroU64::MIN),
            season_id: Some(NonZeroU64::MIN),
            title: "测试作品".into(),
            cover: None,
            badge: None,
            details: vec![],
        };
        let action = SeasonAction::new(&card, BrowseKind::Anime, false, cx).unwrap();
        action.notify(Ok(()), window, cx);
        assert_eq!(window.notifications(cx).len(), 1);
        action.notify(Err(RequestError::SignIn("请先登录".into())), window, cx);
        assert_eq!(window.notifications(cx).len(), 2);
        AccountChanges::notify(cx, Some(Purpose::Main));
        action.notify(Ok(()), window, cx);
        assert_eq!(window.notifications(cx).len(), 2);
        assert!(!window.has_active_dialog(cx));
    });
}
