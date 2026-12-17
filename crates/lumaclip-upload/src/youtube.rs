use crate::secrets::{delete_secret, load_secret, save_secret};
use anyhow::{anyhow, Context, Result};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::Path;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const YOUTUBE_REFRESH_KEY: &str = "youtube_oauth_refresh_token";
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

/// Removes the stored YouTube OAuth refresh token from Windows Credential Manager.
pub fn disconnect_youtube() -> Result<()> {
    delete_secret(YOUTUBE_REFRESH_KEY)
}

/// Performs Desktop OAuth 2.0 PKCE sign-in using an ephemeral `127.0.0.1` loopback listener,
/// returning the OAuth authorization URL to open in the user's browser and storing the resulting
/// refresh token securely in Windows Credential Manager.
pub async fn authorize_youtube_pkce<F>(client_id: &str, open_browser: F) -> Result<()>
where
    F: FnOnce(&str) -> Result<()>,
{
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .context("Failed to bind loopback OAuth listener")?;
    let port = listener.local_addr()?.port();
    let redirect_uri = format!("http://127.0.0.1:{port}/callback");

    let mut verifier_raw = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut verifier_raw);
    let code_verifier = URL_SAFE_NO_PAD.encode(verifier_raw);
    let code_challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(code_verifier.as_bytes()));

    let auth_url = format!(
        "https://accounts.google.com/o/oauth2/v2/auth?\
         client_id={}&redirect_uri={}&response_type=code&\
         scope={}&code_challenge={}&code_challenge_method=S256&\
         access_type=offline&prompt=consent",
        url_encode(client_id),
        url_encode(&redirect_uri),
        url_encode(YOUTUBE_UPLOAD_SCOPE),
        url_encode(&code_challenge),
    );

    open_browser(&auth_url)?;

    let (mut socket, _) = tokio::time::timeout(OAUTH_CALLBACK_TIMEOUT, listener.accept())
        .await
        .map_err(|_| anyhow!("Timed out after 180s waiting for Google OAuth browser callback"))?
        .context("Failed accepting Google OAuth browser callback")?;

    let mut buf = vec![0u8; 8192];
    let mut total_read = 0usize;
    loop {
        let n = tokio::time::timeout(
            OAUTH_CALLBACK_TIMEOUT,
            socket.read(&mut buf[total_read..]),
        )
        .await
        .map_err(|_| anyhow!("Timed out after 180s reading Google OAuth callback request"))??;
        if n == 0 {
            break;
        }
        total_read += n;
        if buf[..total_read].windows(4).any(|w| w == b"\r\n\r\n") || total_read == buf.len() {
            break;
        }
    }
    let req_text = String::from_utf8_lossy(&buf[..total_read]);

    if let Some(oauth_err) = extract_query_param(&req_text, "error") {
        let safe_err = html_escape(&oauth_err);
        let html = format!(
            "HTTP/1.1 400 Bad Request\r\nContent-Type: text/html; charset=utf-8\r\nConnection: close\r\n\r\n\
             <html><body style='background:#0b0c0f;color:#e2e8f0;font-family:sans-serif;text-align:center;padding:60px'>\
             <h2>YouTube Sign-In Cancelled</h2><p>Google returned: <code>{safe_err}</code>. You can close this tab and return to LumaClip Studio.</p></body></html>"
        );
        let _ = socket.write_all(html.as_bytes()).await;
        return Err(anyhow!("YouTube authorization denied: {oauth_err}"));
    }

    let Some(code) = extract_query_param(&req_text, "code") else {
        let html = "HTTP/1.1 400 Bad Request\r\nContent-Type: text/html; charset=utf-8\r\nConnection: close\r\n\r\n\
                    <html><body style='background:#0b0c0f;color:#e2e8f0;font-family:sans-serif;text-align:center;padding:60px'>\
                    <h2>Missing Authorization Code</h2><p>You can close this tab and try again in LumaClip Studio.</p></body></html>";
        let _ = socket.write_all(html.as_bytes()).await;
        return Err(anyhow!(
            "OAuth callback did not contain an authorization code"
        ));
    };

    let html = "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nConnection: close\r\n\r\n\
                <html><body style='background:#0b0c0f;color:#e2e8f0;font-family:sans-serif;text-align:center;padding:60px'>\
                <h2>LumaClip Connected to YouTube</h2><p>You can close this tab and return to LumaClip Studio.</p></body></html>";
    let _ = socket.write_all(html.as_bytes()).await;

    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(60))
        .build()?;
    let resp = client
        .post("https://oauth2.googleapis.com/token")
        .form(&[
            ("client_id", client_id),
            ("code", code.as_str()),
            ("code_verifier", code_verifier.as_str()),
            ("grant_type", "authorization_code"),
            ("redirect_uri", redirect_uri.as_str()),
        ])
        .send()
        .await?;

    if !resp.status().is_success() {
        let body = resp.text().await.unwrap_or_default();
        return Err(anyhow!("YouTube token exchange failed: {body}"));
    }

    let tok: TokenResponse = resp.json().await?;
    let refresh = tok
        .refresh_token
        .ok_or_else(|| anyhow!("Google OAuth did not return a refresh_token"))?;
    save_secret(YOUTUBE_REFRESH_KEY, &refresh)?;
    Ok(())
}

