//! Any OpenAI-compatible server (`POST /chat/completions`, SSE stream).
//!
//! One implementation, and `llama-server`, vLLM, LM Studio, Ollama's own `/v1`
//! and the hosted endpoints all arrive — which is why this is roadmap item 1:
//! five of six machines in
//! [`ROADMAP/2026-09-01/machines.md`](../../../../ROADMAP/2026-09-01/machines.md)
//! serve through one of those rather than through Ollama.
//!
//! **The rule AGENTS.md prints in bold does not apply here, and assuming it did
//! would be the bug.** For Ollama the window has to be *sent*, as
//! `options.num_ctx`, or the server silently truncates to its own default. This
//! API has no field for the window at all: `max_tokens` caps the *output*, and
//! on `llama-server`, vLLM and LM Studio the window is what the server was
//! started with (`llama-server -c 8192`). So `context_limit` is not sent — not
//! because it does not matter, but because there is nowhere to put it that
//! would not be a different number in a different field.
//!
//! The check therefore moves to the response: `usage.prompt_tokens` comes back
//! on every call and is already compared against our own count per turn. Which
//! is why [`stream_options`] is not optional here — see [`Body`].
//!
//! **Reasoning that arrives in a field of its own** — `reasoning_content`
//! (DeepSeek, Alibaba Cloud's compatible mode, vLLM) or `reasoning`
//! (OpenRouter, llama-server with `--reasoning-format`) — streams up as
//! `<think>…</think>`, as the Anthropic backend's thinking blocks do, so it is
//! shown and folded like every other model's. And **a reply's thinking goes
//! back only to the destination that wrote it**: every earlier answer this
//! backend did not stream itself — another provider's, before a switch — goes
//! up with its `<think>` cut out. See [`Written`] and
//! `RECORD/2026-11-09.thinking-on-an-openai-compatible-server.completed.md`.
//!
//! See `RECORD/2026-09-01.an-openai-compatible-backend.completed.md`.

use std::collections::VecDeque;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::Mutex;

use futures_util::StreamExt;
use serde::Deserialize;

use super::{
    Backend, BackendError, BackendFuture, Chunk, ChunkStream, CompletionRequest, Constraint,
    Message, Role, StopReason, Usage, without_thinking,
};
use crate::tools::thinking_spans;

/// `llama-server`'s default. Not a claim that it is the likeliest server, just
/// the one this repository's own recipe would reach for first.
pub const DEFAULT_BASE_URL: &str = "http://127.0.0.1:8080/v1";

pub struct OpenAi {
    base_url: String,
    /// `openai@<host>`, because the record header's whole job is that two runs
    /// are comparable — and "openai" alone cannot tell a 7B on a laptop from a
    /// hosted frontier model.
    name: String,
    api_key: Option<String>,
    http: reqwest::Client,
    /// The replies with thinking this backend streamed, so they go back with
    /// it and nothing else's does.
    written: Written,
}

/// How many replies [`Written`] remembers: a key apiece, so a long session's
/// worth rather than the Anthropic backend's handful of block lists.
const REMEMBERED: usize = 4096;

/// The replies with thinking in them that this backend wrote, by a hash of
/// the model and of the text it streamed up — which is the text the loop puts
/// in the history, so the same message comes back with the same key.
///
/// A reply found here goes back as it came, `<think>` and all: a model that
/// thinks between tool calls is shown its own reasoning, which is what
/// interleaved thinking needs. Any other reply with thinking in it — another
/// provider's before a switch, or one luu edited since — goes back without it.
/// A backend is built per destination, so a switch starts with nothing
/// remembered, as the Anthropic backend's `Replies` does.
#[derive(Default)]
struct Written {
    keys: Mutex<VecDeque<u64>>,
}

impl Written {
    fn key(model: &str, text: &str) -> u64 {
        let mut hasher = DefaultHasher::new();
        model.hash(&mut hasher);
        text.hash(&mut hasher);
        hasher.finish()
    }

    fn keep(&self, model: &str, text: &str) {
        let key = Self::key(model, text);
        let mut keys = self
            .keys
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        keys.retain(|k| *k != key);
        keys.push_back(key);
        while keys.len() > REMEMBERED {
            keys.pop_front();
        }
    }

    fn wrote(&self, model: &str, text: &str) -> bool {
        let key = Self::key(model, text);
        self.keys
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .contains(&key)
    }
}

