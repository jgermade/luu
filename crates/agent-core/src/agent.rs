//! The loop: prompt, model, tool, model, answer.
//!
//! ```text
//! prompt ─► model ─► text with a tool call in it?
//!                      │ no  → the turn's answer
//!                      │ yes → parse → check the policy → execute → append → model
//! ```
//!
//! [`run_turn`] is the model half and this is the loop around it, rather than
//! one function doing both: cancellation, streaming and the backend's stop
//! reasons are already right there, and a second implementation of them would
//! be a second set of bugs.
//!
//! Every step is a real message pair — `assistant(call)` then `user(result)` —
//! so the strict alternation the prompt shape depends on holds all the way
//! through, and the turn that gets stored can be replayed exactly.
//!
//! See `RECORD/2026-08-27.tools-and-sandbox.completed.md`.

use std::time::Duration;

use tokio::sync::{mpsc, watch};

use crate::backend::{Backend, CompletionRequest, Constraint, Message, Usage};
use crate::sandbox::{Sandbox, Verdict};
use crate::tools::{
    CallVerdict, ToolCall, ToolOutcome, ToolStep, parse_call, parse_calls, score_call,
    writes_one_path,
};
use crate::turn::{EndReason, TurnEvent, TurnOutcome, run_turn};
use crate::worker::Executor;

/// The retry `Constraint::Schema` is honest for — see
/// [`crate::tools::Tools::call_schema`]'s own doc and
/// `RECORD/2026-09-06.a-grammar-for-tool-calls.completed.md`. An unconstrained
/// first attempt keeps "just answer" reachable; only a reply that attempted
/// a call and missed the shape (`CallVerdict::Drifted`) is retried, once,
/// forced into this schema. A clean decline (`CallVerdict::NoCall`) is never
/// retried — a schema cannot tell "the model chose not to call" from "the
/// model forgot to," so the loop does not guess at the ones score_call
/// already can tell apart.
#[derive(Debug, Clone)]
pub struct SchemaRetry {
    pub schema: serde_json::Value,
    pub tool_names: Vec<&'static str>,
}

/// What a person answered about one call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    Deny,
    /// This call, and only it.
    Once,
    /// This call, and every one like it in the session's drafts until it is
    /// taken back. Remembering it is the asker's: the loop runs the call.
    Session,
    /// No to this call, and to every one like it in the session's drafts until
    /// it is taken back: they are refused without asking. Remembering it is the
    /// asker's, as with [`Self::Session`].
    Forbid,
    /// Yes to this call, and to every one like it in this project's drafts —
    /// every session in its folder — until it is taken back. Written where a
    /// person reads it, by the asker. See
    /// `RECORD/2026-11-09.five-decisions.completed.md` §52.
    Project,
}

/// Somebody who can answer for one call the floor refused.
///
/// `ask` resolves when they have. What carries the question there — a socket,
/// a pipe, a test's script — is the caller's business, the way where a tool
/// runs is [`Executor`]'s. `unheld` is what will not hold the call if they say
/// yes — see [`unheld`] — for the question to say before they answer.
pub trait Asker: Send + Sync {
    fn ask<'a>(
        &'a self,
        step: u32,
        index: u32,
        call: &'a ToolCall,
        refused: &'a str,
        unheld: Option<&'a str>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Answer> + Send + 'a>>;
}

/// What will not hold `call` under `sandbox`: for a command, the part of the
/// kernel this machine lacks — Landlock and seccomp, off Linux — where the
/// sandbox runs it anyway (`best-effort`). `None` for a call the kernel holds,
/// and for every in-process tool, which our own check holds.
pub fn unheld(call: &ToolCall, sandbox: &Sandbox) -> Option<String> {
    if call.name != "run_command" {
        return None;
    }
    let program = call.arguments.get("argv")?.as_array()?.first()?.as_str()?;
    match sandbox.prepare_command(program).ok()?.verdict.enforced_by {
        crate::sandbox::Applied::Partial { missing, .. } => Some(missing),
        _ => None,
    }
}

/// What a call the turn's sandbox refused may still become.
pub enum Escalation {
    /// Nothing: the refusal is the answer, and nobody is asked.
    Refused,
    /// A person already allowed it — for the session, or always in this
    /// project: it runs under this, and nobody is asked again. The scope is
    /// what the step reports.
    Granted(Sandbox, crate::protocol::GrantScope),
    /// A person may allow it: a yes runs it under this.
    Ask(Sandbox),
    /// A person already refused it for the session: refused with
    /// [`PERSON_FORBADE`], and nobody is asked again.
    Forbidden,
}

/// How far a refused call may go, decided before anyone is asked — so a click
/// never reaches past what the caller says a click may reach.
pub trait Ceiling: Send + Sync {
    fn escalate(&self, call: &ToolCall, refused_under: &Sandbox) -> Escalation;
}

/// A sandbox is the ceiling `a-refused-write-asks` built: a write the turn's
/// sandbox refuses and this one allows is asked, and nothing else is. See
/// `RECORD/2026-10-02.a-refused-write-asks.completed.md`.
impl Ceiling for Sandbox {
    fn escalate(&self, call: &ToolCall, refused_under: &Sandbox) -> Escalation {
        match !writes_one_path(call, refused_under) && writes_one_path(call, self) {
            true => Escalation::Ask(self.clone()),
            false => Escalation::Refused,
        }
    }
}

/// Somebody who can let a turn go on past its tool budget: a person, by way of
/// whoever watches the session.
///
/// Asked only when the model's reply asks for a call the budget has no room
/// for — never when the budget is spent and the model may yet answer — and
/// `extend` resolves when they have answered. `more` is how many calls *more*
/// would allow: the budget the turn started with. Remembering a
/// [`crate::protocol::Extension::Session`] is the extender's, as remembering a
/// session grant is the [`Asker`]'s. See
/// `RECORD/2026-10-27.a-turn-asks-before-its-tool-limit-ends-it.completed.md`.
pub trait Extender: Send + Sync {
    fn extend<'a>(
        &'a self,
        step: u32,
        index: u32,
        used: u32,
        more: u32,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = crate::protocol::Extension> + Send + 'a>>;
}

/// What a draft's turn may escalate to: a person, and how far their yes may
/// reach. The caller stamps what the ceiling hands back
/// [`crate::sandbox::Authority::Person`]. See
/// `RECORD/2026-10-22.policies-not-postures.WIP.md`.
#[derive(Clone, Copy)]
pub struct Ask<'a> {
    pub ceiling: &'a dyn Ceiling,
    pub person: &'a dyn Asker,
}

/// What the model is told when a person was asked and said no. Not the floor's
/// text: a small model that reads *the floor grants no writes* tries another
/// door. And not only *a person refused* either, which is what this said first:
/// `qwen2.5-coder:7b` read it and called `run_command echo "Permission denied"`
/// seven times, to the step limit. Told to answer in plain text, it does, in one
/// line. See `RECORD/2026-10-02.a-refused-write-asks.completed.md`, *the run,
/// and the no that was not heard*.
pub const PERSON_REFUSED: &str = "a person was asked and refused this call. Do not retry it or call another tool about it: answer them in plain text.";

/// What the model is told when a person refused calls like this one for the
/// session — now, or earlier. The same instruction as [`PERSON_REFUSED`], for
/// the same reason, and *for this session* so that it does not try again a
/// turn later.
pub const PERSON_FORBADE: &str = "a person refused calls like this one for the rest of this session. Do not retry it or call another tool about it: answer them in plain text.";

/// How many tool calls one turn may make before it has to answer.
///
/// A default, not a law. Too low and the agent cannot finish an investigation;
/// too high and a model that has decided to `list_dir` forever costs a session.
/// Where a person can be asked ([`Extender`]), spending it is a question, not
/// the end of the turn.
pub const DEFAULT_MAX_STEPS: u32 = 8;

