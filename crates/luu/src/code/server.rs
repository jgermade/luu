//! The server the conversation is with: found or started, and asked for what
//! the socket does not carry — sessions, models, the window.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use agent_core::api::{Budget, SessionSummary, SessionView};
use agent_core::protocol::{self, ClientMessage, ServerMessage};
use anyhow::{Context, Result, bail};
use futures_util::{SinkExt, StreamExt};
use reqwest::{Method, StatusCode, header};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio_tungstenite::tungstenite::Message as Frame;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

use super::Options;
use super::diff::Now;
use super::files::File;
use super::pick::{Choice, Pick};
use super::screen::plain;

pub type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// Where `luu serve` listens when nothing says otherwise.
const HERE: &str = "http://127.0.0.1:7878";

/// A provider, and a model there.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Destination {
    pub provider: Option<String>,
    pub model: Option<String>,
}

/// What a turn sent, in tokens, and the window it was sent in where it is known.
pub type Window = (u32, Option<u32>);

/// A session, on a socket of its own.
pub struct Joined {
    pub socket: Socket,
    pub hello: ServerMessage,
    /// What was said in it, for one that is picked up again.
    pub view: Option<Box<SessionView>>,
}

/// The server this process started, for as long as it is talked to. It ends
/// when its stdin does, so it goes with this process however this one ends.
pub struct Own {
    child: tokio::process::Child,
    pub url: String,
}

pub enum Server {
    Own(Own),
    /// The address of the one that was running.
    Running(String),
}

impl Own {
    pub async fn start(options: &Options) -> Result<Self> {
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

    pub async fn stop(mut self) {
        drop(self.child.stdin.take());
        if tokio::time::timeout(Duration::from_secs(10), self.child.wait())
            .await
            .is_err()
        {
            let _ = self.child.start_kill();
        }
    }
}

/// The server, and the folder of it this terminal works in.
#[derive(Debug, Clone)]
pub struct Client {
    http: reqwest::Client,
    pub url: reqwest::Url,
    token: Option<header::HeaderValue>,
    /// Under the server's root, as it names one.
    folder: String,
    /// The same, as a path of the machine the server is on.
    pub base: PathBuf,
}

/// The server to talk to: this one's own, or the one that was running.
///
/// The one already running is used where it can be, because a second beside it
/// would load a local model a second time.
pub async fn reach(options: &Options, here: &Path) -> Result<(Client, Joined, Server)> {
    let chosen = Destination {
        provider: options.provider.clone(),
        model: options.model.clone(),
    };
    let running = async {
        let client = Client::new(options, options.url.as_deref().unwrap_or(HERE), here).await?;
        let joined = client.start(&chosen).await?;
        Ok((client, joined))
    };
    match running.await {
        Ok((client, joined)) => {
            let url = client.url.to_string();
            return Ok((client, joined, Server::Running(url)));
        }
        Err(error) if options.url.is_some() => return Err(error),
        Err(_) => {}
    }
    let own = Own::start(options).await?;
    let joined = async {
        let client = Client::new(options, &own.url, here).await?;
        // Its flags already say the provider and the model.
        let joined = client.start(&Destination::default()).await?;
        Ok((client, joined))
    };
    match joined.await {
        Ok((client, joined)) => Ok((client, joined, Server::Own(own))),
        Err(error) => {
            own.stop().await;
            Err(error)
        }
    }
}

impl Client {
    async fn new(options: &Options, url: &str, here: &Path) -> Result<Self> {
        let token = match (&options.url, &options.auth_token_file) {
            (Some(_), Some(file)) => {
                let token = crate::secret::read(
                    file,
                    "the auth token file",
                    "makes the token as public as the port it guards",
                )?;
                let mut token = header::HeaderValue::from_str(&format!("Bearer {token}"))
                    .with_context(|| format!("the token in {}", file.display()))?;
                token.set_sensitive(true);
                Some(token)
            }
            _ => None,
        };
        let mut client = Self {
            // No proxy: this is a request to a machine the person named, or to
            // itself. No redirect: the token is for this address.
            http: reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(Duration::from_secs(5))
                .build()?,
            url: reqwest::Url::parse(url)
                .ok()
                .filter(|url| matches!(url.scheme(), "http" | "https") && url.has_host())
                .with_context(|| format!("{url} is not an http address"))?,
            token,
            folder: String::new(),
            base: PathBuf::new(),
        };
        let settings = client.get(&["api", "settings"], &[]).await?;
        let root = settings["root"]
            .as_str()
            .map(PathBuf::from)
            .with_context(|| format!("{url} is not a luu"))?;
        client.folder = match &options.folder {
            Some(folder) => folder.clone(),
            None => {
                let here = here.canonicalize().context("the working directory")?;
                let under = here.strip_prefix(&root).map_err(|_| {
                    anyhow::anyhow!(
                        "the luu at {url} works in {}, and {} is not in it: --folder names one \
                         that is",
                        root.display(),
                        here.display()
                    )
                })?;
                under.to_string_lossy().into_owned()
            }
        };
        client.base = match client.folder.as_str() {
            "" => root,
            folder => root.join(folder),
        };
        Ok(client)
    }

