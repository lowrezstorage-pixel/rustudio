//! Build an offline standalone player bundle from the open Studio document.
//!
//! This runs in the editor process so it can reuse the exact signed-in Roblox
//! account and the already populated asset cache. No credential is written to
//! the output folder. The player is launched with offline mode enabled.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs,
    hash::{Hash, Hasher},
    sync::Arc,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

use rbx_dom_weak::types::Variant;
use rustudio_core::{
    assets::{self, AssetRef, AssetStore, Fetch, SharedClient},
    doc::{DocKind, Document},
    texture_pack,
};
use ureq::ResponseExt;

use crate::export_progress::{check, item, phase};

const STUDIO_CONTENT_DIRS: &[&str] = &[
    "content/avatar",
    "content/configs",
    "content/fonts",
    "content/models",
    "content/sky",
    "content/sounds",
    "content/textures",
    "PlatformContent/pc/textures",
    "PlatformContent/pc/terrain",
    "PlatformContent/pc/fonts",
    "ExtraContent/scripts",
    "ExtraContent/models",
    "ExtraContent/textures",
    "ExtraContent/LuaPackages",
    "content/studio_svg_textures",
    "StudioContent/textures",
    "ViewSelector",
    "ExtraContent/ViewSelector",
];

const THUMBNAILS_BATCH_URL: &str = "https://thumbnails.roblox.com/v1/batch";

struct PlaceContextGuard(u64);

impl PlaceContextGuard {
    fn for_document(doc: &Document) -> Self {
        use std::sync::atomic::Ordering;
        let previous = rustudio_account::session::PLACE_CONTEXT.load(Ordering::Relaxed);
        if let Some(place_id) = doc.cloud.as_ref().map(|cloud| cloud.place_id).filter(|id| *id != 0) {
            rustudio_account::session::set_place_context(place_id);
        }
        Self(previous)
    }
}

impl Drop for PlaceContextGuard {
    fn drop(&mut self) {
        rustudio_account::session::set_place_context(self.0);
    }
}

struct RemoveOnDrop(PathBuf);

impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub(crate) fn build(
    doc: &Document,
    destination: &Path,
    account: Option<SharedClient>,
    cached_assets: HashMap<AssetRef, Arc<Vec<u8>>>,
) -> Result<String, String> {
    if doc.kind != DocKind::Place {
        return Err("Offline standalone export requires a place, not a model.".into());
    }
    check()?;

    let parent = destination.parent().ok_or("export destination has no parent folder")?;
    fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    if destination.exists() {
        return Err(format!(
            "The export folder already exists: {}. Choose a new folder and try again.",
            destination.display()
        ));
    }

    let leaf = destination.file_name().unwrap_or_default().to_string_lossy();
    let stage = parent.join(format!(
        ".{leaf}.rustudio-export-{}-{}.tmp",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    fs::create_dir(&stage).map_err(|e| format!("{}: {e}", stage.display()))?;
    let _cleanup = RemoveOnDrop(stage.clone());

    let context = PlaceContextGuard::for_document(doc);

    phase("Preparing standalone game", "Saving the open place");
    check()?;
    let place_path = stage.join("place.rbxl");
    let mut saved = Document::from_weak_dom(doc.dom.clone());
    saved.kind = doc.kind;
    saved.cloud = doc.cloud.clone();
    saved.title = doc.title.clone();
    saved.save_to(&place_path)?;

    let player = player_binary()?;
    fs::copy(&player, stage.join(if cfg!(windows) { "rustudio-player.exe" } else { "rustudio-player" }))
        .map_err(|e| format!("Copying {}: {e}", player.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let player_copy = stage.join("rustudio-player");
        let mut permissions = fs::metadata(&player_copy).map_err(|e| e.to_string())?.permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(player_copy, permissions).map_err(|e| e.to_string())?;
    }

    let source_studio = prepare_studio_content(&stage.join("studio"))?;
    let authenticated = account.is_some();
    if authenticated {
        phase("Using signed-in Roblox account", "Referenced assets will use the active account's permissions");
    } else {
        phase("Using public Roblox assets", "No signed-in account; private assets may be unavailable");
    }

    let (asset_refs, thumbnails) = discover_dependencies(doc, &source_studio)?;
    let mut thumbnail_refs: HashSet<String> = thumbnails.into_iter().collect();
    fs::create_dir_all(stage.join("cache/assets")).map_err(|e| e.to_string())?;
    fs::create_dir_all(stage.join("cache/thumbs")).map_err(|e| e.to_string())?;
    // Extraction validates this directory, even when every requested cloud
    // asset was loaded from the place or when the place has no cloud assets.
    fs::write(stage.join("cache/.rustudio-cache"), b"rustudio-contained-cache")
        .map_err(|e| format!("Creating asset-cache marker: {e}"))?;
    let mut missing = download_assets(
        &asset_refs,
        &stage.join("cache"),
        account.clone(),
        &mut thumbnail_refs,
        cached_assets,
    )?;
    let thumbnail_list: Vec<String> = thumbnail_refs.into_iter().collect();
    missing.extend(cache_thumbnails(&thumbnail_list, &stage.join("cache"))?);
    if !missing.is_empty() {
        let mut report = String::from(
            "Some Roblox assets or thumbnails could not be retrieved while building this game.\n\
            The game bundle was still created; affected content may be unavailable at runtime.\n\n"
        );
        for entry in &missing {
            report.push_str("- ");
            report.push_str(entry);
            report.push('\n');
        }
        fs::write(stage.join("MISSING_ASSETS.txt"), report)
            .map_err(|e| format!("Writing missing-asset report: {e}"))?;
    }

    fs::write(stage.join("LICENSE"), include_str!("../LICENSE"))
        .map_err(|e| format!("Writing LICENSE: {e}"))?;
    fs::write(stage.join("CREDITS.md"), include_str!("../CREDITS.md"))
        .map_err(|e| format!("Writing CREDITS.md: {e}"))?;
    if let Some(api_dump) = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf))
        .map(|p| p.join("api-dump.json")).filter(|p| p.is_file())
    {
        fs::copy(&api_dump, stage.join("api-dump.json"))
            .map_err(|e| format!("Copying {}: {e}", api_dump.display()))?;
    }

    write_launchers(&stage)?;
    write_readme(&stage, authenticated)?;
    check()?;
    drop(context);

    fs::rename(&stage, destination)
        .map_err(|e| format!("Publishing export folder {}: {e}", destination.display()))?;
    let skipped_note = if missing.is_empty() {
        "no missing assets or thumbnails".to_string()
    } else {
        format!("{} reference(s) skipped; see MISSING_ASSETS.txt", missing.len())
    };
    Ok(format!(
        "Standalone game exported to {} ({} cloud asset references, {} thumbnails; {}).",
        destination.display(),
        asset_refs.len(),
        thumbnails.len(),
        skipped_note
    ))
}

fn player_binary() -> Result<PathBuf, String> {
    let current = std::env::current_exe().map_err(|e| format!("Cannot locate rustudio: {e}"))?;
    let parent = current.parent().ok_or("rustudio executable has no parent folder")?;
    let name = if cfg!(windows) { "rustudio-player.exe" } else { "rustudio-player" };
    let player = parent.join(name);
    if !player.is_file() {
        return Err(format!(
            "The companion player executable is missing: {}. Reinstall or update rustudio with the standalone-player component.",
            player.display()
        ));
    }
    Ok(player)
}

fn prepare_studio_content(target: &Path) -> Result<PathBuf, String> {
    phase("Preparing Roblox Studio content", "Checking the content already installed on this machine");
    let source = rustudio_core::default_scripts::studio_dirs()
        .into_iter()
        .find(|p| p.is_dir() && p != Path::new("/__studio_vfs__"))
        .or_else(|| rustudio_core::studio_content::installed().filter(|p| p.is_dir()));

    if let Some(source) = source {
        for relative in STUDIO_CONTENT_DIRS {
            check()?;
            let from = source.join(relative);
            if from.is_dir() {
                copy_directory(&from, &target.join(relative))?;
            }
        }
        for file in [".rustudio-studio-version", "ReflectionMetadata.xml"] {
            let from = source.join(file);
            if from.is_file() {
                fs::copy(&from, target.join(file))
                    .map_err(|e| format!("Copying {}: {e}", from.display()))?;
            }
        }
    } else {
        phase("Installing Roblox Studio content", "No usable local Studio content was found");
        fs::create_dir_all(target).map_err(|e| e.to_string())?;
        let previous = std::env::var_os("RUSTUDIO_STUDIO_DOWNLOAD_DIR");
        std::env::set_var("RUSTUDIO_STUDIO_DOWNLOAD_DIR", target);
        let installed = rustudio_core::studio_content::install(&|message| {
            phase("Installing Roblox Studio content", message);
        });
        match previous {
            Some(value) => std::env::set_var("RUSTUDIO_STUDIO_DOWNLOAD_DIR", value),
            None => std::env::remove_var("RUSTUDIO_STUDIO_DOWNLOAD_DIR"),
        }
        installed.map_err(|e| format!("Could not install Roblox Studio content: {e}"))?;
    }

    if !target.join("ExtraContent/scripts/PlayerScripts").is_dir() {
        return Err(format!(
            "Roblox PlayerScripts are missing from {}. Update or install Studio content in rustudio, then retry.",
            target.display()
        ));
    }
    if !target.join("content/fonts/families").is_dir() {
        return Err(format!(
            "Roblox font metadata is missing from {}. Update or install Studio content in rustudio, then retry.",
            target.display()
        ));
    }
    Ok(target.to_path_buf())
}

fn copy_directory(source: &Path, target: &Path) -> Result<(), String> {
    check()?;
    fs::create_dir_all(target).map_err(|e| format!("{}: {e}", target.display()))?;
    for entry in fs::read_dir(source).map_err(|e| format!("{}: {e}", source.display()))? {
        check()?;
        let entry = entry.map_err(|e| e.to_string())?;
        let kind = entry.file_type().map_err(|e| e.to_string())?;
        let from = entry.path();
        let to = target.join(entry.file_name());
        if kind.is_dir() {
            copy_directory(&from, &to)?;
        } else if kind.is_file() {
            if let Some(parent) = to.parent() {
                fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            fs::copy(&from, &to).map_err(|e| format!("Copying {}: {e}", from.display()))?;
        }
    }
    Ok(())
}

fn discover_dependencies(
    doc: &Document,
    studio_root: &Path,
) -> Result<(Vec<AssetRef>, Vec<String>), String> {
    phase("Scanning game dependencies", "Reading place properties and Lua scripts");
    let mut assets: HashSet<AssetRef> = assets::collect_document_asset_refs(doc).into_iter().collect();
    let mut thumbnails = HashSet::<String>::new();

    for instance in doc.dom.descendants() {
        for value in instance.properties.values() {
            match value {
                Variant::String(text) => scan_text(text, &mut assets, &mut thumbnails, false),
                Variant::ContentId(content) => {
                    scan_text(content.as_str(), &mut assets, &mut thumbnails, false)
                }
                Variant::Content(content) => {
                    if let Some(uri) = content.as_uri() {
                        scan_text(uri, &mut assets, &mut thumbnails, false);
                    }
                }
                Variant::Font(font) => {
                    scan_text(&font.family, &mut assets, &mut thumbnails, false)
                }
                _ => {}
            }
        }
    }
    for (_, source) in doc.all_script_sources() {
        scan_text(&source, &mut assets, &mut thumbnails, true);
    }
    scan_script_tree(&studio_root.join("ExtraContent/scripts"), &mut assets, &mut thumbnails)?;

    Ok((assets.into_iter().collect(), thumbnails.into_iter().collect()))
}

fn scan_text(
    source: &str,
    assets: &mut HashSet<AssetRef>,
    thumbnails: &mut HashSet<String>,
    script_source: bool,
) {
    for marker in ["rbxassetid://", "rbxthumb://", "http://", "https://"] {
        let mut offset = 0usize;
        while offset < source.len() {
            let Some(found) = source[offset..].find(marker) else { break };
            let start = offset + found;
            let remaining = &source[start..];
            let end = remaining.find(|c: char| {
                c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>' | ')' | ']' | '}' | ',' | ';')
            }).unwrap_or(remaining.len());
            let token = remaining[..end].trim_end_matches('.');
            if token.starts_with("rbxthumb://") || is_rbxcdn_url(token) {
                thumbnails.insert(token.to_string());
            }
            if let Some(asset) = assets::asset_ref(token) {
                assets.insert(asset);
            }
            offset = start + marker.len();
        }
    }

    if script_source {
        for call in ["require", "LoadAsset", "GetObjects"] {
            let mut offset = 0usize;
            while offset < source.len() {
                let Some(found) = source[offset..].find(call) else { break };
                let after = offset + found + call.len();
                let rest = source[after..].trim_start();
                if let Some(args) = rest.strip_prefix('(') {
                    let digits: String = args.trim_start()
                        .chars().take_while(|c| c.is_ascii_digit()).collect();
                    if let Ok(id) = digits.parse::<u64>() {
                        if id != 0 {
                            assets.insert(AssetRef { id, version: None });
                        }
                    }
                }
                offset = after;
            }
        }
    }
}

