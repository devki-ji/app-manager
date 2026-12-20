use crate::config;
use reqwest::blocking::Client;
use reqwest::header::{HeaderMap, HeaderValue, AUTHORIZATION, CONTENT_TYPE};
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use std::time::Duration;

#[derive(Debug, Clone)]
pub enum ApiError {
    Pending(String),
    StatusChanged { status: String, message: String },
    AlreadyActive(String),
    Offline(String),
    Message(String),
}

impl ApiError {
    pub fn display_message(&self) -> &str {
        match self {
            ApiError::Pending(m)
            | ApiError::AlreadyActive(m)
            | ApiError::Offline(m)
            | ApiError::Message(m) => m.as_str(),
            ApiError::StatusChanged { message, .. } => message.as_str(),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct RegisterRequest<'a> {
    pub name: &'a str,
    pub email: &'a str,
    pub licence_key: &'a str,
    pub device_id: &'a str,
    pub device_name: &'a str,
    pub platform: &'a str,
    pub current_version: &'a str,
}

#[derive(Debug, Clone, Deserialize)]
#[allow(dead_code)]
pub struct RegisterResponse {
    #[serde(default)]
    pub registered: bool,
    #[serde(default)]
    pub uid: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub message: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct LoginRequest<'a> {
    pub email: &'a str,
    pub device_id: &'a str,
    pub device_name: &'a str,
    pub platform: &'a str,
    pub current_version: &'a str,
}

#[derive(Debug, Clone, Deserialize)]
#[allow(dead_code)]
pub struct LoginResponse {
    #[serde(default)]
    pub activated: bool,
    #[serde(default)]
    pub uid: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub expires_at: Option<String>,
    #[serde(default)]
    pub device_id: Option<String>,
    #[serde(default)]
    pub active_devices: Option<u32>,
    #[serde(default)]
    pub max_devices: Option<u32>,
    #[serde(default)]
    pub verified_at: Option<String>,
}

#[derive(Debug, Serialize)]
struct DeactivateRequest<'a> {
    device_id: &'a str,
}

#[derive(Debug, Serialize)]
struct UpdateCheckRequest<'a> {
    platform: &'a str,
    current_version: &'a str,
    device_id: &'a str,
    os_info: &'a str,
}

#[derive(Debug, Clone, Deserialize)]
pub struct UpdateCheckResponse {
    #[serde(default)]
    pub update_available: bool,
    #[serde(default)]
    pub history_id: Option<String>,
    #[serde(default, alias = "latest_version")]
    pub version: Option<String>,
    #[serde(default, alias = "release_notes")]
    pub notes: Option<serde_json::Value>,
    #[serde(default)]
    pub release: Option<serde_json::Value>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub data: Option<UpdatePayload>,
}

#[derive(Debug, Clone, Deserialize)]
#[allow(dead_code)]
pub struct UpdatePayload {
    #[serde(default)]
    pub provider: Option<String>,
    pub download_url: String,
    pub sha256: String,
    #[serde(default)]
    pub decryption_key: Option<String>,
    #[serde(default)]
    pub size_bytes: Option<u64>,
}

#[derive(Debug, Serialize)]
struct UpdateCompleteRequest<'a> {
    history_id: &'a str,
    device_id: &'a str,
    platform: &'a str,
    installed_version: &'a str,
}

#[derive(Debug, Deserialize)]
struct ErrorBody {
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    active_devices: Option<u32>,
    #[serde(default)]
    max_devices: Option<u32>,
}

fn build_client() -> Result<Client, ApiError> {
    Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(25))
        .build()
        .map_err(|_| ApiError::Message("Failed to initialize network client.".to_string()))
}

fn endpoint(path: &str) -> Result<String, ApiError> {
    let base = config::read_main_worker().map_err(ApiError::Message)?;
    Ok(format!("{base}{path}"))
}

fn auth_headers(licence_key: &str) -> Result<HeaderMap, ApiError> {
    let mut headers = HeaderMap::new();
    let bearer = format!("Bearer {}", licence_key.trim());
    let auth_val = HeaderValue::from_str(&bearer)
        .map_err(|_| ApiError::Message("Invalid license key format.".to_string()))?;
    headers.insert(AUTHORIZATION, auth_val);
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    Ok(headers)
}

fn map_transport_err(err: reqwest::Error) -> ApiError {
    if err.is_connect() || err.is_timeout() {
        ApiError::Offline("Unable to reach server. Check your internet connection.".to_string())
    } else {
        ApiError::Message("Network request failed. Please try again.".to_string())
    }
}

fn parse_error_body(text: &str) -> ErrorBody {
    serde_json::from_str::<ErrorBody>(text).unwrap_or(ErrorBody {
        error: None,
        status: None,
        message: None,
        active_devices: None,
        max_devices: None,
    })
}

