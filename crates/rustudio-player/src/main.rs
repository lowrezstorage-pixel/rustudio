#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

#[global_allocator]
static ALLOC: rustudio_core::profiler::alloc::CountingAlloc = rustudio_core::profiler::alloc::CountingAlloc;

fn main() -> eframe::Result<()> {
    rustudio_core::profiler::alloc::CountingAlloc::mark_installed();

    // A contained game is one executable with its bundle appended. Extract
    // to a temp cache before the player creates its DataModel or asset stores.
    #[cfg(not(target_arch = "wasm32"))]
    let contained = match rustudio_core::contained::extract_current_executable() {
        Ok(root) => root,
        Err(error) => {
            eprintln!("rustudio-player: contained bundle could not be opened: {error}");
            std::process::exit(1);
        }
    };
    #[cfg(target_arch = "wasm32")]
    let contained: Option<std::path::PathBuf> = None;
    if let Some(root) = contained {
        std::env::set_var("RUSTUDIO_STUDIO_DIR", root.join("studio"));
        std::env::set_var("RUSTUDIO_STUDIO_DOWNLOAD_DIR", root.join("studio"));
        std::env::set_var("RUSTUDIO_CONTENT_DIR", root.join("studio").join("content"));
        std::env::set_var("RUSTUDIO_CACHE_DIR", root.join("cache"));
        std::env::set_var("RUSTUDIO_NO_STUDIO_FETCH", "1");
        std::env::set_var("RUSTUDIO_NO_UPDATE_CHECK", "1");
        // Hybrid mode: local bundled/cache files are consulted first by the
        // AssetStore, then Roblox is a fallback when the network is available.
        std::env::remove_var("RUSTUDIO_OFFLINE");
        std::env::remove_var("RUSTUDIO_NO_SESSION");
        if root.join("NO_CURRENT_AVATAR").is_file() {
            std::env::set_var("RUSTUDIO_NO_PLAYER_AVATAR", "1");
        } else {
            std::env::remove_var("RUSTUDIO_NO_PLAYER_AVATAR");
        }
        let place = if root.join("place.rbxl").is_file() {
            root.join("place.rbxl")
        } else {
            root.join("place.rbxlx")
        };
        std::env::set_var("RUSTUDIO_CONTAINED_PLACE", place);
    }
    rustudio_player::player_app::run()
}
