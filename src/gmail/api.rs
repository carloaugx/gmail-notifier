use crate::config::{AppConfig, OAuthTokens};
use crate::gmail::oauth::ensure_valid_access_token;
use crate::gmail::{GmailError, MailSummary, UnreadSnapshot};
use futures_util::future::join_all;
use reqwest::Client;
use serde::Deserialize;
use std::collections::HashSet;
use std::time::Duration;

const GMAIL_API_BASE: &str = "https://gmail.googleapis.com/gmail/v1/users/me";

#[derive(Debug, Deserialize)]
struct ProfileResponse {
    #[serde(rename = "emailAddress")]
    email_address: String,
}

#[derive(Debug, Deserialize)]
struct MessageListResponse {
    #[serde(default)]
    messages: Vec<MessageRef>,
    #[serde(rename = "nextPageToken")]
    next_page_token: Option<String>,
    #[serde(rename = "resultSizeEstimate", default)]
    result_size_estimate: u32,
}

#[derive(Debug, Deserialize)]
struct MessageRef {
    id: String,
}

#[derive(Debug, Deserialize)]
struct MessageMetadataResponse {
    id: String,
    #[serde(rename = "threadId", default)]
    thread_id: String,
    #[serde(default)]
    snippet: String,
    payload: Option<MessagePayload>,
}

#[derive(Debug, Deserialize)]
struct MessagePayload {
    #[serde(default)]
    headers: Vec<MessageHeader>,
}

#[derive(Debug, Deserialize)]
struct MessageHeader {
    name: String,
    value: String,
}

pub struct GmailClient {
    http: Client,
}

impl GmailClient {
    pub fn new() -> Result<Self, GmailError> {
        let http = Client::builder()
            .user_agent("gmail-notifier-linux/0.1")
            .connect_timeout(Duration::from_secs(8))
            .timeout(Duration::from_secs(15))
            .tcp_nodelay(true)
            .build()?;
        Ok(Self { http })
    }

    pub async fn fetch_profile(&self, access_token: &str) -> Result<String, GmailError> {
        let url = format!("{GMAIL_API_BASE}/profile");
        let parsed: ProfileResponse = self.get_json(&url, access_token).await?;
        Ok(parsed.email_address)
    }

    /// Queries unread messages in a single real-time API call (avoiding stale `labels/INBOX`
    /// counters) and returns `(exact_or_estimated_count, message_ids)`.
    pub async fn fetch_unread_list(
        &self,
        access_token: &str,
        primary_inbox_only: bool,
    ) -> Result<(u32, Vec<String>), GmailError> {
        let query = if primary_inbox_only {
            "in%3Ainbox+is%3Aunread+category%3Aprimary"
        } else {
            "in%3Ainbox+is%3Aunread"
        };
        let url = format!("{GMAIL_API_BASE}/messages?q={query}&maxResults=100");
        let parsed: MessageListResponse = self.get_json(&url, access_token).await?;

        let ids: Vec<String> = parsed.messages.into_iter().map(|m| m.id).collect();
        let count = if parsed.next_page_token.is_none() {
            ids.len() as u32
        } else {
            parsed.result_size_estimate.max(ids.len() as u32)
        };
        Ok((count, ids))
    }

    pub async fn fetch_message_summary(
        &self,
        access_token: &str,
        id: &str,
    ) -> Result<MailSummary, GmailError> {
        let url = format!(
            "{GMAIL_API_BASE}/messages/{id}?format=metadata&metadataHeaders=From&metadataHeaders=Subject&metadataHeaders=Date"
        );
        let parsed: MessageMetadataResponse = self.get_json(&url, access_token).await?;

        let mut from = String::new();
        let mut subject = String::new();
        let mut date = None;

        if let Some(payload) = parsed.payload {
            for h in payload.headers {
                if h.name.eq_ignore_ascii_case("From") {
                    from = clean_sender(&h.value);
                } else if h.name.eq_ignore_ascii_case("Subject") {
                    subject = h.value;
                } else if h.name.eq_ignore_ascii_case("Date") {
                    date = Some(h.value);
                }
            }
        }

        if from.is_empty() {
            from = "Unknown sender".to_string();
        }
        if subject.is_empty() {
            subject = "(No subject)".to_string();
        }

        Ok(MailSummary {
            id: parsed.id,
            thread_id: parsed.thread_id,
            from,
            subject,
            snippet: decode_html_entities(&parsed.snippet),
            date,
        })
    }

