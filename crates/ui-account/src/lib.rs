use ui_core::network::ReadExecutor;
mod login;
mod switcher;
pub use switcher::switcher;
pub mod privacy;

use std::{
    collections::BTreeMap,
    num::NonZeroU64,
    time::{Duration, Instant},
};

use app_core::{
    Application, RequestError,
    accounts::{Account, Accounts, Buvid, Identity, LoginTarget, Purpose},
    snapshots,
    space::account::{Membership, MembershipTier, ProfileSummary},
};
use gpui_kit::{
    Anchor, AnyElement, App, Context, Div, ElementId, Entity, EntityId, FontWeight, Hsla, Pixels,
    RenderOnce, SharedString, Subscription, Task, Window,
    assets::IconName,
    base::input::InputState,
    component::{
        Disableable, Icon, Sizable, WindowExt,
        alert::Alert,
        button::{Button, ButtonCustomVariant, ButtonVariant, ButtonVariants},
        input::Input,
        menu::{DropdownMenu, PopupMenuItem},
        searchable_list::SearchableListItem,
    },
    div,
    prelude::*,
    px, rems, rgb,
};

use ui_core::{
    accounts::AccountChanges,
    services::application,
    snapshot::{LoadMode, SnapshotRead},
};
use ui_kit::ui::{
    self, DialogSize, Palette,
    settings::{
        Entry, detail_entry, child_rows, SECTION_GAP, SettingsChoice, hint, row_inset, section,
        setting_label,
    },
};

use login::LoginIntent;

pub const GUEST_MODE: &str = "游客模式";
const PROFILE_REFRESH_INTERVAL: Duration = Duration::from_secs(60);

pub struct SavedAccounts {
    pub accounts: Vec<Account>,
    assignments: [Identity; Purpose::ALL.len()],
}

impl SavedAccounts {
    pub fn read(store: &dyn Accounts) -> Result<Self, String> {
        let [main, history, recommendations, playback] = Purpose::ALL;
        Ok(Self {
            accounts: store.accounts()?,
            assignments: [
                store.selected(main)?,
                store.selected(history)?,
                store.selected(recommendations)?,
                store.selected(playback)?,
            ],
        })
    }

    pub fn selected(&self, purpose: Purpose) -> Identity {
        self.assignments[purpose.index()]
    }

    pub fn selected_account(&self, purpose: Purpose) -> Option<&Account> {
        let Identity::Saved(uid) = self.selected(purpose) else {
            return None;
        };
        self.accounts.iter().find(|account| account.mid == uid)
    }

