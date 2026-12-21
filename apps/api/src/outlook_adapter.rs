//! Generic Business Outlook delta reader. Channel fields come from the caller.
//! Mail is only read. Nothing here marks, moves, or categorises a message.
//! The live poll stays off unless `TALLY_OUTLOOK_ADAPTER=1`. Mailbox sign-in is B17.

use crate::eml::parse_eml;
use crate::mail_safe::{sanitize_filename, sha256_hex, write_hashed, TEN_MIB};
use async_trait::async_trait;
use chacha20poly1305::aead::{Aead, KeyInit, OsRng};
use chacha20poly1305::{AeadCore, ChaCha20Poly1305, Key, Nonce};
use serde_json::Value;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const MS365_TOKEN_FILE: &str = "/run/secrets/ms365-tally/token";
pub const MS365_KEY_FILE: &str = "/run/secrets/ms365-tally/key";
const MAIL_SCOPE: &str = "https://graph.microsoft.com/Mail.Read offline_access https://graph.microsoft.com/User.Read";

pub const GRAPH_PREFER: &str = "IdType=\"ImmutableId\"";
pub const PAGE_SIZE: u32 = 50;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdapterChannel {
    pub id: String,
    pub channel_ref: String,
    pub contract: String,
    pub channel_type: String,
    pub connects_via: String,
    pub endpoint_location: String,
    pub parent_folder: String,
    pub folder_name: String,
    pub started_by: String,
    pub sweep_cadence: String,
    pub active: bool,
    pub cursor: Option<String>,
    pub holder_task_id: Option<String>,
    pub updated_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubmitItem {
    pub channel_ref: String,
    pub external_ref: String,
    pub mode: String,
    pub source_type: String,
    pub received_at: String,
    pub title: String,
    pub summary: String,
    pub sender: String,
    pub oversize: String,
    pub original_task_file: Option<String>,
    pub original_hash: String,
    pub preserve_original: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphReply {
    pub status: u16,
    pub retry_after: Option<String>,
    pub body: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdapterReport {
    pub skipped: bool,
    pub failed: bool,
    pub reason: String,
    pub submitted: u32,
}

impl AdapterReport {
    pub fn skipped(reason: &str) -> Self {
        Self {
            skipped: true,
            failed: false,
            reason: reason.to_string(),
            submitted: 0,
        }
    }

    pub fn ok(submitted: u32) -> Self {
        Self {
            skipped: false,
            failed: false,
            reason: String::new(),
            submitted,
        }
    }

    pub fn failed(reason: &str, submitted: u32) -> Self {
        Self {
            skipped: false,
            failed: true,
            reason: safe_sweep_error(reason),
            submitted,
        }
    }
}

#[async_trait]
pub trait GraphClient {
    async fn get(&mut self, url: &str, prefer: &str) -> Result<GraphReply, String>;
}

#[async_trait]
pub trait IntakeSink {
    async fn upload(&mut self, holder_task_id: &str, filename: &str, bytes: &[u8]) -> Result<String, String>;
    async fn submit(&mut self, item: &SubmitItem) -> Result<String, String>;
    async fn finish_sweep(
        &mut self,
        channel: &AdapterChannel,
        cursor: Option<&str>,
        error: Option<&str>,
    ) -> Result<(), String>;
}

pub fn adapter_enabled_flag(value: Option<&str>) -> bool {
    matches!(value.map(str::trim), Some("1"))
}

pub fn adapter_enabled() -> bool {
    adapter_enabled_flag(std::env::var("TALLY_OUTLOOK_ADAPTER").ok().as_deref())
}

pub fn parse_channel(value: &Value) -> Result<AdapterChannel, String> {
    let endpoint = req_str(value, "endpoint_location")?;
    let (parent, folder) = split_folder(&endpoint);
    let cursor = opt_str(value, "cursor_state").filter(|s| !s.is_empty());
    if let Some(cursor) = cursor.as_deref() {
        graph_read_url(cursor)?;
    }
    Ok(AdapterChannel {
        id: req_str(value, "id")?,
        channel_ref: req_str(value, "channel_ref")?,
        contract: req_str(value, "contract")?,
        channel_type: req_str(value, "channel_type")?,
        connects_via: req_str(value, "connects_via")?,
        endpoint_location: endpoint,
        parent_folder: parent,
        folder_name: folder,
        started_by: req_str(value, "started_by")?,
        sweep_cadence: req_str(value, "sweep_cadence")?,
        active: req_bool(value, "active")?,
        cursor,
        holder_task_id: opt_str(value, "original_holder_task").filter(|s| !s.is_empty()),
        updated_at: opt_str(value, "updated_at"),
    })
}

pub fn child_folders_url(parent: &str) -> String {
    let well = if parent.eq_ignore_ascii_case("inbox") {
        "inbox".to_string()
    } else {
        path_segment(parent)
    };
    format!("https://graph.microsoft.com/v1.0/me/mailFolders/{well}/childFolders?$top={PAGE_SIZE}")
}

pub fn initial_delta_url(folder_id: &str) -> String {
    format!(
        "https://graph.microsoft.com/v1.0/me/mailFolders/{}/messages/delta?$top={PAGE_SIZE}",
        path_segment(folder_id)
    )
}

pub fn mime_url(message_id: &str) -> String {
    format!(
        "https://graph.microsoft.com/v1.0/me/messages/{}/$value",
        path_segment(message_id)
    )
}

pub fn graph_read_url(url: &str) -> Result<(), String> {
    let lower = url.to_ascii_lowercase();
    if !url.starts_with("https://graph.microsoft.com/") {
        return Err("graph url refused".into());
    }
    if lower.contains("access_token") || lower.contains("bearer ") || lower.contains("bearer%") {
        return Err("graph url refused".into());
    }
    if lower.contains("/move") || lower.contains("/copy") || lower.contains("categor") {
        return Err("mail change refused".into());
    }
    Ok(())
}

pub fn backoff(status: u16, retry_after: Option<&str>) -> Option<Duration> {
    if status != 429 && status != 503 {
        return None;
    }
    let secs = retry_after
        .and_then(|h| h.trim().parse::<u64>().ok())
        .unwrap_or(1);
    Some(Duration::from_secs(secs.min(60)))
}

pub fn records_health(channel: &AdapterChannel) -> bool {
    channel.active
        && channel.contract != "CEN"
        && channel.channel_type == "business_outlook"
        && channel.connects_via == "speed_service"
}

pub fn handling_summary(channel: &AdapterChannel) -> String {
    format!(
        "Outlook folder {} swept, receipts saved to Tally and matched or left pending.",
        channel.endpoint_location.trim()
    )
}

/// Short sweep failure text. Mail, amounts, addresses and secrets never go on the channel row.
pub fn safe_sweep_error(reason: &str) -> String {
    let flat: String = reason
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let trimmed = flat.split_whitespace().collect::<Vec<_>>().join(" ");
    let lower = trimmed.to_ascii_lowercase();
    let long_word = trimmed.split_whitespace().any(|word| word.len() > 48);
    let amount = trimmed
        .split(|c: char| !c.is_ascii_digit() && c != '.')
        .any(|part| {
            part.contains('.')
                && part.chars().filter(|c| *c == '.').count() == 1
                && part.chars().any(|c| c.is_ascii_digit())
        });
    let leaked = trimmed.is_empty()
        || trimmed.len() > 160
        || long_word
        || amount
        || lower.contains('@')
        || lower.contains("bearer")
        || lower.contains("token")
        || lower.contains("secret")
        || lower.contains("authorization")
        || lower.contains("password")
        || lower.contains("http://")
        || lower.contains("https://")
        || lower.contains("eyj");
    if leaked {
        "sweep failed".to_string()
    } else {
        trimmed
    }
}

fn sweep_success_stamp() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

pub async fn run_adapter<G, S>(
    channel: &AdapterChannel,
    graph: &mut G,
    sink: &mut S,
    files_dir: &Path,
) -> Result<AdapterReport, String>
where
    G: GraphClient + Send,
    S: IntakeSink + Send,
{
    if channel.contract == "CEN" {
        return Err("CEN channel refused".into());
    }
    match sweep_once(channel, graph, sink, files_dir).await {
        Ok(report) => Ok(report),
        Err(reason) => {
            if records_health(channel) {
                let _ = sink.finish_sweep(channel, None, Some(&reason)).await;
            }
            Err(reason)
        }
    }
}

async fn sweep_once<G, S>(
    channel: &AdapterChannel,
    graph: &mut G,
    sink: &mut S,
    files_dir: &Path,
) -> Result<AdapterReport, String>
where
    G: GraphClient + Send,
    S: IntakeSink + Send,
{
    if !channel.active {
        return Ok(AdapterReport::skipped("channel inactive"));
    }
    if channel.channel_type != "business_outlook" || channel.connects_via != "speed_service" {
        return Ok(AdapterReport::skipped(
            "channel is not a business outlook speed service",
        ));
    }
    let (delta, mut cursor_is_resume) = if let Some(cursor) = channel.cursor.as_deref() {
        graph_read_url(cursor)?;
        (cursor.to_string(), true)
    } else {
        let folder = find_folder(graph, &channel.parent_folder, &channel.folder_name).await?;
        (initial_delta_url(&folder), false)
    };
    let mut url = delta;
    let mut submitted = 0;
    let mut next_cursor: Option<String> = None;
    for _ in 0..20 {
        let page = get_json(graph, &url).await?;
        for message in page.get("value").and_then(|v| v.as_array()).into_iter().flatten() {
            if message.get("@removed").is_some() {
                continue;
            }
            let id = message
                .get("id")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "message id missing".to_string())?;
            let received = message
                .get("receivedDateTime")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let subject = message.get("subject").and_then(|v| v.as_str()).unwrap_or("");
            let sender = message
                .pointer("/from/emailAddress/address")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let mime = get_bytes(graph, &mime_url(id)).await?;
            let item = plan_submit(channel, id, &received, subject, sender, &mime, files_dir)?;
            if item.oversize == "false" {
                let holder = channel
                    .holder_task_id
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "holder task is not set".to_string())?;
                let file_id = sink
                    .upload(holder, &sanitize_filename("receipt.eml"), &mime)
                    .await?;
                if !file_id.starts_with("F-") || file_id[2..].is_empty() {
                    return Err("holder file id refused".into());
                }
                let mut stored = item;
                stored.original_task_file = Some(file_id);
                sink.submit(&stored).await?;
            } else {
                sink.submit(&item).await?;
            }
            submitted += 1;
        }
        if let Some(next) = page.get("@odata.nextLink").and_then(|v| v.as_str()) {
            graph_read_url(next)?;
            url = next.to_string();
            cursor_is_resume = true;
            continue;
        }
        if let Some(delta_link) = page.get("@odata.deltaLink").and_then(|v| v.as_str()) {
            graph_read_url(delta_link)?;
            next_cursor = Some(delta_link.to_string());
        }
        break;
    }
    if let Some(cursor) = next_cursor {
        sink.finish_sweep(channel, Some(&cursor), None).await?;
    } else if !cursor_is_resume && submitted == 0 {
        return Err("delta link missing".into());
    } else {
        sink.finish_sweep(channel, None, None).await?;
    }
    Ok(AdapterReport::ok(submitted))
}

fn plan_submit(
    channel: &AdapterChannel,
    id: &str,
    received: &str,
    subject: &str,
    sender: &str,
    mime: &[u8],
    files_dir: &Path,
) -> Result<SubmitItem, String> {
    if received.is_empty() {
        return Err("received time missing".into());
    }
    let path = write_hashed(files_dir, mime).map_err(|_| "could not store the email".to_string())?;
    let hash = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_string();
    if hash != sha256_hex(mime) {
        return Err("stored hash refused".into());
    }
    if let Ok(parsed) = parse_eml(mime) {
        for part in &parsed.parts {
            let keep = !part.inline
                && (part.content_type.starts_with("application/pdf")
                    || part.content_type.starts_with("image/"));
            if keep {
                write_hashed(files_dir, &part.bytes).map_err(|_| "could not store an attachment".to_string())?;
            }
        }
    }
    let title = {
        let clean = subject.replace(['\r', '\n'], " ").trim().to_string();
        if clean.is_empty() {
            "Email receipt".to_string()
        } else {
            clean.chars().take(180).collect()
        }
    };
    let oversize = mime.len() >= TEN_MIB;
    Ok(SubmitItem {
        channel_ref: channel.channel_ref.clone(),
        external_ref: id.to_string(),
        mode: "live".into(),
        source_type: "email".into(),
        received_at: received.to_string(),
        title,
        summary: "Email receipt".into(),
        sender: sender.trim().to_string(),
        oversize: if oversize { "true" } else { "false" }.into(),
        original_task_file: None,
        original_hash: hash,
        preserve_original: "true".into(),
    })
}

pub fn folder_name_matches(display: &str, wanted: &str) -> bool {
    display.trim().eq_ignore_ascii_case(wanted.trim())
}

async fn find_folder<G: GraphClient + Send>(
    graph: &mut G,
    parent: &str,
    name: &str,
) -> Result<String, String> {
    let mut url = child_folders_url(parent);
    for _ in 0..5 {
        let page = get_json(graph, &url).await?;
        if let Some(rows) = page.get("value").and_then(|v| v.as_array()) {
            for row in rows {
                let display = row.get("displayName").and_then(|v| v.as_str()).unwrap_or("");
                if folder_name_matches(display, name) {
                    return row
                        .get("id")
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                        .map(|s| s.to_string())
                        .ok_or_else(|| "folder id missing".to_string());
                }
            }
        }
        if let Some(next) = page.get("@odata.nextLink").and_then(|v| v.as_str()) {
            graph_read_url(next)?;
            url = next.to_string();
            continue;
        }
        break;
    }
    Err("folder was not found".into())
}

async fn get_json<G: GraphClient + Send>(graph: &mut G, url: &str) -> Result<Value, String> {
    let body = get_bytes(graph, url).await?;
    serde_json::from_slice(&body).map_err(|_| "graph page refused".to_string())
}

async fn get_bytes<G: GraphClient + Send>(graph: &mut G, url: &str) -> Result<Vec<u8>, String> {
    graph_read_url(url)?;
    for _ in 0..4 {
        let reply = graph.get(url, GRAPH_PREFER).await?;
        if let Some(wait) = backoff(reply.status, reply.retry_after.as_deref()) {
            tokio::time::sleep(wait).await;
            continue;
        }
        if reply.status == 200 {
            return Ok(reply.body);
        }
        return Err("graph read failed".into());
    }
    Err("graph read failed".into())
}

fn split_folder(endpoint: &str) -> (String, String) {
    match endpoint.split_once('/') {
        Some((parent, folder)) if !folder.is_empty() => (parent.to_string(), folder.to_string()),
        _ => ("Inbox".into(), endpoint.to_string()),
    }
}

fn req_str(value: &Value, key: &str) -> Result<String, String> {
    value
        .get(key)
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .ok_or_else(|| format!("{key} is missing"))
}

fn opt_str(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
}

fn req_bool(value: &Value, key: &str) -> Result<bool, String> {
    match value.get(key) {
        Some(Value::Bool(v)) => Ok(*v),
        Some(Value::String(s)) if s == "true" || s == "false" => Ok(s == "true"),
        _ => Err(format!("{key} is missing")),
    }
}

fn path_segment(value: &str) -> String {
    let mut out = String::new();
    for b in value.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

pub fn token_path() -> PathBuf {
    std::env::var("TALLY_MS365_TOKEN_FILE")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(MS365_TOKEN_FILE))
}

pub fn key_path() -> PathBuf {
    std::env::var("TALLY_MS365_KEY_FILE")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(MS365_KEY_FILE))
}

