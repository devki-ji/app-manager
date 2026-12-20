use crate::api::{self, UpdatePayload};
use crate::config;
use crate::system;
use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use reqwest::blocking::Client;
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{self, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;
use uuid::Uuid;
use zip::ZipArchive;

const MAX_DOWNLOAD_BYTES: u64 = 1024 * 1024 * 1024; // 1 GiB safety cap
const MAX_ENCRYPTED_BYTES: u64 = 512 * 1024 * 1024; // 512 MiB in-memory GCM cap
const CHUNK_SIZE: usize = 64 * 1024;
const GCM_NONCE_LEN: usize = 12;
const GCM_TAG_LEN: usize = 16;

/// Deletes temporary files automatically when dropped (on both success and error).
struct TempFileGuard {
    paths: Vec<PathBuf>,
}

impl TempFileGuard {
    fn new() -> Self {
        Self { paths: Vec::new() }
    }

    fn track(&mut self, path: PathBuf) {
        self.paths.push(path);
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        for path in &self.paths {
            let _ = fs::remove_file(path);
        }
    }
}

/// Downloads, optionally AES-256-GCM decrypts, verifies SHA-256, extracts, updates
/// `settings.json`, and reports completion to the server.
///
/// Returns `Ok(completion_reported)` where `false` indicates files installed cleanly
/// but the completion ping was deferred (saved in `pending_history_id`) due to network error.
pub fn download_and_install<F>(
    payload: &UpdatePayload,
    target_version: &str,
    history_id: &str,
    licence_key: &str,
    device_id: &str,
    on_progress: F,
) -> Result<bool, String>
where
    F: Fn(f32, &str),
{
    let download_url = payload.download_url.trim();
    if !download_url.starts_with("https://") {
        return Err("Update URL must use HTTPS.".to_string());
    }

    let expected_sha = payload.sha256.trim().to_ascii_lowercase();
    let expected_digest = hex::decode(&expected_sha)
        .ok()
        .filter(|bytes| bytes.len() == 32)
        .ok_or_else(|| "Update checksum metadata is invalid.".to_string())?;

    let temp_dir = std::env::temp_dir();
    let job_id = Uuid::new_v4();
    let mut cleanup = TempFileGuard::new();

    let downloaded_path = temp_dir.join(format!("rusttube_dl_{job_id}.part"));
    cleanup.track(downloaded_path.clone());

    // Step 1: Stream download to temporary file
    on_progress(0.02, "Downloading update...");
    stream_download(
        download_url,
        &downloaded_path,
        payload.size_bytes,
        |fraction| {
            let scaled = 0.02 + fraction.clamp(0.0, 1.0) * 0.72;
            on_progress(scaled, "Downloading update...");
        },
    )?;

    // Step 2: Optional AES-256-GCM decryption (12-byte nonce prefix + ciphertext + tag)
    let zip_path = if let Some(b64_key) = payload
        .decryption_key
        .as_deref()
        .map(str::trim)
        .filter(|k| !k.is_empty())
    {
        on_progress(0.76, "Decrypting package...");
        let decrypted_path = temp_dir.join(format!("rusttube_dec_{job_id}.zip"));
        cleanup.track(decrypted_path.clone());
        decrypt_file_aes256_gcm(&downloaded_path, &decrypted_path, b64_key)?;
        decrypted_path
    } else {
        downloaded_path.clone()
    };

    // Step 3: Verify SHA-256 of the final .zip
    on_progress(0.83, "Verifying integrity...");
    let actual_digest = compute_sha256_bytes(&zip_path)?;
    if !constant_time_eq(&actual_digest, &expected_digest) {
        return Err("Integrity check failed. Update was aborted.".to_string());
    }

    // Step 4: Determine target install directory and extract safely
    let install_dir = resolve_install_dir()?;
    fs::create_dir_all(&install_dir)
        .map_err(|_| "Could not create RustTube install directory.".to_string())?;
    let canonical_install = fs::canonicalize(&install_dir)
        .map_err(|_| "Could not access RustTube install directory.".to_string())?;

    on_progress(0.86, "Extracting files...");
    extract_zip(&zip_path, &canonical_install, |fraction| {
        let scaled = 0.86 + fraction.clamp(0.0, 1.0) * 0.11;
        on_progress(scaled, "Extracting files...");
    })?;

    // Step 5: Persist installed version in settings.json and .config, then notify server
    on_progress(0.98, "Finalizing...");
    config::write_installed_version(target_version)?;
    let _ = config::write_dot_config_version(target_version);

    let normalized_version = target_version.trim().trim_start_matches('v');
    let completion_reported = if !history_id.trim().is_empty() {
        match api::complete_update(
            licence_key,
            history_id,
            device_id,
            system::PLATFORM,
            normalized_version,
        ) {
            Ok(()) => {
                let mut state = config::load_state();
                if state.pending_history_id.is_some() {
                    state.pending_history_id = None;
                    let _ = config::save_state(&state);
                }
                true
            }
            Err(_) => {
                let mut state = config::load_state();
                state.pending_history_id = Some(history_id.to_string());
                let _ = config::save_state(&state);
                false
            }
        }
    } else {
        true
    };

    on_progress(1.0, "Update installed");
    Ok(completion_reported)
}

fn stream_download<F>(
    url: &str,
    dest: &Path,
    hint_size: Option<u64>,
    on_fraction: F,
) -> Result<(), String>
where
    F: Fn(f32),
{
    let client = Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(600))
        .build()
        .map_err(|_| "Failed to initialize download client.".to_string())?;

    let mut response = client
        .get(url)
        .send()
        .map_err(|_| "Could not download update package. Check your connection.".to_string())?;

    if !response.status().is_success() {
        return Err(format!(
            "Download failed (HTTP {}).",
            response.status().as_u16()
        ));
    }

    let total_size = response
        .content_length()
        .filter(|&len| len > 0)
        .or_else(|| hint_size.filter(|&len| len > 0));

    if let Some(len) = total_size {
        if len > MAX_DOWNLOAD_BYTES {
            return Err("Update package exceeds maximum allowed size.".to_string());
        }
    }

    let mut file = File::create(dest)
        .map_err(|_| "Could not create temporary download file.".to_string())?;

    let mut buf = vec![0u8; CHUNK_SIZE];
    let mut downloaded: u64 = 0;

    loop {
        let read = response
            .read(&mut buf)
            .map_err(|_| "Download interrupted. Please try again.".to_string())?;
        if read == 0 {
            break;
        }
        downloaded = downloaded.saturating_add(read as u64);
        if downloaded > MAX_DOWNLOAD_BYTES {
            return Err("Update package exceeds maximum allowed size.".to_string());
        }
        file.write_all(&buf[..read])
            .map_err(|_| "Failed while saving downloaded update.".to_string())?;

        if let Some(total) = total_size {
            on_fraction((downloaded as f32) / (total as f32));
        }
    }

    file.flush()
        .map_err(|_| "Failed to finalize downloaded file.".to_string())?;

    if downloaded == 0 {
        return Err("Downloaded update package was empty.".to_string());
    }

    on_fraction(1.0);
    Ok(())
}