/// What bounds a turn: how many calls it may make, and how long any one of them
/// may take.
///
/// Two numbers in one struct because they answer the same question — *what
/// stops this turn from running forever* — and because a loop that took one and
/// not the other could still be stopped by neither.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Limits {
    pub max_steps: u32,
    /// Added to whatever clock the call carries of its own
    /// ([`crate::tools::command::clock_of`]), which is zero for every tool
    /// except `run_command`. **The loop holds this, not the seam**: a container
    /// is one place tools can run and `Runtime::Host` is another, and only the
    /// loop is above both. See
    /// `RECORD/2026-09-05.a-clock-where-there-is-no-seam.completed.md`.
    pub tool_timeout: Duration,
    /// Say so to the model when a call repeats the one before it and got the
    /// same result ([`ToolOutcome::remind`]). A line in the result, never a
    /// refusal, and it costs nothing until it fires. Off until measured: see
    /// `RECORD/2026-12-13.leaked-prompts-as-a-reference.WIP.md`.
    pub remind_repeats: bool,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_steps: DEFAULT_MAX_STEPS,
            tool_timeout: Duration::from_millis(crate::worker::runtime::DEFAULT_TIMEOUT_MS),
            remind_repeats: false,
        }
    }
}

impl Limits {
    pub fn with_max_steps(mut self, max_steps: u32) -> Self {
        self.max_steps = max_steps;
        self
    }

    pub fn with_tool_timeout(mut self, timeout: Duration) -> Self {
        self.tool_timeout = timeout;
        self
    }

    pub fn reminding_repeats(mut self, remind: bool) -> Self {
        self.remind_repeats = remind;
        self
    }

    /// How long this particular call may take. Never less than what the tool
    /// was itself told it could have: a deadline that pre-empted `run_command`'s
    /// own timeout would kill a command still inside the budget it was given.
    fn deadline(&self, call: &crate::tools::ToolCall) -> Duration {
        crate::tools::command::clock_of(call) + self.tool_timeout
    }
}

/// What a turn with tools produced.
#[derive(Debug, Clone)]
pub struct AgentOutcome {
    /// The final assistant text — what the model said once it stopped calling
    /// tools. Partial on a cancel or a failure.
    pub text: String,
    /// What it did on the way, in order, ready to be stored with the turn.
    pub steps: Vec<ToolStep>,
    pub reason: EndReason,
    /// Summed over the model calls this turn made. The prompt was sent once per
    /// step, so this double-counts the shared prefix on purpose: it is what the
    /// backend actually processed, and it is the cost the turn paid.
    pub usage: Option<Usage>,
    pub error: Option<String>,
}

impl AgentOutcome {
    fn from_final(
        text: String,
        steps: Vec<ToolStep>,
        last: TurnOutcome,
        usage: Option<Usage>,
    ) -> Self {
        Self {
            text,
            steps,
            reason: last.reason,
            usage,
            error: last.error,
        }
    }
}