    /// Whether what is said to it crosses a network as it is written.
    pub fn in_the_clear(&self) -> bool {
        let host = self.url.host_str().unwrap_or_default();
        self.url.scheme() == "http" && !crate::serve::host_is_loopback(host)
    }

    fn at(&self, path: &[&str], query: &[(&str, &str)]) -> reqwest::Url {
        let mut url = self.url.clone();
        url.path_segments_mut()
            .expect("an http address has a path")
            .pop_if_empty()
            .extend(path);
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
        }
        url
    }

    async fn ask(&self, method: Method, url: reqwest::Url, body: Option<Value>) -> Result<Value> {
        let (status, text) = self.answer(method, url, body).await?;
        if !status.is_success() {
            match text.trim() {
                "" => bail!("the server answered {status}"),
                said => bail!("{said}"),
            }
        }
        serde_json::from_str(&text).with_context(|| format!("{} is not a luu", self.url))
    }

    async fn answer(
        &self,
        method: Method,
        url: reqwest::Url,
        body: Option<Value>,
    ) -> Result<(StatusCode, String)> {
        // Starting a container or a model's engine takes its time; reading
        // does not.
        let patience = match method {
            Method::GET => Duration::from_secs(15),
            _ => Duration::from_secs(300),
        };
        let mut request = self.http.request(method, url).timeout(patience);
        if let Some(token) = &self.token {
            request = request.header(header::AUTHORIZATION, token.clone());
        }
        if let Some(body) = body {
            request = request.json(&body);
        }
        let answer = request
            .send()
            .await
            .map_err(|error| match error.is_connect() {
                true => anyhow::anyhow!("no luu answers at {}", self.url),
                false => anyhow::Error::new(error.without_url()).context("asking the server"),
            })?;
        let status = answer.status();
        if status == StatusCode::UNAUTHORIZED {
            let wants_token = answer.headers().contains_key(header::WWW_AUTHENTICATE);
            bail!(match (wants_token, &self.token) {
                (true, None) => format!(
                    "{} asks for a token: --auth-token-file names the file it is in",
                    self.url
                ),
                (true, Some(_)) => format!("{} does not take that token", self.url),
                (false, _) => format!(
                    "{} has users who log in, which luu code does not do yet",
                    self.url
                ),
            });
        }
        let text = answer.text().await.context("the server's answer")?;
        Ok((status, text))
    }

    async fn get(&self, path: &[&str], query: &[(&str, &str)]) -> Result<Value> {
        self.ask(Method::GET, self.at(path, query), None).await
    }

    async fn post(&self, path: &[&str], body: Value) -> Result<Value> {
        self.ask(Method::POST, self.at(path, &[]), Some(body)).await
    }

    /// A new session in this folder.
    pub async fn start(&self, to: &Destination) -> Result<Joined> {
        // Where the page's own dialog would start one with nothing chosen.
        let runtime = self.get(&["api", "postures"], &[]).await?["default_runtime"].take();
        let made = self
            .post(
                &["api", "sessions"],
                json!({
                    "folder": self.folder,
                    "provider": to.provider,
                    "model": to.model,
                    "runtime": runtime,
                    "beside": true,
                }),
            )
            .await?;
        let id = made["id"].as_str().context("a session with no name")?;
        let (socket, hello) = self.open(id).await?;
        Ok(Joined {
            socket,
            hello,
            view: None,
        })
    }

