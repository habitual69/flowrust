//! Authentication store: hardware-bound `session.json` encryption, auto-refresh, and device-code login.

use crate::platform;
use base64::Engine;
use ring::{
    aead, digest, hkdf,
    rand::{self, SecureRandom},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use uuid::Uuid;

const SEALED_FORMAT_ID: &str = "flowrust-sealed-v1";

pub const DEFAULT_WORKOS_CLIENT_ID: &str = "client_01JEQ2G2M8BTPMXB7GS1WJA4X5";
const WORKOS_AUTH_URL: &str = "https://api.workos.com/user_management/authenticate";
const DEVICE_POLL_URL: &str = "https://api.wisprflow.ai/device/poll";
const LOGIN_BASE_URL: &str = "https://wisprflow.ai/login";
const APP_DATA_DIR_NAME: &str = "WisprFlowCLI";

#[derive(Debug, Clone)]
pub struct SessionPaths {
    pub primary: PathBuf,
    pub mirrors: Vec<PathBuf>,
}

fn absolutize_path(path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else if let Ok(cwd) = std::env::current_dir() {
        cwd.join(path)
    } else {
        path.to_path_buf()
    }
}

/// Persistent per-user application data directory (e.g. `%APPDATA%\WisprFlowCLI`).
pub fn app_data_dir() -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(appdata) = std::env::var_os("APPDATA").filter(|s| !s.is_empty()) {
            return PathBuf::from(appdata).join(APP_DATA_DIR_NAME);
        }
        if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|s| !s.is_empty()) {
            return PathBuf::from(local).join(APP_DATA_DIR_NAME);
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(home) = std::env::var_os("HOME").filter(|s| !s.is_empty()) {
            return PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join(APP_DATA_DIR_NAME);
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|s| !s.is_empty()) {
            return PathBuf::from(xdg).join("wispr-cli");
        }
        if let Some(home) = std::env::var_os("HOME").filter(|s| !s.is_empty()) {
            return PathBuf::from(home).join(".config").join("wispr-cli");
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            return dir.to_path_buf();
        }
    }
    absolutize_path(Path::new("."))
}

/// Resolve the canonical `session.json` path plus any local/exe-dir mirror candidates.
pub fn resolve_session_paths(explicit: Option<&Path>) -> SessionPaths {
    if let Some(p) = explicit {
        return SessionPaths {
            primary: absolutize_path(p),
            mirrors: Vec::new(),
        };
    }

    let primary = app_data_dir().join("session.json");
    let mut mirrors = Vec::new();

    let cwd_candidate = absolutize_path(Path::new("session.json"));
    if cwd_candidate != primary {
        mirrors.push(cwd_candidate);
    }

    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let exe_candidate = dir.join("session.json");
            if exe_candidate != primary && !mirrors.contains(&exe_candidate) {
                mirrors.push(exe_candidate);
            }
        }
    }

    SessionPaths { primary, mirrors }
}

#[derive(Debug, Clone, Serialize)]
pub struct AuthCredentials {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub user_id: String,
    pub email: String,
    pub expires_at: Option<i64>,
    pub client_id: String,
}

