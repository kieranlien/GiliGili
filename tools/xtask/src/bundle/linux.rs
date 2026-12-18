mod dependencies;

use super::{Bundle, execute, read, root, scripts};
use anyhow::{Context, Result, ensure};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

fn download(dir: &Path, name: &str, url: &str, checksum: &str) -> Result<PathBuf> {
    let path = dir.join(name);
    execute(
        Command::new("bash")
            .arg(root().join("scripts/fetch-source"))
            .arg(&path)
            .args([url, checksum]),
    )?;
    Ok(path)
}

fn build_xkbcommon(dir: &Path, app: &Path) -> Result<PathBuf> {
    let archive = download(
        dir,
        "libxkbcommon.tar.gz",
        "https://codeload.github.com/xkbcommon/libxkbcommon/tar.gz/refs/tags/xkbcommon-1.13.3",
        "b50339154ec5351fe985cfa874cd3367e1e656b2688a1f23f3ed856fbb94d6f2",
    )?;
    let source = dir.join("libxkbcommon");
    let build = dir.join("xkb-build");
    fs::create_dir(&source)?;
    execute(
        Command::new("tar")
            .arg("-xf")
            .arg(archive)
            .args(["--strip-components=1", "-C"])
            .arg(&source),
    )?;
    execute(Command::new("meson").arg("setup").arg(&build).arg(&source).args([
        "--prefix=/usr",
        "--buildtype=minsize",
        "-Ddebug=false",
        "-Denable-tools=false",
        "-Denable-xkbregistry=false",
    ]))?;
    execute(
        Command::new("meson")
            .args(["compile", "-C"])
            .arg(&build)
            .args(["xkbcommon", "xkbcommon-x11"]),
    )?;
    let licenses = app.join("usr/share/licenses/libxkbcommon");
    fs::create_dir_all(&licenses)?;
    fs::copy(source.join("LICENSE"), licenses.join("LICENSE"))?;
    Ok(build)
}

pub(super) fn bundle(bundle: Bundle<'_>) -> Result<()> {
    let library = match std::env::var_os("MPV_DIR").filter(|dir| !dir.is_empty()) {
        Some(dir) => PathBuf::from(dir).join("libmpv.so.2"),
        None => crate::mpv::cached_library()?,
    };
    ensure!(library.is_file(), "Missing {}", library.display());
    let libraries = dependencies::playback_libraries(&library)?;
    let temp = tempfile::tempdir()?;
    let dir = temp.path();
    let app = dir.join("GiliGili.AppDir");
    let arch = std::env::consts::ARCH;
    let download_tool = |name, url: &str, x64, arm64| {
        let checksum = match arch {
            "x86_64" => x64,
            "aarch64" => arm64,
            _ => anyhow::bail!("Unsupported AppImage architecture {arch}"),
        };
        download(dir, name, &url.replace("{arch}", arch), checksum)
    };
    let linuxdeploy = download_tool(
        "linuxdeploy",
        "https://github.com/linuxdeploy/linuxdeploy/releases/download/1-alpha-20251107-1/linuxdeploy-{arch}.AppImage",
        "c20cd71e3a4e3b80c3483cef793cda3f4e990aca14014d23c544ca3ce1270b4d",
        "620095110d693282b8ebeb244a95b5e911cf8f65f76c88b4b47d16ae6346fcff",
    )?;
    let appimagetool = download_tool(
        "appimagetool",
        "https://github.com/AppImage/appimagetool/releases/download/1.9.1/appimagetool-{arch}.AppImage",
        "ed4ce84f0d9caff66f50bcca6ff6f35aae54ce8135408b3fa33abfc3cb384eb0",
        "f0837e7448a0c1e4e650a93bb3e85802546e60654ef287576f46c71c126a9158",
    )?;
    let runtime = download_tool(
        "runtime",
        "https://github.com/AppImage/type2-runtime/releases/download/20251108/runtime-{arch}",
        "2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d",
        "00cbdfcf917cc6c0ff6d3347d59e0ca1f7f45a6df1a428a0d6d8a78664d87444",
    )?;
    let patchelf_archive = download_tool(
        "patchelf_archive",
        "https://github.com/NixOS/patchelf/releases/download/0.19.3/patchelf-0.19.3-{arch}.tar.gz",
        "38861b171079e440b25ac86483284f690d0ee7921dba98b0c8fe04a9b0a11667",
        "2281dd071995b449b9ce7c53c71d6d56ec3a280ae1cc66b779442abf624f7c10",
    )?;
    execute(
        Command::new("tar")
            .arg("-xf")
            .arg(patchelf_archive)
            .arg("-C")
            .arg(dir)
            .arg("./bin/patchelf"),
    )?;
    execute(Command::new("chmod").arg("+x").arg(&linuxdeploy).arg(&appimagetool))?;
    let licenses = app.join("usr/share/licenses/iconoir");
    fs::create_dir_all(&licenses)?;
    fs::copy(root().join("crates/ui-kit/assets/iconoir/LICENSE"), licenses.join("LICENSE"))?;
    for name in ["libass", "glslang"] {
        let directory = app.join("usr/share/licenses").join(name);
        fs::create_dir_all(&directory)?;
        fs::copy(library.with_file_name(format!("{name}.LICENSE")), directory.join("LICENSE"))?;
    }
    let desktop = dir.join("giligili.desktop");
    let template = fs::read_to_string(scripts("linux").join("giligili.desktop"))?;
    fs::write(
        &desktop,
        format!("{}\nX-AppImage-Version={}\n", template.trim_end(), bundle.version),
    )?;
    let tool = |path: PathBuf| {
        let mut cmd = Command::new(path);
        cmd.env("APPIMAGE_EXTRACT_AND_RUN", "1")
            .env("NO_STRIP", "1")
            .env("PATCHELF", dir.join("bin/patchelf"));
        cmd
    };
    let xkb = build_xkbcommon(dir, &app)?;
    let mut deploy = tool(linuxdeploy);
    deploy.env("LD_LIBRARY_PATH", xkb);
    for name in dependencies::HOST {
        deploy.arg("--exclude-library").arg(format!("{name}.so*"));
    }
    for path in &libraries {
        deploy.arg("--library").arg(path);
    }
    execute(
        deploy
            .arg("--appdir")
            .arg(&app)
            .arg("--executable")
            .arg(bundle.binary)
            .arg("--desktop-file")
            .arg(desktop)
            .arg("--icon-file")
            .arg(root().join("logo.svg"))
            .args(["--icon-filename", "giligili", "--custom-apprun"])
            .arg(scripts("linux").join("AppRun")),
    )?;
    let lib = app.join("usr/lib");
    dependencies::verify(&app, &dir.join("bin/patchelf"))?;
    unsafe { libmpv2_sys::verify(&lib.join("libmpv.so.2")) }.context("Cannot load bundled libmpv")?;
    execute(
        tool(appimagetool)
            .env("ARCH", arch)
            .arg("--runtime-file")
            .arg(runtime)
            .args(
                ["-processors", "2", "-b", "256K", "-Xcompression-level", "19"]
                    .into_iter()
                    .flat_map(|arg| ["--mksquashfs-opt", arg]),
            )
            .arg(app)
            .arg(bundle.output),
    )?;
    execute(Command::new("test").arg("-x").arg(bundle.output))
}