/// Extracts a normalized account status and fallback message from an API error body.
/// Checks explicit `status` first, then `error` code (handling both UK and US spellings).
fn detect_account_status(err_body: &ErrorBody) -> Option<(&'static str, &'static str)> {
    if let Some(s) = err_body.status.as_deref() {
        match s.trim().to_ascii_lowercase().as_str() {
            "pending" => return Some(("pending", "Awaiting admin approval.")),
            "suspended" => return Some(("suspended", "Account is suspended. Contact support.")),
            "rejected" => return Some(("rejected", "Registration was rejected.")),
            "revoked" => return Some(("revoked", "License has been revoked.")),
            "expired" => return Some(("expired", "License has expired.")),
            "inactive" => return Some(("inactive", "License is not active.")),
            _ => {}
        }
    }

    if let Some(e) = err_body.error.as_deref() {
        match e.trim().to_ascii_lowercase().as_str() {
            "verification_pending" => return Some(("pending", "Awaiting admin approval.")),
            "licence_suspended" | "license_suspended" | "account_suspended" | "suspended" => {
                return Some(("suspended", "Account is suspended. Contact support."));
            }
            "licence_rejected" | "license_rejected" | "account_rejected" | "rejected" => {
                return Some(("rejected", "Registration was rejected."));
            }
            "licence_revoked" | "license_revoked" | "account_revoked" | "revoked" => {
                return Some(("revoked", "License has been revoked."));
            }
            "licence_expired" | "license_expired" | "expired" => {
                return Some(("expired", "License has expired."));
            }
            "licence_not_active" | "license_not_active" | "account_inactive" | "inactive" => {
                return Some(("inactive", "License is not active."));
            }
            _ => {}
        }
    }

    None
}

fn status_to_api_error(status_key: &'static str, fallback: &'static str, server_msg: Option<String>) -> ApiError {
    let message = server_msg
        .map(|m| m.trim().to_string())
        .filter(|m| !m.is_empty())
        .unwrap_or_else(|| fallback.to_string());
    if status_key == "pending" {
        ApiError::Pending(message)
    } else {
        ApiError::StatusChanged {
            status: status_key.to_string(),
            message,
        }
    }
}

/// POST /v1/license/register
pub fn register(req: &RegisterRequest<'_>) -> Result<RegisterResponse, ApiError> {
    let client = build_client()?;
    let url = endpoint("/v1/license/register")?;

    let resp = client
        .post(url)
        .json(req)
        .send()
        .map_err(map_transport_err)?;

    let status = resp.status();
    let body_text = resp.text().unwrap_or_default();

    if status == StatusCode::ACCEPTED || status.is_success() {
        let parsed = serde_json::from_str::<RegisterResponse>(&body_text)
            .map_err(|_| ApiError::Message("Unexpected response from server.".to_string()))?;
        return Ok(parsed);
    }

    let err_body = parse_error_body(&body_text);
    if status == StatusCode::CONFLICT {
        let is_active = err_body
            .status
            .as_deref()
            .is_some_and(|s| s.eq_ignore_ascii_case("active"));

        if is_active {
            return Err(ApiError::AlreadyActive(
                "This account is already active. Switch to Sign In.".to_string(),
            ));
        }

        let msg = match err_body.error.as_deref() {
            Some("licence_key_already_exists") => {
                "License key is already registered. Try Sign In or check status.".to_string()
            }
            Some("email_already_registered") => {
                "Email is already registered. Try Sign In or check status.".to_string()
            }
            _ => err_body
                .message
                .unwrap_or_else(|| "Account or license key is already registered.".to_string()),
        };

        if err_body
            .status
            .as_deref()
            .is_some_and(|s| s.eq_ignore_ascii_case("pending"))
        {
            return Err(ApiError::Pending(msg));
        }

        return Err(ApiError::Message(msg));
    }

    let msg = err_body
        .message
        .or(err_body.error)
        .unwrap_or_else(|| "Registration failed. Please check your details.".to_string());
    Err(ApiError::Message(msg))
}

