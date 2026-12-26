use crate::commands::editor::prepared_in;
use crate::state::load_config_for;
use lumaclip_core::{is_safe_id, ClipCatalog, LumaClipPaths};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tokio::fs::File;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt, SeekFrom};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;

type VideoPathCache = Arc<RwLock<HashMap<String, PathBuf>>>;

const MAX_HEADER_BYTES: usize = 16 * 1024;
const STREAM_BUF_BYTES: usize = 256 * 1024;
const HEADER_READ_TIMEOUT: Duration = Duration::from_secs(5);
/// The Library can ask for hundreds of pictures at once. This many files are open for them
/// at a time.
static PICTURES: Semaphore = Semaphore::const_new(8);
/// So many small pictures of screenshots are made at a time: a game may be running.
static MAKING_SMALL: Semaphore = Semaphore::const_new(2);

/// Lightweight local HTTP/1.1 Range-capable media server (`127.0.0.1:<port>`) serving:
/// - `/video/<clip_id>` -> direct Range-capable playback of the original `.mp4` (<150 ms editor open)
/// - `/thumb/<clip_id>` -> tone-mapped WebP thumbnail
/// - `/filmstrip/<clip_id>/<idx>` -> timeline filmstrip JPEG frames
/// - `/proxy/<clip_id>` -> optional on-demand GPU tone-mapped H.264 preview proxy
/// - `/audio/<clip_id>/<track_idx>` -> demuxed `.m4a` audio lanes for real-time Web Audio mixing
/// - `/picture/<screenshot_id>` -> the PNG of a screenshot
/// - `/shot/<screenshot_id>` -> a small WebP of it, made when it is asked for the first time
/// - `/friend/<clip_id>` -> the picture of a clip as a friend's normal screen shows it
/// - `/proof/<name>.mp4` -> the film of the last seconds that proves the recorder works
///
/// A picture asked for with a version (`?v=...`) may be kept by the window: another picture
/// gets another version. The filmstrip, the proxy and the audio lanes are made from one file of
/// a clip, and are only there under the version of that file.
///
/// Every path is prefixed with a random per-launch token (`/<token>/video/<clip_id>`), handed
/// only to the Studio window. Without it any web page open in the user's browser could read
/// clips from this port once it learned a clip id, and ids are written to the log.
pub async fn start_media_server(paths: LumaClipPaths) -> anyhow::Result<MediaServer> {
    // Films of the last session. Nobody can ask for them any more.
    let _ = tokio::fs::remove_dir_all(paths.proof_dir()).await;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let video_cache: VideoPathCache = Arc::new(RwLock::new(HashMap::new()));
    // UUID v4 is filled from the OS random generator: 122 unpredictable bits.
    let token: Arc<str> = Arc::from(uuid::Uuid::new_v4().simple().to_string());
    let conn_token = Arc::clone(&token);

    tokio::spawn(async move {
        loop {
            if let Ok((stream, _)) = listener.accept().await {
                let p = paths.clone();
                let vc = Arc::clone(&video_cache);
                let tk = Arc::clone(&conn_token);
                tokio::spawn(async move {
                    let _ = handle_conn(stream, p, vc, tk, port).await;
                });
            }
        }
    });

    Ok(MediaServer {
        port,
        token: token.to_string(),
    })
}

/// Where the media server listens and the token its paths must start with.
#[derive(Debug, Clone)]
pub struct MediaServer {
    pub port: u16,
    pub token: String,
}

impl MediaServer {
    /// `http://127.0.0.1:<port>/<token>`: append `/video/<id>` and so on.
    pub fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}/{}", self.port, self.token)
    }
}

/// A browser tricked into treating another name as this server (DNS rebinding) still sends
/// that name in `Host`. Only the loopback names are served.
fn host_is_local(host: &str, port: u16) -> bool {
    let host = host.trim().to_ascii_lowercase();
    let own_port = format!(":{port}");
    let name = host.strip_suffix(own_port.as_str()).unwrap_or(&host);
    name == "127.0.0.1" || name == "localhost"
}

