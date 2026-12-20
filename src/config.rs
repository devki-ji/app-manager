use keyring::Entry;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::fs;
use std::path::{Path, PathBuf};

const KEYRING_SERVICE: &str = "RustTubeManager";
const KEYRING_USER: &str = "license_key";
const SETTINGS_FILE: &str = "settings.json";
const MANAGER_STATE_FILE: &str = "manager_state.json";
const DOT_CONFIG_FILE: &str = ".config";

/// Keys that must never be stored in `.config` (always computed in realtime).
const FORBIDDEN_CONFIG_KEYS: &[&str] = &["device_id", "fallback_device_id", "machine_guid"];

/// Session metadata written to `.config` only after successful license validation.
const VALIDATED_SESSION_KEYS: &[&str] = &[
    "license_key",
    "licence_key",
    "username",
    "email",
    "status",
    "expires_at",
    "uid",
    "verified_at",
    "active_devices",
    "max_devices",
];

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ManagerState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_history_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dark_theme: Option<bool>,
}

/// Snapshot of validated user metadata read from `.config`.
#[derive(Debug, Clone, Default)]
#[allow(dead_code)]
pub struct SavedDotConfig {
    pub main_worker: Option<String>,
    pub version: Option<String>,
    pub license_key: Option<String>,
    pub username: Option<String>,
    pub email: Option<String>,
    pub status: Option<String>,
    pub expires_at: Option<String>,
    pub active_devices: Option<u32>,
    pub max_devices: Option<u32>,
    pub author: Option<String>,
    pub support_email: Option<String>,
}

/// Fields persisted to `.config` after a successful `/v1/license/login` validation.
/// Notice `device_id` is intentionally excluded and must always be read in realtime.
#[derive(Debug, Clone)]
pub struct ValidatedProfile<'a> {
    pub version: &'a str,
    pub license_key: &'a str,
    pub username: Option<&'a str>,
    pub email: &'a str,
    pub status: Option<&'a str>,
    pub expires_at: Option<&'a str>,
    pub uid: Option<&'a str>,
    pub verified_at: Option<&'a str>,
    pub active_devices: Option<u32>,
    pub max_devices: Option<u32>,
}

/// Returns the platform-standard RustTube configuration directory:
/// - Windows: `%APPDATA%\rusttube\RustTube\config`
/// - macOS:   `~/Library/Application Support/com.rusttube.RustTube`
/// - Linux:   `$XDG_CONFIG_HOME/rusttube` (defaults to `~/.config/rusttube`)
pub fn config_dir() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        return std::env::var_os("APPDATA").map(|appdata| {
            PathBuf::from(appdata)
                .join("rusttube")
                .join("RustTube")
                .join("config")
        });
    }

    #[cfg(target_os = "macos")]
    {
        return std::env::var_os("HOME").map(|home| {
            PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join("com.rusttube.RustTube")
        });
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
            let path = PathBuf::from(&xdg);
            if !xdg.is_empty() && path.is_absolute() {
                return Some(path.join("rusttube"));
            }
        }
        std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config").join("rusttube"))
    }
}

pub fn settings_path() -> Option<PathBuf> {
    config_dir().map(|d| d.join(SETTINGS_FILE))
}

pub fn manager_state_path() -> Option<PathBuf> {
    config_dir().map(|d| d.join(MANAGER_STATE_FILE))
}

/// Returns the exact OS-standard `.config` path.
pub fn dot_config_path() -> Option<PathBuf> {
    config_dir().map(|d| d.join(DOT_CONFIG_FILE))
}

/// Returns `true` if the OS-standard `.config` file exists on disk.
pub fn dot_config_exists() -> bool {
    dot_config_path().is_some_and(|p| p.is_file())
}

fn strip_optional_quotes(value: &str) -> &str {
    let v = value.trim();
    if v.len() >= 2
        && ((v.starts_with('"') && v.ends_with('"')) || (v.starts_with('\'') && v.ends_with('\'')))
    {
        &v[1..v.len() - 1]
    } else {
        v
    }
}

fn parse_config_line(line: &str) -> Option<(&str, &str)> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
        return None;
    }
    let (key, val) = trimmed.split_once('=')?;
    let key = key.trim();
    if key.is_empty() {
        return None;
    }
    Some((key, strip_optional_quotes(val)))
}

fn is_forbidden_key(key: &str) -> bool {
    FORBIDDEN_CONFIG_KEYS
        .iter()
        .any(|forbidden| key.eq_ignore_ascii_case(forbidden))
}

