use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};

use crate::process::{execute, read};

pub const PATCH: &str =
    concat!(env!("CARGO_MANIFEST_DIR"), "/../../scripts/macos/libmpv-videotoolbox.patch");
pub const LINUX_SOURCES: [&str; 3] = [
    concat!(env!("CARGO_MANIFEST_DIR"), "/../../scripts/linux/libmpv-vulkan.c"),
    concat!(env!("CARGO_MANIFEST_DIR"), "/../../scripts/linux/libmpv-pipewire.patch"),
    concat!(env!("CARGO_MANIFEST_DIR"), "/../../scripts/linux/libmpv-vulkan.patch"),
];
pub const LIBRARY: &str = if cfg!(windows) {
    "libmpv-2.dll"
} else if cfg!(target_os = "linux") {
    "libmpv.so.2"
} else {
    "libmpv.2.dylib"
};
pub const BUILD: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../scripts/build-libmpv");

pub fn verify_mpv(path: &Path) -> Result<()> {
    if cfg!(target_os = "linux") {
        let deps = read(Command::new("readelf").arg("-d").arg(path))?;
        ensure!(
            !deps.contains("[libpipewire")
                && deps.contains("[libasound.so.2]")
                && !deps.contains("[libpulse")
                && deps.contains("[libvulkan.so.1]")
                && !deps.contains("[libGL")
                && !deps.contains("[libEGL"),
            "Expected Vulkan and ALSA without mandatory PipeWire, OpenGL or PulseAudio"
        );
        let bytes = fs::read(path)?;
        for marker in ["giligili-vulkan-v2", "libpipewire-0.3.so.0"] {
            ensure!(
                bytes.windows(marker.len()).any(|w| w == marker.as_bytes()),
                "Missing libmpv backend {marker}"
            );
        }
        return Ok(());
    }
    let arch = match env::consts::ARCH {
        "aarch64" => "arm64",
        other => other,
    };
    let symbols = read(Command::new("nm").args(["-arch", arch, "-gU"]).arg(path))?;
    ensure!(
        symbols
            .lines()
            .any(|line| line.split_whitespace().next_back()
                == Some("_mpv_giligili_render_corevideo_v2")),
        "Missing CoreVideo patch in {}",
        path.display()
    );
    ensure!(
        symbols
            .lines()
            .any(|line| line.split_whitespace().next_back() == Some("_mpv_giligili_interpolate_v1")),
        "Missing interpolation patch in {}",
        path.display()
    );
    Ok(())
}

fn compile(build: &Path) -> Result<()> {
    let staging = tempfile::tempdir_in(build.parent().context("Missing build directory")?)?;
    let mut shell = if cfg!(windows) {
        let root = env::var_os("MSYS2_LOCATION").context("Missing MSYS2_LOCATION")?;
        let mut shell = Command::new(PathBuf::from(root).join("usr/bin/bash.exe"));
        shell
            .env("MSYSTEM", "MINGW64")
            .env("CHERE_INVOKING", "1")
            .arg("--login");
        shell
    } else {
        Command::new("bash")
    };
    execute(shell.current_dir(staging.path()).arg(BUILD.replace('\\', "/")))?;
    let output = staging.path().join("build");
    verify_output(&output.join(LIBRARY))?;
    if build.try_exists()? {
        fs::rename(build, staging.path().join("previous"))?;
    }
    fs::rename(output, build)?;
    Ok(())
}

fn verify_output(library: &Path) -> Result<()> {
    ensure!(library.is_file(), "Missing {}", library.display());
    if cfg!(target_os = "macos") {
        verify_mpv(library)?;
    } else if cfg!(target_os = "linux") {
        verify_mpv(library)?;
        ensure!(library.with_file_name("glslang.LICENSE").is_file(), "Missing glslang license");
        ensure!(library.with_file_name("libass.LICENSE").is_file(), "Missing libass license");
    }
    Ok(())
}

pub fn configured_library() -> Result<Option<PathBuf>> {
    if let Some(path) = env::var_os("GILIGILI_PATCHED_LIBMPV").filter(|s| !s.is_empty()) {
        let path = PathBuf::from(path).canonicalize()?;
        verify_mpv(&path)?;
        return Ok(Some(path));
    }
    Ok(None)
}

pub fn cached_library() -> Result<PathBuf> {
    let home = env::home_dir().context("无法定位用户缓存目录")?;
    let root = match env::consts::OS {
        "macos" => home.join("Library/Caches"),
        "windows" => env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or(home),
        _ => env::var_os("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| home.join(".cache")),
    };
    let mut digest = Sha256::new();
    digest.update(include_bytes!("mpv.rs"));
    digest.update(fs::read(BUILD)?);
    if cfg!(target_os = "macos") {
        digest.update(fs::read(PATCH)?);
    } else if cfg!(target_os = "linux") {
        for source in LINUX_SOURCES {
            digest.update(fs::read(source)?);
        }
    }
    let key = format!("{}-{}-{:x}", env::consts::OS, env::consts::ARCH, digest.finalize());
    let parent = root.join("GiliGili/libmpv");
    let directory = parent.join(key);
    let library = directory.join(LIBRARY);
    fs::create_dir_all(parent)?;
    let lock = fs::File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .open(directory.with_extension("lock"))?;
    lock.lock()?;
    if verify_output(&library).is_err() {
        compile(&directory)?;
    }
    Ok(library)
}
