//! Posting a clip to a Discord channel, by the address (webhook) that its server gave out.
//!
//! That address is a secret: whoever has it can post there. It is in no error and in no
//! answer of this module. Everything here waits for the network: not for a thread that has
//! something else to do.

use anyhow::{anyhow, Result};
use reqwest::multipart::{Form, Part};
use reqwest::{Client, Url};
use serde_json::Value;
use std::fmt;
use std::fs::File;
use std::future::Future;
use std::io::{Read, Write};
use std::os::windows::io::OwnedHandle;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const DISCORD_WEBHOOK_HOSTS: [&str; 4] = [
    "discord.com",
    "discordapp.com",
    "ptb.discord.com",
    "canary.discord.com",
];

/// A pause that Discord asks for is waited out when it is not longer than this.
const LONGEST_PAUSE_SECS: u64 = 30;
/// A connection on which nothing has moved for this long is given up. Discord takes a while
/// to answer after the last byte of a large file.
const NOTHING_MOVES: Duration = Duration::from_secs(120);
/// How long the question whether an address works may take.
const LOOK_UP: Duration = Duration::from_secs(10);
/// How often a cancel is looked for, and how often is said how far it is.
const TICK: Duration = Duration::from_millis(50);

/// Accepts only real Discord webhook URLs: `https://discord.com/api[/vN]/webhooks/<id>/<token>`.
/// Anything else (typo, `http://`, another host) is rejected up front instead of failing after
/// a full encode - and a clip is never posted to an arbitrary endpoint.
pub fn validate_discord_webhook_url(url: &str) -> Result<()> {
    const HINT: &str = "In Discord it is copied with \"Copy Webhook URL\" and starts with https://discord.com/api/webhooks/";
    let parsed = Url::parse(url.trim()).map_err(|_| anyhow!("That is not an address. {HINT}"))?;
    if parsed.scheme() != "https" {
        return Err(anyhow!("The address has to start with https://. {HINT}"));
    }
    let host = parsed.host_str().unwrap_or_default().to_ascii_lowercase();
    if !DISCORD_WEBHOOK_HOSTS.contains(&host.as_str()) {
        return Err(anyhow!("That is not an address of Discord. {HINT}"));
    }
    let segments: Vec<&str> = parsed
        .path_segments()
        .map(|it| it.filter(|p| !p.is_empty()).collect())
        .unwrap_or_default();
    let is_version = |v: &str| {
        v.len() > 1 && v.starts_with('v') && v[1..].chars().all(|c| c.is_ascii_digit())
    };
    let rest: &[&str] = match segments.as_slice() {
        ["api", v, rest @ ..] if is_version(v) => rest,
        ["api", rest @ ..] => rest,
        _ => return Err(anyhow!("That is not the address of a channel. {HINT}")),
    };
    match rest {
        ["webhooks", id, token] if is_id(id) && !token.is_empty() => Ok(()),
        _ => Err(anyhow!("That is not the address of a channel. {HINT}")),
    }
}

/// Discord numbers everything it knows.
fn is_id(id: &str) -> bool {
    !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())
}

/// Why something did not work out with Discord. `Display` says it to the user, `Debug` to
/// the log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiscordError {
    Cancelled,
    /// Discord could not be reached: nothing was sent.
    NoConnection(String),
    /// The connection ended before everything was sent: nothing was posted.
    BrokenOff(String),
    /// Everything was sent, and no answer came that says what became of it.
    MaybePosted(String),
    /// Nobody can post by this address any more.
    AddressGone,
    TooLarge { bytes: u64 },
    TooMany { wait_secs: u64 },
    ForumChannel,
    /// Refused for another reason, with Discord's own number for it.
    Refused { status: u16, code: u64 },
    FileUnreadable(String),
}

