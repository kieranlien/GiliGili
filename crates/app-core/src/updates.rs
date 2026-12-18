use std::{fs::File, io::Read};

use semver::Version;
use url::Url;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PackageKind {
    AppImageX64,
    AppImageArm64,
    DmgArm64,
    DmgX64,
    WindowsX64,
    WindowsArm64,
}

impl PackageKind {
    pub fn asset_name(self) -> &'static str {
        match self {
            Self::AppImageArm64 => "giligili-linux-arm64.AppImage",
            Self::AppImageX64 => "giligili-linux-x64.AppImage",
            Self::DmgArm64 => "giligili-macos-arm64.dmg",
            Self::DmgX64 => "giligili-macos-x64.dmg",
            Self::WindowsArm64 => "giligili-windows-arm64.exe",
            Self::WindowsX64 => "giligili-windows-x64.exe",
        }
    }
}

#[derive(Clone)]
pub struct Package {
    pub url: Url,
    pub size: u64,
    pub sha256: [u8; 32],
}

pub struct Release {
    pub version: Version,
    pub notes_url: Url,
    pub package: Option<Box<Package>>,
}

pub enum Check {
    Unpublished,
    Current,
    Available(Release),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DownloadProgress {
    Downloading { received: u64 },
    Starting { received: u64 },
    Verifying,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DownloadOutcome {
    Verified,
    Cancelled,
}

pub trait Updates {
    fn download_component(&self, name: &str) -> Result<Box<dyn Read>, String>;
    fn latest_release(&self, package: Option<PackageKind>) -> Result<Option<Release>, String>;
    fn download_update(
        &self,
        package: &Package,
        output: &mut File,
        cache: &std::path::Path,
        cancelled: &dyn Fn() -> bool,
        progress: &mut dyn FnMut(DownloadProgress),
    ) -> Result<DownloadOutcome, String>;
}

pub fn check_update(
    updates: &dyn Updates,
    current: &str,
    package: Option<PackageKind>,
) -> Result<Check, String> {
    let current = Version::parse(current).map_err(|_| "当前版本号格式无效。")?;
    let Some(release) = updates.latest_release(package)? else {
        return Ok(Check::Unpublished);
    };
    Ok(if release.version.cmp_precedence(&current).is_gt() {
        Check::Available(release)
    } else {
        Check::Current
    })
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    struct ReleaseSource {
        requested: Cell<bool>,
    }

    impl Updates for ReleaseSource {
        fn download_component(&self, _: &str) -> Result<Box<dyn Read>, String> {
            unreachable!()
        }

        fn latest_release(&self, _: Option<PackageKind>) -> Result<Option<Release>, String> {
            self.requested.set(true);
            Ok(Some(Release {
                version: Version::new(1, 0, 0),
                notes_url: Url::parse("https://example.com/releases/1.0.0").unwrap(),
                package: None,
            }))
        }

        fn download_update(
            &self,
            _: &Package,
            _: &mut File,
            _: &std::path::Path,
            _: &dyn Fn() -> bool,
            _: &mut dyn FnMut(DownloadProgress),
        ) -> Result<DownloadOutcome, String> {
            unreachable!()
        }
    }

    #[test]
    fn invalid_current_version_is_rejected_before_request() {
        let updates = ReleaseSource { requested: Cell::new(false) };

        assert!(check_update(&updates, "invalid-version", None).is_err());
        assert!(!updates.requested.get());
    }
}