    pub fn assignments(&self) -> impl Iterator<Item = (Purpose, Identity)> + '_ {
        Purpose::ALL
            .into_iter()
            .map(|purpose| (purpose, self.selected(purpose)))
    }

    pub fn history_sync_hint(&self) -> Option<String> {
        let history = self.selected(Purpose::History);
        match history {
            Identity::Guest => Some("游客模式下暂停同步".into()),
            _ if history == self.selected(Purpose::Main) => None,
            Identity::Saved(_) => Some(format!("同步至 {}", self.label(history))),
        }
    }

    fn scenario_summary(&self) -> String {
        let main = self.selected(Purpose::Main);
        if main == Identity::Guest {
            return "尚未设置主账号".into();
        }
        let mut overrides = self.assignments().filter(|(_, id)| *id != main);
        let Some((purpose, id)) = overrides.next() else {
            return "全部跟随主账号".into();
        };
        let count = 1 + overrides.count();
        if count > 1 {
            return format!("{count} 个场景未跟随主账号");
        }
        let label = match purpose {
            Purpose::Playback => "取流",
            _ => purpose.label(),
        };
        match id {
            Identity::Guest => format!("{label}使用{GUEST_MODE}"),
            Identity::Saved(_) => format!("{label}使用 {}", self.label(id)),
        }
    }

    pub fn label(&self, identity: Identity) -> String {
        match identity {
            Identity::Guest => GUEST_MODE.into(),
            Identity::Saved(uid) => self
                .accounts
                .iter()
                .find(|account| account.mid == uid)
                .map_or_else(|| format!("UID {uid}"), |account| account.name.clone()),
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
struct AccountOption {
    identity: Identity,
    name: SharedString,
    avatar_url: Option<String>,
    palette: Palette,
}

impl AccountOption {
    fn content(&self) -> Div {
        div()
            .flex()
            .items_center()
            .gap_1p5()
            .min_w_0()
            .text_size(rems(12. / 14.))
            .child(avatar(self.avatar_url.as_ref(), px(16.), self.palette))
            .child(div().min_w_0().flex_1().truncate().child(self.name.clone()))
    }
}

impl SearchableListItem for AccountOption {
    type Value = Identity;

    fn title(&self) -> SharedString {
        self.name.clone()
    }

    fn value(&self) -> &Identity {
        &self.identity
    }

    fn display_title(&self) -> Option<AnyElement> {
        Some(self.content().into_any_element())
    }

    fn render(&self, _: &mut Window, _: &mut App) -> impl IntoElement {
        self.content()
    }
}

pub fn membership_status(summary: Option<&ProfileSummary>) -> Membership {
    summary.map_or(Membership::Unknown, |profile| profile.membership.at(chrono::Utc::now()))
}

pub fn membership_label(summary: Option<&ProfileSummary>) -> Option<String> {
    let Membership::Active { tier, expires_at } = membership_status(summary) else {
        return None;
    };
    let label = match tier {
        MembershipTier::Monthly => "月度大会员",
        MembershipTier::Annual => "年度大会员",
        MembershipTier::Other => "大会员",
    };
    Some(membership_with_expiry(label, expires_at))
}

fn membership_with_expiry(label: &str, expires_at: Option<chrono::DateTime<chrono::Utc>>) -> String {
    match expires_at {
        Some(date) => {
            format!("{label}（{} 到期）", date.with_timezone(&chrono::Local).format("%Y-%m-%d"))
        }
        None => label.to_owned(),
    }
}

fn account_status(summary: Option<&ProfileSummary>) -> String {
    let mut parts = Vec::with_capacity(2);
    if let Some(level) = summary.and_then(|profile| profile.level) {
        parts.push(format!("Lv.{level}"));
    }
    if let Membership::Active { expires_at, .. } = membership_status(summary) {
        parts.push(membership_with_expiry("大会员", expires_at));
    }
    parts.join(" · ")
}

fn account_identity(
    name: &str,
    uid: NonZeroU64,
    summary: Option<&ProfileSummary>,
    main: bool,
    palette: Palette,
    cx: &App,
) -> Div {
    let status = account_status(summary);
    let copy_uid = ui::feedback::copy_button(
        ("copy-account-uid", uid.get()),
        format!("UID {uid}"),
        uid.to_string(),
        move |button| {
            let action = format!("复制 UID {uid}");
            button
                .ghost()
                .small()
                .compact()
                .px_0()
                .h(rems(18. / 14.))
                .max_w_full()
                .flex_none()
                .cursor_pointer()
                .text_size(rems(12. / 14.))
                .text_color(rgb(palette.muted))
                .tooltip(action.clone())
                .accessibility_label(action)
        },
    );
    let details = div()
        .debug_selector(|| "account-details".into())
        .flex()
        .items_center()
        .min_w_0()
        .gap_1()
        .when(!status.is_empty(), |line| {
            line.child(hint(status, cx).min_w_0().truncate())
                .child(hint("·", cx).flex_none())
        })
        .child(
            div()
                .debug_selector(|| format!("account-uid-{uid}"))
                .flex_none()
                .max_w_full()
                .child(copy_uid),
        );
    let title = div()
        .flex()
        .items_center()
        .min_w_0()
        .gap_2()
        .child(
            div()
                .debug_selector(|| "account-name".into())
                .min_w_0()
                .truncate()
                .font_weight(FontWeight::MEDIUM)
                .child(name.to_owned()),
        )
        .children(main.then(|| {
            ui::badge(palette, "主账号", Some(palette.info), true)
                .debug_selector(|| "main-account-badge".into())
        }));
    div()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .gap_0p5()
        .child(title)
        .child(details)
}

pub fn avatar(url: Option<&String>, diameter: Pixels, palette: Palette) -> Div {
    div()
        .size(diameter)
        .flex_none()
        .rounded_full()
        .overflow_hidden()
        .flex()
        .items_center()
        .justify_center()
        .bg(palette.selection_fill())
        .text_color(rgb(palette.selection_ink()))
        .child(match url {
            Some(url) => ui::avatar(Some(url)).into_any_element(),
            None => Icon::new(IconName::User).size(diameter * 0.56).into_any_element(),
        })
}

fn log_summary_error(uid: NonZeroU64, error: &RequestError) {
    let reason = error.diagnostic();
    eprintln!("无法读取已保存账号的资料（UID {uid}）：{reason}");
}

pub fn composer_account(account: Option<&Account>) -> String {
    account.map_or_else(
        || "当前账号 · 未登录".into(),
        |account| format!("当前账号 · {}（UID {}）", account.name, account.mid),
    )
}

type Resume = Box<dyn FnOnce(&mut Window, &mut App)>;

pub fn offer_login<T: 'static>(
    target: LoginTarget,
    window: &mut Window,
    cx: &mut Context<T>,
    resume: impl FnOnce(&mut T, &mut Window, &mut Context<T>) + 'static,
) {
    let (answer, prompt) = async_channel::bounded(1);
    window.open_alert_dialog(cx, move |dialog, _, _| {
        let confirmed = answer.clone();
        let dismissed = answer.clone();
        dialog
            .confirm()
            .centered()
            .title("需要重新登录哔哩哔哩")
            .description("登录后将继续刚才的操作。")
            .ok_text("重新登录")
            .cancel_text("取消")
            .cancel_variant(ButtonVariant::Ghost)
            .on_ok(move |_, _, _| {
                let _ = confirmed.try_send(true);
                true
            })
            .on_close(move |_, _, _| {
                let _ = dismissed.try_send(false);
            })
    });
    cx.spawn_in(window, async move |view, cx| {
        if prompt.recv().await == Ok(true) {
            let _ = view.update_in(cx, |_, window, cx| login_and_resume(target, window, cx, resume));
        }
    })
    .detach();
}

pub fn login_and_resume<T: 'static>(
    target: LoginTarget,
    window: &mut Window,
    cx: &mut Context<T>,
    resume: impl FnOnce(&mut T, &mut Window, &mut Context<T>) + 'static,
) {
    let view = cx.weak_entity();
    login::open(
        LoginIntent::ForPurpose(
            target,
            Some(Box::new(move |window, cx| {
                let _ = view.update(cx, |view, cx| resume(view, window, cx));
            })),
        ),
        window,
        cx,
    );
}

