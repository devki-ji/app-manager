use sha2::{Digest, Sha256};

#[cfg(target_os = "windows")]
pub const PLATFORM: &str = "windows-x64";

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub const PLATFORM: &str = "macos-arm64";

#[cfg(all(target_os = "macos", not(target_arch = "aarch64")))]
pub const PLATFORM: &str = "macos-x64";

#[cfg(all(
    not(any(target_os = "windows", target_os = "macos")),
    target_arch = "aarch64"
))]
pub const PLATFORM: &str = "linux-arm64";

#[cfg(all(
    not(any(target_os = "windows", target_os = "macos")),
    not(target_arch = "aarch64")
))]
pub const PLATFORM: &str = "linux-x64";

/// Always computes `device_id` in realtime from the host system—never stored in `.config`
/// or `manager_state.json`.
///
/// On Windows, hashes `HKLM\SOFTWARE\Microsoft\Cryptography\MachineGuid` with SHA-256 and
/// truncates to 32 hex chars. On macOS/Linux (or if registry lookup is unavailable), derives
/// a deterministic realtime hash from basic host environment variables.
pub fn get_device_id() -> String {
    if let Some(guid) = read_machine_guid() {
        let trimmed = guid.trim();
        if !trimmed.is_empty() {
            return sha256_prefix_32(trimmed);
        }
    }

    let host = get_device_name();
    let user = std::env::var("USERNAME")
        .or_else(|_| std::env::var("USER"))
        .unwrap_or_else(|_| "unknown".to_string());
    let arch = std::env::consts::ARCH;
    let os = std::env::consts::OS;
    let fallback_seed = format!("{os}|{arch}|{host}|{user}");
    sha256_prefix_32(&fallback_seed)
}

fn sha256_prefix_32(input: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    hex::encode(hasher.finalize()).chars().take(32).collect()
}

/// Returns strictly basic OS edition and architecture (e.g., `"Windows 11 (x64)"`, `"macOS (arm64)"`, `"Linux (x64)"`).
pub fn get_os_info() -> String {
    #[cfg(target_os = "windows")]
    {
        let build = read_windows_build_number().unwrap_or(0);
        if build >= 22000 {
            "Windows 11 (x64)".to_string()
        } else {
            "Windows 10 (x64)".to_string()
        }
    }

    #[cfg(target_os = "macos")]
    {
        let arch = if cfg!(target_arch = "aarch64") {
            "arm64"
        } else {
            "x64"
        };
        format!("macOS ({arch})")
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        let arch = if cfg!(target_arch = "aarch64") {
            "arm64"
        } else {
            "x64"
        };
        format!("Linux ({arch})")
    }
}

/// Reads the device hostname (`COMPUTERNAME` on Windows, `HOSTNAME` fallback on Unix).
pub fn get_device_name() -> String {
    if let Ok(name) = std::env::var("COMPUTERNAME") {
        let trimmed = name.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }

    #[cfg(not(target_os = "windows"))]
    if let Ok(name) = std::env::var("HOSTNAME") {
        let trimmed = name.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }

    #[cfg(target_os = "windows")]
    {
        "Windows-PC".to_string()
    }
    #[cfg(target_os = "macos")]
    {
        "Mac".to_string()
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        "Linux-PC".to_string()
    }
}

#[cfg(target_os = "windows")]
fn read_machine_guid() -> Option<String> {
    use winreg::enums::HKEY_LOCAL_MACHINE;
    use winreg::RegKey;

    let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);
    let crypto_key = hklm.open_subkey("SOFTWARE\\Microsoft\\Cryptography").ok()?;
    crypto_key.get_value::<String, _>("MachineGuid").ok()
}

#[cfg(not(target_os = "windows"))]
fn read_machine_guid() -> Option<String> {
    None
}

#[cfg(target_os = "windows")]
fn read_windows_build_number() -> Option<u32> {
    use winreg::enums::HKEY_LOCAL_MACHINE;
    use winreg::RegKey;

    let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);
    let nt_key = hklm
        .open_subkey("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion")
        .ok()?;
    let build_str: String = nt_key.get_value("CurrentBuildNumber").ok()?;
    build_str.trim().parse::<u32>().ok()
}