/// The history as this destination is sent it: an earlier answer with
/// thinking it did not write goes up without the thinking. One left with
/// nothing — all thinking, cut off before it answered — is dropped, and the
/// two user messages either side of it become one, so the roles still take
/// turns for a template that refuses otherwise.
fn sendable(history: &[Message], wrote: impl Fn(&str) -> bool) -> Vec<Message> {
    let mut out: Vec<Message> = Vec::with_capacity(history.len());
    let mut dropped = false;
    for message in history {
        if message.role == Role::Assistant
            && !thinking_spans(&message.content).is_empty()
            && !wrote(&message.content)
        {
            let text = without_thinking(&message.content);
            dropped = text.is_empty();
            if !dropped {
                out.push(Message::assistant(text));
            }
            continue;
        }
        match out.last_mut() {
            Some(last) if dropped && message.role == Role::User && last.role == Role::User => {
                last.content.push_str("\n\n");
                last.content.push_str(&message.content);
            }
            _ => out.push(message.clone()),
        }
        dropped = false;
    }
    out
}

impl OpenAi {
    pub fn new(base_url: impl Into<String>) -> Self {
        let base_url = base_url.into().trim_end_matches('/').to_string();
        let name = format!("openai@{}", host_of(&base_url));
        Self {
            base_url,
            name,
            api_key: None,
            http: reqwest::Client::new(),
            written: Written::default(),
        }
    }

    /// The bearer token, when the endpoint wants one.
    ///
    /// Absent means **no header at all**, which is what a local `llama-server`
    /// wants: an empty bearer is worse than nothing, since a server that checks
    /// keys would then reject with a message about the wrong thing.
    pub fn with_api_key(mut self, key: impl Into<String>) -> Self {
        self.api_key = Some(key.into());
        self
    }

    /// Another client than the default: one that dials a unix socket, which
    /// is how a provider another luu offers is reached — through the link,
    /// never through a port on loopback. See `luu`'s `crate::link`.
    pub fn with_http(mut self, http: reqwest::Client) -> Self {
        self.http = http;
        self
    }

    /// What a run should be told once, before it measures anything.
    ///
    /// `None` when there is nothing to warn about. This is the sentence that
    /// keeps the untransferable rule visible: the caller budgeted against a
    /// window this API gives it no way to send, so the two can disagree and the
    /// only place that shows is `usage.prompt_tokens` afterwards.
    pub fn window_caveat(context_limit: Option<u32>) -> Option<String> {
        let limit = context_limit.filter(|limit| *limit > 0)?;
        Some(format!(
            "the window is the server's: --context-limit {limit} is what this run \
             budgets against and there is no field on this API to send it in. Start the \
             server with at least {limit} (llama-server -c {limit}, vLLM \
             --max-model-len {limit}); the prompt_tokens each turn reports is what \
             actually arrived."
        ))
    }
}

impl Default for OpenAi {
    fn default() -> Self {
        Self::new(DEFAULT_BASE_URL)
    }
}

/// `host:port` out of a base URL, for the backend's name. Falls back to the
/// whole string rather than to something invented: a name nobody can trace back
/// to an endpoint is the failure this exists to avoid.
pub(super) fn host_of(base_url: &str) -> String {
    base_url
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(base_url)
        .split('/')
        .next()
        .unwrap_or(base_url)
        .to_string()
}

#[derive(serde::Serialize)]
struct Body<'a> {
    model: &'a str,
    /// The messages as they are under the fenced transport, or converted by
    /// [`super::native::messages`] under the native one.
    messages: serde_json::Value,
    /// Absent under the fenced transport, which is what every request before
    /// it sent. See `RECORD/2026-09-30.native-tool-calls.completed.md`.
    #[serde(skip_serializing_if = "Option::is_none")]
    tools: Option<Vec<serde_json::Value>>,
    stream: bool,
    /// **Always sent.** Without it these servers stream no usage at all, and a
    /// backend that then reported zero would be claiming the server saw an
    /// empty prompt — the number the budget panel plots against our own count.
    stream_options: StreamOptions,
    #[serde(skip_serializing_if = "Option::is_none")]
    temperature: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    seed: Option<u32>,
    // No `max_tokens`, and no window: see the module note. The output cap that
    // *would* belong here is `--reserve`, which `CompletionRequest` does not
    // carry — one change with one argument, not a field smuggled in beside this.
    #[serde(skip_serializing_if = "Option::is_none")]
    response_format: Option<ResponseFormat<'a>>,
    /// Raw GBNF, undocumented on this endpoint and honoured anyway on a
    /// standalone `llama-server` — silently ignored by Ollama's own `/v1`.
    /// See `RECORD/2026-09-14.the-bare-grammar-field.completed.md`.
    #[serde(skip_serializing_if = "Option::is_none")]
    grammar: Option<&'a str>,
}

