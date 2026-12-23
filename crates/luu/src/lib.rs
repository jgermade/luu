//! `luu` — the CLI.
//!
//! One name, one binary: `src/bin/luu.rs` is a thin wrapper over [`run`]. The
//! second name the design used to install alongside it is gone; see
//! `RECORD/2026-09-04.the-name-and-the-config-dir.completed.md`.

use std::time::Duration;

use agent_core::agent::{DEFAULT_MAX_STEPS, SchemaRetry, run_agent_turn};
use agent_core::api::{Counts, SessionView, Tokens};
use agent_core::approval::{Approval, Approvers, Signer};
use agent_core::backend::{
    Backend, CompletionRequest, Constraint, anthropic::Anthropic, mock::Mock, ollama::Ollama,
    openai::OpenAi,
};
use agent_core::context::{
    Budget, Context as AgentContext, Counter, Eviction, Fragment, Prune, Repeat, Results,
};
use agent_core::fragment;
use agent_core::protocol::{self, ClientMessage as ServerBoundMessage, ServerMessage};
use agent_core::repo_map::{Order, RepoMap};
use agent_core::sandbox::{Access, Enforcement, Sandbox, SandboxPolicy};
use agent_core::task::{ApprovedBy, ClosedBy, Plan, PlanSource};
use agent_core::tools::Tools;
use agent_core::trace::TraceMessage;
use agent_core::turn::{EndReason, TurnEvent};
use agent_core::worker::{Runtime, Worker, WorkerConfig, WorkerError, WorkerSpec, serve_stdio};

use crate::provider::BackendKind;
use crate::session::{
    Agency, DEFAULT_RESERVE, Event, PrefixTracker, Recorder, SYSTEM, counter_for, now_ms, rendered,
    text_from,
};
use anyhow::{Context, Result};

pub mod auth;
pub mod brands;
pub mod code;
pub mod config;
pub mod engines;
pub mod export;
pub mod grants;
pub mod highlight;
pub mod hosts;
pub mod icons;
pub mod link;
pub mod log;
pub mod mail;
pub mod models;
pub mod passkeys;
pub mod policies;
pub mod provider;
pub mod runtimes;
pub mod secret;
pub mod serve;
pub mod session;
pub mod store;
#[cfg(unix)]
pub mod terminal;
pub mod users;
pub mod workspace;
use clap::{Parser, Subcommand, ValueEnum};
use tokio::io::{AsyncWriteExt, stdout};
use tokio::sync::{mpsc, watch};

#[derive(Parser)]
#[command(
    name = "luu",
    version,
    about = "Local AI agent, built for small models"
)]
struct Cli {
    /// The working directory: the tree the agent reads and writes, and where
    /// `luu.toml` is looked for. Where `luu` was started, unless this names
    /// another. In this repository's development it comes from `.env`, which
    /// `make up` loads — the checkout is luu's own source, not the project
    /// being worked on.
    #[arg(long, global = true, value_name = "PATH", env = "LUU_WORKDIR")]
    workdir: Option<std::path::PathBuf>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Turn recordings into the static twin of the read API.
    ///
    /// The same JSON the live server serves, as files a static host can
    /// answer with — which is what makes the GitHub Pages deploy more than
    /// a screenshot.
    Export {
        /// Recorded `.jsonl` sessions. Each file's stem becomes its session id.
        #[arg(required = true)]
        records: Vec<std::path::PathBuf>,

        /// Where to write the tree (`sessions.json`, `sessions/<id>/…`).
        #[arg(long, short)]
        out: std::path::PathBuf,

        /// How the page reaches the recordings, relative to the site root.
        #[arg(long, default_value = "./fixtures")]
        record_base: String,
    },

    /// Add a recording up: what its window rules, its gate and its tools did
    /// over the whole session, rather than per render.
    ///
    /// The family `luu tools`, `luu map` and `luu select` are in — print what a
    /// thing resolves to, so it can be looked at rather than inferred. This is
    /// the one that replaces a `grep` for a trace line and a `wc -l`, which is
    /// how `RECORD/runs/2026-09-19.edit-reread-mock` got three of its four
    /// columns. See `RECORD/2026-09-19.one-counting-surface.completed.md`.
    Count {
        /// A recorded `.jsonl` session.
        record: std::path::PathBuf,

        /// The whole tally as JSON, for a script rather than a reader.
        #[arg(long)]
        json: bool,
    },

    /// The executor half of the worker IPC: read tool calls on stdin, run them,
    /// write outcomes on stdout.
    ///
    /// This is what runs *inside* the container — the container's only process,
    /// so its lifetime is the session's and `--rm` plus a closed stdin is the
    /// whole of the cleanup. It takes no sandbox flags on purpose: the sandbox
    /// arrives with every call, as the policy it is built from, because the
    /// paths a host resolved are not the paths an image has. See
    /// `RECORD/2026-09-02.the-worker-and-the-seam.completed.md`.
    Worker {
        /// A command the policy allows, so the handshake can report whether
        /// this side's `PATH` actually has it. Repeatable.
        ///
        /// It is the third failure mode — granted by the policy, absent from
        /// the image — answered by the only process that can see the image.
        #[arg(long = "command", value_name = "NAME")]
        commands: Vec<String>,
    },

    /// Print the resolved sandbox and the exact tool definitions that go into
    /// the prompt.
    ///
    /// The definitions are the second half of the cached prefix, so being able
    /// to look at the bytes is the difference between a cache miss you can see
    /// and one you cannot.
    Tools {
        #[command(flatten)]
        sandbox: SandboxArgs,
    },

    /// Approval keys: make one, or sign an approval with it.
    ///
    /// A verification path with no way to produce a signature is a feature
    /// nobody can run, and the signing half belongs where a remote operator's
    /// `luu` can call it rather than inside one surface's UI. See
    /// `RECORD/2026-09-04.signed-approvals.completed.md`.
    Key {
        #[command(subcommand)]
        action: KeyAction,
    },

    /// Make a bearer token for `serve`, in a file only its owner can read.
    ///
    /// What `--auth-token-file` and `[server] token-file` name. Made here
    /// rather than with `openssl rand` and a `chmod`, because the mode is what
    /// `serve` checks and a token written first and narrowed second was
    /// readable in between. A container makes its own on first start with
    /// `--if-missing`. See `RECORD/2026-10-07.a-public-luu.completed.md`.
    Token {
        /// Where to write it. Never overwritten: a token in use is replaced by
        /// deleting it, which is a decision and not a side effect.
        path: std::path::PathBuf,

        /// Succeed quietly when the file is already there.
        #[arg(long)]
        if_missing: bool,
    },

    /// Put this luu online, and give it an owner proved by email.
    ///
    /// With no step, both, asked on a terminal: the server (`[server]`, with
    /// `exposure = "public"`, the origin and the bind), then mail and the
    /// first owner together — the owner's code goes out under the mail
    /// settings as typed, and they are saved only when it comes back. `luu
    /// serve` reads `[server]` when it starts, so restart it after that step.
    /// See `RECORD/2026-11-03.an-owner-proved-by-email.WIP.md`.
    Config {
        #[command(subcommand)]
        step: Option<ConfigStep>,

        /// The user database. Defaults to `auth.db` in the state directory.
        #[arg(long, global = true, value_name = "PATH", env = "LUU_AUTH_DB")]
        auth_db: Option<std::path::PathBuf>,
    },

    /// Talk to a model about the folder you are in, in this terminal.
    ///
    /// The same agent as the page: what a session may not do is asked here. It
    /// uses the `luu serve` running on this machine when that one's folder
    /// holds this one, and starts one of its own, which ends with it,
    /// otherwise. See `RECORD/2026-12-22.luu-code.WIP.md`.
    Code {
        /// The `luu serve` to use, and no other: `http://127.0.0.1:7878`.
        #[arg(long, value_name = "URL")]
        url: Option<String>,

        /// The file with that server's bearer token, where it asks for one.
        /// Only read with `--url`: a token goes to a server somebody named.
        #[arg(long, value_name = "PATH", env = "LUU_AUTH_TOKEN_FILE")]
        auth_token_file: Option<std::path::PathBuf>,

        /// The folder to work in on that server, under the one it was started
        /// in. The current folder when it is not given.
        #[arg(long, value_name = "PATH", requires = "url")]
        folder: Option<String>,

        /// A destination named in `config.toml`, as `[provider.<name>]`. The
        /// default one when it is not given.
        #[arg(long, short, value_name = "NAME")]
        provider: Option<String>,

        /// The model, over the provider's own.
        #[arg(long, short)]
        model: Option<String>,
    },

    /// Who may log in to a public `serve`: `auth.db` in the state directory.
    ///
    /// The way in that needs no request — the person at this machine, which
    /// is what loopback is on a laptop. `luu user code` prints a code to log
    /// in with until a server can send it by email. See
    /// `RECORD/2026-11-03.a-user-a-code-and-a-folder.completed.md`.
    /// This luu linked to another, over SSH by key: the online page as a way
    /// into the luu at home. See
    /// `RECORD/2026-11-03.one-luu-to-another-over-ssh.completed.md`.
    Link {
        #[command(subcommand)]
        action: LinkAction,
    },

    User {
        #[command(subcommand)]
        action: UserAction,

        /// The user database. Defaults to `auth.db` in the state directory.
        #[arg(long, global = true, value_name = "PATH", env = "LUU_AUTH_DB")]
        auth_db: Option<std::path::PathBuf>,

        /// The session store `remove` counts a user's sessions in, to say
        /// what goes. Defaults to `sessions.db` in the state directory.
        #[arg(long, global = true, value_name = "PATH")]
        store: Option<std::path::PathBuf>,
    },

    /// Print the repository map that a budget resolves to, and what it cost.
    ///
    /// The map is the last block of the cached prefix, so being able to look at
    /// the bytes is the same difference `luu tools` exists for — and it is the
    /// only place the walk's two rules (no dot-directories, no `target`) are
    /// visible rather than inferred from a number that looks wrong.
    /// What one prompt points at: the fragments a turn would be given, and why.
    ///
    /// The map's counterpart, and the opposite kind of block — the map is the
    /// same for every turn and is cached; a selection is this turn's alone. See
    /// `RECORD/2026-09-05.choosing-fragments.completed.md`.
    Select {
        /// The prompt to select against.
        query: String,

        #[command(flatten)]
        sandbox: SandboxArgs,

        /// Tokens to spend on fragments.
        #[arg(long, default_value_t = 1024)]
        select_tokens: u32,

        /// Score a file by what its own module doc says, as well as by what it
        /// defines. On: measured at 32 of 38 targets held against 19 without
        /// it, on a tree that writes its `//!` blocks.
        #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
        select_docs: bool,

        /// Also score a file for being one hop from a file that matched. Off,
        /// and the reason is a measurement: the hop moves the right file out of
        /// first place 5 times in 38 and holds no more targets.
        #[arg(long)]
        select_graph: bool,

        /// The model's `tokenizer.json`. Without it the count is `chars/4`.
        #[arg(long)]
        tokenizer: Option<std::path::PathBuf>,

        /// Print every file that scored and why, not only the ones that fitted.
        #[arg(long)]
        explain: bool,
    },

    Map {
        #[command(flatten)]
        sandbox: SandboxArgs,

        /// Tokens to spend on the outline.
        #[arg(long, default_value_t = 1024)]
        map_tokens: u32,

        /// Order the map by what the rest of the tree depends on, instead of
        /// by path. Off, and the reason is a measurement rather than caution:
        /// at 1024 tokens the alphabet holds five files and the ranking holds
        /// two, because rank order puts the big central files first and the
        /// fill rule stops at the first that does not fit. `luu map --explain`
        /// prints the ranking either way. See
        /// `RECORD/2026-09-02.ranking-the-map.completed.md`.
        #[arg(long)]
        map_rank: bool,

        /// Order the map by direct weighted in-degree (breadth of inbound references).
        #[arg(long)]
        map_in_degree: bool,

        /// Pack the token budget non-greedily (skip oversized files to fit smaller ones).
        #[arg(long)]
        map_non_greedy: bool,

        /// The model's `tokenizer.json`. Without it the count is `chars/4` and
        /// says so, which is a different number from what a run would spend.
        #[arg(long)]
        tokenizer: Option<std::path::PathBuf>,

        /// Print the ranking that chose the order: every outlined file, its
        /// score, and the files that reference it.
        ///
        /// The order stopped being the alphabet's, so it stopped being legible
        /// from `ls` — and a selection nobody can interrogate is the thing
        /// embeddings were rejected for. It prints *after* the block and never
        /// inside it: a map that explained itself to the model would spend the
        /// budget on its own footnotes.
        #[arg(long)]
        explain: bool,
    },

    /// Serve the debug UI and the agent protocol over HTTP.
    Serve {
        #[command(flatten)]
        sandbox_args: SandboxArgs,

        /// Where to listen. Overrides `[server] bind`; `127.0.0.1:7878`
        /// when neither says.
        #[arg(long, env = "LUU_BIND")]
        bind: Option<std::net::SocketAddr>,

        /// A file holding the bearer token every `/ws` and `/api/*` request
        /// must carry. Required to bind anything but a loopback address:
        /// `/ws` approves plans, and off loopback that is one request away
        /// from anyone who can reach the port. Overrides `[server] token-file`;
        /// `luu token <PATH>` makes one.
        #[arg(long, value_name = "PATH", env = "LUU_AUTH_TOKEN_FILE")]
        auth_token_file: Option<std::path::PathBuf>,

        /// Who may reach it: `loopback` (this machine, no token) or `private`
        /// (anyone with the token). Overrides `[server] exposure`; without
        /// either, the address decides. A bind or a token that contradicts it
        /// is refused.
        #[arg(long, value_enum, env = "LUU_EXPOSURE")]
        exposure: Option<crate::provider::Exposure>,

        /// What a browser types to reach this server, when a proxy stands in
        /// front of it: `https://luu.example.com`. Overrides `[server] origin`.
        #[arg(long, value_name = "URL", env = "LUU_ORIGIN")]
        origin: Option<String>,

        /// Who may log in, where `exposure = "public"`: the database `luu
        /// user` writes. Defaults to `auth.db` in the state directory.
        #[arg(long, value_name = "PATH", env = "LUU_AUTH_DB")]
        auth_db: Option<std::path::PathBuf>,

        /// Where sessions are cached between restarts, as SQLite. Defaults to
        /// `sessions.db` in the state directory the first run chose
        /// (`~/.luu` or `~/.config/luu`, or wherever `LUU_HOME` names);
        /// `--no-store` keeps the session in memory,
        /// which is what `serve` did before the store existed.
        ///
        /// Deliberately not beside `luu.toml`: the policy file describes *this
        /// project* and is meant to be committed with it, and a session store
        /// that travelled with a checkout would put one project's conversation
        /// into every clone of it. See
        /// `RECORD/2026-09-02.sessions-in-sqlite.completed.md`.
        #[arg(long, value_name = "PATH")]
        store: Option<std::path::PathBuf>,

        /// Keep the session in memory only.
        #[arg(long, conflicts_with = "store")]
        no_store: bool,

        /// Write no log. By default `serve` keeps one in the state directory,
        /// `logs/serve.YYYY-MM-DD.log`, seven days of it, filtered by
        /// `LUU_LOG` (`LUU_LOG=debug`). See `crate::log`.
        #[arg(long)]
        no_log: bool,

        /// Stop when stdin ends, and read no `[server]`: `luu code`'s own
        /// server, which has to go when the terminal does.
        #[arg(long, hide = true)]
        until_stdin_closes: bool,

        /// A destination named in the state directory's `config.toml`, as
        /// `[provider.<name>]`: the backend, the URL, the model and the key
        /// written down once instead of retyped per run. The flags below
        /// override it field by field. See
        /// `RECORD/2026-09-07.naming-a-provider.completed.md`.
        #[arg(long, short, value_name = "NAME")]
        provider: Option<String>,

        /// The profile's backend, or `mock` when nothing named one.
        #[arg(long, value_enum)]
        backend: Option<BackendKind>,

        /// The profile's model, or `qwen2.5-coder:7b`. **One field of a
        /// destination, not a destination**: `-m` over a profile that names a
        /// local server asks *that server* for the model, and the answer is its
        /// own 404 rather than a redirect.
        #[arg(long, short)]
        model: Option<String>,

        /// The profile's URL under `--backend ollama`, or
        /// `http://127.0.0.1:11434`.
        #[arg(long)]
        ollama_url: Option<String>,

        /// Where the OpenAI-compatible server is. `llama-server`, vLLM, LM
        /// Studio and the hosted endpoints all answer here — and none of them
        /// takes the window on a request, so start the server with the window
        /// this run budgets against. Defaults to the profile's URL, then to
        /// `http://127.0.0.1:8080/v1`.
        #[arg(long)]
        openai_url: Option<String>,

        /// Where the Anthropic-compatible server is — what its docs give as
        /// `ANTHROPIC_BASE_URL`, without `/v1`: Anthropic's API, MiniMax,
        /// DeepSeek, Moonshot, Z.ai, or a local server's `/v1/messages`.
        /// Defaults to the profile's URL, then to `http://127.0.0.1:8080`.
        #[arg(long)]
        anthropic_url: Option<String>,

        /// A file holding the key for `--backend openai` (a bearer token) or
        /// `--backend anthropic` (`x-api-key`). Omitted means no key header
        /// at all, which is what a local server wants. A file rather than a flag or an env var, for the
        /// reason `crate::secret` gives — and its mode is checked there, as the
        /// auth token's always was and this one never was.
        #[arg(long, value_name = "PATH")]
        api_key_file: Option<std::path::PathBuf>,

        /// How tool calls travel: `fenced` (definitions in the system text, a
        /// ```` ```tool ```` block back) or `native` (the server's `tools`
        /// field and its own tool prompt). Over the profile's `tool-calls`.
        #[arg(long, value_enum, value_name = "HOW")]
        tool_calls: Option<provider::ToolCalls>,

        #[arg(long, default_value_t = 25)]
        mock_delay_ms: u64,

        /// What the mock backend answers, one per model call, the last
        /// repeating. The gate needs two to be seen working without a model:
        /// the plan block the planning call returns, then the answer.
        #[arg(long = "mock-reply", value_name = "TEXT")]
        mock_replies: Vec<String>,

        /// Wrap back to the first `--mock-reply` instead of repeating the
        /// last one. What turns two replies — a call, then the reply that
        /// reads its result — into a tool called every turn, for as long as
        /// the script runs, instead of once at the start of the session.
        #[arg(long)]
        mock_cycle: bool,

        /// Write every protocol and trace message to a replayable JSON-lines file.
        #[arg(long)]
        record: Option<std::path::PathBuf>,

        /// The model's context window. 0 means unknown: no budget, no eviction.
        #[arg(long, default_value_t = 0)]
        context_limit: u32,

        /// The model's `tokenizer.json`. Without it, tokens are counted
        /// approximately and every number says so.
        #[arg(long)]
        tokenizer: Option<std::path::PathBuf>,

        /// Tokens held back for the answer before history is considered.
        #[arg(long, default_value_t = DEFAULT_RESERVE)]
        reserve: u32,

        /// How the history gives way when a turn no longer fits. `turn` drops
        /// the minimum and rewrites the history on every call once the window
        /// is full; `block` cuts down to --low-water and then holds still.
        #[arg(long, value_enum, default_value_t = EvictionKind::Turn)]
        evict: EvictionKind,

        /// The fraction of the history budget `--evict block` cuts down to.
        /// Ignored by `--evict turn`. A guess, and a flag so that it can stop
        /// being one.
        #[arg(long, default_value_t = 0.5)]
        low_water: f32,

        /// Render a span once, in the oldest turn of the window that carries
        /// it, instead of in every turn that selected it. **On by default**
        /// since 2026-09-19 — the flag is kept because a `[resend]` table that
        /// says `always` is still a thing a run may want to override.
        #[arg(long)]
        repeat_once: bool,

        /// Send a span again in every turn that selected it: the rule above,
        /// off. The arm every recording made before 2026-09-19 was made under,
        /// and the only way to ask for it from a command line now that it is
        /// no longer what you get by saying nothing.
        #[arg(long, conflicts_with = "repeat_once")]
        no_repeat_once: bool,

        /// Under pressure, let the oldest turns of the window give up their
        /// spans and keep their exchange: the code becomes the line that cites
        /// it, and a turn is evicted whole only when pruning the window is not
        /// enough. Off, and it stayed off when rule A's default flipped: what
        /// it buys is measured in tokens and what it costs is not measured at
        /// all, which is item 5 of `ROADMAP/2026-09-17`.
        #[arg(long)]
        prune_behind: bool,

        /// Let a turn behind the prune line give up its tool *output* too: the
        /// call stays as the model wrote it and the result becomes the line
        /// that cites it. Off, and inert without --prune-behind — nothing is
        /// behind a line that never moves.
        #[arg(long)]
        prune_results: bool,

        /// Fold the open job's oldest turns into one summary of their evidence
        /// before evicting any: the fourth rung, between pruning and eviction.
        /// Off by default until measured. See
        /// `RECORD/2026-11-09.fold-behind.completed.md`.
        #[arg(long)]
        fold_behind: bool,

        /// Pin the sampler's temperature. Unset leaves it to the server's own
        /// default, which is not fixed across calls.
        #[arg(long)]
        temperature: Option<f32>,

        /// Pin the sampler's seed. Unset leaves it to the server's own choice.
        #[arg(long)]
        seed: Option<u32>,

        /// Tokens of repository outline to put in the prefix — definitions
        /// with their signatures, bodies elided, from tree-sitter. 0 is off,
        /// which is the default: a map that arrived switched on would change
        /// every number in every recording made so far. `luu map` prints what
        /// a budget resolves to.
        #[arg(long, default_value_t = 0)]
        map_tokens: u32,

        /// Order the map by what the rest of the tree depends on, instead of
        /// by path. Off, and the reason is a measurement rather than caution:
        /// at 1024 tokens the alphabet holds five files and the ranking holds
        /// two, because rank order puts the big central files first and the
        /// fill rule stops at the first that does not fit. `luu map --explain`
        /// prints the ranking either way. See
        /// `RECORD/2026-09-02.ranking-the-map.completed.md`.
        #[arg(long)]
        map_rank: bool,

        /// Order the map by direct weighted in-degree.
        #[arg(long)]
        map_in_degree: bool,

        /// Pack the token budget non-greedily.
        #[arg(long)]
        map_non_greedy: bool,

        /// Tokens of *selected fragments* to fuse into each prompt — the
        /// definitions this turn's own text points at, chosen by
        /// `agent_core::select` and read through the **live job's** sandbox, so
        /// an approved plan narrows what may be chosen exactly as it narrows
        /// what may be opened. 0 is off, which is the default and for the same
        /// reason the map's is. Unlike the map it is not part of the cached
        /// prefix. See `RECORD/2026-09-06.selection-at-the-gate.completed.md`.
        #[arg(long, default_value_t = 0)]
        select_tokens: u32,

        /// Score a file by its own module doc as well as by what it defines.
        #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
        select_docs: bool,

        /// Also score a file for being one hop from a file that matched. Off:
        /// measured worse than without it. See
        /// `RECORD/2026-09-05.choosing-fragments.completed.md`.
        #[arg(long)]
        select_graph: bool,

        /// `schema` (`response_format`) or `grammar` (GBNF), for every turn of
        /// the session. Off, so a run made without it stays comparable to
        /// every recording on disk — same flag `chat` carries, see its own doc
        /// for what the two arms cost. See
        /// `RECORD/2026-09-06.a-grammar-for-tool-calls.completed.md`.
        #[arg(long, value_enum)]
        constrain: Option<ConstrainKind>,
    },

