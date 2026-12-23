//! The conversation as a terminal shows it: what the server says turned into
//! lines, and what is typed turned into messages. No terminal and no socket in
//! here, so both halves are tested by calling them.

use std::time::{Duration, Instant};

use agent_core::api::{SessionView, TurnView};
use agent_core::job::Plan;
use agent_core::protocol::{
    ClientMessage, Extension, Grounding, Origin, Refusal, ServerMessage, TurnId,
};
use agent_core::tools::{CommandResult, MAX_OUTPUT_BYTES};
use agent_core::turn::EndReason;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use serde_json::Value;

use super::diff::{self, Now};
use super::editor::Editor;
use super::files::{self, File};
use super::markdown::Markdown;
use super::pick::{Choice, List, Pick};
use super::reply::{Piece, Reply};
use super::screen::{Live, bold, cut, dim, green, plain, red, width, wrap, yellow};
use super::server::{Destination, Window};

/// How long after a question appears, or after the last key, a key answers it.
/// A person typing the next prompt when a call is held must not allow it with
/// the letter they were on.
pub const SETTLE: Duration = Duration::from_millis(400);

/// Lines of a held call's text shown before it is said that there are more.
const SHOWN: usize = 200;
/// Lines of a command's output shown under its result.
const OUTPUT: usize = 6;
/// Lines of a write nobody was asked about shown under its result.
const WRITTEN: usize = 20;
/// Files offered while one is being named.
const OFFERED: usize = 6;
/// Turns of a session picked up again that are printed.
const RECALLED: usize = 10;

const COMMANDS: [(&str, &str); 5] = [
    ("/new", "a new session, in this folder"),
    (
        "/resume",
        "one of this folder's sessions, where it was left",
    ),
    ("/model", "another model, for this session"),
    ("/help", "this"),
    ("/quit", "the same as Ctrl-D"),
];

/// What a key asked for.
#[derive(Debug)]
pub enum Action {
    Send(ClientMessage),
    Ask(Ask),
    /// The answer to the last [`Ask`] is not wanted any more.
    Forget,
    Leave,
}

/// What the screen needs of the server and nobody waits for, answered with
/// [`App::measured`], [`App::listed`] and [`App::compared`].
#[derive(Debug, Clone, PartialEq)]
pub enum Want {
    /// How much of the window the last turn took.
    Window { session: String },
    /// The folder's files, because one is being named.
    Files { session: String },
    /// The file a held call would write.
    File {
        session: String,
        path: String,
        call: CallId,
    },
}

/// The turn, the step and the call in it.
pub type CallId = (TurnId, u32, Option<u32>);

/// What is asked of the server beside the conversation. Answered with
/// [`App::offer`], [`App::joined`], [`App::moved`] or [`App::failed`].
#[derive(Debug, Clone, PartialEq)]
pub enum Ask {
    Sessions {
        current: String,
    },
    Models {
        current: String,
    },
    Start(Destination),
    Resume {
        id: String,
        live: bool,
        to: Destination,
    },
    Move {
        id: String,
        to: Destination,
    },
}

impl Ask {
    fn doing(&self) -> &'static str {
        match self {
            Self::Sessions { .. } => "looking for sessions",
            Self::Models { .. } => "asking the providers",
            Self::Start(_) => "starting a session",
            Self::Resume { .. } => "opening the session",
            Self::Move { .. } => "changing the model",
        }
    }

    /// Whether to stop waiting undoes it: a list does nothing until picked
    /// from.
    fn is_a_look(&self) -> bool {
        matches!(self, Self::Sessions { .. } | Self::Models { .. })
    }
}

#[derive(Debug)]
enum Question {
    Call {
        turn: TurnId,
        step: u32,
        index: Option<u32>,
        /// What a yes for the session covers: the program, or the path. `None`
        /// for a call that is asked every time.
        covers: Option<String>,
        unheld: Option<String>,
    },
    Plan(Box<Plan>),
    Limit {
        turn: TurnId,
        step: u32,
        index: Option<u32>,
        used: u32,
        more: u32,
    },
}

#[derive(Debug)]
struct Asked {
    question: Question,
    since: Instant,
}

/// A call the server announced and has not said the result of.
#[derive(Debug)]
struct Call {
    step: u32,
    index: u32,
    what: String,
    name: String,
    arguments: Value,
    /// Whether what it writes was shown, to ask about it.
    shown: bool,
}

/// A held write, until the file it is about is read.
#[derive(Debug)]
struct Unread {
    call: CallId,
    name: String,
    arguments: Value,
    refused: String,
    unheld: Option<String>,
}

/// The files of the folder, for the `@` of the prompt being typed.
#[derive(Debug, Default)]
enum Files {
    #[default]
    Unasked,
    Asked,
    Here(Vec<File>),
}

#[derive(Debug)]
pub struct App {
    /// Finished lines, to print once.
    done: Vec<String>,
    reply: Reply,
    markdown: Markdown,
    /// How wide the screen is, for a table.
    cols: usize,
    pub editor: Editor,
    model: String,
    folder: String,
    /// Since when something is running, a turn or the planning before one.
    running: Option<Instant>,
    /// The prompt just sent, printed already.
    sent: Option<String>,
    calls: Vec<Call>,
    asked: Option<Asked>,
    /// The last plan put to the person, for an approval that is refused.
    plan: Option<Box<Plan>>,
    last_key: Option<Instant>,
    leaving: bool,
    note: Option<&'static str>,
    session: String,
    /// Whether anything was asked in it: one with no turn has no history to
    /// take to another model.
    used: bool,
    /// Where a new session sends, once somebody said.
    chosen: Destination,
    asking: Option<(Ask, Instant)>,
    /// What was typed after the command, which narrows the list it brings.
    narrowed: String,
    list: Option<List>,
    /// What the last turn sent, and the window.
    window: Option<Window>,
    wants: Vec<Want>,
    unread: Option<Unread>,
    files: Files,
    /// Sent before they came, so it goes when they do.
    eager: bool,
    /// Which of the files offered is marked.
    marked: usize,
    /// An `@` whose files were waved away, by where it is.
    unwanted: Option<usize>,
}

impl App {
    pub fn new(folder: String, chosen: Destination) -> Self {
        Self {
            done: Vec::new(),
            reply: Reply::default(),
            markdown: Markdown::default(),
            cols: 80,
            editor: Editor::default(),
            model: String::new(),
            folder,
            running: None,
            sent: None,
            calls: Vec::new(),
            asked: None,
            plan: None,
            last_key: None,
            leaving: false,
            note: None,
            session: String::new(),
            used: false,
            chosen,
            asking: None,
            narrowed: String::new(),
            list: None,
            window: None,
            wants: Vec::new(),
            unread: None,
            files: Files::default(),
            eager: false,
            marked: 0,
            unwanted: None,
        }
    }

    pub fn is_running(&self) -> bool {
        self.running.is_some()
    }

    /// Whether the status row has a clock.
    pub fn is_busy(&self) -> bool {
        self.is_running() || self.asking.is_some()
    }

    pub fn session(&self) -> &str {
        &self.session
    }

    pub fn wide(&mut self, cols: usize) {
        self.cols = cols;
    }

    /// What is wanted since the last time this was asked.
    pub fn wants(&mut self) -> Vec<Want> {
        std::mem::take(&mut self.wants)
    }

    fn measure(&mut self) {
        let session = self.session.clone();
        self.wants.push(Want::Window { session });
    }

    pub fn measured(&mut self, window: Option<Window>) {
        self.window = window;
    }

    /// The folder's files, and the prompt that was waiting for them.
    pub fn listed(&mut self, files: Vec<File>, now: Instant) -> Option<Action> {
        self.files = Files::Here(files);
        std::mem::take(&mut self.eager)
            .then(|| self.send(now))
            .flatten()
    }

    /// The file of a held write, as it is now: what it would change is shown,
    /// and only then is it asked about.
    pub fn compared(&mut self, call: CallId, file: &Now, now: Instant) {
        let Some(held) = self.unread.take_if(|held| held.call == call) else {
            return;
        };
        self.done
            .extend(details(&held.name, &held.arguments, file, SHOWN));
        self.put(held, now);
    }

    fn put(&mut self, held: Unread, now: Instant) {
        self.say(format!("  {}", dim(&one_line(&held.refused))));
        let (turn, step, index) = held.call;
        self.ask(
            Question::Call {
                turn,
                step,
                index,
                covers: covers(&held.name, &held.arguments),
                unheld: held.unheld.map(|gap| one_line(&gap)),
            },
            now,
        );
    }

