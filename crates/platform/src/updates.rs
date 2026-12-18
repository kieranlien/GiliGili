#[cfg(unix)]
use std::env;
use std::path::{Path, PathBuf};

use app_core::updates::PackageKind;
use tempfile::{Builder, NamedTempFile};

pub struct UpdateTarget(PathBuf);

pub enum Handoff {
    #[cfg(target_os = "macos")]
    Restart(PathBuf),
    #[cfg(any(target_os = "linux", windows))]
    Quit,
}

impl UpdateTarget {
    pub fn detect() -> Option<Self> {
        installed_path().map(Self)
    }

    pub fn package_kind(&self) -> PackageKind {
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        return PackageKind::DmgArm64;
        #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
        return PackageKind::DmgX64;
        #[cfg(target_os = "linux")]
        return if cfg!(target_arch = "aarch64") {
            PackageKind::AppImageArm64
        } else {
            PackageKind::AppImageX64
        };
        #[cfg(windows)]
        return if cfg!(target_arch = "aarch64") {
            PackageKind::WindowsArm64
        } else {
            PackageKind::WindowsX64
        };
    }

    pub fn stage(&self) -> Result<NamedTempFile, String> {
        let mut builder = Builder::new();
        builder.prefix(".giligili-update-");
        #[cfg(target_os = "macos")]
        builder.suffix(".dmg");
        #[cfg(windows)]
        builder.suffix(".exe");

        #[cfg(windows)]
        let dir = update_dir()?;
        #[cfg(unix)]
        let dir = self.0.parent().ok_or("找不到应用安装目录。")?;

        builder
            .tempfile_in(dir)
            .map_err(|error| format!("无法准备更新目录。{error}"))
    }

    pub fn install(self, package: NamedTempFile) -> Result<Handoff, String> {
        package
            .as_file()
            .sync_all()
            .map_err(|error| format!("无法保存安装包。{error}"))?;
        install(&self.0, package)
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn installed_path() -> Option<PathBuf> {
    let path = PathBuf::from(env::var_os("APPIMAGE")?);
    path.is_absolute().then_some(())?;
    let path = path.canonicalize().ok()?;
    path.is_file().then_some(path)
}

#[cfg(target_os = "linux")]
fn install(target: &Path, package: NamedTempFile) -> Result<Handoff, String> {
    use std::{fs, os::unix::process::CommandExt as _, process::Command};

    let parent = target.parent().ok_or("找不到 AppImage 所在目录。")?;
    let permissions = fs::metadata(target)
        .map_err(|error| format!("无法读取 AppImage 权限。{error}"))?
        .permissions();
    package
        .as_file()
        .set_permissions(permissions)
        .map_err(|error| format!("无法设置新 AppImage 权限。{error}"))?;
    package
        .persist(target)
        .map_err(|error| format!("无法替换 AppImage。{}", error.error))?;

    let mut restart = Command::new("/bin/sh");
    restart
        .arg("-c")
        .arg("while kill -0 \"$1\" 2>/dev/null; do sleep 0.1; done; exec \"$2\"")
        .arg("giligili-restart")
        .arg(std::process::id().to_string())
        .arg(target)
        .current_dir(parent)
        .env_remove("APPIMAGE")
        .env_remove("APPDIR")
        .env_remove("ARGV0")
        .env_remove("OWD")
        .process_group(0);
    if let (Some(appdir), Some(library_path)) =
        (env::var_os("APPDIR").map(PathBuf::from), env::var_os("LD_LIBRARY_PATH"))
    {
        let paths = env::split_paths(&library_path).filter(|path| !path.starts_with(&appdir));
        let libraries = env::join_paths(paths).map_err(|error| error.to_string())?;
        if libraries.is_empty() {
            restart.env_remove("LD_LIBRARY_PATH");
        } else {
            restart.env("LD_LIBRARY_PATH", libraries);
        }
    }
    restart
        .spawn()
        .map_err(|error| format!("更新已安装，请手动重启。{error}"))?;
    Ok(Handoff::Quit)
}

#[cfg(target_os = "macos")]
pub(crate) fn installed_path() -> Option<PathBuf> {
    let exe = env::current_exe().ok()?;
    let bundle = exe.parent()?.parent()?.parent()?;
    (bundle.extension().is_some_and(|extension| extension == "app")
        && bundle.join("Contents/MacOS/giligili") == exe)
        .then(|| bundle.to_owned())
}

#[cfg(target_os = "macos")]
fn install(target: &Path, package: NamedTempFile) -> Result<Handoff, String> {
    use std::{ffi::OsStr, process::Command};

    use rustix::fs::{CWD, RenameFlags, renameat_with};

    fn run(command: &mut Command) -> Result<(), String> {
        let name = command.get_program().to_string_lossy().into_owned();
        let status = command.status().map_err(|error| format!("{name} 无法运行。{error}"))?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("{name} 执行失败（{status}）。"))
        }
    }

    let mount = tempfile::tempdir().map_err(|error| format!("无法准备磁盘映像挂载点。{error}"))?;
    let staging = tempfile::tempdir_in(target.parent().ok_or("找不到应用安装目录。")?)
        .map_err(|error| format!("无法准备应用安装目录。{error}"))?;
    let app = staging.path().join("GiliGili.app");
    run(Command::new("/usr/bin/hdiutil").args([
        OsStr::new("attach"),
        OsStr::new("-readonly"),
        OsStr::new("-nobrowse"),
        OsStr::new("-noautoopen"),
        OsStr::new("-mountpoint"),
        mount.path().as_os_str(),
        package.path().as_os_str(),
    ]))?;
    let copy = run(Command::new("/usr/bin/ditto")
        .arg(mount.path().join("GiliGili.app"))
        .arg(&app));
    let detach = run(Command::new("/usr/bin/hdiutil").arg("detach").arg(mount.path()));
    copy?;
    detach?;
    run(Command::new("/usr/bin/codesign")
        .args(["--verify", "--deep", "--strict"])
        .arg(&app))?;
    renameat_with(CWD, &app, CWD, target, RenameFlags::EXCHANGE)
        .map_err(|error| format!("无法替换应用。{error}"))?;
    Ok(Handoff::Restart(target.to_owned()))
}

#[cfg(windows)]
fn installed_path() -> Option<PathBuf> {
    crate::package::require_unpacked().ok()?;
    crate::package::registered_exe().map(|(_, path)| path)
}

pub fn update_dir() -> Result<PathBuf, String> {
    let dir = dirs::cache_dir()
        .ok_or("找不到更新目录。")?
        .join(crate::APP_ID)
        .join("updates");
    std::fs::create_dir_all(&dir).map_err(|error| format!("无法创建更新目录。{error}"))?;
    Ok(dir)
}

#[cfg(windows)]
fn install(target: &Path, package: NamedTempFile) -> Result<Handoff, String> {
    use std::{ffi::OsString, process::Command};

    let installer = update_dir()?.join("giligili-update.exe");
    package
        .persist(&installer)
        .map_err(|error| format!("无法保存安装包。{}", error.error))?;
    let mut destination = OsString::from("/DIR=");
    destination.push(target.as_os_str());
    Command::new(installer)
        .arg(format!("/UPDATEPID={}", std::process::id()))
        .args(["/VERYSILENT", "/NORESTART", "/SP-"])
        .arg(destination)
        .spawn()
        .map_err(|error| format!("无法启动安装程序。{error}"))?;
    Ok(Handoff::Quit)
}
