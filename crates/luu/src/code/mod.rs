//! `luu code`: the conversation in a terminal.
//!
//! **A client of `luu serve`, not a second agent.** The gate, the sandbox, the
//! sessions and the window are the server's, reached over the same `/ws` and
//! `/api` the page uses; what is here is a prompt, the lines a turn makes, and
//! the questions it asks. See `RECORD/2026-12-22.luu-code.WIP.md`.

mod app;
mod diff;
mod editor;
mod files;
mod markdown;
mod pick;
mod reply;
mod screen;
mod server;

use std::io::{IsTerminal, Write};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use agent_core::protocol::ServerMessage;
use anyhow::{Context, Result, bail};
use crossterm::event::{DisableBracketedPaste, EnableBracketedPaste, EventStream};
use futures_util::StreamExt;
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message as Frame;

use app::{Action, App, Ask, Want};
use pick::Choice;
use screen::{Screen, dim, yellow};
use server::{Client, Destination, Joined, Server, Socket, Window, reach, send};

#[derive(Debug, Default)]
pub struct Options {
    /// The server to use and no other.
    pub url: Option<String>,
    /// Its bearer token's file. Read with `url` and not without.
    pub auth_token_file: Option<PathBuf>,
    /// The folder there, under that server's root.
    pub folder: Option<String>,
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
    // Ready before the first block of code is, and beside everything else.
    std::thread::spawn(crate::highlight::warm);
    let here = std::env::current_dir().context("the working directory")?;
    let (client, joined, server) = reach(&options, &here).await?;
    let Joined {
        mut socket, hello, ..
    } = joined;

    let folder = client.base.file_name().map_or_else(
        || client.base.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    );
    // Its own server was told by its flags, and starts every session there.
    let chosen = match &server {
        Server::Own(_) => Destination::default(),
        Server::Running(_) => Destination {
            provider: options.provider.clone(),
            model: options.model.clone(),
        },
    };
    let mut app = App::new(screen::plain(&folder), chosen);
    let ServerMessage::Hello { backend, model, .. } = &hello else {
        bail!("the server did not say hello first");
    };
    app.say(format!(
        "luu {} · {} · {}",
        env!("CARGO_PKG_VERSION"),
        screen::plain(model),
        dim(&screen::plain(&client.base.display().to_string())),
    ));
    if let Server::Running(url) = &server {
        app.say(dim(&format!("  in the luu already running at {url}")));
    }
    if client.in_the_clear() {
        app.say(yellow(
            "  over plain http: what is said here can be read on the way, a token included",
        ));
    }
    if backend == "mock" {
        app.say(yellow(
            "  no model is set up, so the answers are made up: `luu serve`, then Settings → Models",
        ));
    }
    app.hear(hello, Instant::now());