pub fn mailbox_token_present() -> bool {
    std::fs::metadata(token_path()).map(|m| m.len() > 16).unwrap_or(false)
}

fn identifier(var: &str) -> Result<String, String> {
    let value = std::env::var(var).map_err(|_| format!("{var} is not set"))?;
    let value = value.trim();
    if value.is_empty()
        || value.len() > 80
        || value.chars().any(|c| c.is_whitespace() || c == '/' || c == '=')
    {
        return Err(format!("{var} is not set"));
    }
    Ok(value.to_string())
}

fn token_ok(value: &str) -> bool {
    !value.is_empty() && value.len() <= 8000 && !value.chars().any(|c| c.is_whitespace())
}

pub fn seal_refresh_token(key: &[u8], token: &str) -> Result<Vec<u8>, String> {
    if !token_ok(token) {
        return Err("mailbox sign-in is not stored".into());
    }
    let cipher = cipher(key)?;
    let nonce = ChaCha20Poly1305::generate_nonce(&mut OsRng);
    let ct = cipher
        .encrypt(&nonce, token.as_bytes())
        .map_err(|_| "mailbox sign-in is not stored".to_string())?;
    let mut out = nonce.to_vec();
    out.extend(ct);
    Ok(out)
}

pub fn open_refresh_token(key: &[u8], blob: &[u8]) -> Result<String, String> {
    if blob.len() < 13 {
        return Err("mailbox sign-in is not stored".into());
    }
    let cipher = cipher(key)?;
    let nonce = Nonce::from_slice(&blob[..12]);
    let pt = cipher
        .decrypt(nonce, &blob[12..])
        .map_err(|_| "mailbox sign-in is not stored".to_string())?;
    let text = String::from_utf8(pt).map_err(|_| "mailbox sign-in is not stored".to_string())?;
    if !token_ok(&text) {
        return Err("mailbox sign-in is not stored".into());
    }
    Ok(text)
}

