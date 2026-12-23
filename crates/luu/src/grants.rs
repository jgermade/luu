//! What a draft may still do when its floor refuses a call: ask a person, or
//! run what a person already allowed for the session.
//!
//! Step 2a of `RECORD/2026-10-22.policies-not-postures.WIP.md`. Asked in a
//! draft only — inside an approved job the plan is what was approved.
//!
//! **Two zones since 2026-10-23**: what a list allows runs, what it denies is
//! never asked, and *everything else is asked* — the `ask` zone went, since
//! it said what no list now says anyway, and the loader refuses one. So:
//!
//! - **a write** the floor refused, inside the working directory and under no
//!   files `deny`: the write tools check their path before they touch it, so
//!   a yes runs the same call with the folder writable;
//! - **a command** the floor does not run because the shell list does not
//!   allow it, and does not deny it. A yes runs it **with everything it
//!   implies**: the folder writable and the session's network, as decided on
//!   2026-10-23 and to be looked at again.
//!
//! Outside the working directory nothing is asked: the folder is the
//! boundary. A command that names one it could not read is not asked either.
//!
//! A person answers once, or for the session; for the session a yes runs what
//! it covers without asking again, and — since protocol 11 — a no refuses it
//! without asking again, until either is taken back.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};

use agent_core::agent::{Ceiling, Escalation};
use agent_core::protocol::{Grant, GrantKind, GrantScope};
use agent_core::sandbox::{Access, Authority, Enforcement, Sandbox};
use agent_core::tools::command::find_program;
use agent_core::tools::{ToolCall, git, writes_one_path};

use crate::policies::Resolved;

/// What a person answered for the session and is still in force: what runs
/// without asking, and what is refused without asking. Never both for one
/// thing: an answer in force means nobody is asked about it again.
#[derive(Debug, Default)]
pub struct Answers {
    pub allowed: BTreeSet<Grant>,
    pub forbidden: BTreeSet<Grant>,
}

impl Answers {
    /// What a session's list leaves in force: every answer not taken back.
    pub fn in_force(list: &[agent_core::api::SessionAnswer]) -> Self {
        let mut answers = Self::default();
        for answer in list.iter().filter(|answer| answer.holds()) {
            answers.give(answer.grant(), answer.allow);
        }
        answers
    }

    /// A yes or a no for the session. Whether it is news.
    pub fn give(&mut self, grant: Grant, allow: bool) -> bool {
        let (to, from) = match allow {
            true => (&mut self.allowed, &mut self.forbidden),
            false => (&mut self.forbidden, &mut self.allowed),
        };
        from.remove(&grant);
        to.insert(grant)
    }

    /// Takes back whatever is in force for `grant`. Whether there was one.
    pub fn take_back(&mut self, grant: &Grant) -> bool {
        // Both, not either: `|` rather than `||`.
        self.allowed.remove(grant) | self.forbidden.remove(grant)
    }

    pub fn clear(&mut self) {
        self.allowed.clear();
        self.forbidden.clear();
    }
}

/// [`Answers`], shared between the turn that asks and the socket that takes
/// one back.
pub type Answered = Arc<Mutex<Answers>>;

/// How far a refused call in a draft may go.
pub struct DraftCeiling {
    /// The session's sandbox with its working directory writable, stamped as
    /// a person's: what a yes to a write runs under, and what a yes to a
    /// command starts from.
    wider: Sandbox,
    /// Programs the shell list denies: never asked.
    denied_commands: Vec<String>,
    /// Paths the files list denies, relative to the working directory: never
    /// asked to be written.
    denied_paths: Vec<String>,
    answers: Answered,
    /// What was allowed always in this project — `[project."<folder>"]` — as
    /// read when the turn began.
    project: BTreeSet<Grant>,
    /// Inside an approved job, where the plan is what was approved: only what
    /// no plan can say is asked, a fetch and a push.
    in_a_job: bool,
    /// The `PATH` programs are looked up in where the calls run on this
    /// machine. `None` in a container, whose programs and folders are not this
    /// machine's to look up.
    path: Option<OsString>,
}