    /// Run a turn — or a scripted sequence of them — streaming to stdout.
    Chat {
        /// The prompt. Reads stdin when omitted, and ignored with --script.
        prompt: Option<String>,

        #[command(flatten)]
        sandbox_args: SandboxArgs,

        /// A file of prompts, one per line, run in order against one shared
        /// history. `#` comments and blank lines are skipped. This is how a
        /// multi-turn baseline gets recorded the same way twice.
        #[arg(long)]
        script: Option<std::path::PathBuf>,

        /// Fuse a file into the next prompt, as `PATH` or `PATH:START-END`.
        /// Repeatable, read through the sandbox, and attached to **one** turn —
        /// which turns a file belongs in is what relevance selection exists to
        /// decide later. In a script, `## fragment: <path>` does the same thing
        /// at the point it appears.
        #[arg(long = "fragment", value_name = "PATH[:START-END]")]
        fragments: Vec<String>,

        /// A destination named in the state directory's `config.toml`, as
        /// `[provider.<name>]`: the backend, the URL, the model and the key
        /// written down once instead of retyped per run. The flags below
        /// override it field by field. See
        /// `RECORD/2026-09-07.naming-a-provider.completed.md`.
        #[arg(long, short, value_name = "NAME")]
        provider: Option<String>,

        /// The profile's backend, or `mock` when nothing named one.
        #[arg(long, value_enum)]
        backend: Option<BackendKind>,

        /// The profile's model, or `qwen2.5-coder:7b`. **One field of a
        /// destination, not a destination**: `-m` over a profile that names a
        /// local server asks *that server* for the model, and the answer is its
        /// own 404 rather than a redirect.
        #[arg(long, short)]
        model: Option<String>,

        /// The profile's URL under `--backend ollama`, or
        /// `http://127.0.0.1:11434`.
        #[arg(long)]
        ollama_url: Option<String>,

        /// Where the OpenAI-compatible server is. `llama-server`, vLLM, LM
        /// Studio and the hosted endpoints all answer here — and none of them
        /// takes the window on a request, so start the server with the window
        /// this run budgets against. Defaults to the profile's URL, then to
        /// `http://127.0.0.1:8080/v1`.
        #[arg(long)]
        openai_url: Option<String>,

        /// Where the Anthropic-compatible server is — what its docs give as
        /// `ANTHROPIC_BASE_URL`, without `/v1`: Anthropic's API, MiniMax,
        /// DeepSeek, Moonshot, Z.ai, or a local server's `/v1/messages`.
        /// Defaults to the profile's URL, then to `http://127.0.0.1:8080`.
        #[arg(long)]
        anthropic_url: Option<String>,

        /// A file holding the key for `--backend openai` (a bearer token) or
        /// `--backend anthropic` (`x-api-key`). Omitted means no key header
        /// at all, which is what a local server wants. A file rather than a flag or an env var, for the
        /// reason `crate::secret` gives — and its mode is checked there, as the
        /// auth token's always was and this one never was.
        #[arg(long, value_name = "PATH")]
        api_key_file: Option<std::path::PathBuf>,

        /// How tool calls travel: `fenced` (definitions in the system text, a
        /// ```` ```tool ```` block back) or `native` (the server's `tools`
        /// field and its own tool prompt). Over the profile's `tool-calls`.
        #[arg(long, value_enum, value_name = "HOW")]
        tool_calls: Option<provider::ToolCalls>,

        /// Milliseconds between mock tokens, for exercising slow generation.
        #[arg(long, default_value_t = 25)]
        mock_delay_ms: u64,

        /// What the mock backend answers, one per model call. Repeatable, and
        /// the last one repeats — which is how the tool loop is exercised end
        /// to end without a model: a reply containing a ```tool block, then the
        /// reply that reads its result.
        #[arg(long = "mock-reply", value_name = "TEXT")]
        mock_replies: Vec<String>,

        /// Wrap back to the first `--mock-reply` instead of repeating the
        /// last one, so a script of any length gets a tool call on every
        /// turn instead of one at the start of the session.
        #[arg(long)]
        mock_cycle: bool,

        /// Stop the turn after this many milliseconds, to exercise cancelling.
        #[arg(long)]
        cancel_after_ms: Option<u64>,

        /// Write the turn to a replayable JSON-lines file. The same format
        /// `luu serve --record` writes, so the UI can load either.
        #[arg(long)]
        record: Option<std::path::PathBuf>,

        /// The model's context window. 0 means unknown: no budget, no eviction.
        #[arg(long, default_value_t = 0)]
        context_limit: u32,

        /// The model's `tokenizer.json`. Without it, tokens are counted
        /// approximately and every number says so.
        #[arg(long)]
        tokenizer: Option<std::path::PathBuf>,

        /// Tokens held back for the answer before history is considered.
        #[arg(long, default_value_t = DEFAULT_RESERVE)]
        reserve: u32,

        /// How the history gives way when a turn no longer fits. `turn` drops
        /// the minimum and rewrites the history on every call once the window
        /// is full; `block` cuts down to --low-water and then holds still.
        #[arg(long, value_enum, default_value_t = EvictionKind::Turn)]
        evict: EvictionKind,

        /// The fraction of the history budget `--evict block` cuts down to.
        /// Ignored by `--evict turn`. A guess, and a flag so that it can stop
        /// being one.
        #[arg(long, default_value_t = 0.5)]
        low_water: f32,

        /// Render a span once, in the oldest turn of the window that carries
        /// it, instead of in every turn that selected it. **On by default**
        /// since 2026-09-19 — the flag is kept because a `[resend]` table that
        /// says `always` is still a thing a run may want to override.
        #[arg(long)]
        repeat_once: bool,

        /// Send a span again in every turn that selected it: the rule above,
        /// off. The arm every recording made before 2026-09-19 was made under,
        /// and the only way to ask for it from a command line now that it is
        /// no longer what you get by saying nothing.
        #[arg(long, conflicts_with = "repeat_once")]
        no_repeat_once: bool,

        /// Under pressure, let the oldest turns of the window give up their
        /// spans and keep their exchange: the code becomes the line that cites
        /// it, and a turn is evicted whole only when pruning the window is not
        /// enough. Off, and it stayed off when rule A's default flipped: what
        /// it buys is measured in tokens and what it costs is not measured at
        /// all, which is item 5 of `ROADMAP/2026-09-17`.
        #[arg(long)]
        prune_behind: bool,

        /// Let a turn behind the prune line give up its tool *output* too: the
        /// call stays as the model wrote it and the result becomes the line
        /// that cites it. Off, and inert without --prune-behind — nothing is
        /// behind a line that never moves.
        #[arg(long)]
        prune_results: bool,

        /// Fold the open job's oldest turns into one summary of their evidence
        /// before evicting any: the fourth rung, between pruning and eviction.
        /// Off by default until measured. See
        /// `RECORD/2026-11-09.fold-behind.completed.md`.
        #[arg(long)]
        fold_behind: bool,

        /// Send this file's text in place of luu's own one-line system text;
        /// the tool definitions still follow it. For comparing one sentence
        /// with none: the text goes into the recording's header. The
        /// candidates are in `scripts/tasks/system/`.
        #[arg(long, value_name = "PATH")]
        system_file: Option<std::path::PathBuf>,

        /// Send this file's text as a tool's description, in place of its own:
        /// `read_file=PATH`. Repeatable, and for the same comparisons; the
        /// candidates are in `scripts/tasks/tools/`.
        #[arg(long = "describe-tool", value_name = "NAME=PATH")]
        describe_tools: Vec<String>,

        /// When a call repeats the one before it and gets the same result, add
        /// a line to that result saying so. Off until it is measured.
        #[arg(long)]
        remind_repeats: bool,

        /// Pin the sampler's temperature, so two runs meant to be compared
        /// differ only by what they're testing. Unset leaves it to the
        /// server's own default.
        #[arg(long)]
        temperature: Option<f32>,

        /// Pin the sampler's seed. Unset leaves it to the server's own choice.
        #[arg(long)]
        seed: Option<u32>,

        /// Tokens of repository outline to put in the prefix — definitions
        /// with their signatures, bodies elided, from tree-sitter. 0 is off,
        /// which is the default: a map that arrived switched on would change
        /// every number in every recording made so far. `luu map` prints what
        /// a budget resolves to.
        #[arg(long, default_value_t = 0)]
        map_tokens: u32,

        /// Order the map by what the rest of the tree depends on, instead of
        /// by path. Off, and the reason is a measurement rather than caution:
        /// at 1024 tokens the alphabet holds five files and the ranking holds
        /// two, because rank order puts the big central files first and the
        /// fill rule stops at the first that does not fit. `luu map --explain`
        /// prints the ranking either way. See
        /// `RECORD/2026-09-02.ranking-the-map.completed.md`.
        #[arg(long)]
        map_rank: bool,

        /// Order the map by direct weighted in-degree.
        #[arg(long)]
        map_in_degree: bool,

        /// Pack the token budget non-greedily.
        #[arg(long)]
        map_non_greedy: bool,

        /// Tokens of *selected fragments* to fuse into each prompt — the
        /// definitions this turn's own text points at, chosen by
        /// `agent_core::select`. 0 is off, which is the default and for the
        /// same reason the map's is: it changes every number in every recording
        /// made before it. Unlike the map it is **not** part of the cached
        /// prefix, so a run with it on is not comparable on prefix reuse to one
        /// without. `luu select` prints what a budget resolves to.
        #[arg(long, default_value_t = 0)]
        select_tokens: u32,

        /// Score a file by its own module doc as well as by what it defines.
        #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
        select_docs: bool,

        /// Also score a file for being one hop from a file that matched. Off:
        /// measured worse than without it. See
        /// `RECORD/2026-09-05.choosing-fragments.completed.md`.
        #[arg(long)]
        select_graph: bool,

        /// `schema` (`response_format`) or `grammar` (GBNF). Off, so a run
        /// made without it stays comparable to every recording on disk. The
        /// two arms constrain differently, not just differently-spelled:
        /// `grammar` constrains every reply from the first attempt — prose
        /// stays reachable through the alternation. `schema` has no "just
        /// answer" branch, so it is never sent on a first attempt; it is
        /// spent once, as `SchemaRetry`, only after an unconstrained first
        /// reply drifted (`CallVerdict::Drifted` — fenced under a tool's own
        /// name, not a decision not to call). A backend that cannot render
        /// the one asked for says so once and sends its own request
        /// unconstrained regardless — see `Backend::constrain_caveat`.
        #[arg(long, value_enum)]
        constrain: Option<ConstrainKind>,
    },
}

/// The flag, as the map's own type.
fn order_of(rank: bool, in_degree: bool) -> Order {
    if in_degree {
        Order::InDegree
    } else if rank {
        Order::Ranked
    } else {
        Order::Path
    }
}

/// The selector's weights, from the two flags that switch a signal on or off.
///
/// Two flags and not five: the individual weights are numbers measured against
/// the corpus and are not the command line's business, while *which signals are
/// in play at all* is exactly what a person comparing two runs needs to say.
fn weights_of(docs: bool, graph: bool) -> agent_core::select::Weights {
    let weights = agent_core::select::Weights::default();
    let weights = match docs {
        true => weights,
        false => weights.without_docs(),
    };
    match graph {
        true => weights.with_graph(),
        false => weights,
    }
}

fn fill_of(non_greedy: bool) -> agent_core::repo_map::Fill {
    if non_greedy {
        agent_core::repo_map::Fill::NonGreedy
    } else {
        agent_core::repo_map::Fill::Greedy
    }
}

#[derive(Subcommand)]
enum ConfigStep {
    /// `[server]`: `exposure = "public"`, the origin, the bind. What
    /// `setup.sh` runs.
    Server {
        /// What a browser types to reach it: `https://luu.example.com`.
        #[arg(long, value_name = "URL")]
        origin: Option<String>,
        /// Where `luu serve` listens. Default: `127.0.0.1:7878` on a machine,
        /// with a proxy in front; `0.0.0.0:7878` inside a container.
        #[arg(long, value_name = "ADDR")]
        bind: Option<std::net::SocketAddr>,
        /// Where other luus link to this one, over SSH by key. Default:
        /// `0.0.0.0:2222`, as intergate's; `none` for no links.
        #[arg(long, value_name = "ADDR")]
        ssh: Option<String>,
        /// What a linking luu dials, when it is not the origin's host and
        /// `--ssh`'s port: a NodePort, another port in front. `none` clears it.
        #[arg(long, value_name = "HOST:PORT")]
        ssh_public: Option<String>,
    },
    /// Mail and the first owner: a code to their email under the mail
    /// settings, typed back here. Nothing is saved until it is.
    Owner {
        /// The owner's email.
        #[arg(long, value_name = "EMAIL")]
        email: Option<String>,
        #[command(flatten)]
        smtp: SmtpArgs,
    },
    /// Other mail settings, proved by a code to an owner, typed back here.
    Mail {
        /// Where the code goes: an owner's email. Default: the only owner.
        #[arg(long, value_name = "EMAIL")]
        to: Option<String>,
        #[command(flatten)]
        smtp: SmtpArgs,
    },
    /// A one-time link to do the owner step in the page: an hour, once. On a
    /// terminal, a QR code of it too, for a phone.
    SetupUrl {
        /// The QR code even where stdout is not a terminal: `docker exec`
        /// without `-t`, or a script that shows what it ran.
        #[arg(long)]
        qr: bool,
    },
}

/// Mail settings, as flags. What no flag says is asked on a terminal.
#[derive(clap::Args, Default)]
struct SmtpArgs {
    /// `smtps://smtp.example.com:465`, or `smtp://smtp.example.com:587?tls=required`.
    #[arg(long, value_name = "URL")]
    smtp_url: Option<String>,
    /// What the email says it is from: `luu <luu@example.com>`.
    #[arg(long, value_name = "ADDRESS")]
    smtp_from: Option<String>,
    /// The mail account's user.
    #[arg(long, value_name = "USER")]
    smtp_user: Option<String>,
    /// A file holding its password, for a script: read once and copied to
    /// `smtp.password`. On a terminal it is asked without echo.
    #[arg(long, value_name = "PATH", conflicts_with = "smtp_password_ref")]
    smtp_password_file: Option<std::path::PathBuf>,
    /// Where its password is mounted for luu, read on every send and never
    /// copied: `file:/run/secrets/luu/smtp-password`, a Kubernetes or Docker
    /// secret.
    #[arg(long, value_name = "file:PATH")]
    smtp_password_ref: Option<String>,
    /// A PEM of certificates the mail server's may chain to, beside the
    /// public roots: a private CA's. Absolute; read on every send.
    #[arg(long, value_name = "PATH")]
    smtp_ca_file: Option<std::path::PathBuf>,
}

impl SmtpArgs {
    fn given(&self) -> bool {
        self.smtp_url.is_some()
            || self.smtp_from.is_some()
            || self.smtp_user.is_some()
            || self.smtp_password_file.is_some()
            || self.smtp_password_ref.is_some()
            || self.smtp_ca_file.is_some()
    }
}

#[derive(Subcommand)]
enum UserAction {
    /// Add someone. There is no sign-up: this, or an admin, is how a person
    /// becomes a user.
    Add {
        email: String,
        #[arg(long, value_enum, default_value = "user")]
        role: crate::users::Role,
    },
    /// Everyone, with their role and whether they are suspended.
    List,
    /// Change what someone may do. The last owner is not demoted.
    Role {
        email: String,
        #[arg(value_enum)]
        role: crate::users::Role,
    },
    /// Stop someone logging in, and end every login they have.
    Suspend { email: String },
    /// Let a suspended user log in again.
    Resume { email: String },
    /// Remove someone: their logins end now, and their sessions, folder and
    /// account are deleted a week later by `luu serve`, unless they log in
    /// again first. `suspend` as well keeps them from coming back.
    Remove { email: String },
    /// Cancel a removal before its week is up.
    Restore { email: String },
    /// Print a code to log in with: six digits, ten minutes, one use.
    Code { email: String },
    /// A user's SSH keys: what links their luus to this one.
    Key {
        #[command(subcommand)]
        action: UserKeyAction,
    },
}

#[derive(Subcommand)]
enum UserKeyAction {
    /// Add a key: `ssh-ed25519 AAAA… name`, as `luu link key` prints it.
    Add {
        email: String,
        key: String,
        /// What to call it. Default: the key's own comment.
        #[arg(long)]
        name: Option<String>,
    },
    /// A user's keys.
    List { email: String },
    /// Take a key off, by its name or its fingerprint. A link it opened
    /// closes within half a minute.
    Remove { email: String, key: String },
}

/// `luu link`: this luu linked to another, over SSH by key.
#[derive(Subcommand)]
enum LinkAction {
    /// This luu's public key, to add on an account where it should link.
    Key,
    /// Link to another luu: asks its page where its links are accepted and
    /// the key it answers with, pins that key, and writes `[peer.<as>]`.
    /// `luu serve` dials it, and keeps dialling.
    Add {
        /// Its page: `https://luu.example.com`.
        url: String,
        /// What that luu calls this one: `/h/<name>/` there.
        #[arg(long)]
        name: String,
        /// What this config calls that luu. Default: its host's first label.
        #[arg(long = "as")]
        as_name: Option<String>,
    },
    /// Let another luu link to this one, by its key (`luu link key` there):
    /// for a luu without users, where `[server] ssh` accepts links.
    Allow {
        /// What this luu calls it: `/h/<peer>/` here.
        peer: String,
        /// `ssh-ed25519 AAAA… luu@laptop`.
        key: String,
        /// What it may do here, comma-separated: `sessions`, `terminal`,
        /// `settings`.
        #[arg(long, default_value = "sessions")]
        may: String,
    },
    /// The luus this one links to, and the ones it lets link to it.
    List,
    /// Stop linking to one, and forget it.
    Remove { peer: String },
}

#[derive(Subcommand)]
enum KeyAction {
    /// Make a key, write the private half, and print the block to paste into
    /// `luu.toml`.
    New {
        /// Where the private half goes. Written `0600`, for the reason
        /// `crate::auth` reads its token out of a file: a flag is greppable in
        /// `ps` and an environment variable is inherited by every child.
        #[arg(long, short, value_name = "FILE")]
        out: std::path::PathBuf,

        /// What the host's `luu.toml` will call this key. Names are per host.
        #[arg(long, default_value = "operator")]
        name: String,
    },

    /// Sign an `approve_job` message read on stdin, and write it back out with
    /// its signature attached.
    Sign {
        /// The private half, as `luu key new --out` wrote it.
        #[arg(long, short, value_name = "FILE")]
        key: std::path::PathBuf,

        /// The session the approval belongs to, as the host's `hello` names
        /// it. In the signed bytes, so a signature captured here does not
        /// replay against another host that numbers its jobs the same way.
        #[arg(long, value_name = "ID")]
        session: String,

        /// The name the host's `luu.toml` calls this key.
        #[arg(long = "as", default_value = "operator")]
        signer: String,
    },
}

/// `luu key`: the half of signed approvals that produces a signature.
fn run_key(action: &KeyAction) -> Result<()> {
    match action {
        KeyAction::New { out, name } => {
            let signer = Signer::generate()?;
            write_private(out, &signer.secret())?;
            eprintln!("wrote {} (mode 0600)", out.display());
            eprintln!("add these lines to config.toml's [approvals]:");
            println!("[[approvals.key]]");
            println!("name = \"{name}\"");
            println!("public = \"{}\"", signer.public());
            Ok(())
        }
        KeyAction::Sign {
            key,
            session,
            signer,
        } => {
            let signing = Signer::from_file(key)?;
            let mut input = String::new();
            std::io::Read::read_to_string(&mut std::io::stdin(), &mut input)
                .context("reading the approval on stdin")?;
            let message: ServerBoundMessage =
                serde_json::from_str(input.trim()).context("parsing the approval on stdin")?;
            let ServerBoundMessage::ApprovePlan {
                job,
                files,
                writes,
                commands,
                closes_on,
                network,
                enforcement,
                egress,
                ..
            } = message
            else {
                anyhow::bail!("only an approve_plan message can be signed");
            };
            // The id the approval will hand out, which the message names for
            // exactly this: a signature bound to no job could be replayed
            // against any of them.
            let Some(job) = job else {
                anyhow::bail!(
                    "an approval to be signed must name the job it will open; \
                     add `\"job\": <the session's next job id>`"
                );
            };
            let signature = signing.sign(
                &Approval {
                    session,
                    job,
                    files: &files,
                    writes: &writes,
                    commands: &commands,
                    closes_on: closes_on.as_ref(),
                    network,
                    egress: egress.as_ref(),
                    enforcement,
                },
                signer.clone(),
            )?;
            let signed = ServerBoundMessage::ApprovePlan {
                job: Some(job),
                files,
                writes,
                commands,
                closes_on,
                network,
                enforcement,
                egress,
                signature: Some(signature),
            };
            println!("{}", serde_json::to_string(&signed)?);
            Ok(())
        }
    }
}