    pub fn say(&mut self, line: impl Into<String>) {
        self.done.push(line.into());
    }

    /// The lines finished since the last time this was asked.
    pub fn take_done(&mut self) -> Vec<String> {
        std::mem::take(&mut self.done)
    }

    // ---- what the server says ----------------------------------------------

    /// **No wildcard**: a message nobody drew here is one that does not
    /// compile, which is what keeps a second client of the protocol up to it.
    pub fn hear(&mut self, message: ServerMessage, now: Instant) {
        match message {
            ServerMessage::Hello {
                model,
                turn,
                session,
                ..
            } => {
                let session = session.unwrap_or_default();
                let model = plain(&model);
                // The same one again: it was moved from the page. From here,
                // [`Self::moved`] says it.
                let from_here = matches!(self.asking, Some((Ask::Move { .. }, _)));
                if session == self.session && model != self.model && !from_here {
                    self.say(dim(&format!("  from here on, {model}")));
                }
                self.session = session;
                self.model = model;
                self.running = turn.map(|_| now);
            }
            ServerMessage::TurnStarted { prompt, .. } => {
                // One asked from the page, on the same session.
                if self.sent.take().as_deref() != Some(prompt.as_str()) {
                    self.print_prompt(&prompt);
                }
                self.running.get_or_insert(now);
                self.used = true;
            }
            ServerMessage::Token { text, .. } => {
                let pieces = self.reply.push(&text);
                self.print(pieces);
            }
            ServerMessage::ToolCall {
                step,
                index,
                name,
                arguments,
                ..
            } => {
                self.end_reply();
                self.calls.push(Call {
                    step,
                    index: index.unwrap_or(1),
                    what: describe(&name, &arguments),
                    name,
                    arguments,
                    shown: false,
                });
            }
            ServerMessage::CallHeld {
                turn,
                step,
                index,
                name,
                arguments,
                refused,
                unheld,
            } => {
                self.end_reply();
                let what = describe(&name, &arguments);
                self.say(format!("{} {}", yellow("?"), bold(&what)));
                let at = (step, index.unwrap_or(1));
                for call in &mut self.calls {
                    call.shown |= (call.step, call.index) == at;
                }
                let held = Unread {
                    call: (turn, step, index),
                    name,
                    arguments,
                    refused,
                    unheld,
                };
                let writes = matches!(held.name.as_str(), "write_file" | "edit_file");
                match text_of(&held.arguments, "path").filter(|_| writes) {
                    Some(path) => {
                        self.wants.push(Want::File {
                            session: self.session.clone(),
                            path: path.to_string(),
                            call: held.call,
                        });
                        self.unread = Some(held);
                    }
                    None => {
                        let shown = details(&held.name, &held.arguments, &Now::Unknown, SHOWN);
                        self.done.extend(shown);
                        self.put(held, now);
                    }
                }
            }
            ServerMessage::ToolResult {
                step,
                index,
                name,
                verdict,
                error,
                output,
                truncated,
                duration_ms,
                command,
                asked,
                ..
            } => {
                self.settled(|question| matches!(question, Question::Call { .. }));
                self.unread = None;
                let index = index.unwrap_or(1);
                let made = match self
                    .calls
                    .iter()
                    .position(|call| (call.step, call.index) == (step, index))
                {
                    Some(at) => Some(self.calls.remove(at)),
                    None => None,
                };
                let what = made
                    .as_ref()
                    .map_or_else(|| plain(&name), |made| made.what.clone());
                let ok = verdict.allowed && error.is_none();
                let mark = if ok { green("✓") } else { red("✗") };
                self.say(format!("{mark} {what} {}", dim(&took(duration_ms))));
                if asked == Some(false) {
                    self.say(format!("  {}", dim("you said no")));
                } else if let Some(error) = error {
                    self.say(format!("  {}", red(&one_line(&error))));
                }
                if let Some(command) = &command {
                    self.done.extend(tail(command));
                }
                // One nobody was asked about: what it did, in short.
                if let Some(made) = made.filter(|made| ok && !made.shown) {
                    let file = &Now::Unknown;
                    self.done
                        .extend(details(&made.name, &made.arguments, file, WRITTEN));
                }
                if truncated {
                    let bytes = output.len();
                    self.say(format!(
                        "  {}",
                        dim(&format!("the model got the first {bytes} bytes"))
                    ));
                }
            }
            ServerMessage::LimitReached {
                turn,
                step,
                index,
                used,
                more,
            } => {
                self.end_reply();
                self.ask(
                    Question::Limit {
                        turn,
                        step,
                        index,
                        used,
                        more,
                    },
                    now,
                );
            }
            ServerMessage::LimitExtended { budget, .. } => {
                self.settled(|question| matches!(question, Question::Limit { .. }));
                self.say(dim(&match budget {
                    Some(budget) => format!("  up to {budget} calls in this turn"),
                    None => "  no limit of calls, for the session".to_string(),
                }));
            }
            ServerMessage::PlanProposed {
                objective, plan, ..
            } => {
                self.end_reply();
                self.say(format!("{} {}", yellow("?"), bold(&plain(&objective))));
                self.done.extend(plan_lines(&plan));
                let plan = Box::new(plan);
                self.plan = Some(plan.clone());
                self.ask(Question::Plan(plan), now);
            }
            ServerMessage::PlanDeclined => {
                self.settled(|question| matches!(question, Question::Plan(_)));
                self.say(dim("  plan declined: the draft goes on"));
            }
            ServerMessage::JobApproved { objective, .. } => {
                self.settled(|question| matches!(question, Question::Plan(_)));
                self.say(format!(
                    "{} {}",
                    green("✓"),
                    dim(&format!("plan approved: {}", one_line(&objective)))
                ));
            }
            ServerMessage::JobClosed { .. } => {
                self.say(dim("  closed: from here it is sent as its summary"));
            }
            ServerMessage::JobReopened { .. } => self.say(dim("  reopened")),
            ServerMessage::Compacted { turns, .. } => self.say(dim(&format!(
                "  the oldest {} turns are sent as a summary now, to fit the window",
                turns.len()
            ))),
            ServerMessage::Evicted { turns, .. } => self.say(dim(&format!(
                "  the oldest {} turns no longer fit the window, and are not sent",
                turns.len()
            ))),
            ServerMessage::Granted { target, .. } => {
                self.say(dim(&format!(
                    "  allowed from now on: {}",
                    one_line(&target)
                )));
            }
            ServerMessage::Forbidden { target, .. } => self.say(dim(&format!(
                "  refused for the session: {}",
                one_line(&target)
            ))),
            ServerMessage::Revoked { target, .. } => {
                self.say(dim(&format!("  asked again: {}", one_line(&target))));
            }
            ServerMessage::Ended { reason, usage, .. } => {
                self.end_turn();
                self.measure();
                let took = self.running.take().map(|since| now - since);
                match reason {
                    EndReason::Stop | EndReason::Other => {}
                    EndReason::Length => {
                        self.say(yellow("  cut: the reply reached its length limit"));
                    }
                    EndReason::ToolLimit => {
                        self.say(yellow("  stopped at the limit of calls, without an answer"));
                    }
                    EndReason::Cancelled => self.say(yellow("  stopped")),
                }
                let mut facts: Vec<String> = Vec::new();
                facts.extend(took.map(|took| self::took(took.as_millis() as u64)));
                facts.extend(usage.map(|usage| {
                    format!(
                        "{} tokens read, {} written",
                        usage.prompt_tokens, usage.completion_tokens
                    )
                }));
                self.say(dim(&format!("  {}", facts.join(" · "))));
            }
            ServerMessage::Failed { message, .. } => {
                self.end_turn();
                self.running = None;
                self.say(format!("{} {}", red("✗"), plain(&message)));
            }
            ServerMessage::Refused {
                request,
                reason,
                detail,
            } => {
                self.say(yellow(&format!("  {}", one_line(&detail))));
                match request.as_str() {
                    // Not sent, so it goes back to where it was typed — unless
                    // the refusal is to somebody else's.
                    "prompt" => {
                        if let Some(sent) = self.sent.take() {
                            // Looked at again: what it named may have moved.
                            self.files = Files::default();
                            if self.editor.is_empty() {
                                self.editor.set(&sent);
                            }
                            if reason != Refusal::Busy {
                                self.running = None;
                            }
                        }
                    }
                    // The plan is still on the table.
                    "approve_plan" if reason != Refusal::Job => {
                        if let Some(plan) = self.plan.clone() {
                            self.ask(Question::Plan(plan), now);
                        }
                    }
                    _ => {}
                }
            }
            ServerMessage::Grounded { spans, .. } => self.with(&spans),
            // The page draws it; a line for it would only be in the way.
            ServerMessage::DraftOpened { .. } => {}
            // Not written since protocol 7.
            ServerMessage::JobProposed { .. } | ServerMessage::JobRejected { .. } => {}
        }
    }