fn cipher(key: &[u8]) -> Result<ChaCha20Poly1305, String> {
    if key.len() != 32 {
        return Err("mailbox sign-in is not stored".into());
    }
    Ok(ChaCha20Poly1305::new(Key::from_slice(key)))
}

pub fn write_secret(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = path.parent().ok_or_else(|| "mailbox sign-in is not stored".to_string())?;
    let mut tmp = parent.to_path_buf();
    tmp.push(".token.tmp");
    {
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(|_| "mailbox sign-in is not stored".to_string())?;
        file.write_all(bytes).map_err(|_| "mailbox sign-in is not stored".to_string())?;
    }
    std::fs::rename(&tmp, path).map_err(|_| "mailbox sign-in is not stored".to_string())?;
    Ok(())
}

pub fn refresh_body(client_id: &str, refresh_token: &str) -> String {
    serde_urlencoded::to_string([
        ("client_id", client_id),
        ("grant_type", "refresh_token"),
        ("refresh_token", refresh_token),
        ("scope", MAIL_SCOPE),
    ])
    .unwrap_or_default()
}

pub fn parse_refresh_response(body: &str) -> Result<(String, Option<String>), String> {
    let value: Value = serde_json::from_str(body).map_err(|_| "mailbox sign-in refresh failed".to_string())?;
    if value.get("error").is_some() {
        return Err("mailbox sign-in refresh failed".into());
    }
    let access = value.get("access_token").and_then(|v| v.as_str()).unwrap_or("");
    if !token_ok(access) {
        return Err("mailbox sign-in refresh failed".into());
    }
    let refresh = value
        .get("refresh_token")
        .and_then(|v| v.as_str())
        .filter(|s| token_ok(s))
        .map(|s| s.to_string());
    Ok((access.to_string(), refresh))
}