impl fmt::Display for DiscordError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled => f.write_str("It was stopped."),
            Self::NoConnection(_) => {
                f.write_str("Discord could not be reached. Check the internet connection and try again.")
            }
            Self::BrokenOff(_) => {
                f.write_str("The connection broke off before all of it was sent, so nothing was posted. Try again.")
            }
            Self::MaybePosted(_) => f.write_str(
                "Discord did not confirm it. The clip may be in the channel all the same: look there before you post it again.",
            ),
            Self::AddressGone => {
                f.write_str("The address of this channel no longer works. Remove it in Settings and add it again.")
            }
            Self::TooLarge { bytes } => write!(
                f,
                "{:.1} MB is too much for this server. What counts is the server, not your Nitro: without boosts it takes files of up to 20 MB, at level 2 up to 50 MB, at level 3 up to 100 MB. Choose a smaller size.",
                *bytes as f64 / 1_000_000.0
            ),
            Self::TooMany { wait_secs } => {
                write!(f, "Discord takes no more posts from here right now. Try again in {}.", in_words(*wait_secs))
            }
            Self::ForumChannel => {
                f.write_str("This is a forum channel, and LumaClip cannot post in those. Add a text channel in Settings.")
            }
            Self::Refused { status, code } => write!(f, "Discord did not take it (error {status}, {code})."),
            Self::FileUnreadable(_) => f.write_str("The copy could not be read. Make it again."),
        }
    }
}

impl std::error::Error for DiscordError {}

fn in_words(secs: u64) -> String {
    match secs {
        0..=1 => "a second".into(),
        2..=90 => format!("{secs} seconds"),
        91..=5400 => format!("{} minutes", secs.div_ceil(60)),
        _ => format!("{} hours", secs.div_ceil(3600)),
    }
}

/// A message that Discord has taken.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Posted {
    pub channel_id: Option<String>,
    pub message_id: Option<String>,
}

impl Posted {
    /// The address of the message, for everybody who can read the channel. (That of the file
    /// in it works for a day only.) `server`: from [`server_of`].
    pub fn link(&self, server: Option<&str>) -> Option<String> {
        let (channel, message) = (self.channel_id.as_deref()?, self.message_id.as_deref()?);
        let ids = [server?, channel, message];
        ids.iter().all(|id| is_id(id)).then(|| format!("https://discord.com/channels/{}", ids.join("/")))
    }
}

/// How a post is coming along.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sending {
    Bytes { sent: u64, of: u64 },
    /// Discord asked for a pause; it goes on by itself after it.
    Pause { secs: u64 },
}

/// Asks Discord whether `address` still works, and which server it posts to (its number).
pub fn server_of(address: &str, cancel: &AtomicBool) -> Result<Option<String>, DiscordError> {
    validate_discord_webhook_url(address).map_err(|_| DiscordError::AddressGone)?;
    wait_for(look_up(address, cancel))
}

/// Posts `file` with `text` above it, once. `text` is posted as it is, and rings nobody:
/// an "@everyone" in it is only text. `file_name` is what the file is called in Discord.
///
/// Only when Discord says that it took nothing and wants a short pause is it sent a second
/// time.
pub fn post(
    address: &str,
    file: &Path,
    file_name: &str,
    text: &str,
    cancel: &AtomicBool,
    tell: &mut dyn FnMut(Sending),
) -> Result<Posted, DiscordError> {
    validate_discord_webhook_url(address).map_err(|_| DiscordError::AddressGone)?;
    wait_for(send(address, file, file_name, text, cancel, tell))
}

fn wait_for<T>(work: impl Future<Output = Result<T, DiscordError>>) -> Result<T, DiscordError> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| DiscordError::NoConnection(e.to_string()))?;
    let done = runtime.block_on(work);
    // Looking up a name can hang for long without a connection. Nobody waits for that.
    runtime.shutdown_background();
    done
}

fn client() -> Result<Client, DiscordError> {
    Client::builder()
        .connect_timeout(Duration::from_secs(15))
        // The clip and the address go to Discord and nowhere else.
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| DiscordError::NoConnection(without_address(e)))
}

/// What the system says about a failed request. It names the address by itself, and that is
/// the secret.
fn without_address(e: reqwest::Error) -> String {
    format!("{:#}", anyhow::Error::new(e.without_url()))
}

/// What came back, as far as it matters.
struct Answer {
    status: u16,
    pause_secs: Option<u64>,
    body: Value,
}

impl Answer {
    async fn of(request: reqwest::RequestBuilder) -> Result<Self, reqwest::Error> {
        let response = request.send().await?;
        let status = response.status().as_u16();
        let header = response.headers().get("retry-after").and_then(|v| v.to_str().ok()?.parse::<f64>().ok());
        let body: Value = serde_json::from_slice(&response.bytes().await?).unwrap_or_default();
        let pause_secs = body["retry_after"].as_f64().or(header).map(|secs| secs.max(0.0).ceil() as u64);
        Ok(Self { status, pause_secs, body })
    }

