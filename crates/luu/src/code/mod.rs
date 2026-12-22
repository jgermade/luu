//! `luu code`: the conversation in a terminal.
//!
//! **A client of `luu serve`, not a second agent.** The gate, the sandbox, the
//! sessions and the window are the server's, reached over the same `/ws` and
//! `/api` the page uses; what is here is a prompt, the lines a turn makes, and
//! the questions it asks. See `RECORD/2026-12-22.luu-code.WIP.md`.

mod app;
mod editor;
mod reply;
mod screen;

use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use agent_core::protocol::{self, ClientMessage, ServerMessage};
use anyhow::{Context, Result, bail};
use crossterm::event::{DisableBracketedPaste, EnableBracketedPaste, EventStream};
use futures_util::{SinkExt, StreamExt};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio_tungstenite::tungstenite::Message as Frame;

use app::{Action, App};
use screen::{Screen, dim, yellow};

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// Where `luu serve` listens when nothing says otherwise.
const HERE: &str = "http://127.0.0.1:7878";

#[derive(Debug, Default)]
pub struct Options {
    /// The server to use and no other.
    pub url: Option<String>,
    pub provider: Option<String>,
    pub model: Option<String>,
}

pub async fn run(options: Options) -> Result<()> {
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        bail!(
            "luu code is a conversation, and this is not a terminal: `luu chat` takes a prompt \
             from a pipe"
        );
    }
    let here = std::env::current_dir().context("the working directory")?;
    let (mut socket, hello, server) = reach(&options, &here).await?;

    let folder = here.file_name().map_or_else(
        || here.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    );
    let mut app = App::new(screen::plain(&folder));
    let ServerMessage::Hello { backend, model, .. } = &hello else {
        unreachable!("reach answers with the hello");
    };
    app.say(format!(
        "luu {} · {} · {}",
        env!("CARGO_PKG_VERSION"),
        screen::plain(model),
        dim(&screen::plain(&here.display().to_string())),
    ));
    if let Server::Running(url) = &server {
        app.say(dim(&format!("  in the luu already running at {url}")));
    }
    if backend == "mock" {
        app.say(yellow(
            "  no model is set up, so the answers are made up: `luu serve`, then Settings → Models",
        ));
    }
    app.hear(hello, Instant::now());

    let ended = talk(&mut app, &mut socket).await;
    let _ = socket.close(None).await;
    if let Server::Own(own) = server {
        own.stop().await;
    }
    ended
}

// ---- the conversation ------------------------------------------------------

/// Raw mode while it lives. Dropped on every way out, a panic included, or the
/// shell would be left without echo.
struct Raw;

impl Raw {
    fn enter() -> Result<Self> {
        crossterm::terminal::enable_raw_mode().context("the terminal's raw mode")?;
        let raw = Self;
        crossterm::execute!(std::io::stdout(), EnableBracketedPaste)?;
        Ok(raw)
    }
}

impl Drop for Raw {
    fn drop(&mut self) {
        let _ = crossterm::execute!(
            std::io::stdout(),
            DisableBracketedPaste,
            crossterm::cursor::Show
        );
        let _ = crossterm::terminal::disable_raw_mode();
    }
}

async fn talk(app: &mut App, socket: &mut Socket) -> Result<()> {
    let _raw = Raw::enter()?;
    let mut out = std::io::stdout();
    let mut screen = Screen::default();
    let mut keys = EventStream::new();
    let mut told = std::pin::pin!(told_to_stop());
    // Tokens come faster than a person reads: drawn at most this often.
    let mut frame = tokio::time::interval(Duration::from_millis(33));
    frame.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut seconds = 0;
    let mut dirty = true;
    let ended = loop {
        tokio::select! {
            _ = frame.tick() => {
                let now = seconds + 1;
                // The clock in the status row.
                dirty |= app.is_running() && now % 30 == 0;
                seconds = now;
                if std::mem::take(&mut dirty) {
                    paint(app, &mut screen, &mut out)?;
                }
            }
            key = keys.next() => match key {
                Some(Ok(event)) => {
                    dirty = true;
                    match app.typed(event, Instant::now()) {
                        Some(Action::Send(message)) => send(socket, &message).await?,
                        Some(Action::Leave) => break Ok(()),
                        None => {}
                    }
                }
                Some(Err(error)) => break Err(error).context("reading the keyboard"),
                None => break Ok(()),
            },
            frame = socket.next() => match frame {
                Some(Ok(Frame::Text(text))) => {
                    dirty = true;
                    let message = serde_json::from_str::<ServerMessage>(&text)
                        .context("the server said something this luu does not know");
                    match message {
                        Ok(message) => app.hear(message, Instant::now()),
                        Err(error) => break Err(error),
                    }
                }
                Some(Ok(Frame::Close(_)) | Err(_)) | None => {
                    break Err(anyhow::anyhow!(
                        "the server went away. What was said is in its history"
                    ));
                }
                Some(Ok(_)) => {}
            },
            () = &mut told => break Ok(()),
        }
    };
    let (cols, _) = size();
    for line in app.take_done() {
        screen.home(&mut out, cols)?;
        write!(out, "{line}\r\n")?;
    }
    screen.home(&mut out, cols)?;
    out.flush()?;
    ended
}