fn read_key(path: &Path) -> Result<Vec<u8>, String> {
    let bytes = std::fs::read(path).map_err(|_| "mailbox sign-in is not stored".to_string())?;
    if bytes.len() != 32 {
        return Err("mailbox sign-in is not stored".into());
    }
    Ok(bytes)
}

async fn mailbox_access_token(client: &reqwest::Client) -> Result<String, String> {
    let tenant = identifier("TALLY_AZURE_TENANT_ID")?;
    let client_id = identifier("TALLY_AZURE_CLIENT_ID")?;
    let key = read_key(&key_path())?;
    let path = token_path();
    let blob = std::fs::read(&path).map_err(|_| "mailbox sign-in is not stored".to_string())?;
    let refresh = open_refresh_token(&key, &blob)?;
    let body = refresh_body(&client_id, &refresh);
    if body.contains("client_secret") {
        return Err("mailbox sign-in refresh failed".into());
    }
    let response = client
        .post(format!("https://login.microsoftonline.com/{tenant}/oauth2/v2.0/token"))
        .header("content-type", "application/x-www-form-urlencoded")
        .body(body)
        .send()
        .await
        .map_err(|_| "mailbox sign-in refresh failed".to_string())?;
    let text = response.text().await.map_err(|_| "mailbox sign-in refresh failed".to_string())?;
    let (access, rotated) = parse_refresh_response(&text)?;
    if let Some(next) = rotated {
        if next != refresh {
            write_secret(&path, &seal_refresh_token(&key, &next)?)?;
        }
    }
    Ok(access)
}