/// Normalizes and validates a Remote Server URL (`MAIN_WORKER`).
pub fn normalize_worker_url(raw: &str) -> Result<String, String> {
    let trimmed = strip_optional_quotes(raw).trim_end_matches('/').trim();
    if trimmed.is_empty() {
        return Err("Enter your remote server URL.".to_string());
    }
    if !trimmed.starts_with("https://") {
        return Err("Server URL must start with https://.".to_string());
    }
    let after_scheme = &trimmed["https://".len()..];
    let host = after_scheme.split('/').next().unwrap_or("");
    if host.is_empty() || host.contains(char::is_whitespace) {
        return Err("Enter a valid HTTPS server URL.".to_string());
    }
    if trimmed.contains('\r') || trimmed.contains('\n') {
        return Err("Invalid characters in server URL.".to_string());
    }
    Ok(trimmed.to_string())
}

/// Extracts the display host from a worker URL (e.g., `"my-worker.workers.dev"`).
pub fn extract_server_host(url: &str) -> String {
    let without_scheme = url
        .trim()
        .strip_prefix("https://")
        .or_else(|| url.trim().strip_prefix("http://"))
        .unwrap_or(url.trim());
    without_scheme
        .split('/')
        .next()
        .unwrap_or(without_scheme)
        .to_string()
}

/// Reads all supported key-value pairs from `.config` (ignoring `device_id`).
pub fn load_dot_config() -> SavedDotConfig {
    let Some(path) = dot_config_path() else {
        return SavedDotConfig::default();
    };
    let Ok(raw) = fs::read_to_string(path) else {
        return SavedDotConfig::default();
    };

    let mut cfg = SavedDotConfig::default();
    for line in raw.lines() {
        let Some((key, val)) = parse_config_line(line) else {
            continue;
        };
        if is_forbidden_key(key) || val.is_empty() {
            continue;
        }
        match key.to_ascii_lowercase().as_str() {
            "main_worker" | "worker_url" => cfg.main_worker = Some(val.to_string()),
            "version" | "app_version" => {
                cfg.version = Some(val.trim_start_matches('v').to_string());
            }
            "license_key" | "licence_key" => cfg.license_key = Some(val.to_string()),
            "username" | "name" => cfg.username = Some(val.to_string()),
            "email" => cfg.email = Some(val.to_string()),
            "status" => cfg.status = Some(val.to_string()),
            "expires_at" => cfg.expires_at = Some(val.to_string()),
            "active_devices" => cfg.active_devices = val.parse::<u32>().ok(),
            "max_devices" => cfg.max_devices = val.parse::<u32>().ok(),
            "author" => cfg.author = Some(val.to_string()),
            "support_email" => cfg.support_email = Some(val.to_string()),
            _ => {}
        }
    }

    cfg
}

/// Reads `MAIN_WORKER` from the OS-standard `.config` and validates HTTPS.
pub fn read_main_worker() -> Result<String, String> {
    let Some(path) = dot_config_path() else {
        return Err("Unable to locate .config directory.".to_string());
    };
    if !path.is_file() {
        return Err("Remote server URL is not configured yet.".to_string());
    }
    let raw = fs::read_to_string(path).map_err(|_| "Could not read .config file.".to_string())?;

    let mut found: Option<String> = None;
    for line in raw.lines() {
        let Some((key, val)) = parse_config_line(line) else {
            continue;
        };
        if key.eq_ignore_ascii_case("MAIN_WORKER") {
            if !val.is_empty() {
                found = Some(val.to_string());
            }
            break;
        }
    }

    let raw_url = found.ok_or_else(|| "MAIN_WORKER is missing in .config.".to_string())?;
    normalize_worker_url(&raw_url)
}

/// Validates and saves `MAIN_WORKER = <url>` into the OS-standard `.config` file.
pub fn save_main_worker(raw_url: &str) -> Result<String, String> {
    let normalized = normalize_worker_url(raw_url)?;
    update_dot_config(&[("MAIN_WORKER", &normalized)], &[])?;
    Ok(normalized)
}

/// Updates keys in `.config` while preserving comments, blank lines, ordering, and `MAIN_WORKER`.
/// Explicitly strips any `device_id` entries so device identity is never persisted.
fn update_dot_config(updates: &[(&str, &str)], remove_keys: &[&str]) -> Result<(), String> {
    let target =
        dot_config_path().ok_or_else(|| "Unable to locate .config path.".to_string())?;

    let existing_raw = fs::read_to_string(&target).unwrap_or_default();
    let updated_content = merge_dot_config_text(&existing_raw, updates, remove_keys);

    write_dot_config_to(&target, updated_content.as_bytes())
        .map_err(|_| "Could not save .config file.".to_string())
}