    fn ask(&mut self, question: Question, now: Instant) {
        // A turn asked from the page, on this session: it waits on a person.
        self.list = None;
        self.asked = Some(Asked {
            question,
            since: now,
        });
    }

    /// Answered, here or in the page.
    fn settled(&mut self, which: impl Fn(&Question) -> bool) {
        if self
            .asked
            .as_ref()
            .is_some_and(|asked| which(&asked.question))
        {
            self.asked = None;
        }
    }

    fn end_reply(&mut self) {
        let pieces = self.reply.finish();
        self.print(pieces);
        self.done.extend(self.markdown.finish(self.cols));
    }

    fn end_turn(&mut self) {
        self.end_reply();
        self.asked = None;
        self.unread = None;
        self.sent = None;
        // The next prompt's are looked for again: a turn makes files.
        self.files = Files::default();
        for call in std::mem::take(&mut self.calls) {
            self.say(format!(
                "{} {}",
                dim("–"),
                dim(&format!("{} not run", call.what))
            ));
        }
    }

    fn print(&mut self, pieces: Vec<Piece>) {
        for piece in pieces {
            match piece {
                Piece::Line(line) => {
                    let drawn = self.markdown.line(&plain(&line), self.cols);
                    self.done.extend(drawn);
                }
                Piece::Thought(words) => self.say(dim(&format!("  thought, {words} words"))),
            }
        }
    }

    /// The files that went with the prompt, as the server says them.
    fn with(&mut self, spans: &[Grounding]) {
        for span in spans.iter().filter(|span| span.origin == Origin::Attached) {
            let whole = match &self.files {
                Files::Here(files) => files.iter().find(|file| file.path == span.spec),
                _ => None,
            };
            let cut = whole
                .filter(|file| file.bytes > MAX_OUTPUT_BYTES as u64)
                .map(|file| {
                    let (most, all) = (MAX_OUTPUT_BYTES / 1024, file.bytes / 1024);
                    let spec = plain(&span.spec);
                    format!(", the first {most} KB of {all}: @{spec}:1-40 takes some lines")
                })
                .unwrap_or_default();
            self.say(dim(&format!("  with {}{cut}", one_line(&span.spec))));
        }
    }

    fn print_prompt(&mut self, prompt: &str) {
        self.say("");
        for (n, line) in plain(prompt).split('\n').enumerate() {
            let mark = if n == 0 { "> " } else { "  " };
            self.say(bold(&format!("{mark}{line}")));
        }
    }

    // ---- what the server answers -------------------------------------------

    /// A list to choose from, and what else there is to say about it.
    pub fn offer(&mut self, choices: Vec<Choice>, said: Vec<String>) {
        let Some((ask, _)) = self.asking.take() else {
            return;
        };
        for line in said {
            self.say(dim(&format!("  {line}")));
        }
        let typed = std::mem::take(&mut self.narrowed);
        let (title, none) = match ask {
            Ask::Models { .. } => ("Model", "  no provider lists a model"),
            _ => ("Resume", "  no other session in this folder"),
        };
        if choices.is_empty() {
            self.say(dim(none));
        } else if self.asked.is_none() {
            self.list = Some(List::new(title, choices, typed));
        }
    }

    /// The model changed. Two providers may call theirs the same, so both are
    /// said; the hello that says the model comes before this or after.
    pub fn moved(&mut self) {
        if let Some((Ask::Move { to, .. }, _)) = self.asking.take() {
            let model = to.model.as_deref().map_or(self.model.clone(), plain);
            let provider = plain(to.provider.as_deref().unwrap_or_default());
            self.say(dim(&format!("  from here on, {model} at {provider}")));
            self.model = model;
            self.chosen = to;
        }
    }

    pub fn failed(&mut self, error: &str) {
        self.asking = None;
        self.say(format!("{} {}", red("✗"), plain(error)));
    }

    /// On another session: a new one, or one picked up with what was said.
    pub fn joined(&mut self, hello: ServerMessage, view: Option<&SessionView>, now: Instant) {
        let asked = self.asking.take().map(|(ask, _)| ask);
        if let Some(Ask::Start(to)) = asked {
            self.chosen = to;
        }
        self.reply = Reply::default();
        self.markdown = Markdown::default();
        self.unread = None;
        self.files = Files::default();
        self.calls.clear();
        self.asked = None;
        self.plan = None;
        self.sent = None;
        self.list = None;
        self.window = None;
        self.session.clear();
        self.used = view.is_some_and(|view| !view.turns.is_empty());
        self.hear(hello, now);
        if self.used {
            self.measure();
        }
        self.say("");
        match view {
            None => self.say(format!("New session · {}", self.model)),
            Some(view) => {
                let title = match crate::serve::unnamed(&view.title, &self.session) {
                    true => "Picked up".to_string(),
                    false => bold(&one_line(&view.title)),
                };
                self.say(format!("{title} · {}", self.model));
                self.recall(view, now);
            }
        }
    }

    /// The end of a conversation picked up again, and what it is waiting on.
    fn recall(&mut self, view: &SessionView, now: Instant) {
        let from = view.turns.len().saturating_sub(RECALLED);
        if from > 0 {
            self.say(dim(&format!("  … {from} turns before")));
        }
        let last = view.turns.len().saturating_sub(1);
        for (n, turn) in view.turns.iter().enumerate().skip(from) {
            self.print_prompt(&turn.prompt);
            self.with(&turn.code);
            self.retell(turn, n == last && self.is_running(), now);
        }
        // A plan is on the table until its round has an answer.
        if let Some(round) = view.rounds.last().filter(|round| round.answer.is_none()) {
            self.hear(
                ServerMessage::PlanProposed {
                    objective: round.objective.clone(),
                    plan: round.plan.clone(),
                    source: None,
                },
                now,
            );
        }
    }

    fn retell(&mut self, turn: &TurnView, running: bool, now: Instant) {
        let waiting = turn.limit.is_some() || turn.tools.iter().any(|call| call.held.is_some());
        // What a running turn is writing also comes by the socket, and how much
        // of it is in both is not known.
        let text = match running && !waiting {
            true => {
                self.say(dim("  under way: what it writes from here on is shown"));
                ""
            }
            false => turn.text.as_str(),
        };
        // `at` counts in UTF-16, for the page.
        let units: Vec<u16> = text.encode_utf16().collect();
        let mut told = 0;
        for call in &turn.tools {
            let until = call.at.unwrap_or(told).clamp(told, units.len());
            self.tell(&String::from_utf16_lossy(&units[told..until]));
            told = until;
            let what = describe(&call.name, &call.arguments);
            if let Some(refused) = &call.held {
                self.hear(
                    ServerMessage::CallHeld {
                        turn: turn.turn,
                        step: call.step,
                        index: call.index,
                        name: call.name.clone(),
                        arguments: call.arguments.clone(),
                        refused: refused.clone(),
                        unheld: call.unheld.clone(),
                    },
                    now,
                );
            }
            match &call.verdict {
                Some(verdict) if verdict.allowed && call.error.is_none() => {
                    self.say(format!("{} {what}", green("✓")));
                }
                Some(_) => self.say(format!("{} {what}", red("✗"))),
                None if running => self.calls.push(Call {
                    step: call.step,
                    index: call.index.unwrap_or(1),
                    what,
                    name: call.name.clone(),
                    arguments: call.arguments.clone(),
                    shown: call.held.is_some(),
                }),
                None => self.say(dim(&format!("– {what} not run"))),
            }
        }
        self.tell(&String::from_utf16_lossy(&units[told..]));
        if let Some(error) = &turn.error {
            self.say(format!("{} {}", red("✗"), plain(error)));
        }
        if let Some(limit) = &turn.limit {
            self.hear(
                ServerMessage::LimitReached {
                    turn: turn.turn,
                    step: limit.step,
                    index: limit.index,
                    used: limit.used,
                    more: limit.more,
                },
                now,
            );
        }
    }