/// `/<token>/video/x` -> `/video/x`; `None` when the token is missing or wrong.
fn strip_access_token<'a>(path: &'a str, token: &str) -> Option<&'a str> {
    let rest = path.strip_prefix('/')?.strip_prefix(token)?;
    rest.starts_with('/').then_some(rest)
}

async fn read_http_headers(stream: &mut TcpStream) -> anyhow::Result<Option<String>> {
    let mut buf = Vec::with_capacity(2048);
    let mut tmp = [0u8; 2048];
    let deadline = tokio::time::Instant::now() + HEADER_READ_TIMEOUT;

    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err(anyhow::anyhow!("Timed out reading HTTP request headers"));
        }
        let n = tokio::time::timeout(remaining, stream.read(&mut tmp))
            .await
            .map_err(|_| anyhow::anyhow!("Timed out reading HTTP request headers"))??;
        if n == 0 {
            if buf.is_empty() {
                return Ok(None);
            }
            break;
        }
        if buf.len() + n > MAX_HEADER_BYTES {
            let _ = stream
                .write_all(b"HTTP/1.1 431 Request Header Fields Too Large\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .await;
            return Ok(None);
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            return Ok(Some(String::from_utf8_lossy(&buf[..end + 4]).into_owned()));
        }
    }

    Ok(Some(String::from_utf8_lossy(&buf).into_owned()))
}

async fn handle_conn(
    mut stream: TcpStream,
    paths: LumaClipPaths,
    video_cache: VideoPathCache,
    token: Arc<str>,
    port: u16,
) -> anyhow::Result<()> {
    let Some(req_str) = read_http_headers(&mut stream).await? else {
        return Ok(());
    };

    let mut lines = req_str.lines();
    let first = lines.next().unwrap_or("");
    let mut parts = first.split_whitespace();
    let method = parts.next().unwrap_or("GET");
    let raw_path = parts.next().unwrap_or("/");
    let (clean_path, query) = raw_path.split_once('?').unwrap_or((raw_path, ""));

    let mut range_hdr: Option<String> = None;
    let mut host_hdr: Option<String> = None;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("range") {
                range_hdr = Some(v.trim().to_string());
            } else if k.trim().eq_ignore_ascii_case("host") {
                host_hdr = Some(v.trim().to_string());
            }
        }
    }

    if host_hdr.as_deref().is_some_and(|h| !host_is_local(h, port)) {
        stream
            .write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await?;
        return Ok(());
    }

    if method == "OPTIONS" {
        let resp = "HTTP/1.1 204 No Content\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Allow-Methods: GET, HEAD, OPTIONS\r\nAccess-Control-Allow-Headers: Range\r\nConnection: close\r\n\r\n";
        stream.write_all(resp.as_bytes()).await?;
        return Ok(());
    }

    if method != "GET" && method != "HEAD" {
        stream
            .write_all(b"HTTP/1.1 405 Method Not Allowed\r\nAllow: GET, HEAD, OPTIONS\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await?;
        return Ok(());
    }

    let resolved: Option<(PathBuf, &'static str)> = match strip_access_token(clean_path, &token) {
        Some(route) => resolve_route_async(route, version_in(query), &paths, &video_cache).await,
        None => None,
    };
    let Some((file_path, mime)) = resolved else {
        stream
            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await?;
        return Ok(());
    };

    if !file_path.is_file() {
        stream
            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await?;
        return Ok(());
    }

    // Pictures are small: they are read at once, so that their file is closed again before
    // the window has taken them.
    let picture = if mime.starts_with("image/") {
        let _turn = PICTURES.acquire().await?;
        Some(tokio::fs::read(&file_path).await?)
    } else {
        None
    };
    let total = match &picture {
        Some(picture) => picture.len() as u64,
        None => tokio::fs::metadata(&file_path).await?.len(),
    };
    let cache = cache_rule(picture.is_some(), query);

    let (start, end, is_partial) = if let Some(rh) = range_hdr {
        match parse_byte_range(&rh, total) {
            Ok(parsed) => parsed,
            Err(()) => {
                let resp = format!(
                    "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{total}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                stream.write_all(resp.as_bytes()).await?;
                return Ok(());
            }
        }
    } else if total == 0 {
        (0, 0, false)
    } else {
        (0, total - 1, false)
    };

    let len = if total == 0 { 0 } else { end - start + 1 };
    let headers = if is_partial {
        format!(
            "HTTP/1.1 206 Partial Content\r\n\
             Content-Type: {mime}\r\n\
             Content-Length: {len}\r\n\
             Content-Range: bytes {start}-{end}/{total}\r\n\
             Accept-Ranges: bytes\r\n\
             Cache-Control: {cache}\r\n\
             Access-Control-Allow-Origin: *\r\n\
             Connection: close\r\n\r\n"
        )
    } else {
        format!(
            "HTTP/1.1 200 OK\r\n\
             Content-Type: {mime}\r\n\
             Content-Length: {len}\r\n\
             Accept-Ranges: bytes\r\n\
             Cache-Control: {cache}\r\n\
             Access-Control-Allow-Origin: *\r\n\
             Connection: close\r\n\r\n"
        )
    };
    stream.write_all(headers.as_bytes()).await?;

    if method == "HEAD" || len == 0 {
        return Ok(());
    }

    if let Some(picture) = picture {
        stream.write_all(&picture[start as usize..=end as usize]).await?;
        return Ok(());
    }

    let mut file = File::open(&file_path).await?;
    file.seek(SeekFrom::Start(start)).await?;
    let mut remaining = len;
    let mut chunk = vec![0u8; len.min(STREAM_BUF_BYTES as u64) as usize];
    while remaining > 0 {
        let to_read = remaining.min(chunk.len() as u64) as usize;
        let read_n = file.read(&mut chunk[..to_read]).await?;
        if read_n == 0 {
            break;
        }
        stream.write_all(&chunk[..read_n]).await?;
        remaining -= read_n as u64;
    }
    Ok(())
}

/// Empty when none is asked for.
fn version_in(query: &str) -> &str {
    query.split('&').find_map(|part| part.strip_prefix("v=")).unwrap_or_default()
}

fn cache_rule(is_picture: bool, query: &str) -> &'static str {
    if is_picture && !version_in(query).is_empty() {
        "private, max-age=31536000, immutable"
    } else {
        "no-store"
    }
}

