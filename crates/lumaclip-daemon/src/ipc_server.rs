use crate::pipeline::RecorderHandle;
use anyhow::{anyhow, Context, Result};
use lumaclip_core::{IpcRequest, IpcResponse, LumaClipPaths, DAEMON_PIPE_NAME};
use std::sync::Arc;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::windows::named_pipe::ServerOptions;
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_QUIT};

pub(crate) const MAX_IPC_LINE_BYTES: usize = 1024 * 1024;

/// Serves line-delimited JSON-RPC over `\\.\pipe\lumaclip-daemon`.
pub async fn run_ipc_server(
    recorder: Arc<RecorderHandle>,
    paths: LumaClipPaths,
    main_thread_id: u32,
) {
    let mut first = true;
    let mut pending_server: Option<tokio::net::windows::named_pipe::NamedPipeServer> = None;

    loop {
        let server = if let Some(srv) = pending_server.take() {
            srv
        } else {
            let mut opts = ServerOptions::new();
            opts.first_pipe_instance(first);
            match opts.create(DAEMON_PIPE_NAME) {
                Ok(s) => {
                    first = false;
                    s
                }
                Err(e) => {
                    tracing::error!("Failed to create Named Pipe {DAEMON_PIPE_NAME}: {e}");
                    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                    continue;
                }
            }
        };

        if let Err(e) = server.connect().await {
            tracing::debug!("IPC client connect error: {e}");
            continue;
        }

        // Pre-create the next listening instance immediately so concurrent clients never hit ENOENT.
        let mut next_opts = ServerOptions::new();
        next_opts.first_pipe_instance(false);
        if let Ok(next_srv) = next_opts.create(DAEMON_PIPE_NAME) {
            pending_server = Some(next_srv);
        }

        let rec = Arc::clone(&recorder);
        let p = paths.clone();
        tokio::spawn(async move {
            let _ = handle_client(server, rec, p, main_thread_id).await;
        });
    }
}

async fn handle_client(
    pipe: tokio::net::windows::named_pipe::NamedPipeServer,
    recorder: Arc<RecorderHandle>,
    paths: LumaClipPaths,
    main_thread_id: u32,
) -> Result<()> {
    let (read_half, mut write_half) = tokio::io::split(pipe);
    let mut reader = BufReader::new(read_half);
    let mut line = String::new();

    loop {
        match read_line_bounded(&mut reader, &mut line, MAX_IPC_LINE_BYTES).await {
            Ok(0) => break,
            Ok(_) => {}
            Err(e) => {
                let err_resp = IpcResponse::Error {
                    message: format!("{e:#}"),
                };
                let mut out = serde_json::to_string(&err_resp)?;
                out.push('\n');
                let _ = write_half.write_all(out.as_bytes()).await;
                let _ = write_half.flush().await;
                break;
            }
        }

        let parsed = serde_json::from_str::<IpcRequest>(line.trim());
        let is_shutdown = matches!(parsed, Ok(IpcRequest::Shutdown));

        let resp = match parsed {
            Ok(IpcRequest::Shutdown) => IpcResponse::Ok,
            Ok(req) => dispatch(req, &recorder, &paths).await,
            Err(e) => IpcResponse::Error {
                message: format!("Invalid IPC JSON: {e}"),
            },
        };

        let mut out = serde_json::to_string(&resp)?;
        out.push('\n');
        write_half.write_all(out.as_bytes()).await?;
        write_half.flush().await?;
        line.clear();

        if is_shutdown {
            tracing::info!("IPC Shutdown requested — posting WM_QUIT to main thread");
            post_wm_quit(main_thread_id);
            break;
        }
    }
    Ok(())
}

fn post_wm_quit(main_thread_id: u32) {
    if main_thread_id != 0 {
        unsafe {
            if let Err(e) = PostThreadMessageW(main_thread_id, WM_QUIT, WPARAM(0), LPARAM(0)) {
                tracing::warn!("PostThreadMessageW(WM_QUIT) failed: {e}");
            }
        }
    }
}

pub(crate) async fn read_line_bounded<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    out: &mut String,
    max_bytes: usize,
) -> Result<usize> {
    out.clear();
    let mut raw = Vec::new();
    loop {
        let buf = reader.fill_buf().await?;
        if buf.is_empty() {
            if raw.is_empty() {
                return Ok(0);
            }
            break;
        }

        if let Some(nl_pos) = buf.iter().position(|&b| b == b'\n') {
            let take = nl_pos + 1;
            if raw.len() + take > max_bytes {
                reader.consume(take);
                return Err(anyhow!("IPC request exceeded {max_bytes} byte limit"));
            }
            raw.extend_from_slice(&buf[..take]);
            reader.consume(take);
            break;
        } else {
            let len = buf.len();
            if raw.len() + len > max_bytes {
                reader.consume(len);
                return Err(anyhow!("IPC request exceeded {max_bytes} byte limit"));
            }
            raw.extend_from_slice(buf);
            reader.consume(len);
        }
    }

    let s = String::from_utf8(raw).context("IPC request is not valid UTF-8")?;
    let len = s.len();
    *out = s;
    Ok(len)
}