#[derive(Deserialize)]
struct SessionFile {
    #[serde(rename = "authProviderId")]
    auth_provider_id: Option<String>,
    #[serde(rename = "workosSession")]
    workos_session: Option<WorkosSession>,
    #[serde(rename = "sb-dodjkfqhwrzqjwkfnthl-auth-token")]
    supabase_raw: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct WorkosSession {
    #[serde(rename = "accessToken")]
    access_token: String,
    #[serde(rename = "refreshToken")]
    refresh_token: Option<String>,
    #[serde(rename = "userId")]
    user_id: String,
    #[serde(rename = "expiresAt")]
    expires_at: Option<i64>,
    #[serde(rename = "clientId")]
    client_id: Option<String>,
    email: Option<String>,
}

#[derive(Deserialize)]
struct SupabaseSession {
    access_token: String,
    refresh_token: Option<String>,
    expires_at: Option<i64>,
    user: SupabaseUser,
}

#[derive(Deserialize)]
struct SupabaseUser {
    id: String,
    email: Option<String>,
}

#[derive(Debug, Deserialize)]
struct JwtClaims {
    #[serde(rename = "urn:wispr:user_external_id")]
    wispr_user_id: Option<String>,
    sub: Option<String>,
    email: Option<String>,
    exp: Option<i64>,
    iss: Option<String>,
    client_id: Option<String>,
    azp: Option<String>,
    aud: Option<serde_json::Value>,
}

fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn decode_jwt_claims(token: &str) -> Result<JwtClaims, String> {
    let payload_b64 = token
        .split('.')
        .nth(1)
        .ok_or_else(|| "Invalid JWT format (missing payload segment)".to_string())?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload_b64)
        .or_else(|_| base64::engine::general_purpose::URL_SAFE.decode(payload_b64))
        .map_err(|e| format!("Failed to base64url-decode JWT payload: {e}"))?;
    serde_json::from_slice::<JwtClaims>(&bytes)
        .map_err(|e| format!("Failed to parse JWT claims: {e}"))
}

fn is_workos_client_id(value: &str) -> bool {
    value.starts_with("client_") && value != "authenticated"
}

fn normalize_exp_secs(exp: Option<i64>) -> Option<i64> {
    exp.map(|e| if e > 10_000_000_000 { e / 1000 } else { e })
}

fn is_supabase_token(token: &str) -> bool {
    decode_jwt_claims(token)
        .ok()
        .and_then(|c| c.iss)
        .is_some_and(|iss| iss.contains("supabase.co"))
}

fn extract_client_id(claims: &JwtClaims) -> Option<String> {
    if let Some(ref cid) = claims.client_id {
        if is_workos_client_id(cid) {
            return Some(cid.clone());
        }
    }
    if let Some(ref azp) = claims.azp {
        if is_workos_client_id(azp) {
            return Some(azp.clone());
        }
    }
    match &claims.aud {
        Some(serde_json::Value::String(s)) if is_workos_client_id(s) => return Some(s.clone()),
        Some(serde_json::Value::Array(arr)) => {
            if let Some(s) = arr
                .iter()
                .filter_map(|v| v.as_str())
                .find(|s| is_workos_client_id(s))
            {
                return Some(s.to_string());
            }
        }
        _ => {}
    }
    None
}

#[derive(Debug, Serialize, Deserialize)]
struct SealedEnvelope {
    format: String,
    backend: String,
    salt: String,
    nonce: String,
    payload: String,
}

struct HkdfKeyLen(usize);

impl hkdf::KeyType for HkdfKeyLen {
    fn len(&self) -> usize {
        self.0
    }
}

fn derive_hw_aead_key(hw_material: &[u8], salt: &[u8]) -> Result<aead::LessSafeKey, String> {
    let hkdf_salt = hkdf::Salt::new(hkdf::HKDF_SHA256, salt);
    let prk = hkdf_salt.extract(hw_material);
    let info = [SEALED_FORMAT_ID.as_bytes()];
    let okm = prk
        .expand(&info, HkdfKeyLen(32))
        .map_err(|_| "HKDF key expansion failed".to_string())?;
    let mut raw_key = [0u8; 32];
    okm.fill(&mut raw_key)
        .map_err(|_| "HKDF key material fill failed".to_string())?;
    let unbound = aead::UnboundKey::new(&aead::CHACHA20_POLY1305, &raw_key)
        .map_err(|_| "AEAD key initialization failed".to_string())?;
    raw_key.fill(0);
    Ok(aead::LessSafeKey::new(unbound))
}

