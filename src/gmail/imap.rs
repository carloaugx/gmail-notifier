use crate::config::AppConfig;
use crate::gmail::{GmailError, MailSummary, UnreadSnapshot};
use crate::secrets::normalize_app_password;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use rustls::pki_types::ServerName;
use rustls::{ClientConfig, RootCertStore};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_rustls::client::TlsStream;
use tokio_rustls::TlsConnector;
use zeroize::Zeroizing;

const GMAIL_IMAP_HOST: &str = "imap.gmail.com";
const GMAIL_IMAP_PORT: u16 = 993;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const CMD_TIMEOUT: Duration = Duration::from_secs(15);
const IDLE_KEEPALIVE_TIMEOUT: Duration = Duration::from_secs(600);
const MAX_IMAP_LITERAL_BYTES: usize = 256 * 1024;
const MAX_IMAP_RESPONSE_LINES: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdleOutcome {
    /// Server pushed a mailbox change (new mail, flag change, deletion, etc.).
    MailboxChanged,
    /// Keepalive timeout elapsed with no changes; safe to re-issue IDLE.
    Timeout,
    /// Caller requested cancellation (config reload, sign-out, or shutdown).
    Cancelled,
}

type ImapStream = BufReader<TlsStream<TcpStream>>;

fn build_tls_connector() -> Result<TlsConnector, GmailError> {
    let mut root_store = RootCertStore::empty();
    root_store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());

    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| GmailError::Imap(format!("TLS config error: {e}")))?
        .with_root_certificates(root_store)
        .with_no_client_auth();

    Ok(TlsConnector::from(Arc::new(config)))
}

fn validate_imap_credential(value: &str, label: &str) -> Result<(), GmailError> {
    if value.is_empty() {
        return Err(GmailError::Imap(format!("{label} is empty")));
    }
    if value.chars().any(|c| c.is_control()) {
        return Err(GmailError::Imap(format!(
            "{label} contains invalid control characters"
        )));
    }
    Ok(())
}

async fn connect_and_login(email: &str, raw_password: &str) -> Result<(ImapStream, u32), GmailError> {
    let email = email.trim();
    let password = normalize_app_password(raw_password);
    validate_imap_credential(email, "Email address")?;
    validate_imap_credential(&password, "App password")?;

    let connector = build_tls_connector()?;
    let addr = format!("{GMAIL_IMAP_HOST}:{GMAIL_IMAP_PORT}");
    let tcp = timeout(CONNECT_TIMEOUT, TcpStream::connect(&addr))
        .await
        .map_err(|_| GmailError::Imap("Connection to imap.gmail.com timed out".into()))??;
    let _ = tcp.set_nodelay(true);

    let server_name = ServerName::try_from(GMAIL_IMAP_HOST)
        .map_err(|e| GmailError::Imap(format!("Invalid IMAP server name: {e}")))?
        .to_owned();

    let tls = timeout(CONNECT_TIMEOUT, connector.connect(server_name, tcp))
        .await
        .map_err(|_| GmailError::Imap("TLS handshake with imap.gmail.com timed out".into()))?
        .map_err(|e| GmailError::Imap(format!("TLS error: {e}")))?;

    let mut stream = BufReader::new(tls);

    // Read server greeting (* OK ...)
    let greeting = read_line_timeout(&mut stream).await?;
    if !greeting.starts_with("* OK") {
        return Err(GmailError::Imap(format!(
            "Unexpected IMAP greeting: {}",
            greeting.trim()
        )));
    }

    let mut tag_counter: u32 = 1;
    let quoted_pw = Zeroizing::new(imap_quote(&password)?);
    let login_cmd = Zeroizing::new(format!("LOGIN {} {}", imap_quote(email)?, quoted_pw.as_str()));
    let (_lines, status) = send_command(&mut stream, &mut tag_counter, &login_cmd).await?;
    drop(login_cmd);
    drop(quoted_pw);
    drop(password);

    if !status.to_ascii_uppercase().starts_with("OK") {
        return Err(GmailError::Imap(
            "Authentication failed. Verify your Gmail address, 2-Step Verification, and 16-character App Password.".into(),
        ));
    }

    Ok((stream, tag_counter))
}