impl DraftCeiling {
    pub fn new(
        session: &Sandbox,
        environment: Option<&Resolved>,
        answers: Answered,
        authority: Authority,
    ) -> Self {
        let mut policy = session.to_policy();
        crate::policies::widen(
            &mut policy,
            Some(session.base()),
            std::iter::once(agent_core::sandbox::PathRule::new(
                ".",
                agent_core::sandbox::Access::ReadWrite,
            )),
        );
        let wider = Sandbox::new(&policy, session.base())
            .unwrap_or_else(|_| session.clone())
            .under(authority);
        Self {
            wider,
            denied_commands: environment
                .map(|environment| environment.shell().deny.clone())
                .unwrap_or_default(),
            denied_paths: environment
                .map(|environment| environment.files().deny.clone())
                .unwrap_or_default(),
            answers,
            project: BTreeSet::new(),
            in_a_job: false,
            path: None,
        }
    }

    /// Where the calls run on this machine. Not the default: a container's
    /// paths looked up here would be the wrong ones, and one that is missing
    /// here cannot be granted.
    pub fn on_this_machine(mut self, path: Option<OsString>) -> Self {
        self.path = path;
        self
    }

    /// Whether `call` names a working directory no yes would let it read, so
    /// that asking would be a question whose answer changes nothing.
    fn works_out_of_reach(&self, call: &ToolCall) -> bool {
        self.path.is_some()
            && call.name == "run_command"
            && call
                .arguments
                .get("cwd")
                .and_then(|cwd| cwd.as_str())
                .is_some_and(|cwd| {
                    !self
                        .wider
                        .check_path(Path::new(cwd), Access::Read)
                        .verdict
                        .allowed
                })
    }

    /// For a job's turn rather than a draft's.
    pub fn in_a_job(mut self) -> Self {
        self.in_a_job = true;
        self
    }

    /// With what this project allows always. Asked after the session's own
    /// answers, so a no for the session still refuses what the project allows.
    pub fn with_project(mut self, project: BTreeSet<Grant>) -> Self {
        self.project = project;
        self
    }
}