fn decrypt_file_aes256_gcm(src: &Path, dest: &Path, base64_key: &str) -> Result<(), String> {
    let key_bytes = BASE64_STANDARD
        .decode(base64_key)
        .map_err(|_| "Invalid update decryption key.".to_string())?;
    if key_bytes.len() != 32 {
        return Err("Update decryption key must be 256-bit.".to_string());
    }

    let meta = fs::metadata(src)
        .map_err(|_| "Could not read downloaded package metadata.".to_string())?;
    if meta.len() > MAX_ENCRYPTED_BYTES {
        return Err("Encrypted update package is too large to decrypt.".to_string());
    }
    if meta.len() < (GCM_NONCE_LEN + GCM_TAG_LEN) as u64 {
        return Err("Encrypted update package is corrupted.".to_string());
    }

    let encrypted = fs::read(src)
        .map_err(|_| "Could not read downloaded update package.".to_string())?;

    let (nonce_bytes, ciphertext) = encrypted.split_at(GCM_NONCE_LEN);
    let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(&key_bytes));
    let nonce = Nonce::from_slice(nonce_bytes);

    let plaintext = cipher
        .decrypt(nonce, ciphertext)
        .map_err(|_| "Failed to decrypt update package.".to_string())?;

    fs::write(dest, plaintext)
        .map_err(|_| "Could not write decrypted update archive.".to_string())
}

