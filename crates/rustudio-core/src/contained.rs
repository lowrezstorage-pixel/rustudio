//! Append-only, self-contained executable bundles for exported games.
//!
//! The executable contains a normal rustudio-player image followed by a
//! gzip-compressed file table. At startup the player extracts that table to
//! a per-executable cache directory, then opens the bundled place. No sidecar
//! files are needed next to the distributed executable.

#[cfg(not(target_arch = "wasm32"))]
use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions},
    hash::{Hash, Hasher},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Component, Path, PathBuf},
    time::UNIX_EPOCH,
};

#[cfg(not(target_arch = "wasm32"))]
use flate2::{read::GzDecoder, write::GzEncoder, Compression};

#[cfg(not(target_arch = "wasm32"))]
const PAYLOAD_MAGIC: &[u8] = b"RUSTUDIO_CONTAINED_PAYLOAD_V1\0";
#[cfg(not(target_arch = "wasm32"))]
const FOOTER_MAGIC: &[u8] = b"RUSTUDIO_CONTAINED_EXE_V1";
#[cfg(not(target_arch = "wasm32"))]
const MAX_ENTRIES: u64 = 1_000_000;
#[cfg(not(target_arch = "wasm32"))]
const MAX_PATH_BYTES: u32 = 4096;
#[cfg(not(target_arch = "wasm32"))]
const MAX_ENTRY_BYTES: u64 = 8 << 30;
#[cfg(not(target_arch = "wasm32"))]
const MAX_TOTAL_BYTES: u64 = 64 << 30;

/// Build a single executable by copying the player stub and appending the
/// bundle directory. The caller supplies a temporary output path and can
/// atomically rename it once the write succeeds.
#[cfg(not(target_arch = "wasm32"))]
pub fn write_single_file_executable(
    player_stub: &Path,
    bundle_root: &Path,
    output: &Path,
) -> Result<(), String> {
    write_single_file_executable_inner(player_stub, bundle_root, output)
}

#[cfg(not(target_arch = "wasm32"))]
struct RemovePartialOutput(Option<PathBuf>);