pub async fn poll_once() -> AdapterReport {
    if !adapter_enabled() {
        return AdapterReport::skipped("shipped off");
    }
    let report = match live_poll().await {
        Ok(report) => report,
        Err(reason) => AdapterReport::failed(&reason, 0),
    };
    if report.failed {
        tracing::warn!(
            skipped = report.skipped,
            failed = report.failed,
            reason = %report.reason,
            submitted = report.submitted,
            "outlook adapter poll failed"
        );
    }
    report
}

async fn live_poll() -> Result<AdapterReport, String> {
    let client = crate::intake_consumer::stasis_client()?;
    let stasis_token = crate::intake_consumer::load_stasis_token()
        .map_err(|_| "stasis sign-in is not configured".to_string())?;
    let origin = crate::intake_consumer::stasis_origin(
        &std::env::var("STASIS_BASE_URL").unwrap_or_else(|_| crate::intake_consumer::default_origin().to_string()),
    )?;
    let url = format!("{origin}/grok/v1/registers/inbound_channels?limit=50");
    let response = client
        .get(&url)
        .bearer_auth(&stasis_token)
        .send()
        .await
        .map_err(|_| "channel list failed".to_string())?;
    if response.status().as_u16() != 200 {
        return Err("channel list failed".into());
    }
    let page: Value = response.json().await.map_err(|_| "channel list failed".to_string())?;
    let rows = page.get("items").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    let graph_token = match mailbox_access_token(&client).await {
        Ok(token) => token,
        Err(reason) => {
            for row in &rows {
                let Ok(channel) = parse_channel(row) else {
                    continue;
                };
                if !records_health(&channel) {
                    continue;
                }
                let mut sink = HttpSink {
                    client: client.clone(),
                    origin: origin.to_string(),
                    token: stasis_token.clone(),
                };
                if let Err(save_reason) = sink.finish_sweep(&channel, None, Some(&reason)).await {
                    tracing::warn!(reason = %safe_sweep_error(&save_reason), "outlook sweep health save failed");
                }
            }
            return Ok(AdapterReport::failed(&reason, 0));
        }
    };
    let dir = crate::mail_safe::receipt_files_dir();
    let mut submitted = 0;
    let mut failure: Option<String> = None;
    for row in rows {
        let Ok(channel) = parse_channel(&row) else {
            continue;
        };
        let mut graph = HttpGraph {
            client: client.clone(),
            token: graph_token.clone(),
        };
        let mut sink = HttpSink {
            client: client.clone(),
            origin: origin.to_string(),
            token: stasis_token.clone(),
        };
        match run_adapter(&channel, &mut graph, &mut sink, &dir).await {
            Ok(report) => submitted += report.submitted,
            Err(reason) => failure = Some(safe_sweep_error(&reason)),
        }
    }
    if let Some(reason) = failure {
        Ok(AdapterReport::failed(&reason, submitted))
    } else {
        Ok(AdapterReport::ok(submitted))
    }
}

struct HttpGraph {
    client: reqwest::Client,
    token: String,
}

#[async_trait]
impl GraphClient for HttpGraph {
    async fn get(&mut self, url: &str, prefer: &str) -> Result<GraphReply, String> {
        graph_read_url(url)?;
        let response = self
            .client
            .get(url)
            .bearer_auth(&self.token)
            .header("Prefer", prefer)
            .send()
            .await
            .map_err(|_| "graph read failed".to_string())?;
        let status = response.status().as_u16();
        let retry_after = response
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_string());
        let body = response.bytes().await.map_err(|_| "graph read failed".to_string())?.to_vec();
        Ok(GraphReply { status, retry_after, body })
    }
}

struct HttpSink {
    client: reqwest::Client,
    origin: String,
    token: String,
}

#[async_trait]
impl IntakeSink for HttpSink {
    async fn upload(&mut self, holder_task_id: &str, filename: &str, bytes: &[u8]) -> Result<String, String> {
        let url = format!(
            "{}/grok/v1/tasks/{}/files?filename={}",
            self.origin,
            path_segment(holder_task_id),
            path_segment(filename)
        );
        let response = self
            .client
            .post(&url)
            .bearer_auth(&self.token)
            .header("content-type", "application/octet-stream")
            .body(bytes.to_vec())
            .send()
            .await
            .map_err(|_| "upload failed".to_string())?;
        if response.status().as_u16() != 201 && response.status().as_u16() != 200 {
            return Err("upload failed".into());
        }
        let page: Value = response.json().await.map_err(|_| "upload failed".to_string())?;
        page.get("id")
            .and_then(|v| v.as_str())
            .filter(|id| id.starts_with("F-"))
            .map(|id| id.to_string())
            .ok_or_else(|| "holder file id refused".to_string())
    }

