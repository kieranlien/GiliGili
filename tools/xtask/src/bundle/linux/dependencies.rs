use super::read;
use anyhow::{Context, Result, bail, ensure};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

#[derive(Debug, PartialEq, Eq)]
enum Policy {
    Bundle,
    Host,
    Forbidden,
}

pub(super) const HOST: &[&str] = &[
    "ld-linux-x86-64",
    "ld-linux-aarch64",
    "libc",
    "libdl",
    "libgcc_s",
    "libm",
    "libpthread",
    "librt",
    "libstdc++",
    "libglib-2.0",
    "libgobject-2.0",
    "libgmodule-2.0",
    "libgio-2.0",
    "libgthread-2.0",
    "libpcre",
    "libpcre2-8",
    "libmount",
    "libblkid",
    "libselinux",
    "libdrm",
    "libgbm",
    "libvulkan",
    "libwayland-client",
    "libX11",
    "libX11-xcb",
    "libxcb",
    "libexpat",
    "libfontconfig",
    "libfreetype",
    "libgmp",
    "libuuid",
    "libz",
];

const BUNDLE: &[&str] = &[
    "libmpv",
    "liblcms2",
    "libzimg",
    "libva",
    "libva-drm",
    "libva-x11",
    "libvdpau",
    "libasound",
    "libasyncns",
    "libsndfile",
    "libFLAC",
    "libmp3lame",
    "libmpg123",
    "libogg",
    "libopus",
    "libvorbis",
    "libvorbisenc",
    "libXau",
    "libXdmcp",
    "libXext",
    "libXfixes",
    "libXpresent",
    "libXrandr",
    "libXrender",
    "libXss",
    "libwayland-server",
    "libxcb-dri3",
    "libxcb-randr",
    "libxcb-xkb",
    "libxkbcommon",
    "libxkbcommon-x11",
    "libfribidi",
    "libgraphite2",
    "libharfbuzz",
    "libpng16",
    "libbrotlicommon",
    "libbrotlidec",
    "libbrotlienc",
    "libffi",
    "libcrypto",
    "libssl",
    "libgnutls",
    "libgcrypt",
    "libgpg-error",
    "libhogweed",
    "libidn2",
    "libleancrypto",
    "libnettle",
    "libp11-kit",
    "libtasn1",
    "libunistring",
    "libapparmor",
    "libbsd",
    "libbz2",
    "libcap",
    "libdbus-1",
    "liblz4",
    "liblzma",
    "libmd",
    "libsystemd",
    "libzstd",
];

const FORBIDDEN: &[&str] = &[
    "libGL",
    "libEGL",
    "libGLX",
    "libGLdispatch",
    "libGLESv2",
    "libpipewire-0.3",
    "libjack",
    "libjacknet",
    "libjackserver",
    "libass",
    "libplacebo",
    "libdav1d",
    "libavcodec",
    "libavdevice",
    "libavfilter",
    "libavformat",
    "libavutil",
    "libswresample",
    "libswscale",
    "libpostproc",
];

fn policy(name: &str) -> Result<Policy> {
    let (stem, version) = name
        .split_once(".so")
        .with_context(|| format!("Invalid library name {name}"))?;
    ensure!(version.is_empty() || version.starts_with('.'), "Invalid library name {name}");
    if FORBIDDEN.contains(&stem) || stem == "libpulse" || stem.starts_with("libpulsecommon-") {
        Ok(Policy::Forbidden)
    } else if HOST.contains(&stem) {
        Ok(Policy::Host)
    } else if BUNDLE.contains(&stem) {
        Ok(Policy::Bundle)
    } else {
        bail!("Unclassified AppImage dependency {name}")
    }
}

pub(super) fn playback_libraries(mpv: &Path) -> Result<Vec<PathBuf>> {
    let dependencies = read(Command::new("ldd").env("LC_ALL", "C").arg(mpv))?;
    let mut libraries = vec![mpv.to_owned()];
    for line in dependencies.lines() {
        let Some((name, path)) = line.trim().split_once(" => ") else {
            continue;
        };
        ensure!(path != "not found", "Missing libmpv dependency {name}");
        match policy(name)? {
            Policy::Host => continue,
            Policy::Forbidden => bail!("Forbidden libmpv dependency {name}"),
            Policy::Bundle => {
                let (path, _) = path.rsplit_once(" (").context("Invalid ldd output")?;
                libraries.push(PathBuf::from(path));
            }
        }
    }
    Ok(libraries)
}

pub(super) fn verify(app: &Path, patchelf: &Path) -> Result<()> {
    let lib = app.join("usr/lib");
    let mut files = vec![app.join("usr/bin/giligili")];
    for entry in fs::read_dir(&lib)? {
        let path = entry?.path();
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .context("Invalid library name")?;
        ensure!(policy(name)? == Policy::Bundle, "Unexpected bundled library {name}");
        files.push(path);
    }
    let mpv = lib.join("libmpv.so.2");
    ensure!(mpv.is_file(), "Missing libmpv.so.2");
    for file in files {
        let needed = read(Command::new(patchelf).arg("--print-needed").arg(&file))?;
        if file == mpv {
            for backend in ["libasound.so.2", "libvulkan.so.1"] {
                ensure!(needed.lines().any(|name| name == backend), "libmpv must link {backend}");
            }
        }
        for name in needed.lines() {
            match policy(name).with_context(|| format!("Dependency of {}", file.display()))? {
                Policy::Host => {}
                Policy::Forbidden => bail!("{} links forbidden {name}", file.display()),
                Policy::Bundle => {
                    ensure!(lib.join(name).is_file(), "{} needs bundled {name}", file.display())
                }
            }
        }
    }
    Ok(())
}

#[test]
fn classifies_sonames_without_confusing_related_libraries() {
    for name in ["libasound.so.2", "libxcb-xkb.so.1", "libbrotlienc.so.1"] {
        assert_eq!(policy(name).unwrap(), Policy::Bundle);
    }
    for name in [
        "libglib-2.0.so.0",
        "libgobject-2.0.so.0",
        "libgmodule-2.0.so.0",
        "libgio-2.0.so.0",
        "libgthread-2.0.so.0",
        "libvulkan.so.1",
        "libxcb.so.1",
        "libc.so.6",
        "ld-linux-aarch64.so.1",
        "ld-linux-x86-64.so.2",
    ] {
        assert_eq!(policy(name).unwrap(), Policy::Host);
    }
    for name in [
        "libpipewire-0.3.so.0",
        "libpulse.so.0",
        "libpulsecommon-15.99.so",
        "libjack.so.0",
        "libGL.so.1",
        "libEGL.so.1",
        "libGLESv2.so.2",
        "libavcodec.so.62",
        "libass.so.9",
        "libplacebo.so.360",
    ] {
        assert_eq!(policy(name).unwrap(), Policy::Forbidden);
    }
    assert!(policy("libunknown.so.1").is_err());
}