fn scan_script_tree(
    root: &Path,
    assets: &mut HashSet<AssetRef>,
    thumbnails: &mut HashSet<String>,
) -> Result<(), String> {
    if !root.is_dir() {
        return Ok(());
    }
    for entry in fs::read_dir(root).map_err(|e| format!("{}: {e}", root.display()))? {
        check()?;
        let entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path();
        let kind = entry.file_type().map_err(|e| e.to_string())?;
        if kind.is_dir() {
            scan_script_tree(&path, assets, thumbnails)?;
        } else if kind.is_file()
            && path.extension().and_then(|s| s.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("lua") || ext.eq_ignore_ascii_case("luau"))
        {
            let source = fs::read_to_string(&path)
                .map_err(|e| format!("Reading {}: {e}", path.display()))?;
            scan_text(&source, assets, thumbnails, true);
        }
    }
    Ok(())
}

fn download_assets(
    references: &[AssetRef],
    cache_root: &Path,
    account: Option<SharedClient>,
    thumbnails: &mut HashSet<String>,
    cached_assets: HashMap<AssetRef, Arc<Vec<u8>>>,
) -> Result<Vec<String>, String> {
    let mut store = AssetStore::default();
    store.set_client(account);
    let mut queue: VecDeque<AssetRef> = references.iter().copied().collect();
    let mut visited = HashSet::<AssetRef>::new();
    let mut pending = Vec::<AssetRef>::new();
    let mut errors = Vec::<String>::new();
    let mut completed = 0usize;
    let mut total = references.len();
    let started = Instant::now();

    phase("Collecting game assets", &format!("{} statically discovered references", total));
    while !queue.is_empty() || !pending.is_empty() {
        check()?;
        while let Some(asset) = queue.pop_front() {
            if !visited.insert(asset) {
                continue;
            }
            // Reuse the exact bytes the editor already had resident in its
            // AssetStore before asking the signed-in downloader or disk cache.
            if let Some(bytes) = cached_assets.get(&asset) {
                save_asset(cache_root, asset, bytes)?;
                let before = visited.len() + queue.len();
                add_texture_pack_dependencies(bytes, &mut queue, &visited);
                add_embedded_asset_dependencies(bytes, &mut queue, &visited, thumbnails);
                total += (visited.len() + queue.len()).saturating_sub(before);
                completed += 1;
                item("Collecting game assets", &format!("Asset {} (already loaded)", asset.id), completed, total.max(1));
                continue;
            }
            match store.fetch(asset) {
                Fetch::Ready(bytes) => {
                    save_asset(cache_root, asset, &bytes)?;
                    let before = visited.len() + queue.len();
                    add_texture_pack_dependencies(&bytes, &mut queue, &visited);
                    add_embedded_asset_dependencies(&bytes, &mut queue, &visited, thumbnails);
                    total += (visited.len() + queue.len()).saturating_sub(before);
                    completed += 1;
                    item("Collecting game assets", &format!("Asset {}", asset.id), completed, total.max(1));
                }
                Fetch::Pending => pending.push(asset),
                Fetch::Unavailable(error) => {
                    errors.push(format!("Asset {}: {error}", asset.id));
                    completed += 1;
                    item("Collecting game assets", &format!("Asset {}", asset.id), completed, total.max(1));
                }
            }
        }

        if !pending.is_empty() {
            store.wait_pending(Duration::from_millis(350));
            store.poll();
            let mut still_pending = Vec::new();
            for asset in std::mem::take(&mut pending) {
                check()?;
                match store.fetch(asset) {
                    Fetch::Ready(bytes) => {
                        save_asset(cache_root, asset, &bytes)?;
                        let before = visited.len() + queue.len();
                        add_texture_pack_dependencies(&bytes, &mut queue, &visited);
                        add_embedded_asset_dependencies(&bytes, &mut queue, &visited, thumbnails);
                        let after = visited.len() + queue.len();
                        if after > before {
                            total += after - before;
                        }
                        completed += 1;
                        item("Collecting game assets", &format!("Asset {}", asset.id), completed, total.max(1));
                    }
                    Fetch::Pending => still_pending.push(asset),
                    Fetch::Unavailable(error) => {
                        errors.push(format!("Asset {}: {error}", asset.id));
                        completed += 1;
                        item("Collecting game assets", &format!("Asset {}", asset.id), completed, total.max(1));
                    }
                }
            }
            pending = still_pending;
            if !pending.is_empty() && store.pending_count() == 0 {
                if started.elapsed() > Duration::from_secs(600) {
                    errors.push(format!("Timed out waiting for {} asset(s)", pending.len()));
                    break;
                }
                thread::sleep(Duration::from_millis(100));
            }
        }
    }

    Ok(errors)
}

