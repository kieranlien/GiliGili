use std::{fs, path::Path};

use anyhow::{Context as _, Result};
use toml::Table;

fn workspace() -> &'static Path {
    Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
}

fn read(relative: impl AsRef<Path>) -> Result<Table> {
    let path = workspace().join(relative);
    fs::read_to_string(&path)?
        .parse()
        .with_context(|| format!("Parsing {}", path.display()))
}

#[test]
fn gpui_and_video_frames_share_one_pinned_revision() -> Result<()> {
    let manifest = read("Cargo.toml")?;
    let dependencies = &manifest["workspace"]["dependencies"];
    let runtime = &manifest["patch"]["crates-io"]["gpui"];
    let git = runtime["git"].as_str().context("Missing GPUI repository")?;
    let rev = runtime["rev"].as_str().context("Missing GPUI revision")?;
    let source = format!("git+{git}?rev={rev}#{rev}");
    let frame = &dependencies["video-frame"];
    assert_eq!(frame["git"], runtime["git"]);
    assert_eq!(frame["rev"], runtime["rev"]);
    assert_eq!(dependencies["gpui_platform_linux"]["version"], dependencies["gpui"]);

    let lock = read("Cargo.lock")?;
    let packages = lock["package"].as_array().context("Missing locked packages")?;
    let mut seen = std::collections::BTreeSet::new();
    for package in packages {
        let name = package["name"].as_str().context("Missing crate name")?;
        if !matches!(name, "gpui" | "gpui-macros") && !name.starts_with("gpui_") {
            continue;
        }
        assert!(seen.insert(name), "Multiple copies of {name} in Cargo.lock");
        if name == "gpui_video_frame" {
            let path = manifest["patch"][git][name]["path"]
                .as_str()
                .context("Missing video frame patch")?;
            let local = read(Path::new(path).join("Cargo.toml"))?;
            assert!(package.get("source").is_none());
            assert_eq!(local["package"]["version"], package["version"]);
        } else if name == "gpui_renderer_wgpu" {
            let path = manifest["patch"][git][name]["path"]
                .as_str()
                .context("Missing renderer")?;
            let renderer = read(Path::new(path).join("Cargo.toml"))?;
            assert!(package.get("source").is_none());
            assert_eq!(renderer["package"]["version"], package["version"]);
            for dep in ["gpui", "gpui_util"] {
                assert_eq!(renderer["dependencies"][dep], *runtime);
            }
            assert_eq!(
                renderer["target"]["cfg(target_os = \"linux\")"]["dependencies"]["video-frame"],
                *frame
            );
        } else {
            assert_eq!(package["source"].as_str(), Some(source.as_str()), "{name}");
        }
    }
    assert!(seen.contains("gpui"));
    assert!(seen.contains("gpui_renderer_wgpu"));
    assert!(seen.contains(frame["package"].as_str().context("Missing shared frame package")?));
    Ok(())
}

#[test]
fn gpui_component_tracks_the_workspace_runtime_and_kit_revision() -> Result<()> {
    let manifest = read("Cargo.toml")?;
    let dependencies = &manifest["workspace"]["dependencies"];
    let kit = &dependencies["gpui-kit"];
    let source = kit["git"].as_str().context("Missing GPUI Kit repository")?;
    let patch = &manifest["patch"][source]["gpui-component"];
    let path = patch["path"].as_str().context("Missing gpui-component patch path")?;
    let component = read(Path::new(path).join("Cargo.toml"))?;
    let local = &component["dependencies"];
    assert_eq!(local["gpui"]["version"], dependencies["gpui"]);
    for name in ["gpui-base", "gpui-component-macros", "gpui-kit-assets"] {
        assert_eq!(local[name]["git"], kit["git"], "{name}");
        assert_eq!(local[name]["rev"], kit["rev"], "{name}");
    }
    Ok(())
}