    fn text(&self, name: &str) -> Option<String> {
        self.body[name].as_str().map(str::to_string)
    }

    /// Why it was refused; `None` when it was not. `bytes`: how much was sent.
    fn refusal(&self, bytes: u64) -> Option<DiscordError> {
        let code = self.body["code"].as_u64().unwrap_or(0);
        Some(match (self.status, code) {
            (200..=299, _) => return None,
            (_, 40005 | 50045) | (413, _) => DiscordError::TooLarge { bytes },
            (_, 220001) => DiscordError::ForumChannel,
            (401 | 404, _) => DiscordError::AddressGone,
            (429, _) => DiscordError::TooMany { wait_secs: self.pause_secs.unwrap_or(60) },
            (500..=599, _) => DiscordError::MaybePosted(format!("status {}, code {code}", self.status)),
            (status, code) => DiscordError::Refused { status, code },
        })
    }
}

async fn look_up(address: &str, cancel: &AtomicBool) -> Result<Option<String>, DiscordError> {
    let asked = client()?.get(address.trim()).timeout(LOOK_UP);
    let cancelled = async {
        while !cancel.load(Ordering::Relaxed) {
            tokio::time::sleep(TICK).await;
        }
    };
    let answer = tokio::select! {
        answer = Answer::of(asked) => answer.map_err(|e| DiscordError::NoConnection(without_address(e)))?,
        () = cancelled => return Err(DiscordError::Cancelled),
    };
    match answer.refusal(0) {
        None => Ok(answer.text("guild_id").filter(|id| is_id(id))),
        // Nothing was posted by asking.
        Some(DiscordError::MaybePosted(why)) => Err(DiscordError::NoConnection(why)),
        Some(why) => Err(why),
    }
}

async fn send(
    address: &str,
    file: &Path,
    file_name: &str,
    text: &str,
    cancel: &AtomicBool,
    tell: &mut dyn FnMut(Sending),
) -> Result<Posted, DiscordError> {
    let mut has_paused = false;
    loop {
        match send_once(address, file, file_name, text, cancel, tell).await {
            Err(DiscordError::TooMany { wait_secs }) if !has_paused && wait_secs <= LONGEST_PAUSE_SECS => {
                has_paused = true;
                tell(Sending::Pause { secs: wait_secs });
                let until = Instant::now() + Duration::from_secs(wait_secs);
                while Instant::now() < until {
                    if cancel.load(Ordering::Relaxed) {
                        return Err(DiscordError::Cancelled);
                    }
                    tokio::time::sleep(TICK).await;
                }
            }
            done => return done,
        }
    }
}

async fn send_once(
    address: &str,
    file: &Path,
    file_name: &str,
    text: &str,
    cancel: &AtomicBool,
    tell: &mut dyn FnMut(Sending),
) -> Result<Posted, DiscordError> {
    let unreadable = |e: std::io::Error| DiscordError::FileUnreadable(e.to_string());
    let file = File::open(file).map_err(unreadable)?;
    let of = file.metadata().map_err(unreadable)?.len();
    let taken = Arc::new(AtomicU64::new(0));
    let clip = Part::stream_with_length(counted(file, Arc::clone(&taken)).map_err(unreadable)?, of)
        .file_name(file_name.to_string())
        .mime_str("video/mp4")
        .map_err(|e| DiscordError::FileUnreadable(without_address(e)))?;
    let message = serde_json::json!({ "content": text, "allowed_mentions": { "parse": [] } });
    let form = Form::new().text("payload_json", message.to_string()).part("files[0]", clip);
    let mut url = Url::parse(address.trim()).map_err(|_| DiscordError::AddressGone)?;
    // Without this Discord does not say what became of it.
    url.query_pairs_mut().append_pair("wait", "true");

    let answer = Answer::of(client()?.post(url).multipart(form));
    tokio::pin!(answer);
    let (mut sent, mut moved_at) = (0, Instant::now());
    let answer = loop {
        let ended = tokio::select! {
            answer = &mut answer => match answer {
                Ok(answer) => break answer,
                Err(e) if e.is_connect() => return Err(DiscordError::NoConnection(without_address(e))),
                Err(e) => Some(without_address(e)),
            },
            () = tokio::time::sleep(TICK) => None,
        };
        let now = taken.load(Ordering::Relaxed);
        let ended = match ended {
            Some(why) => Some(why),
            // What Discord has all of is not taken back by ending the connection.
            None if cancel.load(Ordering::Relaxed) && now < of => return Err(DiscordError::Cancelled),
            None if cancel.load(Ordering::Relaxed) => Some("stopped while waiting for the answer".into()),
            None if moved_at.elapsed() > NOTHING_MOVES => Some("nothing moved any more".into()),
            None => None,
        };
        if let Some(why) = ended {
            return Err(if now < of { DiscordError::BrokenOff(why) } else { DiscordError::MaybePosted(why) });
        }
        if now != sent {
            (sent, moved_at) = (now, Instant::now());
            tell(Sending::Bytes { sent, of });
        }
    };
    match answer.refusal(of) {
        Some(why) => Err(why),
        None => Ok(Posted { channel_id: answer.text("channel_id"), message_id: answer.text("id") }),
    }
}