async fn resolve_route_async(
    path: &str,
    version: &str,
    paths: &LumaClipPaths,
    video_cache: &VideoPathCache,
) -> Option<(PathBuf, &'static str)> {
    if let Some(static_hit) = resolve_route(path, version, paths) {
        return Some(static_hit);
    }
    let segs: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    if let ["video", id] = segs.as_slice() {
        if is_safe_id(id) {
            if let Ok(guard) = video_cache.read() {
                if let Some(cached) = guard.get(*id) {
                    if cached.is_file() {
                        return Some((cached.clone(), "video/mp4"));
                    }
                }
            }
            let db_file = paths.db_file.clone();
            let clip_id = (*id).to_string();
            let clip_path = tokio::task::spawn_blocking(move || {
                ClipCatalog::open(&db_file)
                    .ok()
                    .and_then(|cat| cat.get_clip(&clip_id).ok().flatten())
                    .map(|c| c.file_path)
            })
            .await
            .ok()
            .flatten();
            if let Some(ref p) = clip_path {
                if let Ok(mut guard) = video_cache.write() {
                    guard.insert((*id).to_string(), p.clone());
                }
            }
            return clip_path.map(|p| (p, "video/mp4"));
        }
    }
    match segs.as_slice() {
        ["picture", id] if is_safe_id(id) => Some((screenshot_file(paths, id).await?, "image/png")),
        ["shot", id] if is_safe_id(id) => small_screenshot(paths, id).await,
        _ => None,
    }
}