    fn tell(&mut self, text: &str) {
        let pieces = self.reply.push(text);
        self.print(pieces);
        self.end_reply();
    }

    // ---- what is typed -----------------------------------------------------

    pub fn typed(&mut self, event: Event, now: Instant) -> Option<Action> {
        match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => {
                let before = self.last_key.replace(now);
                self.note = None;
                self.eager = false;
                let leaving = std::mem::take(&mut self.leaving);
                let action = self.key(key, before, leaving, now);
                self.look_for_files();
                action
            }
            // Never an answer: a paste is text, whatever it says.
            Event::Paste(text) if self.asked.is_none() => {
                self.last_key = Some(now);
                self.editor.insert(&text);
                self.look_for_files();
                None
            }
            _ => None,
        }
    }

    fn key(
        &mut self,
        key: KeyEvent,
        before: Option<Instant>,
        leaving: bool,
        now: Instant,
    ) -> Option<Action> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        if self.list.is_some() {
            return self.choose(key, now);
        }
        if let Some((ask, _)) = &self.asking
            && (key.code == KeyCode::Esc || (ctrl && key.code == KeyCode::Char('c')))
        {
            if ask.is_a_look() {
                self.asking = None;
                return Some(Action::Forget);
            }
            self.note = Some("it is under way, and does not stop half done");
            return None;
        }
        if self.asked.is_none() && !ctrl && !alt && self.offered_key(key.code) {
            return None;
        }
        match key.code {
            KeyCode::Esc => return self.stop(),
            KeyCode::Char('c') if ctrl => {
                if self.asked.is_none() && !self.editor.is_empty() {
                    self.editor.clear();
                    return None;
                }
                if self.is_running() {
                    return self.stop();
                }
                if leaving {
                    return Some(Action::Leave);
                }
                self.leaving = true;
                self.note = Some("Ctrl-C again to leave");
                return None;
            }
            KeyCode::Char('d') if ctrl && self.editor.is_empty() => {
                if self.is_running() {
                    self.note = Some("a turn is running: Esc stops it");
                    return None;
                }
                return Some(Action::Leave);
            }
            _ => {}
        }
        if let Some(asked) = &self.asked {
            let settled = now.duration_since(asked.since) >= SETTLE
                && before.is_none_or(|before| now.duration_since(before) >= SETTLE);
            return match key.code {
                KeyCode::Char(c) if settled && !ctrl && !alt => self.answer(c),
                _ => None,
            };
        }
        match key.code {
            KeyCode::Enter if alt || key.modifiers.contains(KeyModifiers::SHIFT) => {
                self.editor.insert("\n");
            }
            KeyCode::Char('j') if ctrl => self.editor.insert("\n"),
            KeyCode::Char('r') if ctrl => self.look_back(),
            KeyCode::Enter => return self.send(now),
            KeyCode::Char('a') if ctrl => self.editor.home(),
            KeyCode::Char('e') if ctrl => self.editor.end(),
            KeyCode::Char('b') if ctrl => self.editor.left(),
            KeyCode::Char('f') if ctrl => self.editor.right(),
            KeyCode::Char('p') if ctrl => self.editor.up(),
            KeyCode::Char('n') if ctrl => self.editor.down(),
            KeyCode::Char('d') if ctrl => self.editor.delete(),
            KeyCode::Char('h') if ctrl => self.editor.backspace(),
            KeyCode::Char('w') if ctrl => self.editor.delete_word(),
            KeyCode::Char('u') if ctrl => self.editor.delete_to_start(),
            KeyCode::Char('k') if ctrl => self.editor.delete_to_end(),
            KeyCode::Char('b') if alt => self.editor.word_left(),
            KeyCode::Char('f') if alt => self.editor.word_right(),
            KeyCode::Left if ctrl || alt => self.editor.word_left(),
            KeyCode::Right if ctrl || alt => self.editor.word_right(),
            KeyCode::Backspace if ctrl || alt => self.editor.delete_word(),
            KeyCode::Left => self.editor.left(),
            KeyCode::Right => self.editor.right(),
            KeyCode::Up => self.editor.up(),
            KeyCode::Down => self.editor.down(),
            KeyCode::Home => self.editor.home(),
            KeyCode::End => self.editor.end(),
            KeyCode::Backspace => self.editor.backspace(),
            KeyCode::Delete => self.editor.delete(),
            // Ctrl and Alt together are AltGr, on the keyboards that need it
            // for `@`, `{` and the rest.
            KeyCode::Char(c) if ctrl == alt => self.editor.insert(c.encode_utf8(&mut [0; 4])),
            _ => {}
        }
        None
    }

    /// Asks for the folder's files, once a prompt, when it has an `@`.
    fn look_for_files(&mut self) {
        if matches!(self.files, Files::Unasked) && self.editor.text().contains('@') {
            self.files = Files::Asked;
            let session = self.session.clone();
            self.wants.push(Want::Files { session });
        }
    }

    /// The files the `@` being typed may be, unless they were waved away.
    fn offered(&self) -> Vec<&File> {
        match (&self.files, self.editor.mention()) {
            (Files::Here(files), Some((at, typed))) if self.unwanted != Some(at) => {
                files::matching(files, typed, OFFERED)
            }
            _ => Vec::new(),
        }
    }

    /// A key while files are offered: whether it was for them.
    fn offered_key(&mut self, key: KeyCode) -> bool {
        let offered = self.offered();
        let last = offered.len().saturating_sub(1);
        let marked = offered
            .get(self.marked.min(last))
            .map(|file| file.path.clone());
        let Some(marked) = marked else {
            self.marked = 0;
            return false;
        };
        let typed = self.editor.mention();
        let is_whole = typed.is_some_and(|(_, typed)| typed == marked);
        let at = typed.map(|(at, _)| at);
        match key {
            KeyCode::Up => self.marked = self.marked.min(last).saturating_sub(1),
            KeyCode::Down => self.marked = (self.marked + 1).min(last),
            KeyCode::Esc => self.unwanted = at,
            KeyCode::Tab => self.editor.complete(&marked),
            KeyCode::Enter if !is_whole => self.editor.complete(&marked),
            _ => {
                self.marked = 0;
                return false;
            }
        }
        true
    }

    /// Ctrl-R: the prompts sent before, narrowed by typing.
    fn look_back(&mut self) {
        let choices: Vec<Choice> = self
            .editor
            .sent()
            .iter()
            .rev()
            .map(|prompt| Choice {
                label: one_line(prompt),
                note: String::new(),
                pick: Pick::Prompt(prompt.clone()),
            })
            .collect();
        match choices.is_empty() {
            true => self.note = Some("nothing was sent before in this folder"),
            false => self.list = Some(List::new("Before", choices, String::new())),
        }
    }

    fn stop(&mut self) -> Option<Action> {
        // A plan holds its prompt with no turn to cancel: Esc is a no to it.
        if let Some(Asked {
            question: Question::Plan(_),
            ..
        }) = self.asked
        {
            self.note = Some("answer the plan first: y or n");
            return None;
        }
        self.is_running()
            .then_some(Action::Send(ClientMessage::Cancel))
    }

    fn send(&mut self, now: Instant) -> Option<Action> {
        if self.editor.continued() || self.editor.text().trim().is_empty() {
            return None;
        }
        if self.is_running() {
            self.note = Some("a turn is running: Esc stops it");
            return None;
        }
        if self.asking.is_some() {
            return None;
        }
        if let Some((word, rest)) = command(self.editor.text()) {
            let (word, rest) = (word.to_string(), rest.to_string());
            return self.command(&word, rest, now);
        }
        // What it names goes along, so the names have to be here.
        self.look_for_files();
        if matches!(self.files, Files::Asked) && self.editor.text().contains('@') {
            self.eager = true;
            return None;
        }
        let named = match &self.files {
            Files::Here(files) => files::named(self.editor.text(), files),
            _ => Vec::new(),
        };
        let text = self.editor.take();
        self.unwanted = None;
        self.print_prompt(&text);
        self.running = Some(now);
        self.sent = Some(text.clone());
        Some(Action::Send(ClientMessage::Prompt { text, files: named }))
    }

    fn command(&mut self, word: &str, rest: String, now: Instant) -> Option<Action> {
        let current = self.session.clone();
        let ask = match word {
            "/new" => Ask::Start(self.chosen.clone()),
            "/resume" => Ask::Sessions { current },
            "/model" => Ask::Models { current },
            "/quit" => return Some(Action::Leave),
            "/help" => {
                self.editor.take();
                self.say("");
                for (word, what) in COMMANDS {
                    self.say(format!("  {word:<8} {}", dim(what)));
                }
                self.say(dim(
                    "  @file goes with the prompt, up to 8 KB of it; @file:10-40 some lines",
                ));
                self.say(dim(
                    "  Esc stops a turn · Ctrl-J is a new line · ↑ and Ctrl-R the prompts before",
                ));
                return None;
            }
            _ => {
                self.note = Some("no such command: /help lists them, a space before it sends it");
                return None;
            }
        };
        self.editor.take();
        self.narrowed = rest;
        self.want(ask, now)
    }

    fn want(&mut self, ask: Ask, now: Instant) -> Option<Action> {
        self.asking = Some((ask.clone(), now));
        Some(Action::Ask(ask))
    }

    /// A key while there is a list.
    fn choose(&mut self, key: KeyEvent, now: Instant) -> Option<Action> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let list = self.list.as_mut()?;
        match key.code {
            KeyCode::Esc => self.list = None,
            KeyCode::Char('c') if ctrl => self.list = None,
            KeyCode::Up => list.up(),
            KeyCode::Down => list.down(),
            KeyCode::Char('p') if ctrl => list.up(),
            KeyCode::Char('n') if ctrl => list.down(),
            KeyCode::Backspace => list.erase(),
            KeyCode::Char(c) if ctrl == alt => list.typed(c),
            KeyCode::Enter => {
                let pick = list.marked()?;
                self.list = None;
                let ask = match pick {
                    Pick::Prompt(text) => {
                        self.editor.set(&text);
                        return None;
                    }
                    Pick::Session { id, live } => Ask::Resume {
                        id,
                        live,
                        to: self.chosen.clone(),
                    },
                    Pick::Model(to) if self.used => Ask::Move {
                        id: self.session.clone(),
                        to,
                    },
                    Pick::Model(to) => Ask::Start(to),
                };
                return self.want(ask, now);
            }
            _ => {}
        }
        None
    }

    fn answer(&mut self, key: char) -> Option<Action> {
        let message = match (&self.asked.as_ref()?.question, key.to_ascii_lowercase()) {
            (
                &Question::Call {
                    turn, step, index, ..
                },
                key @ ('y' | 's' | 'p' | 'n' | 'x'),
            ) => ClientMessage::AnswerCall {
                turn,
                step,
                index,
                allow: matches!(key, 'y' | 's' | 'p'),
                session: matches!(key, 's' | 'x'),
                project: key == 'p',
            },
            // As it was declared: widening a plan is the page's form.
            (Question::Plan(plan), 'y') => ClientMessage::ApprovePlan {
                job: None,
                files: plan.files.clone(),
                writes: plan.writes.clone(),
                commands: plan.commands.clone(),
                closes_on: None,
                network: None,
                enforcement: None,
                egress: None,
                signature: None,
            },
            (Question::Plan(_), 'n') => ClientMessage::DeclinePlan,
            (
                &Question::Limit {
                    turn, step, index, ..
                },
                key @ ('m' | 'a' | 'n'),
            ) => ClientMessage::ExtendLimit {
                turn,
                step,
                index,
                answer: match key {
                    'm' => Extension::More,
                    'a' => Extension::Session,
                    _ => Extension::Stop,
                },
            },
            _ => return None,
        };
        self.asked = None;
        Some(Action::Send(message))
    }

    // ---- the rows that are redrawn -----------------------------------------

    pub fn live(&self, cols: usize, lines: usize, now: Instant) -> Live {
        let mut rows = Vec::new();
        // A row as wide as the screen leaves the cursor in no cell of it.
        let cols = cols.saturating_sub(1).max(10);

        let doing = match self.reply.tail() {
            Ok(line) => {
                let line = plain(line);
                if !line.is_empty() {
                    let wrapped = wrap(&line, cols);
                    let from = wrapped.len().saturating_sub(lines / 3 + 1);
                    rows.extend(wrapped[from..].iter().cloned());
                }
                "working"
            }
            Err(doing) => doing,
        };
        if self.asked.is_none() {
            for call in &self.calls {
                rows.push(dim(&cut(&format!("· {}", call.what), cols)));
            }
        }
        if let Some(list) = &self.list {
            let mut live = list.live(cols, lines);
            live.cursor.0 += rows.len();
            rows.append(&mut live.rows);
            return Live { rows, ..live };
        }
        rows.push(String::new());

        if let Some(asked) = &self.asked {
            let (warning, question, keys) = keys_of(&asked.question);
            if let Some(warning) = warning {
                rows.extend(wrap(&warning, cols).iter().map(|row| yellow(row)));
            }
            rows.extend(asked_in(question, keys, cols - 1));
            if let Some(note) = self.note {
                rows.push(dim(&cut(note, cols)));
            }
            let last = rows.len() - 1;
            let end = width(&rows[last]) + 1;
            return Live {
                rows,
                cursor: (last, end),
            };
        }

        let (typed, (row, column)) = self.editor.rows(cols - 2);
        // A long prompt shows the part around the cursor.
        let room = (lines / 3).max(3);
        let from = row.saturating_sub(room - 1);
        let cursor = (rows.len() + row - from, column + 2);
        for (n, text) in typed.iter().enumerate().skip(from).take(room) {
            let mark = if n == 0 { "> " } else { "  " };
            rows.push(format!("{mark}{}", plain(text)));
        }
        let offered = self.offered();
        let last = offered.len().saturating_sub(1);
        for (n, file) in offered.iter().enumerate() {
            let path = cut(&plain(&file.path), cols - 2);
            rows.push(match n == self.marked.min(last) {
                true => format!("› {}", bold(&path)),
                false => format!("  {}", dim(&path)),
            });
        }
        let seconds = |since: Instant| (now - since).as_secs();
        let status = match (self.note, self.running, &self.asking) {
            (Some(note), ..) => note.to_string(),
            (None, None, None) if !offered.is_empty() => {
                "↑ ↓ · Tab or Enter picks · Esc".to_string()
            }
            (None, Some(since), _) => format!("{doing} {}s · Esc stops", seconds(since)),
            (None, None, Some((ask, since))) => format!("{} {}s", ask.doing(), seconds(*since)),
            (None, None, None) => {
                let window = self.window.map(taken).unwrap_or_default();
                format!(
                    "{} · {}{window} · /help · Ctrl-D leaves",
                    self.model, self.folder
                )
            }
        };
        rows.push(dim(&cut(&status, cols)));
        Live { rows, cursor }
    }
}

