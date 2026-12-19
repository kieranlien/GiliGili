use std::{
    fs,
    io::{self, Cursor, Read, Write},
    path::{Path, PathBuf},
    process::{ChildStdin, ChildStdout, Command, Stdio},
    sync::{
        Arc, Weak,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};
use super::{STARTUP_TIMEOUT, WORKER_TIMEOUT};
use base64::{Engine, engine::general_purpose::STANDARD};
use media_core::playback::interpolation::{ComponentAction, Components, Quality, State};
use ring::signature::{UnparsedPublicKey, ED25519};
use tempfile::TempDir;
use zip::ZipArchive;

const KEY: Option<&str> = if cfg!(target_arch = "x86_64") {
    option_env!("GILIGILI_RIFE_PUBLIC_KEY")
} else {
    None
};
const LIMIT: u64 = 64 * 1024 * 1024;
const PACKAGE: &str = if cfg!(windows) {
    "rife-windows-x64.ggf"
} else if cfg!(target_arch = "aarch64") {
    "rife-linux-arm64.ggf"
} else {
    "rife-linux-x64.ggf"
};
const PROGRAM: &str = if cfg!(windows) {
    "gili-rife.exe"
} else {
    "gili-rife"
};
pub(super) static REVISION: AtomicUsize = AtomicUsize::new(0);

fn directory() -> Result<PathBuf, String> {
    Ok(dirs::data_local_dir()
        .ok_or("找不到组件目录")?
        .join("giligili/interpolation"))
}

fn read(source: impl Read, key: &str) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    source
        .take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "读取插帧组件失败")?;
    if bytes.len() as u64 > LIMIT || bytes.len() <= 64 {
        return Err("组件大小无效".into());
    }
    let public = STANDARD.decode(key).map_err(|_| "无效的组件公钥")?;
    let (payload, signature) = bytes.split_at(bytes.len() - 64);
    UnparsedPublicKey::new(&ED25519, public)
        .verify(payload, signature)
        .map_err(|_| "组件签名或内容校验失败")?;
    bytes.truncate(bytes.len() - 64);
    Ok(bytes)
}

fn installed() -> Result<Vec<u8>, State> {
    let path = directory().map_err(|_| State::Missing)?.join(PACKAGE);
    #[cfg(test)]
    let path = std::env::var_os("GILIGILI_RIFE_PACKAGE")
        .map(PathBuf::from)
        .unwrap_or(path);
    let file = fs::File::open(path).map_err(|_| State::Missing)?;
    read(file, KEY.ok_or(State::Unsupported)?).map_err(|_| State::Missing)
}

fn lsfg_settings() -> Option<PathBuf> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    [
        PathBuf::from("/usr/bin/lsfg-vk-ui"),
        PathBuf::from("/usr/local/bin/lsfg-vk-ui"),
    ]
    .into_iter()
    .chain(dirs::home_dir().map(|home| home.join(".local/bin/lsfg-vk-ui")))
    .find(|path| path.is_file())
}