fn size() -> (usize, usize) {
    match crossterm::terminal::size() {
        Ok((cols, lines)) if cols > 0 && lines > 0 => (cols.into(), lines.into()),
        _ => (80, 24),
    }
}

fn paint(app: &mut App, screen: &mut Screen, out: &mut impl Write) -> Result<()> {
    let (cols, lines) = size();
    let done = app.take_done();
    let live = app.live(cols, lines, Instant::now());
    screen.draw(out, &done, live, (cols, lines))?;
    Ok(())
}

async fn send(socket: &mut Socket, message: &ClientMessage) -> Result<()> {
    let text = serde_json::to_string(message).expect("a message always serializes");
    socket
        .send(Frame::Text(text.into()))
        .await
        .context("the server went away")
}

/// A closed window or a `kill`: out through the same door, so the terminal is
/// put back and the server this one started is stopped.
async fn told_to_stop() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        if let (Ok(mut term), Ok(mut hup)) = (
            signal(SignalKind::terminate()),
            signal(SignalKind::hangup()),
        ) {
            tokio::select! {
                _ = term.recv() => {}
                _ = hup.recv() => {}
            }
            return;
        }
    }
    std::future::pending().await
}

// ---- the server ------------------------------------------------------------

/// The server this process started, for as long as it is talked to. It ends
/// when its stdin does, so it goes with this process however this one ends.
struct Own {
    child: tokio::process::Child,
    url: String,
}

enum Server {
    Own(Own),
    /// The address of the one that was running.
    Running(String),
}

impl Own {
    async fn start(options: &Options) -> Result<Self> {
        // Asked here if it has to be asked: the server has no terminal.
        crate::config::dir();
        let mut command =
            tokio::process::Command::new(std::env::current_exe().context("where this luu is")?);
        command
            .args(["serve", "--bind", "127.0.0.1:0", "--exposure", "loopback"])
            .arg("--until-stdin-closes")
            // The flags say where it listens; these would contradict them. The
            // working directory is this process's already.
            .env_remove("LUU_AUTH_TOKEN_FILE")
            .env_remove("LUU_ORIGIN")
            .env_remove("LUU_WORKDIR")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // Out of the terminal's group: a closed window hangs up on everything
        // in it, and this one has model servers to stop first.
        #[cfg(unix)]
        command.process_group(0);
        for (flag, value) in [
            ("--provider", &options.provider),
            ("--model", &options.model),
        ] {
            if let Some(value) = value {
                command.arg(flag).arg(value);
            }
        }
        let mut child = command.spawn().context("starting `luu serve`")?;
        let mut stdout = BufReader::new(child.stdout.take().expect("piped")).lines();
        let mut stderr = BufReader::new(child.stderr.take().expect("piped")).lines();
        let said = tokio::spawn(async move {
            let mut said: Vec<String> = Vec::new();
            // Read to its end, or a full pipe would stop the server.
            while let Ok(Some(line)) = stderr.next_line().await {
                if said.len() < 200 {
                    said.push(line);
                }
            }
            said
        });
        while let Ok(Some(line)) = stdout.next_line().await {
            if let Some(url) = line.strip_prefix("luu serve → ") {
                let url = url.trim().to_string();
                tokio::spawn(async move { while let Ok(Some(_)) = stdout.next_line().await {} });
                return Ok(Self { child, url });
            }
        }
        let said = said.await.unwrap_or_default().join("\n");
        bail!("luu's server did not start:\n{said}")
    }

