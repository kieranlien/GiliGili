#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use app_core::Application;
use storage::{backup::WebDav, cache::Cache, offline::LocalFiles};

fn main() {
    #[cfg(target_os = "linux")]
    memory_allocator::initialize_linux();

    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    if let Some(status) = platform::uninstall::run_helper(storage::uninstall::clear) {
        std::process::exit(status);
    }

    app_ui::run(
        storage::backup::LocalFiles,
        |app| {
            media_mpv::MpvBackend::default()
                .with_relay(adapter::playback_relay)
                .with_component_download(move |name| app.updates().download_component(name))
        },
        |prefs| {
            let cache = Cache::open_or_memory(prefs.cache_max_bytes);
            Ok(Application::new(
                adapter::connect(prefs, cache)?,
                storage::Repositories,
                WebDav,
                LocalFiles,
            )
            .with_snapshots(storage::snapshots::PageSnapshots::open_or_memory()))
        },
    );
}
