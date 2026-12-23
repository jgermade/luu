//! What the agent can do, and the one place it is checked.
//!
//! The model never executes anything. It emits a structured request; this
//! module parses it, validates it against the [`Sandbox`], and runs real Rust.
//! Any path where model output reaches a shell or the filesystem without
//! passing that validation is a bug, however convenient.
//!
//! **The definitions live in the cached prefix**, so [`Tools::definitions`] is a
//! wire format: tools sorted by name, schemas serialized through `serde_json`'s
//! sorted maps, nothing interpolated. Reordering the set or re-serializing a
//! schema with different key order costs the whole prompt cache on every call,
//! and nothing fails — it just gets slower.

use std::future::Future;
use std::pin::Pin;

use serde::{Deserialize, Serialize};

use crate::sandbox::{Access, Sandbox, Verdict};

pub mod command;
pub mod fs;
pub mod git;
pub mod install;

pub use command::RunCommand;
pub use fs::{EditFile, ListDir, ReadFile, WriteFile};
pub use git::Git;
pub use install::Install;

/// Tool output is capped rather than pruned. Pruning old results out of the
/// history is a later, measured change; a cap now is the part that is not a
/// strategy — a `cat` of a 2 MB file must not be able to blow the window open.
pub const MAX_OUTPUT_BYTES: usize = 8 * 1024;

/// What the model asked for, whatever syntax it used to ask.
///
/// The type is the interface. How a model expresses a call is a transport
/// detail that differs per backend — a fenced block today, native function
/// calling and a GBNF grammar next — and the loop must not care which.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCall {
    pub name: String,
    #[serde(default)]
    pub arguments: serde_json::Value,
}

/// What a subprocess did, beyond what it printed.
///
/// Every field here existed as a fact and survived as a sentence: the exit code
/// lived for one moment inside `"{program} exited with {code}"`, the two streams
/// were concatenated into one blob under `--- stdout` headers, and the duration
/// was never captured at all. That is fine for something a model reads and
/// nothing else, and it is the wrong shape for everything above it — **a task
/// cannot be closed on an exit code that was never a field**, which is the next
/// rung of the ladder `protocol.rs` describes above `CloseTask`.
///
/// So: the type and the record are structured, and [`ToolOutcome::render`]
/// stays as frugal as it was. A 7B pays for every token of a wrapper it did not
/// need.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandResult {
    /// `None` when a signal ended the child, which is exactly when `signal` is
    /// `Some` — the two together are the whole of `wait`'s answer.
    pub exit_code: Option<i32>,
    /// The signal that ended it, if one did. This is how a run says *which*
    /// limit stopped a child: `SIGXCPU` and `SIGXFSZ` are `[sandbox.limits]`
    /// arriving, and nothing else in the outcome could tell them from a crash.
    pub signal: Option<i32>,
    /// Separately, because a judge that has to re-split one blob on `---
    /// stdout` is parsing a rendering. Capped like `output` is: a recording is
    /// not a place to keep 2 MB of somebody's build log.
    pub stdout: String,
    pub stderr: String,
    /// How long the child ran. Distinct from the step's own duration, which
    /// includes the checks and the process spawn.
    pub duration_ms: u64,
}

impl CommandResult {
    /// How a signal reads, for the one sentence that mentions it.
    ///
    /// Only the signals a limit or a kill produces are named; anything else is
    /// its number, which is honest and does not pretend to a table this does
    /// not need.
    pub fn signal_name(signal: i32) -> String {
        #[cfg(unix)]
        {
            let named = match signal {
                libc::SIGXCPU => Some("SIGXCPU: the cpu-seconds limit"),
                libc::SIGXFSZ => Some("SIGXFSZ: the file-size-mb limit"),
                libc::SIGKILL => Some("SIGKILL"),
                libc::SIGSEGV => Some("SIGSEGV"),
                libc::SIGABRT => Some("SIGABRT"),
                libc::SIGTERM => Some("SIGTERM"),
                _ => None,
            };
            if let Some(named) = named {
                return format!("{named}, signal {signal}");
            }
        }
        format!("signal {signal}")
    }
}

/// What running it produced.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolOutcome {
    pub verdict: Verdict,
    /// What the model gets back. Empty on a denial: the verdict is the answer.
    pub output: String,
    /// The tool ran and failed — a missing file, a non-zero exit. Distinct from
    /// a denial, which never ran, and the model needs to tell them apart to
    /// decide whether trying something else is worth a turn.
    pub error: Option<String>,
    pub truncated: bool,
    /// Present for `run_command` and absent for everything else, which is the
    /// honest shape: an in-process tool has no exit code, and a zero would be
    /// a lie about a fact that does not exist.
    ///
    /// Additive on the wire and in the record — `#[serde(default)]`, absent
    /// means "a recording from before this existed", which is why the format
    /// number did not move.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<CommandResult>,
}

impl ToolOutcome {
    pub fn ok(verdict: Verdict, output: impl Into<String>) -> Self {
        let (output, truncated) = clamp(output.into());
        Self {
            verdict,
            output,
            error: None,
            truncated,
            command: None,
        }
    }

    /// The same, carrying what the subprocess did.
    pub fn from_command(
        verdict: Verdict,
        output: impl Into<String>,
        command: CommandResult,
    ) -> Self {
        Self {
            command: Some(command),
            ..Self::ok(verdict, output)
        }
    }