fn seal_with_hardware_material(plaintext: &[u8], hw_material: &[u8]) -> Result<String, String> {
    let rng = rand::SystemRandom::new();
    let mut salt = [0u8; 16];
    let mut nonce_bytes = [0u8; 12];
    rng.fill(&mut salt)
        .map_err(|_| "System RNG failed for salt".to_string())?;
    rng.fill(&mut nonce_bytes)
        .map_err(|_| "System RNG failed for nonce".to_string())?;

    let key = derive_hw_aead_key(hw_material, &salt)?;
    let mut in_out = plaintext.to_vec();
    key.seal_in_place_append_tag(
        aead::Nonce::assume_unique_for_key(nonce_bytes),
        aead::Aad::from(SEALED_FORMAT_ID.as_bytes()),
        &mut in_out,
    )
    .map_err(|_| "Failed to encrypt session payload".to_string())?;

    let entropy = digest::digest(&digest::SHA256, hw_material);
    let (wrapped, backend) = platform::protect_local_secret(&in_out, entropy.as_ref())?;
    in_out.fill(0);

    let b64 = base64::engine::general_purpose::STANDARD;
    let envelope = SealedEnvelope {
        format: SEALED_FORMAT_ID.to_string(),
        backend: backend.to_string(),
        salt: b64.encode(salt),
        nonce: b64.encode(nonce_bytes),
        payload: b64.encode(wrapped),
    };
    serde_json::to_string_pretty(&envelope)
        .map_err(|e| format!("Failed to serialize sealed session envelope: {e}"))
}

fn unseal_with_hardware_material(
    raw_json: &str,
    hw_material: &[u8],
) -> Result<Option<Vec<u8>>, String> {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(raw_json) else {
        return Ok(None);
    };
    if val.get("format").and_then(|v| v.as_str()) != Some(SEALED_FORMAT_ID) {
        return Ok(None);
    }

    let env: SealedEnvelope = serde_json::from_value(val)
        .map_err(|e| format!("Corrupt sealed session envelope: {e}"))?;
    let b64 = base64::engine::general_purpose::STANDARD;
    let salt = b64
        .decode(env.salt.trim())
        .map_err(|_| "Invalid sealed session salt encoding".to_string())?;
    if salt.len() != 16 {
        return Err("Invalid sealed session salt length".to_string());
    }
    let nonce_vec = b64
        .decode(env.nonce.trim())
        .map_err(|_| "Invalid sealed session nonce encoding".to_string())?;
    let nonce_bytes: [u8; 12] = nonce_vec
        .try_into()
        .map_err(|_| "Invalid sealed session nonce length".to_string())?;
    let wrapped = b64
        .decode(env.payload.trim())
        .map_err(|_| "Invalid sealed session payload encoding".to_string())?;

    let entropy = digest::digest(&digest::SHA256, hw_material);
    let mut sealed_bytes =
        platform::unprotect_local_secret(&wrapped, entropy.as_ref(), &env.backend)?;
    let key = derive_hw_aead_key(hw_material, &salt)?;
    let plain_len = key
        .open_in_place(
            aead::Nonce::assume_unique_for_key(nonce_bytes),
            aead::Aad::from(SEALED_FORMAT_ID.as_bytes()),
            &mut sealed_bytes,
        )
        .map_err(|_| {
            "Failed to decrypt session.json (locked to another machine or user). Run `flowrust login`."
                .to_string()
        })?
        .len();
    sealed_bytes.truncate(plain_len);
    Ok(Some(sealed_bytes))
}

fn write_raw_file_restricted(session_path: &Path, content: &str) -> Result<(), String> {
    if let Some(parent) = session_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create {}: {e}", parent.display()))?;
        }
    }
    fs::write(session_path, content)
        .map_err(|e| format!("Failed to write {}: {e}", session_path.display()))?;
    platform::restrict_secret_file_permissions(session_path);
    Ok(())
}

fn load_session_plaintext(session_path: &Path) -> Result<(Vec<u8>, bool), String> {
    let raw = fs::read_to_string(session_path).map_err(|e| {
        format!(
            "Failed to read {}: {e}. Run `flowrust login` or copy session.json here.",
            session_path.display()
        )
    })?;
    let hw = platform::machine_key_material();
    match unseal_with_hardware_material(&raw, &hw)? {
        Some(plain) => Ok((plain, false)),
        None => Ok((raw.into_bytes(), true)),
    }
}