fn save_asset(cache_root: &Path, asset: AssetRef, bytes: &[u8]) -> Result<(), String> {
    let version = asset.version.map(|v| v.to_string()).unwrap_or_else(|| "latest".into());
    let path = cache_root.join("assets").join(format!("{}_v{version}.bin", asset.id));
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    fs::write(&path, bytes).map_err(|e| format!("Writing {}: {e}", path.display()))
}

fn add_texture_pack_dependencies(
    bytes: &[u8],
    queue: &mut VecDeque<AssetRef>,
    visited: &HashSet<AssetRef>,
) {
    let Ok(xml) = std::str::from_utf8(bytes) else { return };
    let Ok(pack) = texture_pack::parse_pack(xml) else { return };
    for id in [pack.color, pack.normal, pack.roughness, pack.metalness, pack.height]
        .into_iter().flatten()
    {
        let asset = AssetRef { id, version: None };
        if !visited.contains(&asset) {
            queue.push_back(asset);
        }
    }
}

/// Roblox assets can themselves contain dependency graphs. XML wrappers
/// expose their references as text; binary RBXM assets need to be decoded
/// back to a DOM so SurfaceAppearance, MeshPart, Decal, Script and Font
/// properties contribute their nested textures and other dependencies.
fn add_embedded_asset_dependencies(
    bytes: &[u8],
    queue: &mut VecDeque<AssetRef>,
    visited: &HashSet<AssetRef>,
    thumbnails: &mut HashSet<String>,
) {
    let mut found = HashSet::new();
    if let Ok(text) = std::str::from_utf8(bytes) {
        scan_text(text, &mut found, thumbnails, false);
    }

    if let Ok(dom) = Document::decode(bytes) {
        for instance in dom.descendants() {
            for (name, value) in &instance.properties {
                match value {
                    Variant::ContentId(content) => {
                        scan_text(content.as_str(), &mut found, thumbnails, false);
                    }
                    Variant::Content(content) => {
                        if let Some(uri) = content.as_uri() {
                            scan_text(uri, &mut found, thumbnails, false);
                        }
                    }
                    Variant::Font(font) => {
                        scan_text(&font.family, &mut found, thumbnails, false);
                    }
                    Variant::String(text) => {
                        let source = name.as_str() == "Source"
                            && matches!(instance.class.as_str(), "Script" | "LocalScript" | "ModuleScript");
                        scan_text(text, &mut found, thumbnails, source);
                    }
                    _ => {}
                }
            }
        }
    }

    for asset in found {
        if !visited.contains(&asset) {
            queue.push_back(asset);
        }
    }
}