/// Verifies IMAP login credentials against `imap.gmail.com:993` without modifying any mailbox state.
pub async fn verify_login(email: &str, raw_password: &str) -> Result<(), GmailError> {
    let (mut stream, mut tag_counter) = connect_and_login(email, raw_password).await?;
    let _ = send_command(&mut stream, &mut tag_counter, "LOGOUT").await;
    Ok(())
}

/// Polls Gmail via a single read-only IMAP over TLS session (`EXAMINE INBOX`) and fetches
/// headers (`BODY.PEEK`) both for newly arrived unread messages (for notifications) and for
/// any uncached top-5 unread messages (for the Tray/Settings preview) without opening a
/// second connection.
pub async fn poll_unread(
    cfg: &AppConfig,
    email: &str,
    raw_password: &str,
    known_ids: &HashSet<String>,
    cached_preview_ids: &HashSet<String>,
    fetch_new_details: bool,
) -> Result<(UnreadSnapshot, Vec<MailSummary>, Vec<MailSummary>), GmailError> {
    let (mut stream, mut tag_counter) = connect_and_login(email, raw_password).await?;

    let result = async {
        // EXAMINE opens the mailbox read-only so messages are never marked as read.
        let (_examine_lines, examine_status) =
            send_command(&mut stream, &mut tag_counter, "EXAMINE INBOX").await?;
        if !examine_status.to_ascii_uppercase().starts_with("OK") {
            return Err(GmailError::Imap(format!(
                "Failed to open INBOX: {examine_status}"
            )));
        }

        let search_cmd = if cfg.primary_inbox_only {
            "UID SEARCH X-GM-RAW \"in:inbox is:unread category:primary\""
        } else {
            "UID SEARCH UNSEEN"
        };
        let (search_lines, search_status) =
            send_command(&mut stream, &mut tag_counter, search_cmd).await?;
        if !search_status.to_ascii_uppercase().starts_with("OK") {
            return Err(GmailError::Imap(format!(
                "IMAP search failed: {search_status}"
            )));
        }

        let unread_ids = parse_search_uids(&search_lines);
        let unread_count = unread_ids.len() as u32;

        // Collect the union of UIDs we need headers for (new notifications + missing top-5 preview)
        let new_uids: Vec<String> = if fetch_new_details {
            unread_ids
                .iter()
                .filter(|uid| !known_ids.contains(*uid))
                .rev()
                .take(5)
                .cloned()
                .collect()
        } else {
            Vec::new()
        };

        let missing_preview_uids: Vec<String> = unread_ids
            .iter()
            .rev()
            .take(5)
            .filter(|uid| !cached_preview_ids.contains(*uid))
            .cloned()
            .collect();

        let mut to_fetch: Vec<String> = Vec::new();
        let mut seen_fetch: HashSet<String> = HashSet::new();
        for uid in new_uids.iter().chain(missing_preview_uids.iter()) {
            if is_valid_uid(uid) && seen_fetch.insert(uid.clone()) {
                to_fetch.push(uid.clone());
            }
        }

        let mut fetched_map: HashMap<String, MailSummary> = HashMap::new();
        for uid in &to_fetch {
            let fetch_cmd = format!(
                "UID FETCH {uid} (X-GM-THRID BODY.PEEK[HEADER.FIELDS (FROM SUBJECT DATE)])"
            );
            match send_command(&mut stream, &mut tag_counter, &fetch_cmd).await {
                Ok((fetch_lines, fetch_status))
                    if fetch_status.to_ascii_uppercase().starts_with("OK") =>
                {
                    fetched_map.insert(uid.clone(), parse_fetch_summary(uid, &fetch_lines));
                }
                Ok((_, fetch_status)) => {
                    tracing::warn!("IMAP FETCH failed for UID {uid}: {fetch_status}");
                }
                Err(err) => {
                    tracing::warn!("IMAP FETCH error for UID {uid}: {err}");
                }
            }
        }

        let new_messages: Vec<MailSummary> = new_uids
            .iter()
            .filter_map(|uid| fetched_map.get(uid).cloned())
            .collect();
        let preview_updates: Vec<MailSummary> = fetched_map.into_values().collect();

        Ok((
            UnreadSnapshot {
                account_email: Some(email.trim().to_string()),
                unread_count,
                unread_ids,
            },
            new_messages,
            preview_updates,
        ))
    }
    .await;

    let _ = send_command(&mut stream, &mut tag_counter, "LOGOUT").await;
    result
}