fn merge_dot_config_text(
    existing_raw: &str,
    updates: &[(&str, &str)],
    remove_keys: &[&str],
) -> String {
    let mut seen_keys: Vec<String> = Vec::new();
    let mut out_lines: Vec<String> = Vec::new();

    for line in existing_raw.lines() {
        let Some((key, _)) = parse_config_line(line) else {
            out_lines.push(line.to_string());
            continue;
        };

        // Never persist device_id in .config
        if is_forbidden_key(key) {
            continue;
        }

        // Skip keys explicitly requested for removal
        if remove_keys.iter().any(|r| key.eq_ignore_ascii_case(r)) {
            continue;
        }

        if let Some((target_key, new_val)) = updates
            .iter()
            .find(|(uk, _)| key.eq_ignore_ascii_case(uk))
        {
            if !seen_keys.iter().any(|s| s.eq_ignore_ascii_case(target_key)) {
                let clean_val = sanitize_config_value(new_val);
                if !clean_val.is_empty() {
                    out_lines.push(format!("{key} = {clean_val}"));
                }
                seen_keys.push((*target_key).to_string());
            }
        } else {
            out_lines.push(line.to_string());
        }
    }

    for (target_key, new_val) in updates {
        if is_forbidden_key(target_key) {
            continue;
        }
        let clean_val = sanitize_config_value(new_val);
        if clean_val.is_empty() {
            continue;
        }
        if !seen_keys.iter().any(|s| s.eq_ignore_ascii_case(target_key)) {
            out_lines.push(format!("{target_key} = {clean_val}"));
            seen_keys.push((*target_key).to_string());
        }
    }

    let mut result = out_lines.join("\n");
    if !result.is_empty() {
        result.push('\n');
    }
    result
}

fn sanitize_config_value(value: &str) -> String {
    value
        .chars()
        .filter(|&c| c != '\r' && c != '\n')
        .collect::<String>()
        .trim()
        .to_string()
}