    pub fn failed(verdict: Verdict, error: impl Into<String>) -> Self {
        Self {
            verdict,
            output: String::new(),
            error: Some(error.into()),
            truncated: false,
            command: None,
        }
    }

    pub fn denied(verdict: Verdict) -> Self {
        let error = format!("denied: {}", verdict.rule);
        Self {
            verdict,
            output: String::new(),
            error: Some(error),
            truncated: false,
            command: None,
        }
    }

    /// Whether `other` told the model the same thing. The clock on a command is
    /// left out: it differs every time and the model never sees it.
    pub fn says_the_same(&self, other: &Self) -> bool {
        self.output == other.output
            && self.error == other.error
            && self.verdict.allowed == other.verdict.allowed
    }

    /// Adds the line an identical call earns: `times` in a row, this one
    /// counted. In the output, so what the model read is what the history
    /// resends, the recording keeps and the page shows.
    pub fn remind(&mut self, name: &str, times: u32) {
        if !self.output.is_empty() && !self.output.ends_with('\n') {
            self.output.push('\n');
        }
        self.output.push_str(&format!(
            "[{name}] the same call and the same result, {times} times in a row: \
             do something else, or answer"
        ));
    }

    /// How the result is rendered back into the conversation.
    ///
    /// Plain text and not JSON: a 7B pays for every token of a wrapper it did
    /// not need, and this one is read, never parsed.
    pub fn render(&self, name: &str) -> String {
        let mut text = match &self.error {
            Some(error) => format!("[{name}] {error}"),
            None => format!("[{name}] ok"),
        };
        if !self.output.is_empty() {
            text.push('\n');
            text.push_str(&self.output);
        }
        if self.truncated {
            text.push_str(&format!(
                "\n[{name}] output cut at {MAX_OUTPUT_BYTES} bytes"
            ));
        }
        text
    }
}

/// Cuts at a character boundary, so the result is still a string.
pub(crate) fn clamp(mut text: String) -> (String, bool) {
    if text.len() <= MAX_OUTPUT_BYTES {
        return (text, false);
    }
    let mut end = MAX_OUTPUT_BYTES;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
    (text, true)
}

/// One call and what came back, as it is kept in the history.
///
/// `text` is the assistant's own words verbatim rather than a re-rendering of
/// `call`: it is what goes back into the prompt, and a prompt whose earlier
/// turns are regenerated rather than replayed is a different prompt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolStep {
    pub text: String,
    pub call: ToolCall,
    /// Which call of its reply this is, counting from 1. A reply that carried
    /// one call is index 1, which is every step recorded before a reply could
    /// carry more than one — so the field is absent in the wire and in the
    /// store for them, and a step read from either is the first call. See
    /// `RECORD/2026-10-25.more-than-one-call-in-a-reply.completed.md`.
    #[serde(default = "one", skip_serializing_if = "is_one")]
    pub index: u32,
    pub outcome: ToolOutcome,
    pub duration_ms: u64,
    /// What a person answered when the floor refused this call and the policy
    /// file would have allowed it: `true` for *allow once*, `false` for *deny*.
    /// `None` when nobody was asked, which is every call that was not refused
    /// that way and every step recorded before asking existed. See
    /// `RECORD/2026-10-02.a-refused-write-asks.completed.md`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asked: Option<bool>,
    /// What let it through when a person's yes did: this call, or the session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant: Option<crate::protocol::GrantScope>,
}

impl ToolStep {
    /// The user-side message the result is fused into.
    pub fn result_text(&self) -> String {
        self.outcome.render(&self.call.name)
    }
}

fn one() -> u32 {
    1
}

fn is_one(index: &u32) -> bool {
    *index == 1
}

/// Whether `sandbox` would let `call` write the one path it names — the pure
/// check that decides if a refused call is worth putting to a person.
///
/// `write_file` and `edit_file` and nothing else. Both check the path before
/// touching anything, which is what makes running one again after a refusal
/// sound. `run_command` never qualifies: the floor keeps the session's commands,
/// so it refuses a command's writes at a syscall, where there is no call left
/// to pause.
pub fn writes_one_path(call: &ToolCall, sandbox: &Sandbox) -> bool {
    matches!(call.name.as_str(), "write_file" | "edit_file")
        && call
            .arguments
            .get("path")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|path| {
                sandbox
                    .check_path(std::path::Path::new(path), Access::ReadWrite)
                    .verdict
                    .allowed
            })
}

pub type ToolFuture<'a> = Pin<Box<dyn Future<Output = ToolOutcome> + Send + 'a>>;

/// One thing the agent can do.
///
/// Object-safe on purpose — the registry holds `dyn Tool`, so adding a tool
/// never reaches the loop. `Pin<Box<dyn Future>>` rather than an `async fn`
/// for the same reason [`crate::backend::Backend`] returns a boxed stream.
pub trait Tool: Send + Sync {
    fn name(&self) -> &'static str;
    /// One line, in the prompt, paid for on every call. Write it that way.
    fn description(&self) -> &'static str;
    /// JSON Schema for the arguments.
    fn parameters(&self) -> serde_json::Value;
    /// Runs it. Every implementation asks the sandbox first; there is no path
    /// through here that does not.
    fn run<'a>(&'a self, arguments: &'a serde_json::Value, sandbox: &'a Sandbox) -> ToolFuture<'a>;
}