    async fn stop(mut self) {
        drop(self.child.stdin.take());
        if tokio::time::timeout(Duration::from_secs(10), self.child.wait())
            .await
            .is_err()
        {
            let _ = self.child.start_kill();
        }
    }
}

/// A socket on a session in `here`, and the server it is on: this one's own,
/// or the address of the one that was running.
///
/// The one already running is used where it can be, because a second beside it
/// would load a local model a second time.
async fn reach(options: &Options, here: &Path) -> Result<(Socket, ServerMessage, Server)> {
    let url = options.url.as_deref().unwrap_or(HERE).trim_end_matches('/');
    match join(url, options, here).await {
        Ok((socket, hello)) => return Ok((socket, hello, Server::Running(url.to_string()))),
        Err(error) if options.url.is_some() => return Err(error),
        Err(_) => {}
    }
    let own = Own::start(options).await?;
    match open(&own.url, None).await {
        Ok((socket, hello)) => Ok((socket, hello, Server::Own(own))),
        Err(error) => {
            own.stop().await;
            Err(error)
        }
    }
}

/// A new session in `here`, on the server at `url`.
async fn join(url: &str, options: &Options, here: &Path) -> Result<(Socket, ServerMessage)> {
    // No proxy: this is a request to a machine the person named, or to itself.
    let http = reqwest::Client::builder()
        .no_proxy()
        .connect_timeout(Duration::from_secs(2))
        .build()?;
    let read = async |path: &str| -> Result<serde_json::Value> {
        let answer = http
            .get(format!("{url}{path}"))
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .with_context(|| format!("no luu answers at {url}"))?;
        if answer.status() == reqwest::StatusCode::UNAUTHORIZED {
            bail!("{url} asks for a token or a login, which luu code does not do yet");
        }
        answer
            .error_for_status()?
            .json()
            .await
            .with_context(|| format!("{url} is not a luu"))
    };
    let settings = read("/api/settings").await?;
    let root = settings["root"]
        .as_str()
        .map(PathBuf::from)
        .with_context(|| format!("{url} is not a luu"))?;
    let here = here.canonicalize().context("the working directory")?;
    let folder = here.strip_prefix(&root).map_err(|_| {
        anyhow::anyhow!(
            "the luu at {url} works in {}, and {} is not in it",
            root.display(),
            here.display()
        )
    })?;
    // Where the page's own dialog would start one with nothing chosen.
    let runtime = read("/api/postures").await?["default_runtime"].clone();
    let answer = http
        .post(format!("{url}/api/sessions"))
        .json(&serde_json::json!({
            "folder": folder.to_string_lossy(),
            "provider": options.provider,
            "model": options.model,
            "runtime": runtime,
            "beside": true,
        }))
        .send()
        .await?;
    if !answer.status().is_success() {
        bail!("{url} did not start a session: {}", answer.text().await?);
    }
    let made: serde_json::Value = answer.json().await?;
    let id = made["id"].as_str().context("a session with no name")?;
    open(url, Some(id)).await
}

/// The protocol's socket, greeted.
async fn open(url: &str, session: Option<&str>) -> Result<(Socket, ServerMessage)> {
    let at = url
        .strip_prefix("http")
        .with_context(|| format!("{url} is not an http address"))?;
    let query = session.map_or_else(String::new, |id| format!("?session={id}"));
    let (mut socket, _) = tokio_tungstenite::connect_async(format!("ws{at}/ws{query}"))
        .await
        .with_context(|| format!("the socket at {url}"))?;
    let first = tokio::time::timeout(Duration::from_secs(10), socket.next())
        .await
        .context("the server did not say hello")?;
    let Some(Ok(Frame::Text(text))) = first else {
        bail!("the server closed the socket before saying hello");
    };
    // The number before the message: a server that speaks another version may
    // say hello in a shape this one cannot read.
    let spoken = serde_json::from_str::<serde_json::Value>(&text)?["protocol"].as_u64();
    if spoken != Some(protocol::VERSION.into()) {
        bail!(
            "the luu at {url} speaks protocol {}, and this one {}: they are different versions",
            spoken.map_or("?".to_string(), |n| n.to_string()),
            protocol::VERSION
        );
    }
    send(
        &mut socket,
        &ClientMessage::Hello {
            protocol: protocol::VERSION,
            format: agent_core::record::FORMAT,
        },
    )
    .await?;
    Ok((socket, serde_json::from_str(&text)?))
}