fn compute_sha256_bytes(path: &Path) -> Result<Vec<u8>, String> {
    let file =
        File::open(path).map_err(|_| "Could not open update package for verification.".to_string())?;
    let mut reader = BufReader::new(file);
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; CHUNK_SIZE];

    loop {
        let read = reader
            .read(&mut buf)
            .map_err(|_| "Failed while verifying update checksum.".to_string())?;
        if read == 0 {
            break;
        }
        hasher.update(&buf[..read]);
    }

    Ok(hasher.finalize().to_vec())
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff: u8 = 0;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Uses the manager executable's directory if `RustTube.exe` sits alongside it,
/// otherwise falls back to `%LOCALAPPDATA%\RustTube`.
fn resolve_install_dir() -> Result<PathBuf, String> {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf));

    if let Some(ref dir) = exe_dir {
        if contains_rusttube_exe(dir) {
            return Ok(dir.clone());
        }
    }

    if let Some(local_appdata) = std::env::var_os("LOCALAPPDATA") {
        return Ok(PathBuf::from(local_appdata).join("RustTube"));
    }

    exe_dir.ok_or_else(|| "Could not determine RustTube install directory.".to_string())
}

fn contains_rusttube_exe(dir: &Path) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        if let Some(name) = entry.file_name().to_str() {
            if name.eq_ignore_ascii_case("RustTube.exe") {
                return true;
            }
        }
    }
    false
}

fn extract_zip<F>(zip_path: &Path, install_dir: &Path, on_fraction: F) -> Result<(), String>
where
    F: Fn(f32),
{
    let file =
        File::open(zip_path).map_err(|_| "Could not open update archive.".to_string())?;
    let mut archive =
        ZipArchive::new(file).map_err(|_| "Update archive is invalid or corrupted.".to_string())?;

    let total = archive.len();
    for i in 0..total {
        let mut entry = archive
            .by_index(i)
            .map_err(|_| "Failed to read entry inside update archive.".to_string())?;

        // Skip symlinks for safety
        if let Some(mode) = entry.unix_mode() {
            if (mode & 0o170000) == 0o120000 {
                continue;
            }
        }

        // Prevent Zip Slip / path traversal
        let Some(relative_path) = entry.enclosed_name() else {
            continue;
        };
        let out_path = install_dir.join(&relative_path);

        if entry.is_dir() {
            fs::create_dir_all(&out_path).map_err(map_extract_io_error)?;
            ensure_inside(install_dir, &out_path)?;
        } else {
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent).map_err(map_extract_io_error)?;
                ensure_inside(install_dir, parent)?;
            }

            let mut out_file = File::create(&out_path).map_err(map_extract_io_error)?;
            io::copy(&mut entry, &mut out_file).map_err(map_extract_io_error)?;
            out_file.flush().map_err(map_extract_io_error)?;
        }

        if total > 0 {
            on_fraction(((i + 1) as f32) / (total as f32));
        }
    }

    Ok(())
}

fn ensure_inside(base_dir: &Path, target: &Path) -> Result<(), String> {
    let canonical_target = fs::canonicalize(target)
        .map_err(|_| "Failed to verify extracted file path.".to_string())?;
    if !canonical_target.starts_with(base_dir) {
        return Err("Unsafe file path detected in update archive.".to_string());
    }
    Ok(())
}

fn map_extract_io_error(err: io::Error) -> String {
    // Windows ERROR_SHARING_VIOLATION (32) and ERROR_LOCK_VIOLATION (33)
    if matches!(err.raw_os_error(), Some(32) | Some(33))
        || err.kind() == io::ErrorKind::PermissionDenied
    {
        "Close RustTube before installing the update.".to_string()
    } else {
        "Failed to extract update files.".to_string()
    }
}