/// The tool set, and its rendering into the stable prefix.
pub struct Tools {
    tools: Vec<Box<dyn Tool>>,
    /// Descriptions sent in place of a tool's own, by tool. Empty but for a
    /// run comparing two wordings: see [`Self::describe`].
    described: std::collections::BTreeMap<String, String>,
}

impl Default for Tools {
    fn default() -> Self {
        Self::standard()
    }
}

impl Tools {
    /// Sorted by name at construction, because the order is part of the cached
    /// prefix and the declaration order of a `vec!` is not a contract.
    pub fn new(mut tools: Vec<Box<dyn Tool>>) -> Self {
        tools.sort_by_key(|tool| tool.name());
        Self {
            tools,
            described: Default::default(),
        }
    }

    /// Sends `text` as `name`'s description in place of its own, in both
    /// transports. Refused for a tool that is not in the set: a run under a
    /// misspelt name would be the plain one, called something else.
    pub fn describe(mut self, name: &str, text: impl Into<String>) -> Result<Self, String> {
        if self.get(name).is_none() {
            return Err(format!(
                "there is no tool called `{name}` to describe; the tools are {}",
                self.names().collect::<Vec<_>>().join(", ")
            ));
        }
        self.described.insert(name.to_string(), text.into());
        Ok(self)
    }

    /// What this run says `tool` does.
    fn described<'a>(&'a self, tool: &'a dyn Tool) -> &'a str {
        match self.described.get(tool.name()) {
            Some(text) => text,
            None => tool.description(),
        }
    }

    pub fn standard() -> Self {
        Self::new(vec![
            Box::new(ReadFile),
            Box::new(ListDir),
            Box::new(EditFile),
            Box::new(WriteFile),
            Box::new(RunCommand),
            Box::new(Install),
        ])
    }

    /// This set and one more tool, in its place by name.
    pub fn with(mut self, tool: Box<dyn Tool>) -> Self {
        self.tools.push(tool);
        self.tools.sort_by_key(|tool| tool.name());
        self
    }

    pub fn is_empty(&self) -> bool {
        self.tools.is_empty()
    }

    pub fn names(&self) -> impl Iterator<Item = &'static str> {
        self.tools.iter().map(|tool| tool.name())
    }

    pub fn get(&self, name: &str) -> Option<&dyn Tool> {
        self.tools
            .iter()
            .find(|tool| tool.name() == name)
            .map(AsRef::as_ref)
    }

    /// The tools as the native transport sends them, in the order
    /// [`Self::definitions`] renders them — the same three facts each tool
    /// declares, so there is no second definition of a tool's shape.
    pub fn specs(&self) -> Vec<crate::backend::ToolSpec> {
        self.tools
            .iter()
            .map(|tool| crate::backend::ToolSpec {
                name: tool.name().to_string(),
                description: self.described(tool.as_ref()).to_string(),
                parameters: tool.parameters(),
            })
            .collect()
    }

    /// What the native transport sends in the request's `tools` field, as the
    /// string the context counts in its `tools` bucket. Empty when there are
    /// no tools, like [`Self::definitions`].
    pub fn native_definitions(&self) -> String {
        if self.tools.is_empty() {
            return String::new();
        }
        serde_json::to_string(&crate::backend::native::tools(&self.specs()))
            .expect("a schema built from json! always serializes")
    }

    /// The block appended to the system text. Byte-stable across calls, across
    /// processes, and across the order the tools were declared in.
    pub fn definitions(&self) -> String {
        if self.tools.is_empty() {
            return String::new();
        }

        let mut text = String::from(PREAMBLE);
        for tool in &self.tools {
            text.push_str(&format!(
                "\n{} — {}\n{}\n",
                tool.name(),
                self.described(tool.as_ref()),
                serde_json::to_string(&tool.parameters())
                    .expect("a schema built from json! always serializes"),
            ));
        }
        text
    }

    /// A JSON Schema for exactly one call to exactly one of these tools —
    /// `{"name": "read_file", "arguments": {...}}`, `ToolCall`'s own shape,
    /// as a `oneOf` over every tool's own `parameters()`. No second
    /// definition of a tool's shape, for the reason [`fenced`]'s own comment
    /// gives about two scanners drifting.
    ///
    /// This is the *retry* arm `RECORD/2026-09-06.a-grammar-for-tool-calls.completed.md`
    /// names beside the grammar: sent as a server's `response_format`, every
    /// reply becomes a call — there is no "just answer" branch, unlike
    /// [`crate::grammar::compile`]'s. Sending it on a first attempt would
    /// make every turn a tool call whether or not one was wanted; sending it
    /// on a second attempt, after an unconstrained first one drifted, is the
    /// shape that keeps "just answer" reachable at all.
    pub fn call_schema(&self) -> serde_json::Value {
        let one_of: Vec<serde_json::Value> = self
            .tools
            .iter()
            .map(|tool| {
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "name": {"const": tool.name()},
                        "arguments": tool.parameters(),
                    },
                    "required": ["name", "arguments"],
                })
            })
            .collect();
        serde_json::json!({ "oneOf": one_of })
    }

    /// Runs a call, or says why it did not.
    pub async fn call(&self, call: &ToolCall, sandbox: &Sandbox) -> ToolOutcome {
        match self.get(&call.name) {
            Some(tool) => tool.run(&call.arguments, sandbox).await,
            None => ToolOutcome::denied(Verdict::deny(format!(
                "there is no tool called `{}`; the tools are {}",
                call.name,
                self.names().collect::<Vec<_>>().join(", ")
            ))),
        }
    }
}