/// Opens a read-only IMAP `IDLE` session (RFC 2177) on `INBOX` and waits until Gmail
/// pushes a mailbox event (`EXISTS`, `EXPUNGE`, `FETCH`), the keepalive timeout expires,
/// or `cancel` becomes `true`.
pub async fn wait_for_idle_event(
    email: &str,
    raw_password: &str,
    cancel: &mut tokio::sync::watch::Receiver<bool>,
) -> Result<IdleOutcome, GmailError> {
    if *cancel.borrow() {
        return Ok(IdleOutcome::Cancelled);
    }

    let (mut stream, mut tag_counter) = connect_and_login(email, raw_password).await?;

    let outcome = async {
        let (_examine_lines, examine_status) =
            send_command(&mut stream, &mut tag_counter, "EXAMINE INBOX").await?;
        if !examine_status.to_ascii_uppercase().starts_with("OK") {
            return Err(GmailError::Imap(format!(
                "Failed to open INBOX for IDLE: {examine_status}"
            )));
        }

        let tag = format!("A{tag_counter:04}");
        tag_counter = tag_counter.wrapping_add(1);
        let wire = format!("{tag} IDLE\r\n");
        timeout(CMD_TIMEOUT, stream.get_mut().write_all(wire.as_bytes()))
            .await
            .map_err(|_| GmailError::Imap("IMAP IDLE write timed out".into()))??;
        timeout(CMD_TIMEOUT, stream.get_mut().flush())
            .await
            .map_err(|_| GmailError::Imap("IMAP IDLE flush timed out".into()))??;

        // Wait for continuation response (`+ idling`)
        let cont = read_line_timeout(&mut stream).await?;
        if !cont.starts_with('+') {
            return Err(GmailError::Imap(format!(
                "Server rejected IDLE command: {}",
                cont.trim()
            )));
        }

        let deadline = tokio::time::Instant::now() + IDLE_KEEPALIVE_TIMEOUT;
        let idle_result = loop {
            let mut line = String::new();
            tokio::select! {
                changed = cancel.changed() => {
                    if changed.is_err() || *cancel.borrow() {
                        break Ok(IdleOutcome::Cancelled);
                    }
                }
                res = timeout(deadline.saturating_duration_since(tokio::time::Instant::now()), stream.read_line(&mut line)) => {
                    match res {
                        Err(_) => break Ok(IdleOutcome::Timeout),
                        Ok(Err(err)) => break Err(GmailError::Io(err)),
                        Ok(Ok(0)) => break Err(GmailError::Imap("IMAP IDLE connection closed".into())),
                        Ok(Ok(_)) => {
                            let trimmed = line.trim_end_matches(['\r', '\n']);
                            if is_idle_mailbox_event(trimmed) {
                                break Ok(IdleOutcome::MailboxChanged);
                            }
                            if trimmed.starts_with(&format!("{tag} ")) {
                                break Ok(IdleOutcome::Timeout);
                            }
                        }
                    }
                }
            }
        };

        // Gracefully exit IDLE mode before logging out
        let _ = timeout(CMD_TIMEOUT, stream.get_mut().write_all(b"DONE\r\n")).await;
        let _ = timeout(CMD_TIMEOUT, stream.get_mut().flush()).await;
        let tag_prefix = format!("{tag} ");
        for _ in 0..8 {
            match read_line_timeout(&mut stream).await {
                Ok(l) if l.starts_with(&tag_prefix) => break,
                Ok(_) => continue,
                Err(_) => break,
            }
        }

        idle_result
    }
    .await;

    let _ = send_command(&mut stream, &mut tag_counter, "LOGOUT").await;
    outcome
}