/// A command and what follows it. A path is not one, nor is anything of more
/// than a line: `/usr/bin/python3 is missing` is a prompt.
fn command(text: &str) -> Option<(&str, &str)> {
    let text = text.trim_end();
    let (word, rest) = text.split_once(' ').unwrap_or((text, ""));
    let name = word.strip_prefix('/')?;
    let is_one =
        !text.contains('\n') && !name.is_empty() && name.chars().all(|c| c.is_ascii_lowercase());
    is_one.then_some((word, rest.trim()))
}

/// How much of the window the last turn sent.
fn taken((sent, window): Window) -> String {
    let short = |tokens: u32| match tokens {
        0..1000 => tokens.to_string(),
        1000..10_000 => format!("{:.1}k", f64::from(tokens) / 1000.0),
        _ => format!("{}k", tokens / 1000),
    };
    match window {
        Some(window) => {
            let percent = u64::from(sent) * 100 / u64::from(window);
            format!(" · {percent}% of {}", short(window))
        }
        None => format!(" · {} tokens", short(sent)),
    }
}

/// A warning, the question, and what each key says to it.
fn keys_of(question: &Question) -> (Option<String>, String, Vec<String>) {
    let keys = |keys: &[&str]| keys.iter().map(|key| key.to_string()).collect();
    match question {
        Question::Call { covers, unheld, .. } => (
            unheld.as_ref().map(|gap| format!("If you allow it: {gap}")),
            "Allow it?".to_string(),
            match covers {
                Some(covers) => vec![
                    "[y] once".to_string(),
                    format!("[s] {covers}, this session"),
                    format!("[p] {covers}, this project"),
                    "[n] no".to_string(),
                    "[x] never this session".to_string(),
                ],
                None => keys(&["[y] yes", "[n] no"]),
            },
        ),
        Question::Plan(_) => (
            None,
            "Approve this plan?".to_string(),
            keys(&["[y] yes", "[n] no"]),
        ),
        Question::Limit { used, more, .. } => (
            None,
            format!("{used} calls made, which is this turn's limit."),
            vec![
                format!("[m] {more} more"),
                "[a] no limit, this session".to_string(),
                "[n] stop".to_string(),
            ],
        ),
    }
}