pub fn load_auth(session_path: &Path) -> Result<AuthCredentials, String> {
    let (mut plain_bytes, was_legacy) = load_session_plaintext(session_path)?;

    let parsed: SessionFile =
        serde_json::from_slice(&plain_bytes).map_err(|e| format!("Invalid session.json: {e}"))?;

    let creds = if parsed.auth_provider_id.as_deref() == Some("workos")
        || parsed.workos_session.is_some()
    {
        if let Some(ws) = parsed.workos_session {
            let claims = decode_jwt_claims(&ws.access_token).ok();
            let expires_at = normalize_exp_secs(
                ws.expires_at.or_else(|| claims.as_ref().and_then(|c| c.exp)),
            );
            let email = ws
                .email
                .filter(|s| !s.is_empty())
                .or_else(|| claims.as_ref().and_then(|c| c.email.clone()))
                .unwrap_or_default();
            let client_id = ws
                .client_id
                .filter(|cid| is_workos_client_id(cid))
                .or_else(|| claims.as_ref().and_then(extract_client_id))
                .unwrap_or_else(|| DEFAULT_WORKOS_CLIENT_ID.to_string());
            Ok(AuthCredentials {
                access_token: ws.access_token,
                refresh_token: ws.refresh_token.filter(|s| !s.is_empty()),
                user_id: ws.user_id,
                email,
                expires_at,
                client_id,
            })
        } else {
            Err("Unsupported session.json: empty workosSession.".to_string())
        }
    } else if let Some(sb_val) = parsed.supabase_raw {
        let sb: SupabaseSession = match sb_val {
            serde_json::Value::String(s) => serde_json::from_str(&s)
                .map_err(|e| format!("Invalid Supabase token JSON string: {e}"))?,
            other => serde_json::from_value(other)
                .map_err(|e| format!("Invalid Supabase token object: {e}"))?,
        };
        let claims = decode_jwt_claims(&sb.access_token).ok();
        Ok(AuthCredentials {
            access_token: sb.access_token,
            refresh_token: sb.refresh_token.filter(|s| !s.is_empty()),
            user_id: sb.user.id,
            email: sb.user.email.unwrap_or_default(),
            expires_at: normalize_exp_secs(
                sb.expires_at.or_else(|| claims.as_ref().and_then(|c| c.exp)),
            ),
            client_id: DEFAULT_WORKOS_CLIENT_ID.to_string(),
        })
    } else {
        Err("Unsupported session.json: no workosSession or Supabase token found.".to_string())
    };

    if creds.is_ok() && was_legacy {
        // Transparently upgrade legacy plaintext session.json into a hardware-sealed envelope.
        let _ = write_session_file_bytes(session_path, &plain_bytes);
    }
    plain_bytes.fill(0);
    creds
}

fn write_session_file_bytes(session_path: &Path, plaintext_json: &[u8]) -> Result<(), String> {
    let hw = platform::machine_key_material();
    let sealed = seal_with_hardware_material(plaintext_json, &hw)?;
    write_raw_file_restricted(session_path, &sealed)
}

fn write_session_file(session_path: &Path, formatted_plaintext: &str) -> Result<(), String> {
    write_session_file_bytes(session_path, formatted_plaintext.as_bytes())
}

