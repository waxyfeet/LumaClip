use crate::secrets::{delete_secret, load_secret, save_secret};
use anyhow::{anyhow, Context, Result};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::SeekFrom;
use std::path::Path;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::net::TcpListener;

const YOUTUBE_REFRESH_KEY: &str = "youtube_oauth_refresh_token";
const YOUTUBE_CLIENT_SECRET_KEY: &str = "youtube_oauth_client_secret";
/// How long one stray or idle connection to the sign-in listener may hold it up.
const OAUTH_REQUEST_READ_TIMEOUT: Duration = Duration::from_secs(5);
/// Consecutive failed attempts (network error, 5xx, no progress) before an upload gives up.
const MAX_UPLOAD_ATTEMPTS: u32 = 6;
/// Shown when Google no longer accepts the stored sign-in.
pub const YOUTUBE_REAUTH_MESSAGE: &str =
    "YouTube sign-in has expired or was revoked. Reconnect your YouTube account in Settings.";
const YOUTUBE_UPLOAD_SCOPE: &str = "https://www.googleapis.com/auth/youtube.upload";
const CHUNK_SIZE: usize = 8 * 1024 * 1024; // 8 MiB resumable chunks (Google spec: multiple of 256 KiB)
const OAUTH_CALLBACK_TIMEOUT: Duration = Duration::from_secs(180);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct YouTubeUploadMetadata {
    pub title: String,
    pub description: String,
    /// `"unlisted"` (default), `"private"`, or `"public"`.
    pub privacy_status: String,
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct YouTubeUploadResult {
    pub video_id: String,
    pub url: String,
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    refresh_token: Option<String>,
}

/// Returns `true` if a YouTube OAuth refresh token is currently stored in Windows Credential Manager.
pub fn has_youtube_auth() -> Result<bool> {
    Ok(load_secret(YOUTUBE_REFRESH_KEY)?
        .map(|s| !s.is_empty())
        .unwrap_or(false))
}

/// Removes the stored YouTube sign-in from Windows Credential Manager: the refresh token and
/// the client secret (otherwise a mistyped secret could never be cleared, only replaced).
pub fn disconnect_youtube() -> Result<()> {
    let token = delete_secret(YOUTUBE_REFRESH_KEY);
    let secret = delete_secret(YOUTUBE_CLIENT_SECRET_KEY);
    token.and(secret)
}

/// Stores the OAuth client secret of the user's Google Cloud "Desktop app" client in Windows
/// Credential Manager. An empty value removes it.
pub fn save_youtube_client_secret(secret: &str) -> Result<()> {
    let secret = secret.trim();
    if secret.is_empty() {
        delete_secret(YOUTUBE_CLIENT_SECRET_KEY)
    } else {
        save_secret(YOUTUBE_CLIENT_SECRET_KEY, secret)
    }
}

pub fn has_youtube_client_secret() -> Result<bool> {
    Ok(load_youtube_client_secret()?.is_some())
}

fn load_youtube_client_secret() -> Result<Option<String>> {
    Ok(load_secret(YOUTUBE_CLIENT_SECRET_KEY)?
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty()))
}

/// What one request to the sign-in listener turned out to be.
#[derive(Debug, PartialEq, Eq)]
enum CallbackRequest {
    /// Google's redirect with an authorization code for this sign-in attempt.
    Code(String),
    /// Google's redirect saying the user (or Google) refused.
    Denied(String),
    /// Anything else: another path, a missing or foreign `state`, a favicon request, a port
    /// scan. It is answered and ignored; it must not end the sign-in.
    Unrelated,
}

fn classify_callback(http_req: &str, expected_state: &str) -> CallbackRequest {
    let path = http_req
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .unwrap_or_default();
    if path.split('?').next() != Some("/callback") {
        return CallbackRequest::Unrelated;
    }
    if extract_query_param(http_req, "state").as_deref() != Some(expected_state) {
        return CallbackRequest::Unrelated;
    }
    if let Some(err) = extract_query_param(http_req, "error") {
        return CallbackRequest::Denied(err);
    }
    match extract_query_param(http_req, "code") {
        Some(code) if !code.is_empty() => CallbackRequest::Code(code),
        _ => CallbackRequest::Unrelated,
    }
}

