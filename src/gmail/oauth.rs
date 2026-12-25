use crate::config::{save_tokens, AppConfig, OAuthTokens};
use crate::gmail::api::GmailClient;
use crate::gmail::GmailError;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use rand::RngCore;
use reqwest::Client;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use url::Url;
use zeroize::Zeroizing;

const GOOGLE_AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const GOOGLE_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const GMAIL_READONLY_SCOPE: &str = "https://www.googleapis.com/auth/gmail.readonly";

#[derive(Debug, Deserialize)]
struct TokenResponse {
    access_token: String,
    expires_in: Option<i64>,
    refresh_token: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TokenErrorResponse {
    error: Option<String>,
    error_description: Option<String>,
}

fn generate_random_urlsafe(bytes_len: usize) -> String {
    let mut buf = vec![0u8; bytes_len];
    rand::thread_rng().fill_bytes(&mut buf);
    URL_SAFE_NO_PAD.encode(&buf)
}

fn pkce_challenge(verifier: &str) -> String {
    let hash = Sha256::digest(verifier.as_bytes());
    URL_SAFE_NO_PAD.encode(hash)
}

/// Runs the full OAuth2 Authorization Code + PKCE flow on a local loopback port,
/// opens the user's browser, and persists the resulting tokens to disk.
pub async fn run_oauth_login(cfg: &AppConfig) -> Result<OAuthTokens, GmailError> {
    if !cfg.has_oauth_client() {
        return Err(GmailError::MissingOAuthClient);
    }

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let redirect_uri = format!("http://127.0.0.1:{port}/callback");

    let code_verifier = Zeroizing::new(generate_random_urlsafe(48));
    let code_challenge = pkce_challenge(&code_verifier);
    let state = generate_random_urlsafe(24);

    let mut auth_url = Url::parse(GOOGLE_AUTH_URL).map_err(|e| GmailError::OAuth(e.to_string()))?;
    auth_url
        .query_pairs_mut()
        .append_pair("client_id", cfg.client_id.trim())
        .append_pair("redirect_uri", &redirect_uri)
        .append_pair("response_type", "code")
        .append_pair("scope", GMAIL_READONLY_SCOPE)
        .append_pair("access_type", "offline")
        .append_pair("prompt", "consent")
        .append_pair("code_challenge", &code_challenge)
        .append_pair("code_challenge_method", "S256")
        .append_pair("state", &state);

    let auth_url_str = auth_url.to_string();
    tracing::info!("Opening browser for Google OAuth2 sign-in...");
    if let Err(err) = open::that(&auth_url_str) {
        tracing::warn!("Could not open browser automatically: {err}");
        tracing::info!("Open this URL manually: {auth_url_str}");
    }

    let code = tokio::time::timeout(
        Duration::from_secs(180),
        wait_for_callback(listener, &state),
    )
    .await
    .map_err(|_| GmailError::OAuth("Timed out (3 minutes) waiting for browser sign-in".into()))??;

    let http = Client::builder().timeout(Duration::from_secs(20)).build()?;
    let mut form = vec![
        ("code", code.as_str()),
        ("client_id", cfg.client_id.trim()),
        ("redirect_uri", redirect_uri.as_str()),
        ("grant_type", "authorization_code"),
        ("code_verifier", code_verifier.as_str()),
    ];
    let secret = cfg.client_secret.trim();
    if !secret.is_empty() {
        form.push(("client_secret", secret));
    }

    let resp = http.post(GOOGLE_TOKEN_URL).form(&form).send().await?;
    let status = resp.status();
    let body = resp.text().await?;
    if !status.is_success() {
        return Err(parse_token_error(status.as_u16(), &body));
    }

    let parsed: TokenResponse =
        serde_json::from_str(&body).map_err(|e| GmailError::OAuth(format!("Invalid token JSON: {e}")))?;
    let expires_at = chrono::Utc::now().timestamp() + parsed.expires_in.unwrap_or(3600);

    let api = GmailClient::new()?;
    let account_email = api.fetch_profile(&parsed.access_token).await.ok();

    let tokens = OAuthTokens {
        access_token: parsed.access_token,
        refresh_token: parsed.refresh_token,
        expires_at,
        account_email,
    };
    save_tokens(&tokens)?;
    Ok(tokens)
}

/// Returns a valid access token, automatically refreshing and saving it if expired.
pub async fn ensure_valid_access_token(
    http: &Client,
    cfg: &AppConfig,
    tokens: &mut OAuthTokens,
) -> Result<String, GmailError> {
    if !tokens.is_expired() {
        return Ok(tokens.access_token.clone());
    }

    let refresh_token = tokens
        .refresh_token
        .clone()
        .filter(|s| !s.is_empty())
        .ok_or(GmailError::MissingRefreshToken)?;

    let mut form = vec![
        ("client_id", cfg.client_id.trim()),
        ("refresh_token", refresh_token.as_str()),
        ("grant_type", "refresh_token"),
    ];
    let secret = cfg.client_secret.trim();
    if !secret.is_empty() {
        form.push(("client_secret", secret));
    }

    let resp = http.post(GOOGLE_TOKEN_URL).form(&form).send().await?;
    let status = resp.status();
    let body = resp.text().await?;
    if !status.is_success() {
        return Err(parse_token_error(status.as_u16(), &body));
    }

    let parsed: TokenResponse =
        serde_json::from_str(&body).map_err(|e| GmailError::OAuth(format!("Invalid refresh JSON: {e}")))?;

    tokens.access_token = parsed.access_token;
    if let Some(new_refresh) = parsed.refresh_token {
        tokens.refresh_token = Some(new_refresh);
    }
    tokens.expires_at = chrono::Utc::now().timestamp() + parsed.expires_in.unwrap_or(3600);
    save_tokens(tokens)?;
    Ok(tokens.access_token.clone())
}

async fn wait_for_callback(listener: TcpListener, expected_state: &str) -> Result<String, GmailError> {
    loop {
        let (mut stream, _) = listener.accept().await?;
        let mut buf = [0u8; 4096];
        let n = match tokio::time::timeout(Duration::from_secs(5), stream.read(&mut buf)).await {
            Ok(Ok(n)) if n > 0 => n,
            _ => continue,
        };
        let req = String::from_utf8_lossy(&buf[..n]);
        let first_line = req.lines().next().unwrap_or("");
        let path = first_line.split_whitespace().nth(1).unwrap_or("/");

        if !path.starts_with("/callback") {
            let _ = write_http_response(&mut stream, 404, "Not Found").await;
            continue;
        }

        let full_url = Url::parse(&format!("http://127.0.0.1{path}"))
            .map_err(|e| GmailError::OAuth(e.to_string()))?;
        let params: HashMap<String, String> = full_url.query_pairs().into_owned().collect();

        if let Some(err) = params.get("error") {
            let msg = format!("Authorization denied by Google: {err}");
            let _ = write_http_response(&mut stream, 400, &msg).await;
            return Err(GmailError::OAuth(msg));
        }

        let returned_state = params.get("state").map(String::as_str).unwrap_or("");
        if returned_state != expected_state {
            let msg = "Invalid state parameter (request may have expired).";
            let _ = write_http_response(&mut stream, 400, msg).await;
            return Err(GmailError::OAuth(msg.into()));
        }

        if let Some(code) = params.get("code") {
            let html = "<!doctype html><html><head><meta charset='utf-8'><title>Gmail Notifier</title>\
                <style>body{font-family:system-ui,sans-serif;max-width:480px;margin:80px auto;text-align:center;color:#222}\
                h1{color:#1a73e8}</style></head><body>\
                <h1>Sign-in complete!</h1>\
                <p>Gmail Notifier is now connected to your Google account.<br>You can close this tab.</p>\
                </body></html>";
            let _ = write_http_response(&mut stream, 200, html).await;
            return Ok(code.clone());
        }

        let _ = write_http_response(&mut stream, 400, "Missing 'code' parameter").await;
        return Err(GmailError::OAuth("Missing 'code' parameter in callback".into()));
    }
}

async fn write_http_response(
    stream: &mut tokio::net::TcpStream,
    status: u16,
    body: &str,
) -> std::io::Result<()> {
    let (reason, content_type) = if status == 200 {
        ("OK", "text/html; charset=utf-8")
    } else if status == 404 {
        ("Not Found", "text/plain; charset=utf-8")
    } else {
        ("Bad Request", "text/plain; charset=utf-8")
    };
    let resp = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(resp.as_bytes()).await?;
    stream.flush().await
}

fn parse_token_error(status: u16, body: &str) -> GmailError {
    if let Ok(parsed) = serde_json::from_str::<TokenErrorResponse>(body) {
        let code = parsed.error.unwrap_or_else(|| format!("HTTP {status}"));
        let desc = parsed.error_description.unwrap_or_default();
        if desc.is_empty() {
            GmailError::OAuth(code)
        } else {
            GmailError::OAuth(format!("{code}: {desc}"))
        }
    } else {
        let preview: String = body.chars().take(200).collect();
        GmailError::OAuth(format!("HTTP {status}: {preview}"))
    }
}