fn is_valid_uid(uid: &str) -> bool {
    !uid.is_empty() && uid.chars().all(|c| c.is_ascii_digit())
}

fn is_idle_mailbox_event(line: &str) -> bool {
    let Some(rest) = line.strip_prefix("* ") else {
        return false;
    };
    let mut parts = rest.split_whitespace();
    let Some(num) = parts.next() else {
        return false;
    };
    if !num.chars().all(|c| c.is_ascii_digit()) {
        return false;
    }
    matches!(parts.next(), Some("EXISTS" | "EXPUNGE" | "FETCH"))
}

async fn read_line_timeout(stream: &mut ImapStream) -> Result<String, GmailError> {
    let mut line = String::new();
    let n = timeout(CMD_TIMEOUT, stream.read_line(&mut line))
        .await
        .map_err(|_| GmailError::Imap("IMAP read timed out".into()))??;
    if n == 0 {
        return Err(GmailError::Imap("IMAP server closed the connection".into()));
    }
    Ok(line)
}

async fn send_command(
    stream: &mut ImapStream,
    tag_counter: &mut u32,
    command: &str,
) -> Result<(Vec<String>, String), GmailError> {
    let tag = format!("A{:04}", *tag_counter);
    *tag_counter = tag_counter.wrapping_add(1);

    let wire = Zeroizing::new(format!("{tag} {command}\r\n"));
    timeout(CMD_TIMEOUT, stream.get_mut().write_all(wire.as_bytes()))
        .await
        .map_err(|_| GmailError::Imap("IMAP write timed out".into()))??;
    timeout(CMD_TIMEOUT, stream.get_mut().flush())
        .await
        .map_err(|_| GmailError::Imap("IMAP flush timed out".into()))??;
    drop(wire);

    let mut response_lines = Vec::new();
    let tag_prefix = format!("{tag} ");

    loop {
        if response_lines.len() >= MAX_IMAP_RESPONSE_LINES {
            return Err(GmailError::Imap(
                "IMAP response exceeded maximum line limit".into(),
            ));
        }

        let line = read_line_timeout(stream).await?;
        let trimmed = line.trim_end_matches(['\r', '\n']);

        if let Some(rest) = trimmed.strip_prefix(&tag_prefix) {
            return Ok((response_lines, rest.to_string()));
        }

        // If the line ends with an IMAP literal marker `{123}`, read the exact byte payload.
        if let Some(literal_len) = parse_literal_len(trimmed) {
            if literal_len > MAX_IMAP_LITERAL_BYTES {
                return Err(GmailError::Imap(format!(
                    "IMAP literal size ({literal_len} bytes) exceeds safety limit"
                )));
            }
            let mut buf = vec![0u8; literal_len];
            timeout(CMD_TIMEOUT, stream.read_exact(&mut buf))
                .await
                .map_err(|_| GmailError::Imap("IMAP literal read timed out".into()))??;
            response_lines.push(trimmed.to_string());
            let literal_text = String::from_utf8_lossy(&buf);
            for l in literal_text.lines() {
                response_lines.push(l.to_string());
                if response_lines.len() >= MAX_IMAP_RESPONSE_LINES {
                    break;
                }
            }
        } else {
            response_lines.push(trimmed.to_string());
        }
    }
}

fn parse_literal_len(line: &str) -> Option<usize> {
    let rest = line.strip_suffix('}')?;
    let brace = rest.rfind('{')?;
    rest[brace + 1..].parse::<usize>().ok()
}

fn imap_quote(value: &str) -> Result<String, GmailError> {
    if value.chars().any(|c| c.is_control()) {
        return Err(GmailError::Imap(
            "IMAP quoted string cannot contain control characters".into(),
        ));
    }
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        if matches!(ch, '"' | '\\') {
            out.push('\\');
        }
        out.push(ch);
    }
    out.push('"');
    Ok(out)
}

fn parse_search_uids(lines: &[String]) -> Vec<String> {
    let mut uids = Vec::new();
    for line in lines {
        if let Some(rest) = line.strip_prefix("* SEARCH") {
            for token in rest.split_whitespace() {
                if is_valid_uid(token) {
                    uids.push(token.to_string());
                }
            }
        }
    }
    uids
}