fn cache_thumbnails(references: &[String], cache_root: &Path) -> Result<Vec<String>, String> {
    let out = cache_root.join("thumbs");
    fs::create_dir_all(&out).map_err(|e| e.to_string())?;
    let mut missing = Vec::new();
    for (index, uri) in references.iter().enumerate() {
        check()?;
        let result = if uri.starts_with("rbxthumb://") {
            cache_rbxthumb(uri, &out)
        } else if is_rbxcdn_url(uri) {
            cache_cdn_image(uri, &out)
        } else {
            Ok(())
        };
        if let Err(error) = result {
            missing.push(format!("Thumbnail {uri}: {error}"));
        }
        item("Collecting thumbnails", uri, index + 1, references.len());
    }
    Ok(missing)
}

fn is_rbxcdn_url(uri: &str) -> bool {
    let rest = uri.strip_prefix("https://").or_else(|| uri.strip_prefix("http://")).unwrap_or("");
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.contains('@') {
        return false;
    }
    let host = authority.split(':').next().unwrap_or("").to_ascii_lowercase();
    host == "rbxcdn.com" || host.ends_with(".rbxcdn.com")
}

fn cache_cdn_image(uri: &str, output: &Path) -> Result<(), String> {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    uri.hash(&mut hasher);
    let key = format!("cdn_{:016x}", hasher.finish());
    let name = format!("{key}.img");
    let target = output.join(&name);
    if target.is_file() {
        return Ok(());
    }
    let source = assets::cache_dir().join("thumbs").join(&name);
    let bytes = match fs::read(&source) {
        Ok(bytes) if !bytes.is_empty() => bytes,
        _ => download_image(uri)?,
    };
    fs::write(target, bytes).map_err(|e| e.to_string())
}