/// The private half, written where only its owner can read it — the same rule
/// `crate::auth` holds the bearer token to, and for the same reason.
fn write_private(path: &std::path::Path, text: &str) -> Result<()> {
    std::fs::write(path, format!("{text}\n"))
        .with_context(|| format!("writing {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            .with_context(|| format!("setting the mode of {}", path.display()))?;
    }
    Ok(())
}

/// How long ago `at` (ms since the epoch) was, as a person says it.
fn ago(at: u64) -> String {
    let seconds = crate::session::now_ms().saturating_sub(at) / 1000;
    match seconds {
        0..60 => "just now".to_string(),
        60..3600 => format!("{}m ago", seconds / 60),
        3600..86_400 => format!("{}h ago", seconds / 3600),
        _ => format!("{}d ago", seconds / 86_400),
    }
}

/// When a user removed at `removed_at` loses their data, as a person says it.
fn until(removed_at: u64) -> String {
    let due = removed_at + crate::users::REMOVAL_DAYS * 86_400_000;
    let seconds = due.saturating_sub(crate::session::now_ms()) / 1000;
    match seconds {
        0 => "at the next sweep".to_string(),
        1..3600 => format!("in {}m", seconds.div_ceil(60)),
        3600..86_400 => format!("in {}h", seconds / 3600),
        _ => format!("in {}d", seconds / 86_400),
    }
}

/// Whether this process runs inside a container: where `luu config` binds
/// every interface by default, because a published port is the only way in.
fn in_a_container() -> bool {
    std::path::Path::new("/.dockerenv").exists()
        || std::path::Path::new("/run/.containerenv").exists()
        || std::env::var_os("KUBERNETES_SERVICE_HOST").is_some()
}

/// One answer, from the flag, else asked on the terminal, else an error that
/// names the flag. `current` is offered as the default when there is one.
fn answer(
    given: Option<String>,
    question: &str,
    current: Option<String>,
    flag: &str,
) -> Result<String> {
    use std::io::{BufRead, IsTerminal, Write};
    if let Some(given) = given {
        return Ok(given);
    }
    if !std::io::stdin().is_terminal() {
        return match current {
            Some(current) => Ok(current),
            None => anyhow::bail!("{flag} is needed: there is no terminal to ask on"),
        };
    }
    let shown = current
        .as_deref()
        .map(|current| format!(" [{current}]"))
        .unwrap_or_default();
    eprint!("{question}{shown}: ");
    std::io::stderr().flush().ok();
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    match (line.trim(), current) {
        ("", Some(current)) => Ok(current),
        ("", None) => anyhow::bail!("{flag} is needed, and nothing was typed"),
        (typed, _) => Ok(typed.to_string()),
    }
}

/// Asks this process to stop, the way a person's `kill` does, once its stdin
/// ends: whoever held the other end is gone, however it went.
fn stop_when_stdin_closes() {
    std::thread::spawn(|| {
        let _ = std::io::copy(&mut std::io::stdin().lock(), &mut std::io::sink());
        // SAFETY: a signal to this very process, which has a handler for it.
        #[cfg(unix)]
        unsafe {
            libc::kill(libc::getpid(), libc::SIGTERM);
        }
        #[cfg(not(unix))]
        std::process::exit(0);
    });
}

/// `text` as a QR code, two modules a character with half blocks, in black
/// on white whatever the terminal's own colours — a scanner wants dark on
/// light, and a dark terminal would otherwise invert it. A quiet zone of two
/// modules round it, which is what lets a camera find its edge.
fn qr_lines(text: &str) -> Result<Vec<String>> {
    let code = qrcode::QrCode::new(text.as_bytes()).context("the setup link as a QR code")?;
    let width = code.width();
    let colors = code.to_colors();
    let quiet = 2;
    let size = width + 2 * quiet;
    let dark = |x: usize, y: usize| {
        x >= quiet
            && y >= quiet
            && x < quiet + width
            && y < quiet + width
            && colors[(y - quiet) * width + (x - quiet)] == qrcode::Color::Dark
    };
    let mut lines = Vec::new();
    for y in (0..size).step_by(2) {
        let mut line = String::from("\x1b[30;47m");
        for x in 0..size {
            line.push(match (dark(x, y), y + 1 < size && dark(x, y + 1)) {
                (false, false) => ' ',
                (true, false) => '▀',
                (false, true) => '▄',
                (true, true) => '█',
            });
        }
        line.push_str("\x1b[0m");
        lines.push(line);
    }
    Ok(lines)
}

/// A secret typed on a terminal, not echoed. Without a terminal, a line of
/// stdin.
fn secret_line(prompt: &str) -> Result<String> {
    use std::io::{BufRead, IsTerminal, Write};
    let terminal = std::io::stdin().is_terminal();
    eprint!("{prompt}: ");
    std::io::stderr().flush().ok();
    #[cfg(unix)]
    let restore = terminal.then(|| {
        // SAFETY: tcgetattr and tcsetattr on stdin with a termios this owns.
        unsafe {
            let mut term: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(0, &mut term) != 0 {
                return None;
            }
            let before = term;
            term.c_lflag &= !libc::ECHO;
            libc::tcsetattr(0, libc::TCSANOW, &term);
            Some(before)
        }
    });
    let mut line = String::new();
    let read = std::io::stdin().lock().read_line(&mut line);
    #[cfg(unix)]
    if let Some(Some(before)) = restore {
        // SAFETY: as above, putting back what was there.
        unsafe {
            libc::tcsetattr(0, libc::TCSANOW, &before);
        }
        eprintln!();
    }
    read?;
    Ok(line.trim_end_matches(['\n', '\r']).to_string())
}

/// The state directory, `config.toml` in it, and the file as it stands.
fn config_here() -> Result<(
    std::path::PathBuf,
    std::path::PathBuf,
    crate::provider::Config,
)> {
    let dir = crate::config::dir()
        .context("no state directory (neither LUU_HOME nor HOME is set): set LUU_HOME")?;
    let path = dir.join(crate::provider::FILE);
    let config = match path.exists() {
        true => crate::provider::Config::from_toml(
            &std::fs::read_to_string(&path)
                .with_context(|| format!("reading {}", path.display()))?,
            &path.display().to_string(),
        )?,
        false => crate::provider::Config::default(),
    };
    Ok((dir, path, config))
}

/// `luu config`, or one of its steps.
async fn run_config(step: Option<&ConfigStep>, auth_db: Option<&std::path::Path>) -> Result<()> {
    let users_at = |dir: &std::path::Path| match auth_db {
        Some(path) => path.to_path_buf(),
        None => dir.join("auth.db"),
    };
    match step {
        Some(ConfigStep::Server {
            origin,
            bind,
            ssh,
            ssh_public,
        }) => config_server(origin.clone(), *bind, ssh.clone(), ssh_public.clone()),
        Some(ConfigStep::Owner { email, smtp }) => {
            let (dir, _, _) = config_here()?;
            config_owner(email.clone(), smtp, &users_at(&dir)).await
        }
        Some(ConfigStep::Mail { to, smtp }) => {
            let (dir, _, _) = config_here()?;
            config_mail(to.clone(), smtp, &users_at(&dir)).await
        }
        Some(ConfigStep::SetupUrl { qr }) => {
            let (dir, _, config) = config_here()?;
            let origin = config.server().origin.context(
                "[server] names no origin yet, and a link needs one: `luu config server --origin URL`",
            )?;
            let users = crate::users::Users::open(&users_at(&dir))?;
            let key = users.issue_setup_key()?;
            eprintln!(
                "a link to make this server's owner in the page: {} minutes, once",
                crate::users::SETUP_MINUTES
            );
            let link = format!("{}/?setup={key}", origin.trim_end_matches('/'));
            println!("{link}");
            use std::io::IsTerminal;
            if *qr || std::io::stdout().is_terminal() {
                println!();
                for line in qr_lines(&link)? {
                    println!("{line}");
                }
            }
            Ok(())
        }
        None => {
            config_server(None, None, None, None)?;
            let (dir, _, _) = config_here()?;
            let users = crate::users::Users::open(&users_at(&dir))?;
            if users.has_owner()? {
                eprintln!(
                    "\nThis server has an owner. To change how it sends mail: luu config mail"
                );
                return Ok(());
            }
            eprintln!("\nMail and you, its owner: a code goes to your email under these settings.");
            config_owner(None, &SmtpArgs::default(), &users_at(&dir)).await
        }
    }
}

/// `luu link`.
async fn run_link(action: &LinkAction) -> Result<()> {
    let (dir, path, config) = config_here()?;
    match action {
        LinkAction::Key => {
            let key = crate::link::identity(&dir)?;
            println!("{}", crate::link::public_line(key.public_key()));
        }
        LinkAction::Add { url, name, as_name } => {
            crate::link::check_name(name)?;
            let url = url.trim().trim_end_matches('/').to_string();
            let info = crate::link::probe(&url).await?;
            let host_key = crate::link::parse_public(&info.host_key)?;
            let peer_name = match as_name {
                Some(as_name) => as_name.clone(),
                None => url
                    .split("://")
                    .nth(1)
                    .and_then(|rest| rest.split(['.', ':', '/']).next())
                    .unwrap_or("online")
                    .to_string(),
            };
            if !crate::provider::is_host_name(&peer_name) {
                anyhow::bail!("`{peer_name}` is not a name for a peer: --as <name>");
            }
            let mut peers = config.peers().clone();
            let had = peers.get(&peer_name).cloned();
            peers.insert(
                peer_name.clone(),
                crate::provider::Peer {
                    url: Some(url.clone()),
                    ssh: info.ssh.clone(),
                    host_key: crate::link::public_line(&host_key),
                    name: name.clone(),
                    key: had.as_ref().and_then(|had| had.key.clone()),
                    dial: true,
                    may: had
                        .map(|had| had.may)
                        .unwrap_or_else(|| vec!["sessions".to_string()]),
                },
            );
            config.with_peers(peers).write(&path)?;
            let key = crate::link::identity(&dir)?;
            let public = crate::link::public_line(key.public_key());
            println!(
                "[peer.{peer_name}] in {}: {} at {}, key {} (from its page, over {})",
                path.display(),
                url,
                info.ssh,
                crate::link::fingerprint(&host_key),
                url.split("://").next().unwrap_or("http"),
            );
            println!(
                "\nAdd this luu's key to your account there (Account → Keys), or open:\n  {url}/?add-key={}&name={name}\n\n{public}",
                percent(&public)
            );
            println!(
                "\nluu serve dials it while it runs; a running one picks this up when restarted."
            );
        }
        LinkAction::Allow { peer, key, may } => {
            if !crate::provider::is_host_name(peer) {
                anyhow::bail!("`{peer}` is not a name for a peer: letters, digits, - and _");
            }
            let parsed = crate::link::parse_public(key)?;
            let may: Vec<String> = may
                .split(',')
                .map(str::trim)
                .filter(|word| !word.is_empty())
                .map(str::to_string)
                .collect();
            let mut peers = config.peers().clone();
            let entry = peers
                .entry(peer.clone())
                .or_insert_with(|| crate::provider::Peer {
                    url: None,
                    ssh: String::new(),
                    host_key: String::new(),
                    name: String::new(),
                    key: None,
                    dial: false,
                    may: Vec::new(),
                });
            entry.key = Some(crate::link::public_line(&parsed));
            entry.may = may;
            config.with_peers(peers).write(&path)?;
            println!(
                "[peer.{peer}] in {}: {} may link here",
                path.display(),
                crate::link::fingerprint(&parsed)
            );
            if config.server().ssh.is_none() {
                println!(
                    "This luu accepts no links yet: set [server] ssh = \"0.0.0.0:{}\" and \
                     restart luu serve.",
                    crate::link::DEFAULT_PORT
                );
            }
        }
        LinkAction::List => {
            for (name, peer) in config.peers() {
                let dials = match peer.dials() {
                    true => format!("dials {} as {}", peer.ssh, peer.name),
                    false if !peer.ssh.is_empty() => format!("{} (off)", peer.ssh),
                    false => "does not dial".to_string(),
                };
                let accepts = match &peer.key {
                    Some(key) => crate::link::parse_public(key)
                        .map(|key| format!(", accepts {}", crate::link::fingerprint(&key)))
                        .unwrap_or_default(),
                    None => String::new(),
                };
                println!("{name:<16} {dials}{accepts}  may {}", peer.may.join(","));
            }
        }
        LinkAction::Remove { peer } => {
            let mut peers = config.peers().clone();
            if peers.remove(peer).is_none() {
                anyhow::bail!("there is no [peer.{peer}]");
            }
            config.with_peers(peers).write(&path)?;
            println!("[peer.{peer}] removed; a running luu serve stops dialling it when restarted");
        }
    }
    Ok(())
}

/// A query value, percent-encoded: what is not unreserved, as bytes.
fn percent(text: &str) -> String {
    text.bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (byte as char).to_string()
            }
            other => format!("%{other:02X}"),
        })
        .collect()
}

/// `luu config server`: `[server]`, the rest of `config.toml` carried.
fn config_server(
    origin: Option<String>,
    bind: Option<std::net::SocketAddr>,
    ssh: Option<String>,
    ssh_public: Option<String>,
) -> Result<()> {
    let (_, path, config) = config_here()?;
    let server = config.server();
    let origin = answer(
        origin,
        "What a browser types to reach luu (https://luu.example.com)",
        server.origin.clone(),
        "--origin",
    )?;
    if !crate::provider::is_origin(&origin) {
        anyhow::bail!("{origin} is not a scheme and a host, as `https://luu.example.com`");
    }
    let bind = bind.or(server.bind).unwrap_or_else(|| {
        match in_a_container() {
            true => "0.0.0.0:7878",
            false => "127.0.0.1:7878",
        }
        .parse()
        .expect("a literal address")
    });
    // Links on by default: the online page as a way into a luu at home is
    // what they are for. `none` turns them off.
    let ssh = match ssh.as_deref().map(str::trim) {
        Some("none") | Some("") => None,
        Some(address) => Some(address.to_string()),
        None => server
            .ssh
            .clone()
            .or_else(|| Some(format!("0.0.0.0:{}", crate::link::DEFAULT_PORT))),
    };
    // `public` refuses a token, so the file stops naming one; the token file
    // itself is left where it is.
    config
        .with_server(crate::provider::Server {
            exposure: Some(crate::provider::Exposure::Public),
            bind: Some(bind),
            token_file: None,
            origin: Some(origin.clone()),
            ssh: ssh.clone(),
            ssh_public: match ssh_public.as_deref().map(str::trim) {
                Some("none") | Some("") => None,
                Some(public) => Some(public.to_string()),
                None => server.ssh_public.clone(),
            },
        })
        .write(&path)?;
    println!(
        "[server] in {}: exposure = \"public\", origin {origin}, bind {bind}",
        path.display()
    );
    if let Some(ssh) = &ssh {
        println!("Other luus link to it over SSH on {ssh}: open that port too.");
    }
    println!("luu serve reads [server] when it starts: restart it.");
    Ok(())
}

/// Mail settings from the flags, else the terminal: not saved, not tried.
fn mail_asked(smtp: &SmtpArgs) -> Result<crate::mail::Mail> {
    let url = answer(
        smtp.smtp_url.clone(),
        "Mail server (smtps://smtp.example.com:465, or smtp://host:587?tls=required)",
        None,
        "--smtp-url",
    )?;
    let from = answer(
        smtp.smtp_from.clone(),
        "Send from (luu <luu@example.com>)",
        None,
        "--smtp-from",
    )?;
    let user = match &smtp.smtp_user {
        Some(user) => Some(user.clone()),
        None if smtp.given() => None,
        None => Some(answer(
            None,
            "Its user (empty for none)",
            Some(String::new()),
            "--smtp-user",
        )?)
        .filter(|user| !user.is_empty()),
    };
    let mail = crate::mail::Mail {
        url,
        from,
        ..Default::default()
    };
    let mail = match (&smtp.smtp_password_ref, &smtp.smtp_password_file, &user) {
        (Some(reference), _, _) => mail.with_mounted(reference)?,
        (None, Some(path), _) => crate::mail::Mail {
            password: Some(crate::secret::read(
                path,
                "the SMTP password file",
                "hands the mail account to anyone who can read it",
            )?),
            ..mail
        },
        (None, None, Some(_)) => crate::mail::Mail {
            password: Some(secret_line("Its password")?),
            ..mail
        },
        (None, None, None) => mail,
    };
    let mail = crate::mail::Mail { user, ..mail }.with_ca_file(smtp.smtp_ca_file.clone());
    mail.check()?;
    Ok(mail)
}

/// Sends `code` to `to` under `mail`, then reads it back from the person. A
/// send that fails forgets the code, so a second try need not wait a minute.
async fn proved_by_code(
    users: &crate::users::Users,
    mail: &crate::mail::Mail,
    to: &str,
    code: &str,
    origin: Option<&str>,
) -> Result<String> {
    if let Err(error) = mail.send_code(to, code, origin).await {
        users.forget_code(to)?;
        return Err(error.context("the code could not be sent, and nothing was saved"));
    }
    eprintln!("A code went to {to}.");
    // A line of stdin, terminal or not: a script pipes the code it read.
    use std::io::{BufRead, Write};
    eprint!("The code: ");
    std::io::stderr().flush().ok();
    let mut typed = String::new();
    std::io::stdin().lock().read_line(&mut typed)?;
    Ok(typed.trim().to_string())
}

/// `luu config owner`: mail and the first owner, both proved by one code.
async fn config_owner(
    email: Option<String>,
    smtp: &SmtpArgs,
    users_path: &std::path::Path,
) -> Result<()> {
    let (dir, path, config) = config_here()?;
    let users = crate::users::Users::open(users_path)?;
    if users.has_owner()? {
        anyhow::bail!(
            "this server has an owner: they add people (`luu user add`), and mail changes with \
             `luu config mail`"
        );
    }
    // Mail already proved is used as it is, unless other settings were named.
    let saved = config.auth().smtp;
    let (mail, new) = match (&saved, smtp.given()) {
        (Some(table), false) => (crate::mail::Mail::from_table(table)?, false),
        _ => (mail_asked(smtp)?, true),
    };
    let email = answer(email, "Your email, the owner", None, "--email")?;
    let email = crate::users::email_of(&email)?;
    let code = users.code_to_claim(&email)?.context(
        "a code went to that address less than a minute ago, or the server has an owner: wait \
         a minute and run this again",
    )?;
    let origin = config.server().origin;
    let typed = proved_by_code(&users, &mail, &email, &code, origin.as_deref()).await?;
    let hours = config.auth().session_hours();
    let Some((owner, token)) = users.claim_owner(&email, &typed, hours)? else {
        anyhow::bail!(
            "that code is not valid, and nothing was saved: run this again for a new one"
        );
    };
    // A login nobody will use: this is a terminal, not a browser.
    users.logout(&token)?;
    if new {
        let table = mail.save(&dir)?;
        let auth = crate::provider::AuthTable {
            smtp: Some(table),
            ..config.auth()
        };
        config.with_auth(auth).write(&path)?;
        println!("[auth.smtp] in {}: {}", path.display(), mail.url);
    }
    println!(
        "{} owns this server, and logs in with a code by email.",
        owner.email
    );
    Ok(())
}

/// `luu config mail`: other mail settings, proved by a code to an owner.
async fn config_mail(
    to: Option<String>,
    smtp: &SmtpArgs,
    users_path: &std::path::Path,
) -> Result<()> {
    let (dir, path, config) = config_here()?;
    let users = crate::users::Users::open(users_path)?;
    let owners = users.owners()?;
    let to = match (to, owners.as_slice()) {
        (Some(to), _) => to,
        (None, [only]) => only.email.clone(),
        (None, []) => anyhow::bail!("this server has no owner yet: `luu config owner` does both"),
        (None, _) => answer(None, "Which owner gets the code", None, "--to")?,
    };
    let to = crate::users::email_of(&to)?;
    if !owners.iter().any(|owner| owner.email == to) {
        anyhow::bail!("{to} is not an owner here: new mail is proved to an owner");
    }
    let mail = mail_asked(smtp)?;
    let code = users.issue_code(&to)?;
    let origin = config.server().origin;
    let typed = proved_by_code(&users, &mail, &to, &code, origin.as_deref()).await?;
    if !users.check_code(&to, &typed)? {
        anyhow::bail!(
            "that code is not valid, and nothing was saved: run this again for a new one"
        );
    }
    let table = mail.save(&dir)?;
    let auth = crate::provider::AuthTable {
        smtp: Some(table),
        ..config.auth()
    };
    config.with_auth(auth).write(&path)?;
    println!("[auth.smtp] in {}: {}", path.display(), mail.url);
    Ok(())
}