fn save_workos_session(
    session_path: &Path,
    access_token: &str,
    refresh_token: &str,
    fallback_user_id: Option<&str>,
    fallback_email: Option<&str>,
    fallback_client_id: Option<&str>,
) -> Result<AuthCredentials, String> {
    let claims = decode_jwt_claims(access_token).ok();
    let user_id = claims
        .as_ref()
        .and_then(|c| c.wispr_user_id.clone().or_else(|| c.sub.clone()))
        .or_else(|| fallback_user_id.map(|s| s.to_string()))
        .ok_or_else(|| "Could not determine user_id from access token".to_string())?;
    let email = claims
        .as_ref()
        .and_then(|c| c.email.clone())
        .or_else(|| fallback_email.map(|s| s.to_string()))
        .unwrap_or_default();
    let expires_at = normalize_exp_secs(claims.as_ref().and_then(|c| c.exp));
    let client_id = claims
        .as_ref()
        .and_then(extract_client_id)
        .or_else(|| {
            fallback_client_id
                .filter(|s| is_workos_client_id(s))
                .map(|s| s.to_string())
        })
        .unwrap_or_else(|| DEFAULT_WORKOS_CLIENT_ID.to_string());

    let mut root: serde_json::Map<String, serde_json::Value> = if session_path.exists() {
        match load_session_plaintext(session_path) {
            Ok((mut prev_bytes, _)) => {
                let map = serde_json::from_slice(&prev_bytes).unwrap_or_default();
                prev_bytes.fill(0);
                map
            }
            Err(_) => serde_json::Map::new(),
        }
    } else {
        serde_json::Map::new()
    };

    root.insert("authProviderId".to_string(), json!("workos"));
    root.insert(
        "workosSession".to_string(),
        json!({
            "accessToken": access_token,
            "refreshToken": refresh_token,
            "expiresAt": expires_at,
            "clientId": client_id,
            "email": email,
            "avatarUrl": "",
            "userId": user_id,
        }),
    );

    let mut formatted = serde_json::to_string_pretty(&serde_json::Value::Object(root))
        .map_err(|e| format!("Failed to serialize session.json: {e}"))?;
    let write_res = write_session_file(session_path, &formatted);
    // Clear heap plaintext string bytes
    let bytes = unsafe { formatted.as_mut_vec() };
    bytes.fill(0);
    write_res?;

    Ok(AuthCredentials {
        access_token: access_token.to_string(),
        refresh_token: (!refresh_token.is_empty()).then(|| refresh_token.to_string()),
        user_id,
        email,
        expires_at,
        client_id,
    })
}

pub async fn refresh_workos_session(
    session_path: &Path,
    creds: &AuthCredentials,
) -> Result<AuthCredentials, String> {
    if is_supabase_token(&creds.access_token) {
        return Err(
            "Supabase session cannot be refreshed via WorkOS; run `flowrust login` if expired."
                .to_string(),
        );
    }

    let refresh_tok = creds
        .refresh_token
        .as_deref()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "No refreshToken in session.json; run `flowrust login`.".to_string())?;

    let client_id = if is_workos_client_id(&creds.client_id) {
        creds.client_id.as_str()
    } else {
        DEFAULT_WORKOS_CLIENT_ID
    };

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|e| format!("HTTP client error: {e}"))?;

    let body = json!({
        "grant_type": "refresh_token",
        "client_id": client_id,
        "refresh_token": refresh_tok,
    });

    let resp = client
        .post(WORKOS_AUTH_URL)
        .header("User-Agent", "wispr-desktop-main/1.6.1772")
        .json(&body)
        .send()
        .await
        .map_err(|e| format!("WorkOS refresh request failed: {e}"))?;

    let status = resp.status();
    let text = resp
        .text()
        .await
        .map_err(|e| format!("Failed reading WorkOS refresh response: {e}"))?;
    if !status.is_success() {
        return Err(format!(
            "WorkOS refresh failed (HTTP {status}): {text}. Try `flowrust login`."
        ));
    }

    let val: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| format!("Invalid refresh JSON: {e}"))?;
    let new_at = val
        .get("access_token")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "WorkOS refresh response missing access_token".to_string())?;
    let new_rt = val
        .get("refresh_token")
        .and_then(|v| v.as_str())
        .unwrap_or(refresh_tok);

    save_workos_session(
        session_path,
        new_at,
        new_rt,
        Some(&creds.user_id),
        Some(&creds.email),
        Some(&creds.client_id),
    )
}

/// Refresh `creds` if expired or within 120s of expiry; otherwise return `creds` unchanged.
pub async fn ensure_fresh_auth(
    session_path: &Path,
    creds: &AuthCredentials,
) -> Result<AuthCredentials, String> {
    if let Some(exp) = creds.expires_at {
        let now = now_unix_secs();
        if exp - 120 <= now {
            if creds.refresh_token.is_some() {
                match refresh_workos_session(session_path, creds).await {
                    Ok(updated) => return Ok(updated),
                    Err(e) => {
                        if exp > now {
                            eprintln!("Warning: background token refresh failed ({e}); using existing token.");
                        } else {
                            return Err(e);
                        }
                    }
                }
            } else if exp <= now {
                return Err("Access token expired and no refresh token is present.".to_string());
            }
        }
    }
    Ok(creds.clone())
}