fn download_image(uri: &str) -> Result<Vec<u8>, String> {
    let mut response = rustudio_account::api::agent()
        .get(uri)
        .call()
        .map_err(|e| e.to_string())?;
    if !response.status().is_success() {
        return Err(format!("image HTTP {}", response.status().as_u16()));
    }
    response.body_mut().with_config().limit(8 * 1024 * 1024)
        .read_to_vec().map_err(|e| e.to_string())
}

fn parse_rbxthumb(uri: &str) -> Option<(String, u64, u32, u32)> {
    let rest = uri.strip_prefix("rbxthumb://")?;
    let mut kind = String::new();
    let mut id = 0u64;
    let (mut width, mut height) = (150u32, 150u32);
    for pair in rest.split('&') {
        let (key, value) = pair.split_once('=')?;
        match key {
            "type" => kind = value.to_string(),
            "id" => id = value.parse().ok()?,
            "w" => width = value.parse().unwrap_or(150),
            "h" => height = value.parse().unwrap_or(150),
            _ => {}
        }
    }
    (id != 0 && !kind.is_empty()).then_some((kind, id, width.max(1), height.max(1)))
}

fn cache_rbxthumb(uri: &str, output: &Path) -> Result<(), String> {
    let (kind, id, width, height) = parse_rbxthumb(uri)
        .ok_or_else(|| format!("unsupported thumbnail URI: {uri}"))?;
    let key = format!("{kind}_{id}_{width}x{height}");
    let name = format!("{key}.png");
    let target = output.join(&name);
    if target.is_file() {
        return Ok(());
    }
    let source = assets::cache_dir().join("thumbs").join(&name);
    let bytes = match fs::read(&source) {
        Ok(bytes) if !bytes.is_empty() => bytes,
        _ => download_rbxthumb(&kind, id, width, height)?,
    };
    fs::write(target, bytes).map_err(|e| e.to_string())
}