type LoginAction = Box<dyn Fn(&mut Window, &mut App) -> Result<(), String>>;

#[derive(IntoElement)]
pub struct LoginButton {
    id: &'static str,
    owner: EntityId,
    button: Button,
    login: LoginAction,
}

impl LoginButton {
    pub fn secondary(mut self) -> Self {
        self.button = self.button.secondary();
        self
    }
}

impl RenderOnce for LoginButton {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let error = window.use_keyed_state((self.id, self.owner), cx, |_, _| None::<String>);
        let notice = error.read(cx).clone().map(|message| {
            Alert::error((ElementId::from(self.id), "error"), message)
                .title("无法读取登录账号")
                .small()
                .max_w(px(360.))
        });
        div()
            .flex()
            .flex_col()
            .items_start()
            .min_w_0()
            .gap_2()
            .child(self.button.on_click(move |_, window, cx| {
                let result = (self.login)(window, cx);
                error.update(cx, |error, cx| {
                    *error = result.err();
                    cx.notify();
                });
            }))
            .children(notice)
    }
}

pub fn login_button<T: 'static>(
    id: &'static str,
    purpose: Purpose,
    cx: &Context<T>,
    resume: impl Fn(&mut T, &mut Window, &mut Context<T>) + Clone + 'static,
) -> LoginButton {
    let view = cx.weak_entity();
    LoginButton {
        id,
        owner: cx.entity_id(),
        button: Button::new(id).primary().label("重新登录"),
        login: Box::new(move |window, cx| {
            let target = LoginTarget::selected(&application(cx), purpose)?;
            let _ = view.update(cx, |_, cx| login_and_resume(target, window, cx, resume.clone()));
            Ok(())
        }),
    }
}

pub fn open_add_account(window: &mut Window, cx: &mut App) {
    login::open(LoginIntent::Add, window, cx);
}

pub fn open_guest_login(purpose: Purpose, window: &mut Window, cx: &mut App) {
    login_for_purpose(LoginTarget::for_account(purpose, None), window, cx);
}

pub fn login_for_purpose(target: LoginTarget, window: &mut Window, cx: &mut App) {
    login::open(LoginIntent::ForPurpose(target, None), window, cx);
}

#[derive(Default)]
struct AccountProfile {
    summary: SnapshotRead<ProfileSummary>,
    requested_at: Option<Instant>,
}

pub struct AccountView {
    saved: Result<SavedAccounts, String>,
    profiles: BTreeMap<NonZeroU64, AccountProfile>,
    scenarios_open: bool,
    profiles_revision: u64,
    palette: Palette,
    row_notice: Option<(NonZeroU64, String, bool)>,
    device_input: Entity<InputState>,
    device: Option<Identity>,
    pending: Option<(&'static str, Task<()>)>,
    notice: Option<String>,
    _account_events: Subscription,
}

impl AccountView {
    pub fn new(
        saved: Result<SavedAccounts, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let view = cx.weak_entity();
        ui::after_next_draw(window, move |_, cx| {
            let _ = view.update(cx, Self::refresh_memberships);
        });
        Self {
            saved,
            profiles: BTreeMap::new(),
            scenarios_open: false,
            profiles_revision: Self::profiles_revision(cx),
            palette: Palette::current(window, cx),
            row_notice: None,
            device_input: cx.new(|cx| InputState::new(window, cx).placeholder("buvid3")),
            device: None,
            pending: None,
            notice: None,
            _account_events: cx.observe_global::<AccountChanges>(Self::refresh),
        }
    }

    pub fn set_palette(&mut self, palette: Palette, cx: &mut Context<Self>) {
        if self.palette != palette {
            self.palette = palette;
            cx.notify();
        }
    }