/// The question and its keys in rows, a key never split between two.
fn asked_in(question: String, keys: Vec<String>, cols: usize) -> Vec<String> {
    let mut rows = wrap(&question, cols);
    for key in keys {
        let row = rows.last_mut().expect("never empty");
        if width(row) + 2 + width(&key) <= cols {
            row.push_str("  ");
            row.push_str(&key);
        } else {
            rows.extend(wrap(&format!("  {key}"), cols));
        }
    }
    rows
}

fn text_of<'a>(arguments: &'a Value, key: &str) -> Option<&'a str> {
    arguments.get(key).and_then(Value::as_str)
}

fn words(arguments: &Value, key: &str) -> Option<Vec<String>> {
    let list = arguments.get(key)?.as_array()?;
    Some(
        list.iter()
            .map(|word| match word.as_str() {
                Some(word) => quoted(word),
                None => word.to_string(),
            })
            .collect(),
    )
}

/// One word of a command line, quoted where a shell would need it to be: what
/// says that `"a b"` is one argument and not two.
fn quoted(word: &str) -> String {
    let bare = |c: char| c.is_alphanumeric() || "-_./=:,+@%".contains(c);
    match !word.is_empty() && word.chars().all(bare) {
        true => word.to_string(),
        false => format!("'{}'", word.replace('\'', "'\\''")),
    }
}

/// A call in one line. Anything with arguments nobody named here is shown with
/// them as they came.
fn describe(name: &str, arguments: &Value) -> String {
    let known = match name {
        "run_command" => words(arguments, "argv").map(|argv| {
            let cwd = text_of(arguments, "cwd")
                .map(|cwd| format!("  in {cwd}"))
                .unwrap_or_default();
            format!("{}{cwd}", argv.join(" "))
        }),
        "install" => words(arguments, "packages").map(|names| names.join(" ")),
        "read_file" => text_of(arguments, "path").map(|path| {
            match arguments.get("start_line").and_then(Value::as_u64) {
                Some(line) => format!("{path}:{line}"),
                None => path.to_string(),
            }
        }),
        "list_dir" => Some(text_of(arguments, "path").unwrap_or(".").to_string()),
        "write_file" | "edit_file" => text_of(arguments, "path").map(str::to_string),
        "git" => text_of(arguments, "action").map(|action| {
            let paths = words(arguments, "paths").unwrap_or_default();
            [Some(action), text_of(arguments, "name")]
                .into_iter()
                .flatten()
                .map(str::to_string)
                .chain(paths)
                .collect::<Vec<_>>()
                .join(" ")
        }),
        _ => None,
    };
    one_line(&format!(
        "{name}  {}",
        known.unwrap_or_else(|| arguments.to_string())
    ))
}

/// What a yes for the session or the project covers, as the server keeps it: a
/// program by its name, a write by its path, a commit by the repository. `None`
/// for a fetch and a push, which are asked every time.
fn covers(name: &str, arguments: &Value) -> Option<String> {
    let covered = match name {
        "git" if matches!(text_of(arguments, "action"), Some("fetch" | "push")) => return None,
        "git" => Some(".git"),
        "run_command" => arguments
            .get("argv")
            .and_then(|argv| argv.get(0))
            .and_then(Value::as_str),
        "install" => None,
        _ => text_of(arguments, "path"),
    };
    Some(one_line(covered.unwrap_or(name)))
}

/// What a call writes, which is what a person is asked about: the change where
/// the file is known, and all it says where it is not.
fn details(name: &str, arguments: &Value, file: &Now, most: usize) -> Vec<String> {
    let text = |key: &str| text_of(arguments, key).unwrap_or_default();
    let all = |mark: &str, text: &str| -> Vec<String> {
        plain(text)
            .lines()
            .map(|line| green(&format!("  {mark} {line}")))
            .collect()
    };
    let mut out = match (name, file) {
        ("git", _) => all("│", text("message")),
        ("write_file", Now::Text(was)) if was == text("content") => {
            vec![dim("  the same as the file is now")]
        }
        ("write_file", Now::Text(was)) => diff::drawn(was, text("content"), true),
        ("write_file", Now::Absent) => {
            let mut out = vec![dim("  a new file")];
            out.extend(all("+", text("content")));
            out
        }
        ("write_file", Now::Unknown) => all("+", text("content")),
        ("edit_file", file) => {
            let (old, new) = (text("old_string"), text("new_string"));
            match file {
                Now::Text(was) if !old.is_empty() && was.matches(old).count() == 1 => {
                    diff::drawn(was, &was.replacen(old, new, 1), true)
                }
                _ => diff::drawn(old, new, false),
            }
        }
        _ => Vec::new(),
    };
    if out.len() > most {
        let more = out.len() - most;
        out.truncate(most);
        out.push(yellow(&format!("  … {more} more lines, not shown")));
    }
    out
}

fn plan_lines(plan: &Plan) -> Vec<String> {
    let mut out = Vec::new();
    for (n, task) in plan.tasks.iter().enumerate() {
        out.push(format!("  {}. {}", n + 1, one_line(task)));
    }
    let mut list = |what: &str, items: &[String]| {
        if !items.is_empty() {
            out.push(format!("  {} {}", dim(what), one_line(&items.join(", "))));
        }
    };
    list("reads ", &plan.files);
    list("writes", &plan.writes);
    list("runs  ", &plan.commands);
    if plan.network {
        let hosts = match plan.egress.is_empty() {
            true => "any host".to_string(),
            false => plan.egress.join(", "),
        };
        list("network", &[hosts]);
    }
    out
}

/// The end of what a command printed: where a failing test says why.
fn tail(command: &CommandResult) -> Vec<String> {
    let mut text = plain(&command.stdout);
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(&plain(&command.stderr));
    let lines: Vec<&str> = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    let from = lines.len().saturating_sub(OUTPUT);
    let mut out = Vec::new();
    if from > 0 {
        out.push(dim(&format!("  … {from} lines before")));
    }
    out.extend(lines[from..].iter().map(|line| dim(&format!("  {line}"))));
    out
}

fn one_line(text: &str) -> String {
    plain(&text.replace('\n', "⏎"))
}

