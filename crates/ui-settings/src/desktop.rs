use gpui_kit::App;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use gpui_kit::Window;

#[cfg(any(target_os = "linux", windows))]
pub(crate) enum VideoAssociation {
    Loading,
    Ready(bool, Option<String>),
    Changing(bool),
    Unavailable(String),
}

#[cfg(any(target_os = "linux", windows))]
impl gpui_kit::Global for VideoAssociation {}

#[cfg(any(target_os = "linux", windows))]
impl VideoAssociation {
    pub(crate) fn ensure_loaded(cx: &mut App) {
        if cx.try_global::<Self>().is_none() {
            Self::load(cx);
        }
    }

    fn load(cx: &mut App) {
        cx.set_global(Self::Loading);
        Self::refresh(None, cx);
    }

    pub(crate) fn toggle(cx: &mut App) {
        match cx.global::<Self>() {
            Self::Ready(enabled, _) => {
                let enabled = *enabled;
                *cx.global_mut::<Self>() = Self::Changing(enabled);
                Self::refresh(Some(!enabled), cx);
            }
            Self::Unavailable(_) => Self::load(cx),
            Self::Loading | Self::Changing(_) => {}
        }
    }

    fn refresh(set: Option<bool>, cx: &mut App) {
        use platform::desktop::video;

        cx.spawn(async move |cx| {
            let status = cx
                .background_executor()
                .spawn(async move {
                    let updated = set.and_then(|enable| video::set_enabled(enable).err());
                    match video::enabled() {
                        Ok(enabled) => Self::Ready(
                            enabled,
                            updated.map(|error| format!("无法更新系统打开方式：{error}")),
                        ),
                        Err(error) => Self::Unavailable(format!("无法读取系统打开方式：{error}")),
                    }
                })
                .await;
            cx.update(|cx| *cx.global_mut::<Self>() = status);
        })
        .detach();
    }
}

pub(crate) fn can_register_associations() -> bool {
    #[cfg(windows)]
    return matches!(platform::package::is_packaged(), Ok(false));
    #[cfg(not(windows))]
    platform::flatpak_id().is_none()
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn register_link_protocol(window: &Window, cx: &App) {
    use gpui_kit::component::WindowExt;

    #[cfg(target_os = "macos")]
    let registration = cx.register_url_scheme(platform::desktop::links::SCHEME);
    window
        .spawn(cx, async |cx| {
            #[cfg(target_os = "linux")]
            let result = cx
                .background_executor()
                .spawn(async { platform::desktop::links::register_protocol() })
                .await
                .map_err(|error| error.to_string());
            #[cfg(target_os = "macos")]
            let result = registration.await.map_err(|error| error.to_string());
            let message = match result {
                Ok(()) => "GiliGili 已设为 B 站深度链接的默认应用。".to_owned(),
                Err(error) => format!("无法注册 B 站深度链接：{error}"),
            };
            let _ = cx.update(|window, cx| window.push_notification(message, cx));
        })
        .detach();
}