    pub fn snapshot(&self) -> Result<&SavedAccounts, &str> {
        self.saved.as_ref().map_err(String::as_str)
    }

    pub fn summary(&self, identity: Identity) -> Option<&ProfileSummary> {
        match identity {
            Identity::Guest => None,
            Identity::Saved(uid) => self.profiles.get(&uid)?.summary.ready(),
        }
    }

    pub fn refresh_memberships(&mut self, cx: &mut Context<Self>) {
        self.refresh_profiles(false, cx);
    }

    fn read_saved(cx: &App) -> Result<SavedAccounts, String> {
        Self::with_accounts(cx, SavedAccounts::read)
    }

    fn with_accounts<R>(
        cx: &App,
        run: impl FnOnce(&dyn Accounts) -> Result<R, String>,
    ) -> Result<R, String> {
        run(application(cx).accounts()?.as_ref())
    }

    fn request<R: Send + 'static, E: Send + 'static>(
        &mut self,
        label: &'static str,
        window: &Window,
        cx: &mut Context<Self>,
        run: impl FnOnce(Application) -> Result<R, E> + Send + 'static,
        finish: impl FnOnce(&mut Self, Result<R, E>, &mut Window, &mut Context<Self>) + 'static,
    ) {
        if self.pending.is_some() {
            return;
        }
        self.notice = None;
        let api = application(cx);
        let task = cx.spawn_in(window, async move |view, cx| {
            let result = cx.background_executor().spawn(async move { run(api) }).await;
            let _ = view.update_in(cx, |this, window, cx| {
                this.pending = None;
                finish(this, result, window, cx);
                cx.notify();
            });
        });
        self.pending = Some((label, task));
        cx.notify();
    }

    fn switch(&mut self, purpose: Purpose, identity: Identity, cx: &mut Context<Self>) {
        let result = application(cx)
            .accounts()
            .and_then(|store| AccountChanges::switch(store.as_ref(), Some(purpose), identity, cx));
        self.notice = result.err();
        cx.notify();
    }

    fn profiles_revision(cx: &App) -> u64 {
        AccountChanges::profile_revision(cx)
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.saved = Self::read_saved(cx);
        let revision = Self::profiles_revision(cx);
        let sessions_changed = self.profiles_revision != revision;
        if sessions_changed {
            self.row_notice = None;
        }
        self.refresh_profiles(sessions_changed, cx);
        self.profiles_revision = revision;
        cx.notify();
    }

    fn refresh_profiles(&mut self, replace: bool, cx: &mut Context<Self>) {
        let Ok(saved) = &self.saved else {
            self.profiles.clear();
            return;
        };
        self.profiles
            .retain(|uid, _| saved.accounts.iter().any(|account| account.mid == *uid));
        if self.device.is_some_and(|identity| match identity {
            Identity::Saved(uid) => !self.profiles.contains_key(&uid),
            Identity::Guest => false,
        }) {
            self.device = None;
        }
        let now = Instant::now();
        let api = application(cx);
        let revision = api.snapshots().revision();
        for uid in saved.accounts.iter().map(|account| account.mid) {
            let profile = self.profiles.entry(uid).or_default();
            if !replace
                && profile
                    .requested_at
                    .is_some_and(|at| now.duration_since(at) < PROFILE_REFRESH_INTERVAL)
            {
                continue;
            }
            let mode = if replace {
                profile.summary.cancel();
                LoadMode::Refresh
            } else {
                LoadMode::Open
            };
            let snapshot = snapshots::account_profile(uid);
            let (hydrated, fetch) =
                profile
                    .summary
                    .begin(mode, || snapshot.read(api.snapshots()), |summary| summary);
            if hydrated {
                cx.notify();
            }
            if !fetch {
                continue;
            }
            profile.requested_at = Some(now);
            let api = application(cx);
            let task = cx.spawn(async move |view, cx| {
                let request = api.clone();
                let result = cx
                    .background_executor()
                    .spawn_read(ui_core::network::Priority::Background, async move {
                        request.account_summary(uid)
                    })
                    .await;
                let _ = view.update(cx, |view, cx| {
                    let Some(profile) = view.profiles.get_mut(&uid) else {
                        return;
                    };
                    let fetched = result.is_ok();
                    match &result {
                        Ok(summary) => {
                            snapshot.write_at(api.snapshots(), revision, summary);
                        }
                        Err(error) => log_summary_error(uid, error),
                    }
                    if profile.summary.finish(result) && fetched {
                        cx.notify();
                    }
                });
            });
            profile.summary.track(task);
        }
    }