impl Ceiling for DraftCeiling {
    fn escalate(&self, call: &ToolCall, refused_under: &Sandbox) -> Escalation {
        // Every time: no answer for the session or the project covers what
        // leaves this machine. See `agent_core::tools::git`.
        if reaches_the_remote(call) {
            return Escalation::Ask(self.wider.clone());
        }
        if self.in_a_job {
            return Escalation::Refused;
        }
        let Some(grant) = grant_for(call, refused_under.base()) else {
            return Escalation::Refused;
        };
        let wider = match grant.kind {
            // `git`'s own writes, which its refusal says a person decides.
            GrantKind::Write if call.name == "git" => self.wider.clone(),
            GrantKind::Write => {
                // Refused for something other than where it writes: the same
                // refusal under any sandbox, so nobody is asked. Nor is a write
                // outside the folder, or one a files `deny` covers.
                if writes_one_path(call, refused_under)
                    || !writes_one_path(call, &self.wider)
                    || denied(&self.denied_paths, &grant.target)
                {
                    return Escalation::Refused;
                }
                self.wider.clone()
            }
            GrantKind::Command => {
                let program = grant.target.as_str();
                if self.denied_commands.iter().any(|denied| denied == program)
                    || self.works_out_of_reach(call)
                {
                    return Escalation::Refused;
                }
                let mut policy = self.wider.to_policy();
                policy.allow_command(program);
                let Ok(mut sandbox) = Sandbox::new(&policy, self.wider.base()) else {
                    return Escalation::Refused;
                };
                // **A yes to a program is a yes to the file it is.** An
                // allowed command may execute the system's folders and no
                // other, so one from a Homebrew in the home, or from nvm, was
                // asked about and then refused. That one file is added, and
                // nothing beside it. See
                // `RECORD/2026-12-23.a-yes-runs-the-program-it-names.completed.md`.
                let elsewhere = self
                    .path
                    .as_deref()
                    .filter(|_| call.name == "run_command")
                    .and_then(|path| find_program(program, self.wider.base(), Some(path)))
                    .filter(|file| !sandbox.check_program(file).verdict.allowed);
                if let Some(file) = &elsewhere {
                    policy.allow(file, Access::Execute);
                    match Sandbox::new(&policy, self.wider.base()) {
                        Ok(reaching) => sandbox = reaching,
                        Err(_) => return Escalation::Refused,
                    }
                }
                // Already allowed and refused for something a yes would not
                // change. Allowed and refused all the same is the
                // kernel's gap — the one refusal left once the name passes —
                // which a yes may run past, below — or where it lives, above.
                let listed = refused_under
                    .commands()
                    .iter()
                    .any(|allowed| allowed == program);
                if listed && elsewhere.is_none() && refused_under.prepare_command(program).is_ok() {
                    return Escalation::Refused;
                }
                // **A person's yes runs what the kernel here cannot hold.**
                // Off Linux there is no Landlock and no seccomp, and under
                // `kernel` every command is refused — so a yes would be a
                // question whose answer changes nothing. The yes is the
                // person's, about this command, told before the click that
                // only its resource limits will hold it (`agent::unheld`), and
                // the verdict names the gap. What nobody answered is still
                // refused: the floor is not widened. See
                // `RECORD/2026-10-27.a-yes-runs-what-the-kernel-cannot-hold.completed.md`.
                if sandbox.prepare_command(program).is_err() {
                    policy.enforcement = Enforcement::BestEffort;
                    match Sandbox::new(&policy, self.wider.base()) {
                        Ok(lenient) => sandbox = lenient,
                        Err(_) => return Escalation::Refused,
                    }
                }
                sandbox.under(self.wider.authority().clone())
            }
        };
        // Only what could be asked about can have been answered, so a no for
        // the session is looked for here rather than before the lists.
        let answers = self
            .answers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if answers.forbidden.contains(&grant) {
            Escalation::Forbidden
        } else if answers.allowed.contains(&grant) {
            Escalation::Granted(wider, GrantScope::Session)
        } else if self.project.contains(&grant) {
            Escalation::Granted(wider, GrantScope::Project)
        } else {
            Escalation::Ask(wider)
        }
    }
}

/// Whether `call` is a fetch or a push.
fn reaches_the_remote(call: &ToolCall) -> bool {
    call.name == "git"
        && git::Action::of(&call.arguments).is_ok_and(|action| action.reaches_the_remote())
}

/// Whether `target` — relative to the working directory — is under a denied
/// path: the path itself or anything inside it.
fn denied(paths: &[String], target: &str) -> bool {
    let target = Path::new(target);
    paths.iter().any(|path| {
        let path = Path::new(path.trim_start_matches("./"));
        path.as_os_str() == "." || target.starts_with(path)
    })
}

/// What a session grant for `call` would be: the program `run_command` runs,
/// by its name — `apt-get` for `install` — or the path a file tool writes, relative to `base` where it is
/// under it. `None` for a call no grant is about.
pub fn grant_for(call: &ToolCall, base: &Path) -> Option<Grant> {
    match call.name.as_str() {
        "run_command" => {
            let program = call.arguments.get("argv")?.as_array()?.first()?.as_str()?;
            // A path is not a program's name: the allowlist names programs.
            (!program.is_empty() && !program.contains('/')).then(|| Grant {
                kind: GrantKind::Command,
                target: program.to_string(),
            })
        }
        // `install` is `apt-get` to the shell list: a yes to it is a yes to
        // the program it runs. See `agent_core::tools::install`.
        "install" => Some(Grant {
            kind: GrantKind::Command,
            target: agent_core::tools::install::APT.to_string(),
        }),
        // A commit or a branch: the repository, whatever files it is made of.
        "git" => git::Action::of(&call.arguments)
            .is_ok_and(|action| action.writes_the_repository())
            .then(|| Grant {
                kind: GrantKind::Write,
                target: ".git".to_string(),
            }),
        "write_file" | "edit_file" => {
            let path = call.arguments.get("path")?.as_str()?;
            Some(Grant {
                kind: GrantKind::Write,
                target: relative(base, Path::new(path)),
            })
        }
        _ => None,
    }
}