/// `file` as the body of a request; `taken` counts what has been taken from it to be sent.
///
/// A file can be a body as it is, but then nobody knows how far it is. So it is read by a
/// thread of its own and goes through a pipe, which holds very little: what has gone into it
/// has been taken out at its other end.
fn counted(mut file: File, taken: Arc<AtomicU64>) -> std::io::Result<reqwest::Body> {
    let (reader, mut writer) = std::io::pipe()?;
    std::thread::Builder::new().name("lumaclip-post".into()).spawn(move || {
        let mut block = vec![0; 64 * 1024];
        while let Ok(read @ 1..) = file.read(&mut block) {
            // The other end is gone: cancelled, or refused half-way.
            if writer.write_all(&block[..read]).is_err() {
                return;
            }
            taken.fetch_add(read as u64, Ordering::Relaxed);
        }
    })?;
    let reader = tokio::fs::File::from_std(File::from(OwnedHandle::from(reader)));
    Ok(reqwest::Body::from(reader))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::net::{TcpListener, TcpStream};
    use std::path::PathBuf;
    use std::sync::Mutex;

    /// What the test server does with a request.
    #[derive(Clone)]
    enum Then {
        Answer(u16, &'static str),
        /// Takes everything and hangs up without a word.
        HangUp,
        /// Takes this many bytes and hangs up.
        HangUpAfter(usize),
        /// Takes this many bytes and then nothing more, until the other side goes.
        Stall(usize),
    }

    /// A Discord on this computer. Nothing in these tests leaves it.
    struct Server {
        address: String,
        /// Every request as it came in: its first line and headers, and its body.
        seen: Arc<Mutex<Vec<(String, Vec<u8>)>>>,
    }

    impl Server {
        /// Answers one request after the other, with one of `answers` each.
        fn start(answers: Vec<Then>) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let address = format!("http://{}/api/webhooks/123456/SECRET-TOKEN", listener.local_addr().unwrap());
            let seen = Arc::new(Mutex::new(Vec::new()));
            let list = Arc::clone(&seen);
            std::thread::spawn(move || {
                for then in answers {
                    let (stream, _) = listener.accept().unwrap();
                    Self::serve(stream, then, &list);
                }
            });
            Self { address, seen }
        }

        fn serve(stream: TcpStream, then: Then, seen: &Mutex<Vec<(String, Vec<u8>)>>) {
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut head = String::new();
            while !head.ends_with("\r\n\r\n") {
                if reader.read_line(&mut head).unwrap_or(0) == 0 {
                    return;
                }
            }
            let length = head
                .lines()
                .find_map(|line| line.to_ascii_lowercase().strip_prefix("content-length:")?.trim().parse().ok())
                .unwrap_or(0usize);
            let wanted = match then {
                Then::HangUpAfter(bytes) | Then::Stall(bytes) => bytes.min(length),
                _ => length,
            };
            let mut body = vec![0; wanted];
            let whole = reader.read_exact(&mut body).is_ok();
            seen.lock().unwrap().push((head, body));
            match then {
                Then::Answer(status, text) if whole => {
                    let _ = write!(
                        &stream,
                        "HTTP/1.1 {status} Whatever\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
                        text.len()
                    );
                }
                Then::Stall(_) => {
                    // An error, or a zero at last: the other side has ended the connection.
                    let mut rest = [0; 1024];
                    std::thread::sleep(Duration::from_millis(300));
                    stream.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
                    while matches!(reader.read(&mut rest), Ok(1..)) {}
                    seen.lock().unwrap().push(("gone".into(), Vec::new()));
                }
                _ => {}
            }
        }

        fn requests(&self) -> usize {
            self.seen.lock().unwrap().len()
        }
    }

    /// A file of `bytes` in a folder of its own.
    struct Clip(PathBuf, Vec<u8>);

    impl Clip {
        fn new(name: &str, bytes: usize) -> Self {
            let dir = std::env::temp_dir().join(format!("lumaclip_post_{name}_{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let content: Vec<u8> = (0..bytes).map(|i| (i * 7 + i / 251) as u8).collect();
            std::fs::write(dir.join("Hades II secret boss.mp4"), &content).unwrap();
            Self(dir, content)
        }

        fn path(&self) -> PathBuf {
            self.0.join("Hades II secret boss.mp4")
        }
    }

    impl Drop for Clip {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    const TAKEN: &str = r#"{"id":"333","channel_id":"222","attachments":[{"url":"https://cdn.discordapp.com/x.mp4?ex=1"}]}"#;

    fn try_to_post(server: &Server, clip: &Clip, text: &str) -> (Result<Posted, DiscordError>, Vec<Sending>) {
        let mut told = Vec::new();
        let never = AtomicBool::new(false);
        let done = wait_for(send(&server.address, &clip.path(), "clip.mp4", text, &never, &mut |s| told.push(s)));
        (done, told)
    }

    fn posted(answers: Vec<Then>) -> (Result<Posted, DiscordError>, usize) {
        let server = Server::start(answers);
        let clip = Clip::new(&Url::parse(&server.address).unwrap().port().unwrap().to_string(), 200_000);
        let done = try_to_post(&server, &clip, "gg").0;
        let requests = server.requests();
        (done, requests)
    }

    #[test]
    fn only_real_discord_webhook_urls_are_accepted() {
        for ok in [
            "https://discord.com/api/webhooks/123456789012345678/abc-DEF_123",
            "https://discordapp.com/api/webhooks/1/t",
            "https://canary.discord.com/api/v10/webhooks/42/tok?thread_id=7",
            "  https://ptb.discord.com/api/webhooks/42/tok  ",
        ] {
            assert!(validate_discord_webhook_url(ok).is_ok(), "{ok}");
        }
        for bad in [
            "",
            "not a url",
            "http://discord.com/api/webhooks/1/t",
            "https://evil.example/api/webhooks/1/t",
            "https://discord.com.evil.example/api/webhooks/1/t",
            "https://discord.com/api/webhooks/1",
            "https://discord.com/api/webhooks/abc/t",
            "https://discord.com/channels/1/2",
            "https://127.0.0.1/api/webhooks/1/t",
        ] {
            assert!(validate_discord_webhook_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn exactly_what_was_written_is_posted_and_it_rings_nobody() {
        let server = Server::start(vec![Then::Answer(200, TAKEN)]);
        let clip = Clip::new("exact", 3_000_000);
        let text = "  @everyone look: \"half\" of <@1> \u{1F3AE}\n\n ";
        let (done, told) = try_to_post(&server, &clip, text);
        assert_eq!(done.unwrap().link(Some("111")).as_deref(), Some("https://discord.com/channels/111/222/333"));

        let seen = server.seen.lock().unwrap();
        let (head, body) = &seen[0];
        assert!(head.starts_with("POST /api/webhooks/123456/SECRET-TOKEN?wait=true "), "{head}");
        // The parts of the form, as a server takes them apart.
        let mark = head.lines().find_map(|l| l.split("boundary=").nth(1)).unwrap().trim().to_string();
        let mark = format!("--{mark}");
        let find = |from: usize, what: &[u8]| {
            body[from..].windows(what.len()).position(|w| w == what).map(|at| from + at).unwrap()
        };
        let parts: Vec<(String, &[u8])> = (0..2)
            .scan(0, |at, _| {
                let head_at = find(*at, mark.as_bytes()) + mark.len() + 2;
                let from = find(head_at, b"\r\n\r\n") + 4;
                let to = find(from, format!("\r\n{mark}").as_bytes());
                *at = to + 2;
                Some((String::from_utf8_lossy(&body[head_at..from]).into_owned(), &body[from..to]))
            })
            .collect();
        assert!(parts[0].0.contains("name=\"payload_json\""));
        let message: Value = serde_json::from_slice(parts[0].1).unwrap();
        assert_eq!(message, serde_json::json!({ "content": text, "allowed_mentions": { "parse": [] } }));
        // The name of the file on this computer is nobody's business.
        assert!(parts[1].0.contains("filename=\"clip.mp4\""), "{}", parts[1].0);
        assert!(!String::from_utf8_lossy(body).contains("Hades"));
        assert_eq!(parts[1].1, clip.1);

        // How far it is only grows, and ends at the whole file.
        let sent: Vec<u64> = told
            .iter()
            .map(|s| match s {
                Sending::Bytes { sent, of: 3_000_000 } => *sent,
                other => panic!("{other:?}"),
            })
            .collect();
        assert!(sent.is_sorted() && sent.iter().all(|&s| s <= 3_000_000), "{sent:?}");
    }

    #[test]
    fn a_short_pause_is_waited_out_once() {
        let pause = Then::Answer(429, r#"{"message":"You are being rate limited.","retry_after":0.2,"global":false}"#);
        let (done, requests) = posted(vec![pause.clone(), Then::Answer(200, TAKEN)]);
        assert!(done.is_ok(), "{done:?}");
        assert_eq!(requests, 2);
        let (done, requests) = posted(vec![pause.clone(), pause, Then::Answer(200, TAKEN)]);
        assert_eq!((done, requests), (Err(DiscordError::TooMany { wait_secs: 1 }), 2));
    }

    #[test]
    fn a_long_pause_is_told_and_not_waited_out() {
        let long = Then::Answer(429, r#"{"retry_after":84.5}"#);
        let (done, requests) = posted(vec![long, Then::Answer(200, TAKEN)]);
        assert_eq!((done.clone(), requests), (Err(DiscordError::TooMany { wait_secs: 85 }), 1));
        assert!(done.unwrap_err().to_string().ends_with("Try again in 85 seconds."));
        assert_eq!(in_words(180), "3 minutes");
        assert_eq!(in_words(7_300), "3 hours");
    }

    #[test]
    fn what_discord_refuses_is_said_in_words_and_not_sent_again() {
        for (status, body, wanted) in [
            (404, r#"{"message":"Unknown Webhook","code":10015}"#, DiscordError::AddressGone),
            (401, r#"{"message":"Invalid Webhook Token","code":50027}"#, DiscordError::AddressGone),
            (413, "<html>too large</html>", DiscordError::TooLarge { bytes: 200_000 }),
            (400, r#"{"message":"Request entity too large","code":40005}"#, DiscordError::TooLarge { bytes: 200_000 }),
            (400, r#"{"message":"Webhooks posted to forum channels ...","code":220001}"#, DiscordError::ForumChannel),
            (400, r#"{"message":"Invalid Form Body","code":50035}"#, DiscordError::Refused { status: 400, code: 50035 }),
        ] {
            let (done, requests) = posted(vec![Then::Answer(status, body), Then::Answer(200, TAKEN)]);
            assert_eq!((done, requests), (Err(wanted), 1), "{status} {body}");
        }
    }

    #[test]
    fn what_may_have_arrived_is_not_sent_again() {
        for then in [Then::HangUp, Then::Answer(502, "<html>"), Then::Answer(500, "{}")] {
            let (done, requests) = posted(vec![then, Then::Answer(200, TAKEN)]);
            assert!(matches!(done, Err(DiscordError::MaybePosted(_))), "{done:?}");
            assert_eq!(requests, 1);
            assert!(done.unwrap_err().to_string().contains("look there before you post it again"));
        }
    }

    #[test]
    fn a_connection_that_breaks_half_way_has_posted_nothing() {
        let server = Server::start(vec![Then::HangUpAfter(100_000), Then::Answer(200, TAKEN)]);
        let clip = Clip::new("half", 40_000_000);
        let (done, _) = try_to_post(&server, &clip, "gg");
        assert!(matches!(done, Err(DiscordError::BrokenOff(_))), "{done:?}");
        assert_eq!(server.requests(), 1);
    }

    #[test]
    fn cancelling_ends_the_connection_within_a_second() {
        let server = Server::start(vec![Then::Stall(100_000)]);
        let clip = Clip::new("cancel", 40_000_000);
        let cancel = AtomicBool::new(false);
        let mut at = None;
        let done = wait_for(send(&server.address, &clip.path(), "clip.mp4", "gg", &cancel, &mut |_| {
            cancel.store(true, Ordering::Relaxed);
            at.get_or_insert_with(Instant::now);
        }));
        assert_eq!(done, Err(DiscordError::Cancelled));
        assert!(at.unwrap().elapsed() < Duration::from_secs(1), "{:?}", at.unwrap().elapsed());
        let gone = || server.seen.lock().unwrap().iter().any(|(head, _)| head == "gone");
        let until = Instant::now() + Duration::from_secs(10);
        while !gone() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(gone(), "the connection is still open");
    }

    #[test]
    fn an_address_tells_its_server_or_that_it_is_gone() {
        let never = AtomicBool::new(false);
        let ask = |then: Then| {
            let server = Server::start(vec![then]);
            let answer = wait_for(look_up(&server.address, &never));
            let head = server.seen.lock().unwrap()[0].0.clone();
            assert!(head.starts_with("GET /api/webhooks/123456/SECRET-TOKEN "), "{head}");
            answer
        };
        let known = r#"{"id":"1","type":1,"guild_id":"111","channel_id":"222","name":"Clips","token":"SECRET-TOKEN"}"#;
        assert_eq!(ask(Then::Answer(200, known)), Ok(Some("111".into())));
        assert_eq!(ask(Then::Answer(200, r#"{"guild_id":"../evil"}"#)), Ok(None));
        assert_eq!(ask(Then::Answer(404, r#"{"code":10015}"#)), Err(DiscordError::AddressGone));
        assert!(matches!(ask(Then::Answer(503, "")), Err(DiscordError::NoConnection(_))));
    }

    #[test]
    fn a_link_is_made_of_numbers_only() {
        let posted = |channel: &str, message: &str| Posted {
            channel_id: Some(channel.into()),
            message_id: Some(message.into()),
        };
        assert!(posted("222", "333").link(Some("111")).is_some());
        assert_eq!(posted("222", "333").link(None), None);
        assert_eq!(posted("222/../..", "333").link(Some("111")), None);
        assert_eq!(Posted::default().link(Some("111")), None);
    }

    /// The network library puts the address into its errors unless it is taken out.
    #[test]
    fn no_error_ever_holds_the_address() {
        // Nothing listens on this port.
        let address = "http://127.0.0.1:9/api/webhooks/123456/SECRET-TOKEN";
        let clip = Clip::new("secret", 1_000);
        let never = AtomicBool::new(false);
        let raw = tokio::runtime::Runtime::new().unwrap().block_on(async { Client::new().post(address).send().await });
        assert!(format!("{:#}", anyhow::Error::new(raw.unwrap_err())).contains("SECRET-TOKEN"), "precondition");

        let not_sent = wait_for(send(address, &clip.path(), "clip.mp4", "", &never, &mut |_| {})).unwrap_err();
        let not_asked = wait_for(look_up(address, &never)).unwrap_err();
        for error in [not_sent, not_asked] {
            assert!(matches!(error, DiscordError::NoConnection(_)), "{error:?}");
            for text in [format!("{error}"), format!("{error:?}")] {
                assert!(!text.contains("SECRET") && !text.contains("123456") && !text.contains("webhooks"), "{text}");
            }
        }
        // An address that is not Discord's gets nothing at all.
        for elsewhere in [address, "https://example.invalid/api/webhooks/1/SECRET"] {
            let refused = post(elsewhere, &clip.path(), "clip.mp4", "", &never, &mut |_| {});
            assert_eq!(refused, Err(DiscordError::AddressGone));
            assert_eq!(server_of(elsewhere, &never), Err(DiscordError::AddressGone));
        }
    }
}
