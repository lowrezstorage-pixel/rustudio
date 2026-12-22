//! Build-time dependency collector for an offline standalone game export.
//!
//! This binary is intentionally separate from the player. It runs while the
//! exporter still has network access, downloads every statically discoverable
//! Roblox asset, and copies those bytes into the bundle's runtime cache. The
//! contained player uses these files first and requests missing supported
//! Roblox content at runtime when a network connection is available.

use std::{
    collections::{HashSet, VecDeque},
    fs,
    hash::{Hash, Hasher},
    io::Read,
    path::{Path, PathBuf},
    thread,
    time::Duration,
};

use rbx_dom_weak::types::Variant;
use rustudio_core::{
    assets::{self, AssetRef},
    doc::Document,
    texture_pack,
};

const THUMBNAILS_BATCH_URL: &str = "https://thumbnails.roblox.com/v1/batch";

fn main() {
    if let Err(error) = run() {
        eprintln!("offline asset export failed: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let mut args = std::env::args_os().skip(1);
    let place = args.next().map(PathBuf::from)
        .ok_or("usage: rustudio-offline-assets PLACE.rbxl|PLACE.rbxlx CACHE_DIR STUDIO_DIR")?;
    let cache_out = args.next().map(PathBuf::from)
        .ok_or("usage: rustudio-offline-assets PLACE.rbxl|PLACE.rbxlx CACHE_DIR STUDIO_DIR")?;
    let studio_root = args.next().map(PathBuf::from)
        .ok_or("usage: rustudio-offline-assets PLACE.rbxl|PLACE.rbxlx CACHE_DIR STUDIO_DIR")?;
    if args.next().is_some() {
        return Err("too many arguments".into());
    }
    if !place.is_file() {
        return Err(format!("place file does not exist: {}", place.display()));
    }
    if !studio_root.join(".rustudio-studio-version").is_file() {
        return Err(format!(
            "Studio content is not installed at {}; run --install-studio-content first",
            studio_root.display()
        ));
    }

    let doc = Document::open(&place)
        .map_err(|e| format!("could not open {}: {e}", place.display()))?;
    let mut refs: HashSet<AssetRef> =
        assets::collect_document_asset_refs(&doc).into_iter().collect();
    let mut thumbnails = HashSet::<String>::new();

    for instance in doc.dom.descendants() {
        for (name, value) in &instance.properties {
            match value {
                Variant::ContentId(id) => scan_text(id.as_str(), &mut refs, &mut thumbnails, false),
                Variant::Content(content) => {
                    if let Some(uri) = content.as_uri() {
                        scan_text(uri, &mut refs, &mut thumbnails, false);
                    }
                }
                Variant::Font(font) => scan_text(&font.family, &mut refs, &mut thumbnails, false),
                Variant::String(value) => {
                    let source = name.as_str() == "Source"
                        && matches!(instance.class.as_str(), "Script" | "LocalScript" | "ModuleScript");
                    scan_text(value, &mut refs, &mut thumbnails, source);
                }
                _ => {}
            }
        }
    }

    // Built-in Lua files can themselves refer to cloud assets (PlayerModule,
    // character scripts, and other default content). Scan them as well.
    scan_script_tree(&studio_root, &mut refs, &mut thumbnails)?;

    fs::create_dir_all(cache_out.join("assets"))
        .map_err(|e| format!("creating asset cache: {e}"))?;
    fs::create_dir_all(cache_out.join("thumbs"))
        .map_err(|e| format!("creating thumbnail cache: {e}"))?;

    let mut queue: VecDeque<AssetRef> = refs.iter().copied().collect();
    let mut completed = HashSet::<AssetRef>::new();
    let mut missing = Vec::<String>::new();
    let mut asset_count = 0usize;

    while let Some(asset) = queue.pop_front() {
        if !completed.insert(asset) {
            continue;
        }
        match fetch_asset(asset) {
            Ok(bytes) => {
                write_bundled_asset(&cache_out, asset, &bytes)
                    .map_err(|e| format!("writing asset {}: {e}", asset_label(asset)))?;
                asset_count += 1;

                // Roblox material packs point at five more independent assets.
                if let Ok(xml) = std::str::from_utf8(&bytes) {
                    if let Ok(pack) = texture_pack::parse_pack(xml) {
                        for id in [pack.color, pack.normal, pack.roughness, pack.metalness, pack.height]
                            .into_iter().flatten()
                        {
                            let child = AssetRef { id, version: None };
                            if !completed.contains(&child) {
                                queue.push_back(child);
                            }
                        }
                    }
                }

                // Imported RBXM assets can contain their own texture IDs
                // (SurfaceAppearance, MeshPart, Decal, script and Font props).
                add_embedded_asset_dependencies(&bytes, &mut queue, &completed, &mut thumbnails);
            }
            Err(e) => missing.push(format!("Asset {}: {e}", asset_label(asset))),
        }
    }

    let mut thumbnail_count = 0usize;
    for uri in thumbnails {
        let result = if uri.starts_with("rbxthumb://") {
            cache_rbxthumb(&uri, &cache_out)
        } else if is_rbxcdn_url(&uri) {
            cache_cdn_image(&uri, &cache_out)
        } else {
            continue;
        };
        match result {
            Ok(()) => thumbnail_count += 1,
            Err(e) => missing.push(format!("Thumbnail {uri}: {e}")),
        }
    }

    let report_path = cache_out.parent().unwrap_or(&cache_out).join("MISSING_ASSETS.txt");
    if missing.is_empty() {
        let _ = fs::remove_file(&report_path);
    } else {
        let mut report = String::from(
            "Some Roblox assets or thumbnails could not be retrieved while building this game.\n\
            The game bundle was still created; affected content may be unavailable at runtime.\n\n"
        );
        for entry in &missing {
            report.push_str("- ");
            report.push_str(entry);
            report.push('\n');
        }
        fs::write(&report_path, report)
            .map_err(|e| format!("writing missing-asset report {}: {e}", report_path.display()))?;
        eprintln!(
            "Standalone export is continuing: {} asset/thumbnail reference(s) could not be retrieved. See {}",
            missing.len(),
            report_path.display()
        );
    }

    println!(
        "Bundled {asset_count} cloud assets and {thumbnail_count} thumbnails into {} ({} skipped)",
        cache_out.display(),
        missing.len()
    );
    Ok(())
}

fn asset_label(asset: AssetRef) -> String {
    match asset.version {
        Some(version) => format!("{} (version {version})", asset.id),
        None => asset.id.to_string(),
    }
}

fn scan_text(
    text: &str,
    refs: &mut HashSet<AssetRef>,
    thumbnails: &mut HashSet<String>,
    script_source: bool,
) {
    for marker in [
        "rbxassetid://",
        "https://www.roblox.com/asset/?id=",
        "http://www.roblox.com/asset/?id=",
        "https://assetdelivery.roblox.com/v1/asset/?id=",
        "http://assetdelivery.roblox.com/v1/asset/?id=",
        "https://",
        "http://",
        "rbxthumb://",
        "https://tr.rbxcdn.com/",
        "https://t0.rbxcdn.com/",
        "https://www.roblox.com/asset-thumbnail/image?",
    ] {
        let mut offset = 0usize;
        while let Some(found) = text[offset..].find(marker) {
            let start = offset + found;
            let token_start = start;
            let remainder = &text[token_start..];
            let end = remainder
                .find(|c: char| {
                    c.is_whitespace()
                        || matches!(c, '"' | '\'' | '<' | '>' | ')' | ']' | '}' | ',' | ';')
                })
                .unwrap_or(remainder.len());
            let token = remainder[..end].trim_end_matches('.');
            if token.starts_with("rbxthumb://") || is_rbxcdn_url(token) {
                thumbnails.insert(token.to_string());
            }
            if let Some(asset) = assets::asset_ref(token) {
                refs.insert(asset);
            }
            offset = token_start + marker.len();
            if offset >= text.len() {
                break;
            }
        }
    }

    if script_source {
        for call in ["require", "LoadAsset", "GetObjects"] {
            let mut offset = 0usize;
            while let Some(found) = text[offset..].find(call) {
                let after_name = offset + found + call.len();
                let tail = text[after_name..].trim_start();
                if let Some(args) = tail.strip_prefix('(') {
                    let digits: String = args.trim_start()
                        .chars()
                        .take_while(|c| c.is_ascii_digit())
                        .collect();
                    if let Ok(id) = digits.parse::<u64>() {
                        if id != 0 {
                            refs.insert(AssetRef { id, version: None });
                        }
                    }
                }
                offset = after_name;
                if offset >= text.len() {
                    break;
                }
            }
        }
    }
}

/// Asset delivery can return a gzip-wrapped RBXM/RBXMX body. Decode both
/// plain and gzip-wrapped model payloads before inspecting their properties.
fn decode_asset_dom(bytes: &[u8]) -> Option<rbx_dom_weak::WeakDom> {
    if let Ok(dom) = Document::decode(bytes) {
        return Some(dom);
    }
    if !bytes.starts_with(&[0x1f, 0x8b]) {
        return None;
    }
    let mut decoded = Vec::new();
    flate2::read::GzDecoder::new(bytes).read_to_end(&mut decoded).ok()?;
    Document::decode(&decoded).ok()
}

/// Scans downloaded XML wrappers and RBXM/RBXMX model assets for further
/// content references. Binary models must be decoded: their texture IDs are
/// properties in the embedded DOM, not printable strings in the asset bytes.
fn add_embedded_asset_dependencies(
    bytes: &[u8],
    queue: &mut VecDeque<AssetRef>,
    visited: &HashSet<AssetRef>,
    thumbnails: &mut HashSet<String>,
) {
    let mut found = HashSet::<AssetRef>::new();
    if let Ok(text) = std::str::from_utf8(bytes) {
        scan_text(text, &mut found, thumbnails, false);
    }
    if let Some(dom) = decode_asset_dom(bytes) {
        for instance in dom.descendants() {
            for (name, value) in &instance.properties {
                match value {
                    Variant::ContentId(content) => scan_text(content.as_str(), &mut found, thumbnails, false),
                    Variant::Content(content) => {
                        if let Some(uri) = content.as_uri() {
                            scan_text(uri, &mut found, thumbnails, false);
                        }
                    }
                    Variant::Font(font) => scan_text(&font.family, &mut found, thumbnails, false),
                    Variant::String(text) => {
                        let script = name.as_str() == "Source"
                            && matches!(instance.class.as_str(), "Script" | "LocalScript" | "ModuleScript");
                        scan_text(text, &mut found, thumbnails, script);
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

fn scan_script_tree(
    root: &Path,
    refs: &mut HashSet<AssetRef>,
    thumbnails: &mut HashSet<String>,
) -> Result<(), String> {
    let entries = fs::read_dir(root)
        .map_err(|e| format!("reading Studio content {}: {e}", root.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path();
        let kind = entry.file_type().map_err(|e| e.to_string())?;
        if kind.is_dir() {
            scan_script_tree(&path, refs, thumbnails)?;
        } else if kind.is_file()
            && path.extension().and_then(|s| s.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("lua") || ext.eq_ignore_ascii_case("luau"))
        {
            let source = fs::read_to_string(&path)
                .map_err(|e| format!("reading {}: {e}", path.display()))?;
            scan_text(&source, refs, thumbnails, true);
        }
    }
    Ok(())
}

fn fetch_asset(asset: AssetRef) -> Result<Vec<u8>, String> {
    let cached = assets::cache_path(asset);
    if let Ok(bytes) = fs::read(&cached) {
        if !bytes.is_empty() {
            return Ok(bytes);
        }
    }

    if asset.version.is_none() {
        return assets::public_cached(asset.id)
            .map(|bytes| (*bytes).clone())
            .map_err(|e| e.to_string());
    }

    let mut locations = rustudio_account::api::public_asset_batch(&[(asset.id, asset.version)])
        .map_err(|e| e.to_string())?;
    let location = locations.pop()
        .ok_or_else(|| format!("asset {} had no CDN location", asset_label(asset)))?
        .map_err(|e| e.to_string())?;
    let bytes = rustudio_account::api::public_download_location(asset.id, &location)
        .map_err(|e| e.to_string())?;

    if let Some(parent) = cached.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    fs::write(&cached, &bytes).map_err(|e| e.to_string())?;
    Ok(bytes)
}

fn write_bundled_asset(cache_out: &Path, asset: AssetRef, bytes: &[u8]) -> Result<(), String> {
    let version = asset.version.map(|v| v.to_string()).unwrap_or_else(|| "latest".into());
    let path = cache_out.join("assets").join(format!("{}_v{version}.bin", asset.id));
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    fs::write(path, bytes).map_err(|e| e.to_string())
}

fn is_rbxcdn_url(uri: &str) -> bool {
    let rest = uri.strip_prefix("https://").or_else(|| uri.strip_prefix("http://")).unwrap_or("");
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = authority.split(':').next().unwrap_or("").to_ascii_lowercase();
    host == "rbxcdn.com" || host.ends_with(".rbxcdn.com")
}

fn cache_cdn_image(uri: &str, cache_out: &Path) -> Result<(), String> {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    uri.hash(&mut hasher);
    let key = format!("cdn_{:016x}", hasher.finish());
    let name = format!("{key}.img");
    let source = assets::cache_dir().join("thumbs").join(&name);
    let target = cache_out.join("thumbs").join(&name);
    if target.is_file() {
        return Ok(());
    }

    let bytes = match fs::read(&source) {
        Ok(bytes) if !bytes.is_empty() => bytes,
        _ => {
            let mut response = rustudio_account::api::agent()
                .get(uri)
                .call()
                .map_err(|e| e.to_string())?;
            if !response.status().is_success() {
                return Err(format!("HTTP {}", response.status().as_u16()));
            }
            response.body_mut().with_config().limit(8 * 1024 * 1024)
                .read_to_vec().map_err(|e| e.to_string())?
        }
    };
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    fs::write(target, bytes).map_err(|e| e.to_string())
}

fn parse_rbxthumb(uri: &str) -> Option<(String, u64, u32, u32)> {
    let rest = uri.strip_prefix("rbxthumb://")?;
    let mut kind = String::new();
    let mut id = 0u64;
    let (mut width, mut height) = (150u32, 150u32);
    for item in rest.split('&') {
        let (key, value) = item.split_once('=')?;
        match key {
            "type" => kind = value.to_string(),
            "id" => id = value.parse().ok()?,
            "w" => width = value.parse().unwrap_or(150),
            "h" => height = value.parse().unwrap_or(150),
            _ => {}
        }
    }
    if kind.is_empty() || id == 0 {
        return None;
    }
    Some((kind, id, width.max(1), height.max(1)))
}

fn cache_rbxthumb(uri: &str, cache_out: &Path) -> Result<(), String> {
    let (kind, id, width, height) = parse_rbxthumb(uri)
        .ok_or_else(|| "only rbxthumb URIs with a numeric id can be bundled".to_string())?;
    let key = format!("{kind}_{id}_{width}x{height}");
    let name = format!("{key}.png");
    let source = assets::cache_dir().join("thumbs").join(&name);
    let target = cache_out.join("thumbs").join(&name);
    if target.is_file() {
        return Ok(());
    }

    let bytes = match fs::read(&source) {
        Ok(bytes) if !bytes.is_empty() => bytes,
        _ => download_rbxthumb(&kind, id, width, height)?,
    };
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    fs::write(target, bytes).map_err(|e| e.to_string())
}

fn download_rbxthumb(kind: &str, id: u64, width: u32, height: u32) -> Result<Vec<u8>, String> {
    let agent = rustudio_account::api::agent();
    let mut requested_size = format!("{width}x{height}");
    let mut tried_fallback = false;
    for _ in 0..8 {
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
            let size = valid.iter().copied().find(|v| *v >= want)
                .unwrap_or(*valid.last().unwrap());
            requested_size = format!("{size}x{size}");
            tried_fallback = true;
            continue;
        }
        let url = item.get("imageUrl").and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("thumbnail state {state}: {}", item.get("errorMessage").and_then(|v| v.as_str()).unwrap_or("no image URL")))?;
        let mut image = agent.get(url).call().map_err(|e| e.to_string())?;
        if !image.status().is_success() {
            return Err(format!("thumbnail image HTTP {}", image.status().as_u16()));
        }
        return image.body_mut().with_config().limit(8 * 1024 * 1024)
            .read_to_vec().map_err(|e| e.to_string());
    }
    Err("thumbnail did not become ready".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scans_literal_and_numeric_script_asset_references() {
        let source = r#"
            local a = "rbxassetid://12345"
            local b = require(67890)
            game:GetService("InsertService"):LoadAsset(13579)
        "#;
        let mut refs = HashSet::new();
        let mut thumbs = HashSet::new();
        scan_text(source, &mut refs, &mut thumbs, true);
        assert!(refs.contains(&AssetRef { id: 12345, version: None }));
        assert!(refs.contains(&AssetRef { id: 67890, version: None }));
        assert!(refs.contains(&AssetRef { id: 13579, version: None }));
    }
}