async fn read_http_request_head(socket: &mut tokio::net::TcpStream) -> String {
    let mut buf = vec![0u8; 8192];
    let mut total_read = 0usize;
    let deadline = Instant::now() + OAUTH_REQUEST_READ_TIMEOUT;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let n = match tokio::time::timeout(remaining, socket.read(&mut buf[total_read..])).await {
            Ok(Ok(n)) => n,
            _ => break,
        };
        if n == 0 {
            break;
        }
        total_read += n;
        if buf[..total_read].windows(4).any(|w| w == b"\r\n\r\n") || total_read == buf.len() {
            break;
        }
    }
    String::from_utf8_lossy(&buf[..total_read]).into_owned()
}

fn callback_page(status_line: &str, heading: &str, body_html: &str) -> String {
    format!(
        "HTTP/1.1 {status_line}\r\nContent-Type: text/html; charset=utf-8\r\nConnection: close\r\n\r\n\
         <html><body style='background:#0b0c0f;color:#e2e8f0;font-family:sans-serif;text-align:center;padding:60px'>\
         <h2>{heading}</h2><p>{body_html}</p></body></html>"
    )
}

/// Performs Desktop OAuth 2.0 PKCE sign-in using an ephemeral `127.0.0.1` loopback listener,
/// opening the authorization URL in the user's browser and storing the resulting refresh
/// token in Windows Credential Manager.
///
/// The client secret saved with [`save_youtube_client_secret`] is sent when present. Google's
/// token endpoint requires it for "Desktop app" clients even with PKCE.
pub async fn authorize_youtube_pkce<F>(client_id: &str, open_browser: F) -> Result<()>
where
    F: FnOnce(&str) -> Result<()>,
{
    let client_secret = load_youtube_client_secret()?;
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .context("Failed to bind loopback OAuth listener")?;
    let port = listener.local_addr()?.port();
    let redirect_uri = format!("http://127.0.0.1:{port}/callback");

    let mut verifier_raw = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut verifier_raw);
    let code_verifier = URL_SAFE_NO_PAD.encode(verifier_raw);
    let code_challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(code_verifier.as_bytes()));
    // Ties the redirect to this attempt: anything else that reaches the port is ignored.
    let mut state_raw = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut state_raw);
    let state = URL_SAFE_NO_PAD.encode(state_raw);

    let auth_url = format!(
        "https://accounts.google.com/o/oauth2/v2/auth?\
         client_id={}&redirect_uri={}&response_type=code&\
         scope={}&code_challenge={}&code_challenge_method=S256&\
         state={}&access_type=offline&prompt=consent",
        url_encode(client_id),
        url_encode(&redirect_uri),
        url_encode(YOUTUBE_UPLOAD_SCOPE),
        url_encode(&code_challenge),
        url_encode(&state),
    );

    open_browser(&auth_url)?;

    let deadline = Instant::now() + OAUTH_CALLBACK_TIMEOUT;
    let code = loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let accepted = tokio::time::timeout(remaining, listener.accept())
            .await
            .map_err(|_| anyhow!("Timed out after 180s waiting for Google OAuth browser callback"))?;
        // A connection that was reset before it was accepted is one more stray connection,
        // not the end of the sign-in.
        let Ok((mut socket, _)) = accepted else {
            tokio::time::sleep(Duration::from_millis(50)).await;
            continue;
        };
        let req_text = read_http_request_head(&mut socket).await;
        match classify_callback(&req_text, &state) {
            CallbackRequest::Code(code) => {
                let html = callback_page(
                    "200 OK",
                    "LumaClip Connected to YouTube",
                    "You can close this tab and return to LumaClip Studio.",
                );
                let _ = socket.write_all(html.as_bytes()).await;
                break code;
            }
            CallbackRequest::Denied(oauth_err) => {
                let html = callback_page(
                    "400 Bad Request",
                    "YouTube Sign-In Cancelled",
                    &format!(
                        "Google returned: <code>{}</code>. You can close this tab and return to LumaClip Studio.",
                        html_escape(&oauth_err)
                    ),
                );
                let _ = socket.write_all(html.as_bytes()).await;
                return Err(anyhow!("YouTube authorization denied: {oauth_err}"));
            }
            CallbackRequest::Unrelated => {
                let _ = socket
                    .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                    .await;
            }
        }
    };

    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(60))
        .build()?;
    let mut form: Vec<(&str, &str)> = vec![
        ("client_id", client_id),
        ("code", code.as_str()),
        ("code_verifier", code_verifier.as_str()),
        ("grant_type", "authorization_code"),
        ("redirect_uri", redirect_uri.as_str()),
    ];
    if let Some(secret) = client_secret.as_deref() {
        form.push(("client_secret", secret));
    }
    let resp = client
        .post("https://oauth2.googleapis.com/token")
        .form(&form)
        .send()
        .await
        .map_err(|e| e.without_url())
        .context("Could not reach Google to finish YouTube sign-in")?;

    if !resp.status().is_success() {
        let body = resp.text().await.unwrap_or_default();
        return Err(anyhow!(
            "YouTube token exchange failed: {}",
            describe_token_error(&body, client_secret.is_some())
        ));
    }

    let tok: TokenResponse = resp.json().await?;
    let refresh = tok
        .refresh_token
        .ok_or_else(|| anyhow!("Google OAuth did not return a refresh_token"))?;
    save_secret(YOUTUBE_REFRESH_KEY, &refresh)?;
    Ok(())
}