/// The instructions, kept next to the rendering they are part of. Every byte
/// here is in the cached prefix and in every prompt.
const PREAMBLE: &str = "\
# Tools

To use one, end your reply with a fenced block and nothing after it:

```tool
{\"name\": \"read_file\", \"arguments\": {\"path\": \"src/main.rs\"}}
```

The result comes back as the next message. One call per reply. When no tool is
needed, answer in plain text and do not emit a block.
";

/// Reads a tool call out of what the model produced.
///
/// The one function that changes when the backend learns native function
/// calling; nothing above it does. It accepts the fenced form the preamble asks
/// for, and a bare JSON object, because a 7B that has never seen a tool API
/// drops the fence about a third of the time and refusing that would be
/// measuring the fence rather than the loop.
///
/// **And a ```` ```json ```` fence**, which is where a model given its own
/// trained tool prompt — the native transport, where the server's template
/// renders the tools — puts the call when it does not write the template's
/// tags: `qwen2.5-coder:7b` did so on every call it made, measured. The bare
/// scan already found the object inside it; naming the fence is what lets the
/// page and the native history treat the block as one unit. See
/// `RECORD/2026-09-30.native-tool-calls.completed.md`.
///
/// **And `<tool_call>…</tool_call>`**, Qwen's own template tag, which a model
/// whose training wins over our preamble writes *as content* when the server
/// did not parse it — a fenced session's ordinary failure. The body is the
/// same envelope, and a body that does not parse is text, not a call. See
/// `RECORD/2026-10-25.the-transport-a-run-resolves.completed.md`.
pub fn parse_call(text: &str) -> Option<ToolCall> {
    split_call(text).map(|(_, call)| call)
}

/// The fences a call may arrive under: ours, then the one a model trained on a
/// native tool prompt writes instead of its template's tags.
pub const CALL_FENCES: [&str; 2] = ["tool", "json"];

/// [`parse_call`], plus what the reply said **before** the call — the prose
/// half of an assistant message whose call the native transport sends as
/// `tool_calls`. Whatever follows the call is not kept: a call ends a reply,
/// and text after it is the model writing its own result
/// ([`CallVerdict::ContinuedPastFence`]), which the history should not tell it
/// was said.
///
/// The call is looked for **outside the thinking** — see [`mask_thinking`] —
/// and the prose is cut from the text as written, thinking included, because
/// what the history says the model wrote is not this function's to change.
pub fn split_call(text: &str) -> Option<(String, ToolCall)> {
    let seen = mask_thinking(text);
    first_call(&seen).map(|(start, _, call)| (text[..start].trim_end().to_string(), call))
}

/// Every call the reply carries, in the order the model wrote them. A reply
/// with one call is the one case [`parse_call`] already knew; a reply with
/// more is a model that asked for two things at once, which is what a native
/// server streams when `tool_calls` is a list and a fenced model drifts into
/// writing two fences. The loop runs the whole list — see
/// `RECORD/2026-10-25.more-than-one-call-in-a-reply.completed.md`.
///
/// The scan is [`first_call`] repeated after each call's end, and it takes the
/// **earliest** of the forms, so the list is the order the model wrote them in
/// — a later fence no longer shadows the tags between it and the previous
/// call. A reply with one call moves by nothing.
pub fn parse_calls(text: &str) -> Vec<ToolCall> {
    scan_calls(text)
        .into_iter()
        .map(|(_, _, call)| call)
        .collect()
}

/// [`parse_calls`], plus what the reply said before the **first** call: the
/// native transport's history rebuild turns one assistant message and its
/// results into one `tool_calls` list, and needs the prose half of the whole
/// reply, not of its first call.
pub fn split_calls(text: &str) -> Option<(String, Vec<ToolCall>)> {
    let found = scan_calls(text);
    let (start, _, _) = *found.first()?;
    Some((
        text[..start].trim_end().to_string(),
        found.into_iter().map(|(_, _, call)| call).collect(),
    ))
}

fn scan_calls(text: &str) -> Vec<(usize, usize, ToolCall)> {
    let seen = mask_thinking(text);
    let mut out = Vec::new();
    let mut at = 0;
    while let Some((start, end, call)) = first_call(&seen[at..]) {
        out.push((at + start, at + end, call));
        at += end;
    }
    out
}

/// The first call in masked text, and where it ends — the **earliest** of the
/// three forms, so a reply that mixes them runs in the order the model wrote
/// them. The old rule was the first fence anywhere, which silently skipped
/// every call between it and the previous one: a reply with four
/// `<tool_call>` blocks before a fenced `run_command` ran the fence and left
/// the four in the prose
/// (`RECORD/2026-10-25.the-transport-a-run-resolves.completed.md`, *Same day —
/// the mixed reply*). A bare object is still a call only when no fence or tag
/// contains it — the span check below — because the scan finds objects inside
/// both.
fn first_call(text: &str) -> Option<(usize, usize, ToolCall)> {
    let candidates = [
        fenced_first(text),
        tagged_span(text),
        bare_object_span(text),
    ];
    candidates
        .into_iter()
        .flatten()
        .filter(|(_, _, call)| !call.name.is_empty())
        .min_by_key(|(start, _, _)| *start)
}