fn steam_installation() -> bool {
    let mut roots = Vec::new();
    if let Some(home) = dirs::home_dir() {
        for name in [
            ".local/share/Steam",
            ".steam/steam",
            ".var/app/com.valvesoftware.Steam/.local/share/Steam",
        ] {
            roots.push(home.join(name));
        }
    }
    if let Some(root) = std::env::var_os("ProgramFiles(x86)") {
        roots.push(PathBuf::from(root).join("Steam"));
    }
    let libraries = roots
        .iter()
        .filter_map(|root| fs::read_to_string(root.join("steamapps/libraryfolders.vdf")).ok())
        .flat_map(|text| {
            text.lines()
                .filter_map(|line| {
                    let mut parts = line.split('"');
                    (parts.nth(1)? == "path")
                        .then_some(PathBuf::from(parts.nth(1)?.replace("\\\\", "\\")))
                })
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    roots.into_iter().chain(libraries).any(|root| {
        root.is_absolute() && root.join("steamapps/common/Lossless Scaling/Lossless.dll").is_file()
    })
}

pub(in crate::playback) fn components(
    action: ComponentAction,
    download: Option<&crate::playback::ComponentDownload>,
) -> Result<Components, String> {
    let root = directory()?;
    let path = root.join(PACKAGE);
    let cache = root.join("sessions");
    match action {
        ComponentAction::Inspect => {}
        ComponentAction::ConfigureLosslessScaling => {
            let executable = lsfg_settings().ok_or("未找到 lsfg-vk 设置工具")?;
            let mut child = Command::new(executable).spawn().map_err(|_| "无法打开 lsfg-vk 设置")?;
            thread::spawn(move || {
                let _ = child.wait();
            });
        }
        ComponentAction::Install => {
            let key = KEY.ok_or("此构建未配置签名组件")?;
            let response = download.ok_or("组件下载不可用。")?(PACKAGE)?;
            install(&root, response, key)?;
        }
        ComponentAction::Uninstall => {
            uninstall(&root)?;
        }
        ComponentAction::ClearCache => {
            if cache.is_dir() {
                for entry in fs::read_dir(cache).map_err(|_| "无法读取组件缓存")?.flatten() {
                    if entry.file_name().to_string_lossy().starts_with("rife-")
                        && entry.file_type().is_ok_and(|kind| kind.is_dir())
                        && let Ok(file) = fs::File::options()
                            .read(true)
                            .write(true)
                            .open(entry.path().join("lock"))
                        && file.try_lock().is_ok()
                    {
                        fs::remove_dir_all(entry.path()).map_err(|_| "无法清理组件缓存")?;
                    }
                }
            }
        }
    }
    Ok(Components {
        native: false,
        downloadable: KEY.is_some(),
        installed: installed().is_ok(),
        package_present: path.is_file(),
        lossless_scaling: steam_installation(),
        lsfg_settings: lsfg_settings().is_some(),
    })
}

fn install(root: &Path, response: impl Read, key: &str) -> Result<(), String> {
    fs::create_dir_all(root).map_err(|_| "无法创建组件目录")?;
    let mut file = tempfile::NamedTempFile::new_in(root).map_err(|_| "无法创建临时文件")?;
    io::copy(&mut response.take(LIMIT + 1), file.as_file_mut())
        .and_then(|_| file.as_file_mut().sync_all())
        .map_err(|_| "写入组件失败")?;
    read(file.reopen().map_err(|_| "无法读取组件")?, key)?;
    file.persist(root.join(PACKAGE)).map_err(|_| "无法安装插帧组件")?;
    REVISION.fetch_add(1, Ordering::Release);
    Ok(())
}

fn uninstall(root: &Path) -> Result<(), String> {
    if let Err(error) = fs::remove_file(root.join(PACKAGE))
        && error.kind() != io::ErrorKind::NotFound
    {
        return Err("无法卸载插帧组件".into());
    }
    REVISION.fetch_add(1, Ordering::Release);
    Ok(())
}

fn prepare_worker(bytes: &[u8], directory: &Path) -> io::Result<Command> {
    let mut zip = ZipArchive::new(Cursor::new(bytes))?;
    for name in ["worker", "flownet.param", "flownet.bin"] {
        let file = zip.by_name(name)?;
        let size = file.size();
        if size == 0 || size > LIMIT {
            return Err(io::Error::other("无效的插帧组件"));
        }
        let output = directory.join(if name == "worker" { PROGRAM } else { name });
        let mut writer = fs::File::create_new(output)?;
        if io::copy(&mut file.take(size + 1), &mut writer)? != size {
            return Err(io::Error::other("组件不完整"));
        }
        #[cfg(unix)]
        if name == "worker" {
            use std::os::unix::fs::PermissionsExt;
            writer.set_permissions(fs::Permissions::from_mode(0o700))?;
        }
    }
    let mut command = Command::new(directory.join(PROGRAM));
    command.current_dir(directory);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let loader = std::env::current_exe()?.with_file_name("vulkan-1.dll");
        if loader.is_file() {
            fs::copy(loader, directory.join("vulkan-1.dll"))?;
        }
        command.creation_flags(0x08000000);
    }
    Ok(command)
}

fn startup_error(error: io::Error) -> State {
    eprintln!("RIFE 初始化失败（{error}）");
    State::Failed
}

fn check_startup(mut output: impl Read) -> Result<(), State> {
    let mut message = [0; 5];
    output.read_exact(&mut message).map_err(startup_error)?;
    match &message {
        b"GGFI\x01" => Ok(()),
        b"GGFE\x02" => Err(State::VulkanUnavailable),
        [b'G', b'G', b'F', b'E', code] => {
            eprintln!("RIFE 初始化失败（组件错误码 {code}）");
            Err(State::Failed)
        }
        _ => Err(startup_error(io::Error::other("不兼容的插帧组件"))),
    }
}

pub(super) struct Process {
    previous: Weak<image::RgbaImage>,
    input: ChildStdin,
    output: ChildStdout,
    watchdog: mpsc::Sender<Option<Duration>>,
    timeout: Duration,
    pub(super) quality: Quality,
}

impl Process {
    pub(super) fn start(quality: Quality) -> Result<Self, State> {
        let bytes = installed()?;
        let cache = directory().map_err(|_| State::Failed)?.join("sessions");
        fs::create_dir_all(&cache).map_err(startup_error)?;
        let temp = tempfile::Builder::new()
            .prefix("rife-")
            .tempdir_in(cache)
            .map_err(startup_error)?;
        Self::open(&bytes, temp, quality)
    }

    fn open(bytes: &[u8], temp: TempDir, quality: Quality) -> Result<Self, State> {
        let mut process = Self::spawn(bytes, temp, quality).map_err(startup_error)?;
        check_startup(&mut process.output)?;
        let scale = match quality {
            Quality::Performance => 4,
            Quality::Balanced => 2,
            _ => 1,
        };
        process.input.write_all(&[scale]).map_err(startup_error)?;
        process.watchdog.send(None).map_err(|_| State::Failed)?;
        Ok(process)
    }

    fn spawn(bytes: &[u8], temp: TempDir, quality: Quality) -> io::Result<Self> {
        let lock = fs::File::create_new(temp.path().join("lock"))?;
        lock.lock()?;
        let mut child = prepare_worker(bytes, temp.path())?
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let input = child.stdin.take().ok_or_else(|| io::Error::other("stdin"))?;
        let output = child.stdout.take().ok_or_else(|| io::Error::other("stdout"))?;
        let (watchdog, events) = mpsc::channel();
        thread::Builder::new().name("rife-watchdog".into()).spawn(move || {
            let mut timeout = Some(STARTUP_TIMEOUT);
            while let Some(event) = if let Some(wait) = timeout {
                events.recv_timeout(wait).ok()
            } else {
                events.recv().ok()
            } {
                timeout = event;
            }
            let _ = child.kill();
            let _ = child.wait();
            drop(lock);
            drop(temp);
        })?;
        Ok(Self {
            previous: Weak::new(),
            input,
            output,
            watchdog,
            timeout: STARTUP_TIMEOUT,
            quality,
        })
    }

    pub(super) fn run(
        &mut self,
        a: &Arc<image::RgbaImage>,
        b: &Arc<image::RgbaImage>,
    ) -> io::Result<image::RgbaImage> {
        let (w, h) = b.dimensions();
        if a.dimensions() != (w, h) || w.min(h) == 0 || w.max(h) > 1920 || w.min(h) > 1080 {
            return Err(io::Error::other("无效的插帧尺寸"));
        }
        self.watchdog.send(Some(self.timeout)).map_err(io::Error::other)?;
        self.input.write_all(&w.to_le_bytes())?;
        self.input.write_all(&h.to_le_bytes())?;
        let reuse = self.previous.ptr_eq(&Arc::downgrade(a));
        self.input.write_all(&u32::from(reuse).to_le_bytes())?;
        if !reuse {
            self.input.write_all(a.as_raw())?;
        }
        self.previous = Arc::downgrade(b);
        self.input.write_all(b.as_raw())?;
        let mut pixels = image::RgbaImage::new(w, h);
        self.output.read_exact(pixels.as_mut())?;
        self.timeout = WORKER_TIMEOUT;
        self.watchdog.send(None).map_err(io::Error::other)?;
        Ok(pixels)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires signed RIFE package, Vulkan loader and VK_LOADER_DRIVERS_DISABLE=*"]
    fn worker_rejects_startup_without_a_vulkan_driver() {
        assert_eq!(Process::start(Quality::Performance).err(), Some(State::VulkanUnavailable));
    }

    #[test]
    #[ignore = "requires signed RIFE package and Vulkan"]
    fn signed_worker_generates_original_size_at_all_flow_scales() {
        assert!(components(ComponentAction::Inspect, None).unwrap().installed);
        let package = std::env::var("GILIGILI_RIFE_PACKAGE").unwrap();
        let key = KEY.unwrap();
        let root = tempfile::tempdir().unwrap();
        let mut download = fs::read(package).unwrap();
        install(root.path(), download.as_slice(), key).unwrap();
        download[20] ^= 1;
        assert!(install(root.path(), download.as_slice(), key).is_err());
        let file = root.path().join(PACKAGE);
        let bytes = read(fs::File::open(&file).unwrap(), key).unwrap();
        uninstall(root.path()).unwrap();
        assert!(!file.exists());
        for quality in [Quality::Performance, Quality::Balanced, Quality::High] {
            let mut worker = Process::open(&bytes, tempfile::tempdir().unwrap(), quality).unwrap();
            let input =
                |v| Arc::new(image::RgbaImage::from_pixel(640, 360, image::Rgba([v, v, v, 255])));
            let current = input(80);
            let result = worker.run(&input(64), &current).unwrap();
            assert_eq!(result.dimensions(), (640, 360));
            assert!((65..80).contains(&result.get_pixel(320, 180)[0]));
            let next = worker.run(&current, &input(96)).unwrap();
            assert!((81..96).contains(&next.get_pixel(320, 180)[0]));
            let edge = Arc::new(image::RgbaImage::from_pixel(319, 179, image::Rgba([10, 75, 180, 255])));
            let result = worker.run(&edge, &edge).unwrap();
            assert_eq!(result.dimensions(), (319, 179));
            assert_eq!(result.get_pixel(318, 178), edge.get_pixel(318, 178));
        }
    }
}