/// Also of one that was deleted, for as long as Undo can bring it back: the window shows it
/// again before the catalogue does.
async fn screenshot_file(paths: &LumaClipPaths, id: &str) -> Option<PathBuf> {
    let (db_file, id) = (paths.db_file.clone(), id.to_string());
    let look = move || Some(ClipCatalog::open(&db_file).ok()?.get_screenshot(&id).ok()??.file_path);
    tokio::task::spawn_blocking(look).await.ok()?
}

/// The small picture of a screenshot, or the screenshot itself when none can be made.
async fn small_screenshot(paths: &LumaClipPaths, id: &str) -> Option<(PathBuf, &'static str)> {
    let small = paths.thumbnails_dir.join(format!("{id}.webp"));
    if small.is_file() {
        return Some((small, "image/webp"));
    }
    let picture = screenshot_file(paths, id).await?;
    let _turn = MAKING_SMALL.acquire().await.ok()?;
    let paths = paths.clone();
    let make = move || {
        let ffmpeg = load_config_for(&paths).ok().and_then(|config| config.ffmpeg_path);
        match lumaclip_export::make_small_picture(&picture, &small, ffmpeg.as_deref()) {
            Ok(()) => (small, "image/webp"),
            Err(e) => {
                tracing::warn!("{e:#}");
                (picture, "image/png")
            }
        }
    };
    tokio::task::spawn_blocking(make).await.ok()
}

fn resolve_route(path: &str, version: &str, paths: &LumaClipPaths) -> Option<(PathBuf, &'static str)> {
    let segs: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    let prepared = |id: &str, file: String| {
        (is_safe_id(id) && is_safe_id(version)).then(|| prepared_in(paths, id, version).join(file))
    };
    let is_number = |idx: &str| !idx.is_empty() && idx.chars().all(|c| c.is_ascii_digit());
    match segs.as_slice() {
        ["thumb", id] if is_safe_id(id) => {
            Some((paths.thumbnails_dir.join(format!("{id}.webp")), "image/webp"))
        }
        ["friend", id] if is_safe_id(id) => Some((paths.friend_still(id), "image/jpeg")),
        ["proof", name] if name.strip_suffix(".mp4").is_some_and(is_safe_id) => {
            Some((paths.proof_dir().join(name), "video/mp4"))
        }
        ["proxy", id] => Some((prepared(id, "proxy.mp4".into())?, "video/mp4")),
        ["filmstrip", id, idx] if is_number(idx) => {
            Some((prepared(id, format!("filmstrip_{idx}.jpg"))?, "image/jpeg"))
        }
        ["audio", id, idx] if is_number(idx) => Some((prepared(id, format!("track_{idx}.m4a"))?, "audio/mp4")),
        _ => None,
    }
}