fn download_rbxthumb(kind: &str, id: u64, width: u32, height: u32) -> Result<Vec<u8>, String> {
    let agent = rustudio_account::api::agent();
    let mut requested_size = format!("{width}x{height}");
    let mut tried_fallback = false;
    for _ in 0..8 {
        check()?;
        let body = serde_json::json!([{
            "requestId": "0",
            "targetId": id,
            "type": kind,
            "size": requested_size,
            "format": "Png",
            "isCircular": false
        }]).to_string();
        let mut response = agent.post(THUMBNAILS_BATCH_URL)
            .header("Content-Type", "application/json")
            .send(body.as_bytes())
            .map_err(|e| e.to_string())?;
        if !response.status().is_success() {
            return Err(format!("thumbnail API HTTP {}", response.status().as_u16()));
        }
        let text = response.body_mut().read_to_string().map_err(|e| e.to_string())?;
        let json: serde_json::Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        let item = json.pointer("/data/0")
            .ok_or_else(|| "thumbnail API returned no data".to_string())?;
        let state = item.get("state").and_then(|v| v.as_str()).unwrap_or("");
        if state == "Pending" {
            thread::sleep(Duration::from_millis(750));
            continue;
        }
        if item.get("errorCode").and_then(|v| v.as_u64()) == Some(3) && !tried_fallback {
            let want = width.max(height);
            let valid: &[u32] = match kind {
                "AvatarHeadShot" | "AvatarBust" => &[48, 60, 75, 100, 110, 150, 180, 352, 420, 720],
                "Avatar" | "Outfit" => &[30, 48, 60, 75, 100, 110, 140, 150, 180, 250, 352, 420, 720],
                _ => &[50, 150, 256, 420, 512],
            };
            let size = valid.iter().copied().find(|v| *v >= want).unwrap_or(*valid.last().unwrap());
            requested_size = format!("{size}x{size}");
            tried_fallback = true;
            continue;
        }
        let url = item.get("imageUrl").and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!(
                "thumbnail state {state}: {}",
                item.get("errorMessage").and_then(|v| v.as_str()).unwrap_or("no image URL")
            ))?;
        return download_image(url);
    }
    Err("thumbnail did not become ready".into())
}

