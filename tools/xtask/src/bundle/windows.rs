use super::{Bundle, execute, scripts};
use anyhow::{Context, Result, ensure};
use std::{
    env, fs,
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::Command,
    ptr,
};
use windows_sys::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};

fn product(binary: &Path, version: &semver::Version) -> Result<String> {
    let path: Vec<_> = binary.as_os_str().encode_wide().chain([0]).collect();
    let size = unsafe { GetFileVersionInfoSizeW(path.as_ptr(), ptr::null_mut()) };
    ensure!(size > 0, "Missing executable version information");
    let mut data = vec![0_u32; (size as usize).div_ceil(4)];
    ensure!(
        unsafe { GetFileVersionInfoW(path.as_ptr(), 0, size, data.as_mut_ptr().cast()) } != 0,
        "Cannot read executable version"
    );
    let field = |name: &str| -> Result<String> {
        let key: Vec<_> = format!(r"\StringFileInfo\040904b0\{name}")
            .encode_utf16()
            .chain([0])
            .collect();
        let mut value = ptr::null_mut();
        let mut len = 0;
        let ok = unsafe { VerQueryValueW(data.as_ptr().cast(), key.as_ptr(), &mut value, &mut len) };
        ensure!(ok != 0 && !value.is_null() && len > 1, "Missing executable {name}");
        let units = unsafe { std::slice::from_raw_parts(value.cast::<u16>(), len as usize) };
        Ok(String::from_utf16(units)?.trim_end_matches('\0').to_owned())
    };
    ensure!(
        field("ProductVersion")? == version.to_string(),
        "Executable metadata does not match Cargo version {version}"
    );
    field("ProductName")
}

fn tool(name: &str) -> Result<PathBuf> {
    if let Some(found) = env::split_paths(&env::var_os("PATH").unwrap_or_default())
        .map(|dir| dir.join(name))
        .find(|p| p.is_file())
    {
        return Ok(found);
    }
    let base = PathBuf::from(env::var_os("ProgramFiles(x86)").context("Missing ProgramFiles(x86)")?);
    if name == "ISCC.exe" {
        let compiler = base.join("Inno Setup 6").join(name);
        ensure!(compiler.is_file(), "Install Inno Setup 6.6 or later");
        return Ok(compiler);
    }
    fs::read_dir(base.join("Windows Kits/10/bin"))?
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let version = entry
                .file_name()
                .to_str()?
                .split('.')
                .map(str::parse::<u32>)
                .collect::<Result<Vec<_>, _>>()
                .ok()?;
            let path = entry.path().join("x64").join(name);
            path.is_file().then_some((version, path))
        })
        .max_by_key(|(version, _)| version.clone())
        .map(|(_, path)| path)
        .with_context(|| format!("Install the Windows SDK for {name}"))
}

fn output(path: &Path, extension: &str) -> Result<PathBuf> {
    ensure!(
        path.extension().is_some_and(|s| s.eq_ignore_ascii_case(extension)),
        "Expected .{extension} output"
    );
    let absolute = std::path::absolute(path)?;
    fs::create_dir_all(absolute.parent().context("Missing output directory")?)?;
    Ok(absolute)
}

pub(super) fn bundle(bundle: Bundle<'_>, mpv: &Path, mingw: &Path, msix: Option<&Path>) -> Result<()> {
    let name = product(bundle.binary, &bundle.version)?;
    let version = &bundle.version;
    let installer = output(bundle.output, "exe")?;
    let resources = std::path::absolute(bundle.resources)?;
    let scripts = std::path::absolute(scripts("windows"))?;
    let stage = tempfile::tempdir()?;
    let payload = stage.path();
    fs::copy(bundle.binary, payload.join("giligili.exe"))?;
    for entry in fs::read_dir(mpv)? {
        let entry = entry?;
        if entry
            .path()
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("dll"))
        {
            fs::copy(entry.path(), payload.join(entry.file_name()))?;
        }
    }
    fs::copy(mingw.join("vulkan-1.dll"), payload.join("vulkan-1.dll"))?;
    unsafe { libmpv2_sys::verify(&payload.join("libmpv-2.dll")) }
        .context("Cannot load packaged libmpv-2.dll with vulkan-1.dll")?;
    execute(
        Command::new(tool("ISCC.exe")?)
            .args([
                format!("/O{}", installer.parent().context("Missing installer directory")?.display()),
                format!(
                    "/F{}",
                    installer
                        .file_stem()
                        .context("Missing installer name")?
                        .to_string_lossy()
                ),
                format!(
                    "/DAPP_ARCH={}",
                    if cfg!(target_arch = "aarch64") {
                        "arm64"
                    } else {
                        "x64compatible"
                    }
                ),
                format!("/DAPP_DIR={}", payload.display()),
                format!("/DAPP_ICON={}", resources.join("giligili.ico").display()),
                format!("/DAPP_WIZARD_ICON={}", resources.join("installer-logo.png").display()),
                format!("/DAPP_NAME={name}"),
                format!("/DAPP_VERSION={version}"),
                format!("/DWINDOWS_VERSION={}.{}.{}.0", version.major, version.minor, version.patch),
            ])
            .arg(scripts.join("installer.iss")),
    )?;
    if let Some(path) = msix {
        let path = output(path, "msix")?;
        fs::write(payload.join("AppxManifest.xml"), crate::store::package_manifest(version)?)?;
        let assets = payload.join("msix-assets");
        fs::create_dir(&assets)?;
        for entry in fs::read_dir(resources.join("msix-assets"))? {
            let entry = entry?;
            fs::copy(entry.path(), assets.join(entry.file_name()))?;
        }
        execute(
            Command::new(tool("MakePri.exe")?)
                .args(["new", "/pr"])
                .arg(payload)
                .arg("/cf")
                .arg(scripts.join("priconfig.xml"))
                .arg("/of")
                .arg(payload.join("resources.pri"))
                .arg("/o"),
        )?;
        execute(
            Command::new(tool("MakeAppx.exe")?)
                .args(["pack", "/o", "/d"])
                .arg(payload)
                .arg("/p")
                .arg(path),
        )?;
    }
    Ok(())
}