/// `path` without `.` and `..`, and relative to `base` where it is inside it:
/// `./src/../a.txt` and `/base/a.txt` are one grant.
fn relative(base: &Path, path: &Path) -> String {
    let joined = match path.is_absolute() {
        true => path.to_path_buf(),
        false => base.join(path),
    };
    let mut clean = PathBuf::new();
    for part in joined.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                clean.pop();
            }
            other => clean.push(other),
        }
    }
    match clean.strip_prefix(base) {
        Ok(inside) => inside.display().to_string(),
        Err(_) => clean.display().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policies::Zones;
    use agent_core::sandbox::{PathRule, SandboxPolicy};

    fn call(name: &str, arguments: serde_json::Value) -> ToolCall {
        ToolCall {
            name: name.into(),
            arguments,
        }
    }

    fn scratch(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("luu-grants-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        root.canonicalize().unwrap()
    }

    fn environment(shell: &str) -> Resolved {
        let text = format!(
            "{shell}\n[network.n]\n[files.f]\nallow = [{{ path = \".\", access = \"read-write\" }}]\n"
        );
        crate::provider::Config::from_toml(&text, "config.toml")
            .expect("the test's config")
            .policies()
            .compose(
                &crate::policies::Place::host(),
                Some("s"),
                Some("n"),
                Some("f"),
            )
            .expect("named")
    }

    fn sandboxes(root: &Path, environment: &Resolved) -> (Sandbox, Sandbox) {
        let session = Sandbox::new(&environment.policy, root).unwrap();
        let floor = session.read_only();
        (session, floor)
    }

    #[test]
    fn a_grant_names_the_program_or_the_path_as_one_thing() {
        let base = Path::new("/work/project");
        let run = call(
            "run_command",
            serde_json::json!({ "argv": ["npm", "install"] }),
        );
        assert_eq!(
            grant_for(&run, base),
            Some(Grant {
                kind: GrantKind::Command,
                target: "npm".into()
            })
        );
        let by_path = call(
            "run_command",
            serde_json::json!({ "argv": ["/usr/bin/npm"] }),
        );
        assert_eq!(
            grant_for(&by_path, base),
            None,
            "a path is not a program's name"
        );
        for path in ["src/../a.txt", "./a.txt", "/work/project/a.txt"] {
            let write = call(
                "write_file",
                serde_json::json!({ "path": path, "content": "" }),
            );
            assert_eq!(grant_for(&write, base).unwrap().target, "a.txt", "{path}");
        }
        assert_eq!(
            grant_for(
                &call("read_file", serde_json::json!({ "path": "a.txt" })),
                base
            ),
            None
        );
        // `install` is the program it runs, whatever it installs.
        assert_eq!(
            grant_for(
                &call("install", serde_json::json!({ "packages": ["jq"] })),
                base
            ),
            Some(Grant {
                kind: GrantKind::Command,
                target: "apt-get".into()
            })
        );
    }

    /// Two zones: what the list allows runs, what it denies is never asked,
    /// and everything else — what it names in neither — is.
    #[test]
    fn a_command_not_denied_is_asked_and_one_denied_is_not() {
        let root = scratch("commands");
        let environment = environment("[shell.s]\nallow = [\"ls\"]\ndeny = [\"curl\"]\n");
        let (session, floor) = sandboxes(&root, &environment);
        let answers = Answered::default();
        let ceiling = DraftCeiling::new(
            &session,
            Some(&environment),
            answers.clone(),
            Authority::Person(None),
        );
        let run = |program: &str| call("run_command", serde_json::json!({ "argv": [program] }));

        match ceiling.escalate(&run("git"), &floor) {
            Escalation::Ask(wider) => {
                assert!(wider.commands().iter().any(|c| c == "git"));
                assert_eq!(
                    wider.access_for(&root),
                    Some(Access::ReadWrite),
                    "with its writes"
                );
                assert!(matches!(wider.authority(), Authority::Person(None)));
            }
            _ => panic!("git is in ask"),
        }
        assert!(matches!(
            ceiling.escalate(&run("curl"), &floor),
            Escalation::Refused
        ));
        assert!(
            matches!(ceiling.escalate(&run("make"), &floor), Escalation::Ask(_)),
            "in no list: asked, since 2026-10-23"
        );
        // ls is allowed: where the kernel holds it the floor runs it, so a
        // refusal was for something a yes would not change; where it cannot,
        // the refusal was the kernel's, and a yes runs past it.
        match floor.prepare_command("ls") {
            Ok(_) => assert!(
                matches!(ceiling.escalate(&run("ls"), &floor), Escalation::Refused),
                "ls was not refused for its name, so a yes would change nothing"
            ),
            Err(_) => assert!(matches!(
                ceiling.escalate(&run("ls"), &floor),
                Escalation::Ask(_)
            )),
        }

        let git = Grant {
            kind: GrantKind::Command,
            target: "git".into(),
        };
        answers.lock().unwrap().give(git.clone(), true);
        assert!(matches!(
            ceiling.escalate(&run("git"), &floor),
            Escalation::Granted(_, GrantScope::Session)
        ));

        // A no for the session replaces the yes, and is refused unasked.
        answers.lock().unwrap().give(git.clone(), false);
        assert!(matches!(
            ceiling.escalate(&run("git"), &floor),
            Escalation::Forbidden
        ));
        // Taken back: asked again.
        assert!(answers.lock().unwrap().take_back(&git));
        assert!(
            !answers.lock().unwrap().take_back(&git),
            "nothing left to take"
        );
        assert!(matches!(
            ceiling.escalate(&run("git"), &floor),
            Escalation::Ask(_)
        ));
        // And a no never reaches past the lists: curl is denied, not forbidden.
        answers.lock().unwrap().give(
            Grant {
                kind: GrantKind::Command,
                target: "curl".into(),
            },
            false,
        );
        assert!(matches!(
            ceiling.escalate(&run("curl"), &floor),
            Escalation::Refused
        ));
    }

    /// A yes runs: whatever holds a command on this machine, the sandbox a
    /// person's yes runs it under can run it — the kernel where there is one,
    /// its resource limits where there is none — and the question says what
    /// will not hold it exactly where something will not.
    #[test]
    fn a_yes_to_a_command_can_run_it_here() {
        let root = scratch("unheld");
        let environment = environment("[shell.s]\nallow = [\"ls\"]\n");
        let (session, floor) = sandboxes(&root, &environment);
        let ceiling = DraftCeiling::new(
            &session,
            Some(&environment),
            Answered::default(),
            Authority::Person(None),
        );
        let git = call("run_command", serde_json::json!({ "argv": ["git"] }));
        let Escalation::Ask(wider) = ceiling.escalate(&git, &floor) else {
            panic!("git is asked")
        };
        assert!(wider.prepare_command("git").is_ok(), "a yes runs it");
        let held_here = session.prepare_command("ls").is_ok();
        assert_eq!(
            agent_core::agent::unheld(&git, &wider).is_none(),
            held_here,
            "said where the kernel cannot hold it, and only there"
        );
    }

    /// A program outside the system's folders, as a Homebrew in the home is.
    #[test]
    fn a_yes_reaches_the_file_the_program_is_and_nothing_beside_it() {
        let bin = scratch("elsewhere-bin");
        let name = format!("luu-elsewhere-{}", std::process::id());
        std::fs::write(bin.join(&name), "#!/bin/sh\n").unwrap();
        std::fs::write(bin.join("beside"), "#!/bin/sh\n").unwrap();
        let root = scratch("elsewhere");
        let environment = environment("[shell.s]\nallow = [\"ls\"]\n");
        let (session, floor) = sandboxes(&root, &environment);
        let ceiling = |path: Option<OsString>| {
            DraftCeiling::new(
                &session,
                Some(&environment),
                Answered::default(),
                Authority::Person(None),
            )
            .on_this_machine(path)
        };
        let run = call("run_command", serde_json::json!({ "argv": [name.clone()] }));
        let Escalation::Ask(wider) = ceiling(Some(bin.clone().into())).escalate(&run, &floor)
        else {
            panic!("it is asked")
        };
        let allowed = |file: &str| wider.check_program(&bin.join(file)).verdict.allowed;
        assert!(allowed(&name), "a yes runs the file it named");
        assert!(!allowed("beside"), "and nothing beside it");
        // In a container that file is not this machine's to grant.
        let Escalation::Ask(wider) = ceiling(None).escalate(&run, &floor) else {
            panic!("it is asked")
        };
        assert!(!wider.check_program(&bin.join(&name)).verdict.allowed);
    }

    /// A folder no yes would let it read is refused and not asked about, on
    /// this machine; one in the project, or a container's own, is asked.
    #[test]
    fn a_command_in_a_folder_out_of_reach_is_not_asked() {
        let away = scratch("away");
        let root = scratch("cwd");
        std::fs::create_dir(root.join("sub")).unwrap();
        let environment = environment("[shell.s]\nallow = [\"ls\"]\n");
        let (session, floor) = sandboxes(&root, &environment);
        let asked = |cwd: &str, here: bool| {
            let ceiling = DraftCeiling::new(
                &session,
                Some(&environment),
                Answered::default(),
                Authority::Person(None),
            )
            .on_this_machine(here.then(|| OsString::from("/usr/bin:/bin")));
            let run = call(
                "run_command",
                serde_json::json!({ "argv": ["git"], "cwd": cwd }),
            );
            matches!(ceiling.escalate(&run, &floor), Escalation::Ask(_))
        };
        let away = away.display().to_string();
        assert!(asked("sub", true));
        assert!(!asked(&away, true));
        assert!(asked(&away, false));
    }

    /// Row 52: what this project allows always runs without asking, reported
    /// as the project's; a no for the session still refuses it; and a project
    /// grant reaches nothing a list denies.
    #[test]
    fn what_the_project_allows_runs_unless_the_session_said_no() {
        let root = scratch("project");
        let environment = environment("[shell.s]\nallow = [\"ls\"]\ndeny = [\"curl\"]\n");
        let (session, floor) = sandboxes(&root, &environment);
        let project: BTreeSet<Grant> = ["git", "curl"]
            .into_iter()
            .map(|target| Grant {
                kind: GrantKind::Command,
                target: target.into(),
            })
            .collect();
        let answers = Answered::default();
        let ceiling = DraftCeiling::new(
            &session,
            Some(&environment),
            answers.clone(),
            Authority::Person(None),
        )
        .with_project(project);
        let run = |program: &str| call("run_command", serde_json::json!({ "argv": [program] }));
        assert!(matches!(
            ceiling.escalate(&run("git"), &floor),
            Escalation::Granted(_, GrantScope::Project)
        ));
        assert!(
            matches!(ceiling.escalate(&run("curl"), &floor), Escalation::Refused),
            "a list's deny is never asked, so a project grant cannot reach it"
        );
        answers.lock().unwrap().give(
            Grant {
                kind: GrantKind::Command,
                target: "git".into(),
            },
            false,
        );
        assert!(matches!(
            ceiling.escalate(&run("git"), &floor),
            Escalation::Forbidden
        ));
    }

    /// A resume puts back what the list leaves in force, yes and no.
    #[test]
    fn what_is_in_force_is_what_was_not_taken_back() {
        use agent_core::api::SessionAnswer;
        let answer = |target: &str, allow: bool, revoked: bool| SessionAnswer {
            kind: GrantKind::Command,
            target: target.into(),
            allow,
            turn: 1,
            step: 1,
            revoked,
        };
        let answers = Answers::in_force(&[
            answer("git", true, true),
            answer("npm", true, false),
            answer("curl", false, false),
            answer("make", false, true),
        ]);
        let names = |set: &BTreeSet<Grant>| -> Vec<String> {
            set.iter().map(|grant| grant.target.clone()).collect()
        };
        assert_eq!(names(&answers.allowed), ["npm"]);
        assert_eq!(names(&answers.forbidden), ["curl"]);
    }

    /// At the gate the approval is the person's yes, for the job: a plan may
    /// get whatever the lists do not deny, and never what they deny.
    #[test]
    fn the_gate_may_grant_what_the_lists_do_not_deny() {
        let root = scratch("gate");
        let text = "[shell.s]\nallow = [\"ls\"]\ndeny = [\"curl\"]\n\
                    [network.n]\n\
                    [files.f]\n";
        let environment = std::sync::Arc::new(
            crate::provider::Config::from_toml(text, "config.toml")
                .unwrap()
                .policies()
                .compose(
                    &crate::policies::Place::host(),
                    Some("s"),
                    Some("n"),
                    Some("f"),
                )
                .unwrap(),
        );
        let session = Sandbox::new(&environment.policy, &root).unwrap();
        let agency = crate::session::Agency::new(
            std::sync::Arc::new(agent_core::tools::Tools::standard()),
            std::sync::Arc::new(session),
            agent_core::agent::Limits::default(),
            None,
        )
        .with_composed(environment);
        assert!(
            !agency.sandbox.network(),
            "the session itself reaches nothing"
        );
        assert_eq!(
            agency.sandbox.access_for(&root),
            Some(Access::Read),
            "an empty files list still reads the folder"
        );

        let gate = agency.gate_sandbox(&["git".into(), "curl".into()]);
        assert!(
            gate.commands().iter().any(|c| c == "git"),
            "asked for by the plan, and in no list"
        );
        assert!(
            !gate.commands().iter().any(|c| c == "curl"),
            "denied stays denied"
        );
        assert!(gate.network(), "no host is denied");
        assert!(gate.egress().is_empty(), "so any");
        assert_eq!(gate.access_for(&root), Some(Access::ReadWrite));

        // A host denied keeps a plan to what is allowed: the egress list
        // cannot say *all but these*.
        let text = text.replace("[network.n]\n", "[network.n]\ndeny = [\"evil.example\"]\n");
        let denying = std::sync::Arc::new(
            crate::provider::Config::from_toml(&text, "config.toml")
                .unwrap()
                .policies()
                .compose(
                    &crate::policies::Place::host(),
                    Some("s"),
                    Some("n"),
                    Some("f"),
                )
                .unwrap(),
        );
        let session = Sandbox::new(&denying.policy, &root).unwrap();
        let agency = crate::session::Agency::new(
            std::sync::Arc::new(agent_core::tools::Tools::standard()),
            std::sync::Arc::new(session),
            agent_core::agent::Limits::default(),
            None,
        )
        .with_composed(denying);
        assert!(!agency.gate_sandbox(&[]).network());
    }

    /// A write inside the folder is asked, one a files `deny` covers is not,
    /// and one outside the folder is not: the folder is the boundary. The
    /// loader refuses a files `deny` until a command can be held to it (row
    /// 49), so the lists are built here without it.
    #[test]
    fn a_write_is_asked_inside_the_folder_and_not_where_it_is_denied() {
        let root = scratch("writes");
        let mut policies = crate::policies::Policies::default();
        policies.shell.insert("s".into(), Zones::default());
        policies.network.insert("n".into(), Zones::default());
        policies.files.insert(
            "f".into(),
            crate::policies::FilesList {
                deny: vec!["keys".into()],
                ..Default::default()
            },
        );
        let denying = policies
            .compose(
                &crate::policies::Place::host(),
                Some("s"),
                Some("n"),
                Some("f"),
            )
            .expect("composes");
        let (session, floor) = sandboxes(&root, &denying);
        let ceiling = DraftCeiling::new(
            &session,
            Some(&denying),
            Answered::default(),
            Authority::Person(None),
        );
        let write = |path: &str| {
            call(
                "write_file",
                serde_json::json!({ "path": path, "content": "x" }),
            )
        };
        assert!(matches!(
            ceiling.escalate(&write("notes.md"), &floor),
            Escalation::Ask(_)
        ));
        assert!(matches!(
            ceiling.escalate(&write("keys/id"), &floor),
            Escalation::Refused
        ));
        assert!(matches!(
            ceiling.escalate(&write("/etc/elsewhere"), &floor),
            Escalation::Refused
        ));
    }

    /// A commit is a write, and an answer for the session covers the next one.
    /// A fetch and a push are asked every time, whatever was answered, and are
    /// the only thing an approved job asks.
    #[test]
    fn a_push_is_asked_every_time_and_in_a_job_too() {
        let root = scratch("git");
        let (session, floor) = sandboxes(&root, &environment("[shell.s]\ngit = true"));
        let git = |action: &str| {
            call(
                "git",
                serde_json::json!({ "action": action, "paths": ["a"], "message": "m", "name": "n" }),
            )
        };
        let answers = Answered::default();
        let ceiling =
            || DraftCeiling::new(&session, None, answers.clone(), Authority::Person(None));
        for action in ["commit", "branch", "fetch", "push"] {
            assert!(matches!(
                ceiling().escalate(&git(action), &floor),
                Escalation::Ask(_)
            ));
        }
        assert_eq!(grant_for(&git("push"), &root), None);
        let grant = grant_for(&git("commit"), &root).unwrap();
        assert_eq!(grant.target, ".git");
        answers.lock().unwrap().give(grant, true);
        assert!(matches!(
            ceiling().escalate(&git("commit"), &floor),
            Escalation::Granted(_, GrantScope::Session)
        ));
        assert!(matches!(
            ceiling().escalate(&git("push"), &floor),
            Escalation::Ask(_)
        ));

        let job = session.clone().under(Authority::Plan(1));
        assert!(matches!(
            ceiling().in_a_job().escalate(&git("push"), &job),
            Escalation::Ask(_)
        ));
        for refused in [
            git("commit"),
            call("run_command", serde_json::json!({ "argv": ["curl"] })),
        ] {
            assert!(matches!(
                ceiling().in_a_job().escalate(&refused, &job),
                Escalation::Refused
            ));
        }
    }

    /// A posture — a policy file — has no lists, so nothing is denied: a
    /// command it does not allow is asked, as a write is.
    #[test]
    fn under_a_posture_what_it_does_not_allow_is_asked() {
        let root = scratch("posture");
        let policy = SandboxPolicy {
            paths: vec![PathRule::new(".", Access::ReadWrite)],
            commands: vec!["ls".into()],
            ..SandboxPolicy::default()
        };
        let session = Sandbox::new(&policy, &root).unwrap();
        let floor = session.read_only();
        let ceiling =
            DraftCeiling::new(&session, None, Answered::default(), Authority::Person(None));
        let write = call(
            "write_file",
            serde_json::json!({ "path": "a.txt", "content": "x" }),
        );
        assert!(matches!(
            ceiling.escalate(&write, &floor),
            Escalation::Ask(_)
        ));
        let run = call("run_command", serde_json::json!({ "argv": ["git"] }));
        assert!(matches!(ceiling.escalate(&run, &floor), Escalation::Ask(_)));
    }
}