    fn check_or_logout(
        &mut self,
        account: Account,
        logout: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let saved = Self::with_accounts(cx, |store| {
            Ok((store.session(account.mid)?, store.buvid(Identity::Saved(account.mid))?))
        });
        let (session, buvid) = match saved {
            Ok((Some(session), buvid)) => (session, buvid),
            Ok((None, _)) => return,
            Err(error) => {
                self.notice = Some(error);
                cx.notify();
                return;
            }
        };
        if logout {
            self.request(
                "正在退出账号…",
                window,
                cx,
                move |api| api.logout(&session, buvid.as_ref()),
                move |this, result, window, cx| {
                    let message = match result {
                        Ok(true) => {
                            AccountChanges::notify(cx, None);
                            if this.device == Some(Identity::Saved(account.mid)) {
                                this.device = None;
                            }
                            format!("已退出并移除 {}", account.name)
                        }
                        Ok(false) => format!("{} 的之前会话已退出", account.name),
                        Err(error) => {
                            this.row_notice =
                                Some((account.mid, format!("{}：{error}", account.name), true));
                            return;
                        }
                    };
                    this.row_notice = None;
                    window.push_notification(message, cx);
                },
            );
        } else {
            self.request(
                "正在检查登录状态…",
                window,
                cx,
                move |api| api.authentication().recheck_session(&session, buvid.as_ref()).map(drop),
                move |this, result, _, _| {
                    let failed = result.is_err();
                    let message = match result {
                        Ok(()) => "登录仍然有效".to_owned(),
                        Err(error) => error.to_string(),
                    };
                    this.row_notice = Some((account.mid, message, failed));
                },
            );
        }
    }