/// Runs one turn, letting the model use tools until it answers.
///
/// `request.messages` is the prompt as the context manager assembled it; the
/// steps are appended to a copy, so the caller's selection is not rewritten
/// underneath it.
///
/// `tools` is an [`Executor`] rather than a [`crate::tools::Tools`] because
/// **where** a call runs is not this loop's business: in this process, or down
/// a pipe into a container. That is the whole of what level 3 changed here —
/// and if adding the container had had to touch this function, the loop was
/// wrong. See `RECORD/2026-09-02.the-worker-and-the-seam.completed.md`.
#[allow(clippy::too_many_arguments)]
pub async fn run_agent_turn(
    backend: &dyn Backend,
    request: CompletionRequest,
    tools: &dyn Executor,
    sandbox: &Sandbox,
    limits: Limits,
    schema_retry: Option<&SchemaRetry>,
    ask: Option<Ask<'_>>,
    extend: Option<&dyn Extender>,
    events: mpsc::Sender<TurnEvent>,
    cancel: watch::Receiver<bool>,
) -> AgentOutcome {
    let CompletionRequest {
        model,
        mut messages,
        context_limit,
        temperature,
        seed,
        constraint,
        tools: specs,
    } = request;
    let mut steps: Vec<ToolStep> = Vec::new();
    let mut usage: Option<Usage> = None;
    // What the turn may make in all: the limit, raised by every *more* a
    // person answers, and gone with *no limit*.
    let more = limits.max_steps.max(1);
    let mut budget = more;
    // A person answered *stop*: the turn ends on `tool_limit`, as one with
    // nobody to ask always has.
    let mut stopped = false;
    // The last call, what it said before any reminder, and how many times in a
    // row that has now happened.
    let mut last: Option<(ToolCall, ToolOutcome, u32)> = None;

    // Every round ends by returning, or on the budget: with nobody to ask once
    // it is spent, and with somebody once they say *stop*. Each round runs at
    // least one call or returns, so a budget bounds the rounds too.
    let mut step = 0;
    loop {
        step += 1;
        // Tokens are forwarded as they arrive; the intermediate `Ended` is not,
        // because a turn ends once and a client that saw three would draw three.
        let (inner, mut inbox) = mpsc::channel::<TurnEvent>(256);
        let forward = {
            let events = events.clone();
            tokio::spawn(async move {
                while let Some(event) = inbox.recv().await {
                    if let TurnEvent::Token(_) = event
                        && events.send(event).await.is_err()
                    {
                        break;
                    }
                }
            })
        };

        // Before the call, and including the first: the loop announces every
        // call it makes, and what to do with that is the caller's business.
        let _ = events
            .send(TurnEvent::ModelCall {
                step,
                messages: messages.clone(),
                retry: false,
            })
            .await;

        let outcome = run_turn(
            backend,
            CompletionRequest {
                tools: specs.clone(),
                model: model.clone(),
                messages: messages.clone(),
                // Every call of the turn budgets against the same window, so
                // every call has to be told the same one.
                context_limit,
                temperature,
                seed,
                constraint: constraint.clone(),
            },
            inner,
            cancel.clone(),
        )
        .await;
        let _ = forward.await;
        usage = sum(usage, outcome.usage);

        // A failed or cancelled step ends the turn where it is. Feeding a tool
        // call parsed out of a half-generated answer back into the loop would
        // execute something nobody finished asking for.
        if outcome.error.is_some() || outcome.reason == EndReason::Cancelled {
            let _ = events
                .send(match &outcome.error {
                    Some(error) => TurnEvent::Failed(error.clone()),
                    None => TurnEvent::Ended {
                        reason: EndReason::Cancelled,
                        usage: None,
                    },
                })
                .await;
            return AgentOutcome::from_final(outcome.text.clone(), steps, outcome, usage);
        }

        // The one retry `Constraint::Schema` is for: the first attempt above
        // was unconstrained, and only a `Drifted` verdict — a fenced block
        // under a tool's own name, the shape that missed rather than a
        // decision not to call — earns a second, schema-forced attempt. See
        // `SchemaRetry`'s own doc.
        let outcome = if parse_call(&outcome.text).is_none()
            && let Some(retry) = schema_retry
            && score_call(&outcome.text, &retry.tool_names) == CallVerdict::Drifted
        {
            let (inner, mut inbox) = mpsc::channel::<TurnEvent>(256);
            let forward = {
                let events = events.clone();
                tokio::spawn(async move {
                    while let Some(event) = inbox.recv().await {
                        if let TurnEvent::Token(_) = event
                            && events.send(event).await.is_err()
                        {
                            break;
                        }
                    }
                })
            };
            let _ = events
                .send(TurnEvent::ModelCall {
                    step,
                    messages: messages.clone(),
                    retry: true,
                })
                .await;
            let retried = run_turn(
                backend,
                CompletionRequest {
                    tools: specs.clone(),
                    model: model.clone(),
                    messages: messages.clone(),
                    context_limit,
                    temperature,
                    seed,
                    constraint: Some(Constraint::Schema(retry.schema.clone())),
                },
                inner,
                cancel.clone(),
            )
            .await;
            let _ = forward.await;
            usage = sum(usage, retried.usage);
            if retried.reason == EndReason::Cancelled {
                let _ = events
                    .send(TurnEvent::Ended {
                        reason: EndReason::Cancelled,
                        usage: None,
                    })
                    .await;
                return AgentOutcome::from_final(retried.text.clone(), steps, retried, usage);
            }
            match retried.error {
                // The retry itself was refused — a grammar or schema the
                // backend would not compile, a transport error, whatever it
                // said no to. The pre-retry attempt is a real reply the
                // model produced; throwing it away for an error would trade
                // a working (if malformed) answer for nothing. Fall back to
                // it, so a refused constraint degrades to "the drift the
                // retry couldn't fix" — which the ordinary `parse_call`
                // check below already knows how to end a turn on — instead
                // of failing the turn outright. See
                // `RECORD/2026-09-06.a-grammar-for-tool-calls.completed.md`'s own
                // "what a refused grammar does to a session". Reported once,
                // here, the same rule `constrain_caveat` set for a known
                // incompatibility at startup — this is the runtime half of
                // it, discovered per compile rather than known in advance.
                Some(error) => {
                    let _ = events.send(TurnEvent::ConstraintRefused { error }).await;
                    outcome
                }
                None => retried,
            }
        } else {
            outcome
        };

        let calls = parse_calls(&outcome.text);
        if calls.is_empty() {
            let _ = events
                .send(TurnEvent::Ended {
                    reason: outcome.reason,
                    usage,
                })
                .await;
            return AgentOutcome::from_final(outcome.text.clone(), steps, outcome, usage);
        };

        // One reply can carry more than one call — a native server streams a
        // *list* of them, and a fenced model that drifts into writing two
        // fences meant both. The reply is the model's own words once, and each
        // call gets its result after it: the exchange is one assistant message
        // and N user messages, which is what `native::messages` rebuilds into
        // one `tool_calls` list and N tool messages. See
        // `RECORD/2026-10-25.more-than-one-call-in-a-reply.completed.md`.
        messages.push(Message::assistant(outcome.text.clone()));
        for (n, call) in calls.into_iter().enumerate() {
            let index = (n + 1) as u32;
            // The cap counts executed calls, which is what `--max-tool-steps`
            // always said it capped. A call past it is put to a person where
            // there is one: *more* raises the budget and the call runs, *no
            // limit* lifts it. Otherwise — nobody to ask, or *stop* — it is
            // left in the reply unexecuted, and the turn ends on it as it ends
            // on a cancelled one: the page says *not run* and the recording
            // says `ToolLimit`.
            if steps.len() as u32 >= budget {
                let Some(extender) = extend else {
                    break;
                };
                let used = steps.len() as u32;
                let mut cancelled = cancel.clone();
                let answer = tokio::select! {
                    answer = extender.extend(step, index, used, more) => Some(answer),
                    _ = cancelled.wait_for(|cancelled| *cancelled) => None,
                };
                let session = match answer {
                    Some(crate::protocol::Extension::More) => {
                        budget = budget.saturating_add(more);
                        false
                    }
                    Some(crate::protocol::Extension::Session) => {
                        budget = u32::MAX;
                        true
                    }
                    Some(crate::protocol::Extension::Stop) => {
                        stopped = true;
                        break;
                    }
                    // Cancelled while it waited: the turn ends where a cancel
                    // ends any turn.
                    None => {
                        let _ = events
                            .send(TurnEvent::Ended {
                                reason: EndReason::Cancelled,
                                usage: None,
                            })
                            .await;
                        return AgentOutcome {
                            text: outcome.text.clone(),
                            steps,
                            reason: EndReason::Cancelled,
                            usage,
                            error: None,
                        };
                    }
                };
                let _ = events
                    .send(TurnEvent::LimitExtended {
                        step,
                        index,
                        budget: (budget != u32::MAX).then_some(budget),
                        session,
                    })
                    .await;
            }

            // Emitted before the sandbox is consulted, so a denial reads as a
            // call that was refused rather than as nothing having happened.
            let _ = events
                .send(TurnEvent::ToolCall {
                    step,
                    index,
                    call: call.clone(),
                })
                .await;

            let mut started = std::time::Instant::now();
            let mut result = run_call(tools, &call, sandbox, &limits).await;

            // **What a draft may put to a person**: a call the turn's sandbox
            // refused and the ceiling says a click may reach. Asked before the
            // model sees the refusal, so a yes runs the same call — which did
            // nothing the first time, because the file tools and the command's
            // allowlist check before they touch — and a no is the model's answer.
            // What a person already allowed for the session runs without asking.
            let mut asked = None;
            let mut grant = None;
            let escalation = match ask {
                Some(ask) if !result.verdict.allowed => ask.ceiling.escalate(&call, sandbox),
                _ => Escalation::Refused,
            };
            if let Escalation::Granted(wider, scope) = &escalation {
                started = std::time::Instant::now();
                result = run_call(tools, &call, wider, &limits).await;
                // An earlier yes that did not carry the call is not an answer
                // to it: with no `asked`, a session's grant on a refusal reads
                // as a person's no, which nobody gave.
                if result.verdict.allowed {
                    grant = Some(*scope);
                }
            }
            if let Escalation::Forbidden = &escalation {
                result = ToolOutcome::denied(Verdict::deny(PERSON_FORBADE));
                grant = Some(crate::protocol::GrantScope::Session);
            }
            if let (Some(ask), Escalation::Ask(wider)) = (ask, &escalation) {
                let mut cancelled = cancel.clone();
                let gap = unheld(&call, wider);
                let answer = tokio::select! {
                    answer = ask.person.ask(step, index, &call, &result.verdict.rule, gap.as_deref()) => Some(answer),
                    _ = cancelled.wait_for(|cancelled| *cancelled) => None,
                };
                match answer {
                    Some(yes @ (Answer::Once | Answer::Session | Answer::Project)) => {
                        // The clock is the call's, not the wait's: a person who
                        // took a minute to read it did not make the tool slow.
                        started = std::time::Instant::now();
                        result = run_call(tools, &call, wider, &limits).await;
                        asked = Some(true);
                        grant = Some(match yes {
                            Answer::Session => crate::protocol::GrantScope::Session,
                            Answer::Project => crate::protocol::GrantScope::Project,
                            _ => crate::protocol::GrantScope::Once,
                        });
                    }
                    Some(Answer::Deny) => {
                        result = ToolOutcome::denied(Verdict::deny(PERSON_REFUSED));
                        asked = Some(false);
                    }
                    Some(Answer::Forbid) => {
                        result = ToolOutcome::denied(Verdict::deny(PERSON_FORBADE));
                        asked = Some(false);
                        grant = Some(crate::protocol::GrantScope::Session);
                    }
                    // Cancelled while it waited: the refusal stands as the floor
                    // gave it, and the turn ends where a cancel ends any turn.
                    None => {
                        let taken = ToolStep {
                            text: outcome.text.clone(),
                            call,
                            index,
                            outcome: result,
                            duration_ms: started.elapsed().as_millis() as u64,
                            asked: None,
                            grant: None,
                        };
                        let _ = events
                            .send(TurnEvent::ToolResult {
                                step,
                                outcome: Box::new(taken.clone()),
                            })
                            .await;
                        steps.push(taken);
                        let _ = events
                            .send(TurnEvent::Ended {
                                reason: EndReason::Cancelled,
                                usage: None,
                            })
                            .await;
                        return AgentOutcome {
                            text: outcome.text.clone(),
                            steps,
                            reason: EndReason::Cancelled,
                            usage,
                            error: None,
                        };
                    }
                }
            }

            // Both have to match. A command run twice to watch something change
            // did change if its output did, and is left alone.
            if limits.remind_repeats {
                let times = match &last {
                    Some((before, said, times))
                        if *before == call && said.says_the_same(&result) =>
                    {
                        times + 1
                    }
                    _ => 1,
                };
                last = Some((call.clone(), result.clone(), times));
                if times > 1 {
                    result.remind(&call.name, times);
                }
            }

            let taken = ToolStep {
                text: outcome.text.clone(),
                call,
                index,
                outcome: result,
                duration_ms: started.elapsed().as_millis() as u64,
                asked,
                grant,
            };

            let _ = events
                .send(TurnEvent::ToolResult {
                    step,
                    outcome: Box::new(taken.clone()),
                })
                .await;

            messages.push(Message::user(taken.result_text()));
            steps.push(taken);
        }
        // The budget is spent — mid-reply or at its end — and the model is
        // still working. With nobody to ask, asking the model again would
        // spend a call of the window on a turn that has none left to give.
        // With somebody, the model is asked: it may answer, and if it asks for
        // another call that is when the person is asked.
        if stopped || (extend.is_none() && steps.len() as u32 >= budget) {
            break;
        }
    }

    // The budget is spent and the model is still working. Saying `stop` here
    // would present an investigation cut short as a conclusion.
    let text = steps
        .last()
        .map(|step| step.text.clone())
        .unwrap_or_default();
    let _ = events
        .send(TurnEvent::Ended {
            reason: EndReason::ToolLimit,
            usage,
        })
        .await;
    AgentOutcome {
        text,
        steps,
        reason: EndReason::ToolLimit,
        usage,
        error: None,
    }
}