    /// A session picked up where it was left. One that is live is joined as it
    /// is, whatever `to` says: somebody may be using it in the page.
    pub async fn resume(&self, id: &str, live: bool, to: &Destination) -> Result<Joined> {
        let to = match live {
            true => &Destination::default(),
            false => to,
        };
        self.send_to(id, to).await?;
        let (socket, hello) = self.open(id).await?;
        // After the socket, so nothing said in between is missed.
        let view = self.get(&["api", "sessions", id], &[]).await?;
        let view = serde_json::from_value(view).context("a session this luu cannot read")?;
        Ok(Joined {
            socket,
            hello,
            view: Some(Box::new(view)),
        })
    }

    /// Moves a session to another model, its history with it. Its socket says
    /// hello again.
    pub async fn send_to(&self, id: &str, to: &Destination) -> Result<()> {
        self.post(
            &["api", "sessions", id, "resume"],
            json!({"provider": to.provider, "model": to.model, "beside": true}),
        )
        .await
        .map(|_| ())
    }

    /// The sessions of this folder that can be picked up, `current` aside.
    pub async fn sessions(&self, current: &str) -> Result<Vec<Choice>> {
        let rows = self
            .get(&["api", "sessions"], &[("folder", &self.folder)])
            .await?;
        let mut rows: Vec<SessionSummary> =
            serde_json::from_value(rows).context("a list this luu cannot read")?;
        rows.retain(|row| row.id != current && row.turns > 0 && row.archived_at.is_none());
        rows.sort_by_key(|row| std::cmp::Reverse(row.written_at.unwrap_or(row.started_at)));
        let now = crate::session::now_ms();
        Ok(rows
            .into_iter()
            .map(|row| {
                let turns = match row.turns {
                    1 => "1 turn".to_string(),
                    turns => format!("{turns} turns"),
                };
                let state = match row.live.as_ref().map(|live| live.state.as_str()) {
                    Some("running") => " · running",
                    Some("gate") => " · waiting for an answer",
                    _ => "",
                };
                let ago = ago(now.saturating_sub(row.written_at.unwrap_or(row.started_at)));
                Choice {
                    label: plain(&row.title.replace('\n', " ")),
                    note: format!("{ago} · {turns} · {}{state}", plain(&row.model)),
                    pick: Pick::Session {
                        id: row.id,
                        live: row.live.is_some(),
                    },
                }
            })
            .collect())
    }