#[cfg(not(target_arch = "wasm32"))]
impl Drop for RemovePartialOutput {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = fs::remove_file(path);
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn write_single_file_executable_inner(
    player_stub: &Path,
    bundle_root: &Path,
    output: &Path,
) -> Result<(), String> {
    if !player_stub.is_file() {
        return Err(format!("Player executable not found: {}", player_stub.display()));
    }
    if !bundle_root.is_dir() {
        return Err(format!("Bundle directory not found: {}", bundle_root.display()));
    }
    let entries = collect_entries(bundle_root)?;
    if entries.len() as u64 > MAX_ENTRIES {
        return Err(format!("Bundle contains too many files ({})", entries.len()));
    }

    if let Some(parent) = output.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    let mut out = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(output)
        .map_err(|e| format!("Creating {}: {e}", output.display()))?;
    // The guard is armed only after create_new succeeded, so a pre-existing
    // file is never removed if output creation fails.
    let mut cleanup = RemovePartialOutput(Some(output.to_path_buf()));

    let mut stub = File::open(player_stub)
        .map_err(|e| format!("Opening {}: {e}", player_stub.display()))?;
    io::copy(&mut stub, &mut out)
        .map_err(|e| format!("Copying player executable: {e}"))?;
    let stub_len = out.metadata().map_err(|e| e.to_string())?.len();

    let mut gzip = GzEncoder::new(out, Compression::fast());
    gzip.write_all(PAYLOAD_MAGIC).map_err(|e| e.to_string())?;
    gzip.write_all(&(entries.len() as u64).to_le_bytes()).map_err(|e| e.to_string())?;
    let mut total_bytes = 0u64;

    for (relative, absolute, size) in entries {
        if size > MAX_ENTRY_BYTES {
            return Err(format!("Bundle file is too large: {}", relative.display()));
        }
        total_bytes = total_bytes.checked_add(size).ok_or("Bundle size overflow")?;
        if total_bytes > MAX_TOTAL_BYTES {
            return Err("Bundle is larger than the 64 GiB safety limit".into());
        }
        let name = relative.to_string_lossy().replace('\\', "/");
        let name_bytes = name.as_bytes();
        let name_len: u32 = name_bytes.len().try_into().map_err(|_| "Bundle path is too long")?;
        if name_len == 0 || name_len > MAX_PATH_BYTES {
            return Err(format!("Invalid bundle path: {}", relative.display()));
        }
        gzip.write_all(&name_len.to_le_bytes()).map_err(|e| e.to_string())?;
        gzip.write_all(&size.to_le_bytes()).map_err(|e| e.to_string())?;
        gzip.write_all(name_bytes).map_err(|e| e.to_string())?;

        let mut source = File::open(&absolute)
            .map_err(|e| format!("Opening {}: {e}", absolute.display()))?;
        let copied = io::copy(&mut source, &mut gzip)
            .map_err(|e| format!("Appending {}: {e}", relative.display()))?;
        if copied != size {
            return Err(format!(
                "Bundle file changed while being packed: {} (expected {size} bytes, read {copied})",
                relative.display()
            ));
        }
    }

    let mut out = gzip.finish().map_err(|e| format!("Finishing compressed bundle: {e}"))?;
    let compressed_len = out.metadata().map_err(|e| e.to_string())?.len()
        .checked_sub(stub_len).ok_or("Bundle length underflow")?;
    out.write_all(&compressed_len.to_le_bytes()).map_err(|e| e.to_string())?;
    out.write_all(FOOTER_MAGIC).map_err(|e| e.to_string())?;
    out.sync_all().map_err(|e| format!("Flushing {}: {e}", output.display()))?;

    // Preserve the player's executable permissions on Unix platforms.
    #[cfg(unix)]
    fs::set_permissions(output, fs::metadata(player_stub).map_err(|e| e.to_string())?.permissions())
        .map_err(|e| format!("Setting executable permissions: {e}"))?;

    cleanup.0 = None;
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
fn collect_entries(root: &Path) -> Result<Vec<(PathBuf, PathBuf, u64)>, String> {
    fn walk(
        root: &Path,
        current: &Path,
        out: &mut Vec<(PathBuf, PathBuf, u64)>,
    ) -> Result<(), String> {
        for entry in fs::read_dir(current).map_err(|e| format!("Reading {}: {e}", current.display()))? {
            let entry = entry.map_err(|e| e.to_string())?;
            let kind = entry.file_type().map_err(|e| e.to_string())?;
            let path = entry.path();
            if kind.is_dir() {
                walk(root, &path, out)?;
            } else if kind.is_file() {
                let relative = path.strip_prefix(root)
                    .map_err(|e| format!("Invalid bundle path {}: {e}", path.display()))?
                    .to_path_buf();
                let size = entry.metadata().map_err(|e| e.to_string())?.len();
                out.push((relative, path, size));
            }
            // Symlinks and special files are intentionally not followed.
        }
        Ok(())
    }
    let mut out = Vec::new();
    walk(root, root, &mut out)?;
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

/// If the current executable carries an embedded bundle, safely extract it
/// into a per-executable temp cache and return that directory. Ordinary player
/// binaries return None.
#[cfg(not(target_arch = "wasm32"))]
pub fn extract_current_executable() -> Result<Option<PathBuf>, String> {
    let executable = std::env::current_exe()
        .map_err(|e| format!("Cannot locate the standalone executable: {e}"))?;
    extract_embedded_bundle(&executable)
}

/// Extract an embedded payload from an executable. Public for round-trip tests.
#[cfg(not(target_arch = "wasm32"))]
pub fn extract_embedded_bundle(executable: &Path) -> Result<Option<PathBuf>, String> {
    let mut file = File::open(executable)
        .map_err(|e| format!("Opening {}: {e}", executable.display()))?;
    let file_len = file.metadata().map_err(|e| e.to_string())?.len();
    let footer_len = (8 + FOOTER_MAGIC.len()) as u64;
    if file_len < footer_len {
        return Ok(None);
    }

    file.seek(SeekFrom::End(-(footer_len as i64))).map_err(|e| e.to_string())?;
    let mut len_bytes = [0u8; 8];
    file.read_exact(&mut len_bytes).map_err(|e| e.to_string())?;
    let mut magic = vec![0u8; FOOTER_MAGIC.len()];
    file.read_exact(&mut magic).map_err(|e| e.to_string())?;
    if magic.as_slice() != FOOTER_MAGIC {
        return Ok(None);
    }

    let compressed_len = u64::from_le_bytes(len_bytes);
    let payload_start = file_len.checked_sub(footer_len)
        .and_then(|n| n.checked_sub(compressed_len))
        .ok_or("Invalid embedded bundle length")?;
    if compressed_len == 0 || payload_start == 0 {
        return Err("Invalid embedded bundle offsets".into());
    }

    let root = extraction_root(executable, file_len);
    let marker = root.join(".rustudio-contained-complete");
    if marker.is_file() {
        return Ok(Some(root));
    }

    // Only one process may replace the per-executable extraction cache at a
    // time. Other launches wait for its completion marker instead of racing
    // to delete and rename the same directory.
    let lock_path = root.with_extension("lock");
    let lock_started = std::time::Instant::now();
    let (_lock_file, _lock_cleanup) = loop {
        if marker.is_file() {
            return Ok(Some(root));
        }
        match OpenOptions::new().write(true).create_new(true).open(&lock_path) {
            Ok(file) => break (file, RemovePartialOutput(Some(lock_path.clone()))),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                let stale = fs::metadata(&lock_path)
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|m| m.elapsed().ok())
                    .is_some_and(|age| age > std::time::Duration::from_secs(120));
                if stale {
                    let _ = fs::remove_file(&lock_path);
                    continue;
                }
                if lock_started.elapsed() > std::time::Duration::from_secs(180) {
                    return Err("Timed out waiting for another launch to extract this contained game".into());
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            Err(error) => return Err(format!("Creating extraction lock {}: {error}", lock_path.display())),
        }
    };
    if marker.is_file() {
        return Ok(Some(root));
    }

    let staging = root.with_extension(format!("extracting-{}", std::process::id()));
    let _ = fs::remove_dir_all(&staging);
    fs::create_dir_all(&staging)
        .map_err(|e| format!("Creating extraction folder {}: {e}", staging.display()))?;

    let extracted = (|| {
        file.seek(SeekFrom::Start(payload_start)).map_err(|e| e.to_string())?;
        let bounded = file.take(compressed_len);
        let mut decoder = GzDecoder::new(bounded);

        let mut header = vec![0u8; PAYLOAD_MAGIC.len()];
        decoder.read_exact(&mut header).map_err(|e| format!("Reading bundle header: {e}"))?;
        if header.as_slice() != PAYLOAD_MAGIC {
            return Err("Unrecognized embedded bundle format".to_string());
        }
        let mut count_bytes = [0u8; 8];
        decoder.read_exact(&mut count_bytes).map_err(|e| e.to_string())?;
        let count = u64::from_le_bytes(count_bytes);
        if count > MAX_ENTRIES {
            return Err(format!("Embedded bundle has too many entries ({count})"));
        }

        let mut names = HashSet::new();
        let mut total_bytes = 0u64;
        for _ in 0..count {
            let mut path_len_bytes = [0u8; 4];
            let mut size_bytes = [0u8; 8];
            decoder.read_exact(&mut path_len_bytes).map_err(|e| e.to_string())?;
            decoder.read_exact(&mut size_bytes).map_err(|e| e.to_string())?;
            let path_len = u32::from_le_bytes(path_len_bytes);
            let size = u64::from_le_bytes(size_bytes);
            if path_len == 0 || path_len > MAX_PATH_BYTES || size > MAX_ENTRY_BYTES {
                return Err("Invalid embedded bundle entry size".into());
            }
            total_bytes = total_bytes.checked_add(size).ok_or("Embedded bundle size overflow")?;
            if total_bytes > MAX_TOTAL_BYTES {
                return Err("Embedded bundle exceeds the 64 GiB extraction limit".into());
            }

            let mut path_bytes = vec![0u8; path_len as usize];
            decoder.read_exact(&mut path_bytes).map_err(|e| e.to_string())?;
            let path_text = String::from_utf8(path_bytes)
                .map_err(|e| format!("Bundle path is not UTF-8: {e}"))?;
            if !names.insert(path_text.clone()) {
                return Err(format!("Duplicate embedded bundle path: {path_text}"));
            }
            let relative = safe_relative_path(&path_text)?;
            let output = staging.join(relative);
            let parent = output.parent().ok_or("Embedded file has no parent folder")?;
            fs::create_dir_all(parent)
                .map_err(|e| format!("Creating {}: {e}", parent.display()))?;
            let mut target = File::create(&output)
                .map_err(|e| format!("Creating {}: {e}", output.display()))?;
            let mut bounded_entry = (&mut decoder).take(size);
            let copied = io::copy(&mut bounded_entry, &mut target)
                .map_err(|e| format!("Extracting {}: {e}", output.display()))?;
            if copied != size {
                return Err(format!(
                    "Truncated embedded file {path_text}: expected {size} bytes, got {copied}"
                ));
            }
        }
        let mut extra = [0u8; 1];
        if decoder.read(&mut extra).map_err(|e| e.to_string())? != 0 {
            return Err("Embedded bundle has unexpected trailing data".into());
        }

        // A contained executable must at least carry these paths. The player
        // validates them before it adopts the extracted directory.
        let has_place = staging.join("place.rbxl").is_file()
            || staging.join("place.rbxlx").is_file();
        if !has_place {
            return Err("Embedded bundle is missing place.rbxl or place.rbxlx".into());
        }
        for required in [
            "studio/ExtraContent/scripts/PlayerScripts",
            "studio/content/fonts/families",
            "cache",
        ] {
            if !staging.join(required).exists() {
                return Err(format!("Embedded bundle is missing {required}"));
            }
        }
        fs::write(staging.join(".rustudio-contained-complete"), b"rustudio-contained-v1")
            .map_err(|e| e.to_string())?;
        Ok::<(), String>(())
    })();

    if let Err(error) = extracted {
        let _ = fs::remove_dir_all(&staging);
        return Err(error);
    }

    if root.exists() {
        fs::remove_dir_all(&root)
            .map_err(|e| format!("Removing stale extraction {}: {e}", root.display()))?;
    }
    fs::rename(&staging, &root)
        .map_err(|e| format!("Publishing extracted bundle {}: {e}", root.display()))?;
    Ok(Some(root))
}

#[cfg(not(target_arch = "wasm32"))]
fn safe_relative_path(path: &str) -> Result<PathBuf, String> {
    let p = Path::new(path);
    // Paths in the archive are canonical UTF-8 with forward slashes. Reject
    // Windows separators/drive prefixes even when extracting on Unix.
    if p.as_os_str().is_empty()
        || p.is_absolute()
        || path.contains('\\')
        || path.contains(':')
    {
        return Err(format!("Unsafe embedded bundle path: {path}"));
    }
    let mut clean = PathBuf::new();
    for part in p.components() {
        match part {
            Component::Normal(value) => clean.push(value),
            _ => return Err(format!("Unsafe embedded bundle path: {path}")),
        }
    }
    if clean.as_os_str().is_empty() {
        return Err(format!("Unsafe embedded bundle path: {path}"));
    }
    Ok(clean)
}

#[cfg(not(target_arch = "wasm32"))]
fn extraction_root(executable: &Path, file_len: u64) -> PathBuf {
    use std::hash::Hash;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    executable.to_string_lossy().hash(&mut h);
    file_len.hash(&mut h);
    if let Ok(meta) = fs::metadata(executable) {
        if let Ok(modified) = meta.modified() {
            modified.duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos().hash(&mut h);
        }
    }
    std::env::temp_dir().join(format!("rustudio-contained-{:016x}", h.finish()))
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    #[test]
    fn contained_executable_round_trips_files_and_rejects_plain_player() {
        let nonce = std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("rustudio-contained-test-{}-{nonce}", std::process::id()));
        let bundle = root.join("bundle");
        fs::create_dir_all(bundle.join("studio/ExtraContent/scripts/PlayerScripts")).unwrap();
        fs::create_dir_all(bundle.join("studio/content/fonts/families")).unwrap();
        fs::create_dir_all(bundle.join("cache/assets")).unwrap();
        fs::write(bundle.join("place.rbxl"), b"place bytes").unwrap();
        fs::write(bundle.join("studio/ExtraContent/scripts/PlayerScripts/Runtime.luau"), b"-- player script").unwrap();
        fs::write(bundle.join("cache/assets/123_vlatest.bin"), b"texture bytes").unwrap();
        fs::write(bundle.join("studio/content/fonts/families/font.json"), b"font").unwrap();
        let stub = root.join("player-stub");
        fs::write(&stub, b"player executable stub").unwrap();
        let executable = root.join("game.exe");
        write_single_file_executable(&stub, &bundle, &executable).unwrap();

        assert!(extract_embedded_bundle(&stub).unwrap().is_none());
        let extracted = extract_embedded_bundle(&executable).unwrap().unwrap();
        assert_eq!(fs::read(extracted.join("place.rbxl")).unwrap(), b"place bytes");
        assert_eq!(fs::read(extracted.join("cache/assets/123_vlatest.bin")).unwrap(), b"texture bytes");
        assert_eq!(fs::read(extracted.join("studio/content/fonts/families/font.json")).unwrap(), b"font");

        let _ = fs::remove_dir_all(extraction_root(&executable, fs::metadata(&executable).unwrap().len()));
        let _ = fs::remove_dir_all(root);
    }
}
