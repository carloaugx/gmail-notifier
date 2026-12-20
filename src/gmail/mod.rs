pub mod api;
pub mod imap;
pub mod oauth;

use serde::{Deserialize, Serialize};
use thiserror::Error;

pub const GMAIL_WEB_URL: &str = "https://mail.google.com/mail/u/0/#inbox";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MailSummary {
    pub id: String,
    pub thread_id: String,
    pub from: String,
    pub subject: String,
    pub snippet: String,
    pub date: Option<String>,
}

impl MailSummary {
    pub fn web_url(&self) -> String {
        if self.thread_id.is_empty() {
            GMAIL_WEB_URL.to_string()
        } else {
            format!("https://mail.google.com/mail/u/0/#inbox/{}", self.thread_id)
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnreadSnapshot {
    pub account_email: Option<String>,
    pub unread_count: u32,
    pub unread_ids: Vec<String>,
}

#[derive(Debug, Error)]
pub enum GmailError {
    #[error("OAuth2 client is not configured (missing client_id)")]
    MissingOAuthClient,
    #[error("Missing refresh token: please sign in with Google again")]
    MissingRefreshToken,
    #[error("App password is not configured in system keyring")]
    MissingAppPassword,
    #[error("Network/HTTP error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("OAuth2 error: {0}")]
    OAuth(String),
    #[error("IMAP error: {0}")]
    Imap(String),
    #[error("Gmail API error ({status}): {body}")]
    Api { status: u16, body: String },
    #[error("Configuration error: {0}")]
    Config(#[from] crate::config::ConfigError),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}