#[derive(serde::Serialize)]
struct StreamOptions {
    include_usage: bool,
}

/// The shape every server that documents `response_format` at all agrees
/// on. `name` is fixed rather than threaded from the caller: one schema, one
/// call, and nothing here reads the name back.
#[derive(serde::Serialize)]
struct ResponseFormat<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    json_schema: JsonSchema<'a>,
}

#[derive(serde::Serialize)]
struct JsonSchema<'a> {
    name: &'static str,
    schema: &'a serde_json::Value,
}

/// Only the fields we act on, so a server-side addition never breaks the parse.
#[derive(Deserialize)]
struct Event {
    #[serde(default)]
    choices: Vec<Choice>,
    /// Arrives on its own final event, after the last choice, when
    /// `include_usage` was asked for.
    #[serde(default)]
    usage: Option<ApiUsage>,
    #[serde(default)]
    error: Option<ApiError>,
}

#[derive(Deserialize)]
struct Choice {
    #[serde(default)]
    delta: Delta,
    #[serde(default)]
    finish_reason: Option<String>,
}

#[derive(Deserialize, Default)]
struct Delta {
    #[serde(default)]
    content: Option<String>,
    /// A thinking model's reasoning, apart from its answer: DeepSeek's name
    /// for it, which Alibaba Cloud's compatible mode and vLLM kept.
    #[serde(default)]
    reasoning_content: Option<String>,
    /// The same, by OpenRouter's and llama-server's name.
    #[serde(default)]
    reasoning: Option<String>,
    /// A call the server parsed out of the model's reply, in pieces: the
    /// first delta for an `index` names it, the ones after carry fragments of
    /// its arguments' JSON string.
    #[serde(default)]
    tool_calls: Vec<DeltaCall>,
}

#[derive(Deserialize)]
struct DeltaCall {
    #[serde(default)]
    index: usize,
    #[serde(default)]
    function: Option<DeltaFunction>,
}

#[derive(Deserialize)]
struct DeltaFunction {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    arguments: Option<String>,
}

#[derive(Deserialize)]
struct ApiUsage {
    #[serde(default)]
    prompt_tokens: u32,
    #[serde(default)]
    completion_tokens: u32,
}

/// The shape OpenAI documents, and what `llama-server` sends mid-stream when a
/// request goes wrong after the headers are already out.
#[derive(Deserialize)]
struct ApiError {
    #[serde(default)]
    message: Option<String>,
}

/// One thing an SSE `data:` payload carries: text, the stop reason, or the
/// usage that usually arrives *after* it on its own event.
#[derive(Debug, PartialEq, Eq)]
enum Parsed {
    Text(String),
    /// Reasoning, and the answer's first text where one event carried both.
    Reasoning(String, Option<String>),
    /// Pieces of calls: `(index, name, arguments fragment)`.
    Calls(Vec<(usize, Option<String>, Option<String>)>),
    Stop(StopReason),
    Usage(Usage),
}

/// Everything one payload carries, in the order it was said: **a server may put
/// all three on one event**, and the last words of a reply then come with its
/// `finish_reason`. Empty for a keep-alive, an empty delta, or the role-only
/// first event. See
/// `RECORD/2026-12-22.the-last-words-came-with-the-stop.completed.md`.
fn parse_event(payload: &[u8]) -> Result<Vec<Parsed>, BackendError> {
    let event: Event =
        serde_json::from_slice(payload).map_err(|e| BackendError::Malformed(e.to_string()))?;

    if let Some(error) = event.error {
        return Err(BackendError::Rejected(
            error.message.unwrap_or_else(|| "no message".into()),
        ));
    }

    let mut out = Vec::new();
    if let Some(choice) = event.choices.first() {
        fn said(text: &Option<String>) -> Option<&str> {
            text.as_deref().filter(|t| !t.is_empty())
        }
        let text = said(&choice.delta.content);
        let thinking =
            said(&choice.delta.reasoning_content).or_else(|| said(&choice.delta.reasoning));
        match (thinking, text) {
            (Some(thinking), text) => out.push(Parsed::Reasoning(
                thinking.to_string(),
                text.map(str::to_string),
            )),
            (None, Some(text)) => out.push(Parsed::Text(text.to_string())),
            (None, None) => {}
        }
        if !choice.delta.tool_calls.is_empty() {
            out.push(Parsed::Calls(
                choice
                    .delta
                    .tool_calls
                    .iter()
                    .map(|call| {
                        let function = call.function.as_ref();
                        (
                            call.index,
                            function.and_then(|f| f.name.clone()),
                            function.and_then(|f| f.arguments.clone()),
                        )
                    })
                    .collect(),
            ));
        }
        if let Some(reason) = &choice.finish_reason {
            out.push(Parsed::Stop(match reason.as_str() {
                "stop" => StopReason::Stop,
                // A reply that ends in a call the server parsed ended the way
                // a reply with a fenced call does: normally. The call itself
                // is what the loop reads next.
                "tool_calls" => StopReason::Stop,
                "length" => StopReason::Length,
                // `content_filter`, or something this server invented. Reported as itself rather than guessed at.
                _ => StopReason::Other,
            }));
        }
    }
    if let Some(usage) = event.usage {
        out.push(Parsed::Usage(Usage {
            prompt_tokens: usage.prompt_tokens,
            completion_tokens: usage.completion_tokens,
        }));
    }
    Ok(out)
}