/// `luu user`.
fn run_user(
    action: &UserAction,
    auth_db: Option<&std::path::Path>,
    store: Option<&std::path::Path>,
) -> Result<()> {
    use crate::users::{Users, email_of};
    let path = match auth_db {
        Some(path) => path.to_path_buf(),
        None => crate::users::default_path().context(
            "no state directory (neither LUU_HOME nor HOME is set): pass --auth-db <PATH>",
        )?,
    };
    let users = Users::open(&path)?;
    match action {
        UserAction::Add { email, role } => {
            let user = users.add(email, *role)?;
            eprintln!(
                "added {} as {} ({})",
                user.email,
                user.role.as_str(),
                user.id
            );
            eprintln!("they log in with a code: luu user code {}", user.email);
        }
        UserAction::List => {
            for user in users.list()? {
                let state = match (user.removed_at, user.suspended) {
                    (Some(_), _) => "removed",
                    (None, true) => "suspended",
                    (None, false) => "active",
                };
                let last = match user.removed_at {
                    Some(at) => format!("data deleted {}", until(at)),
                    None => user
                        .last_login
                        .map(|at| format!("last login {}", ago(at)))
                        .unwrap_or_else(|| "never logged in".to_string()),
                };
                println!(
                    "{:<32} {:<6} {:<9} {}  {last}",
                    user.email,
                    user.role.as_str(),
                    state,
                    user.id
                );
            }
        }
        UserAction::Role { email, role } => {
            let user = users.set_role(email, *role)?;
            eprintln!("{} is now {}", user.email, user.role.as_str());
        }
        UserAction::Suspend { email } => {
            let user = users.set_suspended(email, true)?;
            eprintln!(
                "{} is suspended, and every login of theirs ended",
                user.email
            );
        }
        UserAction::Resume { email } => {
            let user = users.set_suspended(email, false)?;
            eprintln!("{} may log in again", user.email);
        }
        UserAction::Remove { email } => {
            let email = email_of(email)?;
            let user = users
                .find(&email)?
                .with_context(|| format!("{email} is not a user"))?;
            let store = store
                .map(std::path::Path::to_path_buf)
                .or_else(crate::store::default_path);
            let sessions = match store.filter(|path| path.exists()) {
                Some(path) => crate::store::SessionStore::open(&path)?.count_owned(&user.id)?,
                None => 0,
            };
            let removed = users.remove(&email)?;
            eprintln!(
                "removed {}: their logins ended; their {sessions} session(s), folder and account \
                 are deleted {} unless they log in first (`luu user restore {}` cancels it)",
                user.email,
                until(removed.removed_at.unwrap_or_default()),
                user.email
            );
        }
        UserAction::Restore { email } => {
            let user = users.restore(email)?;
            eprintln!("{} is kept, with everything they had", user.email);
        }
        UserAction::Key { action } => match action {
            UserKeyAction::Add { email, key, name } => {
                let user = users
                    .find(email)?
                    .with_context(|| format!("{email} is not a user"))?;
                let added = users.add_key(&user.id, name.as_deref().unwrap_or(""), key)?;
                eprintln!(
                    "{} links {}'s luus here: {}",
                    added.name, user.email, added.fingerprint
                );
            }
            UserKeyAction::List { email } => {
                let user = users
                    .find(email)?
                    .with_context(|| format!("{email} is not a user"))?;
                for key in users.keys_of(&user.id)? {
                    let used = key
                        .last_used
                        .map(|at| format!("used {}", ago(at)))
                        .unwrap_or_else(|| "never used".to_string());
                    println!("{:<24} {}  {used}", key.name, key.fingerprint);
                }
            }
            UserKeyAction::Remove { email, key } => {
                let user = users
                    .find(email)?
                    .with_context(|| format!("{email} is not a user"))?;
                if !users.remove_key(&user.id, key)? {
                    anyhow::bail!("{} has no key named {key}", user.email);
                }
                eprintln!("removed; a link it opened closes within half a minute");
            }
        },
        UserAction::Code { email } => {
            let code = users.issue_code(email)?;
            eprintln!(
                "a code for {}: valid for {} minutes, once",
                email_of(email)?,
                crate::users::CODE_MINUTES
            );
            println!("{code}");
        }
    }
    Ok(())
}

/// `luu token`: 32 bytes from the kernel, as hex, in a file created `0600` —
/// created with that mode, so there is no moment it is anything else.
fn run_token(path: &std::path::Path, if_missing: bool) -> Result<()> {
    use std::io::{Read, Write};

    if if_missing && path.exists() {
        return Ok(());
    }
    let mut bytes = [0u8; 32];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut bytes))
        .context("reading /dev/urandom")?;
    let token: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path).with_context(|| match path.exists() {
        true => format!(
            "{} is already there, and a token in use is not replaced by accident. \
             Delete it first, or pass --if-missing to keep it.",
            path.display()
        ),
        false => format!("creating {}", path.display()),
    })?;
    file.write_all(format!("{token}\n").as_bytes())
        .with_context(|| format!("writing {}", path.display()))?;
    eprintln!("wrote {} (mode 0600)", path.display());
    Ok(())
}

/// The sandbox flags, shared by every subcommand that can act.
///
/// They *add* to whatever the policy file said rather than replacing it, so
/// widening a project's sandbox for one run is a flag and narrowing it is an
/// edit to the file — which is the direction that should be the harder one.
#[derive(Clone, clap::Args)]
pub(crate) struct SandboxArgs {
    /// The folder a session works in, where `serve` built it for one: the
    /// sandbox's base instead of the directory the command ran in. Never a
    /// flag. See `RECORD/2026-10-30.sessions-side-by-side.completed.md` §5.
    #[arg(skip)]
    pub(crate) folder: Option<std::path::PathBuf>,
    /// Sandbox policy (TOML). Defaults to ./luu.toml when it is there.
    #[arg(long, value_name = "FILE")]
    sandbox: Option<std::path::PathBuf>,

    /// Grant read access to a path. Repeatable.
    #[arg(long = "allow-read", value_name = "PATH")]
    allow_read: Vec<std::path::PathBuf>,

    /// Grant read and write. Repeatable.
    #[arg(long = "allow-write", value_name = "PATH")]
    allow_write: Vec<std::path::PathBuf>,

    /// Grant read and the right to run what is in the tree. Repeatable.
    #[arg(long = "allow-exec", value_name = "PATH")]
    allow_exec: Vec<std::path::PathBuf>,

    /// Let run_command run this program. Repeatable, and a program name — never
    /// a shell string, which would make the list it is checked against
    /// meaningless.
    #[arg(long = "allow-command", value_name = "NAME")]
    allow_command: Vec<String>,

    /// Let subprocesses reach the network.
    #[arg(long = "allow-network")]
    allow_network: bool,

    /// What to do where the kernel cannot hold a subprocess: `kernel` denies
    /// the call and says what is missing, `best-effort` runs it and reports the
    /// gap in every verdict.
    #[arg(long = "sandbox-enforcement", value_enum)]
    enforcement: Option<EnforcementKind>,

    /// Tool calls one turn may make before it has to answer — or, in `serve`,
    /// before it asks whether it may go on. Over every `max-tool-steps` in
    /// config.toml: the model's, then its provider's, then the file's own,
    /// and 8 where none says.
    #[arg(long)]
    max_tool_steps: Option<u32>,

    /// Run without tools. The prefix loses the definitions block, so this is
    /// not the same prompt with the tools ignored — it is a different one.
    #[arg(long)]
    no_tools: bool,

    /// Where tool calls run: `host` (this process), `direct` (a `luu worker`
    /// child, no container), a container runtime — `docker`, `podman`,
    /// `nerdctl`, `container`, `colima` — or `kubernetes`, a pod per session
    /// in the cluster the chart runs luu in. Overrides `[worker] runtime`.
    ///
    /// `direct` isolates nothing and says so in every line that reports it. It
    /// exists so the seam can be exercised where no runtime is installed.
    #[arg(long = "worker", value_name = "RUNTIME")]
    worker: Option<Runtime>,

    /// The image the worker runs in. Overrides `[worker] image`.
    #[arg(long = "worker-image", value_name = "REF")]
    worker_image: Option<String>,

    /// Where `luu` is, for `--worker direct`. Defaults to this binary.
    #[arg(long = "worker-binary", value_name = "PATH")]
    worker_binary: Option<std::path::PathBuf>,

    /// How long the seam waits for a tool call that has no clock of its own
    /// before it kills the worker and starts another. A `run_command` gets this
    /// *plus* the `timeout_ms` it asked for, so the seam never fires first.
    /// Overrides `[worker] timeout-ms`.
    #[arg(long = "worker-timeout-ms", value_name = "MS")]
    worker_timeout_ms: Option<u64>,
}

#[derive(Copy, Clone, PartialEq, Eq, ValueEnum)]
enum EnforcementKind {
    Kernel,
    BestEffort,
}

impl SandboxArgs {
    /// The tools a run has: luu's six, or none.
    fn tools(&self) -> Tools {
        match self.no_tools {
            true => Tools::new(Vec::new()),
            false => Tools::standard(),
        }
    }

    /// Resolves the policy: the file, then the flags, then the working
    /// directory as the base every relative path is taken against.
    ///
    /// Async because the last step may be starting a worker, and a worker is
    /// not started until its handshake has come back: a session that announced
    /// a container and then could not reach one would be a session whose
    /// verdicts lie.
    /// The file `[sandbox]`, `[worker]` and `[approvals]` are all read from —
    /// three readers of one file, which is why the path is resolved in one
    /// place rather than three.
    fn policy_path(&self) -> Result<std::path::PathBuf> {
        let base = std::env::current_dir().context("the working directory")?;
        Ok(self
            .sandbox
            .clone()
            .unwrap_or_else(|| base.join("luu.toml")))
    }

    /// The `[worker]` block of a policy file, and the flags over it. A
    /// `luu.toml` from before this existed has no block and resolves to
    /// `host`, which is the run every measurement in this repository was made
    /// under.
    fn worker_config(&self, path: &std::path::Path) -> Result<WorkerConfig> {
        let worker_config = match path.exists() {
            true => WorkerConfig::from_file(path)
                .with_context(|| format!("reading {}", path.display()))?,
            false => WorkerConfig::default(),
        };
        Ok(self.worker_over(worker_config))
    }

    /// The flags over a `[worker]` — a policy file's, or a session's place.
    fn worker_over(&self, mut worker_config: WorkerConfig) -> WorkerConfig {
        if let Some(runtime) = self.worker {
            worker_config.runtime = runtime;
        }
        if self.worker_image.is_some() {
            worker_config.image = self.worker_image.clone();
        }
        if let Some(timeout_ms) = self.worker_timeout_ms {
            worker_config.timeout_ms = timeout_ms;
        }
        worker_config
    }

    /// Where a session would run, **without building it**: its runtime and
    /// image and the flags over them, and whether this machine has the runtime.
    /// Building is what starts a container, and a picker that started one per
    /// option to say what each one is would be a picker that cost a VM boot to
    /// open. An image that is not built is not caught here — that needs the
    /// runtime to answer, and the move itself says so when it is refused. See
    /// `RECORD/2026-10-01.the-terminal-follows-the-session.completed.md`.
    ///
    /// `None` is what `serve` was started on: the flags alone, over this
    /// machine. `runtime` is a variant: the same place on another container
    /// runtime, the way `--worker` moves every session at once. The caller
    /// only asks it of a place that is already contained.
    pub(crate) fn describe_place(
        &self,
        composed: Option<&policies::Resolved>,
        runtime: Option<agent_core::worker::Runtime>,
    ) -> serve::Where {
        let (named, worker) = match composed {
            Some(composed) => (format!("lists {}", composed.name), composed.worker.clone()),
            None => ("serve's own flags".to_string(), WorkerConfig::default()),
        };
        let mut config = self.worker_over(worker);
        if let Some(runtime) = runtime {
            config.runtime = runtime;
        }
        where_of(named, config)
    }

    /// A session of `serve`: the lists it copied in place of a policy file,
    /// and every flag over them as it is over a file. `runtime` is a variant,
    /// as in [`SandboxArgs::describe_place`]: the `--worker` flag, for one
    /// session.
    pub(crate) async fn resolve_composed(
        &self,
        composed: std::sync::Arc<policies::Resolved>,
        runtime: Option<agent_core::worker::Runtime>,
    ) -> Result<Agency> {
        let mut args = self.clone();
        if runtime.is_some() {
            args.worker = runtime;
        }
        Ok(args
            .resolve_from(Some(&composed))
            .await?
            .with_composed(composed))
    }

    /// `serve` reads no policy file: a session there is made from the lists
    /// in `config.toml`, and a file named here would be one no session uses.
    /// See `RECORD/2026-11-10.a-session-is-a-runtime-and-three-lists.completed.md`.
    pub(crate) fn refuse_a_policy_file(&self) -> Result<()> {
        match &self.sandbox {
            None => Ok(()),
            Some(path) => anyhow::bail!(
                "--sandbox {}: `serve` reads no policy file. A session is made from the lists \
                 in config.toml ([shell.*], [network.*], [files.*]), chosen when it starts; \
                 --worker and --worker-image say where the first one runs",
                path.display()
            ),
        }
    }

    /// Who may approve, in `serve`: `[approvals]` of luu's own `config.toml`,
    /// and nothing of a project's.
    pub(crate) fn approvers_of_config() -> Approvers {
        crate::provider::Config::load()
            .ok()
            .and_then(|(config, _)| config.approvals().cloned())
            .unwrap_or_default()
    }

    async fn resolve(&self) -> Result<Agency> {
        self.resolve_from(None).await
    }

    /// A policy file — the one named, or `luu.toml` where it is — or a
    /// session's lists, with the flags over either, built into an agency that
    /// knows which lists it came from.
    async fn resolve_from(&self, environment: Option<&policies::Resolved>) -> Result<Agency> {
        let base = match &self.folder {
            Some(folder) => folder.clone(),
            None => std::env::current_dir().context("the working directory")?,
        };

        let (mut policy, worker_config, label) = match environment {
            Some(environment) => (
                environment.policy.clone(),
                self.worker_over(environment.worker.clone()),
                String::new(),
            ),
            None => {
                let explicit = self.sandbox.is_some();
                let path = self.policy_path()?;
                let policy = match (explicit, path.exists()) {
                    // An explicit --sandbox that is not there is an error: it
                    // was asked for, and falling back to the default would be a
                    // wider sandbox than the one the user named.
                    (true, false) => anyhow::bail!("--sandbox {}: no such file", path.display()),
                    (_, true) => SandboxPolicy::from_file(&path)
                        .with_context(|| format!("reading {}", path.display()))?,
                    (false, false) => SandboxPolicy::default(),
                };
                // The lists' name: the file's, or what stands in for an
                // absent one.
                let label = match path.exists() {
                    true => path
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_else(|| path.display().to_string()),
                    false => "built-in".to_string(),
                };
                (policy, self.worker_config(&path)?, label)
            }
        };

        for granted in &self.allow_read {
            policy.allow(granted, Access::Read);
        }
        for granted in &self.allow_exec {
            policy.allow(granted, Access::Execute);
        }
        for granted in &self.allow_write {
            policy.allow(granted, Access::ReadWrite);
        }
        for command in &self.allow_command {
            policy.allow_command(command);
        }
        policy.network |= self.allow_network;
        if let Some(enforcement) = self.enforcement {
            policy.enforcement = match enforcement {
                EnforcementKind::Kernel => Enforcement::Kernel,
                EnforcementKind::BestEffort => Enforcement::BestEffort,
            };
        }

        // What the lists were, read back off what the session is granted — the
        // flags above included — for the header.
        let lists = match environment {
            Some(environment) => environment.lists(&policy),
            None => policies::lists_of_file(&label, &policy),
        };

        let sandbox = Sandbox::new(&policy, &base)?;
        // The project's repository, where the shell list gives the session the
        // `git` tool. Read before anything of the session runs.
        let git = match environment.is_some_and(|environment| environment.shell().git)
            && !self.no_tools
        {
            true => {
                let scratch = crate::config::dir()
                    .context("the `git` tool needs luu's state directory: set LUU_HOME")?
                    .join("git");
                Some(std::sync::Arc::new(
                    agent_core::tools::git::Repo::at(sandbox.base(), &scratch).await,
                ))
            }
            false => None,
        };
        let worker = match worker_config.runtime.is_worker() {
            false => None,
            true => {
                let spec = WorkerSpec::new(worker_config.runtime, sandbox.base())
                    .with_image(worker_config.image.clone())
                    // How the container is *created*, and never changed
                    // afterwards. A task that may not reach the network inside
                    // a session that may is the per-spawn seccomp filter's job.
                    .with_network(sandbox.network())
                    .with_binary(self.worker_binary.clone())
                    // The image's own trees, which the host must not try to
                    // resolve: `/usr/local/cargo` is the image's toolchain and
                    // is not a directory here. And, in a container, its own
                    // `/tmp`: the scratch a draft may write to there, since the
                    // host's temporary folder is not inside it.
                    .with_paths(scratch_in_image(&worker_config))
                    // The seam's clock: how long a call with no clock of its
                    // own may take before the worker is treated as stuck. See
                    // `RECORD/2026-09-05.a-clock-at-the-seam.completed.md`.
                    .with_timeout_ms(worker_config.timeout_ms)
                    // Every contained session's, with the `git` tool or not.
                    .with_guarded(agent_core::tools::git::guarded(sandbox.base()))
                    // A pod's claim, owner and labels, from the `LUU_KUBE_*`
                    // the chart writes. See
                    // `RECORD/2026-11-03.a-pod-per-session.WIP.md`.
                    .with_kube(match worker_config.runtime {
                        Runtime::Kubernetes => Some(
                            agent_core::worker::kubernetes::Kube::from_env()
                                .map_err(anyhow::Error::msg)?,
                        ),
                        _ => None,
                    });
                // What the runtime cannot express, said once, where a person
                // reads it — rather than silently dropped from the argv. Before
                // the start rather than after it, so a run that fails for an
                // unrelated reason still says what it would have been missing.
                if let Some(gap) = worker_config.runtime.cannot() {
                    eprintln!("warning: {}: {gap}", worker_config.runtime);
                }
                let worker = start_worker(&spec, sandbox.commands()).await?;
                Some(std::sync::Arc::new(worker.with_git(git.clone())))
            }
        };

        Ok(Agency::new(
            std::sync::Arc::new(match git {
                Some(git) => self.tools().with(Box::new(agent_core::tools::Git(git))),
                None => self.tools(),
            }),
            std::sync::Arc::new(sandbox),
            agent_core::agent::Limits::default()
                .with_max_steps(self.max_tool_steps.unwrap_or(DEFAULT_MAX_STEPS))
                .with_tool_timeout(std::time::Duration::from_millis(worker_config.timeout_ms)),
            worker,
        )
        .with_lists(lists))
    }
}

/// A session's worker, started, with what luu can do about the two ways a
/// contained one goes wrong while nobody touches it.
///
/// **A runtime that is down** — a podman machine, colima, Docker Desktop — is
/// started by the lines Settings' *start it* runs, and the worker asked once
/// more. **An image that is not this luu's worker** — another version, or the
/// same version from other sources, by [`agent_core::worker::Hello::differs`]
/// or by the protocol it was refused for — is rebuilt from this version's
/// release when luu built it from a release and the version is what moved:
/// seconds, and the only case a rebuild from a release can fix. Every other
/// case is said, on stderr and in the log, and the session goes on with the
/// worker it has where it has one. Both are asked only after the worker has
/// answered or failed, so a healthy session pays nothing. See
/// `RECORD/2026-10-27.runtimes-without-the-wait.completed.md` and
/// `RECORD/2026-10-27.an-image-that-knows-its-luu.completed.md`.
async fn start_worker(spec: &WorkerSpec, commands: &[String]) -> Result<Worker> {
    let runtime = spec.runtime;
    let label = spec.label();
    let say = |line: String| {
        eprintln!("{runtime}: {line}");
        tracing::info!(target: "luu::runtimes", %runtime, "{line}");
    };
    let started = match Worker::start(spec, commands).await {
        Err(first) if runtimes::asleep(runtime).await => {
            say("it does not answer, so it is being started".into());
            runtimes::wake(runtime, &say).await.map_err(|error| {
                anyhow::anyhow!(
                    "the {label} worker: {first}; starting {runtime} did not help: {error}"
                )
            })?;
            Worker::start(spec, commands).await
        }
        started => started,
    };
    let image = match spec.image.as_deref() {
        Some(image) if runtime.is_contained() => image,
        _ => return started.with_context(|| format!("the {label} worker")),
    };
    // Which luu the image's worker is, against this one: said by its hello,
    // or by the protocol the handshake refused it for.
    let stale = match &started {
        Ok(worker) => worker
            .hello()
            .differs()
            .map(|why| (why, worker.hello().version.clone())),
        Err(refused @ WorkerError::Protocol { version, .. }) => {
            Some((refused.to_string(), version.clone()))
        }
        Err(_) => None,
    };
    let Some((why, version)) = stale else {
        return started.with_context(|| format!("the {label} worker"));
    };
    let ours = env!("CARGO_PKG_VERSION");
    let release = runtimes::built_from(runtime, image).await.as_deref() == Some("release");
    if !release || version == ours {
        let advice = match release {
            true => "the release is this same version, so only a build from source can help",
            false => "rebuild it in Settings → Runtimes",
        };
        say(format!("{image}: {why}; {advice}"));
        return started.with_context(|| format!("the {label} worker"));
    }
    say(format!(
        "{image}: {why}; rebuilding it from luu {ours}'s release"
    ));
    match runtimes::rebuild(runtime, image, &say).await {
        Ok(()) => {
            if let Ok(old) = &started {
                old.end().await;
            }
            Worker::start(spec, commands)
                .await
                .with_context(|| format!("the {label} worker, after rebuilding {image}"))
        }
        Err(error) => match started {
            Ok(old) => {
                say(format!(
                    "{image} was not rebuilt, and the session keeps the worker it has: {error}"
                ));
                Ok(old)
            }
            Err(refused) => Err(anyhow::anyhow!(
                "the {label} worker: {refused}; rebuilding {image} from the release did not \
                 help: {error}"
            )),
        },
    }
}

