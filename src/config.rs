use serde::{Deserialize, Serialize};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use thiserror::Error;

pub const APP_ID: &str = "gmail-notifier";
pub const DEFAULT_DESKTOP_ID: &str = "gmail-notifier.desktop";

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("Unable to determine configuration directory")]
    NoConfigDir,
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("Invalid credentials.json format: {0}")]
    InvalidCredentialsJson(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AuthMode {
    #[default]
    OAuth2,
    AppPassword,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct AppConfig {
    #[serde(default)]
    pub auth_mode: AuthMode,
    #[serde(default)]
    pub imap_email: String,
    #[serde(default)]
    pub client_id: String,
    #[serde(default)]
    pub client_secret: String,
    #[serde(default = "default_poll_interval")]
    pub poll_interval_secs: u64,
    #[serde(default = "default_true")]
    pub notifications_enabled: bool,
    #[serde(default = "default_true")]
    pub play_sound: bool,
    #[serde(default = "default_true")]
    pub show_snippet: bool,
    #[serde(default)]
    pub primary_inbox_only: bool,
    #[serde(default = "default_desktop_id")]
    pub desktop_id: String,
    #[serde(default)]
    pub open_gmail_on_dock_click: bool,
    #[serde(default)]
    pub auto_integrate_desktop: bool,
}

fn default_poll_interval() -> u64 {
    20
}

fn default_true() -> bool {
    true
}

fn default_desktop_id() -> String {
    DEFAULT_DESKTOP_ID.to_string()
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            auth_mode: AuthMode::OAuth2,
            imap_email: String::new(),
            client_id: String::new(),
            client_secret: String::new(),
            poll_interval_secs: default_poll_interval(),
            notifications_enabled: true,
            play_sound: true,
            show_snippet: true,
            primary_inbox_only: false,
            desktop_id: default_desktop_id(),
            open_gmail_on_dock_click: false,
            auto_integrate_desktop: false,
        }
    }
}

impl AppConfig {
    pub fn has_oauth_client(&self) -> bool {
        !self.client_id.trim().is_empty()
    }

    pub fn has_imap_email(&self) -> bool {
        let e = self.imap_email.trim();
        !e.is_empty() && e.contains('@')
    }

    pub fn sanitized_poll_interval(&self) -> u64 {
        self.poll_interval_secs.clamp(10, 3600)
    }

    pub fn desktop_uri(&self) -> String {
        let id = self.desktop_id.trim();
        let id = if id.is_empty() {
            DEFAULT_DESKTOP_ID
        } else {
            id
        };
        if id.starts_with("application://") {
            id.to_string()
        } else if id.ends_with(".desktop") {
            format!("application://{id}")
        } else {
            format!("application://{id}.desktop")
        }
    }
}

impl fmt::Debug for AppConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AppConfig")
            .field("auth_mode", &self.auth_mode)
            .field("imap_email", &self.imap_email)
            .field("client_id", &self.client_id)
            .field(
                "client_secret",
                if self.client_secret.is_empty() {
                    &"<empty>"
                } else {
                    &"[REDACTED]"
                },
            )
            .field("poll_interval_secs", &self.poll_interval_secs)
            .field("notifications_enabled", &self.notifications_enabled)
            .field("play_sound", &self.play_sound)
            .field("show_snippet", &self.show_snippet)
            .field("primary_inbox_only", &self.primary_inbox_only)
            .field("desktop_id", &self.desktop_id)
            .field("open_gmail_on_dock_click", &self.open_gmail_on_dock_click)
            .field("auto_integrate_desktop", &self.auto_integrate_desktop)
            .finish()
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct OAuthTokens {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub expires_at: i64,
    pub account_email: Option<String>,
}

impl fmt::Debug for OAuthTokens {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OAuthTokens")
            .field("access_token", &"[REDACTED]")
            .field(
                "refresh_token",
                if self.refresh_token.is_some() {
                    &"Some([REDACTED])"
                } else {
                    &"None"
                },
            )
            .field("expires_at", &self.expires_at)
            .field("account_email", &self.account_email)
            .finish()
    }
}

impl OAuthTokens {
    pub fn is_expired(&self) -> bool {
        let now = chrono::Utc::now().timestamp();
        now + 60 >= self.expires_at
    }
}