/// Runs one call under `sandbox`, on the one clock over every tool call.
async fn run_call(
    tools: &dyn Executor,
    call: &ToolCall,
    sandbox: &Sandbox,
    limits: &Limits,
) -> ToolOutcome {
    // The one clock over every tool call, wherever the call runs. A tool
    // that never answers used to hang the turn, the job and the session —
    // in a container it hung on a pipe, and under `Runtime::Host` it hung
    // on a syscall, which is the half that had nothing watching it at all.
    let deadline = limits.deadline(call);
    match tokio::time::timeout(deadline, tools.call(call, sandbox)).await {
        Ok(result) => result,
        Err(_) => {
            // Dropping the future is what abandons the call; this is what
            // tells the executor to deal with what it left behind — a
            // worker process to kill, or nothing at all in this process.
            tools.abandon().await;
            let said = format!(
                "`{}` did not answer in {} ms and was abandoned",
                call.name,
                deadline.as_millis(),
            );
            ToolOutcome::failed(Verdict::deny(said.clone()), said)
        }
    }
}

/// Adds a step's counts to the turn's. Unknown plus known is known: a backend
/// that reported nothing on one step did not make the others unmeasured.
fn sum(total: Option<Usage>, step: Option<Usage>) -> Option<Usage> {
    match (total, step) {
        (Some(total), Some(step)) => Some(Usage {
            prompt_tokens: total.prompt_tokens + step.prompt_tokens,
            completion_tokens: total.completion_tokens + step.completion_tokens,
        }),
        (total, step) => total.or(step),
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::backend::{BackendError, Chunk, ChunkStream, StopReason};
    use crate::sandbox::{Access, Applied, PathRule, SandboxPolicy};

    /// A backend that says one scripted thing per call, so a tool loop can be
    /// written down as the conversation it is meant to have.
    struct Scripted {
        replies: std::sync::Mutex<std::collections::VecDeque<String>>,
    }

    impl Scripted {
        fn new(replies: &[&str]) -> Self {
            Self {
                replies: std::sync::Mutex::new(
                    replies.iter().map(|text| (*text).to_string()).collect(),
                ),
            }
        }
    }

    impl Backend for Scripted {
        fn name(&self) -> &str {
            "scripted"
        }

        fn stream(&self, _request: CompletionRequest) -> ChunkStream<'_> {
            let text = self
                .replies
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| "done".to_string());
            Box::pin(futures_util::stream::iter(vec![
                Ok(Chunk::Text(text)),
                Ok(Chunk::Done {
                    stop: StopReason::Stop,
                    usage: Some(Usage {
                        prompt_tokens: 10,
                        completion_tokens: 2,
                    }),
                }),
            ]))
        }
    }

    /// A backend whose first call drifts and whose second call — the
    /// schema-forced retry — is refused outright, the shape a grammar or
    /// schema the server won't compile takes.
    struct DriftThenRefuse {
        first_reply: String,
        calls: std::sync::atomic::AtomicU32,
    }

    impl DriftThenRefuse {
        fn new(first_reply: &str) -> Self {
            Self {
                first_reply: first_reply.to_string(),
                calls: std::sync::atomic::AtomicU32::new(0),
            }
        }
    }

    impl Backend for DriftThenRefuse {
        fn name(&self) -> &str {
            "drift-then-refuse"
        }

        fn stream(&self, _request: CompletionRequest) -> ChunkStream<'_> {
            if self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                let text = self.first_reply.clone();
                return Box::pin(futures_util::stream::iter(vec![
                    Ok(Chunk::Text(text)),
                    Ok(Chunk::Done {
                        stop: StopReason::Stop,
                        usage: Some(Usage {
                            prompt_tokens: 10,
                            completion_tokens: 2,
                        }),
                    }),
                ]));
            }
            Box::pin(futures_util::stream::iter(vec![Err(
                BackendError::Rejected("failed to parse grammar".into()),
            )]))
        }
    }

    struct Fixture {
        root: PathBuf,
        sandbox: Sandbox,
    }

    impl Fixture {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir().join(format!(
                "luu-agent-{name}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(&root).unwrap();
            std::fs::write(root.join("notes.txt"), "the answer is 42\n").unwrap();
            let root = root.canonicalize().unwrap();
            let sandbox = Sandbox::new(
                &SandboxPolicy {
                    paths: vec![PathRule::new(".", Access::ReadWrite)],
                    ..SandboxPolicy::default()
                },
                &root,
            )
            .unwrap();
            Self { root, sandbox }
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    async fn drive(
        fixture: &Fixture,
        replies: &[&str],
        max_steps: u32,
    ) -> (Vec<TurnEvent>, AgentOutcome) {
        drive_with(fixture, replies, max_steps, None).await
    }

    async fn drive_with(
        fixture: &Fixture,
        replies: &[&str],
        max_steps: u32,
        schema_retry: Option<&SchemaRetry>,
    ) -> (Vec<TurnEvent>, AgentOutcome) {
        drive_extended(fixture, replies, max_steps, schema_retry, None).await
    }

    async fn drive_extended(
        fixture: &Fixture,
        replies: &[&str],
        max_steps: u32,
        schema_retry: Option<&SchemaRetry>,
        extend: Option<&dyn Extender>,
    ) -> (Vec<TurnEvent>, AgentOutcome) {
        let backend = Scripted::new(replies);
        let tools = crate::tools::Tools::standard();
        let (tx, mut rx) = mpsc::channel(256);
        let drain = tokio::spawn(async move {
            let mut seen = Vec::new();
            while let Some(event) = rx.recv().await {
                seen.push(event);
            }
            seen
        });
        let (_stop, cancel) = watch::channel(false);
        let outcome = run_agent_turn(
            &backend,
            CompletionRequest {
                tools: Vec::new(),
                model: "scripted".into(),
                messages: vec![Message::user("what is in notes.txt?")],
                context_limit: None,
                temperature: None,
                seed: None,
                constraint: None,
            },
            &tools,
            &fixture.sandbox,
            Limits::default().with_max_steps(max_steps),
            schema_retry,
            None,
            extend,
            tx,
            cancel,
        )
        .await;
        (drain.await.unwrap(), outcome)
    }

    /// A person at the tool budget who answers from a script, in order, and
    /// remembers what they were asked.
    struct Answering {
        answers: std::sync::Mutex<Vec<crate::protocol::Extension>>,
        asked: std::sync::Mutex<Vec<(u32, u32, u32, u32)>>,
    }

    impl Answering {
        fn new(answers: &[crate::protocol::Extension]) -> Self {
            Self {
                answers: std::sync::Mutex::new(answers.iter().rev().copied().collect()),
                asked: std::sync::Mutex::new(Vec::new()),
            }
        }
    }

    impl Extender for Answering {
        fn extend<'a>(
            &'a self,
            step: u32,
            index: u32,
            used: u32,
            more: u32,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = crate::protocol::Extension> + Send + 'a>,
        > {
            self.asked.lock().unwrap().push((step, index, used, more));
            let answer = self
                .answers
                .lock()
                .unwrap()
                .pop()
                .unwrap_or(crate::protocol::Extension::Stop);
            Box::pin(async move { answer })
        }
    }

    fn list_dir() -> String {
        "```tool\n{\"name\":\"list_dir\",\"arguments\":{\"path\":\".\"}}\n```".to_string()
    }

    /// With somebody to ask, a spent budget is a question, asked only when the
    /// model asks for a call past it: *more* gives another budget's worth and
    /// the call runs; the model answers in the end, and the turn is a `stop`.
    #[tokio::test]
    async fn a_spent_budget_is_put_to_a_person_and_more_lets_the_turn_go_on() {
        use crate::protocol::Extension;
        let fixture = Fixture::new("extended");
        let call = list_dir();
        let person = Answering::new(&[Extension::More]);
        let (events, outcome) = drive_extended(
            &fixture,
            &[&call, &call, &call, "Two files."],
            2,
            None,
            Some(&person),
        )
        .await;
        assert_eq!(outcome.reason, EndReason::Stop);
        assert_eq!(outcome.steps.len(), 3);
        assert_eq!(outcome.text, "Two files.");
        // Asked once, at the third call, which is the first past two.
        assert_eq!(*person.asked.lock().unwrap(), vec![(3, 1, 2, 2)]);
        let extended: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                TurnEvent::LimitExtended {
                    budget, session, ..
                } => Some((*budget, *session)),
                _ => None,
            })
            .collect();
        assert_eq!(extended, vec![(Some(4), false)]);
    }

    /// *Stop* is the end every turn had before anybody was asked: `tool_limit`,
    /// the call left unrun. *No limit for the session* lifts the budget and
    /// says so, budget `None`.
    #[tokio::test]
    async fn stop_ends_on_the_limit_and_the_session_answer_lifts_it() {
        use crate::protocol::Extension;
        let fixture = Fixture::new("stopped");
        let call = list_dir();
        let person = Answering::new(&[Extension::Stop]);
        let (events, outcome) = drive_extended(
            &fixture,
            &[&call, &call, "unreached"],
            1,
            None,
            Some(&person),
        )
        .await;
        assert_eq!(outcome.reason, EndReason::ToolLimit);
        assert_eq!(outcome.steps.len(), 1);
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, TurnEvent::LimitExtended { .. }))
        );

        let person = Answering::new(&[Extension::Session]);
        let (events, outcome) = drive_extended(
            &fixture,
            &[&call, &call, &call, &call, "Done."],
            1,
            None,
            Some(&person),
        )
        .await;
        assert_eq!(outcome.reason, EndReason::Stop);
        assert_eq!(outcome.steps.len(), 4);
        assert_eq!(
            person.asked.lock().unwrap().len(),
            1,
            "asked once, then never"
        );
        assert!(events.iter().any(|e| matches!(
            e,
            TurnEvent::LimitExtended {
                budget: None,
                session: true,
                ..
            }
        )));
    }

    /// The budget spent at the end of a reply asks the model again where a
    /// person can be asked: it may answer, and then nobody is asked at all.
    #[tokio::test]
    async fn a_model_that_answers_at_the_budget_is_not_held_for_a_question() {
        let fixture = Fixture::new("answers");
        let call = list_dir();
        let person = Answering::new(&[]);
        let (_, outcome) =
            drive_extended(&fixture, &[&call, &call, "Done."], 2, None, Some(&person)).await;
        assert_eq!(outcome.reason, EndReason::Stop);
        assert_eq!(outcome.steps.len(), 2);
        assert!(person.asked.lock().unwrap().is_empty());
    }

    /// A path that is open, readable and never answers: a FIFO with nobody at
    /// the other end. It is how a wedged network mount behaves, without needing
    /// one.
    #[cfg(unix)]
    fn fifo(at: &std::path::Path) {
        let name = std::ffi::CString::new(at.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: a valid NUL-terminated path and a mode; `mkfifo` touches no
        // memory of ours and returns -1 rather than trapping.
        let made = unsafe { libc::mkfifo(name.as_ptr(), 0o644) };
        assert_eq!(made, 0, "mkfifo: {}", std::io::Error::last_os_error());
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_tool_that_never_answers_is_abandoned_rather_than_waited_on() {
        // The half that had nothing watching it. `Runtime::Host` runs tools in
        // this process, where there is no seam to hold a clock and no worker to
        // kill — and a `read_file` on something that never answers used to hang
        // the turn, the job and the session in silence.
        //
        // The test is also the proof that the blocking read had to move off the
        // poll thread: with `std::fs::read_to_string` inline in the future, the
        // task never yields, the timer is never polled, and this hangs forever
        // instead of failing.
        let fixture = Fixture::new("wedged");
        fifo(&fixture.root.join("wedged.fifo"));

        let backend = Scripted::new(&[
            "```tool\n{\"name\":\"read_file\",\"arguments\":{\"path\":\"wedged.fifo\"}}\n```",
            "I could not read it.",
        ]);
        let tools = crate::tools::Tools::standard();
        let (tx, mut rx) = mpsc::channel(256);
        let drain = tokio::spawn(async move { while rx.recv().await.is_some() {} });
        let (_stop, cancel) = watch::channel(false);

        let started = std::time::Instant::now();
        let outcome = run_agent_turn(
            &backend,
            CompletionRequest {
                tools: Vec::new(),
                model: "scripted".into(),
                messages: vec![Message::user("read the fifo")],
                context_limit: None,
                temperature: None,
                seed: None,
                constraint: None,
            },
            &tools,
            &fixture.sandbox,
            Limits::default().with_tool_timeout(Duration::from_millis(300)),
            None,
            None,
            None,
            tx,
            cancel,
        )
        .await;
        let _ = drain.await;

        assert!(
            started.elapsed() < Duration::from_secs(10),
            "the turn has to end without the read ever answering",
        );
        let step = outcome.steps.first().expect("the call was made");
        let said = step.outcome.error.clone().unwrap_or_default();
        assert!(said.contains("did not answer in 300 ms"), "{said}");
        assert!(said.contains("abandoned"), "{said}");
        assert!(
            !step.outcome.verdict.allowed,
            "a call nobody answered is not an allowed one",
        );
        // And the turn carries on: the model gets the failure and answers.
        assert_eq!(outcome.text, "I could not read it.");

        // The abandoned read is still parked in the kernel, and dropping a
        // runtime waits for every blocking thread it started — so a test that
        // just ended here would hang on the way out. That is not an artefact of
        // testing: it is the same fact `bin/luu.rs` bounds with
        // `shutdown_timeout`, and unblocking the reader is how this test says
        // so out loud.
        drop(
            std::fs::OpenOptions::new()
                .write(true)
                .open(fixture.root.join("wedged.fifo"))
                .expect("a reader is parked on it, so opening to write returns"),
        );
    }

    #[tokio::test]
    async fn the_deadline_never_fires_before_the_tools_own_clock() {
        // The property that makes the clock safe to have on by default, and it
        // is the loop's version of the one the seam already held: a
        // `run_command` that asked for five minutes gets five minutes *plus*
        // the patience, and a tool with no clock of its own gets the patience.
        let limits = Limits::default().with_tool_timeout(Duration::from_millis(1_000));
        let read = crate::tools::ToolCall {
            name: "read_file".into(),
            arguments: serde_json::json!({"path": "x"}),
        };
        let long = crate::tools::ToolCall {
            name: "run_command".into(),
            arguments: serde_json::json!({"argv": ["sleep"], "timeout_ms": 300_000}),
        };
        assert_eq!(limits.deadline(&read), Duration::from_millis(1_000));
        assert_eq!(limits.deadline(&long), Duration::from_millis(301_000));
    }

    #[tokio::test]
    async fn every_model_call_is_announced_with_what_it_sends() {
        // A tooled turn is two calls, and the counts the backend reports on
        // `Ended` are summed over both. Before this event only the first was
        // measurable, so on any turn with a tool our count and the backend's
        // were not counts of the same thing — 1 590 against 3 552 on the run
        // that found it. See `RECORD/2026-08-27.the-m4-pro-run.completed.md`.
        let fixture = Fixture::new("modelcalls");
        let (events, _) = drive(
            &fixture,
            &[
                "Let me look.\n```tool\n{\"name\":\"read_file\",\"arguments\":{\"path\":\"notes.txt\"}}\n```",
                "It says the answer is 42.",
            ],
            DEFAULT_MAX_STEPS,
        )
        .await;

        let calls: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                TurnEvent::ModelCall { step, messages, .. } => Some((*step, messages)),
                _ => None,
            })
            .collect();
        assert_eq!(
            calls.len(),
            2,
            "one call per round trip, the first included"
        );
        assert_eq!(calls[0].0, 1);
        assert_eq!(calls[1].0, 2);
        assert_eq!(
            calls[1].1.len(),
            calls[0].1.len() + 2,
            "the second call carries the assistant's call and the tool's result",
        );
    }

    #[tokio::test]
    async fn a_tool_call_is_executed_and_its_result_comes_back_to_the_model() {
        let fixture = Fixture::new("readloop");
        let (events, outcome) = drive(
            &fixture,
            &[
                "Let me look.\n```tool\n{\"name\":\"read_file\",\"arguments\":{\"path\":\"notes.txt\"}}\n```",
                "It says the answer is 42.",
            ],
            DEFAULT_MAX_STEPS,
        )
        .await;

        assert_eq!(outcome.text, "It says the answer is 42.");
        assert_eq!(outcome.steps.len(), 1);
        assert!(outcome.steps[0].outcome.output.contains("42"));
        assert_eq!(outcome.reason, EndReason::Stop);

        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(event, TurnEvent::Ended { .. }))
                .count(),
            1,
            "a turn ends once, however many model calls it took",
        );
        assert!(
            events
                .iter()
                .any(|e| matches!(e, TurnEvent::ToolCall { .. }))
        );
        assert!(
            events
                .iter()
                .any(|e| matches!(e, TurnEvent::ToolResult { .. }))
        );
    }

    #[tokio::test]
    async fn a_reply_that_carries_two_calls_runs_both_in_order() {
        // The native server streams a *list*; the loop runs the whole list.
        // See `RECORD/2026-10-25.more-than-one-call-in-a-reply.completed.md`.
        let fixture = Fixture::new("twocalls");
        let (events, outcome) = drive(
            &fixture,
            &[
                "```tool\n{\"name\":\"list_dir\",\"arguments\":{\"path\":\".\"}}\n```\n```tool\n{\"name\":\"read_file\",\"arguments\":{\"path\":\"notes.txt\"}}\n```",
                "Both came back.",
            ],
            DEFAULT_MAX_STEPS,
        )
        .await;

        assert_eq!(outcome.steps.len(), 2, "one step per call, not per reply");
        assert_eq!(outcome.steps[0].call.name, "list_dir");
        assert_eq!(outcome.steps[0].index, 1);
        assert_eq!(outcome.steps[1].call.name, "read_file");
        assert_eq!(outcome.steps[1].index, 2);
        // The reply is the model's own words once, verbatim, beside both calls.
        assert_eq!(outcome.steps[0].text, outcome.steps[1].text);
        assert_eq!(outcome.reason, EndReason::Stop);

        let calls: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                TurnEvent::ToolCall { step, index, .. } => Some((*step, *index)),
                _ => None,
            })
            .collect();
        assert_eq!(calls, vec![(1, 1), (1, 2)], "both keyed by (step, index)");
        let announced = events
            .iter()
            .filter(|event| matches!(event, TurnEvent::ModelCall { .. }))
            .count();
        assert_eq!(announced, 2, "two model calls: the reply, then the answer");
    }

    #[tokio::test]
    async fn the_step_budget_counts_calls_and_not_replies() {
        // `--max-tool-steps` caps the tool calls one turn may make. A reply
        // carrying three of them under a budget of two spends two, ends the
        // turn on the limit, and leaves the third fence where the page can
        // say it was not run.
        let fixture = Fixture::new("budget");
        let one = |name: &str| {
            format!("```tool\n{{\"name\":\"{name}\",\"arguments\":{{\"path\":\".\"}}}}\n```")
        };
        let reply = format!(
            "{}\n{}\n{}",
            one("list_dir"),
            one("list_dir"),
            one("list_dir")
        );
        let (events, outcome) = drive(&fixture, &[reply.as_str()], 2).await;

        assert_eq!(outcome.steps.len(), 2);
        assert_eq!(outcome.reason, EndReason::ToolLimit);
        let ended = events
            .iter()
            .filter(|event| matches!(event, TurnEvent::Ended { .. }))
            .count();
        assert_eq!(ended, 1, "a turn ends once, however the budget ran out");
    }

    #[tokio::test]
    async fn a_denied_call_is_reported_to_the_model_rather_than_ending_the_turn() {
        let fixture = Fixture::new("denied");
        let (_, outcome) = drive(
            &fixture,
            &[
                "```tool\n{\"name\":\"read_file\",\"arguments\":{\"path\":\"/etc/passwd\"}}\n```",
                "I cannot read that.",
            ],
            DEFAULT_MAX_STEPS,
        )
        .await;

        assert_eq!(outcome.steps.len(), 1);
        assert!(!outcome.steps[0].outcome.verdict.allowed);
        assert!(
            outcome.steps[0].result_text().contains("denied"),
            "the model is told, and can try something else"
        );
        assert_eq!(outcome.text, "I cannot read that.");
    }

    #[tokio::test]
    async fn a_plain_answer_makes_no_calls() {
        let fixture = Fixture::new("plain");
        let (events, outcome) = drive(&fixture, &["It is a text file."], DEFAULT_MAX_STEPS).await;
        assert!(outcome.steps.is_empty());
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, TurnEvent::ToolCall { .. }))
        );
    }

    fn schema_retry() -> SchemaRetry {
        SchemaRetry {
            schema: crate::tools::Tools::standard().call_schema(),
            tool_names: crate::tools::Tools::standard().names().collect(),
        }
    }

    #[tokio::test]
    async fn a_drifted_call_is_retried_once_under_the_schema_and_then_runs() {
        // The one retry `Constraint::Schema` is for: fenced under the tool's
        // own name instead of ```tool, the exact drift
        // RECORD/2026-09-06.a-grammar-for-tool-calls.completed.md names throughout.
        // The scripted retry reply is what a schema-constrained server is
        // supposed to guarantee — the correct envelope — and the loop should
        // execute it rather than giving up on the first, malformed attempt.
        let fixture = Fixture::new("schema-retry-drift");
        let retry = schema_retry();
        let (events, outcome) = drive_with(
            &fixture,
            &[
                "```list_dir\n{}\n```",
                "```tool\n{\"name\":\"read_file\",\"arguments\":{\"path\":\"notes.txt\"}}\n```",
                "It says the answer is 42.",
            ],
            DEFAULT_MAX_STEPS,
            Some(&retry),
        )
        .await;

        assert_eq!(outcome.text, "It says the answer is 42.");
        assert_eq!(outcome.steps.len(), 1, "the retried call is the one run");
        assert!(outcome.steps[0].outcome.output.contains("42"));
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, TurnEvent::ModelCall { .. }))
                .count(),
            3,
            "the drifted attempt, its schema-constrained retry, and the call after the tool result",
        );
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, TurnEvent::ToolCall { .. }))
                .count(),
            1,
            "one call executed, not the drifted attempt and the retry both",
        );
    }

    #[tokio::test]
    async fn a_clean_decline_is_never_retried() {
        // A schema cannot tell "chose not to call" from "forgot to" — only
        // score_call's Drifted can, and NoCall is not it. Retrying here would
        // force a call the model never attempted, which is exactly the "a
        // constrained model cannot say no" cost the WIP record names.
        let fixture = Fixture::new("schema-retry-noretry");
        let retry = schema_retry();
        let (events, outcome) = drive_with(
            &fixture,
            &["It is a text file.", "unreachable: never scripted to run"],
            DEFAULT_MAX_STEPS,
            Some(&retry),
        )
        .await;

        assert_eq!(outcome.text, "It is a text file.");
        assert!(outcome.steps.is_empty());
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, TurnEvent::ModelCall { .. }))
                .count(),
            1,
            "a clean decline earns no retry",
        );
    }

    #[tokio::test]
    async fn a_refused_retry_falls_back_to_the_drifted_answer_instead_of_failing_the_turn() {
        // What a refused grammar (or schema) does to a session, named still
        // open throughout RECORD/2026-09-06.a-grammar-for-tool-calls.completed.md:
        // the pre-retry attempt is a real reply the model produced, and
        // discarding it because the server would not compile the retry's
        // constraint would trade a working answer for nothing.
        let fixture = Fixture::new("schema-retry-refused");
        let retry = schema_retry();
        let backend = DriftThenRefuse::new("```list_dir\n{}\n```");
        let tools = crate::tools::Tools::standard();
        let (tx, mut rx) = mpsc::channel(256);
        let drain = tokio::spawn(async move {
            let mut seen = Vec::new();
            while let Some(event) = rx.recv().await {
                seen.push(event);
            }
            seen
        });
        let (_stop, cancel) = watch::channel(false);
        let outcome = run_agent_turn(
            &backend,
            CompletionRequest {
                tools: Vec::new(),
                model: "scripted".into(),
                messages: vec![Message::user("list the directory")],
                context_limit: None,
                temperature: None,
                seed: None,
                constraint: None,
            },
            &tools,
            &fixture.sandbox,
            Limits::default(),
            Some(&retry),
            None,
            None,
            tx,
            cancel,
        )
        .await;
        let events = drain.await.unwrap();

        assert!(
            outcome.error.is_none(),
            "a refused retry is not the turn failing"
        );
        assert_eq!(
            outcome.text, "```list_dir\n{}\n```",
            "the pre-retry drifted answer survives, not an empty or failed one"
        );
        assert!(outcome.steps.is_empty(), "no call was ever executed");
        assert!(
            !events.iter().any(|e| matches!(e, TurnEvent::Failed(_))),
            "the turn ends normally, not on a Failed event"
        );
        assert!(
            events.iter().any(|e| matches!(
                e,
                TurnEvent::ConstraintRefused { error } if error.contains("failed to parse grammar")
            )),
            "the refusal is reported loudly, once, with the backend's own error"
        );
    }

    #[tokio::test]
    async fn a_model_that_never_answers_stops_at_the_limit_and_says_so() {
        let fixture = Fixture::new("limit");
        let looping = "```tool\n{\"name\":\"list_dir\",\"arguments\":{}}\n```";
        let (_, outcome) = drive(&fixture, &[looping, looping, looping, looping], 2).await;

        assert_eq!(outcome.steps.len(), 2);
        assert_eq!(
            outcome.reason,
            EndReason::ToolLimit,
            "`stop` would present an investigation cut short as a conclusion",
        );
    }

    #[tokio::test]
    async fn usage_is_summed_over_the_calls_the_turn_actually_made() {
        let fixture = Fixture::new("usage");
        let (_, outcome) = drive(
            &fixture,
            &[
                "```tool\n{\"name\":\"list_dir\",\"arguments\":{}}\n```",
                "There is one file.",
            ],
            DEFAULT_MAX_STEPS,
        )
        .await;
        // Two model calls at 10 prompt tokens each: the prefix was sent twice
        // and paid for twice, which is the number worth reporting.
        assert_eq!(outcome.usage.unwrap().prompt_tokens, 20);
    }

    #[tokio::test]
    async fn the_verdict_travels_with_the_result() {
        let fixture = Fixture::new("verdict");
        let (events, _) = drive(
            &fixture,
            &[
                "```tool\n{\"name\":\"list_dir\",\"arguments\":{}}\n```",
                "done",
            ],
            DEFAULT_MAX_STEPS,
        )
        .await;

        let result = events
            .iter()
            .find_map(|event| match event {
                TurnEvent::ToolResult { outcome, .. } => Some(outcome),
                _ => None,
            })
            .unwrap();
        assert!(result.outcome.verdict.allowed);
        assert_eq!(
            result.outcome.verdict.enforced_by,
            Applied::Process,
            "an in-process tool is held by an in-process check, and says so",
        );
        assert!(!result.outcome.verdict.rule.is_empty());
    }

    #[tokio::test]
    async fn the_steps_stay_in_the_conversation_the_model_sees() {
        // The point of storing them: on the second step the model is looking at
        // its own call and the result, not at a prompt where neither happened.
        let fixture = Fixture::new("history");
        let (_, outcome) = drive(
            &fixture,
            &[
                "```tool\n{\"name\":\"read_file\",\"arguments\":{\"path\":\"notes.txt\"}}\n```",
                "42.",
            ],
            DEFAULT_MAX_STEPS,
        )
        .await;
        assert!(outcome.steps[0].text.contains("read_file"));
        assert!(outcome.steps[0].result_text().starts_with("[read_file] ok"));
    }

    /// A person who answers every question the same way, and remembers what
    /// they were asked.
    struct Says {
        answer: Answer,
        asked: std::sync::Mutex<Vec<(u32, String, String)>>,
    }

    impl Says {
        fn new(yes: bool) -> Self {
            Self::answering(if yes { Answer::Once } else { Answer::Deny })
        }

        fn answering(answer: Answer) -> Self {
            Self {
                answer,
                asked: std::sync::Mutex::new(Vec::new()),
            }
        }
    }

    impl Asker for Says {
        fn ask<'a>(
            &'a self,
            step: u32,
            _index: u32,
            call: &'a ToolCall,
            refused: &'a str,
            _unheld: Option<&'a str>,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Answer> + Send + 'a>> {
            self.asked
                .lock()
                .unwrap()
                .push((step, call.name.clone(), refused.to_string()));
            let answer = self.answer;
            Box::pin(async move { answer })
        }
    }

    /// Somebody who never answers.
    struct Away;

    impl Asker for Away {
        fn ask<'a>(
            &'a self,
            _step: u32,
            _index: u32,
            _call: &'a ToolCall,
            _refused: &'a str,
            _unheld: Option<&'a str>,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Answer> + Send + 'a>> {
            Box::pin(std::future::pending())
        }
    }

    /// A drafting turn: the fixture's floor holds it, and the fixture's policy
    /// — stamped as a person's — is what *allow once* runs under.
    async fn draft(
        fixture: &Fixture,
        replies: &[&str],
        person: &dyn Asker,
        cancel: watch::Receiver<bool>,
    ) -> (Vec<TurnEvent>, AgentOutcome) {
        let wider = fixture
            .sandbox
            .clone()
            .under(crate::sandbox::Authority::Person(None));
        draft_under(fixture, replies, &wider, person, cancel).await
    }

    /// The same, with whatever ceiling the test names.
    async fn draft_under(
        fixture: &Fixture,
        replies: &[&str],
        ceiling: &dyn Ceiling,
        person: &dyn Asker,
        cancel: watch::Receiver<bool>,
    ) -> (Vec<TurnEvent>, AgentOutcome) {
        let backend = Scripted::new(replies);
        let tools = crate::tools::Tools::standard();
        let floor = fixture.sandbox.read_only();
        let (tx, mut rx) = mpsc::channel(256);
        let drain = tokio::spawn(async move {
            let mut seen = Vec::new();
            while let Some(event) = rx.recv().await {
                seen.push(event);
            }
            seen
        });
        let outcome = run_agent_turn(
            &backend,
            CompletionRequest {
                tools: Vec::new(),
                model: "scripted".into(),
                messages: vec![Message::user("create example.html")],
                context_limit: None,
                temperature: None,
                seed: None,
                constraint: None,
            },
            &tools,
            &floor,
            Limits::default(),
            None,
            Some(Ask { ceiling, person }),
            None,
            tx,
            cancel,
        )
        .await;
        (drain.await.unwrap(), outcome)
    }

    const WRITES_EXAMPLE: &str = "```tool\n{\"name\":\"write_file\",\"arguments\":\
        {\"path\":\"example.html\",\"content\":\"<h1>hi</h1>\"}}\n```";

    #[tokio::test]
    async fn a_write_the_floor_refuses_is_asked_and_a_yes_runs_it_once() {
        // The dead end this exists for: a draft asked to create a file, the
        // floor refusing it, and nobody asked. Now a person is, and their yes
        // is the same call run again under the policy file.
        let fixture = Fixture::new("ask-yes");
        let person = Says::new(true);
        let (_stop, cancel) = watch::channel(false);
        let (_, outcome) = draft(&fixture, &[WRITES_EXAMPLE, "done"], &person, cancel).await;

        let asked = person.asked.lock().unwrap().clone();
        assert_eq!(asked.len(), 1, "one refused write, one question");
        assert_eq!(asked[0].0, 1);
        assert_eq!(asked[0].1, "write_file");
        assert!(
            asked[0].2.contains("writes only to scratch"),
            "the question carries the floor's own rule: {}",
            asked[0].2
        );
        let step = &outcome.steps[0];
        assert_eq!(step.asked, Some(true));
        assert_eq!(step.grant, Some(crate::protocol::GrantScope::Once));
        assert!(step.outcome.verdict.allowed, "{:?}", step.outcome);
        assert_eq!(
            std::fs::read_to_string(fixture.root.join("example.html")).unwrap(),
            "<h1>hi</h1>"
        );
        assert!(step.result_text().starts_with("[write_file] ok"));
    }

    #[tokio::test]
    async fn a_yes_for_the_session_runs_the_call_and_says_so() {
        let fixture = Fixture::new("ask-session");
        let person = Says::answering(Answer::Session);
        let (_stop, cancel) = watch::channel(false);
        let (_, outcome) = draft(&fixture, &[WRITES_EXAMPLE, "done"], &person, cancel).await;

        let step = &outcome.steps[0];
        assert_eq!(step.asked, Some(true));
        assert_eq!(step.grant, Some(crate::protocol::GrantScope::Session));
        assert!(step.outcome.verdict.allowed, "{:?}", step.outcome);
        assert!(fixture.root.join("example.html").exists());
    }

    /// A ceiling that says the call was already allowed for the session.
    struct AlreadyGranted(Sandbox);

    impl Ceiling for AlreadyGranted {
        fn escalate(&self, _call: &ToolCall, _refused_under: &Sandbox) -> Escalation {
            Escalation::Granted(self.0.clone(), crate::protocol::GrantScope::Session)
        }
    }

    #[tokio::test]
    async fn what_was_granted_for_the_session_runs_without_asking() {
        let fixture = Fixture::new("ask-granted");
        let ceiling = AlreadyGranted(
            fixture
                .sandbox
                .clone()
                .under(crate::sandbox::Authority::Person(None)),
        );
        let person = Says::new(false);
        let (_stop, cancel) = watch::channel(false);
        let (events, outcome) = draft_under(
            &fixture,
            &[WRITES_EXAMPLE, "done"],
            &ceiling,
            &person,
            cancel,
        )
        .await;

        assert!(
            person.asked.lock().unwrap().is_empty(),
            "nobody is asked again"
        );
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, TurnEvent::CallHeld { .. })),
            "and nothing is held"
        );
        let step = &outcome.steps[0];
        assert_eq!(step.asked, None);
        assert_eq!(step.grant, Some(crate::protocol::GrantScope::Session));
        assert!(fixture.root.join("example.html").exists());
    }

    /// An earlier yes whose sandbox refuses the call after all — a command
    /// allowed for the session, in a directory it may not read. It is a
    /// refusal, and nobody's no.
    #[tokio::test]
    async fn an_earlier_yes_that_does_not_reach_is_not_said_to_be_an_answer() {
        let fixture = Fixture::new("ask-granted-short");
        let ceiling = AlreadyGranted(fixture.sandbox.read_only());
        let person = Says::new(false);
        let (_stop, cancel) = watch::channel(false);
        let (_, outcome) = draft_under(
            &fixture,
            &[WRITES_EXAMPLE, "done"],
            &ceiling,
            &person,
            cancel,
        )
        .await;

        let step = &outcome.steps[0];
        assert!(!step.outcome.verdict.allowed);
        assert_eq!((step.asked, step.grant), (None, None));
    }

    #[tokio::test]
    async fn a_no_for_the_session_refuses_the_call_and_says_so() {
        let fixture = Fixture::new("ask-forbid");
        let person = Says::answering(Answer::Forbid);
        let (_stop, cancel) = watch::channel(false);
        let (_, outcome) = draft(&fixture, &[WRITES_EXAMPLE, "done"], &person, cancel).await;

        let step = &outcome.steps[0];
        assert_eq!(step.asked, Some(false));
        assert_eq!(step.grant, Some(crate::protocol::GrantScope::Session));
        assert!(!step.outcome.verdict.allowed);
        assert_eq!(step.outcome.verdict.rule, PERSON_FORBADE);
        assert!(!fixture.root.join("example.html").exists());
    }

    /// A ceiling that says the call was already refused for the session.
    struct AlreadyForbidden;

    impl Ceiling for AlreadyForbidden {
        fn escalate(&self, _call: &ToolCall, _refused_under: &Sandbox) -> Escalation {
            Escalation::Forbidden
        }
    }

    #[tokio::test]
    async fn what_was_forbidden_for_the_session_is_refused_without_asking() {
        let fixture = Fixture::new("ask-forbidden");
        let person = Says::new(true);
        let (_stop, cancel) = watch::channel(false);
        let (events, outcome) = draft_under(
            &fixture,
            &[WRITES_EXAMPLE, "done"],
            &AlreadyForbidden,
            &person,
            cancel,
        )
        .await;

        assert!(
            person.asked.lock().unwrap().is_empty(),
            "nobody is asked, even somebody who would say yes"
        );
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, TurnEvent::CallHeld { .. }))
        );
        let step = &outcome.steps[0];
        assert_eq!(step.asked, None);
        assert_eq!(step.grant, Some(crate::protocol::GrantScope::Session));
        assert_eq!(step.outcome.verdict.rule, PERSON_FORBADE);
        assert!(!fixture.root.join("example.html").exists());
    }

    #[tokio::test]
    async fn a_no_tells_the_model_a_person_refused_and_writes_nothing() {
        let fixture = Fixture::new("ask-no");
        let person = Says::new(false);
        let (_stop, cancel) = watch::channel(false);
        let (_, outcome) = draft(&fixture, &[WRITES_EXAMPLE, "done"], &person, cancel).await;

        let step = &outcome.steps[0];
        assert_eq!(step.asked, Some(false));
        assert!(!step.outcome.verdict.allowed);
        assert!(!fixture.root.join("example.html").exists());
        // Not the floor's text: a small model that reads *grants no writes*
        // goes looking for another door.
        assert_eq!(
            step.result_text(),
            format!("[write_file] denied: {PERSON_REFUSED}")
        );
    }

    #[tokio::test]
    async fn a_path_the_policy_does_not_grant_is_refused_without_asking() {
        // A click never reaches past the policy file: what it does not grant,
        // nobody is asked about.
        let fixture = Fixture::new("ask-outside");
        let outside = fixture.root.parent().unwrap().join("luu-agent-outside.txt");
        let reply = format!(
            "```tool\n{{\"name\":\"write_file\",\"arguments\":\
             {{\"path\":{},\"content\":\"x\"}}}}\n```",
            serde_json::to_string(&outside.display().to_string()).unwrap()
        );
        let person = Says::new(true);
        let (_stop, cancel) = watch::channel(false);
        let (_, outcome) = draft(&fixture, &[&reply, "done"], &person, cancel).await;

        assert!(person.asked.lock().unwrap().is_empty());
        assert_eq!(outcome.steps[0].asked, None);
        assert!(!outcome.steps[0].outcome.verdict.allowed);
        assert!(!outside.exists());
    }

    #[tokio::test]
    async fn what_the_floor_already_allows_is_never_asked() {
        let fixture = Fixture::new("ask-read");
        let person = Says::new(false);
        let (_stop, cancel) = watch::channel(false);
        let (_, outcome) = draft(
            &fixture,
            &[
                "```tool\n{\"name\":\"read_file\",\"arguments\":{\"path\":\"notes.txt\"}}\n```",
                "42.",
            ],
            &person,
            cancel,
        )
        .await;

        assert!(person.asked.lock().unwrap().is_empty());
        assert_eq!(outcome.steps[0].asked, None);
        assert!(outcome.steps[0].outcome.verdict.allowed);
    }

    #[tokio::test]
    async fn a_cancel_while_a_person_is_away_ends_the_turn_with_the_refusal_standing() {
        let fixture = Fixture::new("ask-cancel");
        let (stop, cancel) = watch::channel(false);
        let cancelling = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            let _ = stop.send(true);
            stop
        });
        let (events, outcome) = draft(&fixture, &[WRITES_EXAMPLE, "done"], &Away, cancel).await;
        drop(cancelling.await.unwrap());

        assert_eq!(outcome.reason, EndReason::Cancelled);
        assert_eq!(outcome.steps.len(), 1);
        assert_eq!(outcome.steps[0].asked, None);
        assert!(!outcome.steps[0].outcome.verdict.allowed);
        assert!(!fixture.root.join("example.html").exists());
        assert!(matches!(
            events.last(),
            Some(TurnEvent::Ended {
                reason: EndReason::Cancelled,
                ..
            })
        ));
    }
}