/// Sync the sealed primary session file into any existing mirror paths (best-effort).
pub fn sync_mirrors(paths: &SessionPaths) {
    if paths.mirrors.is_empty() || !paths.primary.exists() {
        return;
    }
    if let Ok(content) = fs::read_to_string(&paths.primary) {
        for mirror in &paths.mirrors {
            if mirror.exists() {
                let _ = write_raw_file_restricted(mirror, &content);
            }
        }
    }
}

/// Load and refresh from the primary path, or migrate the newest valid session from mirror paths.
pub async fn load_or_refresh_from_paths(paths: &SessionPaths) -> Result<AuthCredentials, String> {
    let mut candidates = Vec::with_capacity(1 + paths.mirrors.len());
    candidates.push(&paths.primary);
    for m in &paths.mirrors {
        candidates.push(m);
    }

    let mut parsed: Vec<(&Path, AuthCredentials, u64)> = Vec::new();
    let mut last_err: Option<String> = None;

    for path in candidates {
        if !path.exists() {
            continue;
        }
        match load_auth(path) {
            Ok(creds) => {
                let mtime = fs::metadata(path)
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                parsed.push((path, creds, mtime));
            }
            Err(e) => last_err = Some(e),
        }
    }

    // Prefer valid/freshest expiry, breaking ties by primary path then newest mtime.
    parsed.sort_by(|a, b| {
        let exp_a = a.1.expires_at.unwrap_or(i64::MAX);
        let exp_b = b.1.expires_at.unwrap_or(i64::MAX);
        exp_b
            .cmp(&exp_a)
            .then_with(|| (b.0 == paths.primary.as_path()).cmp(&(a.0 == paths.primary.as_path())))
            .then_with(|| b.2.cmp(&a.2))
    });

    for (source_path, creds, _) in parsed {
        match ensure_fresh_auth(&paths.primary, &creds).await {
            Ok(active) => {
                if source_path != paths.primary.as_path() || !paths.primary.exists() {
                    if let Ok(raw) = fs::read_to_string(source_path) {
                        let _ = write_raw_file_restricted(&paths.primary, &raw);
                    }
                }
                sync_mirrors(paths);
                return Ok(active);
            }
            Err(e) => last_err = Some(e),
        }
    }

    Err(last_err.unwrap_or_else(|| {
        format!(
            "Failed to read {}: no valid session.json found. Run `flowrust login`.",
            paths.primary.display()
        )
    }))
}

#[cfg(windows)]
fn open_browser(url: &str) {
    let _ = std::process::Command::new("cmd")
        .args(["/C", "start", "", url])
        .spawn();
}

#[cfg(target_os = "macos")]
fn open_browser(url: &str) {
    let _ = std::process::Command::new("open").arg(url).spawn();
}

#[cfg(all(unix, not(target_os = "macos")))]
fn open_browser(url: &str) {
    let _ = std::process::Command::new("xdg-open").arg(url).spawn();
}

#[cfg(all(not(windows), not(unix)))]
fn open_browser(_url: &str) {}