/// A worker's in-image paths, with the container's `/tmp` writable where it
/// runs in one. See `session::draft_floor`.
fn scratch_in_image(config: &WorkerConfig) -> Vec<agent_core::sandbox::PathRule> {
    let mut paths = config.paths.clone();
    let tmp = std::path::Path::new("/tmp");
    if config.runtime.is_contained() && !paths.iter().any(|rule| rule.path == tmp) {
        paths.push(agent_core::sandbox::PathRule::new(
            tmp,
            agent_core::sandbox::Access::ReadWrite,
        ));
    }
    paths
}

/// Where a `[worker]` would run, said without starting it: its runtime, its
/// image where it has one, and what this machine lacks for it. `label` is the
/// file or the environment it came from.
fn where_of(label: String, config: WorkerConfig) -> serve::Where {
    let contained = config.runtime.is_contained();
    let missing = match config.runtime.program() {
        Some(program) if agent_core::worker::which(program).is_none() => {
            Some(format!("`{program}` is not installed on this machine"))
        }
        Some(_) if config.image.is_none() => Some(format!("{label} names no image")),
        _ => None,
    };
    serve::Where {
        policy: label,
        runtime: config.runtime.as_str().to_string(),
        image: config.image.filter(|_| contained),
        missing,
        // On this machine, what its kernel cannot hold a command to: a
        // session moved here holds less than the lists say, and the picker
        // says so before the move rather than at the first command.
        gap: match config.runtime.is_contained() {
            true => config.runtime.cannot().map(str::to_string),
            false => agent_core::sandbox::host_gap()
                .map(|missing| format!("this machine cannot hold its commands: {missing}")),
        },
    }
}

#[derive(Copy, Clone, PartialEq, Eq, ValueEnum)]
enum EvictionKind {
    Turn,
    Block,
}

impl EvictionKind {
    fn policy(self, low_water: f32) -> Eviction {
        match self {
            Self::Turn => Eviction::Turn,
            Self::Block => Eviction::Block { low_water },
        }
    }
}

/// `--constrain` as the two bets `RECORD/2026-09-06.a-grammar-for-tool-calls.completed.md`
/// named. Neither is the default: unconstrained is what every recording on
/// disk before this flag existed was measured under, and a flag that
/// changed the default would make them incomparable retroactively.
#[derive(Copy, Clone, PartialEq, Eq, ValueEnum)]
pub enum ConstrainKind {
    /// `response_format`: every reply becomes a call to exactly one tool.
    /// No "just answer" branch — see `Tools::call_schema`'s own doc for why
    /// that makes this a retry's constraint, not a first attempt's.
    Schema,
    /// GBNF, `agent_core::grammar::compile`: prose stays reachable, and the
    /// one fenced shape the preamble asks for is the only fenced shape that
    /// is — see `RECORD/2026-09-14.the-alternation-that-was-not-one.completed.md`
    /// for exactly what that does and does not close off.
    Grammar,
}

impl ConstrainKind {
    // `pub`: `ServeOptions`/`AppOptions` carry the raw flag and build it in
    // `App::create`, once, the same reason `chat` builds it once — see
    // `RECORD/2026-09-06.a-grammar-for-tool-calls.completed.md`.
    pub fn build(self, tools: &Tools) -> anyhow::Result<Constraint> {
        Ok(match self {
            Self::Schema => Constraint::Schema(tools.call_schema()),
            Self::Grammar => Constraint::Grammar(
                agent_core::grammar::compile(tools)
                    .map_err(|error| anyhow::anyhow!("compiling the grammar: {error}"))?,
            ),
        })
    }
}

/// The three rules a run starts on: this machine's `[resend]` table, with the
/// flags a run was given on top of it.
///
/// A `bool` at each flag because that is what a flag is; a named rule
/// everywhere below, because `true` at a call site says nothing about which of
/// the two rules is on. `--prune-results` stays its own flag rather than a
/// widening of `--prune-behind`: there is a run on disk made under that one,
/// and a flag that quietly starts meaning something else turns a recorded arm
/// into an unrecorded one.
///
/// That last sentence is why `--prune-results` still means `Results::Cited` now
/// that there are three values and not two. `Results::CitedReads` — cite what
/// could be read again, keep what a command found — is reachable from
/// `[resend]` and from the page, and **not from this flag**, because the run on
/// disk was made under the flag as it meant `Cited`. A seam between the two
/// surfaces, named here rather than closed by widening a recorded arm.
///
/// **The precedence is one-way for two of the three rules, and both ways for
/// the one whose default moved.** A `bool` flag can only turn a rule *on*, so
/// for `prune` and `results` *absent* and *off* arrive here as the same `false`
/// and nothing can tell them apart: a flag beats a file that says otherwise, and
/// a file that turns one of those two on cannot be turned off from a command
/// line. That is a limitation and it is pinned as one in the test.
///
/// `repeat` is the exception because its default flipped, which is exactly the
/// condition §What it costs said would owe an off-switch: `--no-repeat-once` is
/// that switch, so this argument is an `Option<bool>` where the other two are
/// `bool` — `Some` is *a flag was typed and this is which*, `None` is *nothing
/// was typed*, and the file is asked only in the `None` case. Without it, the
/// flip would make `always` unreachable from any command line for the first
/// time, which is the arm every recording before 2026-09-19 was made under.
///
/// Read by `chat` as well as by `serve`. It is a fact about this
/// machine, in the file that already holds this machine's default destination —
/// not a session-start choice, which is the seam the record leaves open between
/// the CLI and the page. See
/// `RECORD/2026-09-18.the-window-rules-are-a-session-fact.completed.md` part 3.
/// The two halves of `--repeat-once` as the one answer they are: `None` where
/// neither flag was typed, and that is what lets the file be asked.
///
/// Two `bool`s arrive rather than one `Option<bool>` because that is the shape
/// clap gives a pair of flags. `conflicts_with` makes typing both a parse
/// error, so the disagreeing arm is unreachable — it is written as the
/// off-switch winning rather than left to fall out of the order the arms happen
/// to be in.
fn repeat_asked(once: bool, off: bool) -> Option<bool> {
    match (once, off) {
        (false, false) => None,
        (_, true) => Some(false),
        (true, false) => Some(true),
    }
}

fn resend_rules(
    table: crate::provider::Resend,
    once: Option<bool>,
    behind: bool,
    cited: bool,
) -> (Repeat, Prune, Results) {
    (
        match once {
            Some(true) => Repeat::Once,
            Some(false) => Repeat::Always,
            None => table.repeat.unwrap_or(Repeat::Once),
        },
        match behind {
            true => Prune::Behind,
            false => table.prune.unwrap_or(Prune::Never),
        },
        match cited {
            true => Results::Cited,
            false => table.results.unwrap_or(Results::Kept),
        },
    )
}

/// The fold-behind rule: the flag turns it on, and otherwise the file says, as
/// `--prune-behind` and `prune` do — a `bool` can only turn a rule on.
fn fold_rule(table: crate::provider::Resend, behind: bool) -> agent_core::context::Fold {
    match behind {
        true => agent_core::context::Fold::Behind,
        false => table.fold.unwrap_or_default(),
    }
}

/// The `[resend]` table this machine names, for a surface that has not already
/// loaded the file.
///
/// A config that will not load is not a reason to refuse to run — it is already
/// reported where the providers are — so an unreadable file is the same as one
/// that says nothing, which is the defaults.
fn machine_resend() -> crate::provider::Resend {
    crate::provider::Config::load()
        .map(|(config, _)| config.resend().unwrap_or_default())
        .unwrap_or_default()
}

/// The three rules as a `Budget` takes them, for a call site that has the flags
/// and wants one expression.
fn budget_under(budget: Budget, (repeat, prune, results): (Repeat, Prune, Results)) -> Budget {
    budget.repeating(repeat).pruning(prune).citing(results)
}

/// Everything a run needs to reach a model: what the flags said, and what the
/// mock needs when they said nothing.
struct ModelArgs<'a> {
    provider: Option<&'a str>,
    backend: Option<BackendKind>,
    model: Option<&'a str>,
    ollama_url: Option<&'a str>,
    openai_url: Option<&'a str>,
    anthropic_url: Option<&'a str>,
    api_key_file: Option<&'a std::path::Path>,
    tool_calls: Option<provider::ToolCalls>,
    /// What this run budgets against, and 0 for "nothing said" — in which case
    /// the profile's own `context-limit` answers, because on the OpenAI API the
    /// window is a fact about the server and nowhere else.
    context_limit: u32,
    mock_delay_ms: u64,
    mock_replies: Vec<String>,
    mock_cycle: bool,
    /// `serve`, which starts on the mock when the file's default is held
    /// rather than refusing to start: the page is where the host is typed.
    /// `chat` refuses, at the moment it would have sent.
    holding: bool,
}

/// The destination, resolved, announced, and built.
///
/// One function for `serve` and `chat`, which is the point: two callers
/// assembling a backend out of the same flags is how the two drift
/// apart, and the file they now all read can only move them together. It hands
/// back the window as well, because a profile may have supplied it.
/// The `[engine.*]` a profile names, started and answering before a run sends
/// — what `serve` does per session, done once for `chat`. `None`
/// where the profile names none. The returned handle is the server's life:
/// dropping it stops what it started, and a server something else already runs
/// on that port is used and left alone. An automatic engine whose port was
/// taken between placing it and starting it is started on another, and the
/// destination is built again for it. See
/// `RECORD/2026-09-28.a-model-server-luu-starts.completed.md`.
async fn engine_for(
    backend: Box<dyn Backend>,
    mut resolved: provider::Resolved,
) -> Result<(
    Option<std::sync::Arc<engines::Supervisor>>,
    Box<dyn Backend>,
    provider::Resolved,
)> {
    let Some((name, engine)) = engines::for_run(&resolved) else {
        return Ok((None, backend, resolved));
    };
    let supervisor = std::sync::Arc::new(engines::Supervisor::default());
    eprintln!("engine: {name} ({})", engine.kind.as_str());
    let port = supervisor
        .ensure(&name, &engine)
        .await
        .map_err(|error| anyhow::anyhow!(error))?;
    let moved = engines::at_port(&resolved.url, port).filter(|url| *url != resolved.url);
    let backend = match moved {
        Some(url) => {
            resolved.url = url;
            build_backend(&resolved, None, true)?
        }
        None => backend,
    };
    Ok((Some(supervisor), backend, resolved))
}

/// The window the server says it serves, where nothing declared one — asked
/// once, before the first turn, and said. A flag or a profile's
/// `context-limit` wins and nothing is asked. `serve` asks the same question
/// in the background per session instead; see `serve::learn_window` and
/// `RECORD/2026-09-30.the-window-the-server-says.completed.md`.
async fn with_server_window(
    mut resolved: provider::Resolved,
    backend: &dyn Backend,
) -> provider::Resolved {
    if resolved.context_limit > 0 {
        return resolved;
    }
    if let Ok(Some(window)) = backend.window().await {
        eprintln!("window: {window}, from the server");
        resolved.context_limit = window;
        resolved.window_from = provider::WindowFrom::Server;
    }
    resolved
}

fn destination(args: ModelArgs<'_>) -> Result<(Box<dyn Backend>, provider::Resolved)> {
    let (config, path) = provider::Config::load()?;
    if let (true, None, Some(held)) = (args.holding, args.provider, config.held()) {
        eprintln!(
            "warning: [provider.{}] is the default and {} is not this machine, and it does not \
             say `remote = true` — so nothing is sent there, and this server starts on the \
             mock. Type the host in Settings → Models to confirm it.",
            held.name, held.url
        );
    }
    let resolved = match args.holding {
        true => provider::resolve_holding,
        false => provider::resolve,
    }(
        &config,
        path.as_deref(),
        provider::Flags {
            provider: args.provider,
            backend: args.backend,
            model: args.model,
            ollama_url: args.ollama_url,
            openai_url: args.openai_url,
            anthropic_url: args.anthropic_url,
            api_key_file: args.api_key_file,
            context_limit: args.context_limit,
            tool_calls: args.tool_calls,
        },
    )?;
    // Before anything is sent, and on every run that has somewhere to send to.
    // A profile is a destination typed once and used for months, so this line is
    // what is left of *the destination having been typed*.
    if let Some(line) = resolved.line() {
        eprintln!("{line}");
    }

    let mock = match args.mock_replies.is_empty() {
        true => Mock::default(),
        false => Mock::replies(args.mock_replies),
    }
    .cycle(args.mock_cycle)
    .delay(Duration::from_millis(args.mock_delay_ms));
    let backend = build_backend(&resolved, Some(mock), true)?;
    // The mock's model name is the mock's, and it is written back here so
    // every reader of the resolution — the record header, the page — sees the
    // same string the turn will use.
    let mut resolved = resolved;
    resolved.model = model_for(backend.as_ref(), resolved.model);
    Ok((backend, resolved))
}

/// One resolution, built into the backend that will answer it.
///
/// Split out of [`destination`] because it is no longer only the CLI that
/// builds one: a session that names a provider builds another while the server
/// is running (`serve::destination_for`). What that caller does *not* have is a
/// terminal — hence `announce`, which is the difference between a run
/// starting and a request being served.
pub(crate) fn build_backend(
    resolved: &provider::Resolved,
    mock: Option<Mock>,
    announce: bool,
) -> Result<Box<dyn Backend>> {
    // A provider another luu offers: the same backend, dialling the socket
    // that carries it over the link. See `crate::link`.
    let http = match &resolved.socket {
        Some(socket) => Some(
            reqwest::Client::builder()
                .unix_socket(socket.as_path())
                .build()
                .context("a client for the link's socket")?,
        ),
        None => None,
    };
    Ok(match resolved.kind {
        BackendKind::Mock => Box::new(mock.unwrap_or_default()),
        BackendKind::Ollama => {
            let backend = Ollama::new(&resolved.url);
            match http {
                Some(http) => Box::new(backend.with_http(http)),
                None => Box::new(backend),
            }
        }
        BackendKind::Openai => {
            // Once, before anything is measured: this API has no field for the
            // window, so a run that budgets 8192 against a server started with
            // 4096 can only be told apart afterwards, by the prompt_tokens each
            // turn reports. Saying nothing here is how that becomes invisible.
            if announce && let Some(caveat) = OpenAi::window_caveat(Some(resolved.context_limit)) {
                eprintln!("note: {caveat}");
            }
            let mut backend = OpenAi::new(&resolved.url);
            if let Some(key) = api_key(resolved)? {
                backend = backend.with_api_key(key);
            }
            if let Some(http) = http.clone() {
                backend = backend.with_http(http);
            }
            Box::new(backend)
        }
        BackendKind::Anthropic => {
            // The same sentence, for the same reason: `max_tokens` caps the
            // reply, and there is nowhere on this API to send the window.
            if announce && let Some(caveat) = Anthropic::window_caveat(Some(resolved.context_limit))
            {
                eprintln!("note: {caveat}");
            }
            let keys = resolved.messages;
            let mut backend = Anthropic::new(&resolved.url)
                .with_thinking(keys.thinking)
                .with_effort(keys.effort);
            if let Some(max_tokens) = keys.max_tokens {
                backend = backend.with_max_tokens(max_tokens);
            }
            if let Some(key) = api_key(resolved)? {
                backend = backend.with_api_key(key);
            }
            if let Some(http) = http {
                backend = backend.with_http(http);
            }
            Box::new(backend)
        }
    })
}

/// The key a resolution names, read and its mode checked; `None` without a
/// file, which sends no key header at all.
pub(crate) fn api_key(resolved: &provider::Resolved) -> Result<Option<String>> {
    let Some(path) = &resolved.key_file else {
        return Ok(None);
    };
    Ok(Some(crate::secret::read(
        path,
        "the API key file",
        "hands the key to anyone who can read it here",
    )?))
}

/// A backend for a destination **nobody has saved**: the key arrives as a
/// value rather than as a path, which is the whole difference from
/// [`build_backend`]. Nothing is announced, because the caller is a probe and
/// the window caveat belongs to a run.
pub(crate) fn probe_backend(kind: BackendKind, url: &str, key: Option<String>) -> Box<dyn Backend> {
    match kind {
        BackendKind::Mock => Box::new(Mock::default()),
        BackendKind::Ollama => Box::new(Ollama::new(url)),
        BackendKind::Openai => {
            let mut backend = OpenAi::new(url);
            if let Some(key) = key {
                backend = backend.with_api_key(key);
            }
            Box::new(backend)
        }
        BackendKind::Anthropic => {
            let mut backend = Anthropic::new(url);
            if let Some(key) = key {
                backend = backend.with_api_key(key);
            }
            Box::new(backend)
        }
    }
}

/// What a server building a destination mid-run wants: no fixtures, no delay,
/// and nothing printed to a terminal nobody is watching.
pub(crate) fn backend_for(resolved: &provider::Resolved) -> Result<Box<dyn Backend>> {
    build_backend(resolved, None, false)
}

/// `resolved`'s backend built again on another port, the rest of its URL
/// kept: how [`engines::Started`] follows an automatic engine luu placed
/// again.
pub(crate) fn rebuild_for(resolved: &provider::Resolved) -> engines::Rebuild {
    let resolved = resolved.clone();
    Box::new(move |port| {
        let mut resolved = resolved.clone();
        resolved.url = engines::at_port(&resolved.url, port)
            .ok_or_else(|| format!("`{}` will not take a port", resolved.url))?;
        backend_for(&resolved)
            .map(std::sync::Arc::from)
            .map_err(|error| format!("{error:#}"))
    })
}

/// The mock ignores the model name; passing the Ollama default through would
/// just put a model nobody loaded into the record file's header.
pub(crate) fn model_for(backend: &dyn Backend, model: String) -> String {
    match backend.name() {
        "mock" => "mock".to_string(),
        _ => model,
    }
}

/// One instruction from a script, or the single prompt of a one-shot `chat`.
///
/// A script is the only harness that makes two runs comparable, and a task is
/// confirmed before anything runs. Both hold: **the script carries the approved
/// plan**, written down and reviewable in a diff, and approving it is a check
/// rather than a question. See `RECORD/2026-08-30.tasks-in-code.completed.md` for why
/// this and not an `--auto-approve` flag.
#[derive(Debug, Clone, PartialEq)]
enum Step {
    Prompt(String),
    /// `## fragment: <path>[:start-end]` — fuses a file into the next prompt.
    Fragment(String),
    OpenJob {
        objective: String,
        plan: Plan,
    },
    CloseJob,
}

/// Parses a script: prompts one per line, `#` comments, and `##` directives.
///
/// ```text
/// ## job: explain the context manager
/// ## task: read the design
/// ## file: luu-design.md
/// ## write: luu-design.md
/// ## fragment: luu-design.md:1-40
/// what does the context manager do?
/// ## close
/// ```
///
/// `## file:` and `## fragment:` are not the same thing and the names have to
/// stay apart: the first declares a path the *plan* is allowed to touch, the
/// second puts that file's text into the next prompt. A plan may name a file it
/// never reads, and a fragment may ground a turn no plan mentions.
///
/// A directive it does not know is an error rather than a prompt: a typo that
/// silently becomes a question would put a line of `## fille: x` into a
/// recorded baseline and nothing would ever say so.
fn parse_script(text: &str) -> Result<Vec<Step>> {
    let mut steps = Vec::new();
    let mut open = false;

    for (number, line) in text.lines().enumerate() {
        let line = line.trim();
        let number = number + 1;
        if line.is_empty() || (line.starts_with('#') && !line.starts_with("##")) {
            continue;
        }
        let Some(directive) = line.strip_prefix("##").map(str::trim) else {
            steps.push(Step::Prompt(line.to_string()));
            continue;
        };

        let (key, value) = match directive.split_once(':') {
            Some((key, value)) => (key.trim(), value.trim()),
            None => (directive, ""),
        };

        match key {
            "job" => {
                if open {
                    anyhow::bail!("line {number}: a job is still open; `## close` it first");
                }
                if value.is_empty() {
                    anyhow::bail!("line {number}: `## job:` needs an objective");
                }
                open = true;
                steps.push(Step::OpenJob {
                    objective: value.to_string(),
                    plan: Plan::default(),
                });
            }
            "task" => {
                if !open {
                    if value.is_empty() {
                        anyhow::bail!("line {number}: `## task:` needs an objective");
                    }
                    open = true;
                    steps.push(Step::OpenJob {
                        objective: value.to_string(),
                        plan: Plan::default(),
                    });
                } else if let Some(Step::OpenJob { plan, .. }) = steps.last_mut() {
                    plan.tasks.push(value.to_string());
                } else {
                    anyhow::bail!("line {number}: a job is still open; `## close` it first");
                }
            }
            // The plan belongs to the job being opened and has to be the last
            // thing pushed: it is approved before its turns run, so it cannot
            // grow after one of them has.
            "step" | "file" | "write" | "command" | "network" | "egress" | "enforcement" => {
                let Some(Step::OpenJob { plan, .. }) = steps.last_mut() else {
                    anyhow::bail!(
                        "line {number}: `{line}` must follow a `## job:` (or `## task:`), before its first prompt"
                    );
                };
                match key {
                    "step" => plan.tasks.push(value.to_string()),
                    "file" => plan.files.push(value.to_string()),
                    // `## file:` is what the job may read; `## write:` what it
                    // may also change. A plan that declares no writes may not
                    // write — the check is worth having only if it can say no.
                    "write" => plan.writes.push(value.to_string()),
                    "command" => plan.commands.push(value.to_string()),
                    "network" => {
                        plan.network = match value {
                            "" | "true" | "yes" | "on" => true,
                            "false" | "no" | "off" => false,
                            other => anyhow::bail!(
                                "line {number}: `## network:` expects true or false, got `{other}`"
                            ),
                        };
                    }
                    // A plan may ask for *more* than the session here and
                    // not for less, which is the opposite of every other
                    // directive above — `unmet` is where that is refused, when
                    // the script is read and before any turn runs.
                    "enforcement" => {
                        plan.enforcement = Some(match value {
                            "kernel" => agent_core::sandbox::Enforcement::Kernel,
                            "best-effort" => agent_core::sandbox::Enforcement::BestEffort,
                            other => anyhow::bail!(
                                "line {number}: `## enforcement:` expects kernel or \
                                 best-effort, got `{other}`"
                            ),
                        });
                    }
                    "egress" => {
                        for domain in value
                            .split([',', ' '])
                            .map(str::trim)
                            .filter(|d| !d.is_empty())
                        {
                            plan.egress.push(domain.to_string());
                        }
                        plan.network = true;
                    }
                    _ => unreachable!(),
                }
            }
            // Attached to the next prompt, wherever it appears — inside a job
            // or not. It is grounding for one turn, not part of the plan.
            "fragment" => {
                if value.is_empty() {
                    anyhow::bail!("line {number}: `## fragment:` needs a path");
                }
                steps.push(Step::Fragment(value.to_string()));
            }
            "close" => {
                if !open {
                    anyhow::bail!("line {number}: `## close` with no job open");
                }
                open = false;
                steps.push(Step::CloseJob);
            }
            _ => anyhow::bail!(
                "line {number}: `{line}` is not a directive \
                 (`## job:`, `## task:`, `## step:`, `## file:`, `## write:`, \
                 `## command:`, `## network:`, `## egress:`, `## enforcement:`, \
                 `## fragment:`, `## close`)"
            ),
        }
    }

    if !steps.iter().any(|step| matches!(step, Step::Prompt(_))) {
        anyhow::bail!("no prompts in it");
    }
    Ok(steps)
}