    fn confirm_remove(
        &mut self,
        account: Account,
        logout: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.pending.is_some() {
            return;
        }
        let action = if logout {
            "注销平台会话"
        } else {
            "移除本机信息"
        };
        let cancel = cx.focus_handle().tab_stop(true);
        let initial_focus = cancel.clone();
        let weak = cx.weak_entity();
        window.open_dialog(cx, move |dialog, window, _| {
            let weak = weak.clone();
            let account = account.clone();
            ui::dialog(dialog, window, DialogSize::Small)
                .close_button(false)
                .overlay_closable(false)
                .title(action)
                .child(
                    div()
                        .text_size(px(14.))
                        .line_height(px(22.))
                        .child(format!("{}（UID {}）", account.name, account.mid))
                        .child(div().mt_2().child(if logout {
                            "此操作会注销 B 站会话并删除本机信息。使用此账号的场景将切换到游客模式。"
                        } else {
                            "此操作会删除本机登录信息。使用此账号的场景将切换到游客模式。"
                        })),
                )
                .footer(
                    div()
                        .flex()
                        .justify_end()
                        .gap(px(8.))
                        .child(
                            Button::new("cancel-account-removal")
                                .label("取消")
                                .track_focus(&cancel)
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("confirm-account-removal")
                                .label(action)
                                .when(logout, Button::danger)
                                .when(!logout, Button::primary)
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    let _ = weak.update(cx, |view, cx| {
                                        if logout {
                                            view.check_or_logout(account.clone(), true, window, cx);
                                        } else {
                                            view.forget(&account, window, cx);
                                        }
                                        cx.notify();
                                    });
                                }),
                        ),
                )
        });
        window.defer(cx, move |window, cx| window.focus(&initial_focus, cx));
    }

    fn forget(&mut self, account: &Account, window: &mut Window, cx: &mut Context<Self>) {
        let result = application(cx)
            .forget_account(account.mid)
            .map_err(|error| format!("{}：{error}", account.name));
        match result {
            Ok(()) => {
                AccountChanges::notify(cx, None);
                if self.device == Some(Identity::Saved(account.mid)) {
                    self.device = None;
                }
                self.notice = None;
                window.push_notification(format!("已在本机移除 {}", account.name), cx);
            }
            Err(error) => self.row_notice = Some((account.mid, error, true)),
        }
    }

    fn edit_device(&mut self, identity: Identity, window: &mut Window, cx: &mut Context<Self>) {
        match Self::with_accounts(cx, |store| store.buvid(identity)) {
            Ok(value) => {
                self.device = (self.device != Some(identity)).then_some(identity);
                self.device_input.update(cx, |input, cx| {
                    input.set_value(value.as_ref().map_or("", Buvid::as_str), window, cx);
                });
            }
            Err(error) => self.notice = Some(error),
        }
        cx.notify();
    }

    fn save_device(&mut self, identity: Identity, cx: &mut Context<Self>) {
        let input = self.device_input.read(cx).value();
        let result = match input.trim() {
            "" => Self::with_accounts(cx, |store| store.set_buvid(identity, None)),
            value => Buvid::parse(value)
                .ok_or_else(|| "设备标识格式无效".into())
                .and_then(|buvid| {
                    Self::with_accounts(cx, |store| store.set_buvid(identity, Some(&buvid)))
                }),
        };
        self.notice = result.err();
        if self.notice.is_none() {
            self.device = None;
        }
        cx.notify();
    }

    fn random_device(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.device == Some(Identity::Guest) {
            self.request(
                "正在重置游客会话…",
                window,
                cx,
                |api| {
                    let id = api.authentication().random_buvid().map_err(|e| e.to_string())?;
                    api.accounts()?.set_buvid(Identity::Guest, Some(&id))
                },
                |this, result, _, cx| {
                    this.notice = result.err();
                    if this.notice.is_none() {
                        this.device = None;
                    }
                    cx.notify();
                },
            );
            return;
        }
        self.request(
            "正在生成设备标识…",
            window,
            cx,
            |api| api.authentication().random_buvid(),
            |this, result, window, cx| match result {
                Ok(buvid) => this.device_input.update(cx, |input, cx| {
                    input.set_value(buvid.as_str(), window, cx);
                }),
                Err(error) => this.notice = Some(error.to_string()),
            },
        );
    }

    fn account_row(
        &self,
        account: &Account,
        main: Identity,
        palette: Palette,
        cx: &Context<Self>,
    ) -> Div {
        let identity = Identity::Saved(account.mid);
        let summary = self.summary(identity);
        let url = summary.and_then(|summary| summary.avatar.as_ref());
        let busy = self.pending.is_some();
        let weak = cx.weak_entity();
        let more = Button::new("account-actions")
            .ghost()
            .icon(IconName::Ellipsis)
            .disabled(busy)
            .tooltip("账号操作")
            .accessibility_label("账号操作")
            .dropdown_menu_with_anchor(Anchor::TopCenter, {
                let account = account.clone();
                move |menu, _, _| {
                    let device = weak.clone();
                    let menu =
                        menu.item(PopupMenuItem::new("设备标识").on_click(move |_, window, cx| {
                            let _ = device.update(cx, |view, cx| view.edit_device(identity, window, cx));
                        }));
                    let menu = if main != identity {
                        let promote = weak.clone();
                        menu.item(PopupMenuItem::new("设为主账号").on_click(move |_, _, cx| {
                            let _ =
                                promote.update(cx, |view, cx| view.switch(Purpose::Main, identity, cx));
                        }))
                    } else {
                        menu
                    };
                    let check = weak.clone();
                    let to_check = account.clone();
                    let uid = account.mid;
                    [false, true].into_iter().fold(
                        menu.item(PopupMenuItem::new("刷新会话").on_click(move |_, window, cx| {
                            login::open(LoginIntent::Refresh(uid), window, cx);
                        }))
                        .item(PopupMenuItem::new("检查登录").on_click(move |_, window, cx| {
                            let _ = check.update(cx, |view, cx| {
                                view.check_or_logout(to_check.clone(), false, window, cx)
                            });
                        })),
                        |menu, logout| {
                            let weak = weak.clone();
                            let account = account.clone();
                            menu.item(
                                PopupMenuItem::new(if logout {
                                    "注销平台会话"
                                } else {
                                    "仅移除本机信息"
                                })
                                .on_click(move |_, window, cx| {
                                    let _ = weak.update(cx, |view, cx| {
                                        view.confirm_remove(account.clone(), logout, window, cx)
                                    });
                                }),
                            )
                        },
                    )
                }
            });
        row_inset()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .min_h(px(40.))
                    .child(avatar(url, px(36.), palette))
                    .child(account_identity(
                        &account.name,
                        account.mid,
                        summary,
                        identity == main,
                        palette,
                        cx,
                    ))
                    .child(div().flex_none().child(more)),
            )
            .children(self.row_notice.as_ref().filter(|(uid, _, _)| *uid == account.mid).map(
                |(_, text, error)| {
                    ui::badge(
                        palette,
                        text.clone(),
                        Some(if *error { palette.danger } else { palette.success }),
                        true,
                    )
                },
            ))
            .when(self.device == Some(identity), |row| {
                row.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(160.))
                                .child(Input::new(&self.device_input).disabled(busy)),
                        )
                        .child(
                            button(
                                "generate-buvid",
                                if identity == Identity::Guest {
                                    "重置游客会话"
                                } else {
                                    "随机生成"
                                },
                                false,
                                busy,
                            )
                            .on_click(cx.listener(|this, _, window, cx| this.random_device(window, cx))),
                        )
                        .child(button("save-buvid", "保存", true, busy).on_click(
                            cx.listener(move |this, _, _, cx| this.save_device(identity, cx)),
                        )),
                )
            })
    }

    fn purpose_picker(
        &self,
        purpose: Purpose,
        label: String,
        options: Vec<AccountOption>,
        current: Identity,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        SettingsChoice::new(
            ("purpose-identity", purpose as usize),
            purpose.label(),
            options,
            (current, label),
            move |view, identity, _, cx| view.switch(purpose, identity, cx),
            cx,
        )
        .dropdown(rems(180. / 14.))
        .disabled(self.pending.is_some())
    }
}