pub fn config_dir() -> Result<PathBuf, ConfigError> {
    let base = dirs::config_dir().ok_or(ConfigError::NoConfigDir)?;
    let dir = base.join(APP_ID);
    if !dir.exists() {
        fs::create_dir_all(&dir)?;
        set_dir_permissions_0700(&dir);
    }
    Ok(dir)
}

pub fn config_path() -> Result<PathBuf, ConfigError> {
    Ok(config_dir()?.join("config.json"))
}

pub fn tokens_path() -> Result<PathBuf, ConfigError> {
    Ok(config_dir()?.join("tokens.json"))
}

pub fn load_config() -> Result<AppConfig, ConfigError> {
    let path = config_path()?;
    if !path.exists() {
        return Ok(AppConfig::default());
    }
    let raw = fs::read_to_string(&path)?;
    let cfg: AppConfig = serde_json::from_str(&raw)?;
    Ok(cfg)
}

pub fn save_config(cfg: &AppConfig) -> Result<(), ConfigError> {
    let path = config_path()?;
    let content = serde_json::to_string_pretty(cfg)?;
    write_private_file(&path, &content)?;
    Ok(())
}

pub fn load_tokens() -> Result<Option<OAuthTokens>, ConfigError> {
    let path = tokens_path()?;
    if !path.exists() {
        return Ok(None);
    }
    let raw = fs::read_to_string(&path)?;
    let tokens: OAuthTokens = serde_json::from_str(&raw)?;
    Ok(Some(tokens))
}

pub fn save_tokens(tokens: &OAuthTokens) -> Result<(), ConfigError> {
    let path = tokens_path()?;
    let content = serde_json::to_string_pretty(tokens)?;
    write_private_file(&path, &content)?;
    Ok(())
}

pub fn delete_tokens() -> Result<(), ConfigError> {
    let path = tokens_path()?;
    if path.exists() {
        fs::remove_file(path)?;
    }
    Ok(())
}

/// Extracts (client_id, client_secret) from a Google Cloud Console credentials JSON file
/// (supports both "installed" Desktop app and "web" JSON layouts).
pub fn parse_google_credentials_json(raw: &str) -> Result<(String, String), ConfigError> {
    let value: serde_json::Value = serde_json::from_str(raw)?;
    let section = value
        .get("installed")
        .or_else(|| value.get("web"))
        .unwrap_or(&value);

    let client_id = section
        .get("client_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ConfigError::InvalidCredentialsJson("missing 'client_id' field".into()))?;

    let client_secret = section
        .get("client_secret")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("")
        .to_string();

    Ok((client_id.to_string(), client_secret))
}

fn write_private_file(path: &Path, content: &str) -> Result<(), std::io::Error> {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)?;
        file.write_all(content.as_bytes())?;
        // Ensure permissions are tightened even if the file already existed.
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
        Ok(())
    }
    #[cfg(not(unix))]
    {
        fs::write(path, content)
    }
}

fn set_dir_permissions_0700(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_google_installed_credentials() {
        let sample = r#"{
            "installed": {
                "client_id": "12345.apps.googleusercontent.com",
                "client_secret": "GOCSPX-secret"
            }
        }"#;
        let (id, secret) = parse_google_credentials_json(sample).unwrap();
        assert_eq!(id, "12345.apps.googleusercontent.com");
        assert_eq!(secret, "GOCSPX-secret");
    }

    #[test]
    fn formats_desktop_uri_cleanly() {
        let cfg = AppConfig::default();
        assert_eq!(cfg.desktop_uri(), "application://gmail-notifier.desktop");
    }

    #[test]
    fn debug_redacts_secrets() {
        let mut cfg = AppConfig::default();
        cfg.client_secret = "GOCSPX-super-secret".into();
        let cfg_dbg = format!("{cfg:?}");
        assert!(!cfg_dbg.contains("GOCSPX-super-secret"));
        assert!(cfg_dbg.contains("[REDACTED]"));

        let tok = OAuthTokens {
            access_token: "ya29.super-secret-access".into(),
            refresh_token: Some("1//super-secret-refresh".into()),
            expires_at: 999999,
            account_email: Some("user@example.com".into()),
        };
        let tok_dbg = format!("{tok:?}");
        assert!(!tok_dbg.contains("super-secret"));
        assert!(tok_dbg.contains("[REDACTED]"));
    }
}