/// Reads one `--fragment` or `## fragment:`, through the sandbox.
///
/// The user typed the path, not the model, so this is not the rule about model
/// output reaching the filesystem. It is the other one: a path `read_file`
/// would refuse must not become readable by spelling it in a flag.
///
/// A denial is an error rather than a warning. A run that quietly dropped the
/// file it was told to ground itself with would answer out of the model's
/// training and look like it worked, which is the failure this surface exists
/// to remove.
fn load_fragment(sandbox: &Sandbox, spec: &str) -> Result<Fragment> {
    fragment::load(sandbox, &fragment::Spec::parse(spec))
        .with_context(|| format!("fragment {spec}"))
}

/// A turn's code as the wire carries it: the specs, and who chose each one.
///
/// `by_hand` is where the person's fragments end and the selector's spans
/// begin — the two live in one `Vec<Fragment>` from the moment they are joined
/// and nothing downstream can take them apart, so the boundary has to be
/// handed in rather than inferred. See
/// `RECORD/2026-09-19.fragments-by-reference.completed.md` §Two things.
pub(crate) fn grounded_spans(code: &[Fragment], by_hand: usize) -> Vec<protocol::Grounding> {
    code.iter()
        .enumerate()
        .map(|(at, fragment)| protocol::Grounding {
            spec: fragment.path.clone(),
            origin: match at < by_hand {
                true => protocol::Origin::Attached,
                false => protocol::Origin::Selected,
            },
        })
        .collect()
}

/// A tally, for a person.
///
/// Every rate is *of renders*, and every line that has a token total names the
/// counter that produced it — a total over a session resumed onto another model
/// mixes two measurements, and this is the surface that has to say so rather
/// than the one that gets to assume.
///
/// A rule that never fired prints as a line saying zero rather than as no line
/// at all. The two are different claims about a session and the difference is
/// the whole reason the window's rules carry `None` semantics in the header:
/// *off* and *on and quiet* are not the same run.
fn describe_counts(view: &SessionView, counts: &Counts) -> String {
    use std::fmt::Write;

    let mut out = String::new();
    let _ = writeln!(
        out,
        "{} — {} / {}, {} turn(s)",
        view.id, view.backend, view.model, counts.turns,
    );
    let _ = writeln!(
        out,
        "rules: repeat = {}, prune = {}, results = {}",
        rule_name(view.repeat.as_ref()),
        rule_name(view.prune.as_ref()),
        rule_name(view.results.as_ref()),
    );

    let _ = writeln!(
        out,
        "\nwindow, of {} render(s)",
        counts
            .turns
            .max(counts.diverged.renders)
            .max(counts.superseded.renders),
    );
    let _ = writeln!(
        out,
        "  repeated   {:>3} render(s)  {:>3} turn(s), {} asking, {} span(s){}",
        counts.repeated.renders,
        counts.repeated.turns,
        counts.repeated.asking,
        counts.repeated.spans,
        tokens_suffix(&counts.repeated.tokens),
    );
    let _ = writeln!(
        out,
        "  pruned     {:>3} render(s)  {:>3} turn(s) gave up spans{}",
        counts.pruned.renders,
        counts.pruned.turns,
        tokens_suffix(&counts.pruned.tokens),
    );
    let _ = writeln!(
        out,
        "  evicted    {:>3} render(s)  {:>3} turn(s) left{}",
        counts.evicted.renders,
        counts.evicted.turns,
        tokens_suffix(&counts.evicted.tokens),
    );
    let _ = writeln!(
        out,
        "  diverged   {:>3} render(s)  {:>3} asking, {} line(s), {} path(s)",
        counts.diverged.renders,
        counts.diverged.asking,
        counts.diverged.lines,
        counts.diverged.paths.len(),
    );
    // Named rather than counted, on the tombstone's rule: a reader months later
    // cannot recover *which* path from a number, and there are never many.
    for (path, bodies) in &counts.diverged.paths {
        let _ = writeln!(out, "               {path}  up to {bodies} bodies");
    }
    let _ = writeln!(
        out,
        "  superseded {:>3} render(s)  {:>3} line(s), {} span(s) replaced{}",
        counts.superseded.renders,
        counts.superseded.lines,
        counts.superseded.spans,
        tokens_suffix(&counts.superseded.tokens),
    );
    for (path, spans) in &counts.superseded.paths {
        let _ = writeln!(out, "               {path}  {spans} span(s)");
    }

    let _ = writeln!(
        out,
        "\ntools: {} call(s), {} allowed, {} denied, {} undecided",
        counts.calls.total, counts.calls.allowed, counts.calls.denied, counts.calls.undecided,
    );
    for rule in &counts.calls.rules {
        let _ = writeln!(
            out,
            "  {:<24} {} allowed, {} denied",
            rule.rule, rule.allowed, rule.denied,
        );
    }

    let _ = writeln!(
        out,
        "\njobs: {} proposed, {} approved, {} rejected, {} closed",
        counts.jobs.proposed, counts.jobs.approved, counts.jobs.declined, counts.jobs.closed,
    );
    // "path(s)" and not "file(s)", deliberately: which of `src/` and
    // `src/lib.rs` is a directory is a question about a disk that a fold has no
    // business asking. Item 12 of ROADMAP/2026-09-17 is taken this far and no
    // further.
    let _ = writeln!(
        out,
        "  granted: {} readable path(s), {} writable",
        counts.jobs.reads, counts.jobs.writes,
    );

    match counts.refused.is_empty() {
        true => {
            let _ = writeln!(out, "\nrefused: nothing");
        }
        false => {
            let _ = writeln!(out, "\nrefused");
            for refusal in &counts.refused {
                let _ = writeln!(
                    out,
                    "  {:<12} {}",
                    wire_name(&refusal.reason),
                    refusal.count,
                );
            }
        }
    }

    out
}

/// The counter beside a total, or nothing when there is no total to qualify.
///
/// Two counters on one line is not a formatting accident: it means the session
/// was resumed onto another model and the sum mixes measurements, which is the
/// one thing a reader must not have to work out for themselves.
fn tokens_suffix(tokens: &Tokens) -> String {
    match tokens.counters.as_slice() {
        [] => String::new(),
        [one] => format!(", {} tokens by {}", tokens.tokens, counter_name(one)),
        many => format!(
            ", {} tokens mixing {}",
            tokens.tokens,
            many.iter()
                .map(counter_name)
                .collect::<Vec<_>>()
                .join(" + "),
        ),
    }
}

/// A rule as the header names it, or `?` where the header does not name it.
///
/// `?` and not the default, which is the header's own `None` semantics: a
/// stream written before format 11 does not say what it ran under, every one of
/// those ran under the defaults, and reading them back for it would put a claim
/// in a record the record never made.
fn rule_name<T: serde::Serialize>(rule: Option<&T>) -> String {
    rule.map(wire_name).unwrap_or_else(|| "?".to_string())
}

/// A tagged enum's own wire spelling, which is the one the header, the page and
/// the flags all already use. Naming them a second time in a `match` here is
/// how two spellings for one value get into a tree.
fn wire_name<T: serde::Serialize>(value: &T) -> String {
    serde_json::to_string(value)
        .unwrap_or_default()
        .trim_matches('"')
        .to_string()
}

fn counter_name(counter: &Counter) -> String {
    match counter {
        Counter::Approximate => "approximate".to_string(),
        Counter::Model { id } => id.clone(),
    }
}