/// Run Wispr Flow's browser device-code login flow and persist `session.json`.
pub async fn device_login(session_path: &Path, no_browser: bool) -> Result<AuthCredentials, String> {
    let device_code = Uuid::new_v4().to_string();
    let login_url = format!(
        "{LOGIN_BASE_URL}?device_code={device_code}&auto_signin=true&skip_default_trial=true&grant_weekly_bonus=true&workos_capable=true"
    );

    eprintln!("Open this URL in your browser to sign in to Wispr Flow:\n\n  {login_url}\n");
    if !no_browser {
        open_browser(&login_url);
    }
    eprintln!("Waiting for browser sign-in completion...");

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|e| format!("HTTP client error: {e}"))?;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(300);
    while tokio::time::Instant::now() < deadline {
        let resp = client
            .get(DEVICE_POLL_URL)
            .query(&[("device_code", device_code.as_str())])
            .send()
            .await;

        if let Ok(r) = resp {
            if r.status().is_success() {
                if let Ok(val) = r.json::<serde_json::Value>().await {
                    let status = val.get("status").and_then(|v| v.as_str()).unwrap_or("");
                    if status == "complete" {
                        if let Some(at) = val.get("access_token").and_then(|v| v.as_str()) {
                            let rt = val
                                .get("refresh_token")
                                .and_then(|v| v.as_str())
                                .unwrap_or("");
                            let user_id = val.get("user_id").and_then(|v| v.as_str());
                            let email = val.get("email").and_then(|v| v.as_str());
                            return save_workos_session(
                                session_path,
                                at,
                                rt,
                                user_id,
                                email,
                                Some(DEFAULT_WORKOS_CLIENT_ID),
                            );
                        }
                    }
                }
            }
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }

    Err("Timed out waiting for browser sign-in (5 minutes).".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_jwt_claims_and_saves_session() {
        let header = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256"}"#);
        let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(
            r#"{"urn:wispr:user_external_id":"11111111-2222-3333-4444-555555555555","email":"test@example.com","exp":1893456000,"client_id":"client_abc"}"#,
        );
        let fake_jwt = format!("{header}.{payload}.sig");

        let tmp = std::env::temp_dir().join("wispr_cli_session_test.json");
        let _ = fs::remove_file(&tmp);

        let saved = save_workos_session(&tmp, &fake_jwt, "rt_xyz", None, None, None)
            .expect("save_workos_session failed");
        assert_eq!(saved.user_id, "11111111-2222-3333-4444-555555555555");
        assert_eq!(saved.email, "test@example.com");
        assert_eq!(saved.expires_at, Some(1893456000));
        assert_eq!(saved.client_id, "client_abc");

        let loaded = load_auth(&tmp).expect("load_auth failed");
        let _ = fs::remove_file(&tmp);
        assert_eq!(loaded.access_token, fake_jwt);
        assert_eq!(loaded.refresh_token.as_deref(), Some("rt_xyz"));
        assert_eq!(loaded.user_id, saved.user_id);
    }

    #[test]
    fn ignores_supabase_aud_authenticated_as_client_id() {
        let header = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(r#"{"alg":"HS256"}"#);
        let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(
            r#"{"iss":"https://example.supabase.co/auth/v1","aud":"authenticated","sub":"u1","exp":1893456000}"#,
        );
        let fake_jwt = format!("{header}.{payload}.sig");

        let tmp = std::env::temp_dir().join("wispr_cli_supabase_aud_test.json");
        let _ = fs::remove_file(&tmp);

        let saved = save_workos_session(&tmp, &fake_jwt, "rt_short", None, None, None)
            .expect("save_workos_session failed");
        assert_eq!(saved.client_id, DEFAULT_WORKOS_CLIENT_ID);
        assert!(is_supabase_token(&fake_jwt));

        let loaded = load_auth(&tmp).expect("load_auth failed");
        let _ = fs::remove_file(&tmp);
        assert_eq!(loaded.client_id, DEFAULT_WORKOS_CLIENT_ID);
    }

    #[test]
    fn migrates_session_from_mirror_to_primary() {
        let header = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256"}"#);
        let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(
            r#"{"urn:wispr:user_external_id":"u-migrate","email":"m@example.com","exp":1893456000}"#,
        );
        let fake_jwt = format!("{header}.{payload}.sig");

        let base = std::env::temp_dir().join("wispr_cli_migrate_test");
        let _ = fs::remove_dir_all(&base);
        let primary = base.join("appdata").join("session.json");
        let mirror = base.join("cwd").join("session.json");

        save_workos_session(&mirror, &fake_jwt, "rt_m", None, None, None)
            .expect("save mirror failed");

        let paths = SessionPaths {
            primary: primary.clone(),
            mirrors: vec![mirror.clone()],
        };
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let loaded = rt
            .block_on(load_or_refresh_from_paths(&paths))
            .expect("load_or_refresh_from_paths failed");

        assert_eq!(loaded.user_id, "u-migrate");
        assert!(primary.exists(), "primary session.json should be populated");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn seals_session_with_no_plaintext_leaks_and_roundtrips() {
        let header = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256"}"#);
        let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(
            r#"{"urn:wispr:user_external_id":"secret-user-999","email":"private@example.com","exp":1893456000,"client_id":"client_abc"}"#,
        );
        let fake_jwt = format!("{header}.{payload}.sig_secret");

        let tmp = std::env::temp_dir().join("flowrust_sealed_roundtrip_test.json");
        let _ = fs::remove_file(&tmp);

        save_workos_session(&tmp, &fake_jwt, "rt_top_secret", None, None, None)
            .expect("save_workos_session failed");

        let raw_on_disk = fs::read_to_string(&tmp).expect("read raw file failed");
        assert!(raw_on_disk.contains(SEALED_FORMAT_ID));
        assert!(!raw_on_disk.contains(&fake_jwt));
        assert!(!raw_on_disk.contains("rt_top_secret"));
        assert!(!raw_on_disk.contains("secret-user-999"));
        assert!(!raw_on_disk.contains("private@example.com"));

        let loaded = load_auth(&tmp).expect("load_auth failed");
        let _ = fs::remove_file(&tmp);
        assert_eq!(loaded.access_token, fake_jwt);
        assert_eq!(loaded.refresh_token.as_deref(), Some("rt_top_secret"));
        assert_eq!(loaded.user_id, "secret-user-999");
        assert_eq!(loaded.email, "private@example.com");
    }

    #[test]
    fn rejects_decryption_with_wrong_hardware_key_or_tamper() {
        let sealed =
            seal_with_hardware_material(br#"{"secret":"abc"}"#, b"machine-key-one").unwrap();
        let wrong_hw = unseal_with_hardware_material(&sealed, b"machine-key-two");
        assert!(wrong_hw.is_err(), "wrong hardware key must fail decryption");

        let mut env: serde_json::Value = serde_json::from_str(&sealed).unwrap();
        let orig_payload = env["payload"].as_str().unwrap().to_string();
        let tampered = format!(
            "{}{}",
            if orig_payload.starts_with('A') { "B" } else { "A" },
            &orig_payload[1..]
        );
        env["payload"] = json!(tampered);
        let tampered_str = serde_json::to_string(&env).unwrap();
        let res_tampered = unseal_with_hardware_material(&tampered_str, b"machine-key-one");
        assert!(res_tampered.is_err(), "tampered ciphertext must fail");
    }

    #[test]
    fn auto_upgrades_legacy_plaintext_session_on_load() {
        let header = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256"}"#);
        let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(
            r#"{"urn:wispr:user_external_id":"legacy-u1","email":"legacy@example.com","exp":1893456000}"#,
        );
        let fake_jwt = format!("{header}.{payload}.sig");

        let tmp = std::env::temp_dir().join("flowrust_legacy_upgrade_test.json");
        let _ = fs::remove_file(&tmp);

        let legacy_json = serde_json::to_string_pretty(&json!({
            "authProviderId": "workos",
            "workosSession": {
                "accessToken": fake_jwt,
                "refreshToken": "rt_legacy_secret",
                "userId": "legacy-u1",
                "email": "legacy@example.com"
            }
        }))
        .unwrap();
        fs::write(&tmp, legacy_json).unwrap();

        let loaded = load_auth(&tmp).expect("load_auth should upgrade legacy file");
        assert_eq!(loaded.user_id, "legacy-u1");

        let upgraded_disk = fs::read_to_string(&tmp).unwrap();
        let _ = fs::remove_file(&tmp);
        assert!(upgraded_disk.contains(SEALED_FORMAT_ID));
        assert!(!upgraded_disk.contains("rt_legacy_secret"));
        assert!(!upgraded_disk.contains("legacy@example.com"));
    }
}