    /// Fetches message summaries in parallel for a small list of message IDs.
    pub async fn fetch_summaries_by_ids(
        &self,
        cfg: &AppConfig,
        tokens: &mut OAuthTokens,
        ids: &[String],
    ) -> Result<Vec<MailSummary>, GmailError> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let access_token = ensure_valid_access_token(&self.http, cfg, tokens).await?;
        let futures = ids
            .iter()
            .take(5)
            .map(|id| self.fetch_message_summary(&access_token, id));
        let mut out = Vec::new();
        for res in join_all(futures).await {
            if let Ok(summary) = res {
                out.push(summary);
            }
        }
        Ok(out)
    }

    /// Checks unread emails in one live API call and fetches metadata in parallel only for
    /// newly arrived message IDs (not in `known_ids`) when `fetch_new_details` is true.
    pub async fn poll_unread(
        &self,
        cfg: &AppConfig,
        tokens: &mut OAuthTokens,
        known_ids: &HashSet<String>,
        fetch_new_details: bool,
    ) -> Result<(UnreadSnapshot, Vec<MailSummary>), GmailError> {
        let access_token = ensure_valid_access_token(&self.http, cfg, tokens).await?;

        if tokens.account_email.is_none() {
            if let Ok(email) = self.fetch_profile(&access_token).await {
                tokens.account_email = Some(email);
                let _ = crate::config::save_tokens(tokens);
            }
        }

        let (unread_count, unread_ids) = self
            .fetch_unread_list(&access_token, cfg.primary_inbox_only)
            .await?;

        let mut new_messages = Vec::new();
        if fetch_new_details {
            let new_ids: Vec<&String> = unread_ids
                .iter()
                .filter(|id| !known_ids.contains(*id))
                .take(5)
                .collect();

            if !new_ids.is_empty() {
                let futures = new_ids
                    .into_iter()
                    .map(|id| self.fetch_message_summary(&access_token, id));
                for res in join_all(futures).await {
                    match res {
                        Ok(summary) => new_messages.push(summary),
                        Err(err) => tracing::warn!("Failed to read message metadata: {err}"),
                    }
                }
            }
        }

        let snapshot = UnreadSnapshot {
            account_email: tokens.account_email.clone(),
            unread_count,
            unread_ids,
        };
        Ok((snapshot, new_messages))
    }

    async fn get_json<T: serde::de::DeserializeOwned>(
        &self,
        url: &str,
        access_token: &str,
    ) -> Result<T, GmailError> {
        let resp = self.http.get(url).bearer_auth(access_token).send().await?;
        let status = resp.status();
        let body = resp.text().await?;
        if !status.is_success() {
            return Err(GmailError::Api {
                status: status.as_u16(),
                body,
            });
        }
        serde_json::from_str(&body).map_err(|e| GmailError::Api {
            status: status.as_u16(),
            body: format!("JSON parsing error ({e}): {body}"),
        })
    }
}

fn clean_sender(raw: &str) -> String {
    // Converts `"John Doe" <john@example.com>` -> `John Doe`
    if let Some((name_part, _)) = raw.split_once('<') {
        let trimmed = name_part.trim().trim_matches('"').trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    raw.trim().trim_matches('<').trim_matches('>').to_string()
}

fn decode_html_entities(input: &str) -> String {
    input
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleans_from_header() {
        assert_eq!(clean_sender("\"John Doe\" <john@example.com>"), "John Doe");
        assert_eq!(clean_sender("<only@example.com>"), "only@example.com");
    }

    #[test]
    fn decodes_common_entities() {
        assert_eq!(decode_html_entities("A &amp; B &#39;ok&#39;"), "A & B 'ok'");
    }
}
