use std::{io, path::PathBuf};

#[cfg(target_os = "macos")]
pub(super) const CORE_VIDEO: &std::ffi::CStr = c"mpv_giligili_render_corevideo_v2";

pub(super) fn load_library() -> io::Result<()> {
    if libmpv2_sys::library().is_some() {
        return Ok(());
    }
    #[cfg(target_os = "macos")]
    let result = load_macos_library();
    #[cfg(not(target_os = "macos"))]
    let result = load(library_path()?);
    result
}

fn load(path: PathBuf) -> io::Result<()> {
    unsafe { libmpv2_sys::load(&path) }.map_err(|error| {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let hint = if path.is_absolute() {
            "请重新安装完整的应用包。"
        } else {
            "请安装或更新系统的 mpv 软件包。"
        };
        io::Error::new(error.kind(), format!("{name} 或其依赖不可用。{hint}（{error}）"))
    })
}

#[cfg(windows)]
fn library_path() -> io::Result<PathBuf> {
    Ok(std::env::current_exe()?.with_file_name("libmpv-2.dll"))
}

#[cfg(target_os = "linux")]
fn library_path() -> io::Result<PathBuf> {
    if let Some(app) = std::env::var_os("APPDIR").map(PathBuf::from)
        && app.is_absolute()
        && std::env::current_exe()?.parent() == Some(app.join("usr/bin").as_path())
    {
        return Ok(app.join("usr/lib/libmpv.so.2"));
    }
    Ok(PathBuf::from("libmpv.so.2"))
}

#[cfg(target_os = "macos")]
fn load_macos_library() -> io::Result<()> {
    const LIBRARY: &str = "libmpv.2.dylib";
    let exe = std::env::current_exe()?;
    let directory = exe.parent().ok_or_else(|| io::Error::other("无法定位应用目录"))?;
    if directory.ends_with("Contents/MacOS") {
        return load(directory.join("../Frameworks").join(LIBRARY));
    }

    if std::env::var_os("GILIGILI_TEST_STOCK_LIBMPV").is_none() {
        let configured = std::env::var_os("GILIGILI_PATCHED_LIBMPV")
            .filter(|path| !path.is_empty())
            .map(PathBuf::from);
        let local = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(2)
            .map(|root| root.join("target"))
            .filter(|target| directory.starts_with(target))
            .map(|target| target.join("mpv/build").join(LIBRARY))
            .filter(|path| path.is_file());
        let built = option_env!("GILIGILI_BUILT_LIBMPV").map(PathBuf::from);
        let built = built.filter(|path| Some(path) != configured.as_ref());
        for path in configured.iter().chain(built.iter()).chain(local.iter()) {
            let result = unsafe {
                libmpv2_sys::load_checked(path, |library| {
                    library
                        .get::<*const ()>(CORE_VIDEO.to_bytes_with_nul())
                        .map(drop)
                        .map_err(|_| io::Error::other("缺少 CoreVideo 输出扩展"))
                })
            };
            match result {
                Ok(()) => return Ok(()),
                #[cfg(feature = "playback-test")]
                Err(error) if configured.is_some() => {
                    eprintln!("播放测试无法加载指定的定制版 libmpv（{error}）");
                    return Err(error);
                }
                Err(error) => eprintln!("开发版 libmpv 加载失败（{error}），尝试备用库"),
            }
        }
    }

    let homebrew = if cfg!(target_arch = "aarch64") {
        "/opt/homebrew/opt/mpv/lib"
    } else {
        "/usr/local/opt/mpv/lib"
    };
    let path = PathBuf::from(homebrew).join(LIBRARY);
    unsafe { libmpv2_sys::load(&path) }.map_err(|error| {
        io::Error::new(error.kind(), format!("请安装或更新 Homebrew 的 mpv 软件包（{error}）"))
    })
}