    /// Every model of every provider, the current one's first, and what the
    /// providers that listed none said.
    pub async fn models(&self, current: &str) -> Result<(Vec<Choice>, Vec<String>)> {
        let session = [("session", current)];
        let (settings, view) = tokio::try_join!(
            self.get(&["api", "settings"], &session),
            self.get(&["api", "providers"], &[]),
        )?;
        let on = settings["profile"].as_str();
        let idle: Vec<&str> = view["idle"]
            .as_array()
            .map(|names| names.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        let mut names: Vec<&String> = ["providers", "linked"]
            .iter()
            .filter_map(|key| view[key].as_object())
            .flat_map(|named| named.keys())
            .filter(|name| !idle.contains(&name.as_str()))
            .collect();
        names.sort_by_key(|name| (on != Some(name.as_str()), name.as_str()));
        let asked = names.iter().map(|name| async move {
            let answer = self
                .get(&["api", "providers", name.as_str(), "models"], &[])
                .await;
            (name.as_str(), answer)
        });
        let (mut choices, mut said) = (Vec::new(), Vec::new());
        for (name, answer) in futures_util::future::join_all(asked).await {
            let answer = answer.unwrap_or_else(|error| json!({"reason": format!("{error:#}")}));
            let mut models: Vec<&str> = answer["models"]
                .as_array()
                .map(|models| models.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            // One that lists nothing may still say which it serves.
            if models.is_empty() {
                models.extend(answer["suggested"].as_str());
            }
            if models.is_empty() {
                let why = answer["reason"].as_str().unwrap_or("it lists no model");
                said.push(format!(
                    "{}: {}",
                    plain(name),
                    plain(&why.replace('\n', " "))
                ));
            }
            for model in models {
                let label = answer["labels"][model].as_str().unwrap_or(model);
                let now = on == Some(name) && settings["model"].as_str() == Some(model);
                choices.push(Choice {
                    label: plain(label),
                    note: format!("{}{}", plain(name), if now { " · now" } else { "" }),
                    pick: Pick::Model(Destination {
                        provider: Some(name.to_string()),
                        model: Some(model.to_string()),
                    }),
                });
            }
        }
        Ok((choices, said))
    }

    /// What the last turn took of the window.
    pub async fn window(&self, id: &str) -> Option<Window> {
        let answer = self.get(&["api", "sessions", id, "context"], &[]).await;
        let budget: Budget = serde_json::from_value(answer.ok()?["budget"].take()).ok()?;
        let sent = budget
            .buckets
            .iter()
            .filter(|bucket| bucket.name != "reserve")
            .map(|bucket| bucket.tokens)
            .sum();
        Some((sent, budget.limit.filter(|limit| *limit > 0)))
    }

    /// The files of the session's folder. None where they cannot be had: an
    /// `@` is then a character like any other.
    pub async fn files(&self, session: &str) -> Vec<File> {
        let path = ["api", "workspace", "files"];
        let answer = self.get(&path, &[("session", session)]).await;
        answer
            .ok()
            .and_then(|files| serde_json::from_value(files).ok())
            .unwrap_or_default()
    }

    /// A file of the session's folder, as it is now.
    pub async fn file(&self, session: &str, path: &str) -> Now {
        #[derive(serde::Deserialize)]
        struct View {
            truncated: bool,
            lines: Vec<Vec<Chunk>>,
        }
        #[derive(serde::Deserialize)]
        struct Chunk {
            text: String,
        }
        let query = [("session", session), ("path", path)];
        let url = self.at(&["api", "workspace", "file"], &query);
        let view = match self.answer(Method::GET, url, None).await {
            // The path's own, and not the session's or a folder's.
            Ok((StatusCode::NOT_FOUND, why))
                if !why.contains("is a directory") && !why.contains("is not live") =>
            {
                return Now::Absent;
            }
            Ok((status, text)) if status.is_success() => serde_json::from_str::<View>(&text),
            _ => return Now::Unknown,
        };
        let Some(view) = view.ok().filter(|view| !view.truncated) else {
            return Now::Unknown;
        };
        let lines: Vec<String> = view
            .lines
            .into_iter()
            .map(|line| line.into_iter().map(|chunk| chunk.text).collect())
            .collect();
        Now::Text(lines.join("\n"))
    }

    /// What was asked in this folder before, the oldest first.
    pub async fn prompts(&self) -> Vec<String> {
        let folder = [("folder", self.folder.as_str())];
        let answer = self.get(&["api", "prompts"], &folder).await;
        answer
            .ok()
            .and_then(|prompts| serde_json::from_value(prompts).ok())
            .unwrap_or_default()
    }

    /// The protocol's socket on session `id`, greeted.
    async fn open(&self, id: &str) -> Result<(Socket, ServerMessage)> {
        let mut at = self.at(&["ws"], &[("session", id)]);
        let scheme = match at.scheme() {
            "https" => "wss",
            _ => "ws",
        };
        at.set_scheme(scheme).expect("both are special schemes");
        let mut request = at.as_str().into_client_request()?;
        if let Some(token) = &self.token {
            request
                .headers_mut()
                .insert(header::AUTHORIZATION, token.clone());
        }
        let url = &self.url;
        let connecting = tokio_tungstenite::connect_async(request);
        let (mut socket, _) = tokio::time::timeout(Duration::from_secs(10), connecting)
            .await
            .context("the server's socket did not open")?
            .with_context(|| format!("the socket at {url}"))?;
        let first = tokio::time::timeout(Duration::from_secs(10), socket.next())
            .await
            .context("the server did not say hello")?;
        let Some(Ok(Frame::Text(text))) = first else {
            bail!("the server closed the socket before saying hello");
        };
        // The number before the message: a server that speaks another version
        // may say hello in a shape this one cannot read.
        let spoken = serde_json::from_str::<Value>(&text)?["protocol"].as_u64();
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
}

pub async fn send(socket: &mut Socket, message: &ClientMessage) -> Result<()> {
    let text = serde_json::to_string(message).expect("a message always serializes");
    socket
        .send(Frame::Text(text.into()))
        .await
        .context("the server went away")
}

fn ago(ms: u64) -> String {
    match ms / 60_000 {
        0 => "just now".to_string(),
        minutes @ 1..60 => format!("{minutes} min ago"),
        minutes @ 60..1440 => format!("{} h ago", minutes / 60),
        minutes => format!("{} d ago", minutes / 1440),
    }
}