pub async fn run() -> Result<()> {
    let Cli { workdir, command } = Cli::parse();
    // Before anything reads it: every part of luu that needs the working
    // directory asks the process for it, so moving the process there is what
    // makes all of them agree.
    if let Some(dir) = &workdir {
        std::env::set_current_dir(dir)
            .with_context(|| format!("--workdir {}: cannot work there", dir.display()))?;
    }

    if let Command::Export {
        records,
        out,
        record_base,
    } = &command
    {
        let sessions = records
            .iter()
            .map(|path| {
                let id = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .context("a record file needs a name")?
                    .to_string();
                let url = format!(
                    "{}/{}",
                    record_base.trim_end_matches('/'),
                    path.file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or_default()
                );
                Ok(export::Session {
                    id,
                    record: export::RecordSource { url },
                    lines: export::read_record(path)?,
                })
            })
            .collect::<Result<Vec<_>>>()?;

        let summaries = export::export(&sessions, out)?;
        for summary in &summaries {
            println!("{} — {} turn(s)", summary.id, summary.turns);
        }
        println!("written to {}", out.display());
        return Ok(());
    }

    if let Command::Count { record, json } = &command {
        let id = record
            .file_stem()
            .and_then(|s| s.to_str())
            .context("a record file needs a name")?;
        // Through the fold and not over the lines: the tally is arithmetic over
        // what a reader of the session can see, and the fold is the structure
        // both the live server and `luu export` already read it through.
        let view = SessionView::from_record(id, &export::read_record(record)?);
        let counts = view.counts();
        match json {
            true => println!("{}", serde_json::to_string_pretty(&counts)?),
            false => print!("{}", describe_counts(&view, &counts)),
        }
        return Ok(());
    }

    // Before everything else, and reading no policy file: the worker is handed
    // its sandbox with every call, because the paths a host resolved are not
    // the paths this side has.
    if let Command::Code {
        url,
        auth_token_file,
        folder,
        provider,
        model,
    } = command
    {
        return code::run(code::Options {
            url,
            auth_token_file,
            folder,
            provider,
            model,
        })
        .await;
    }

    if let Command::Worker { commands } = &command {
        agent_core::sandbox::is_a_worker();
        return serve_stdio(
            std::sync::Arc::new(Tools::standard()),
            commands.clone(),
            tokio::io::stdin(),
            tokio::io::stdout(),
        )
        .await
        .context("the worker");
    }

    if let Command::Key { action } = &command {
        return run_key(action);
    }

    if let Command::Token { path, if_missing } = &command {
        return run_token(path, *if_missing);
    }

    if let Command::Link { action } = &command {
        return run_link(action).await;
    }

    if let Command::User {
        action,
        auth_db,
        store,
    } = &command
    {
        return run_user(action, auth_db.as_deref(), store.as_deref());
    }

    if let Command::Config { step, auth_db } = &command {
        return run_config(step.as_ref(), auth_db.as_deref()).await;
    }

    if let Command::Tools { sandbox } = &command {
        let agency = sandbox.resolve().await?;
        print!("{}", agency.describe());
        let definitions = agency.definitions();
        if !definitions.is_empty() {
            println!("\n--- the prefix block, verbatim ---\n{definitions}");
        }
        return Ok(());
    }

    if let Command::Select {
        query,
        sandbox,
        select_tokens,
        select_docs,
        select_graph,
        tokenizer,
        explain,
    } = &command
    {
        let agency = sandbox.resolve().await?;
        let (counter, warning) = counter_for("the selection", tokenizer.as_deref())?;
        if let Some(warning) = &warning {
            eprintln!("warning: {warning}");
        }
        let walked = agent_core::repo_map::walk_sources(agency.sandbox.as_ref());
        let selection = agent_core::select::select(
            &walked,
            agency.sandbox.as_ref(),
            query,
            *select_tokens,
            counter.as_ref(),
            &weights_of(*select_docs, *select_graph),
        );
        print!("{}", selection.render(*explain));
        return Ok(());
    }

    if let Command::Map {
        sandbox,
        map_tokens,
        map_rank,
        map_in_degree,
        map_non_greedy,
        tokenizer,
        explain,
    } = &command
    {
        let agency = sandbox.resolve().await?;
        // Named, because the warning that comes back says which model the
        // count belongs to — and a map counted by `chars/4` is a different
        // number from the one a run with a tokenizer would spend.
        let (counter, warning) = counter_for("the map", tokenizer.as_deref())?;
        if let Some(warning) = &warning {
            eprintln!("warning: {warning}");
        }
        let order = order_of(*map_rank, *map_in_degree);
        let fill = if *map_non_greedy {
            agent_core::repo_map::Fill::NonGreedy
        } else {
            agent_core::repo_map::Fill::Greedy
        };
        let map = RepoMap::build_with(
            agency.sandbox.as_ref(),
            *map_tokens,
            counter.as_ref(),
            order,
            fill,
        );
        print!("{}", map.render());
        if *explain {
            println!("\n--- the ranking, most depended-on first ---");
            for file in &map.ranked {
                let why = match file.referrers.is_empty() {
                    // Named rather than left blank: a file at the top with
                    // nothing pointing at it is the ranking admitting it had
                    // nothing to go on, which is worth seeing.
                    true => "referenced by nothing the sandbox can read".to_string(),
                    false => file
                        .referrers
                        .iter()
                        .take(3)
                        .map(|(path, weight)| format!("{path} ({weight:.2})"))
                        .collect::<Vec<_>>()
                        .join(", "),
                };
                println!(
                    "{} {:.5}  {}\n         {why}",
                    match file.in_map {
                        true => "in ",
                        false => "out",
                    },
                    file.score,
                    file.path,
                );
            }
        }
        println!(
            "\n--- {} file(s) outlined, {} left out, {} of {map_tokens} tokens{} ---",
            map.files.len(),
            map.left_out,
            map.tokens,
            match map.counted_by.is_approximate() {
                true => " (approximate: pass --tokenizer)",
                false => "",
            },
        );
        return Ok(());
    }

    if let Command::Serve {
        bind,
        auth_token_file,
        exposure,
        origin,
        auth_db,
        store,
        no_store,
        no_log,
        until_stdin_closes,
        sandbox_args,
        provider,
        backend,
        model,
        ollama_url,
        openai_url,
        anthropic_url,
        api_key_file,
        tool_calls,
        mock_delay_ms,
        mock_replies,
        mock_cycle,
        record,
        context_limit,
        tokenizer,
        reserve,
        evict,
        low_water,
        repeat_once,
        no_repeat_once,
        prune_behind,
        prune_results,
        fold_behind,
        temperature,
        seed,
        map_tokens,
        map_rank,
        map_in_degree,
        map_non_greedy,
        select_tokens,
        select_docs,
        select_graph,
        constrain,
    } = command
    {
        // First, so everything after it — the engine starting, the listener
        // binding — is in it. Held for the life of `serve`: dropping it is what
        // flushes the writer's thread. See `crate::log`.
        let _log = match (no_log, crate::config::dir()) {
            (true, _) => None,
            (false, None) => {
                eprintln!("log — none: there is no state directory to keep one in");
                None
            }
            (false, Some(dir)) => match crate::log::open(&dir) {
                Ok(log) => {
                    eprintln!("log — {}/serve.<date>.log", log.dir.display());
                    tracing::info!(target: "luu::serve", version = env!("CARGO_PKG_VERSION"), "serve starting");
                    Some(log)
                }
                Err(error) => {
                    eprintln!("warning: no log: {error:#}");
                    None
                }
            },
        };
        let (backend, resolved) = destination(ModelArgs {
            provider: provider.as_deref(),
            backend,
            model: model.as_deref(),
            ollama_url: ollama_url.as_deref(),
            openai_url: openai_url.as_deref(),
            anthropic_url: anthropic_url.as_deref(),
            api_key_file: api_key_file.as_deref(),
            tool_calls,
            context_limit,
            mock_delay_ms,
            mock_replies,
            mock_cycle,
            holding: true,
        })?;
        let model = resolved.model.clone();
        let context_limit = resolved.context_limit;
        let (counter, warning) = counter_for(&model, tokenizer.as_deref())?;
        if let Some(warning) = &warning {
            eprintln!("warning: {warning}");
        }
        sandbox_args.refuse_a_policy_file()?;
        let approvers = SandboxArgs::approvers_of_config();
        // The first session, as every one after it: where the flags say, with
        // three empty lists — it reads its folder and asks the rest.
        let agency = sandbox_args
            .resolve_composed(
                std::sync::Arc::new(
                    policies::Policies::default()
                        .compose(&policies::Place::host(), None, None, None)
                        .map_err(anyhow::Error::msg)?,
                ),
                None,
            )
            .await?;
        // A config that will not load is not a reason to refuse to serve: it
        // is already reported where the providers are.
        let (ui, resend, server, auth_table) = match crate::provider::Config::load() {
            Ok((config, _)) => (
                config.ui().cloned(),
                config.resend().unwrap_or_default(),
                config.server(),
                config.auth(),
            ),
            Err(_) => (
                None,
                Default::default(),
                Default::default(),
                Default::default(),
            ),
        };
        let server = match until_stdin_closes {
            true => {
                stop_when_stdin_closes();
                Default::default()
            }
            false => server,
        };
        // `[server]`, under the flags and the `LUU_*` variables. A file that
        // did not load says nothing here, and the address decides as it
        // always has — the stricter reading, not a guess.
        let bind = bind
            .or(server.bind)
            .unwrap_or_else(|| "127.0.0.1:7878".parse().expect("a literal address"));
        let auth_token_file = auth_token_file
            .or(server.token_file)
            .map(|path| crate::provider::expand_home(&path));
        let exposure = exposure.or(server.exposure);
        let origin = origin.or(server.origin);
        if let Some(origin) = &origin
            && !crate::provider::is_origin(origin)
        {
            anyhow::bail!(
                "origin {origin} is not a scheme and a host, as `https://luu.example.com`"
            );
        }
        // Read once, here, so a theme that will not load says so beside the
        // other startup lines rather than as a silent absence of icons in the
        // page. A failure is not fatal: the tree draws its own shapes.
        let icons = match ui.as_ref().and_then(|ui| ui.icon_theme.as_ref()) {
            None => std::sync::Arc::new(crate::icons::Theme::default()),
            Some(named) => {
                let path = crate::provider::expand_home(named);
                match crate::icons::load(&path) {
                    Ok(theme) => {
                        eprintln!(
                            "icons — {} ({} file types)",
                            theme.manifest.name.as_deref().unwrap_or("icon theme"),
                            theme.manifest.file_extensions.len() + theme.manifest.file_names.len(),
                        );
                        std::sync::Arc::new(theme)
                    }
                    Err(error) => {
                        eprintln!("warning: [ui] icon-theme did not load: {error}");
                        std::sync::Arc::new(crate::icons::Theme::default())
                    }
                }
            }
        };
        // The grammars, compiled here rather than inside the first click: the
        // queries are the same every time and building them per request was
        // most of what opening a file cost. Beside the icon theme because it is
        // the same kind of decision — pay a fixed cost where somebody is
        // watching the process start. See the phase 8 section of
        // `RECORD/2026-09-15.a-three-pane-inspector.completed.md`.
        crate::highlight::warm();
        eprint!("{}", agency.describe());
        if approvers.required {
            eprintln!(
                "approvals — signed, {} key(s) named in [approvals]",
                approvers.keys.len()
            );
        }
        // Named, or the default, or nothing at all. A missing `HOME` leaves
        // the default undecidable, and the run says so rather than picking a
        // directory of its own and writing history into it.
        let store = match (no_store, store) {
            (true, _) => None,
            (false, Some(path)) => Some(path),
            (false, None) => {
                let path = crate::store::default_path();
                if path.is_none() {
                    eprintln!(
                        "warning: no state directory (neither LUU_HOME nor HOME is set), so no \
                         default session store: this session stays in memory. \
                         Pass --store <path> to keep it."
                    );
                }
                path
            }
        };
        return serve::serve(serve::ServeOptions {
            icons,
            provider: resolved,
            counter_warning: warning,
            address: bind,
            backend: backend.into(),
            model,
            record,
            // Read from the same config load everything else came from, and not
            // a second one: what a run starts under should not change under the
            // surface that is about to offer it.
            budget: budget_under(
                Budget::new(context_limit, reserve, evict.policy(low_water)),
                resend_rules(
                    resend,
                    repeat_asked(repeat_once, no_repeat_once),
                    prune_behind,
                    prune_results,
                ),
            )
            .folding(fold_rule(resend, fold_behind)),
            counter,
            tokenizer,
            agency,
            // How a session's agency is built, as a function: the same
            // flags over the lists it copied. Only `serve` gets it — in `chat`
            // the process is the session, and its policy file is a flag.
            describe_for: Some({
                let args = sandbox_args.clone();
                std::sync::Arc::new(
                    move |chosen: Option<serve::Chosen>,
                          runtime: Option<agent_core::worker::Runtime>| {
                        args.describe_place(chosen.as_deref(), runtime)
                    },
                )
            }),
            agency_for: Some({
                let args = sandbox_args.clone();
                std::sync::Arc::new(
                    move |chosen: serve::Chosen,
                          runtime: Option<agent_core::worker::Runtime>,
                          folder: Option<std::path::PathBuf>| {
                        let mut args = args.clone();
                        args.folder = folder;
                        Box::pin(async move { args.resolve_composed(chosen, runtime).await })
                            as futures_util::future::BoxFuture<'static, Result<_>>
                    },
                )
            }),
            temperature,
            seed,
            store,
            map_tokens,
            map_order: order_of(map_rank, map_in_degree),
            map_fill: fill_of(map_non_greedy),
            select_tokens,
            select_weights: weights_of(select_docs, select_graph),
            constrain,
            auth_token_file,
            exposure,
            origin,
            auth_db,
            auth: auth_table,
            approvers,
            max_tool_steps: sandbox_args.max_tool_steps,
        })
        .await;
    }

    let Command::Chat {
        prompt,
        sandbox_args,
        script,
        fragments,
        provider,
        backend,
        model,
        ollama_url,
        openai_url,
        anthropic_url,
        api_key_file,
        tool_calls,
        mock_delay_ms,
        mock_replies,
        mock_cycle,
        cancel_after_ms,
        record,
        context_limit,
        tokenizer,
        reserve,
        evict,
        low_water,
        repeat_once,
        no_repeat_once,
        prune_behind,
        prune_results,
        fold_behind,
        system_file,
        describe_tools,
        remind_repeats,
        temperature,
        seed,
        map_tokens,
        map_rank,
        map_in_degree,
        map_non_greedy,
        select_tokens,
        select_docs,
        select_graph,
        constrain,
    } = command
    else {
        unreachable!("serve and tools are handled above");
    };

    // First, so a wrong path costs nothing: no engine started, no model loaded.
    let arm = agent_core::record::Arm {
        system: system_file.as_deref().map(text_from).transpose()?,
        descriptions: describe_tools
            .iter()
            .map(|spec| {
                let (name, path) = spec
                    .split_once('=')
                    .with_context(|| format!("--describe-tool {spec}: want NAME=PATH"))?;
                Ok((name.to_string(), text_from(path.as_ref())?))
            })
            .collect::<Result<_>>()?,
        remind_repeats,
    };
    let tools = arm
        .descriptions
        .iter()
        .try_fold(sandbox_args.tools(), |tools, (name, text)| {
            tools.describe(name, text.as_str())
        })
        .map_err(anyhow::Error::msg)?;
    let mut agency = sandbox_args.resolve().await?;
    agency.tools = std::sync::Arc::new(tools);
    agency.limits = agency.limits.reminding_repeats(arm.remind_repeats);

    // One prompt, or a file of them: a script is what makes a multi-turn run
    // repeatable, and a baseline that cannot be re-run is not a baseline.
    let steps = match (&script, prompt) {
        (Some(path), _) => {
            let text = std::fs::read_to_string(path)
                .with_context(|| format!("reading {}", path.display()))?;
            parse_script(&text).with_context(|| path.display().to_string())?
        }
        (None, Some(prompt)) => vec![Step::Prompt(prompt)],
        (None, None) => vec![Step::Prompt(std::io::read_to_string(std::io::stdin())?)],
    };

    let (backend, resolved) = destination(ModelArgs {
        provider: provider.as_deref(),
        backend,
        model: model.as_deref(),
        ollama_url: ollama_url.as_deref(),
        openai_url: openai_url.as_deref(),
        anthropic_url: anthropic_url.as_deref(),
        api_key_file: api_key_file.as_deref(),
        tool_calls,
        context_limit,
        mock_delay_ms,
        mock_replies,
        mock_cycle,
        holding: false,
    })?;
    // Held until the run ends: dropping it stops the server it started.
    let (_engine, backend, resolved) = engine_for(backend, resolved).await?;
    let resolved = with_server_window(resolved, backend.as_ref()).await;
    // The file's `max-tool-steps`, where the flag did not say.
    let agency = match (sandbox_args.max_tool_steps, resolved.max_tool_steps) {
        (None, Some(steps)) => {
            let mut agency = agency;
            agency.limits = agency.limits.with_max_steps(steps);
            agency
        }
        _ => agency,
    };
    let model = resolved.model.clone();
    let context_limit = resolved.context_limit;
    let (counter, warning) = counter_for(&model, tokenizer.as_deref())?;
    if let Some(warning) = &warning {
        eprintln!("warning: {warning}");
    }

    let machine = machine_resend();
    let budget = budget_under(
        Budget::new(context_limit, reserve, evict.policy(low_water)),
        resend_rules(
            machine,
            repeat_asked(repeat_once, no_repeat_once),
            prune_behind,
            prune_results,
        ),
    )
    .folding(fold_rule(machine, fold_behind));
    let started_at = now_ms();
    let recorder = match &record {
        Some(path) => Some(std::sync::Arc::new(
            Recorder::create(
                path,
                backend.name(),
                &model,
                budget,
                counter.id(),
                // A one-shot names no posture: its policy file is the flag it
                // was given, and the three facts are what that resolved to.
                Some(agency.posture(None)),
                // `luu chat` has no `Authority::Draft` to narrow — every job a
                // script opens is pre-approved by the script itself — so
                // there is nothing here to tell a model about. See
                // `RECORD/2026-09-22.an-authority-a-model-is-told.completed.md`.
                &crate::provider::AuthorityNotes::default(),
                resolved.tool_calls,
                &arm,
                started_at,
            )
            .await?,
        )),
        None => None,
    };

    // The history the turns accumulate into. One turn and it stays empty; the
    // selection still runs either way, because a `chat` that assembled its
    // prompt differently from `serve` would be measuring something the server
    // never sends.
    // The map is built once, before the first turn: it is the last block of the
    // cached prefix, and a block that is rebuilt mid-session is not a prefix.
    // What that costs — an agent that edits a file then carries the outline it
    // had — is named in `RECORD/2026-08-31.the-repo-map.completed.md`.
    let map = RepoMap::build_with(
        agency.sandbox.as_ref(),
        map_tokens,
        counter.as_ref(),
        order_of(map_rank, map_in_degree),
        fill_of(map_non_greedy),
    );
    if !map.is_empty() {
        println!(
            "== repository map: {} file(s), {} left out, {} of {map_tokens} tokens",
            map.files.len(),
            map.left_out,
            map.tokens,
        );
    }
    let tool_calls = resolved.tool_calls;
    let mut context = agency
        .with_tools(
            AgentContext::new(arm.system.as_deref().unwrap_or(SYSTEM)),
            tool_calls,
        )
        .with_map(map.render());
    // Built once, before the first turn — a constraint compiled per call
    // would cost the compile every turn for a value that is the same every
    // time. `constrain_caveat` is asked here too, once, so a run that sent
    // one is told what the backend could not promise about it before
    // anything is measured, the same rule the window caveat set.
    let built = constrain
        .map(|kind| kind.build(&agency.tools))
        .transpose()?;
    if let Some(built) = &built
        && let Some(caveat) = backend.constrain_caveat(built)
    {
        eprintln!("note: {caveat}");
    }
    // And the sampling it pinned, where the destination has nowhere to put
    // it: a header saying `seed: 42` over a run that sent none is two runs
    // looking alike that were not.
    if let Some(caveat) = backend.sampling_caveat(temperature, seed) {
        eprintln!("note: {caveat}");
    }
    // The two arms diverge here. `Grammar` is honestly a first-attempt
    // constraint — prose stays reachable through the alternation — so it is
    // sent on every step below, unchanged from before. `Schema` has no
    // "just answer" branch (`Tools::call_schema`'s own doc), so it is never
    // the per-step constraint; it is offered to `run_agent_turn` as a
    // `SchemaRetry`, spent only on a reply that drifted. See
    // `RECORD/2026-09-06.a-grammar-for-tool-calls.completed.md`.
    let (constraint, schema_retry) = match (constrain, built) {
        (Some(ConstrainKind::Grammar), Some(grammar)) => (Some(grammar), None),
        (Some(ConstrainKind::Schema), Some(Constraint::Schema(schema))) => (
            None,
            Some(SchemaRetry {
                schema,
                tool_names: agency.tools.names().collect(),
            }),
        ),
        _ => (None, None),
    };
    // Shared with the printer task, because the tool round trips are announced
    // there and they belong in the same chain as the turns: two trackers would
    // measure one session against two different pasts.
    let prefix = std::sync::Arc::new(std::sync::Mutex::new(PrefixTracker::default()));
    let mut failed = false;

    let multi = steps
        .iter()
        .filter(|step| matches!(step, Step::Prompt(_)))
        .count()
        > 1;
    let mut turn: agent_core::protocol::TurnId = 0;

    // Waiting to be fused into the next prompt, then gone: a fragment belongs
    // to one turn and is stored with it. The flags are read before the first
    // step, so `--fragment` and a one-shot prompt behave like a script that
    // opens with `## fragment:`.
    let mut attached: Vec<Fragment> = fragments
        .iter()
        .map(|spec| load_fragment(agency.sandbox.as_ref(), spec))
        .collect::<Result<_>>()?;

    // One walk of the tree, re-stamped by every turn. The sentence that used to
    // be here — "the tree does not change between two turns of one run" — is
    // false the moment a turn calls `edit_file`, and the cost of it being false
    // is not a missing file: the walk's line numbers go stale while the paths
    // stay valid, so the selector hands the next turn the *wrong lines* of the
    // right file. `rewalk_sources` re-parses only what moved.
    let mut walked = match select_tokens > 0 {
        true => Some(agent_core::repo_map::walk_sources(agency.sandbox.as_ref())),
        false => None,
    };

    // The live task's own sandbox, from `## task:` to `## close`. A script's
    // written plan is its approval, so it narrows exactly as a plan approved at
    // the gate does: what the task may touch is what the plan named.
    let mut narrowed: Option<std::sync::Arc<agent_core::sandbox::Sandbox>> = None;

    for step in &steps {
        // The task lifecycle happens between turns, and every part of it is
        // recorded: a run that cannot say what it was allowed to do is not a
        // baseline either.
        let prompt = match step {
            Step::OpenJob { objective, plan } => {
                // The confirmation, as a check rather than a question. A plan
                // that asks for what the sandbox does not grant does not run —
                // the alternative is discovering it as a denial four turns in.
                let unmet = plan.unmet(agency.gate_sandbox(&plan.commands).as_ref());
                if !unmet.is_empty() {
                    anyhow::bail!(
                        "job `{objective}` asks for what the sandbox does not grant:\n  {}",
                        unmet.join("\n  "),
                    );
                }
                // `luu chat` has no gate, so it has no approver either: the
                // policy file is its standing approval and the operator who
                // ran the command is who that was. See the open question in
                // `RECORD/2026-09-04.signed-approvals.completed.md`.
                //
                // One call and not two, because approving *is* opening: a
                // script's `## task:` closes whatever draft its earlier prompts
                // opened and starts the job the directive describes, which is
                // the same transition the gate makes.
                let approved = context.approve_plan(
                    objective.clone(),
                    plan.clone(),
                    plan.clone(),
                    PlanSource::Written,
                    ApprovedBy::Operator,
                    counter.as_ref(),
                );
                let id = approved.job;
                narrowed = Some(std::sync::Arc::new(
                    plan.narrow(agency.gate_sandbox(&plan.commands).as_ref(), id)
                        .with_context(|| format!("resolving the plan of job `{objective}`"))?,
                ));
                if let Some(recorder) = &recorder {
                    recorder.write(&Event::Protocol(ServerMessage::PlanProposed {
                        objective: objective.clone(),
                        plan: plan.clone(),
                        // No planning call happened: a script carries its plan,
                        // which is an approval written down in advance.
                        source: Some(PlanSource::Written),
                    }));
                    if let Some((draft, summary)) = &approved.folded {
                        recorder.write(&Event::Protocol(ServerMessage::JobClosed {
                            job: *draft,
                            summary: summary.clone(),
                            by: Some(ClosedBy::User),
                            replaced: context.replaced_by(*draft),
                        }));
                    }
                    recorder.write(&Event::Protocol(ServerMessage::JobApproved {
                        job: id,
                        from: approved.folded.as_ref().map(|(draft, _)| *draft),
                        objective: objective.clone(),
                        plan: plan.clone(),
                        approved_by: Some(ApprovedBy::Operator),
                    }));
                }
                println!("\n== job {id} approved: {objective}");
                print!("{}", plan.describe());
                continue;
            }
            Step::CloseJob => {
                // The parser guarantees a job is open here.
                let Some(id) = context.live_job() else {
                    unreachable!("`## close` with no job open is refused when the script is read")
                };
                let summary = context.close_job(id, counter.as_ref()).unwrap_or_default();
                // Outside a job the policy file is the whole answer again.
                narrowed = None;
                if let Some(recorder) = &recorder {
                    recorder.write(&Event::Protocol(ServerMessage::JobClosed {
                        job: id,
                        summary: summary.clone(),
                        // `## close` is a person's instruction written down in
                        // advance, which is the same authority typed later.
                        by: Some(ClosedBy::User),
                        replaced: context.replaced_by(id),
                    }));
                }
                println!("\n== job {id} closed; its turns are now sent as:");
                for line in summary.lines() {
                    println!("   {line}");
                }
                continue;
            }
            Step::Fragment(spec) => {
                // Through the sandbox that holds *now*: a path `read_file`
                // would refuse must not become readable by spelling it in a
                // directive, and inside a job it is the plan that refuses.
                let sandbox = narrowed.clone().unwrap_or_else(|| agency.sandbox.clone());
                let fragment = load_fragment(sandbox.as_ref(), spec)?;
                println!(
                    "\n== fragment {} — {} bytes into the next prompt",
                    fragment.path,
                    fragment.text.len()
                );
                attached.push(fragment);
                continue;
            }
            Step::Prompt(prompt) => prompt,
        };

        turn += 1;
        let job = context.live_job();
        // Taken, not copied: these fragments are this turn's, and the next turn
        // starts with none.
        let mut code = std::mem::take(&mut attached);
        // Where the person's end and the selector's begin. The two are one
        // `Vec<Fragment>` from here on and nothing downstream can take them
        // apart, which is the finding
        // `RECORD/2026-09-19.fragments-by-reference.completed.md` §Two things
        // records — so the boundary is caught here, at the one moment it is
        // still known, and carried on the wire.
        let by_hand = code.len();
        // And the ones nobody typed: what this turn's own text points at, on
        // top of what was attached by hand. The person's `--fragment` goes
        // first and keeps its whole budget — a selector that could crowd out an
        // explicit ask would be answering a question it was not asked.
        if let Some(walked) = &mut walked {
            // Re-stamped first, and through the **agency's** sandbox rather
            // than the live job's: the walk is the run's cache, and refreshing
            // it through a narrow plan would shrink it for every turn after.
            // Off the async thread, like every other filesystem call in a turn,
            // so the deadline above it can still fire.
            let previous = std::mem::take(walked);
            let agency_sandbox = agency.sandbox.clone();
            *walked = match tokio::task::spawn_blocking(move || {
                agent_core::repo_map::rewalk_sources(agency_sandbox.as_ref(), &previous)
            })
            .await
            {
                Ok(rewalked) => rewalked.walked,
                Err(error) => std::panic::resume_unwind(error.into_panic()),
            };
            // The live job's sandbox when there is one: a selection is read
            // through whatever the turn itself may read, so an approved plan
            // narrows what can be chosen exactly as it narrows what can be
            // opened.
            let sandbox = narrowed.clone().unwrap_or_else(|| agency.sandbox.clone());
            let selected = agent_core::select::select(
                walked,
                sandbox.as_ref(),
                prompt,
                select_tokens,
                counter.as_ref(),
                &weights_of(select_docs, select_graph),
            );
            // A selected path the sandbox refuses is a file that is not
            // selected, not a failed run: nobody asked for it by name.
            code.extend(
                selected
                    .specs()
                    .iter()
                    .filter_map(|spec| fragment::load(sandbox.as_ref(), spec).ok()),
            );
        }
        let selection = context.select(prompt, &code, budget, counter.as_ref());

        // Said out loud, not only into the recording: a run that quietly
        // forgets half its history looks exactly like one that answers from all
        // of it, and the difference is the whole subject.
        if let Some(folded) = &selection.folding {
            let turns = folded
                .turns
                .iter()
                .map(|turn| turn.to_string())
                .collect::<Vec<_>>()
                .join(", ");
            println!(
                "\n== compacted turn{} {turns} — {} → {} tokens{}, folded behind to keep the window",
                match folded.turns.len() {
                    1 => "",
                    _ => "s",
                },
                folded.tokens,
                folded.summary_tokens,
                match folded.counter.is_approximate() {
                    true => " (approximate)",
                    false => "",
                },
            );
        }
        if let Some(evicted) = &selection.eviction {
            let turns = evicted
                .turns
                .iter()
                .map(|turn| turn.to_string())
                .collect::<Vec<_>>()
                .join(", ");
            println!(
                "\n== evicted turn{} {turns} — {} tokens{} out of the window, for good",
                match evicted.turns.len() {
                    1 => "",
                    _ => "s",
                },
                evicted.tokens,
                match evicted.counter.is_approximate() {
                    true => " (approximate)",
                    false => "",
                },
            );
        }

        if let Some(recorder) = &recorder {
            recorder.write(&Event::Protocol(ServerMessage::TurnStarted {
                turn,
                prompt: prompt.clone(),
                job,
            }));
            // What it was asked *with*, by reference, straight after what was
            // asked — the two halves of the same question, and the only thing
            // a resume can read again. The order is the order they are fused
            // into the message, so the person's come first.
            if !code.is_empty() {
                recorder.write(&Event::Protocol(ServerMessage::Grounded {
                    turn,
                    spans: grounded_spans(&code, by_hand),
                }));
            }
            // Before the prompt it explains, so a file reads in the order the
            // session happened: the history was cut, then this is what was
            // sent.
            if let Some(folded) = selection.folding.clone() {
                recorder.write(&Event::Protocol(ServerMessage::Compacted {
                    turn,
                    turns: folded.turns,
                    tokens: folded.tokens,
                    summary_tokens: folded.summary_tokens,
                    counter: folded.counter,
                }));
            }
            if let Some(evicted) = selection.eviction.clone() {
                recorder.write(&Event::Protocol(ServerMessage::Evicted {
                    turn,
                    turns: evicted.turns,
                    tokens: evicted.tokens,
                    counter: evicted.counter,
                    policy: evicted.policy,
                }));
            }
            let text = rendered(&selection.messages);
            let tool_specs = context.native_tools().map(str::to_string);
            let reuse = prefix
                .lock()
                .expect("the prefix tracker is never held across an await")
                .measure(turn, &text, counter.as_ref());
            recorder.write(&Event::Trace(TraceMessage::Prompt {
                turn,
                text,
                tool_specs,
            }));
            if let Some(reuse) = reuse {
                recorder.write(&Event::Trace(reuse));
            }
            // What the window took out of the prompt without taking the turn
            // with it. Beside the budget rather than beside the eviction: the
            // buckets are the only other place a reader learns what the prompt
            // was, as opposed to what the session is.
            if let Some(pruned) = selection.pruning.clone() {
                recorder.write(&Event::Trace(TraceMessage::Pruned {
                    turn,
                    turns: pruned.turns,
                    tokens: pruned.tokens,
                    counter: pruned.counter,
                }));
            }
            // Beside the prune it is the counterpart of, and before the
            // divergence, because a render that collapsed spans is what the
            // contradiction below is a contradiction *within*.
            if let Some(repeated) = selection.repeating.clone() {
                recorder.write(&Event::Trace(TraceMessage::Repeated {
                    turn,
                    turns: repeated.turns,
                    asking: repeated.asking,
                    spans: repeated.spans,
                    tokens: repeated.tokens,
                    counter: repeated.counter,
                }));
            }
            // One line per path, for the reason `serve` emits them the same
            // way: each is its own finding.
            for one in selection.diverged.clone() {
                recorder.write(&Event::Trace(TraceMessage::Diverged {
                    turn,
                    path: one.path,
                    turns: one.turns,
                    asking: one.asking,
                    bodies: one.bodies,
                }));
            }
            for one in selection.superseded.clone() {
                recorder.write(&Event::Trace(TraceMessage::Superseded {
                    turn,
                    path: one.path,
                    turns: one.turns,
                    spans: one.spans,
                    tokens: one.tokens,
                    counter: one.counter,
                }));
            }
            // Before the call, not after: this is what we decided to send, and
            // a cancelled turn has it too.
            recorder.write(&Event::Trace(TraceMessage::Budget {
                turn,
                limit: selection.limit,
                counter: selection.counter.clone(),
                buckets: selection.buckets.clone(),
            }));
        }

        let request = CompletionRequest {
            tools: agency.specs(tool_calls),
            model: model.clone(),
            messages: selection.messages,
            // The window we budgeted against, sent so the server serves it.
            // Budgeting 8k against a server truncating to 4k measures a prompt
            // the model never saw, and nothing in the recording would say so.
            context_limit: budget.limit,
            temperature,
            seed,
            constraint: constraint.clone(),
        };

        let (stop, cancel) = watch::channel(false);
        if let Some(ms) = cancel_after_ms {
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(ms)).await;
                let _ = stop.send(true);
            });
        }

        let (tx, mut rx) = mpsc::channel::<TurnEvent>(256);
        let printer = {
            let recorder = recorder.clone();
            let prompt = prompt.clone();
            let prefix = prefix.clone();
            let counter = counter.clone();
            tokio::spawn(async move {
                let mut out = stdout();
                if multi {
                    // A transcript of a scripted run is unreadable without the
                    // questions in it.
                    let _ = out.write_all(format!("\n> {prompt}\n\n").as_bytes()).await;
                }
                while let Some(event) = rx.recv().await {
                    // A model call is not a protocol message: it explains the
                    // agent rather than driving it. Measured into the same
                    // chain as the turns, from the second call on — the first
                    // is the turn's own prompt and is already in it — and a
                    // schema retry counts too, even at `step == 1`: it is a
                    // second call the tracker's own chain has not seen yet,
                    // and skipping it is the gap named in
                    // `RECORD/2026-09-06.a-grammar-for-tool-calls.completed.md`'s
                    // "the tool-call probe's own instrument cannot see a
                    // retry".
                    if let TurnEvent::ModelCall {
                        step,
                        messages,
                        retry,
                    } = &event
                    {
                        if let (Some(recorder), true) = (recorder.as_ref(), *step > 1 || *retry) {
                            let text = rendered(messages);
                            let mut tracker = prefix
                                .lock()
                                .expect("the prefix tracker is never held across an await");
                            if let Some(TraceMessage::PrefixReuse {
                                shared_bytes,
                                shared_tokens,
                                prompt_tokens,
                                ..
                            }) = tracker.measure(turn, &text, counter.as_ref())
                            {
                                recorder.write(&Event::Trace(TraceMessage::StepCall {
                                    turn,
                                    step: *step,
                                    text,
                                    prompt_tokens,
                                    shared_bytes,
                                    shared_tokens,
                                }));
                            }
                        }
                        continue;
                    }
                    if let Some(recorder) = recorder.as_ref()
                        && let Some(message) = ServerMessage::from_turn_event(turn, event.clone())
                    {
                        recorder.write(&Event::Protocol(message));
                    }
                    match event {
                        // Written and flushed per token on purpose: this is the
                        // CLI's whole job at this stage — showing that
                        // generation streams.
                        TurnEvent::Token(text) => {
                            let _ = out.write_all(text.as_bytes()).await;
                            let _ = out.flush().await;
                        }
                        TurnEvent::ToolCall { step, index, call } => {
                            let arguments = serde_json::to_string(&call.arguments)
                                .unwrap_or_else(|_| "{}".into());
                            let _ = out
                                .write_all(
                                    format!(
                                        "\n\n  [{}{}] → {} {arguments}\n",
                                        step,
                                        if index > 1 {
                                            format!(".{index}")
                                        } else {
                                            String::new()
                                        },
                                        call.name
                                    )
                                    .as_bytes(),
                                )
                                .await;
                            let _ = out.flush().await;
                        }
                        TurnEvent::ToolResult { step, outcome } => {
                            // The verdict is on the line, always. "The agent
                            // ran a command" and "the kernel held the command
                            // it ran" are different facts.
                            let verdict = &outcome.outcome.verdict;
                            // The rule is printed once. On a denial the error
                            // is the rule with a word in front of it, and
                            // saying it twice reads as two findings.
                            let status = match (verdict.allowed, &outcome.outcome.error) {
                                (false, _) => "denied",
                                (true, Some(error)) => error.as_str(),
                                (true, None) => "ok",
                            };
                            let _ = out
                                .write_all(
                                    format!(
                                        "  [{}{}] ← {status} · {} · held by {} · {} ms\n\n",
                                        step,
                                        if outcome.index > 1 {
                                            format!(".{}", outcome.index)
                                        } else {
                                            String::new()
                                        },
                                        verdict.rule,
                                        verdict.enforced_by,
                                        outcome.duration_ms,
                                    )
                                    .as_bytes(),
                                )
                                .await;
                            let _ = out.flush().await;
                        }
                        TurnEvent::Ended { reason, usage } => {
                            let _ = out.write_all(b"\n").await;
                            let counts = match usage {
                                Some(u) => format!(
                                    "{} prompt / {} completion",
                                    u.prompt_tokens, u.completion_tokens
                                ),
                                None => "usage unknown".to_string(),
                            };
                            let reason = match reason {
                                EndReason::Stop => "stop",
                                EndReason::Length => "length",
                                EndReason::Other => "other",
                                EndReason::ToolLimit => "tool limit reached",
                                EndReason::Cancelled => "cancelled",
                            };
                            let _ = out
                                .write_all(format!("\n[{reason}] {counts}\n").as_bytes())
                                .await;
                            let _ = out.flush().await;
                        }
                        TurnEvent::Failed(error) => {
                            let _ = out
                                .write_all(format!("\n\n[failed] {error}\n").as_bytes())
                                .await;
                            let _ = out.flush().await;
                        }
                        // Handled above, before the protocol conversion: it is
                        // not a protocol message and it is not printed.
                        TurnEvent::ModelCall { .. } => {}
                        // `chat` passes no asker, so the loop never holds a
                        // call here.
                        TurnEvent::CallHeld { .. } => {}
                        // Nor an extender: nothing reaches its tool limit
                        // asking.
                        TurnEvent::LimitReached { .. } | TurnEvent::LimitExtended { .. } => {}
                        // Loud, the way a known-incompatible backend's caveat
                        // is at startup — on stderr rather than into the
                        // transcript `out` carries, so a run compared against
                        // one made before this existed is not diffing a note
                        // neither one asked for.
                        TurnEvent::ConstraintRefused { error } => {
                            eprintln!("note: a constrained retry was refused: {error}");
                        }
                    }
                }
            })
        };

        // Inside a task, the plan it was approved with; outside one, the policy
        // file. Never both.
        let sandbox = narrowed.clone().unwrap_or_else(|| agency.sandbox.clone());
        let outcome = run_agent_turn(
            backend.as_ref(),
            request,
            agency.executor(),
            sandbox.as_ref(),
            agency.limits,
            schema_retry.as_ref(),
            // `chat` has no floor and no gate: the policy file is its
            // standing approval, so there is nothing a person could add.
            None,
            // And nobody to ask at the tool limit: the turn ends on it.
            None,
            tx,
            cancel,
        )
        .await;
        let _ = printer.await;

        // A cancelled turn keeps its partial answer: it happened, and the next
        // turn was asked in its light. A turn that produced nothing is not
        // remembered — an empty assistant message is not a thing that happened.
        if !outcome.text.is_empty() || !outcome.steps.is_empty() {
            context.push_turn_with_steps(
                turn,
                prompt.clone(),
                outcome.text,
                code,
                outcome.steps,
                counter.as_ref(),
            );
        }

        // A script does not push on through a broken backend: the remaining
        // turns would all fail the same way and bury the first, real error.
        if outcome.error.is_some() {
            failed = true;
            break;
        }
    }

    // Let the recorder task drain before the process exits.
    tokio::time::sleep(Duration::from_millis(50)).await;

    if failed {
        std::process::exit(1);
    }
    Ok(())
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_setup_link_is_a_qr_code_of_half_blocks_in_black_on_white() {
        let link = "https://luu.example.com/?setup=64ecac26b49ff5cf432f3d2aef78b546a824cbcb6746014642f2d8c4936eed0a";
        let lines = super::qr_lines(link).expect("a QR code");
        let width = qrcode::QrCode::new(link.as_bytes()).unwrap().width() + 4;
        // Two modules a line, the quiet zone included.
        assert_eq!(lines.len(), width.div_ceil(2));
        for line in &lines {
            // Its own colours whatever the terminal's, and nothing else drawn.
            assert!(
                line.starts_with("\x1b[30;47m") && line.ends_with("\x1b[0m"),
                "{line:?}"
            );
            let body = &line["\x1b[30;47m".len()..line.len() - "\x1b[0m".len()];
            assert_eq!(body.chars().count(), width);
            assert!(
                body.chars().all(|c| matches!(c, ' ' | '▀' | '▄' | '█')),
                "{body:?}"
            );
        }
        // The quiet zone: the first line is light all the way across.
        assert!(lines[0].contains(&" ".repeat(width)));
    }

    use std::path::{Path, PathBuf};

    use super::*;

    /// The machine's table, the run's flags, and which wins.
    ///
    /// One-way for `prune` and `results`, both ways for `repeat`, and the
    /// difference is which defaults have moved: a `bool` flag can only turn a
    /// rule on, so for the two that are still off *not given* and *given off*
    /// arrive as the same `false`. `repeat` got `--no-repeat-once` when its
    /// default flipped, because otherwise the flip would have made `always`
    /// unreachable from a command line. The test pins all of it — including the
    /// half that is a limitation rather than a feature — because a precedence
    /// nobody wrote down is one somebody discovers by being surprised.
    /// A place is described without being built, and a runtime this machine
    /// does not have is named rather than offered. And `serve` reads no
    /// policy file.
    #[test]
    fn a_place_says_where_it_would_run_without_starting_anything() {
        #[derive(clap::Parser)]
        struct Line {
            #[command(flatten)]
            sandbox: SandboxArgs,
        }
        use clap::Parser;
        let args = Line::parse_from(["luu"]).sandbox;
        let own = args.describe_place(None, None);
        assert_eq!(own.runtime, "host");
        assert_eq!(own.missing, None, "{own:?}");
        args.refuse_a_policy_file().expect("none was named");

        // Apple's runtime: on no Linux runner and not on this Mac, so absent
        // wherever this runs today.
        let apple = policies::Policies::default()
            .compose(
                &policies::Place {
                    runtime: Runtime::Container,
                    image: Some("luu-worker:dev".into()),
                    image_paths: Vec::new(),
                },
                None,
                None,
                None,
            )
            .expect("composes");
        let there = args.describe_place(Some(&apple), None);
        assert_eq!(there.runtime, "container");
        assert_eq!(there.image.as_deref(), Some("luu-worker:dev"));
        if agent_core::worker::which("container").is_none() {
            assert!(
                there
                    .missing
                    .as_deref()
                    .unwrap_or("")
                    .contains("not installed"),
                "{there:?}"
            );
        }

        // The image `serve` was started on is its flags', and nothing else's.
        let started =
            Line::parse_from(["luu", "--worker", "docker", "--worker-image", "x:1"]).sandbox;
        assert_eq!(
            started.describe_place(None, None).image.as_deref(),
            Some("x:1")
        );

        let filed = Line::parse_from(["luu", "--sandbox", "luu.toml"]).sandbox;
        let refused = filed.refuse_a_policy_file().expect_err("refused");
        assert!(
            refused.to_string().contains("reads no policy file"),
            "{refused}"
        );
    }

    #[test]
    fn a_flag_beats_the_file_and_only_repeat_can_be_turned_off_again() {
        let table = |repeat, prune, results| crate::provider::Resend {
            repeat,
            prune,
            results,
            fold: None,
        };
        let says_nothing = table(None, None, None);

        // No file and no flags: the defaults as they stand after 2026-09-19 —
        // rule A on because it is the one that has been measured against a
        // model, B and C off because they have not.
        assert_eq!(
            resend_rules(says_nothing, None, false, false),
            (Repeat::Once, Prune::Never, Results::Kept),
        );

        // The file alone decides where no flag was typed.
        assert_eq!(
            resend_rules(
                table(Some(Repeat::Always), Some(Prune::Behind), None),
                None,
                false,
                false,
            ),
            (Repeat::Always, Prune::Behind, Results::Kept),
            "an unnamed key is the code's default, not the file's silence read as off",
        );

        // A flag wins over a file that says otherwise, in both directions for
        // the rule that has a flag in both directions.
        assert_eq!(
            resend_rules(
                table(Some(Repeat::Always), None, None),
                Some(true),
                false,
                false
            )
            .0,
            Repeat::Once,
            "a flag typed at the run is more specific than a machine's default",
        );
        assert_eq!(
            resend_rules(
                table(Some(Repeat::Once), None, None),
                Some(false),
                false,
                false
            )
            .0,
            Repeat::Always,
            "--no-repeat-once is the way back, and a file saying `once` does not outrank it",
        );
        assert_eq!(
            resend_rules(says_nothing, Some(false), false, false).0,
            Repeat::Always,
            "and it reaches past the code's own default, which is the case it exists for",
        );

        // And the half that is still a limitation: B and C have no flag that
        // says off, so a file that turns one of them on is the end of it.
        assert_eq!(
            resend_rules(table(None, Some(Prune::Behind), None), None, false, false).1,
            Prune::Behind,
            "nothing on the command line spells off for this one, so this is what it does",
        );
    }

    /// The two flags as one answer, including the arm clap makes unreachable.
    #[test]
    fn neither_flag_is_the_only_way_to_ask_the_file() {
        assert_eq!(repeat_asked(false, false), None, "the file gets asked");
        assert_eq!(repeat_asked(true, false), Some(true));
        assert_eq!(repeat_asked(false, true), Some(false));
        assert_eq!(
            repeat_asked(true, true),
            Some(false),
            "`conflicts_with` makes this a parse error; if it ever stops being \
             one, the flag that says off is the one a person typed on purpose",
        );
    }

    /// The default itself, pinned so that moving it again is a diff somebody
    /// reads rather than a number that drifts.
    ///
    /// `RECORD/2026-09-18.the-window-rules-are-a-session-fact.completed.md`
    /// §What it costs asks for exactly this test, and it asks for it because
    /// the decision it pins is **n=1**: one conversation, one 7B, one
    /// quantization, one window, one seed, run once. A second corpus that
    /// contradicts the 2026-09-14 run flips this back, and that is a line in
    /// this file rather than a rediscovery.
    #[test]
    fn a_budget_that_is_asked_nothing_renders_each_span_once() {
        let budget = Budget::new(8192, 512, agent_core::context::Eviction::Turn);
        assert_eq!(budget.repeat, Repeat::Once);
        assert_eq!(budget.prune, Prune::Never, "unmeasured, so off");
        assert_eq!(budget.results, Results::Kept, "unmeasured, so off");
    }

    #[test]
    fn a_script_without_tasks_parses_the_way_it_always_did() {
        let steps = parse_script("# a comment\n\nfirst question\nsecond question\n").unwrap();
        assert_eq!(
            steps,
            vec![
                Step::Prompt("first question".into()),
                Step::Prompt("second question".into()),
            ]
        );
    }

    #[test]
    fn a_task_carries_its_approved_plan() {
        let steps = parse_script(
            "## task: explain the context manager\n\
             ## step: read the design\n\
             ## file: luu-design.md\n\
             ## command: cargo\n\
             what does it do?\n\
             ## close\n",
        )
        .unwrap();

        assert_eq!(steps.len(), 3);
        let Step::OpenJob { objective, plan } = &steps[0] else {
            panic!("{steps:?}")
        };
        assert_eq!(objective, "explain the context manager");
        assert_eq!(plan.tasks, ["read the design"]);
        assert_eq!(plan.files, ["luu-design.md"]);
        assert_eq!(plan.commands, ["cargo"]);
        assert_eq!(steps[2], Step::CloseJob);
    }

    #[test]
    fn a_job_carries_its_approved_egress() {
        let steps = parse_script(
            "## job: fetch updates\n\
             ## egress: crates.io, *.github.com\n\
             fetch them\n\
             ## close\n",
        )
        .unwrap();

        assert_eq!(steps.len(), 3);
        let Step::OpenJob { plan, .. } = &steps[0] else {
            panic!("{steps:?}")
        };
        assert!(plan.network);
        assert_eq!(plan.egress, ["crates.io", "*.github.com"]);
    }

    #[test]
    fn a_fragment_attaches_to_the_next_prompt_and_is_not_part_of_a_plan() {
        let steps =
            parse_script("## fragment: luu.toml:1-5\n## task: a\n## file: luu.toml\nq\n## close\n")
                .unwrap();
        assert_eq!(
            steps[0],
            Step::Fragment("luu.toml:1-5".into()),
            "it stands on its own: grounding for a turn, not a path the plan declares",
        );
        let Step::OpenJob { plan, .. } = &steps[1] else {
            panic!("expected the job after it, {steps:?}");
        };
        assert_eq!(plan.files, ["luu.toml"]);

        assert!(
            parse_script("## fragment:\nq\n")
                .unwrap_err()
                .to_string()
                .contains("needs a path")
        );
    }

    /// Every path the scripts in `scripts/tasks/` name, checked against the
    /// tree they name it in.
    ///
    /// `crates/agent-core/src/task.rs` was renamed to `job.rs` in `d70e6d9` and
    /// both grounded scripts kept pointing at it — five of twenty prompts in
    /// each, an error rather than a warning, for four days. Nothing said so
    /// because nothing ran them, and the same failure mode (a corpus that rots
    /// while the tree moves under it) had already produced a stale coverage
    /// table once. The second occurrence is what makes it a test: this runs on
    /// every commit, so a rename breaks the build rather than the next run.
    ///
    /// It parses with `parse_script`, not with a second reader — a guard that
    /// reads the directives differently from the program guards a different
    /// file.
    ///
    /// **A script is checked against the tree it runs against, which is not
    /// always this one.** `edit-reread.txt` edits the files it reads, so it
    /// runs against a copy of `scripts/tasks/edit-reread/` and its paths are
    /// relative to that; a directory beside a script and carrying its name is
    /// that script's tree, and everything else resolves against the repository
    /// root as it always has. The rule is a convention rather than a directive
    /// because it changes only where a path is *looked up*: the script itself
    /// is parsed by `parse_script` like every other, and inventing a `##
    /// project:` the runner would have to ignore would put a line in a corpus
    /// that means nothing at run time.
    #[test]
    fn every_script_names_a_file_that_exists() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let dir = root.join("scripts/tasks");
        let mut checked = 0;
        let mut rooted_elsewhere = 0;

        let mut scripts: Vec<PathBuf> = std::fs::read_dir(&dir)
            .expect("scripts/tasks")
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| path.extension().is_some_and(|ext| ext == "txt"))
            .collect();
        scripts.sort();
        assert!(!scripts.is_empty(), "no scripts found in {}", dir.display());

        for script in &scripts {
            let name = script.file_name().unwrap().to_string_lossy().into_owned();
            let text = std::fs::read_to_string(script).expect(&name);
            let steps = parse_script(&text).unwrap_or_else(|e| panic!("{name}: {e}"));

            // The tree this script's paths are relative to: the directory
            // beside it carrying its own name, or the repository.
            let beside = script.with_extension("");
            let root = if beside.is_dir() {
                rooted_elsewhere += 1;
                beside
            } else {
                root.clone()
            };

            // A `## fragment:` carries a range, and a range past the end is an
            // error at run time — so it is one here too, where it is cheap.
            let fragments = steps.iter().filter_map(|step| match step {
                Step::Fragment(spec) => Some(spec),
                _ => None,
            });
            for spec in fragments {
                let spec = fragment::Spec::parse(spec);
                let path = root.join(&spec.path);
                let body = std::fs::read_to_string(&path)
                    .unwrap_or_else(|e| panic!("{name}: `## fragment: {}` — {e}", spec.source));
                if let Some((start, end)) = spec.lines {
                    let had = body.lines().count();
                    assert!(
                        start <= had,
                        "{name}: `## fragment: {}` starts past the end of a {had}-line file",
                        spec.source,
                    );
                    assert!(
                        end <= had,
                        "{name}: `## fragment: {}` ends past the end of a {had}-line file",
                        spec.source,
                    );
                }
                checked += 1;
            }

            // `## file:` and `## write:` are the plan's, not the prompt's, and
            // a plan naming a path the tree has lost is approved against
            // nothing.
            let plans = steps.iter().filter_map(|step| match step {
                Step::OpenJob { plan, .. } => Some(plan),
                _ => None,
            });
            for plan in plans {
                for declared in plan.files.iter().chain(plan.writes.iter()) {
                    assert!(
                        root.join(declared).exists(),
                        "{name}: the plan declares `{declared}`, which is not in the tree",
                    );
                    checked += 1;
                }
            }
        }

        assert!(
            checked > 0,
            "the scripts named no paths at all — did the directives change?"
        );
        // Without this the convention could be deleted — the directory renamed,
        // the corpus left pointing at it — and every remaining path would
        // resolve against the repository root, where `src/greeting.rs` does not
        // exist, so the failure would at least be loud. What it could *not*
        // catch is the other direction: a script whose tree quietly stops being
        // consulted because nothing here says one ever was.
        assert!(
            rooted_elsewhere > 0,
            "no script has a tree of its own beside it — \
             did `scripts/tasks/edit-reread/` move?"
        );
    }

    #[test]
    fn a_mistyped_directive_is_refused_rather_than_asked_as_a_question() {
        // The one directive whose value is a strictness rather than a grant:
        // the parser takes both spellings and refuses a third.
        let steps = parse_script("## job: build\n## enforcement: kernel\nq\n").unwrap();
        let Step::OpenJob { plan, .. } = &steps[0] else {
            panic!("a job opens the script");
        };
        assert_eq!(
            plan.enforcement,
            Some(agent_core::sandbox::Enforcement::Kernel),
        );
        assert!(
            parse_script("## job: b\n## enforcement: sort-of\nq\n")
                .unwrap_err()
                .to_string()
                .contains("expects kernel or best-effort"),
        );

        let error = parse_script("## task: x\n## fille: y\nq\n").unwrap_err();
        assert!(
            error.to_string().contains("is not a directive"),
            "a typo that becomes a prompt would sit in a baseline unnoticed: {error}",
        );
    }

    #[test]
    fn the_lifecycle_has_to_make_sense_in_the_file() {
        assert!(
            parse_script("## close\nq\n")
                .unwrap_err()
                .to_string()
                .contains("no job open")
        );
        assert!(
            parse_script("## task: a\nq\n## task: b\nq\n")
                .unwrap_err()
                .to_string()
                .contains("still open")
        );
        assert!(
            parse_script("## step: read it\nq\n")
                .unwrap_err()
                .to_string()
                .contains("must follow a `## job:`")
        );
        assert!(
            parse_script("## task: a\nq\n## step: late\n")
                .unwrap_err()
                .to_string()
                .contains("before its first prompt"),
            "a plan cannot grow after a turn it was supposed to authorise",
        );
    }

    #[test]
    fn a_script_of_directives_and_no_questions_is_not_a_script() {
        assert!(
            parse_script("## task: a\n## close\n")
                .unwrap_err()
                .to_string()
                .contains("no prompts")
        );
    }
}
