use std::{fs, io, path::Path};

#[cfg(any(target_os = "linux", windows))]
fn formats() -> impl Iterator<Item = (&'static str, &'static str)> {
    include_str!("video.types")
        .lines()
        .filter_map(|line| line.split_once(' '))
}

pub fn validate_path(path: &Path) -> io::Result<()> {
    validate_path_syntax(path)?;
    if !fs::metadata(path)?.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "请选择一个本地视频文件"));
    }
    Ok(())
}

pub(super) fn validate_path_syntax(path: &Path) -> io::Result<()> {
    if !path.is_absolute()
        || !path
            .to_str()
            .is_some_and(|s| s.len() <= MAX_PATH_BYTES && !s.contains('\0'))
    {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "播放器无法识别此本地路径"));
    }
    Ok(())
}

pub(super) const MAX_PATH_BYTES: usize = 128 * 1024;

#[cfg(any(target_os = "linux", windows))]
pub use association::{enabled, set_enabled};

#[cfg(target_os = "linux")]
pub(super) use association::remove_appimage_entry;

#[cfg(target_os = "linux")]
mod association {
    use super::{formats, fs, io};
    use crate::desktop::{MIME_ASSOCIATIONS, desktop_entry_path, links::OPEN_FILE, write_desktop_entry};
    use gio_unix::{DesktopAppInfo, prelude::AppInfoExt};

    const DESKTOP_ID: &str = "giligili-local-video.desktop";

    fn mime_types() -> String {
        formats().flat_map(|(mime, _)| [mime, ";"]).collect()
    }

    pub fn enabled() -> io::Result<bool> {
        desktop_entry_path(DESKTOP_ID)?.try_exists()
    }

    pub fn set_enabled(enable: bool) -> io::Result<()> {
        let _write = MIME_ASSOCIATIONS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let registered = enabled()?;
        if !enable {
            return if registered { unregister() } else { Ok(()) };
        }
        let path = write_desktop_entry(DESKTOP_ID, &format!("{OPEN_FILE} %f"), &mime_types())?;
        let result = DesktopAppInfo::from_filename(&path)
            .ok_or_else(|| io::Error::other("系统无法读取 GiliGili 的视频桌面入口"))
            .and_then(|app| {
                formats().try_for_each(|(mime, _)| app.add_supports_type(mime).map_err(io::Error::other))
            });
        if result.is_err() && !registered {
            let _ = unregister();
        }
        result
    }

    pub(in crate::desktop) fn remove_appimage_entry(images: &[&std::path::Path]) -> io::Result<()> {
        crate::desktop::entry::remove_appimage_entry(
            DESKTOP_ID,
            &format!("{OPEN_FILE} %f"),
            &mime_types(),
            images,
        )
    }

    fn unregister() -> io::Result<()> {
        let path = desktop_entry_path(DESKTOP_ID)?;
        let associations = DesktopAppInfo::from_filename(&path).map_or(Ok(()), |app| {
            formats().try_for_each(|(mime, _)| app.remove_supports_type(mime).map_err(io::Error::other))
        });
        let removed = match fs::remove_file(path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result,
        };
        associations.and(removed)
    }
}

#[cfg(windows)]
mod association {
    use super::{formats, io};
    use crate::desktop::links::OPEN_FILE;
    use std::{env, ffi::OsString, ptr};
    use windows_sys::Win32::UI::Shell::{SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SHChangeNotify};
    use winreg::{
        RegKey,
        enums::{DELETE, HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE},
    };

    const CLASSES: &str = r"Software\Classes";
    const PROG_ID: &str = "GiliGili.Video";

    pub fn enabled() -> io::Result<bool> {
        crate::package::require_unpacked()?;
        let user = RegKey::predef(HKEY_CURRENT_USER);
        present(user.open_subkey(format!(r"{CLASSES}\{PROG_ID}"))).map(|key| key.is_some())
    }

    pub fn set_enabled(enable: bool) -> io::Result<()> {
        crate::package::require_unpacked()?;
        let user = RegKey::predef(HKEY_CURRENT_USER);
        let result = if enable {
            let registered = enabled()?;
            let (classes, _) = user.create_subkey(CLASSES)?;
            let result = register(&classes);
            if result.is_err() && !registered {
                let _ = unregister(&classes);
            }
            result
        } else if let Some(classes) =
            present(user.open_subkey_with_flags(CLASSES, DELETE | KEY_READ | KEY_SET_VALUE))?
        {
            unregister(&classes)
        } else {
            Ok(())
        };
        unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED as i32, SHCNF_IDLIST, ptr::null(), ptr::null()) };
        result
    }

    fn register(classes: &RegKey) -> io::Result<()> {
        let mut command = OsString::from("\"");
        command.push(env::current_exe()?);
        command.push(format!("\" {OPEN_FILE} \"%1\""));
        let (handler, _) = classes.create_subkey(PROG_ID)?;
        handler.set_value("", &crate::APP_NAME)?;
        handler.set_value("FriendlyTypeName", &"GiliGili 视频")?;
        let (open, _) = handler.create_subkey(r"shell\open\command")?;
        open.set_value("", &command)?;
        for (_, extensions) in formats() {
            for extension in extensions.split_ascii_whitespace() {
                let (candidates, _) = classes.create_subkey(open_with_key(extension))?;
                candidates.set_value(PROG_ID, &"")?;
            }
        }
        Ok(())
    }

    fn unregister(classes: &RegKey) -> io::Result<()> {
        for (_, extensions) in formats() {
            for extension in extensions.split_ascii_whitespace() {
                if let Some(candidates) =
                    present(classes.open_subkey_with_flags(open_with_key(extension), KEY_SET_VALUE))?
                {
                    present(candidates.delete_value(PROG_ID))?;
                }
            }
        }
        present(classes.delete_subkey_all(PROG_ID))?;
        Ok(())
    }

    fn open_with_key(extension: &str) -> String {
        format!(r".{extension}\OpenWithProgids")
    }

    fn present<T>(result: io::Result<T>) -> io::Result<Option<T>> {
        match result {
            Ok(value) => Ok(Some(value)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }
}