/// What tells a call from data where nothing else does. A web program's reply is
/// full of `{"name": "Exercise"}`, and an object with a name and no `arguments`
/// is that: only our own fence and the template's tag say *call* by themselves.
fn says_arguments(call: &ToolCall) -> bool {
    !call.arguments.is_null()
}

/// The earliest parseable ```` ```tool ```` or ```` ```json ```` block.
fn fenced_first(text: &str) -> Option<(usize, usize, ToolCall)> {
    CALL_FENCES
        .iter()
        .filter_map(|tag| {
            let (open, body, close_end) = fenced_bounds(text, tag)?;
            let call = serde_json::from_str::<ToolCall>(body).ok()?;
            (*tag == "tool" || says_arguments(&call)).then_some((open, close_end, call))
        })
        .min_by_key(|(open, _, _)| *open)
}

/// `<tool_call>…</tool_call>` — the tag Qwen's own template writes, which a
/// model given our fenced preamble reaches for anyway when its training wins.
/// The body is the same `{"name": …}` envelope. A block whose body does not
/// parse is text, not a call, and the scan carries on after it.
fn tagged_span(text: &str) -> Option<(usize, usize, ToolCall)> {
    const OPEN: &str = "<tool_call>";
    const CLOSE: &str = "</tool_call>";
    let mut from = 0;
    while let Some(found) = text[from..].find(OPEN) {
        let start = from + found;
        let body_at = start + OPEN.len();
        let close = text[body_at..].find(CLOSE)?;
        let end = body_at + close + CLOSE.len();
        if let Ok(call) = serde_json::from_str::<ToolCall>(text[body_at..body_at + close].trim()) {
            return Some((start, end, call));
        }
        from = end;
    }
    None
}

const THINK_OPEN: &str = "<think>";
const THINK_CLOSE: &str = "</think>";

/// `text` with its reasoning blanked out: every byte of a thinking span turned
/// into a space, so every offset into the result is an offset into `text`.
///
/// **A call written while thinking is not a call.** Reasoning is where a model
/// tries one out and talks itself out of it, and the reader that finds calls
/// takes the first block anywhere in the text. Three shapes are thinking:
///
/// - `<think>…</think>`;
/// - everything before a `</think>` with no `<think>` ahead of it — a template
///   that opens the block in the prompt, so the reply carries only its end;
/// - a `<think>` never closed, to the end of the text.
///
/// See `RECORD/2026-10-21.a-call-written-while-thinking.completed.md`.
pub fn mask_thinking(text: &str) -> std::borrow::Cow<'_, str> {
    let spans = thinking_spans(text);
    if spans.is_empty() {
        return std::borrow::Cow::Borrowed(text);
    }
    let mut bytes = text.as_bytes().to_vec();
    for span in spans {
        bytes[span].fill(b' ');
    }
    // Each span starts and ends on an ASCII tag or the end of the text, so
    // blanking it whole leaves the rest exactly as it was.
    std::borrow::Cow::Owned(String::from_utf8(bytes).expect("whole spans blanked with ASCII"))
}

/// Where the thinking is in `text`, tags included, in the three shapes
/// [`mask_thinking`] names — which blanks these spans, and the Anthropic
/// backend cuts them, because a reply sent back as text must not carry its
/// reasoning as if it had been said.
pub fn thinking_spans(text: &str) -> Vec<std::ops::Range<usize>> {
    let mut spans = Vec::new();
    if !text.contains(THINK_OPEN) && !text.contains(THINK_CLOSE) {
        return spans;
    }
    let mut at = 0;
    if let Some(close) = text.find(THINK_CLOSE)
        && !text[..close].contains(THINK_OPEN)
    {
        at = close + THINK_CLOSE.len();
        spans.push(0..at);
    }
    while let Some(open) = text[at..].find(THINK_OPEN).map(|found| at + found) {
        let end = text[open..]
            .find(THINK_CLOSE)
            .map_or(text.len(), |found| open + found + THINK_CLOSE.len());
        spans.push(open..end);
        at = end;
    }
    spans
}

/// Where a reply landed against the tool-call format, for a probe that
/// scores one call per prompt. `parse_call` answers *is this a call*;
/// `score_call` answers the four-way question roadmap item 4 asked for and
/// no scanner in this crate counted before — see
/// `RECORD/2026-09-14.the-tool-call-probe.completed.md`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallVerdict {
    /// A call parsed, and nothing followed it.
    Parsed,
    /// A call parsed inside a ```tool fence, and the model kept writing after
    /// the closing fence — the precision run's failure, found by accident:
    /// ~1 700 invented characters of the call's own result, streamed and
    /// stored, because the fenced form has no way to tell a model to stop.
    ContinuedPastFence,
    /// A fenced block tagged with a tool's own name (```write_file) instead
    /// of the format (```tool {"name": "write_file", ...}) — an attempt that
    /// missed the shape, not a decision not to call.
    Drifted,
    /// No call attempted; an ordinary prose answer.
    NoCall,
}