/// POST /v1/license/login
pub fn login(licence_key: &str, req: &LoginRequest<'_>) -> Result<LoginResponse, ApiError> {
    let client = build_client()?;
    let url = endpoint("/v1/license/login")?;
    let headers = auth_headers(licence_key)?;

    let resp = client
        .post(url)
        .headers(headers)
        .json(req)
        .send()
        .map_err(map_transport_err)?;

    let status = resp.status();
    let body_text = resp.text().unwrap_or_default();

    if status == StatusCode::OK {
        let parsed = serde_json::from_str::<LoginResponse>(&body_text)
            .map_err(|_| ApiError::Message("Unexpected response from server.".to_string()))?;
        return Ok(parsed);
    }

    let err_body = parse_error_body(&body_text);
    if status == StatusCode::FORBIDDEN || status == StatusCode::UNAUTHORIZED {
        match err_body.error.as_deref() {
            Some("max_devices_reached") => {
                let msg = match (err_body.active_devices, err_body.max_devices) {
                    (Some(a), Some(m)) => {
                        format!("Device limit reached ({a}/{m}). Deactivate an existing PC first.")
                    }
                    _ => "Device limit reached. Deactivate an existing PC first.".to_string(),
                };
                return Err(ApiError::Message(msg));
            }
            Some("invalid_licence_key") => {
                return Err(ApiError::Message("Invalid license key.".to_string()));
            }
            Some("email_mismatch") => {
                return Err(ApiError::Message(
                    "Email does not match this license key.".to_string(),
                ));
            }
            _ => {}
        }

        if let Some((status_key, fallback)) = detect_account_status(&err_body) {
            return Err(status_to_api_error(status_key, fallback, err_body.message));
        }

        return Err(ApiError::Message(
            err_body
                .message
                .unwrap_or_else(|| "Invalid email or license key.".to_string()),
        ));
    }

    if let Some((status_key, fallback)) = detect_account_status(&err_body) {
        return Err(status_to_api_error(status_key, fallback, err_body.message));
    }

    Err(ApiError::Message(
        err_body
            .message
            .unwrap_or_else(|| format!("Sign in failed (HTTP {}).", status.as_u16())),
    ))
}

/// POST /v1/license/deactivate
pub fn deactivate(licence_key: &str, device_id: &str) -> Result<(), ApiError> {
    let client = build_client()?;
    let url = endpoint("/v1/license/deactivate")?;
    let headers = auth_headers(licence_key)?;

    let resp = client
        .post(url)
        .headers(headers)
        .json(&DeactivateRequest { device_id })
        .send()
        .map_err(map_transport_err)?;

    if resp.status().is_success() {
        return Ok(());
    }

    let status = resp.status();
    let err_body = parse_error_body(&resp.text().unwrap_or_default());
    Err(ApiError::Message(
        err_body
            .message
            .unwrap_or_else(|| format!("Could not deactivate device (HTTP {}).", status.as_u16())),
    ))
}

/// POST /v1/updates/check — `os_info` is sent strictly on this endpoint only.
pub fn check_updates(
    licence_key: &str,
    platform: &str,
    current_version: &str,
    device_id: &str,
    os_info: &str,
) -> Result<UpdateCheckResponse, ApiError> {
    let client = build_client()?;
    let url = endpoint("/v1/updates/check")?;
    let headers = auth_headers(licence_key)?;

    let resp = client
        .post(url)
        .headers(headers)
        .json(&UpdateCheckRequest {
            platform,
            current_version,
            device_id,
            os_info,
        })
        .send()
        .map_err(map_transport_err)?;

    let status = resp.status();
    let body_text = resp.text().unwrap_or_default();

    if status == StatusCode::OK {
        let parsed = serde_json::from_str::<UpdateCheckResponse>(&body_text)
            .map_err(|_| ApiError::Message("Invalid update metadata from server.".to_string()))?;
        return Ok(parsed);
    }

    let err_body = parse_error_body(&body_text);
    if let Some((status_key, fallback)) = detect_account_status(&err_body) {
        return Err(status_to_api_error(status_key, fallback, err_body.message));
    }

    if status == StatusCode::FORBIDDEN || status == StatusCode::UNAUTHORIZED {
        return Err(ApiError::Message(
            err_body
                .message
                .unwrap_or_else(|| "License verification required.".to_string()),
        ));
    }

    Err(ApiError::Message(
        err_body
            .message
            .unwrap_or_else(|| format!("Update check failed (HTTP {}).", status.as_u16())),
    ))
}

/// POST /v1/updates/complete
pub fn complete_update(
    licence_key: &str,
    history_id: &str,
    device_id: &str,
    platform: &str,
    installed_version: &str,
) -> Result<(), ApiError> {
    let client = build_client()?;
    let url = endpoint("/v1/updates/complete")?;
    let headers = auth_headers(licence_key)?;

    let resp = client
        .post(url)
        .headers(headers)
        .json(&UpdateCompleteRequest {
            history_id,
            device_id,
            platform,
            installed_version,
        })
        .send()
        .map_err(map_transport_err)?;

    if resp.status().is_success() {
        return Ok(());
    }

    let status = resp.status();
    Err(ApiError::Message(format!(
        "Could not confirm update (HTTP {}).",
        status.as_u16()
    )))
}
