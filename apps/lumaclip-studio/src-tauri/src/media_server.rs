use lumaclip_core::{is_safe_id, ClipCatalog, LumaClipPaths};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tokio::fs::File;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt, SeekFrom};
use tokio::net::{TcpListener, TcpStream};

type VideoPathCache = Arc<RwLock<HashMap<String, PathBuf>>>;

const MAX_HEADER_BYTES: usize = 16 * 1024;
const STREAM_BUF_BYTES: usize = 256 * 1024;
const HEADER_READ_TIMEOUT: Duration = Duration::from_secs(5);

/// Lightweight local HTTP/1.1 Range-capable media server (`127.0.0.1:<port>`) serving:
/// - `/video/<clip_id>` -> direct Range-capable playback of the original `.mp4` (<150 ms editor open)
/// - `/thumb/<clip_id>` -> tone-mapped WebP thumbnail
/// - `/filmstrip/<clip_id>/<idx>` -> timeline filmstrip JPEG frames
/// - `/proxy/<clip_id>` -> optional on-demand GPU tone-mapped H.264 preview proxy
/// - `/audio/<clip_id>/<track_idx>` -> demuxed `.m4a` audio lanes for real-time Web Audio mixing
pub async fn start_media_server(paths: LumaClipPaths) -> anyhow::Result<u16> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let video_cache: VideoPathCache = Arc::new(RwLock::new(HashMap::new()));

    tokio::spawn(async move {
        loop {
            if let Ok((stream, _)) = listener.accept().await {
                let p = paths.clone();
                let vc = Arc::clone(&video_cache);
                tokio::spawn(async move {
                    let _ = handle_conn(stream, p, vc).await;
                });
            }
        }
    });

    Ok(port)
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
) -> anyhow::Result<()> {
    let Some(req_str) = read_http_headers(&mut stream).await? else {
        return Ok(());
    };

    let mut lines = req_str.lines();
    let first = lines.next().unwrap_or("");
    let mut parts = first.split_whitespace();
    let method = parts.next().unwrap_or("GET");
    let raw_path = parts.next().unwrap_or("/");
    let clean_path = raw_path.split('?').next().unwrap_or("/");

    let mut range_hdr: Option<String> = None;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("range") {
                range_hdr = Some(v.trim().to_string());
            }
        }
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

    let resolved: Option<(PathBuf, &'static str)> =
        resolve_route_async(clean_path, &paths, &video_cache).await;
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

    let meta = tokio::fs::metadata(&file_path).await?;
    let total = meta.len();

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
             Cache-Control: no-store\r\n\
             Access-Control-Allow-Origin: *\r\n\
             Connection: close\r\n\r\n"
        )
    } else {
        format!(
            "HTTP/1.1 200 OK\r\n\
             Content-Type: {mime}\r\n\
             Content-Length: {len}\r\n\
             Accept-Ranges: bytes\r\n\
             Cache-Control: no-store\r\n\
             Access-Control-Allow-Origin: *\r\n\
             Connection: close\r\n\r\n"
        )
    };
    stream.write_all(headers.as_bytes()).await?;

    if method == "HEAD" || len == 0 {
        return Ok(());
    }

    let mut file = File::open(&file_path).await?;
    file.seek(SeekFrom::Start(start)).await?;
    let mut remaining = len;
    let mut chunk = vec![0u8; STREAM_BUF_BYTES];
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

