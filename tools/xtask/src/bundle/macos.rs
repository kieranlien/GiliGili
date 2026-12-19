use super::{Bundle, execute, read, scripts};
use crate::mpv::{self, LIBRARY, verify_mpv};
use anyhow::{Result, ensure};
use std::{collections::HashSet, fs, path::Path, process::Command};

fn duplicate_paths(commands: &str) -> Vec<&str> {
    let mut seen = HashSet::new();
    let mut rpath = false;
    let mut duplicates = Vec::new();
    for line in commands.lines().map(str::trim) {
        if let Some(cmd) = line.strip_prefix("cmd ") {
            rpath = cmd == "LC_RPATH";
        } else if rpath && let Some(path) = line.strip_prefix("path ") {
            let path = path.rsplit_once(" (offset ").map_or(path, |(path, _)| path);
            if !seen.insert(path) {
                duplicates.push(path);
            }
        }
    }
    duplicates
}

fn sign(path: &Path) -> Result<()> {
    execute(Command::new("codesign").args(["--force", "--sign", "-"]).arg(path))
}

fn verify(path: &Path) -> Result<()> {
    execute(
        Command::new("codesign")
            .args(["--verify", "--deep", "--strict"])
            .arg(path),
    )
}

fn strip_command(path: &Path, bundled: &Path) -> Option<Command> {
    if path == bundled {
        return None;
    }
    let mut command = Command::new("strip");
    command.arg("-x").arg(path);
    Some(command)
}

fn frameworks(contents: &Path, binary: &Path) -> Result<()> {
    let source = match mpv::configured_library()? {
        Some(path) => path,
        None => mpv::cached_library()?,
    };
    let license = source.with_file_name("libmpv.LICENSE");
    if license.is_file() {
        fs::copy(license, contents.join("Resources/libmpv.LICENSE"))?;
    }
    let dir = contents.join("Frameworks");
    fs::create_dir(&dir)?;
    let bundled = dir.join(LIBRARY);
    execute(Command::new("install").args(["-m", "755"]).arg(source).arg(&bundled))?;
    let prefix = "@executable_path/../Frameworks/";
    execute(
        Command::new("install_name_tool")
            .arg("-id")
            .arg(format!("{prefix}{LIBRARY}"))
            .arg(&bundled),
    )?;
    let dependencies = read(Command::new("otool").arg("-L").arg(binary))?;
    for dependency in dependencies
        .lines()
        .filter_map(|line| line.trim().split_once(" (compatibility version ").map(|(path, _)| path))
    {
        if Path::new(dependency).file_name().is_some_and(|name| name == LIBRARY) {
            execute(
                Command::new("install_name_tool")
                    .args(["-change", dependency])
                    .arg(format!("{prefix}{LIBRARY}"))
                    .arg(binary),
            )?;
        }
    }
    execute(
        Command::new("dylibbundler")
            .args(["-b", "-ns", "-x"])
            .arg(&bundled)
            .arg("-x")
            .arg(binary)
            .arg("-d")
            .arg(dir.join(""))
            .args(["-p", prefix]),
    )?;
    for entry in fs::read_dir(&dir)? {
        let path = entry?.path();
        if path.extension().is_some_and(|ext| ext == "dylib") {
            let commands = read(Command::new("otool").arg("-l").arg(&path))?;
            for duplicate in duplicate_paths(&commands) {
                execute(
                    Command::new("install_name_tool")
                        .args(["-delete_rpath", duplicate])
                        .arg(&path),
                )?;
            }
            if let Some(mut command) = strip_command(&path, &bundled) {
                execute(&mut command)?;
            }
            sign(&path)?;
        }
    }
    verify_mpv(&bundled)
}

pub(super) fn bundle(bundle: Bundle<'_>, destination: Option<&Path>) -> Result<()> {
    let dmg = bundle.output != Path::new("-");
    ensure!(dmg || destination.is_some(), "An app destination is required without a DMG");
    if let Some(path) = destination {
        ensure!(!path.try_exists()?, "App destination already exists");
    }
    let temp = tempfile::tempdir()?;
    let app = temp.path().join("GiliGili.app");
    let contents = app.join("Contents");
    let binary = contents.join("MacOS/giligili");
    fs::create_dir_all(contents.join("MacOS"))?;
    fs::create_dir(contents.join("Resources"))?;
    execute(
        Command::new("install")
            .args(["-m", "755"])
            .arg(bundle.binary)
            .arg(&binary),
    )?;
    let plist = contents.join("Info.plist");
    fs::copy(scripts("macos").join("Info.plist"), &plist)?;
    let v = bundle.version;
    let version = format!("{}.{}.{}", v.major, v.minor, v.patch);
    execute(
        Command::new("/usr/libexec/PlistBuddy")
            .arg("-c")
            .arg(format!("Add :CFBundleShortVersionString string {version}"))
            .arg("-c")
            .arg(format!("Add :CFBundleVersion string {version}"))
            .arg(plist),
    )?;
    execute(
        Command::new("iconutil")
            .args(["-c", "icns"])
            .arg(bundle.resources.join("GiliGili.iconset"))
            .arg("-o")
            .arg(contents.join("Resources/GiliGili.icns")),
    )?;
    frameworks(&contents, &binary)?;
    sign(&app)?;
    verify(&app)?;
    if dmg {
        installer(temp.path(), &app, bundle.output)?;
    }
    if let Some(path) = destination {
        execute(Command::new("mv").arg(&app).arg(path))?;
        verify(path)?;
    }
    Ok(())
}