fn parse_fetch_summary(uid: &str, lines: &[String]) -> MailSummary {
    let mut thread_id = String::new();
    let mut unfolded_headers: Vec<String> = Vec::new();

    for line in lines {
        if line.starts_with('*') {
            if let Some(hex_tid) = extract_gm_thrid_hex(line) {
                thread_id = hex_tid;
            }
            continue;
        }
        if line.trim() == ")" || line.trim().is_empty() {
            continue;
        }
        if (line.starts_with(' ') || line.starts_with('\t')) && !unfolded_headers.is_empty() {
            if let Some(last) = unfolded_headers.last_mut() {
                last.push(' ');
                last.push_str(line.trim());
            }
        } else {
            unfolded_headers.push(line.trim().to_string());
        }
    }

    let mut from = String::new();
    let mut subject = String::new();
    let mut date = None;

    for header in unfolded_headers {
        if let Some((name, raw_val)) = header.split_once(':') {
            let val = decode_rfc2047(raw_val.trim());
            if name.eq_ignore_ascii_case("From") {
                from = clean_sender(&val);
            } else if name.eq_ignore_ascii_case("Subject") {
                subject = val;
            } else if name.eq_ignore_ascii_case("Date") {
                date = Some(val);
            }
        }
    }

    if from.is_empty() {
        from = "Unknown sender".to_string();
    }
    if subject.is_empty() {
        subject = "(No subject)".to_string();
    }

    MailSummary {
        id: uid.to_string(),
        thread_id,
        from,
        subject,
        snippet: String::new(),
        date,
    }
}

fn extract_gm_thrid_hex(line: &str) -> Option<String> {
    let idx = line.find("X-GM-THRID ")?;
    let digits: String = line[idx + 11..]
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    let dec = digits.parse::<u64>().ok()?;
    Some(format!("{dec:x}"))
}