/// `(error, error_description)` from a Google token-endpoint error body.
fn token_error_fields(body: &str) -> (String, String) {
    let json: serde_json::Value = serde_json::from_str(body).unwrap_or(serde_json::Value::Null);
    let field = |k: &str| json[k].as_str().unwrap_or_default().to_string();
    (field("error"), field("error_description"))
}

fn describe_token_error(body: &str, sent_client_secret: bool) -> String {
    let (error, description) = token_error_fields(body);
    if !sent_client_secret
        && (description.to_ascii_lowercase().contains("client_secret") || error == "invalid_client")
    {
        return "Google requires the client secret of your Desktop OAuth client. Paste it next to the Client ID in Settings and connect again.".to_string();
    }
    match (error.is_empty(), description.is_empty()) {
        (true, _) => body.chars().take(300).collect(),
        (false, true) => error,
        (false, false) => format!("{error}: {description}"),
    }
}

/// Checks that the stored sign-in still works by asking Google for an access token. Cheap,
/// and meant to run before a long export whose only purpose is the upload.
pub async fn verify_youtube_auth(client_id: &str) -> Result<()> {
    let refresh_token = load_secret(YOUTUBE_REFRESH_KEY)?
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow!("YouTube is not signed in yet. Connect your YouTube account in Settings first."))?;
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(30))
        .build()?;
    refresh_access_token(&client, client_id, &refresh_token).await.map(|_| ())
}

/// The byte offset to send next, from the `Range` header of a 308 reply
/// (`bytes=0-8388607` means the next byte is 8388608). No header means nothing is stored.
fn next_offset_from_range(range: Option<&str>) -> u64 {
    range
        .and_then(|r| r.trim().strip_prefix("bytes="))
        .and_then(|r| r.split_once('-'))
        .and_then(|(_, end)| end.trim().parse::<u64>().ok())
        .map(|end| end.saturating_add(1))
        .unwrap_or(0)
}

fn is_retryable_status(code: u16) -> bool {
    matches!(code, 408 | 429 | 500 | 502 | 503 | 504)
}

/// 1 s, 2 s, 4 s … capped at 30 s.
fn retry_delay(attempt: u32) -> Duration {
    Duration::from_secs((1u64 << attempt.saturating_sub(1).min(5)).min(30))
}

fn finished_upload(json: &serde_json::Value) -> Result<YouTubeUploadResult> {
    let video_id = json["id"]
        .as_str()
        .ok_or_else(|| anyhow!("YouTube finalized without video id"))?
        .to_string();
    Ok(YouTubeUploadResult {
        url: format!("https://youtu.be/{video_id}"),
        video_id,
    })
}

enum UploadProgress {
    Finished(YouTubeUploadResult),
    ResumeAt(u64),
}