async fn resolve_route_async(
    path: &str,
    paths: &LumaClipPaths,
    video_cache: &VideoPathCache,
) -> Option<(PathBuf, &'static str)> {
    if let Some(static_hit) = resolve_route(path, paths) {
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
    None
}

fn resolve_route(path: &str, paths: &LumaClipPaths) -> Option<(PathBuf, &'static str)> {
    let segs: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    match segs.as_slice() {
        ["thumb", id] if is_safe_id(id) => {
            Some((paths.thumbnails_dir.join(format!("{id}.webp")), "image/webp"))
        }
        ["proxy", id] if is_safe_id(id) => Some((
            paths.previews_dir.join(id).join("proxy.mp4"),
            "video/mp4",
        )),
        ["filmstrip", id, idx]
            if is_safe_id(id) && !idx.is_empty() && idx.chars().all(|c| c.is_ascii_digit()) =>
        {
            Some((
                paths.previews_dir.join(id).join(format!("filmstrip_{idx}.jpg")),
                "image/jpeg",
            ))
        }
        ["audio", id, idx]
            if is_safe_id(id) && !idx.is_empty() && idx.chars().all(|c| c.is_ascii_digit()) =>
        {
            Some((
                paths.previews_dir.join(id).join(format!("track_{idx}.m4a")),
                "audio/mp4",
            ))
        }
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

        assert!(resolve_route("/audio/clip-1/", &paths).is_none());
        assert!(resolve_route("/audio/clip-1/abc", &paths).is_none());
        assert!(resolve_route("/filmstrip/clip-1/abc", &paths).is_none());
        assert!(resolve_route("/proxy/../secret", &paths).is_none());
        assert!(resolve_route("/audio/clip-1/0", &paths).is_some());
        assert!(resolve_route("/filmstrip/clip-1/0", &paths).is_some());
        assert!(resolve_route("/thumb/clip_1", &paths).is_some());
    }

    #[tokio::test]
    async fn video_route_streams_direct_mp4_with_range_support() {
        use lumaclip_core::{chrono::Utc, ClipRecord, HdrLightStats, VideoCodec};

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
            codec: VideoCodec::Av110Bit,
            is_hdr: false,
            hdr_stats: HdrLightStats::default(),
            mastering_display: None,
            file_size_bytes: 10,
            starred: false,
            tracks: vec![],
            markers: vec![],
            nit_timeline: vec![],
            uploads: vec![],
        })
        .unwrap();
        drop(db);

        let port = start_media_server(paths).await.unwrap();
        let mut s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        s.write_all(b"GET /video/vid1 HTTP/1.1\r\nHost: 127.0.0.1\r\nRange: bytes=2-5\r\n\r\n")
            .await
            .unwrap();
        let mut resp = Vec::new();
        s.read_to_end(&mut resp).await.unwrap();
        let resp_str = String::from_utf8_lossy(&resp);
        assert!(resp_str.starts_with("HTTP/1.1 206 Partial Content"));
        assert!(resp_str.contains("Content-Range: bytes 2-5/10"));
        assert!(resp_str.ends_with("\r\n\r\nCDEF"));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn head_and_suffix_range_requests_behave_per_http11() {
        let root = std::env::temp_dir().join(format!("lumaclip_media_test_{}", Uuid::new_v4()));
        let thumbs = root.join("thumbnails");
        let previews = root.join("previews");
        std::fs::create_dir_all(&thumbs).unwrap();
        std::fs::create_dir_all(previews.join("clip1")).unwrap();
        std::fs::write(previews.join("clip1").join("proxy.mp4"), b"0123456789").unwrap();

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

        let port = start_media_server(paths).await.unwrap();

        // 1. HEAD must return Content-Length: 10 and zero body bytes
        let mut s1 = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        s1.write_all(b"HEAD /proxy/clip1 HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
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
        s2.write_all(b"GET /proxy/clip1 HTTP/1.1\r\nHost: 127.0.0.1\r\nRange: bytes=-4\r\n\r\n")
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
        s3.write_all(b"GET /proxy/clip1 HTTP/1.1\r\nHost: 127.0.0.1\r\nRange: bytes=50-60\r\n\r\n")
            .await
            .unwrap();
        let mut r416 = Vec::new();
        s3.read_to_end(&mut r416).await.unwrap();
        assert!(String::from_utf8_lossy(&r416).starts_with("HTTP/1.1 416 Range Not Satisfiable"));

        let _ = std::fs::remove_dir_all(&root);
    }
}