/// Resumable chunked YouTube Data API v3 upload preserving native 10-bit AV1/HEVC HDR metadata
/// so YouTube automatically processes and serves the clip with the **4K60 HDR** badge.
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
        .ok_or_else(|| anyhow!("YouTube is not signed in yet. Connect your YouTube account in Settings first."))?;

    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(300))
        .build()?;
    let access_token = refresh_access_token(&client, client_id, &refresh_token).await?;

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

    while offset < total_size {
        let to_read = (total_size - offset).min(CHUNK_SIZE as u64) as usize;
        file.read_exact(&mut chunk[..to_read]).await?;
        let end = offset + to_read as u64 - 1;
        let content_range = format!("bytes {offset}-{end}/{total_size}");

        let resp = client
            .put(&upload_url)
            .bearer_auth(&access_token)
            .header("Content-Type", "video/mp4")
            .header("Content-Range", content_range)
            .body(chunk[..to_read].to_vec())
            .send()
            .await
            // The resumable session URI carries the upload id: keep it out of error text.
            .map_err(|e| e.without_url())
            .context("YouTube chunk upload failed")?;

        let code = resp.status().as_u16();
        offset += to_read as u64;
        on_progress((offset as f32 / total_size as f32).clamp(0.0, 1.0));

        if code == 200 || code == 201 {
            let json: serde_json::Value = resp.json().await?;
            let video_id = json["id"]
                .as_str()
                .ok_or_else(|| anyhow!("YouTube finalized without video id"))?
                .to_string();
            return Ok(YouTubeUploadResult {
                url: format!("https://youtu.be/{video_id}"),
                video_id,
            });
        } else if code != 308 {
            let body = resp.text().await.unwrap_or_default();
            return Err(anyhow!("YouTube chunk rejected ({code}): {body}"));
        }
    }

    Err(anyhow!("YouTube resumable upload reached EOF without final response"))
}

async fn refresh_access_token(
    client: &reqwest::Client,
    client_id: &str,
    refresh_token: &str,
) -> Result<String> {
    let resp = client
        .post("https://oauth2.googleapis.com/token")
        .form(&[
            ("client_id", client_id),
            ("refresh_token", refresh_token),
            ("grant_type", "refresh_token"),
        ])
        .send()
        .await?;
    if !resp.status().is_success() {
        let body = resp.text().await.unwrap_or_default();
        return Err(anyhow!("Failed to refresh YouTube access token: {body}"));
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