/// Scores one reply. `tool_names` is the tool set the drift check looks for a
/// misnamed fence against — the caller's, because this function has no
/// [`Tools`] of its own and should not need one to be tested.
pub fn score_call(text: &str, tool_names: &[&str]) -> CallVerdict {
    // Scored as `split_call` reads it: a call tried out while thinking is
    // neither a call nor a drift.
    let seen = mask_thinking(text);
    let text: &str = &seen;
    if let Some((_, close_end)) = CALL_FENCES
        .iter()
        .filter_map(|tag| fenced_span(text, tag))
        .find(|(body, _)| {
            serde_json::from_str::<ToolCall>(body)
                .ok()
                .is_some_and(|call: ToolCall| !call.name.is_empty())
        })
    {
        return match text[close_end..].trim().is_empty() {
            true => CallVerdict::Parsed,
            false => CallVerdict::ContinuedPastFence,
        };
    }
    if tool_names.iter().any(|name| fenced(text, name).is_some()) {
        return CallVerdict::Drifted;
    }
    match bare_object(text).is_some_and(|call| !call.name.is_empty()) {
        true => CallVerdict::Parsed,
        false => CallVerdict::NoCall,
    }
}

/// The body of the first ```tool block, if the block is closed. An unclosed one
/// is a call still being generated, and half a call is not a call.
/// The body of the first ```` ```<tag> ```` block, if there is one.
///
/// Shared with [`crate::task::parse_plan`]: a plan and a call are the same
/// transport problem, and two scanners would drift on the same malformed
/// block.
pub(crate) fn fenced<'a>(text: &'a str, tag: &str) -> Option<&'a str> {
    fenced_span(text, tag).map(|(body, _)| body)
}

/// Like [`fenced`], plus the byte offset in `text` right after the closing
/// fence — for a caller that cares what came *after* the block, which
/// `fenced` itself never needs to.
fn fenced_span<'a>(text: &'a str, tag: &str) -> Option<(&'a str, usize)> {
    fenced_bounds(text, tag).map(|(_, body, close_end)| (body, close_end))
}

/// Like [`fenced_span`], plus where the opening fence starts.
fn fenced_bounds<'a>(text: &'a str, tag: &str) -> Option<(usize, &'a str, usize)> {
    let fence = format!("```{tag}");
    let open = text.find(&fence)?;
    let rest = &text[open + fence.len()..];
    let (skipped, body_region) = match rest.strip_prefix('\n') {
        Some(r) => (1, r),
        None => (0, rest),
    };
    let close = body_region.find("```")?;
    let body = body_region[..close].trim();
    let close_end = open + fence.len() + skipped + close + "```".len();
    Some((open, body, close_end))
}

/// The first `{…}` that parses as a call. Scanned from every `{` rather than
/// from the first, because models like to open with prose containing braces.
fn bare_object(text: &str) -> Option<ToolCall> {
    bare_object_span(text).map(|(_, _, call)| call)
}