fn clean_sender(raw: &str) -> String {
    if let Some((name_part, _)) = raw.split_once('<') {
        let trimmed = name_part.trim().trim_matches('"').trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    raw.trim().trim_matches('<').trim_matches('>').to_string()
}

/// Decodes RFC 2047 encoded-words (`=?charset?B?...?=` and `=?charset?Q?...?=`),
/// supporting UTF-8, ISO-8859-1 / Latin-1, and Windows-1252.
fn decode_rfc2047(input: &str) -> String {
    let mut out = String::new();
    let mut rest = input;

    while let Some(start) = rest.find("=?") {
        let before = &rest[..start];
        // Collapse linear whitespace between adjacent encoded words
        if !(out.ends_with('\0') && before.trim().is_empty()) {
            out.push_str(before.trim_end_matches('\0'));
        }
        let after_start = &rest[start + 2..];
        let Some(end) = after_start.find("?=") else {
            out.push_str(&rest[start..]);
            return out.replace('\0', "");
        };
        let token = &after_start[..end];
        let mut parts = token.splitn(3, '?');
        let (charset, encoding, payload) = match (parts.next(), parts.next(), parts.next()) {
            (Some(c), Some(e), Some(p)) => (c, e, p),
            _ => {
                out.push_str(&rest[start..start + 2 + end + 2]);
                rest = &after_start[end + 2..];
                continue;
            }
        };

        let decoded_bytes = if encoding.eq_ignore_ascii_case("B") {
            BASE64_STANDARD.decode(payload).ok()
        } else if encoding.eq_ignore_ascii_case("Q") {
            Some(decode_q_bytes(payload))
        } else {
            None
        };

        match decoded_bytes {
            Some(bytes) => {
                out.push_str(&decode_charset_bytes(charset, &bytes));
                out.push('\0');
            }
            None => {
                out.push_str(&rest[start..start + 2 + end + 2]);
            }
        }
        rest = &after_start[end + 2..];
    }

    out.push_str(rest);
    out.replace('\0', "")
}

fn decode_charset_bytes(charset: &str, bytes: &[u8]) -> String {
    let cs = charset.trim().to_ascii_lowercase();
    if cs == "iso-8859-1" || cs == "latin1" || cs == "latin-1" {
        return bytes.iter().map(|&b| b as char).collect();
    }
    if cs == "windows-1252" || cs == "cp1252" {
        return bytes.iter().map(|&b| win1252_to_char(b)).collect();
    }
    String::from_utf8_lossy(bytes).into_owned()
}

fn win1252_to_char(b: u8) -> char {
    match b {
        0x80 => '€',
        0x82 => '‚',
        0x83 => 'ƒ',
        0x84 => '„',
        0x85 => '…',
        0x86 => '†',
        0x87 => '‡',
        0x88 => 'ˆ',
        0x89 => '‰',
        0x8A => 'Š',
        0x8B => '‹',
        0x8C => 'Œ',
        0x8E => 'Ž',
        0x91 => '‘',
        0x92 => '’',
        0x93 => '“',
        0x94 => '”',
        0x95 => '•',
        0x96 => '–',
        0x97 => '—',
        0x98 => '˜',
        0x99 => '™',
        0x9A => 'š',
        0x9B => '›',
        0x9C => 'œ',
        0x9E => 'ž',
        0x9F => 'Ÿ',
        other => other as char,
    }
}

fn decode_q_bytes(input: &str) -> Vec<u8> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'_' {
            out.push(b' ');
            i += 1;
        } else if bytes[i] == b'=' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
            out.push(bytes[i]);
            i += 1;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    out
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_imap_strings_safely_and_rejects_control_chars() {
        assert_eq!(imap_quote(r#"a"b\c"#).unwrap(), r#""a\"b\\c""#);
        assert!(imap_quote("user@gmail.com\r\nEXPUNGE").is_err());
        assert!(imap_quote("abc\0def").is_err());
    }

    #[test]
    fn parses_search_uids() {
        let lines = vec!["* SEARCH 101 202 303".to_string()];
        assert_eq!(parse_search_uids(&lines), vec!["101", "202", "303"]);
    }

    #[test]
    fn parses_fetch_summary_and_thrid() {
        let lines = vec![
            "* 1 FETCH (X-GM-THRID 1795860000000000000 UID 42 BODY[HEADER.FIELDS (FROM SUBJECT DATE)] {88}".to_string(),
            "From: \"Alice\" <alice@example.com>".to_string(),
            "Subject: =?UTF-8?Q?Hello_World!?=".to_string(),
            "Date: Sun, 20 Dec 2026 10:00:00 +0100".to_string(),
            ")".to_string(),
        ];
        let summary = parse_fetch_summary("42", &lines);
        assert_eq!(summary.id, "42");
        assert_eq!(summary.from, "Alice");
        assert_eq!(summary.subject, "Hello World!");
        assert_eq!(summary.thread_id, format!("{:x}", 1795860000000000000u64));
    }

    #[test]
    fn decodes_rfc2047_utf8_latin1_and_win1252() {
        assert_eq!(decode_rfc2047("=?UTF-8?B?Q2lhbyBtb25kbw==?="), "Ciao mondo");
        assert_eq!(
            decode_rfc2047("=?ISO-8859-1?Q?Fattura_perch=E9_citt=E0?="),
            "Fattura perché città"
        );
        assert_eq!(
            decode_rfc2047("=?windows-1252?Q?Totale:_10=80?="),
            "Totale: 10€"
        );
    }

    #[test]
    fn parses_literal_length() {
        assert_eq!(parse_literal_len("* 1 FETCH (BODY[] {123}"), Some(123));
        assert_eq!(parse_literal_len("* SEARCH 1 2 3"), None);
    }

    #[test]
    fn detects_idle_mailbox_events() {
        assert!(is_idle_mailbox_event("* 12 EXISTS"));
        assert!(is_idle_mailbox_event("* 3 EXPUNGE"));
        assert!(is_idle_mailbox_event("* 7 FETCH (FLAGS (\\Seen))"));
        assert!(!is_idle_mailbox_event("* OK Still here"));
        assert!(!is_idle_mailbox_event("* 1 RECENT"));
        assert!(!is_idle_mailbox_event("A0003 OK IDLE terminated"));
    }
}