impl Render for AccountView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = self.palette;
        let root = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(SECTION_GAP)
            .children(self.pending.as_ref().map(|(label, _)| hint(*label, cx)))
            .children(self.notice.as_ref().map(|notice| hint(notice.clone(), cx)));
        match self.snapshot() {
            Ok(snapshot) => {
                let main = snapshot.selected(Purpose::Main);
                let accounts = &snapshot.accounts;
                let accent: Hsla = rgb(palette.accent).into();
                let add_account = Button::new("open-login")
                    .custom(
                        ButtonCustomVariant::new(cx)
                            .color(accent.alpha(0.65))
                            .foreground(accent)
                            .hover(accent.alpha(0.20))
                            .active(accent.alpha(0.27)),
                    )
                    .small()
                    .h(rems(26. / 14.))
                    .icon(IconName::Plus)
                    .accessibility_label("添加账号")
                    .child(div().text_size(rems(12. / 14.)).child("添加账号"))
                    .disabled(self.pending.is_some())
                    .on_click(|_, window, cx| open_add_account(window, cx));
                if accounts.is_empty() {
                    return root.child(section(
                        "账号管理",
                        Some(add_account.into_any_element()),
                        [row_inset().child(hint("添加账号后可分场景指定账号", cx))],
                        cx,
                    ));
                }
                let account_rows = accounts.iter().map(|account| {
                    div()
                        .id(("saved-account", account.mid.get()))
                        .child(self.account_row(account, main, palette, cx))
                        .into_any_element()
                });
                let entry = detail_entry(
                    "分场景指定账号",
                    hint(snapshot.scenario_summary(), cx).truncate(),
                    Entry::Disclosure(self.scenarios_open),
                )
                .on_click(cx.listener(|view, _, _, cx| {
                    view.scenarios_open = !view.scenarios_open;
                    cx.notify();
                }));
                let scenarios = div().child(entry).when(self.scenarios_open, |group| {
                    let options = accounts
                        .iter()
                        .map(|account| {
                            let identity = Identity::Saved(account.mid);
                            AccountOption {
                                identity,
                                name: account.name.clone().into(),
                                avatar_url: self
                                    .summary(identity)
                                    .and_then(|profile| profile.avatar.clone()),
                                palette,
                            }
                        })
                        .chain([AccountOption {
                            identity: Identity::Guest,
                            name: GUEST_MODE.into(),
                            avatar_url: None,
                            palette,
                        }])
                        .collect::<Vec<_>>();
                    let purposes = snapshot
                        .assignments()
                        .filter(|(purpose, _)| *purpose != Purpose::Main)
                        .map(|(purpose, current)| {
                            div()
                                .min_w_0()
                                .flex_1()
                                .min_w(rems(13.))
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(setting_label(
                                    purpose.label(),
                                    Some(purpose.description().into()),
                                    cx,
                                ))
                                .child(self.purpose_picker(
                                    purpose,
                                    snapshot.label(current),
                                    options.clone(),
                                    current,
                                    cx,
                                ))
                        });
                    group.child(
                        child_rows(cx).child(row_inset().flex().flex_wrap().gap_3().children(purposes)),
                    )
                });
                root.child(section(
                    "账号管理",
                    Some(add_account.into_any_element()),
                    account_rows.chain([scenarios.into_any_element()]),
                    cx,
                ))
            }
            Err(error) => {
                root.child(ui::status(palette, ui::Notice::Error, "无法读取账号", Some(error)))
            }
        }
    }
}

fn muted(palette: Palette, text: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(12.))
        .line_height(px(18.))
        .text_color(rgb(palette.muted))
        .child(text.into())
}

fn button(id: impl Into<ElementId>, text: &str, selected: bool, disabled: bool) -> Button {
    Button::new(id)
        .label(text.to_owned())
        .when(selected, Button::primary)
        .disabled(disabled)
}

#[cfg(test)]
mod tests {
    use app_core::space::account::CoinBalance;

    use ui_core::snapshot::fixtures::Snapshots;

    use super::*;

    #[test]
    fn history_hint_only_names_a_different_account() {
        let mut saved = SavedAccounts {
            accounts: vec![],
            assignments: [Identity::Saved(NonZeroU64::MIN); Purpose::ALL.len()],
        };
        assert_eq!(saved.history_sync_hint(), None);
        saved.assignments[Purpose::History.index()] = Identity::Saved(NonZeroU64::new(2).unwrap());
        assert_eq!(saved.history_sync_hint().as_deref(), Some("同步至 UID 2"));
        saved.assignments[Purpose::History.index()] = Identity::Guest;
        assert_eq!(saved.history_sync_hint().as_deref(), Some("游客模式下暂停同步"));
    }