/// Asks the upload session how many bytes it has stored (`Content-Range: bytes */total`).
async fn query_upload_progress(
    client: &reqwest::Client,
    upload_url: &str,
    access_token: &str,
    total_size: u64,
) -> Result<UploadProgress> {
    let resp = client
        .put(upload_url)
        .bearer_auth(access_token)
        .header("Content-Length", "0")
        .header("Content-Range", format!("bytes */{total_size}"))
        .send()
        .await
        .map_err(|e| e.without_url())?;
    match resp.status().as_u16() {
        200 | 201 => Ok(UploadProgress::Finished(finished_upload(&resp.json().await?)?)),
        308 => Ok(UploadProgress::ResumeAt(next_offset_from_range(
            resp.headers().get("range").and_then(|v| v.to_str().ok()),
        ))),
        code => Err(anyhow!("YouTube upload status query returned {code}")),
    }
}

/// Resumable chunked YouTube Data API v3 upload preserving native 10-bit AV1/HEVC HDR metadata
/// so YouTube automatically processes and serves the clip with the **4K60 HDR** badge.
///
/// A dropped connection or a 5xx reply is retried with backoff from the byte the server
/// reports it has; an access token that expires mid-upload is renewed.
pub async fn upload_youtube_resumable<F>(
    client_id: &str,
    file_path: &Path,
    meta: &YouTubeUploadMetadata,
    mut on_progress: F,
) -> Result<YouTubeUploadResult>
where
    F: FnMut(f32),
{
    let refresh_token = load_secret(YOUTUBE_REFRESH_KEY)?
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow!("YouTube is not signed in yet. Connect your YouTube account in Settings first."))?;

    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(300))
        .build()?;
    let mut access_token = refresh_access_token(&client, client_id, &refresh_token).await?;
    let mut token_fetched_at = Instant::now();

    let total_size = tokio::fs::metadata(file_path).await?.len();
    if total_size == 0 {
        return Err(anyhow!("Cannot upload empty video file"));
    }

    // 1. Initiate Resumable Upload session
    let snippet_body = serde_json::json!({
        "snippet": {
            "title": meta.title,
            "description": meta.description,
            "tags": meta.tags,
            "categoryId": "20", // Gaming
        },
        "status": {
            "privacyStatus": meta.privacy_status,
            "selfDeclaredMadeForKids": false,
        }
    });

    let init_resp = client
        .post("https://www.googleapis.com/upload/youtube/v3/videos?uploadType=resumable&part=snippet,status")
        .bearer_auth(&access_token)
        .header("X-Upload-Content-Length", total_size.to_string())
        .header("X-Upload-Content-Type", "video/mp4")
        .json(&snippet_body)
        .send()
        .await
        .map_err(|e| e.without_url())
        .context("Failed to initiate YouTube resumable upload")?;

    if !init_resp.status().is_success() {
        let status = init_resp.status();
        let body = init_resp.text().await.unwrap_or_default();
        return Err(anyhow!("YouTube upload initiation failed ({status}): {body}"));
    }

    let upload_url = init_resp
        .headers()
        .get("location")
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| anyhow!("YouTube response missing resumable Location header"))?
        .to_string();

    // 2. Stream file in 8 MiB chunks
    let mut file = tokio::fs::File::open(file_path).await?;
    let mut offset = 0u64;
    let mut chunk = vec![0u8; CHUNK_SIZE];
    // Consecutive attempts that stored nothing new.
    let mut failures = 0u32;
    // The offset the access token was last renewed at: one renewal per position, so a
    // server that keeps answering 401 cannot keep the loop alive forever.
    let mut renewed_at_offset: Option<u64> = None;

    while offset < total_size {
        let to_read = (total_size - offset).min(CHUNK_SIZE as u64) as usize;
        // Always position explicitly: after a retry the server may hold less (or more) than
        // was last sent.
        file.seek(SeekFrom::Start(offset)).await?;
        file.read_exact(&mut chunk[..to_read]).await?;
        let end = offset + to_read as u64 - 1;
        let content_range = format!("bytes {offset}-{end}/{total_size}");

        let sent = client
            .put(&upload_url)
            .bearer_auth(&access_token)
            .header("Content-Type", "video/mp4")
            .header("Content-Range", content_range)
            .body(chunk[..to_read].to_vec())
            .send()
            .await;

        let failure: anyhow::Error = match sent {
            Ok(resp) => {
                let code = resp.status().as_u16();
                if code == 200 || code == 201 {
                    on_progress(1.0);
                    return finished_upload(&resp.json().await?);
                } else if code == 308 {
                    let next = next_offset_from_range(
                        resp.headers().get("range").and_then(|v| v.to_str().ok()),
                    )
                    .min(total_size);
                    if next > offset {
                        offset = next;
                        failures = 0;
                        on_progress((offset as f32 / total_size as f32).clamp(0.0, 1.0));
                        continue;
                    }
                    offset = next;
                    anyhow!("YouTube stored no new data for the last chunk")
                } else if code == 401
                    && renewed_at_offset != Some(offset)
                    && token_fetched_at.elapsed() > Duration::from_secs(60)
                {
                    // Access tokens last about an hour; a long upload outlives one.
                    access_token = refresh_access_token(&client, client_id, &refresh_token).await?;
                    token_fetched_at = Instant::now();
                    renewed_at_offset = Some(offset);
                    continue;
                } else if is_retryable_status(code) {
                    anyhow!("YouTube returned {code} for a chunk")
                } else if code == 404 || code == 410 {
                    return Err(anyhow!(
                        "The YouTube upload session expired ({code}). Start the upload again."
                    ));
                } else {
                    let body = resp.text().await.unwrap_or_default();
                    return Err(anyhow!("YouTube chunk rejected ({code}): {body}"));
                }
            }
            // The resumable session URI carries the upload id: keep it out of error text.
            Err(e) => anyhow::Error::new(e.without_url()).context("YouTube chunk upload failed"),
        };

        failures += 1;
        if failures >= MAX_UPLOAD_ATTEMPTS {
            return Err(failure.context(format!(
                "YouTube upload gave up after {MAX_UPLOAD_ATTEMPTS} attempts at {} of {} MB",
                offset / (1024 * 1024),
                total_size / (1024 * 1024)
            )));
        }
        tokio::time::sleep(retry_delay(failures)).await;
        // Find out what actually arrived before sending again.
        match query_upload_progress(&client, &upload_url, &access_token, total_size).await {
            Ok(UploadProgress::Finished(result)) => {
                on_progress(1.0);
                return Ok(result);
            }
            Ok(UploadProgress::ResumeAt(next)) => {
                let next = next.min(total_size);
                if next > offset {
                    failures = 0;
                }
                offset = next;
                on_progress((offset as f32 / total_size as f32).clamp(0.0, 1.0));
            }
            // Still unreachable: keep the offset and let the next attempt decide.
            Err(_) => {}
        }
    }

    // Every byte is stored but the final reply was lost: ask for the result.
    match query_upload_progress(&client, &upload_url, &access_token, total_size).await? {
        UploadProgress::Finished(result) => Ok(result),
        UploadProgress::ResumeAt(_) => Err(anyhow!(
            "YouTube resumable upload reached EOF without final response"
        )),
    }
}