fn took(ms: u64) -> String {
    match ms {
        0..1000 => format!("{ms}ms"),
        1000..60_000 => format!("{:.1}s", ms as f64 / 1000.0),
        _ => format!("{}m {}s", ms / 60_000, ms % 60_000 / 1000),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn hear(app: &mut App, message: Value, now: Instant) {
        app.hear(
            serde_json::from_value(message).expect("a server message"),
            now,
        );
    }

    fn key(app: &mut App, c: char, now: Instant) -> Option<Action> {
        app.typed(
            Event::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)),
            now,
        )
    }

    fn held(app: &mut App, now: Instant) {
        hear(
            app,
            json!({"type": "call_held", "turn": 1, "step": 2, "name": "run_command",
                   "arguments": {"argv": ["python3", "-c", "a b"]}, "refused": "not listed"}),
            now,
        );
    }

    fn done(app: &mut App) -> String {
        app.take_done().join("\n")
    }

    #[test]
    fn a_key_typed_as_the_question_appears_does_not_answer_it() {
        let start = Instant::now();
        let mut app = App::new("here".into(), Destination::default());
        key(&mut app, 'e', start);
        held(&mut app, start);
        let at = |ms| start + Duration::from_millis(ms);
        assert!(key(&mut app, 's', at(50)).is_none());
        assert!(key(&mut app, 's', at(500)).is_some(), "settled since 50");

        // Still typing when it had been up for a while: not an answer either.
        held(&mut app, at(1000));
        assert!(key(&mut app, 'y', at(1300)).is_none());
        assert!(key(&mut app, 'y', at(1500)).is_none());
        assert!(app.typed(Event::Paste("y".into()), at(3000)).is_none());
        match key(&mut app, 'y', at(3000)) {
            Some(Action::Send(ClientMessage::AnswerCall {
                turn: 1,
                step: 2,
                allow: true,
                session: false,
                project: false,
                ..
            })) => {}
            other => panic!("{other:?}"),
        }
        assert_eq!(app.editor.text(), "e", "and none of it was typed");
    }

    #[test]
    fn each_key_is_the_answer_it_says() {
        for (c, wanted) in [
            ('y', (true, false, false)),
            ('s', (true, true, false)),
            ('p', (true, false, true)),
            ('n', (false, false, false)),
            ('x', (false, true, false)),
        ] {
            let start = Instant::now();
            let mut app = App::new("here".into(), Destination::default());
            held(&mut app, start);
            match key(&mut app, c, start + SETTLE) {
                Some(Action::Send(ClientMessage::AnswerCall {
                    allow,
                    session,
                    project,
                    ..
                })) => assert_eq!((allow, session, project), wanted, "{c}"),
                other => panic!("{c}: {other:?}"),
            }
        }
    }

    #[test]
    fn a_held_call_shows_all_of_what_it_would_do() {
        let now = Instant::now();
        let mut app = App::new("here".into(), Destination::default());
        held(&mut app, now);
        assert!(done(&mut app).contains("python3 -c 'a b'"));
        hear(
            &mut app,
            json!({"type": "call_held", "turn": 1, "step": 3, "name": "edit_file",
                   "arguments": {"path": "a.py", "old_string": "x = 1",
                                 "new_string": "x = 2\n\u{1b}[2Jy = 3"},
                   "refused": "not granted"}),
            now,
        );
        // A file that cannot be read: what the call says, all of it.
        app.compared((1, 3, None), &Now::Unknown, now);
        let said = done(&mut app);
        for line in ["- x = 1", "+ x = 2", "+ \\u{1b}[2Jy = 3", "not granted"] {
            assert!(said.contains(line), "{line}: {said}");
        }
        let rows = app.live(200, 40, now).rows.join("\n");
        assert!(rows.contains("[s] a.py, this session"), "{rows}");
        let narrow = app.live(40, 40, now).rows;
        for key in [
            "[y] once",
            "[s] a.py, this session",
            "[x] never this session",
        ] {
            assert!(narrow.iter().any(|row| row.contains(key)), "{narrow:?}");
        }
    }

    #[test]
    fn an_answer_given_in_the_page_takes_the_question_away() {
        let now = Instant::now();
        let mut app = App::new("here".into(), Destination::default());
        held(&mut app, now);
        hear(
            &mut app,
            json!({"type": "tool_result", "turn": 1, "step": 2, "name": "run_command",
                   "verdict": {"allowed": true, "rule": "asked", "enforced_by": {"by": "process"}},
                   "error": null, "output": "", "truncated": false, "duration_ms": 3}),
            now,
        );
        assert!(key(&mut app, 'y', now + SETTLE).is_none());
        assert_eq!(app.editor.text(), "y");
    }

    #[test]
    fn a_prompt_refused_goes_back_to_where_it_was_typed() {
        let now = Instant::now();
        let mut app = App::new("here".into(), Destination::default());
        app.editor.insert("do it");
        let enter = Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(matches!(
            app.typed(enter, now),
            Some(Action::Send(ClientMessage::Prompt { text, .. })) if text == "do it"
        ));
        hear(
            &mut app,
            json!({"type": "refused", "request": "prompt", "reason": "pending", "detail": "a plan waits"}),
            now,
        );
        assert_eq!(app.editor.text(), "do it");
        assert!(!app.is_running());
    }

    #[test]
    fn a_turn_is_its_prose_its_calls_and_how_it_ended() {
        let now = Instant::now();
        let mut app = App::new("here".into(), Destination::default());
        for message in [
            json!({"type": "turn_started", "turn": 1, "prompt": "look"}),
            json!({"type": "token", "turn": 1, "text": "Looking.\n```tool\n{\"name\":\"list_dir\","}),
            json!({"type": "token", "turn": 1, "text": "\"arguments\":{}}\n```"}),
            json!({"type": "tool_call", "turn": 1, "step": 1, "name": "list_dir", "arguments": {}}),
            json!({"type": "ended", "turn": 1, "reason": "cancelled", "usage": null}),
        ] {
            hear(&mut app, message, now);
        }
        let said = done(&mut app);
        assert!(
            said.contains("> look") && said.contains("Looking."),
            "{said}"
        );
        assert!(!said.contains("```"), "{said}");
        assert!(
            said.contains("list_dir  . not run") && said.contains("stopped"),
            "{said}"
        );
    }

    fn enter(app: &mut App, text: &str, now: Instant) -> Option<Action> {
        app.editor.set(text);
        app.typed(
            Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            now,
        )
    }

    fn hello(app: &mut App, session: &str, model: &str, now: Instant) {
        hear(
            app,
            json!({"type": "hello", "protocol": 1, "backend": "mock", "model": model,
                   "turn": null, "session": session}),
            now,
        );
    }

    #[test]
    fn a_path_is_a_prompt_and_not_a_command() {
        assert_eq!(command("/model qwen 4"), Some(("/model", "qwen 4")));
        for text in [
            "/usr/bin/python3 is missing",
            "/new\nand more",
            "/",
            " /new",
            "new",
        ] {
            assert_eq!(command(text), None, "{text}");
        }
        let now = Instant::now();
        let mut app = App::new("here".into(), Destination::default());
        assert!(enter(&mut app, "/nwe", now).is_none());
        assert_eq!(app.editor.text(), "/nwe", "and what was typed stays");
    }

    #[test]
    fn a_model_is_picked_from_a_list_and_moves_a_session_that_was_used() {
        let now = Instant::now();
        let mut app = App::new("here".into(), Destination::default());
        hello(&mut app, "s1", "small", now);
        let to = |model: &str| Destination {
            provider: Some("here".into()),
            model: Some(model.into()),
        };
        let choices = || {
            ["small", "large"]
                .map(|model| Choice {
                    label: model.into(),
                    note: "here".into(),
                    pick: Pick::Model(to(model)),
                })
                .to_vec()
        };
        let pick = |app: &mut App| {
            match enter(app, "/model lar", now) {
                Some(Action::Ask(Ask::Models { current })) => assert_eq!(current, "s1"),
                other => panic!("{other:?}"),
            }
            app.offer(choices(), Vec::new());
            let rows = app.live(80, 24, now).rows.join("\n");
            assert!(rows.contains("large") && !rows.contains("small"), "{rows}");
            match app.typed(
                Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
                now,
            ) {
                Some(Action::Ask(ask)) => ask,
                other => panic!("{other:?}"),
            }
        };
        // Nothing was asked yet, so there is no history to take along.
        assert_eq!(pick(&mut app), Ask::Start(to("large")));
        app.failed("no such model");

        hear(
            &mut app,
            json!({"type": "turn_started", "turn": 1, "prompt": "hi"}),
            now,
        );
        hear(
            &mut app,
            json!({"type": "ended", "turn": 1, "reason": "stop", "usage": null}),
            now,
        );
        let id = "s1".to_string();
        assert_eq!(
            pick(&mut app),
            Ask::Move {
                id,
                to: to("large")
            }
        );
        done(&mut app);
        hello(&mut app, "s1", "large", now);
        app.moved();
        assert_eq!(
            done(&mut app)
                .matches("from here on, large at here")
                .count(),
            1
        );
        // And a new one goes where the last one was sent.
        match enter(&mut app, "/new", now) {
            Some(Action::Ask(Ask::Start(there))) => assert_eq!(there, to("large")),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn an_answer_nobody_waits_for_does_nothing() {
        let now = Instant::now();
        let mut app = App::new("here".into(), Destination::default());
        enter(&mut app, "/resume", now);
        let esc = Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(matches!(app.typed(esc.clone(), now), Some(Action::Forget)));
        app.offer(Vec::new(), Vec::new());
        assert_eq!(done(&mut app), "");
        // What changes something is waited for.
        enter(&mut app, "/new", now);
        assert!(app.typed(esc, now).is_none());
        assert!(app.is_busy());
    }

    #[test]
    fn a_session_picked_up_shows_what_was_said_and_asks_what_was_asked() {
        let now = Instant::now();
        let mut app = App::new("here".into(), Destination::default());
        let mut view = SessionView::new("s2", "mock", "small");
        for (at, message) in [
            json!({"type": "turn_started", "turn": 1, "prompt": "añade 日本"}),
            json!({"type": "token", "turn": 1, "text": "Sí, 日本.\n"}),
            json!({"type": "tool_call", "turn": 1, "step": 1, "name": "list_dir", "arguments": {}}),
            json!({"type": "tool_result", "turn": 1, "step": 1, "name": "list_dir",
                   "verdict": {"allowed": true, "rule": "r", "enforced_by": {"by": "process"}},
                   "error": null, "output": "", "truncated": false, "duration_ms": 3}),
            json!({"type": "token", "turn": 1, "text": "Ahora escribo."}),
            json!({"type": "tool_call", "turn": 1, "step": 2, "name": "write_file",
                   "arguments": {"path": "a.py", "content": "x"}}),
            json!({"type": "call_held", "turn": 1, "step": 2, "name": "write_file",
                   "arguments": {"path": "a.py", "content": "x"}, "refused": "not granted"}),
        ]
        .into_iter()
        .enumerate()
        {
            view.apply_protocol(at as u64, &serde_json::from_value(message).unwrap());
        }
        let hello = serde_json::from_value(
            json!({"type": "hello", "protocol": 1, "backend": "mock", "model": "small",
                   "turn": 1, "session": "s2"}),
        )
        .unwrap();
        app.joined(hello, Some(&view), now);
        app.compared((1, 2, None), &Now::Absent, now);
        let said = done(&mut app);
        let mut from = 0;
        for line in [
            "> añade 日本",
            "Sí, 日本.",
            "list_dir",
            "Ahora escribo.",
            "write_file  a.py",
        ] {
            let at = said[from..].find(line);
            from += at.unwrap_or_else(|| panic!("no {line} after {from}: {said}"));
        }
        assert!(matches!(
            key(&mut app, 'y', now + SETTLE),
            Some(Action::Send(ClientMessage::AnswerCall { step: 2, .. }))
        ));
    }

    fn press(
        app: &mut App,
        code: KeyCode,
        modifiers: KeyModifiers,
        now: Instant,
    ) -> Option<Action> {
        app.typed(Event::Key(KeyEvent::new(code, modifiers)), now)
    }

    fn write_held(app: &mut App, now: Instant) {
        hear(
            app,
            json!({"type": "call_held", "turn": 1, "step": 1, "name": "write_file",
                   "arguments": {"path": "a.py", "content": "one\nTWO\n"}, "refused": "not granted"}),
            now,
        );
    }

    /// Asked about before it is shown, a `y` would be to something unseen.
    #[test]
    fn a_held_write_is_asked_about_once_its_change_is_shown() {
        let now = Instant::now();
        let mut app = App::new("here".into(), Destination::default());
        hello(&mut app, "s1", "small", now);
        write_held(&mut app, now);
        let [Want::File { path, call, .. }] = &app.wants()[..] else {
            panic!("the file is not looked at");
        };
        assert_eq!(path, "a.py");
        let call = *call;
        assert!(key(&mut app, 'y', now + SETTLE).is_none());
        assert_eq!(app.editor.text(), "y");

        let shown = now + SETTLE;
        app.compared((9, 9, None), &Now::Absent, shown);
        app.compared(call, &Now::Text("one\ntwo\n".into()), shown);
        let said = done(&mut app);
        assert!(said.contains("1   one"), "{said}");
        assert!(
            said.contains("2 - two") && said.contains("2 + TWO"),
            "{said}"
        );
        // The pause counts from when it was asked, and not from when it was held.
        assert!(key(&mut app, 'y', shown).is_none());
        assert!(matches!(
            key(&mut app, 'y', shown + SETTLE),
            Some(Action::Send(ClientMessage::AnswerCall { .. }))
        ));
    }

    #[test]
    fn a_held_write_whose_turn_ended_is_not_asked_about() {
        let now = Instant::now();
        let mut app = App::new("here".into(), Destination::default());
        hello(&mut app, "s1", "small", now);
        write_held(&mut app, now);
        hear(
            &mut app,
            json!({"type": "ended", "turn": 1, "reason": "cancelled", "usage": null}),
            now,
        );
        app.compared((1, 1, None), &Now::Absent, now);
        assert!(app.asked.is_none());
    }

    #[test]
    fn a_write_nobody_was_asked_about_says_what_it_did() {
        let now = Instant::now();
        let mut app = App::new("here".into(), Destination::default());
        let content = "line\n".repeat(50);
        hear(
            &mut app,
            json!({"type": "tool_call", "turn": 1, "step": 1, "name": "write_file",
                   "arguments": {"path": "a.py", "content": content}}),
            now,
        );
        hear(
            &mut app,
            json!({"type": "tool_result", "turn": 1, "step": 1, "name": "write_file",
                   "verdict": {"allowed": true, "rule": "asked", "enforced_by": {"by": "process"}},
                   "error": null, "output": "", "truncated": false, "duration_ms": 3}),
            now,
        );
        let said = done(&mut app);
        assert!(
            said.contains("+ line") && said.contains("30 more lines"),
            "{said}"
        );
    }

    #[test]
    fn a_file_is_picked_as_it_is_typed_and_goes_with_the_prompt() {
        let now = Instant::now();
        let mut app = App::new("here".into(), Destination::default());
        hello(&mut app, "s1", "small", now);
        let none = KeyModifiers::NONE;
        for c in "fix @car".chars() {
            key(&mut app, c, now);
        }
        assert!(matches!(&app.wants()[..], [Want::Files { .. }]));
        let file = |path: &str| File {
            path: path.into(),
            bytes: 9000,
        };
        app.listed(
            vec![file("card.py"), file("cart.py"), file("other.py")],
            now,
        );
        let rows = app.live(100, 24, now).rows.join("\n");
        assert!(
            rows.contains("cart.py") && !rows.contains("other.py"),
            "{rows}"
        );
        press(&mut app, KeyCode::Down, none, now);
        assert!(press(&mut app, KeyCode::Enter, none, now).is_none());
        assert_eq!(app.editor.text(), "fix @cart.py ");
        assert!(matches!(
            press(&mut app, KeyCode::Enter, none, now),
            Some(Action::Send(ClientMessage::Prompt { files, .. })) if files == ["cart.py"]
        ));
        hear(
            &mut app,
            json!({"type": "grounded", "turn": 1, "spans": [{"spec": "cart.py", "origin": "attached"},
                                                             {"spec": "x.py", "origin": "selected"}]}),
            now,
        );
        let said = done(&mut app);
        assert!(said.contains("with cart.py, the first 8 KB of 8"), "{said}");
        assert!(!said.contains("x.py"), "{said}");
    }

    /// Pasted whole, a prompt may be sent before the files are known.
    #[test]
    fn a_prompt_sent_before_the_files_came_waits_for_them() {
        let now = Instant::now();
        let mut app = App::new("here".into(), Destination::default());
        hello(&mut app, "s1", "small", now);
        app.typed(Event::Paste("fix @a.py".into()), now);
        assert!(press(&mut app, KeyCode::Enter, KeyModifiers::NONE, now).is_none());
        let file = File {
            path: "a.py".into(),
            bytes: 1,
        };
        assert!(matches!(
            app.listed(vec![file], now),
            Some(Action::Send(ClientMessage::Prompt { files, .. })) if files == ["a.py"]
        ));
    }

    #[test]
    fn a_prompt_sent_before_is_found_and_written_again() {
        let now = Instant::now();
        let mut app = App::new("here".into(), Destination::default());
        app.editor
            .remember(vec!["first one".into(), "second\none".into()]);
        press(&mut app, KeyCode::Up, KeyModifiers::NONE, now);
        assert_eq!(app.editor.text(), "second\none");
        app.editor.clear();
        press(&mut app, KeyCode::Char('r'), KeyModifiers::CONTROL, now);
        for c in "first".chars() {
            key(&mut app, c, now);
        }
        assert!(press(&mut app, KeyCode::Enter, KeyModifiers::NONE, now).is_none());
        assert_eq!(app.editor.text(), "first one");
    }

    #[test]
    fn the_window_is_read_once_a_turn_and_said() {
        let now = Instant::now();
        let mut app = App::new("here".into(), Destination::default());
        hello(&mut app, "s1", "small", now);
        assert_eq!(app.wants(), []);
        hear(
            &mut app,
            json!({"type": "ended", "turn": 1, "reason": "stop", "usage": null}),
            now,
        );
        let session = "s1".to_string();
        assert_eq!(app.wants(), [Want::Window { session }]);
        assert_eq!(app.wants(), []);
        app.measured(Some((8_192, Some(32_768))));
        let rows = app.live(100, 24, now).rows.join("\n");
        assert!(rows.contains("25% of 32k"), "{rows}");
        assert_eq!(taken((950, None)), " · 950 tokens");
    }
}