fn write_launchers(root: &Path) -> Result<(), String> {
    #[cfg(windows)]
    {
        let online = r#"@echo off
set "HERE=%~dp0"
set "RUSTUDIO_STUDIO_DIR=%HERE%studio"
set "RUSTUDIO_STUDIO_DOWNLOAD_DIR=%HERE%studio"
set "RUSTUDIO_CONTENT_DIR=%HERE%studio\content"
set "RUSTUDIO_CACHE_DIR=%HERE%cache"
set "RUSTUDIO_OFFLINE="
set "RUSTUDIO_NO_SESSION="
set "RUSTUDIO_NO_STUDIO_FETCH=1"
set "RUSTUDIO_NO_UPDATE_CHECK=1"
"%HERE%rustudio-player.exe" "%HERE%place.rbxl" %*
"#;
        let offline = r#"@echo off
set "HERE=%~dp0"
set "RUSTUDIO_STUDIO_DIR=%HERE%studio"
set "RUSTUDIO_STUDIO_DOWNLOAD_DIR=%HERE%studio"
set "RUSTUDIO_CONTENT_DIR=%HERE%studio\content"
set "RUSTUDIO_CACHE_DIR=%HERE%cache"
set "RUSTUDIO_OFFLINE=1"
set "RUSTUDIO_NO_STUDIO_FETCH=1"
set "RUSTUDIO_NO_SESSION=1"
set "RUSTUDIO_NO_UPDATE_CHECK=1"
"%HERE%rustudio-player.exe" "%HERE%place.rbxl" %*
"#;
        fs::write(root.join("run.cmd"), online).map_err(|e| e.to_string())?;
        fs::write(root.join("run-offline.cmd"), offline).map_err(|e| e.to_string())?;
    }
    #[cfg(not(windows))]
    {
        let online = r#"#!/usr/bin/env bash
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
export RUSTUDIO_STUDIO_DIR="$HERE/studio"
export RUSTUDIO_STUDIO_DOWNLOAD_DIR="$HERE/studio"
export RUSTUDIO_CONTENT_DIR="$HERE/studio/content"
export RUSTUDIO_CACHE_DIR="$HERE/cache"
unset RUSTUDIO_OFFLINE RUSTUDIO_NO_SESSION
export RUSTUDIO_NO_STUDIO_FETCH=1
export RUSTUDIO_NO_UPDATE_CHECK=1
exec "$HERE/rustudio-player" "$HERE/place.rbxl" "$@"
"#;
        let offline = r#"#!/usr/bin/env bash
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
export RUSTUDIO_STUDIO_DIR="$HERE/studio"
export RUSTUDIO_STUDIO_DOWNLOAD_DIR="$HERE/studio"
export RUSTUDIO_CONTENT_DIR="$HERE/studio/content"
export RUSTUDIO_CACHE_DIR="$HERE/cache"
export RUSTUDIO_OFFLINE=1
export RUSTUDIO_NO_STUDIO_FETCH=1
export RUSTUDIO_NO_SESSION=1
export RUSTUDIO_NO_UPDATE_CHECK=1
exec "$HERE/rustudio-player" "$HERE/place.rbxl" "$@"
"#;
        let online_path = root.join("run.sh");
        let offline_path = root.join("run-offline.sh");
        fs::write(&online_path, online).map_err(|e| e.to_string())?;
        fs::write(&offline_path, offline).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let permissions = fs::Permissions::from_mode(0o755);
            fs::set_permissions(&online_path, permissions.clone()).map_err(|e| e.to_string())?;
            fs::set_permissions(&offline_path, permissions).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

fn write_readme(root: &Path, authenticated: bool) -> Result<(), String> {
    let account_note = if authenticated {
        "Build-time asset collection used the Roblox account signed in to Studio."
    } else {
        "No Roblox account was signed in to Studio during build-time asset collection; only public or cached assets could be bundled."
    };
    let (online, offline) = if cfg!(windows) { ("run.cmd", "run-offline.cmd") } else { ("run.sh", "run-offline.sh") };
    let text = format!(
        r#"Standalone rustudio player export

Run {online} to start with online support. When internet is available, the player
can request Roblox assets, avatar descriptions and thumbnails at runtime. It
may restore an account already saved on this computer; no account credentials
are copied into this game folder.

Run {offline} for strict offline play. It uses only the place, bundled Studio
content and bundled cache; it does not restore a Roblox session or request
network assets. Features that need Roblox web services will not work in this
mode unless their data was already bundled.

This bundle contains the place, player, required Studio content and every
statically discovered asset that was successfully retrieved during export.
{account_note}
If MISSING_ASSETS.txt is present, it lists references that could not be
retrieved. The game bundle is still usable, but affected content may be absent.

The exporter scans place properties, literal asset/thumbnail references in
place and bundled Studio Lua scripts, common numeric require/LoadAsset/
GetObjects calls and material texture-pack dependencies. Asset IDs assembled
dynamically at runtime, unknown external web API dependencies and other
runtime-generated references cannot be bundled automatically. Online mode
may retrieve some of these at runtime; offline mode cannot.

This export downloads Roblox-owned content at build time. Do not redistribute
it unless you have the rights and Roblox's terms permit it. Test run-offline
with the network disconnected before distributing an offline build.

Source: https://github.com/lowrezstorage-pixel/rustudio
License: GPL-3.0-only. See LICENSE and CREDITS.md.
"#
    );
    fs::write(root.join("README.txt"), text).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launchers_separate_online_and_offline_modes() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "rustudio-launchers-{}-{nonce}",
            std::process::id()
        ));
        fs::create_dir_all(&root).unwrap();
        write_launchers(&root).unwrap();

        #[cfg(windows)]
        let (online_path, offline_path) = (root.join("run.cmd"), root.join("run-offline.cmd"));
        #[cfg(not(windows))]
        let (online_path, offline_path) = (root.join("run.sh"), root.join("run-offline.sh"));

        let online = fs::read_to_string(online_path).unwrap();
        let offline = fs::read_to_string(offline_path).unwrap();
        assert!(!online.contains("RUSTUDIO_OFFLINE=1"));
        assert!(!online.contains("RUSTUDIO_NO_SESSION=1"));
        assert!(online.contains("RUSTUDIO_NO_SESSION=") || online.contains("unset RUSTUDIO_OFFLINE RUSTUDIO_NO_SESSION"));
        assert!(online.contains("RUSTUDIO_NO_STUDIO_FETCH=1"));
        assert!(offline.contains("RUSTUDIO_OFFLINE=1"));
        assert!(offline.contains("RUSTUDIO_NO_SESSION=1"));
        assert!(offline.contains("RUSTUDIO_NO_STUDIO_FETCH=1"));

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn finds_numeric_require_asset_ids() {
        let source = r#"
            local module = require(12345)
            game:GetService("InsertService"):LoadAsset(67890)
        "#;
        let mut assets = HashSet::new();
        let mut thumbnails = HashSet::new();
        scan_text(source, &mut assets, &mut thumbnails, true);
        assert!(assets.contains(&AssetRef { id: 12345, version: None }));
        assert!(assets.contains(&AssetRef { id: 67890, version: None }));
    }
}