fn installer(staging: &Path, app: &Path, output: &Path) -> Result<()> {
    let width = 500;
    let height = 195;
    let center = width / 2;
    let y = 88;
    let svg = staging.join("installer.svg");
    for (scale, suffix) in [(1, ""), (2, "@2x")] {
        fs::write(
            &svg,
            format!(
                r##"<svg xmlns="http://www.w3.org/2000/svg"
width="{}" height="{}" viewBox="0 0 {width} {height}">
<path d="M {} {y} H {} m -9 -9 l 9 9 -9 9"
fill="none" stroke="#747983" stroke-width="2.5" stroke-linecap="round" stroke-linejoin="round"/>
<text x="{center}" y="{}" text-anchor="middle"
font-family="PingFang SC, sans-serif" font-size="16" fill="#494d56">将 GiliGili 拖到「应用程序」</text>
</svg>"##,
                width * scale,
                height * scale,
                center - 38,
                center + 38,
                height - 13
            ),
        )?;
        execute(
            Command::new("/usr/bin/sips")
                .args(["-s", "format", "png"])
                .arg(&svg)
                .arg("--out")
                .arg(staging.join(format!("installer{suffix}.png"))),
        )?;
    }
    let config = staging.join("installer.json");
    fs::write(
        &config,
        serde_json::to_vec(&installer_config(staging, app, width, center, y))?,
    )?;
    execute(
        Command::new("uvx")
            .args(["dmgbuild@2.0.0", "-s"])
            .arg(config)
            .arg("GiliGili")
            .arg(output),
    )
}

fn installer_config(staging: &Path, app: &Path, width: i32, center: i32, y: i32) -> serde_json::Value {
    serde_json::json!({
        "title":"GiliGili", "format":"ULMO", "filesystem":"APFS",
        "window":{"position":{"x":200,"y":160},"size":{"width":width,"height":280}},
        "icon-size":88,"text-size":13,"background":staging.join("installer.png"),
        "contents":[{"path":app,"x":center-115,"y":y},{"path":"/Applications","type":"link","x":center+115,"y":y}]
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn distribution_preserves_custom_mpv_and_compresses_the_dmg() -> Result<()> {
        let dir = Path::new("Frameworks");
        let mpv = dir.join(LIBRARY);
        assert!(strip_command(&mpv, &mpv).is_none());
        let dependency = dir.join("libavcodec.dylib");
        let strip =
            strip_command(&dependency, &mpv).ok_or_else(|| anyhow::anyhow!("missing strip command"))?;
        assert_eq!(strip.get_program(), "strip");
        assert!(
            strip
                .get_args()
                .eq([std::ffi::OsStr::new("-x"), dependency.as_os_str()])
        );
        let config = installer_config(Path::new("stage"), Path::new("GiliGili.app"), 500, 250, 88);
        assert_eq!(config["format"], "ULMO");
        Ok(())
    }

    #[test]
    fn launch_environment_enables_space_efficient_malloc() -> Result<()> {
        let doc = roxmltree::Document::parse_with_options(
            include_str!("../../../../scripts/macos/Info.plist"),
            roxmltree::ParsingOptions { allow_dtd: true, ..Default::default() },
        )?;
        let root = doc.root_element();
        ensure!(root.has_tag_name("plist") && root.attribute("version") == Some("1.0"));
        let dict = root
            .first_element_child()
            .ok_or_else(|| anyhow::anyhow!("missing root dict"))?;
        ensure!(dict.has_tag_name("dict") && dict.next_sibling_element().is_none());
        for node in doc.descendants().filter(|node| node.has_tag_name("dict")) {
            let mut children = node.children().filter(|node| node.is_element());
            let mut keys = HashSet::new();
            while let Some(key) = children.next() {
                ensure!(key.has_tag_name("key") && keys.insert(key.text()));
                ensure!(children.next().is_some_and(|value| !value.has_tag_name("key")));
            }
        }
        let mut value = dict;
        for name in ["LSEnvironment", "MallocSpaceEfficient"] {
            ensure!(value.has_tag_name("dict"));
            value = value
                .children()
                .find(|node| node.has_tag_name("key") && node.text() == Some(name))
                .and_then(|node| node.next_sibling_element())
                .ok_or_else(|| anyhow::anyhow!("missing {name}"))?;
        }
        ensure!(value.has_tag_name("string") && value.text() == Some("1"));
        Ok(())
    }

    #[test]
    fn only_duplicate_rpaths_are_removed() {
        let data = "cmd LC_RPATH\n path a b (offset 12)\ncmd LC_OTHER\n path a b (offset 12)\ncmd LC_RPATH\n path a b (offset 12)";
        assert_eq!(duplicate_paths(data), ["a b"]);
    }
}