/// The `data:` payload of one SSE line, or `None` for a line that is not one —
/// a blank separator, or a `:` comment some servers send as a heartbeat. The
/// Anthropic backend reads its stream with this too: the same SSE, with an
/// `event:` line before each `data:` that says what the payload already does.
pub(super) fn payload_of(line: &[u8]) -> Option<&[u8]> {
    let text = line.strip_prefix(b"data:")?;
    let payload = match text.first() {
        Some(b' ') => &text[1..],
        _ => text,
    };
    (!payload.is_empty()).then_some(payload)
}

/// `GET /models` — every OpenAI-compatible server answers this one, including
/// `llama-server`, vLLM and LM Studio, each with the single model it loaded.
#[derive(Deserialize)]
struct Models {
    #[serde(default)]
    data: Vec<Model>,
}

#[derive(Deserialize)]
struct Model {
    id: String,
}

impl Backend for OpenAi {
    fn name(&self) -> &str {
        &self.name
    }

    fn models(&self) -> BackendFuture<'_, Vec<String>> {
        let url = format!("{}/models", self.base_url);
        let http = self.http.clone();
        let api_key = self.api_key.clone();
        Box::pin(async move {
            let mut request = http.get(&url).timeout(super::LIST_TIMEOUT);
            if let Some(key) = api_key {
                request = request.bearer_auth(key);
            }
            let response = request
                .send()
                .await
                .map_err(|error| BackendError::transport(&error))?;
            if !response.status().is_success() {
                return Err(BackendError::Rejected(format!(
                    "{} from {url}",
                    response.status()
                )));
            }
            let models: Models = response
                .json()
                .await
                .map_err(|error| BackendError::Malformed(error.to_string()))?;
            Ok(models.data.into_iter().map(|model| model.id).collect())
        })
    }

    /// `llama-server`'s `GET /props` (`n_ctx`, the window it was started with),
    /// then the models listing's `max_model_len` (vLLM). A server that answers
    /// neither says nothing, which is `None`. `/props` lives beside `/v1`, not
    /// under it.
    fn window(&self) -> BackendFuture<'_, Option<u32>> {
        let root = self.base_url.trim_end_matches("/v1").to_string();
        let models = format!("{}/models", self.base_url);
        let http = self.http.clone();
        let api_key = self.api_key.clone();
        Box::pin(async move {
            let get = |url: String| {
                let mut request = http.get(url).timeout(super::LIST_TIMEOUT);
                if let Some(key) = &api_key {
                    request = request.bearer_auth(key);
                }
                request
            };
            let json = |response: reqwest::Response| async move {
                match response.status().is_success() {
                    true => response.json::<serde_json::Value>().await.ok(),
                    false => None,
                }
            };
            let n = |value: Option<&serde_json::Value>| {
                value
                    .and_then(serde_json::Value::as_u64)
                    .filter(|n| *n > 0)
                    .and_then(|n| u32::try_from(n).ok())
            };
            if let Ok(response) = get(format!("{root}/props")).send().await
                && let Some(props) = json(response).await
                && let Some(window) = n(props
                    .pointer("/default_generation_settings/n_ctx")
                    .or_else(|| props.get("n_ctx")))
            {
                return Ok(Some(window));
            }
            if let Ok(response) = get(models).send().await
                && let Some(listing) = json(response).await
                && let Some(window) = n(listing.pointer("/data/0/max_model_len"))
            {
                return Ok(Some(window));
            }
            Ok(None)
        })
    }

    /// `llama-server`'s `GET /props` once — it serves one model, so what it
    /// says is said of every model it lists: `n_ctx`, the window it was
    /// started with, and `chat_template_caps.supports_tools`. Failing that,
    /// the listing's `max_model_len` per model (vLLM), which says nothing of
    /// tools: vLLM takes them or not by flags it was started with. A hosted
    /// API answers neither, and is left saying nothing.
    fn facts<'a>(
        &'a self,
        models: &'a [String],
    ) -> BackendFuture<'a, std::collections::BTreeMap<String, super::ModelFacts>> {
        let root = self.base_url.trim_end_matches("/v1").to_string();
        let listing = format!("{}/models", self.base_url);
        let http = self.http.clone();
        let api_key = self.api_key.clone();
        Box::pin(async move {
            let get = |url: String| {
                let mut request = http.get(url).timeout(super::LIST_TIMEOUT);
                if let Some(key) = &api_key {
                    request = request.bearer_auth(key);
                }
                request
            };
            let json = |response: reqwest::Response| async move {
                match response.status().is_success() {
                    true => response.json::<serde_json::Value>().await.ok(),
                    false => None,
                }
            };
            let n = |value: Option<&serde_json::Value>| {
                value
                    .and_then(serde_json::Value::as_u64)
                    .filter(|n| *n > 0)
                    .and_then(|n| u32::try_from(n).ok())
            };
            if let Ok(response) = get(format!("{root}/props")).send().await
                && let Some(props) = json(response).await
            {
                let window = n(props
                    .pointer("/default_generation_settings/n_ctx")
                    .or_else(|| props.get("n_ctx")));
                let facts = super::ModelFacts {
                    window,
                    window_is: window.map(|_| super::WindowIs::Served),
                    tools: props
                        .pointer("/chat_template_caps/supports_tools")
                        .and_then(serde_json::Value::as_bool),
                    ..Default::default()
                };
                if facts != super::ModelFacts::default() {
                    return Ok(models.iter().map(|m| (m.clone(), facts.clone())).collect());
                }
            }
            let mut said = std::collections::BTreeMap::new();
            if let Ok(response) = get(listing).send().await
                && let Some(listed) = json(response).await
                && let Some(data) = listed.get("data").and_then(serde_json::Value::as_array)
            {
                for entry in data {
                    if let Some(id) = entry.get("id").and_then(serde_json::Value::as_str)
                        && let Some(window) = n(entry.get("max_model_len"))
                    {
                        said.insert(
                            id.to_string(),
                            super::ModelFacts {
                                window: Some(window),
                                window_is: Some(super::WindowIs::Served),
                                ..Default::default()
                            },
                        );
                    }
                }
            }
            Ok(said)
        })
    }

    /// `response_format` is what the OpenAI-shaped spec itself documents, and
    /// every server behind this backend that claims compatibility at all
    /// tends to agree on it. `grammar` is the opposite: measured, on this
    /// project's own `llama-server`, to be honoured — and measured, on
    /// Ollama's own `/v1`, to be silently ignored (same field, same
    /// endpoint, different server). "OpenAI-compatible" does not imply
    /// grammar support, so this says so every time one is sent, regardless
    /// of which server is actually behind `base_url`. See
    /// `RECORD/2026-09-14.the-bare-grammar-field.completed.md`.
    fn constrain_caveat(&self, constraint: &Constraint) -> Option<String> {
        match constraint {
            Constraint::Grammar(_) => Some(format!(
                "sending `grammar` to {}: `llama-server` itself honours this, undocumented; \
                 Ollama's own /v1 silently ignores it. Whether it did anything here is not \
                 knowable from this side of the request.",
                self.base_url
            )),
            Constraint::Schema(_) => None,
        }
    }

    fn stream(&self, request: CompletionRequest) -> ChunkStream<'_> {
        let url = format!("{}/chat/completions", self.base_url);
        let http = self.http.clone();
        let api_key = self.api_key.clone();
        let history = sendable(&request.messages, |text| {
            self.written.wrote(&request.model, text)
        });

        Box::pin(async_stream::try_stream! {
            let (response_format, grammar) = match &request.constraint {
                Some(Constraint::Schema(schema)) => (
                    Some(ResponseFormat {
                        kind: "json_schema",
                        json_schema: JsonSchema {
                            name: "tool_call",
                            schema,
                        },
                    }),
                    None,
                ),
                Some(Constraint::Grammar(grammar)) => (None, Some(grammar.as_str())),
                None => (None, None),
            };
            let native = !request.tools.is_empty();
            let messages = match native {
                true => serde_json::to_value(super::native::messages(
                    &history,
                    super::native::Arguments::String,
                )),
                false => serde_json::to_value(&history),
            }
            .map_err(|e| BackendError::Malformed(e.to_string()))?;
            let mut post = http.post(&url).json(&Body {
                model: &request.model,
                messages,
                tools: native.then(|| super::native::tools(&request.tools)),
                stream: true,
                stream_options: StreamOptions { include_usage: true },
                temperature: request.temperature,
                seed: request.seed,
                response_format,
                grammar,
            });
            if let Some(key) = &api_key {
                post = post.bearer_auth(key);
            }

            let response = post
                .send()
                .await
                .map_err(|e| BackendError::transport(&e))?;

            if !response.status().is_success() {
                let status = response.status();
                let body = response.text().await.unwrap_or_default();
                Err(BackendError::Rejected(format!("{status}: {body}")))?;
                return;
            }

            let mut body = response.bytes_stream();
            let mut buf: Vec<u8> = Vec::new();
            // Held rather than yielded on sight: the stop reason arrives on one
            // event and the usage on the next, and `Chunk::Done` carries both.
            // Yielding at the stop would report every run as "not reported".
            let mut stop: Option<StopReason> = None;
            let mut usage: Option<Usage> = None;
            let mut done = false;
            // Calls the server parsed, assembled across deltas and handed up
            // as text once the reply is over — see `super::native`.
            let mut calls = super::native::Calls::default();
            let mut texted = false;
            // `<think>` went up and its `</think>` has not.
            let mut thinking = false;
            // Everything that went up: the text the loop keeps, and so the
            // text this reply is remembered under.
            let mut said = String::new();

            while let Some(bytes) = body.next().await {
                let bytes = bytes.map_err(|e| BackendError::transport(&e))?;
                buf.extend_from_slice(&bytes);

                // A chunk boundary lands anywhere, so only whole lines are parsed.
                while let Some(nl) = buf.iter().position(|b| *b == b'\n') {
                    let line: Vec<u8> = buf.drain(..=nl).collect();
                    let line = match line.strip_suffix(b"\n") {
                        Some(line) => line,
                        None => &line,
                    };
                    let line = match line.strip_suffix(b"\r") {
                        Some(line) => line,
                        None => line,
                    };
                    let Some(payload) = payload_of(line) else { continue };
                    if payload == b"[DONE]" {
                        done = true;
                        continue;
                    }
                    for parsed in parse_event(payload)? {
                    match parsed {
                        Parsed::Text(text) => {
                            let mut up = String::new();
                            if std::mem::take(&mut thinking) {
                                up.push_str("</think>\n\n");
                            }
                            up.push_str(&text);
                            texted = true;
                            said.push_str(&up);
                            yield Chunk::Text(up)
                        }
                        Parsed::Reasoning(reasoning, then) => {
                            let mut up = String::new();
                            if !thinking {
                                up.push_str("<think>");
                                thinking = true;
                            }
                            up.push_str(&reasoning);
                            if let Some(text) = then {
                                up.push_str("</think>\n\n");
                                up.push_str(&text);
                                thinking = false;
                            }
                            texted = true;
                            said.push_str(&up);
                            yield Chunk::Text(up)
                        }
                        Parsed::Calls(pieces) => {
                            for (index, name, arguments) in pieces {
                                calls.push(index, name.as_deref(), arguments.as_deref());
                            }
                        }
                        Parsed::Stop(reason) => stop = Some(reason),
                        Parsed::Usage(reported) => usage = Some(reported),
                    }
                    }
                }
            }

            // A stream that ended without `[DONE]` and without a stop reason was
            // cut off, and saying it stopped normally would be inventing the one
            // fact the caller reads to decide whether the answer is complete.
            let stop = match (stop, done) {
                (Some(stop), _) => stop,
                (None, true) => StopReason::Stop,
                (None, false) => {
                    Err(BackendError::Transport(
                        "the stream ended without a finish_reason and without [DONE]".into(),
                    ))?;
                    return;
                }
            };
            // Reasoning and nothing after it: a reply cut off while it
            // thought, or one whose answer is a call the server parsed.
            if thinking {
                said.push_str("</think>");
                yield Chunk::Text("</think>".to_string());
            }
            for call in calls.finish() {
                let fence = super::native::fence(&call, texted);
                said.push_str(&fence);
                yield Chunk::Text(fence);
                texted = true;
            }
            if !thinking_spans(&said).is_empty() {
                self.written.keep(&request.model, &said);
            }
            yield Chunk::Done { stop, usage };
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::Message;

    #[test]
    fn a_text_delta_is_text_and_an_empty_one_is_nothing() {
        let event = br#"{"choices":[{"delta":{"content":"Hola"}}]}"#;
        assert_eq!(parse_event(event).unwrap(), [Parsed::Text("Hola".into())]);

        // The first event of every stream: a role and no content.
        let role = br#"{"choices":[{"delta":{"role":"assistant"}}]}"#;
        assert_eq!(parse_event(role).unwrap(), []);
    }

    /// Reasoning in a field of its own, by either name; the empty ones of a
    /// role event are nothing; one event with both keeps both, in order.
    #[test]
    fn reasoning_in_its_own_field_is_reasoning_by_either_name() {
        let deepseek = br#"{"choices":[{"delta":{"content":null,"reasoning_content":"hm"}}]}"#;
        assert_eq!(
            parse_event(deepseek).unwrap(),
            [Parsed::Reasoning("hm".into(), None)]
        );
        let openrouter = br#"{"choices":[{"delta":{"reasoning":"hm"}}]}"#;
        assert_eq!(
            parse_event(openrouter).unwrap(),
            [Parsed::Reasoning("hm".into(), None)]
        );
        let role =
            br#"{"choices":[{"delta":{"role":"assistant","content":"","reasoning_content":""}}]}"#;
        assert_eq!(parse_event(role).unwrap(), []);
        let both = br#"{"choices":[{"delta":{"content":"Hola","reasoning_content":"ok"}}]}"#;
        assert_eq!(
            parse_event(both).unwrap(),
            [Parsed::Reasoning("ok".into(), Some("Hola".into()))]
        );
    }

    /// What goes up: an answer with thinking this destination did not write
    /// without it, its own as it came, one with no thinking untouched — and
    /// one that was all thinking dropped, the two prompts around it one.
    #[test]
    fn only_the_thinking_this_destination_wrote_goes_back() {
        let ours = "<think>mine</think>\n\nYes.";
        let history = [
            Message::system("sys"),
            Message::user("a"),
            Message::assistant("<think>theirs</think>\n\nNo."),
            Message::user("b"),
            Message::assistant(ours),
            Message::user("c"),
            Message::assistant("plain"),
            Message::user("d"),
            Message::assistant("<think>cut off"),
            Message::user("e"),
        ];
        let sent = sendable(&history, |text| text == ours);
        let shown: Vec<(Role, &str)> = sent.iter().map(|m| (m.role, m.content.as_str())).collect();
        assert_eq!(
            shown,
            [
                (Role::System, "sys"),
                (Role::User, "a"),
                (Role::Assistant, "No."),
                (Role::User, "b"),
                (Role::Assistant, ours),
                (Role::User, "c"),
                (Role::Assistant, "plain"),
                (Role::User, "d\n\ne"),
            ]
        );
        // A template's own `<think>`, opened before the reply: the close alone.
        let opened = [Message::assistant("weighing it</think>\n\nDone.")];
        assert_eq!(sendable(&opened, |_| false)[0].content, "Done.");
    }

    #[test]
    fn the_finish_reason_becomes_a_stop_reason_and_the_unknown_ones_say_so() {
        let stop = br#"{"choices":[{"delta":{},"finish_reason":"stop"}]}"#;
        assert_eq!(parse_event(stop).unwrap(), [Parsed::Stop(StopReason::Stop)]);

        let length = br#"{"choices":[{"delta":{},"finish_reason":"length"}]}"#;
        assert_eq!(
            parse_event(length).unwrap(),
            [Parsed::Stop(StopReason::Length)]
        );

        // A `tool_calls` finish was `Other` while nothing read the call: then
        // it was a reply whose point had been lost, and `Stop` would have hidden
        // that. Since the native transport the call comes up as text — see
        // `a_call_in_pieces_is_read` — so it ended the way a fenced call does.
        let tools = br#"{"choices":[{"delta":{},"finish_reason":"tool_calls"}]}"#;
        assert_eq!(
            parse_event(tools).unwrap(),
            [Parsed::Stop(StopReason::Stop)]
        );

        let filtered = br#"{"choices":[{"delta":{},"finish_reason":"content_filter"}]}"#;
        assert_eq!(
            parse_event(filtered).unwrap(),
            [Parsed::Stop(StopReason::Other)]
        );
    }

    /// The OpenAI API's shape for a call the server parsed: named on the first
    /// delta for its index, arguments in fragments after — and the last
    /// fragment may share its event with the finish.
    #[test]
    fn a_call_in_pieces_is_read() {
        let first = br#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c","type":"function","function":{"name":"read_file","arguments":""}}]}}]}"#;
        let last = br#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"path\":\"a\"}"}}]},"finish_reason":"tool_calls"}]}"#;
        assert_eq!(
            parse_event(first).unwrap(),
            [Parsed::Calls(vec![(
                0,
                Some("read_file".into()),
                Some(String::new())
            )])]
        );
        assert_eq!(
            parse_event(last).unwrap(),
            [
                Parsed::Calls(vec![(0, None, Some("{\"path\":\"a\"}".into()))]),
                Parsed::Stop(StopReason::Stop)
            ]
        );
    }

    /// As NVIDIA's hosted models send it: the last words of a reply on the
    /// event that ends it. They were dropped, and with them the fence that
    /// closed a call.
    #[test]
    fn the_last_words_may_share_their_event_with_the_stop_and_the_usage() {
        let event = br#"{"choices":[{"delta":{"content":"ct`."},"finish_reason":"length"}],"usage":{"prompt_tokens":26,"completion_tokens":7}}"#;
        assert_eq!(
            parse_event(event).unwrap(),
            [
                Parsed::Text("ct`.".into()),
                Parsed::Stop(StopReason::Length),
                Parsed::Usage(Usage {
                    prompt_tokens: 26,
                    completion_tokens: 7,
                })
            ]
        );
    }

    #[test]
    fn the_usage_event_carries_no_choices_and_is_still_read() {
        let event = br#"{"choices":[],"usage":{"prompt_tokens":26,"completion_tokens":7}}"#;
        assert_eq!(
            parse_event(event).unwrap(),
            [Parsed::Usage(Usage {
                prompt_tokens: 26,
                completion_tokens: 7,
            })]
        );
    }

    #[test]
    fn an_error_object_mid_stream_is_a_rejection() {
        let event = br#"{"error":{"message":"model not found","type":"invalid_request_error"}}"#;
        assert!(matches!(
            parse_event(event),
            Err(BackendError::Rejected(message)) if message.contains("model not found")
        ));
    }

    #[test]
    fn only_data_lines_carry_a_payload() {
        assert_eq!(payload_of(b"data: {\"a\":1}"), Some(&b"{\"a\":1}"[..]));
        // Some servers omit the space; the spec allows it either way.
        assert_eq!(payload_of(b"data:{\"a\":1}"), Some(&b"{\"a\":1}"[..]));
        // A heartbeat comment and a blank separator are not events.
        assert_eq!(payload_of(b": ping"), None);
        assert_eq!(payload_of(b""), None);
        assert_eq!(payload_of(b"event: message"), None);
        assert_eq!(payload_of(b"data:"), None);
    }

    /// The window is not on the request, and that is the decision rather than
    /// an omission: this API has no field for it.
    #[test]
    fn the_body_carries_sampling_and_asks_for_usage_and_sends_no_window() {
        let messages = [Message::user("hola")];
        let body = serde_json::to_value(Body {
            model: "qwen2.5-coder-7b",
            messages: serde_json::to_value(messages).unwrap(),
            tools: None,
            stream: true,
            stream_options: StreamOptions {
                include_usage: true,
            },
            temperature: Some(0.0),
            seed: Some(42),
            response_format: None,
            grammar: None,
        })
        .unwrap();

        assert_eq!(body["stream_options"]["include_usage"], true);
        assert_eq!(body["temperature"], 0.0);
        assert_eq!(body["seed"], 42);
        assert!(body.get("max_tokens").is_none(), "{body}");
        assert!(body.get("num_ctx").is_none(), "{body}");
        assert!(body.get("context_limit").is_none(), "{body}");
    }

    #[test]
    fn unpinned_sampling_is_left_to_the_server() {
        let messages = [Message::user("hola")];
        let body = serde_json::to_value(Body {
            model: "qwen2.5-coder-7b",
            messages: serde_json::to_value(messages).unwrap(),
            tools: None,
            stream: true,
            stream_options: StreamOptions {
                include_usage: true,
            },
            temperature: None,
            seed: None,
            response_format: None,
            grammar: None,
        })
        .unwrap();
        assert!(body.get("temperature").is_none(), "{body}");
        assert!(body.get("seed").is_none(), "{body}");
    }

    /// Two runs against different endpoints must not both be called "openai" in
    /// a record header whose whole job is that runs are comparable.
    #[test]
    fn the_name_says_which_endpoint() {
        assert_eq!(
            OpenAi::new("http://127.0.0.1:8080/v1").name(),
            "openai@127.0.0.1:8080"
        );
        assert_eq!(
            OpenAi::new("https://api.example.com/v1").name(),
            "openai@api.example.com"
        );
    }

    #[test]
    fn the_caveat_names_the_window_it_cannot_send() {
        let caveat = OpenAi::window_caveat(Some(8192)).expect("a budgeted run says something");
        assert!(caveat.contains("8192"), "{caveat}");
        assert!(caveat.contains("llama-server -c 8192"), "{caveat}");
        // Nothing to warn about when nothing was budgeted.
        assert_eq!(OpenAi::window_caveat(None), None);
        assert_eq!(OpenAi::window_caveat(Some(0)), None);
    }
}