fn write_dot_config_to(path: &Path, bytes: &[u8]) -> Result<(), std::io::Error> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    write_file_safely(path, bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

/// Saves validated license profile fields to `.config` (excluding `device_id`).
pub fn save_validated_to_dot_config(profile: &ValidatedProfile<'_>) -> Result<(), String> {
    let normalized_version = profile.version.trim().trim_start_matches('v');
    let mut updates: Vec<(&str, String)> = Vec::new();
    let mut removes: Vec<&str> = Vec::new();

    if !normalized_version.is_empty() && normalized_version != "0.0.0" {
        updates.push(("version", normalized_version.to_string()));
    }
    updates.push(("license_key", profile.license_key.trim().to_string()));
    updates.push(("email", profile.email.trim().to_string()));

    match profile.username.map(str::trim).filter(|s| !s.is_empty()) {
        Some(name) => updates.push(("username", name.to_string())),
        None => removes.push("username"),
    }
    match profile.status.map(str::trim).filter(|s| !s.is_empty()) {
        Some(status) => updates.push(("status", status.to_string())),
        None => removes.push("status"),
    }
    match profile.expires_at.map(str::trim).filter(|s| !s.is_empty()) {
        Some(exp) => updates.push(("expires_at", exp.to_string())),
        None => updates.push(("expires_at", "Lifetime".to_string())),
    }
    match profile.uid.map(str::trim).filter(|s| !s.is_empty()) {
        Some(uid) => updates.push(("uid", uid.to_string())),
        None => removes.push("uid"),
    }
    match profile.verified_at.map(str::trim).filter(|s| !s.is_empty()) {
        Some(v) => updates.push(("verified_at", v.to_string())),
        None => removes.push("verified_at"),
    }
    match profile.active_devices {
        Some(count) => updates.push(("active_devices", count.to_string())),
        None => removes.push("active_devices"),
    }
    match profile.max_devices {
        Some(count) => updates.push(("max_devices", count.to_string())),
        None => removes.push("max_devices"),
    }

    let borrowed: Vec<(&str, &str)> = updates.iter().map(|(k, v)| (*k, v.as_str())).collect();
    update_dot_config(&borrowed, &removes)
}

/// Updates only the `version` entry inside `.config`, preserving all other keys.
pub fn write_dot_config_version(new_version: &str) -> Result<(), String> {
    let normalized = new_version.trim().trim_start_matches('v');
    if normalized.is_empty() || normalized == "0.0.0" {
        return Ok(());
    }
    update_dot_config(&[("version", normalized)], &[])
}

/// Updates only the `status` entry inside `.config`, preserving all other keys.
pub fn update_dot_config_status(new_status: &str) -> Result<(), String> {
    if !dot_config_exists() {
        return Ok(());
    }
    let normalized = new_status.trim().to_ascii_lowercase();
    if normalized.is_empty() {
        return Ok(());
    }
    update_dot_config(&[("status", &normalized)], &[])
}

/// Removes validated license/user fields from `.config` while preserving `MAIN_WORKER` and `version`.
pub fn clear_validated_from_dot_config() -> Result<(), String> {
    if !dot_config_exists() {
        return Ok(());
    }
    update_dot_config(&[], VALIDATED_SESSION_KEYS)
}

/// Reads `app_version` from `settings.json` in the config directory.
/// Returns `"0.0.0"` if the file or key is missing or unreadable.
pub fn read_installed_version() -> String {
    let Some(path) = settings_path() else {
        return "0.0.0".to_string();
    };
    let Ok(raw) = fs::read_to_string(path) else {
        return "0.0.0".to_string();
    };
    let Ok(value) = serde_json::from_str::<Value>(&raw) else {
        return "0.0.0".to_string();
    };
    let version = value
        .get("app_version")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");

    if version.is_empty() {
        "0.0.0".to_string()
    } else {
        version.trim_start_matches('v').to_string()
    }
}

/// Formats an internal semver string for UI display.
pub fn display_version(version: &str) -> String {
    let clean = version.trim().trim_start_matches('v');
    if clean.is_empty() || clean == "0.0.0" {
        "Not installed".to_string()
    } else {
        format!("v{clean}")
    }
}

/// Updates `app_version` in `settings.json`, preserving all other existing JSON keys.
/// Creates parent directories if they do not exist.
pub fn write_installed_version(new_version: &str) -> Result<(), String> {
    let path = settings_path().ok_or_else(|| "Unable to locate config directory.".to_string())?;
    let parent = path
        .parent()
        .ok_or_else(|| "Invalid settings file path.".to_string())?;

    fs::create_dir_all(parent)
        .map_err(|_| "Could not create RustTube config folder.".to_string())?;

    let mut root_map: Map<String, Value> = match fs::read_to_string(&path) {
        Ok(raw) => serde_json::from_str::<Value>(&raw)
            .ok()
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default(),
        Err(_) => Map::new(),
    };

    let normalized = new_version.trim().trim_start_matches('v');
    root_map.insert(
        "app_version".to_string(),
        Value::String(normalized.to_string()),
    );

    let serialized = serde_json::to_string_pretty(&Value::Object(root_map))
        .map_err(|_| "Failed to serialize settings.json.".to_string())?;

    write_file_safely(&path, serialized.as_bytes())
        .map_err(|_| "Could not update settings.json.".to_string())
}

pub fn load_state() -> ManagerState {
    let Some(path) = manager_state_path() else {
        return ManagerState::default();
    };
    let Ok(raw) = fs::read_to_string(path) else {
        return ManagerState::default();
    };
    serde_json::from_str::<ManagerState>(&raw).unwrap_or_default()
}

pub fn save_state(state: &ManagerState) -> Result<(), String> {
    let path =
        manager_state_path().ok_or_else(|| "Unable to locate config directory.".to_string())?;
    let parent = path
        .parent()
        .ok_or_else(|| "Invalid manager state path.".to_string())?;

    fs::create_dir_all(parent)
        .map_err(|_| "Could not create config directory.".to_string())?;

    let serialized = serde_json::to_string_pretty(state)
        .map_err(|_| "Failed to serialize manager state.".to_string())?;

    write_file_safely(&path, serialized.as_bytes())
        .map_err(|_| "Could not save manager state.".to_string())
}

fn write_file_safely(path: &Path, bytes: &[u8]) -> Result<(), std::io::Error> {
    let tmp_name = format!(
        ".{}.tmp",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("config")
    );
    let tmp_path = path.with_file_name(tmp_name);
    fs::write(&tmp_path, bytes)?;
    match fs::rename(&tmp_path, path) {
        Ok(()) => Ok(()),
        Err(_) => {
            let _ = fs::remove_file(path);
            let res = fs::rename(&tmp_path, path);
            if res.is_err() {
                let _ = fs::remove_file(&tmp_path);
                return fs::write(path, bytes);
            }
            res
        }
    }
}

/// Saves the license key securely in the OS credential store via `keyring`.
pub fn save_license_key(key: &str) -> Result<(), String> {
    let trimmed = key.trim();
    if trimmed.is_empty() {
        return Err("License key cannot be empty.".to_string());
    }
    let entry = Entry::new(KEYRING_SERVICE, KEYRING_USER)
        .map_err(|_| "Could not access OS credential store.".to_string())?;
    entry
        .set_password(trimmed)
        .map_err(|_| "Could not save license key securely.".to_string())
}

/// Retrieves the saved license key from the OS credential store.
pub fn load_license_key() -> Option<String> {
    let entry = Entry::new(KEYRING_SERVICE, KEYRING_USER).ok()?;
    let key = entry.get_password().ok()?;
    let trimmed = key.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// Removes the saved license key from the OS credential store.
pub fn delete_license_key() -> Result<(), String> {
    let entry = Entry::new(KEYRING_SERVICE, KEYRING_USER)
        .map_err(|_| "Could not access OS credential store.".to_string())?;
    match entry.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(_) => Err("Could not remove saved license key.".to_string()),
    }
}