async fn dispatch(
    req: IpcRequest,
    recorder: &Arc<RecorderHandle>,
    _paths: &LumaClipPaths,
) -> IpcResponse {
    match req {
        IpcRequest::GetTelemetry => IpcResponse::Telemetry(recorder.telemetry_snapshot()),
        IpcRequest::GetConfig => {
            let cfg = recorder.config.read().clone();
            IpcResponse::Config(Box::new(cfg))
        }
        IpcRequest::UpdateConfig { config } => match recorder.update_config(*config) {
            Ok(()) => IpcResponse::Ok,
            Err(e) => IpcResponse::Error {
                message: format!("Failed to update config: {e:#}"),
            },
        },
        IpcRequest::SetPaused { paused } => match recorder.set_paused(paused) {
            Ok(()) => IpcResponse::Ok,
            Err(e) => IpcResponse::Error {
                message: format!("{e:#}"),
            },
        },
        IpcRequest::SetReplayEnabled { enabled } => match recorder.set_replay_enabled(enabled) {
            Ok(()) => IpcResponse::Ok,
            Err(e) => IpcResponse::Error {
                message: format!("{e:#}"),
            },
        },
        IpcRequest::IgnoreGameExe { exe_name } => match recorder.ignore_game_exe(exe_name) {
            Ok(()) => IpcResponse::Ok,
            Err(e) => IpcResponse::Error {
                message: format!("{e:#}"),
            },
        },
        IpcRequest::DropMarker { label } => match recorder.drop_marker(label) {
            Ok(()) => IpcResponse::Ok,
            Err(e) => IpcResponse::Error {
                message: format!("{e:#}"),
            },
        },
        IpcRequest::ToggleManualRecord => match recorder.toggle_manual_record() {
            Ok(()) => IpcResponse::Ok,
            Err(e) => IpcResponse::Error {
                message: format!("{e:#}"),
            },
        },
        IpcRequest::SaveReplay { duration_secs } => {
            let rec = Arc::clone(recorder);
            match tokio::task::spawn_blocking(move || rec.save_replay_blocking(duration_secs)).await
            {
                Ok(Ok((clip_id, file_path))) => IpcResponse::SavedClip { clip_id, file_path },
                Ok(Err(e)) => IpcResponse::Error {
                    message: format!("{e:#}"),
                },
                Err(e) => IpcResponse::Error {
                    message: format!("Save replay task failed: {e}"),
                },
            }
        }
        IpcRequest::Shutdown => IpcResponse::Ok,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::BufReader;

    #[tokio::test]
    async fn read_line_bounded_accepts_normal_lines_and_eof() {
        let data = b"{\"cmd\":\"get_telemetry\"}\n{\"cmd\":\"get_config\"}\n";
        let mut reader = BufReader::new(&data[..]);
        let mut line = String::new();

        let n1 = read_line_bounded(&mut reader, &mut line, MAX_IPC_LINE_BYTES)
            .await
            .unwrap();
        assert!(n1 > 0);
        assert_eq!(line.trim(), r#"{"cmd":"get_telemetry"}"#);

        let n2 = read_line_bounded(&mut reader, &mut line, MAX_IPC_LINE_BYTES)
            .await
            .unwrap();
        assert!(n2 > 0);
        assert_eq!(line.trim(), r#"{"cmd":"get_config"}"#);

        let n3 = read_line_bounded(&mut reader, &mut line, MAX_IPC_LINE_BYTES)
            .await
            .unwrap();
        assert_eq!(n3, 0);
    }

    #[tokio::test]
    async fn read_line_bounded_rejects_oversized_line_without_oom() {
        let mut payload = vec![b'x'; 2048];
        payload.push(b'\n');
        let mut reader = BufReader::new(&payload[..]);
        let mut line = String::new();

        let err = read_line_bounded(&mut reader, &mut line, 1024)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("exceeded 1024 byte limit"));
    }

    #[tokio::test]
    async fn read_line_bounded_rejects_unterminated_oversized_stream() {
        let payload = vec![b'a'; 4096];
        let mut reader = BufReader::new(&payload[..]);
        let mut line = String::new();

        let err = read_line_bounded(&mut reader, &mut line, MAX_IPC_LINE_BYTES.min(512))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("byte limit"));
    }
}