    async fn submit(&mut self, item: &SubmitItem) -> Result<String, String> {
        let mut body = serde_json::json!({
            "channel_ref": item.channel_ref,
            "external_ref": item.external_ref,
            "mode": item.mode,
            "source_type": item.source_type,
            "received_at": item.received_at,
            "title": item.title,
            "summary": item.summary,
            "sender": item.sender,
            "oversize": item.oversize,
            "original_hash": item.original_hash,
            "preserve_original": item.preserve_original,
        });
        if let Some(file) = &item.original_task_file {
            body["original_task_file"] = serde_json::json!(file);
        }
        let response = self
            .client
            .post(format!("{}/grok/v1/intake", self.origin))
            .bearer_auth(&self.token)
            .json(&body)
            .send()
            .await
            .map_err(|_| "submit failed".to_string())?;
        if !response.status().is_success() {
            return Err("submit failed".into());
        }
        let page: Value = response.json().await.map_err(|_| "submit failed".to_string())?;
        page.get("intake_ref")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .ok_or_else(|| "submit failed".to_string())
    }

    async fn finish_sweep(
        &mut self,
        channel: &AdapterChannel,
        cursor: Option<&str>,
        error: Option<&str>,
    ) -> Result<(), String> {
        if let Some(cursor) = cursor {
            graph_read_url(cursor)?;
        }
        let mut body = serde_json::json!({
            "handling_summary": handling_summary(channel),
            "last_error": error.map(safe_sweep_error).unwrap_or_default(),
        });
        if error.is_none() {
            body["last_success_at"] = serde_json::json!(sweep_success_stamp());
        }
        if let Some(cursor) = cursor {
            body["cursor_state"] = serde_json::json!(cursor);
        }
        if let Some(updated) = &channel.updated_at {
            body["updated_at"] = serde_json::json!(updated);
        }
        let response = self
            .client
            .patch(format!(
                "{}/grok/v1/registers/inbound_channels/{}",
                self.origin,
                path_segment(&channel.id)
            ))
            .bearer_auth(&self.token)
            .json(&body)
            .send()
            .await
            .map_err(|_| "sweep health save failed".to_string())?;
        if response.status().is_success() {
            Ok(())
        } else {
            Err("sweep health save failed".into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn channel(active: bool) -> AdapterChannel {
        parse_channel(&serde_json::json!({
            "id": "ch-row-1",
            "channel_ref": "CH-TALLY-1",
            "contract": "TALLY",
            "channel_type": "business_outlook",
            "connects_via": "speed_service",
            "endpoint_location": "Inbox/Tally receipts",
            "started_by": "speed_timer",
            "sweep_cadence": "every 5 minutes",
            "active": active,
            "original_holder_task": "holder-task-1",
            "updated_at": "2026-12-02T00:00:00Z"
        }))
        .unwrap()
    }

    struct Script {
        calls: Vec<(String, String)>,
        replies: Mutex<Vec<GraphReply>>,
    }

    #[async_trait]
    impl GraphClient for Script {
        async fn get(&mut self, url: &str, prefer: &str) -> Result<GraphReply, String> {
            self.calls.push((url.to_string(), prefer.to_string()));
            self.replies
                .lock()
                .unwrap()
                .pop()
                .ok_or_else(|| "no scripted reply".to_string())
        }
    }

    struct Sink {
        uploads: Vec<String>,
        items: Vec<SubmitItem>,
        cursor: Option<String>,
        sweep_ok: bool,
        sweep_error: Option<String>,
        summary: Option<String>,
    }

    fn sink() -> Sink {
        Sink {
            uploads: vec![],
            items: vec![],
            cursor: None,
            sweep_ok: false,
            sweep_error: None,
            summary: None,
        }
    }

    #[async_trait]
    impl IntakeSink for Sink {
        async fn upload(&mut self, holder: &str, filename: &str, bytes: &[u8]) -> Result<String, String> {
            assert_eq!(holder, "holder-task-1");
            assert_eq!(filename, "receipt.eml");
            assert!(!bytes.is_empty());
            self.uploads.push(filename.to_string());
            Ok("F-41".into())
        }
        async fn submit(&mut self, item: &SubmitItem) -> Result<String, String> {
            self.items.push(item.clone());
            Ok("IN-1".into())
        }
        async fn finish_sweep(
            &mut self,
            channel: &AdapterChannel,
            cursor: Option<&str>,
            error: Option<&str>,
        ) -> Result<(), String> {
            self.summary = Some(handling_summary(channel));
            if let Some(cursor) = cursor {
                self.cursor = Some(cursor.to_string());
            }
            match error {
                Some(reason) => {
                    self.sweep_ok = false;
                    self.sweep_error = Some(safe_sweep_error(reason));
                }
                None => {
                    self.sweep_ok = true;
                    self.sweep_error = None;
                }
            }
            Ok(())
        }
    }

    fn eml() -> Vec<u8> {
        b"From: cafe@example.test\r\nSubject: Lunch\r\nDate: Tue, 01 Dec 2026 10:00:00 +0000\r\n\
MIME-Version: 1.0\r\nContent-Type: text/plain\r\n\r\nCafe North\r\nTotal 12.40\r\n"
            .to_vec()
    }

    fn reply(status: u16, retry: Option<&str>, body: &[u8]) -> GraphReply {
        GraphReply {
            status,
            retry_after: retry.map(str::to_string),
            body: body.to_vec(),
        }
    }

    #[test]
    fn tally_channel_row_is_inactive_until_sign_in() {
        let row = channel(false);
        assert_eq!(row.channel_ref, "CH-TALLY-1");
        assert_eq!(row.contract, "TALLY");
        assert_eq!(row.folder_name, "Tally receipts");
        assert_eq!(row.parent_folder, "Inbox");
        assert_eq!(row.started_by, "speed_timer");
        assert_eq!(row.sweep_cadence, "every 5 minutes");
        assert!(!row.active);
        assert!(!adapter_enabled_flag(None));
        assert!(!adapter_enabled_flag(Some("0")));
        let off = AdapterReport::skipped("shipped off");
        assert!(off.skipped);
        assert!(!off.failed);
        let failed = AdapterReport::failed("channel list failed", 0);
        assert!(!failed.skipped);
        assert!(failed.failed);
        assert_eq!(failed.reason, "channel list failed");
        let leaked = AdapterReport::failed("from cafe@example.test total 12.40", 0);
        assert_eq!(leaked.reason, "sweep failed");
    }

    #[test]
    fn bearer_cursor_and_mail_changes_are_refused() {
        assert!(graph_read_url("https://graph.microsoft.com/v1.0/x?access_token=abc").is_err());
        assert!(graph_read_url("https://graph.microsoft.com/v1.0/messages/1/move").is_err());
        assert!(initial_delta_url("folder").contains("$top=50"));
        assert_eq!(backoff(429, Some("0")), Some(Duration::from_secs(0)));
        assert_eq!(backoff(503, None), Some(Duration::from_secs(1)));
        assert_eq!(backoff(200, Some("9")), None);
    }

    #[tokio::test]
    async fn inactive_channel_does_not_read_mail() {
        let dir = std::env::temp_dir().join(format!("tally-ad-off-{}", std::process::id()));
        let mut graph = Script {
            calls: vec![],
            replies: Mutex::new(vec![]),
        };
        let mut sink = sink();
        let report = run_adapter(&channel(false), &mut graph, &mut sink, &dir).await.unwrap();
        assert!(report.skipped);
        assert!(graph.calls.is_empty());
        assert!(sink.items.is_empty());
        assert!(!sink.sweep_ok);
        assert!(sink.summary.is_none());
    }

    #[tokio::test]
    async fn first_run_submits_mail_already_in_the_folder() {
        let dir = std::env::temp_dir().join(format!("tally-ad-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let folders = br#"{"value":[{"id":"FOLDER1","displayName":"Tally receipts"}]}"#;
        let page = br#"{"value":[{"id":"AAMkImmutable","subject":"Lunch","receivedDateTime":"2026-12-01T10:00:00Z","from":{"emailAddress":{"address":"cafe@example.test"}}}],"@odata.deltaLink":"https://graph.microsoft.com/v1.0/me/mailFolders/FOLDER1/messages/delta?$deltatoken=opaque-cursor"}"#;
        let mime = eml();
        let mut graph = Script {
            calls: vec![],
            replies: Mutex::new(vec![
                reply(200, None, &mime),
                reply(200, None, page),
                reply(429, Some("0"), b""),
                reply(200, None, folders),
            ]),
        };
        let mut sink = sink();
        let report = run_adapter(&channel(true), &mut graph, &mut sink, &dir).await.unwrap();
        assert_eq!(report.submitted, 1);
        assert!(graph.calls.iter().all(|(_, prefer)| prefer == GRAPH_PREFER));
        assert!(graph.calls.iter().any(|(url, _)| url.contains("$top=50")));
        assert!(graph.calls.iter().all(|(url, _)| !url.contains("/move")));
        assert_eq!(sink.items[0].external_ref, "AAMkImmutable");
        assert_eq!(sink.items[0].source_type, "email");
        assert_eq!(sink.items[0].mode, "live");
        assert_eq!(sink.items[0].oversize, "false");
        assert_eq!(sink.items[0].original_task_file.as_deref(), Some("F-41"));
        assert_eq!(sink.items[0].channel_ref, "CH-TALLY-1");
        assert_eq!(sink.uploads.len(), 1);
        assert_eq!(
            sink.cursor.as_deref(),
            Some("https://graph.microsoft.com/v1.0/me/mailFolders/FOLDER1/messages/delta?$deltatoken=opaque-cursor")
        );
        assert!(sink.sweep_ok);
        assert!(sink.sweep_error.is_none());
        assert_eq!(
            sink.summary.as_deref(),
            Some("Outlook folder Inbox/Tally receipts swept, receipts saved to Tally and matched or left pending.")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn oversize_mail_is_stored_by_hash_and_not_uploaded() {
        let dir = std::env::temp_dir().join(format!("tally-ad-big-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let folders = br#"{"value":[{"id":"FOLDER1","displayName":"Tally receipts"}]}"#;
        let page = br#"{"value":[{"id":"BIG1","subject":"Big","receivedDateTime":"2026-12-01T10:00:00Z","from":{"emailAddress":{"address":"cafe@example.test"}}}],"@odata.deltaLink":"https://graph.microsoft.com/v1.0/me/mailFolders/FOLDER1/messages/delta?$deltatoken=opaque-big"}"#;
        let mime = vec![b'x'; TEN_MIB];
        let mut graph = Script {
            calls: vec![],
            replies: Mutex::new(vec![
                reply(200, None, &mime),
                reply(200, None, page),
                reply(200, None, folders),
            ]),
        };
        let mut sink = sink();
        let report = run_adapter(&channel(true), &mut graph, &mut sink, &dir).await.unwrap();
        assert_eq!(report.submitted, 1);
        assert!(sink.uploads.is_empty());
        assert_eq!(sink.items[0].oversize, "true");
        assert!(sink.items[0].original_task_file.is_none());
        let hash = sha256_hex(&mime);
        assert!(dir.join(&hash).is_file());
        assert!(sink.sweep_ok);
        assert!(sink.sweep_error.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn failed_sweep_records_a_short_error_and_clears_nothing_secret() {
        let dir = std::env::temp_dir();
        let folders = br#"{"value":[]}"#;
        let mut graph = Script {
            calls: vec![],
            replies: Mutex::new(vec![reply(200, None, folders)]),
        };
        let mut sink = sink();
        let err = run_adapter(&channel(true), &mut graph, &mut sink, &dir).await.unwrap_err();
        assert_eq!(err, "folder was not found");
        assert!(sink.cursor.is_none());
        assert!(!sink.sweep_ok);
        assert_eq!(sink.sweep_error.as_deref(), Some("folder was not found"));
        assert_eq!(
            sink.summary.as_deref(),
            Some("Outlook folder Inbox/Tally receipts swept, receipts saved to Tally and matched or left pending.")
        );
    }

    #[test]
    fn sweep_error_drops_mail_amounts_and_secrets() {
        assert_eq!(safe_sweep_error("folder was not found"), "folder was not found");
        assert_eq!(safe_sweep_error("mailbox sign-in refresh failed"), "mailbox sign-in refresh failed");
        assert_eq!(safe_sweep_error("from cafe@example.test total 12.40"), "sweep failed");
        assert_eq!(safe_sweep_error("Bearer opaque-token"), "sweep failed");
        assert_eq!(safe_sweep_error("https://graph.microsoft.com/v1.0/me/messages/AAMk"), "sweep failed");
        assert_eq!(safe_sweep_error(""), "sweep failed");
    }

    #[tokio::test]
    async fn cen_channel_is_refused() {
        let mut row = channel(true);
        row.contract = "CEN".into();
        let dir = std::env::temp_dir();
        let mut graph = Script { calls: vec![], replies: Mutex::new(vec![]) };
        let mut sink = sink();
        let err = run_adapter(&row, &mut graph, &mut sink, &dir).await.unwrap_err();
        assert_eq!(err, "CEN channel refused");
        assert!(graph.calls.is_empty());
        assert!(!sink.sweep_ok);
        assert!(sink.summary.is_none());
    }

    #[test]
    fn folder_match_ignores_ascii_case() {
        assert!(folder_name_matches("Tally Receipts", "Tally receipts"));
        assert!(folder_name_matches("  tally receipts  ", "Tally receipts"));
        assert!(!folder_name_matches("Receipts", "Tally receipts"));
    }

    #[test]
    fn refresh_token_is_sealed_and_the_form_has_no_client_secret() {
        let key = [7u8; 32];
        let sealed = seal_refresh_token(&key, "refresh-token-test").unwrap();
        assert_eq!(open_refresh_token(&key, &sealed).unwrap(), "refresh-token-test");
        let mut tampered = sealed.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 1;
        assert!(open_refresh_token(&key, &tampered).is_err());
        assert!(seal_refresh_token(&key, "has a space").is_err());
        let body = refresh_body("client-id", "refresh-token-test");
        assert!(!body.contains("client_secret"));
        assert!(body.contains("grant_type=refresh_token"));
        let (access, next) = parse_refresh_response(
            r#"{"access_token":"access-token","refresh_token":"refresh-next","token_type":"Bearer"}"#,
        )
        .unwrap();
        assert_eq!(access, "access-token");
        assert_eq!(next.as_deref(), Some("refresh-next"));
        assert!(parse_refresh_response(r#"{"error":"invalid_grant","access_token":"nope"}"#).is_err());
    }
}