    #[cfg(debug_assertions)]
    #[test]
    fn long_name_leaves_space_for_the_main_badge_and_details_below() {
        use gpui_kit::{TestAppContext, TestDispatcher, component::Root};

        struct IdentityRow;
        impl Render for IdentityRow {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                div()
                    .flex()
                    .w(px(250.))
                    .debug_selector(|| "row".into())
                    .child(account_identity(
                        &"长昵称".repeat(40),
                        NonZeroU64::new(3747581878340240).unwrap(),
                        Some(&summary()),
                        true,
                        Palette::DARK,
                        cx,
                    ))
            }
        }

        let mut app = TestAppContext::build(TestDispatcher::new(0), None);
        app.update(gpui_kit::init);
        let (_, cx) = app.add_window_view(|window, cx| {
            let row = cx.new(|_| IdentityRow);
            Root::new(row, window, cx)
        });
        cx.run_until_parked();
        let name = cx.debug_bounds("account-name").unwrap();
        let badge = cx.debug_bounds("main-account-badge").unwrap();
        let details = cx.debug_bounds("account-details").unwrap();
        assert!(name.right() < badge.origin.x);
        assert!(badge.right() <= cx.debug_bounds("row").unwrap().right());
        assert_eq!(name.origin.x, details.origin.x);
        assert!(name.bottom() <= details.origin.y && badge.bottom() <= details.origin.y);
        let uid = cx.debug_bounds("account-uid-3747581878340240").unwrap();
        assert!(uid.right() <= details.right());
        cx.simulate_click(uid.center(), gpui_kit::Modifiers::default());
        cx.run_until_parked();
        let copied = cx.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()));
        assert_eq!(copied.as_deref(), Some("3747581878340240"));
        assert_eq!(cx.debug_bounds("account-uid-3747581878340240").unwrap(), uid);
    }

    #[test]
    fn secondary_line_only_includes_active_membership() {
        let mut profile = summary();
        assert_eq!(account_status(None), "");
        for membership in [Membership::Expired, Membership::Inactive, Membership::Unknown] {
            profile.membership = membership;
            assert_eq!(account_status(Some(&profile)), "Lv.5");
            assert_eq!(membership_label(Some(&profile)), None);
        }
        profile.membership = Membership::Active { tier: MembershipTier::Annual, expires_at: None };
        assert_eq!(account_status(Some(&profile)), "Lv.5 · 大会员");
    }

    #[test]
    fn scenario_summary_only_names_overrides() {
        let mut saved = SavedAccounts {
            accounts: vec![],
            assignments: [Identity::Saved(NonZeroU64::MIN); Purpose::ALL.len()],
        };
        assert_eq!(saved.scenario_summary(), "全部跟随主账号");
        saved.assignments[Purpose::Playback.index()] = Identity::Guest;
        assert_eq!(saved.scenario_summary(), "取流使用游客模式");
        saved.assignments[Purpose::Playback.index()] = Identity::Saved(NonZeroU64::new(2).unwrap());
        assert_eq!(saved.scenario_summary(), "取流使用 UID 2");
        saved.assignments[Purpose::Recommendations.index()] = Identity::Guest;
        assert_eq!(saved.scenario_summary(), "2 个场景未跟随主账号");
        saved.assignments[Purpose::History.index()] = Identity::Guest;
        assert_eq!(saved.scenario_summary(), "3 个场景未跟随主账号");
    }

    fn summary() -> ProfileSummary {
        ProfileSummary {
            membership: Membership::Active {
                tier: MembershipTier::Annual,
                expires_at: chrono::DateTime::from_timestamp(1_900_000_000, 0),
            },
            avatar: Some("https://i0.hdslb.com/avatar.jpg".into()),
            level: Some(5),
            coin_balance: CoinBalance::new(4.5),
            bcoin_balance: None,
        }
    }

    #[test]
    fn cached_summary_hydrates_before_request_and_silent_refresh_preserves_it() {
        let uid = NonZeroU64::MIN;
        let snapshot = snapshots::account_profile(uid);
        for (store, fetch) in [(Snapshots::default(), false), (Snapshots::stale(), true)] {
            snapshot.write(&store, &summary());
            let mut profile = AccountProfile::default();
            assert_eq!(
                profile
                    .summary
                    .begin(LoadMode::Open, || snapshot.read(&store), |summary| summary),
                (true, fetch)
            );
            assert_eq!(profile.summary.ready(), Some(&summary()));
            assert_eq!(
                profile
                    .summary
                    .begin(LoadMode::Refresh, || snapshot.read(&store), |summary| summary),
                (false, true)
            );
            assert!(!profile.summary.track(Task::ready(())));
            assert!(!profile.summary.finish(Ok(summary())));
            assert!(!profile.summary.finish(Err(RequestError::Retryable("offline".into()))));
            assert_eq!(profile.summary.ready(), Some(&summary()));
            assert!(
                snapshots::account_profile(NonZeroU64::new(2).unwrap())
                    .read(&store)
                    .into_value()
                    .is_none()
            );
        }
    }
}