async fn refresh_access_token(
    client: &reqwest::Client,
    client_id: &str,
    refresh_token: &str,
) -> Result<String> {
    let client_secret = load_youtube_client_secret()?;
    let mut form: Vec<(&str, &str)> = vec![
        ("client_id", client_id),
        ("refresh_token", refresh_token),
        ("grant_type", "refresh_token"),
    ];
    if let Some(secret) = client_secret.as_deref() {
        form.push(("client_secret", secret));
    }
    let resp = client
        .post("https://oauth2.googleapis.com/token")
        .form(&form)
        .send()
        .await
        .map_err(|e| e.without_url())
        .context("Could not reach Google to renew the YouTube sign-in")?;
    if !resp.status().is_success() {
        let body = resp.text().await.unwrap_or_default();
        if token_error_fields(&body).0 == "invalid_grant" {
            // Expired (7 days for a Cloud project in "Testing"), revoked, or the password
            // changed. The stored token will never work again: forget it so Settings stops
            // showing CONNECTED.
            let _ = delete_secret(YOUTUBE_REFRESH_KEY);
            return Err(anyhow!(YOUTUBE_REAUTH_MESSAGE));
        }
        return Err(anyhow!(
            "Failed to refresh YouTube access token: {}",
            describe_token_error(&body, client_secret.is_some())
        ));
    }
    let tok: TokenResponse = resp.json().await?;
    Ok(tok.access_token)
}

fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 2);
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        if bytes[i] == b'+' {
            out.push(b' ');
        } else {
            out.push(bytes[i]);
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn html_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

pub fn extract_query_param(http_req: &str, key: &str) -> Option<String> {
    let line = http_req.lines().next()?;
    let path = line.split_whitespace().nth(1)?;
    let query = path.split('?').nth(1)?;
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if percent_decode(k) == key {
                return Some(percent_decode(v));
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_redirect_for_this_sign_in_is_accepted() {
        let good = "GET /callback?state=S1&code=4%2Fabc HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n";
        assert_eq!(classify_callback(good, "S1"), CallbackRequest::Code("4/abc".into()));
        let denied = "GET /callback?error=access_denied&state=S1 HTTP/1.1\r\n\r\n";
        assert_eq!(
            classify_callback(denied, "S1"),
            CallbackRequest::Denied("access_denied".into())
        );
        // None of these may end the sign-in: they used to consume the single accept().
        for stray in [
            "GET /favicon.ico HTTP/1.1\r\n\r\n",
            "GET / HTTP/1.1\r\n\r\n",
            "GET /callback?code=injected HTTP/1.1\r\n\r\n",
            "GET /callback?state=OTHER&code=injected HTTP/1.1\r\n\r\n",
            "GET /callback?state=OTHER&error=access_denied HTTP/1.1\r\n\r\n",
            "GET /callbackX?state=S1&code=x HTTP/1.1\r\n\r\n",
            "GET /callback?state=S1 HTTP/1.1\r\n\r\n",
            "",
        ] {
            assert_eq!(classify_callback(stray, "S1"), CallbackRequest::Unrelated, "{stray:?}");
        }
    }

    #[test]
    fn resume_offset_comes_from_what_the_server_stored() {
        assert_eq!(next_offset_from_range(Some("bytes=0-8388607")), 8_388_608);
        // A partly stored chunk: continue from the stored byte, not from the chunk end.
        assert_eq!(next_offset_from_range(Some("bytes=0-4999999")), 5_000_000);
        assert_eq!(next_offset_from_range(Some(" bytes=0-0 ")), 1);
        // No Range header, or one that cannot be read: nothing is stored.
        assert_eq!(next_offset_from_range(None), 0);
        assert_eq!(next_offset_from_range(Some("garbage")), 0);
    }

    #[test]
    fn retry_policy_is_bounded() {
        assert!(is_retryable_status(503) && is_retryable_status(500) && is_retryable_status(429));
        assert!(!is_retryable_status(400) && !is_retryable_status(403) && !is_retryable_status(308));
        assert_eq!(retry_delay(1), Duration::from_secs(1));
        assert_eq!(retry_delay(3), Duration::from_secs(4));
        assert_eq!(retry_delay(40), Duration::from_secs(30));
    }

    #[test]
    fn token_errors_are_explained() {
        let missing = r#"{"error":"invalid_request","error_description":"client_secret is missing."}"#;
        assert!(describe_token_error(missing, false).contains("client secret"));
        // With a secret sent, the real reason is shown instead of the hint.
        assert_eq!(
            describe_token_error(missing, true),
            "invalid_request: client_secret is missing."
        );
        assert_eq!(
            token_error_fields(r#"{"error":"invalid_grant","error_description":"Token has been expired or revoked."}"#).0,
            "invalid_grant"
        );
        assert_eq!(describe_token_error("<html>502</html>", true), "<html>502</html>");
    }

    #[test]
    fn extract_query_param_decodes_oauth_percent_encoding() {
        let req = "GET /callback?state=abc&code=4%2F0AQlEd8%2Bxyz%3D&scope=https%3A%2F%2Fwww.googleapis.com%2Fauth%2Fyoutube.upload HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n";
        assert_eq!(
            extract_query_param(req, "code").as_deref(),
            Some("4/0AQlEd8+xyz=")
        );
        assert_eq!(
            extract_query_param(req, "scope").as_deref(),
            Some("https://www.googleapis.com/auth/youtube.upload")
        );
        assert_eq!(extract_query_param(req, "missing"), None);
    }

    #[test]
    fn extract_query_param_handles_error_and_plus_spaces() {
        let req = "GET /callback?error=access_denied&error_description=User+cancelled+sign-in HTTP/1.1\r\n\r\n";
        assert_eq!(
            extract_query_param(req, "error").as_deref(),
            Some("access_denied")
        );
        assert_eq!(
            extract_query_param(req, "error_description").as_deref(),
            Some("User cancelled sign-in")
        );
    }
}