    let ended = talk(&mut app, &client, &mut socket).await;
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

async fn talk(app: &mut App, client: &Client, socket: &mut Socket) -> Result<()> {
    let _raw = Raw::enter()?;
    let mut out = std::io::stdout();
    let mut screen = Screen::default();
    let mut keys = EventStream::new();
    let mut told = std::pin::pin!(told_to_stop());
    // Tokens come faster than a person reads: drawn at most this often.
    let mut frame = tokio::time::interval(Duration::from_millis(33));
    frame.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut seconds = 0;
    // One thing is asked of the server at a time, beside the conversation and
    // not in its way.
    let mut asking: Option<JoinHandle<Result<Answer>>> = None;
    // And what the screen wants, each in its own time.
    let (found, mut finds) = tokio::sync::mpsc::unbounded_channel();
    {
        let (client, found) = (client.clone(), found.clone());
        tokio::spawn(async move { found.send(Found::Prompts(client.prompts().await)) });
    }
    let mut dirty = true;
    let ended = loop {
        tokio::select! {
            _ = frame.tick() => {
                let now = seconds + 1;
                // The clock in the status row.
                dirty |= app.is_busy() && now % 30 == 0;
                seconds = now;
                for want in app.wants() {
                    let (client, found) = (client.clone(), found.clone());
                    tokio::spawn(async move { found.send(find(client, want).await) });
                }
                if std::mem::take(&mut dirty) {
                    paint(app, &mut screen, &mut out)?;
                }
            }
            key = keys.next() => match key {
                Some(Ok(event)) => {
                    dirty = true;
                    match app.typed(event, Instant::now()) {
                        Some(Action::Send(message)) => send(socket, &message).await?,
                        Some(Action::Ask(ask)) => {
                            asking = Some(tokio::spawn(answer(client.clone(), ask)));
                        }
                        Some(Action::Forget) => {
                            if let Some(asking) = asking.take() {
                                asking.abort();
                            }
                        }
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
            Some(find) = finds.recv() => {
                dirty = true;
                match find {
                    Found::Window(session, window) if session == app.session() => {
                        app.measured(window);
                    }
                    Found::Files(session, files) if session == app.session() => {
                        if let Some(Action::Send(message)) = app.listed(files, Instant::now()) {
                            send(socket, &message).await?;
                        }
                    }
                    Found::File(call, file) => app.compared(call, &file, Instant::now()),
                    Found::Prompts(prompts) => app.editor.remember(prompts),
                    Found::Window(..) | Found::Files(..) => {}
                }
            }
            answer = finished(&mut asking) => {
                dirty = true;
                match answer.unwrap_or_else(|| Err(anyhow::anyhow!("the question was lost"))) {
                    Err(error) => app.failed(&format!("{error:#}")),
                    Ok(Answer::Choices(choices, said)) => app.offer(choices, said),
                    Ok(Answer::Moved) => app.moved(),
                    Ok(Answer::Joined(joined)) => {
                        let Joined { socket: next, hello, view } = *joined;
                        let mut left = std::mem::replace(socket, next);
                        tokio::spawn(async move { left.close(None).await });
                        app.joined(hello, view.as_deref(), Instant::now());
                    }
                }
            }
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
    app.wide(cols);
    let done = app.take_done();
    let live = app.live(cols, lines, Instant::now());
    screen.draw(out, &done, live, (cols, lines))?;
    Ok(())
}

/// What the server answered to a [`Want`], and the session it is about.
enum Found {
    Window(String, Option<Window>),
    Files(String, Vec<files::File>),
    File(app::CallId, diff::Now),
    Prompts(Vec<String>),
}

async fn find(client: Client, want: Want) -> Found {
    match want {
        Want::Window { session } => {
            let window = client.window(&session).await;
            Found::Window(session, window)
        }
        Want::Files { session } => {
            let files = client.files(&session).await;
            Found::Files(session, files)
        }
        Want::File {
            session,
            path,
            call,
        } => Found::File(call, client.file(&session, &path).await),
    }
}

/// What the server answered to an [`Ask`].
enum Answer {
    Choices(Vec<Choice>, Vec<String>),
    Joined(Box<Joined>),
    Moved,
}

async fn answer(client: Client, ask: Ask) -> Result<Answer> {
    Ok(match ask {
        Ask::Sessions { current } => Answer::Choices(client.sessions(&current).await?, Vec::new()),
        Ask::Models { current } => {
            let (choices, said) = client.models(&current).await?;
            Answer::Choices(choices, said)
        }
        Ask::Start(to) => Answer::Joined(Box::new(client.start(&to).await?)),
        Ask::Resume { id, live, to } => {
            Answer::Joined(Box::new(client.resume(&id, live, &to).await?))
        }
        Ask::Move { id, to } => {
            client.send_to(&id, &to).await?;
            Answer::Moved
        }
    })
}

/// What a task came to, once it has, and never while there is none.
async fn finished<T>(task: &mut Option<JoinHandle<T>>) -> Option<T> {
    match task {
        None => std::future::pending().await,
        Some(running) => {
            let done = running.await.ok();
            *task = None;
            done
        }
    }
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