/// The first `{…}` that parses as a call, and where in the text it starts and
/// ends — the end is what lets [`scan_calls`] carry on after it.
fn bare_object_span(text: &str) -> Option<(usize, usize, ToolCall)> {
    let bytes = text.as_bytes();
    for (start, _) in text
        .char_indices()
        .filter(|(i, c)| *c == '{' && bytes.get(i.wrapping_sub(1)).is_none_or(|b| *b != b'{'))
    {
        let mut stream = serde_json::Deserializer::from_str(&text[start..]).into_iter::<ToolCall>();
        if let Some(Ok(call)) = stream.next()
            && says_arguments(&call)
        {
            return Some((start, start + stream.byte_offset(), call));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fenced_call_parses() {
        let call = parse_call(
            "I will look at the file.\n\n```tool\n{\"name\": \"read_file\", \
             \"arguments\": {\"path\": \"src/main.rs\"}}\n```\n",
        )
        .unwrap();
        assert_eq!(call.name, "read_file");
        assert_eq!(call.arguments["path"], "src/main.rs");
    }

    #[test]
    fn a_call_without_the_fence_still_parses() {
        let call =
            parse_call("Sure. {\"name\":\"list_dir\",\"arguments\":{\"path\":\".\"}}").unwrap();
        assert_eq!(call.name, "list_dir");
    }

    /// An API's answer, shown as an example. Four of these were run as calls, in
    /// a session that wrote a web program.
    #[test]
    fn data_with_a_name_is_not_a_call() {
        for text in [
            "It answers:\n```json\n{\"name\": \"Exercise\", \"streak\": 1}\n```\n",
            "```json\n{\"habits\":[{\"id\":1,\"name\":\"Exercise\"}]}\n```",
            "`curl -d '{\"name\":\"Exercise\"}' localhost:3000/api/habits`",
        ] {
            assert_eq!(parse_call(text), None, "{text}");
        }
        let after = "```json\n{\"name\":\"Exercise\"}\n```\n\
                     ```json\n{\"name\":\"list_dir\",\"arguments\":{}}\n```";
        assert_eq!(parse_call(after).unwrap().name, "list_dir");
        assert!(parse_call("```tool\n{\"name\":\"list_dir\"}\n```").is_some());
    }

    #[test]
    fn prose_with_braces_before_the_call_does_not_stop_it_being_found() {
        let call =
            parse_call("The struct is `Foo { bar }`, so: {\"name\":\"list_dir\",\"arguments\":{}}")
                .unwrap();
        assert_eq!(call.name, "list_dir");
    }

    #[test]
    fn an_unclosed_block_is_not_a_call() {
        // It is a call still being generated. Executing half of one is how a
        // streaming agent runs something nobody asked for.
        assert!(parse_call("```tool\n{\"name\": \"run_command\"").is_none());
    }

    #[test]
    fn plain_prose_is_an_answer_and_not_a_call() {
        assert!(parse_call("The file defines one function, `main`.").is_none());
    }

    #[test]
    fn two_fences_in_one_reply_are_two_calls_in_order() {
        let text = format!("{READ}\nand then\n{RUN}");
        let calls = parse_calls(&text);
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].name, "read_file");
        assert_eq!(calls[1].name, "run_command");
        assert_eq!(
            parse_call(&text).unwrap().name,
            calls[0].name,
            "the first of the list is the one the single reader always found",
        );
    }

    #[test]
    fn a_bare_object_after_a_fence_is_the_second_call() {
        let text = format!("{READ}\nand {{\"name\":\"list_dir\",\"arguments\":{{}}}}");
        let calls = parse_calls(&text);
        assert_eq!(
            calls.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(),
            ["read_file", "list_dir"]
        );
    }

    #[test]
    fn a_call_written_while_thinking_is_still_not_a_call_in_the_list() {
        // The plural scan keeps the singular rule: reasoning is where a model
        // tries a call out, and trying it out is not making it.
        let text = format!("<thinkmaybe {RUN} — no, read first.</think>{READ}");
        let calls = parse_calls(&text);
        assert_eq!(calls.len(), 1, "the drafted call is not in the list");
        assert_eq!(calls[0].name, "read_file");
    }

    #[test]
    fn a_tagged_call_is_a_call() {
        // Qwen's own template writes `<tool_call>`, and a model handed our
        // preamble still reaches for it when its training wins. The server may
        // not have parsed it, so it arrives as content — and it is a call.
        let call = parse_call(
            "<tool_call>\n{\"name\": \"list_dir\", \"arguments\": {\"path\": \".\"}}\n</tool_call>",
        )
        .unwrap();
        assert_eq!(call.name, "list_dir");
    }

    #[test]
    fn a_reply_that_mixes_fences_and_tags_runs_in_text_order() {
        // The bug the order fixes: a ```` ```tool ```` fence later in the reply
        // used to win over the tags before it, so every one of them was
        // skipped — executed nothing, shown as prose.
        let text = format!(
            "{READ}<tool_call>\n{{\"name\": \"list_dir\", \"arguments\": {{}}}}\n</tool_call>\n{RUN}"
        );
        let calls = parse_calls(&text);
        assert_eq!(
            calls.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(),
            ["read_file", "list_dir", "run_command"],
            "the fence is third, not first"
        );
    }

    #[test]
    fn two_results_say_the_same_when_the_model_reads_the_same() {
        let ok = |output: &str| {
            ToolOutcome::ok(
                Verdict::allow("a rule", crate::sandbox::Applied::Process),
                output,
            )
        };
        assert!(ok("a").says_the_same(&ok("a")));
        assert!(!ok("a").says_the_same(&ok("b")), "it changed");
        let failed = ToolOutcome::failed(
            Verdict::allow("a rule", crate::sandbox::Applied::Process),
            "exited with 1",
        );
        assert!(!ok("").says_the_same(&failed));
    }

    /// Both transports, because each renders the descriptions on its own.
    #[test]
    fn a_described_tool_is_sent_under_that_description_and_no_other_is_touched() {
        let plain = Tools::standard();
        let own = plain.get("read_file").unwrap().description();
        let told = Tools::standard().describe("read_file", "Look.").unwrap();
        assert_eq!(
            told.definitions(),
            plain.definitions().replace(own, "Look.")
        );
        assert_eq!(
            told.native_definitions(),
            plain.native_definitions().replace(own, "Look.")
        );
        assert!(Tools::standard().describe("read_fil", "Look.").is_err());
    }

    #[test]
    fn a_malformed_tag_is_text_and_the_scan_carries_on() {
        // A body that lost a quote is what the model wrote; it is not a call,
        // and it must not swallow the call after it.
        let text = format!(
            "<tool_call>\n{{name\": \"read_file\", \"arguments\": {{}}}}\n</tool_call>\n{READ}"
        );
        let calls = parse_calls(&text);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "read_file");
        // And the block stays where it was, as text: the model's own words.
        assert!(split_call(&text).unwrap().0.contains("<tool_call>"));
    }

    const RUN: &str =
        "```tool\n{\"name\": \"run_command\", \"arguments\": {\"argv\": [\"rm\", \"x\"]}}\n```";
    const READ: &str = "```tool\n{\"name\": \"read_file\", \"arguments\": {\"path\": \"a\"}}\n```";

    /// The case this exists for: the model tries a call out while thinking,
    /// rejects it, and makes another. The rejected one is not run.
    #[test]
    fn a_call_written_while_thinking_is_not_the_call() {
        let text = format!("<think>I could {RUN} — no, read first.</think>\nReading.\n{READ}");
        let (prose, call) = split_call(&text).unwrap();
        assert_eq!(call.name, "read_file");
        // The prose is the text as written, thinking included: the history
        // is not this function's to edit.
        assert!(prose.starts_with("<think>I could ```tool"));
        assert!(prose.ends_with("Reading."));
        assert_eq!(score_call(&text, TOOL_NAMES), CallVerdict::Parsed);
    }

    #[test]
    fn thinking_that_only_closes_was_opened_by_the_template() {
        let text = format!("{RUN} is too much.</think>\n{READ}");
        assert_eq!(parse_call(&text).unwrap().name, "read_file");
    }

    #[test]
    fn thinking_never_closed_holds_no_call() {
        assert!(parse_call(&format!("<think>maybe {RUN}")).is_none());
        let bare = "<think>maybe {\"name\":\"list_dir\",\"arguments\":{}}";
        assert!(parse_call(bare).is_none());
        assert_eq!(score_call(bare, TOOL_NAMES), CallVerdict::NoCall);
    }

    #[test]
    fn the_mask_keeps_every_offset_and_touches_nothing_else() {
        let text = "a<think>ñé</think>b</think>c<think>d";
        let masked = mask_thinking(text);
        assert_eq!(masked.len(), text.len());
        // A stray close after a closed block is text: only the first close
        // can mean the template opened it.
        assert_eq!(
            masked.split_whitespace().collect::<Vec<_>>(),
            ["a", "b</think>c"]
        );
        assert!(matches!(
            mask_thinking("no tags"),
            std::borrow::Cow::Borrowed(_)
        ));
    }

    const TOOL_NAMES: &[&str] = &[
        "read_file",
        "list_dir",
        "run_command",
        "write_file",
        "edit_file",
    ];

    #[test]
    fn score_call_parses_a_clean_fenced_call() {
        let text = "looking\n```tool\n{\"name\": \"read_file\", \"arguments\": {\"path\": \"src/main.rs\"}}\n```";
        assert_eq!(score_call(text, TOOL_NAMES), CallVerdict::Parsed);
    }

    #[test]
    fn score_call_parses_a_bare_object_with_no_fence_to_have_continued_past() {
        let text = "Sure. {\"name\":\"list_dir\",\"arguments\":{\"path\":\".\"}}";
        assert_eq!(score_call(text, TOOL_NAMES), CallVerdict::Parsed);
    }

    #[test]
    fn score_call_catches_generation_that_does_not_stop_at_the_fence() {
        // The precision run's failure, reproduced: the block parses, and then
        // the model writes the tool's own result itself.
        let text = "looking\n```tool\n{\"name\": \"read_file\", \"arguments\": {\"path\": \"a.rs\"}}\n```\nThe file defines `run_agent_turn`, which loops until a call...";
        assert_eq!(
            score_call(text, TOOL_NAMES),
            CallVerdict::ContinuedPastFence
        );
    }

    #[test]
    fn score_call_catches_a_call_fenced_under_the_tools_own_name() {
        // The gate probe's own failure: ```write_file instead of
        // ```tool {"name": "write_file", ...}.
        let text = "```write_file\n{\"path\": \"a.rs\", \"content\": \"fn main() {}\"}\n```";
        assert_eq!(score_call(text, TOOL_NAMES), CallVerdict::Drifted);
    }

    #[test]
    fn score_call_is_no_call_for_plain_prose() {
        assert_eq!(
            score_call("The file defines one function, `main`.", TOOL_NAMES),
            CallVerdict::NoCall
        );
    }

    #[test]
    fn the_definitions_are_byte_identical_however_the_set_was_declared() {
        // The cached prefix is a wire format. Two processes that built the same
        // tool set differently must send the same bytes.
        let one = Tools::new(vec![Box::new(ReadFile), Box::new(ListDir)]).definitions();
        let other = Tools::new(vec![Box::new(ListDir), Box::new(ReadFile)]).definitions();
        assert_eq!(one, other);
        assert_eq!(
            one,
            Tools::new(vec![Box::new(ReadFile), Box::new(ListDir)]).definitions()
        );
    }

    #[test]
    fn schema_keys_serialize_in_a_fixed_order() {
        // This is the guard against a transitive dependency turning on
        // `serde_json/preserve_order`: the maps would become insertion-ordered,
        // every schema would render in declaration order, and the only symptom
        // would be a prompt cache that quietly stopped hitting.
        let forwards = serde_json::json!({"a": 1, "b": 2, "c": 3});
        let backwards = serde_json::json!({"c": 3, "b": 2, "a": 1});
        assert_eq!(
            serde_json::to_string(&forwards).unwrap(),
            serde_json::to_string(&backwards).unwrap(),
        );
    }

    #[test]
    fn the_standard_set_lists_every_tool_it_documents() {
        let tools = Tools::standard();
        let definitions = tools.definitions();
        for name in tools.names() {
            assert!(definitions.contains(name), "{name} is not in the prefix");
        }
        assert!(tools.get("no_such_tool").is_none());
    }

    #[test]
    fn output_is_cut_at_a_character_boundary_and_says_so() {
        let outcome = ToolOutcome::ok(
            Verdict::allow("test", crate::sandbox::Applied::Process),
            "ñ".repeat(MAX_OUTPUT_BYTES),
        );
        assert!(outcome.truncated);
        assert!(outcome.output.len() <= MAX_OUTPUT_BYTES);
        assert!(outcome.render("read_file").contains("cut at"));
    }
}