fn parse_byte_range(hdr: &str, total: u64) -> Result<(u64, u64, bool), ()> {
    let trimmed = hdr.trim();
    let Some(spec) = trimmed
        .strip_prefix("bytes=")
        .or_else(|| trimmed.strip_prefix("BYTES="))
    else {
        return Ok((0, total.saturating_sub(1), false));
    };

    if total == 0 {
        return Err(());
    }

    let first = spec.split(',').next().unwrap_or("").trim();
    let Some((s_raw, e_raw)) = first.split_once('-') else {
        return Err(());
    };
    let s_str = s_raw.trim();
    let e_str = e_raw.trim();

    if s_str.is_empty() {
        // Suffix range: bytes=-N (last N bytes)
        let suffix_len = e_str.parse::<u64>().map_err(|_| ())?;
        if suffix_len == 0 {
            return Err(());
        }
        let count = suffix_len.min(total);
        let start = total - count;
        let end = total - 1;
        return Ok((start, end, true));
    }

    let start = s_str.parse::<u64>().map_err(|_| ())?;
    if start >= total {
        return Err(());
    }

    let end = if e_str.is_empty() {
        total - 1
    } else {
        let parsed_end = e_str.parse::<u64>().map_err(|_| ())?;
        if parsed_end < start {
            return Err(());
        }
        parsed_end.min(total - 1)
    };

    Ok((start, end, true))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use uuid::Uuid;

    async fn request(port: u16, raw: &str) -> String {
        let mut s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        s.write_all(raw.as_bytes()).await.unwrap();
        let mut resp = Vec::new();
        s.read_to_end(&mut resp).await.unwrap();
        String::from_utf8_lossy(&resp).into_owned()
    }

    #[test]
    fn only_loopback_host_names_and_the_right_token_are_accepted() {
        assert!(host_is_local("127.0.0.1:5000", 5000));
        assert!(host_is_local("LocalHost:5000", 5000));
        assert!(host_is_local("127.0.0.1", 5000));
        assert!(!host_is_local("evil.example:5000", 5000));
        assert!(!host_is_local("127.0.0.1.evil.example", 5000));
        assert!(!host_is_local("127.0.0.1:6000", 5000));

        assert_eq!(strip_access_token("/abc/video/x", "abc"), Some("/video/x"));
        assert_eq!(strip_access_token("/abcd/video/x", "abc"), None);
        assert_eq!(strip_access_token("/video/x", "abc"), None);
        assert_eq!(strip_access_token("/abc", "abc"), None);
    }

    #[test]
    fn parse_byte_range_handles_suffix_open_bounded_and_invalid() {
        assert_eq!(parse_byte_range("bytes=-5", 100), Ok((95, 99, true)));
        assert_eq!(parse_byte_range("bytes=-500", 100), Ok((0, 99, true)));
        assert_eq!(parse_byte_range("bytes=-0", 100), Err(()));
        assert_eq!(parse_byte_range("bytes=10-", 100), Ok((10, 99, true)));
        assert_eq!(parse_byte_range("bytes=10-20", 100), Ok((10, 20, true)));
        assert_eq!(parse_byte_range("bytes=90-500", 100), Ok((90, 99, true)));
        assert_eq!(parse_byte_range("bytes=100-105", 100), Err(()));
        assert_eq!(parse_byte_range("bytes=20-10", 100), Err(()));
        assert_eq!(parse_byte_range("bytes=abc-def", 100), Err(()));
        assert_eq!(parse_byte_range("bytes=-5", 0), Err(()));
    }

    #[test]
    fn resolve_route_rejects_empty_audio_index_and_traversal() {
        let root = PathBuf::from("C:\\LumaClipTest");
        let paths = LumaClipPaths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            cache_dir: root.join("cache"),
            default_clips_dir: root.join("Clips"),
            config_file: root.join("config\\config.toml"),
            db_file: root.join("data\\clips.db"),
            ring_file: root.join("cache\\ring.luma"),
            thumbnails_dir: root.join("data\\thumbnails"),
            previews_dir: root.join("cache\\previews"),
        };

        let route = |path: &str| resolve_route(path, "1000-60000", &paths);
        assert!(route("/audio/clip-1/").is_none());
        assert!(route("/audio/clip-1/abc").is_none());
        assert!(route("/filmstrip/clip-1/abc").is_none());
        assert!(route("/proxy/../secret").is_none());
        assert!(route("/thumb/clip_1").is_some());

        // What is made of a recording is only there under the version of that recording.
        let folder = paths.previews_dir.join("clip-1").join("1000-60000");
        assert_eq!(route("/proxy/clip-1").unwrap().0, folder.join("proxy.mp4"));
        assert_eq!(route("/audio/clip-1/0").unwrap().0, folder.join("track_0.m4a"));
        assert_eq!(route("/filmstrip/clip-1/7").unwrap().0, folder.join("filmstrip_7.jpg"));
        for version in ["", "..", "a/b", "C:"] {
            for path in ["/proxy/clip-1", "/audio/clip-1/0", "/filmstrip/clip-1/7"] {
                assert!(resolve_route(path, version, &paths).is_none(), "{path} {version}");
            }
        }

        let friend = route("/friend/clip-1").unwrap();
        assert_eq!(friend, (paths.friend_still("clip-1"), "image/jpeg"));
        let proof = route("/proof/a1b2.mp4").unwrap();
        assert_eq!(proof, (paths.proof_dir().join("a1b2.mp4"), "video/mp4"));
        for outside in [
            "/friend/../clip-1",
            "/friend/",
            "/proof/",
            "/proof/.mp4",
            "/proof/..",
            "/proof/..\\clips.db",
            "/proof/a.b.mp4",
            "/proof/a1b2.mp4/x",
            "/proof/C:x.mp4",
            "/proof/a1b2.db",
        ] {
            assert!(route(outside).is_none(), "{outside}");
        }
    }

    #[test]
    fn only_a_picture_with_a_version_may_be_kept() {
        let kept = "private, max-age=31536000, immutable";
        assert_eq!(cache_rule(true, "v=1766650000"), kept);
        assert_eq!(cache_rule(true, "w=320&v=2"), kept);
        assert_eq!(cache_rule(true, ""), "no-store");
        assert_eq!(cache_rule(true, "v="), "no-store");
        assert_eq!(cache_rule(true, "rev=3"), "no-store");
        assert_eq!(cache_rule(false, "v=1"), "no-store", "a film can be replaced under its name");
    }

    #[tokio::test]
    async fn two_hundred_pictures_at_once_all_arrive() {
        let root = std::env::temp_dir().join(format!("lumaclip_media_many_{}", Uuid::new_v4()));
        let paths = LumaClipPaths {
            config_dir: root.clone(),
            data_dir: root.clone(),
            cache_dir: root.clone(),
            default_clips_dir: root.clone(),
            config_file: root.join("config.toml"),
            db_file: root.join("clips.db"),
            ring_file: root.join("ring.luma"),
            thumbnails_dir: root.join("thumbnails"),
            previews_dir: root.join("previews"),
        };
        std::fs::create_dir_all(&paths.thumbnails_dir).unwrap();
        std::fs::create_dir_all(paths.proof_dir()).unwrap();
        std::fs::write(paths.proof_dir().join("old.mp4"), b"from the last session").unwrap();
        for id in 0..200 {
            std::fs::write(paths.thumbnails_dir.join(format!("c{id}.webp")), format!("picture {id}")).unwrap();
        }
        let server = start_media_server(paths.clone()).await.unwrap();
        assert!(!paths.proof_dir().exists());

        let (port, token) = (server.port, server.token);
        let asked: Vec<_> = (0..200)
            .map(|id| {
                let raw = format!("GET /{token}/thumb/c{id}?v=1 HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
                tokio::spawn(async move { request(port, &raw).await })
            })
            .collect();
        for (id, answer) in asked.into_iter().enumerate() {
            let answer = answer.await.unwrap();
            assert!(answer.starts_with("HTTP/1.1 200 OK"), "{answer}");
            assert!(answer.contains("immutable"), "{answer}");
            assert!(answer.ends_with(&format!("\r\n\r\npicture {id}")), "{answer}");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn a_screenshot_and_its_small_picture_are_served_until_it_is_gone() {
        use lumaclip_core::{chrono::Utc, RawFrame, RawPixelFormat, ScreenshotRecord};
        use lumaclip_export::{write_still, ToneMapParams};

        let root = std::env::temp_dir().join(format!("lumaclip_media_shots_{}", Uuid::new_v4()));
        let paths = LumaClipPaths {
            config_dir: root.clone(),
            data_dir: root.clone(),
            cache_dir: root.clone(),
            default_clips_dir: root.join("clips"),
            config_file: root.join("config.toml"),
            db_file: root.join("clips.db"),
            ring_file: root.join("ring.luma"),
            thumbnails_dir: root.join("thumbnails"),
            previews_dir: root.join("previews"),
        };
        std::fs::create_dir_all(&paths.thumbnails_dir).unwrap();
        let png = root.join("shot.png");
        let (width, height) = (320, 180);
        let data = [60, 40, 200, 255].repeat(width as usize * height as usize);
        let mut frame = RawFrame { width, height, format: RawPixelFormat::Bgra8, data };
        write_still(&mut frame, false, None, &ToneMapParams::default(), &png, None).unwrap();
        let shot = ScreenshotRecord {
            id: "s1".into(),
            title: "Shot".into(),
            game_name: "Game".into(),
            game_exe: "game.exe".into(),
            file_path: png.clone(),
            hdr_original_path: None,
            thumbnail_path: None,
            created_at: Utc::now(),
            width,
            height,
            is_hdr: false,
            peak_nits: 0,
            file_size_bytes: 1,
            starred: false,
        };
        let catalog = ClipCatalog::open(&paths.db_file).unwrap();
        catalog.insert_screenshot(&shot).unwrap();

        let server = start_media_server(paths.clone()).await.unwrap();
        let (port, token) = (server.port, server.token.clone());
        let ask = |path: &str| {
            let raw = format!("GET /{token}{path} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
            async move { request(port, &raw).await }
        };
        let size = std::fs::metadata(&png).unwrap().len();
        let whole = ask("/picture/s1").await;
        assert!(whole.starts_with("HTTP/1.1 200 OK"), "{whole}");
        assert!(whole.contains("Content-Type: image/png") && whole.contains(&format!("Content-Length: {size}\r\n")));
        // A WebP, or the picture itself where there is no FFmpeg.
        let small = ask("/shot/s1?v=1").await;
        assert!(small.starts_with("HTTP/1.1 200 OK") && small.contains("Content-Type: image/"), "{small}");
        let made = paths.thumbnails_dir.join("s1.webp");
        assert_eq!(small.contains("image/webp"), made.is_file());

        for unknown in ["/picture/s2", "/shot/s2", "/picture/../clips.db", "/shot/", "/picture/s1/x"] {
            assert!(ask(unknown).await.starts_with("HTTP/1.1 404"), "{unknown}");
        }
        let now = Utc::now();
        catalog.begin_screenshot_delete("s1", false, now).unwrap();
        assert!(ask("/picture/s1").await.starts_with("HTTP/1.1 200"), "Undo shows it at once");
        let later = now + lumaclip_core::chrono::Duration::seconds(12);
        catalog.finish_screenshot_deletes(later, &mut |_, _| Ok(true)).unwrap();
        assert!(ask("/picture/s1").await.starts_with("HTTP/1.1 404"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn video_route_streams_direct_mp4_with_range_support() {
        use lumaclip_core::{chrono::Utc, ClipCodec, ClipRecord, HdrLightStats};

        let root = std::env::temp_dir().join(format!("lumaclip_media_video_{}", Uuid::new_v4()));
        let thumbs = root.join("thumbnails");
        let previews = root.join("previews");
        std::fs::create_dir_all(&thumbs).unwrap();
        std::fs::create_dir_all(&previews).unwrap();
        let raw_mp4 = root.join("raw_clip.mp4");
        std::fs::write(&raw_mp4, b"ABCDEFGHIJ").unwrap();

        let paths = LumaClipPaths {
            config_dir: root.clone(),
            data_dir: root.clone(),
            cache_dir: root.clone(),
            default_clips_dir: root.clone(),
            config_file: root.join("config.toml"),
            db_file: root.join("clips.db"),
            ring_file: root.join("ring.luma"),
            thumbnails_dir: thumbs,
            previews_dir: previews,
        };

        let db = ClipCatalog::open(&paths.db_file).unwrap();
        db.insert_clip(&ClipRecord {
            id: "vid1".into(),
            title: "Test".into(),
            game_name: "Game".into(),
            game_exe: "game.exe".into(),
            file_path: raw_mp4,
            thumbnail_path: None,
            created_at: Utc::now(),
            duration_ms: 4_000,
            width: 1920,
            height: 1080,
            fps: 60,
            codec: ClipCodec::Av110Bit,
            is_hdr: false,
            hdr_stats: HdrLightStats::default(),
            mastering_display: None,
            file_size_bytes: 10,
            starred: false,
            tracks: vec![],
            markers: vec![],
            nit_timeline: vec![],
            uploads: vec![],
            ..Default::default()
        })
        .unwrap();
        drop(db);

        let server = start_media_server(paths).await.unwrap();
        let (port, token) = (server.port, server.token.clone());
        assert_eq!(server.base_url(), format!("http://127.0.0.1:{port}/{token}"));
        let resp_str = request(
            port,
            &format!("GET /{token}/video/vid1 HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nRange: bytes=2-5\r\n\r\n"),
        )
        .await;
        assert!(resp_str.starts_with("HTTP/1.1 206 Partial Content"));
        assert!(resp_str.contains("Content-Range: bytes 2-5/10"));
        assert!(resp_str.ends_with("\r\n\r\nCDEF"));

        // Without the per-launch token, or with a wrong one, nothing is served.
        for path in ["/video/vid1".to_string(), format!("/{}/video/vid1", "0".repeat(32))] {
            let denied = request(port, &format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")).await;
            assert!(denied.starts_with("HTTP/1.1 404"), "{path}: {denied}");
        }
        // Right token under a foreign Host name (DNS rebinding) is refused too.
        let rebound = request(
            port,
            &format!("GET /{token}/video/vid1 HTTP/1.1\r\nHost: evil.example:{port}\r\n\r\n"),
        )
        .await;
        assert!(rebound.starts_with("HTTP/1.1 403"), "{rebound}");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn head_and_suffix_range_requests_behave_per_http11() {
        let root = std::env::temp_dir().join(format!("lumaclip_media_test_{}", Uuid::new_v4()));
        let thumbs = root.join("thumbnails");
        let previews = root.join("previews");
        std::fs::create_dir_all(&thumbs).unwrap();
        std::fs::create_dir_all(previews.join("clip1").join("7-60")).unwrap();
        std::fs::write(previews.join("clip1").join("7-60").join("proxy.mp4"), b"0123456789").unwrap();

        let paths = LumaClipPaths {
            config_dir: root.clone(),
            data_dir: root.clone(),
            cache_dir: root.clone(),
            default_clips_dir: root.clone(),
            config_file: root.join("config.toml"),
            db_file: root.join("clips.db"),
            ring_file: root.join("ring.luma"),
            thumbnails_dir: thumbs,
            previews_dir: previews,
        };

        let server = start_media_server(paths).await.unwrap();
        let (port, token) = (server.port, server.token);

        // 1. HEAD must return Content-Length: 10 and zero body bytes
        let mut s1 = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        s1.write_all(format!("HEAD /{token}/proxy/clip1?v=7-60 HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").as_bytes())
            .await
            .unwrap();
        let mut head_resp = Vec::new();
        s1.read_to_end(&mut head_resp).await.unwrap();
        let head_str = String::from_utf8_lossy(&head_resp);
        assert!(head_str.starts_with("HTTP/1.1 200 OK"));
        assert!(head_str.contains("Content-Length: 10"));
        assert!(head_str.ends_with("\r\n\r\n"));

        // 2. Suffix range bytes=-4 must return "6789" with 206 Partial Content
        let mut s2 = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        s2.write_all(format!("GET /{token}/proxy/clip1?v=7-60 HTTP/1.1\r\nHost: 127.0.0.1\r\nRange: bytes=-4\r\n\r\n").as_bytes())
            .await
            .unwrap();
        let mut range_resp = Vec::new();
        s2.read_to_end(&mut range_resp).await.unwrap();
        let range_str = String::from_utf8_lossy(&range_resp);
        assert!(range_str.starts_with("HTTP/1.1 206 Partial Content"));
        assert!(range_str.contains("Content-Range: bytes 6-9/10"));
        assert!(range_str.ends_with("\r\n\r\n6789"));

        // 3. Invalid range must return 416
        let mut s3 = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        s3.write_all(format!("GET /{token}/proxy/clip1?v=7-60 HTTP/1.1\r\nHost: 127.0.0.1\r\nRange: bytes=50-60\r\n\r\n").as_bytes())
            .await
            .unwrap();
        let mut r416 = Vec::new();
        s3.read_to_end(&mut r416).await.unwrap();
        assert!(String::from_utf8_lossy(&r416).starts_with("HTTP/1.1 416 Range Not Satisfiable"));

        let _ = std::fs::remove_dir_all(&root);
    }
}
