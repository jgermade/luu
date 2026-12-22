//! `git` — the project's repository, written and published from this machine.
//!
//! A session in a container has the project and none of the person's
//! credentials. This is what does git's part on the side that has them. Offered
//! only where a session's shell list says `git = true`. See
//! `RECORD/2026-12-22.git-from-the-host.WIP.md`.
//!
//! **What runs where.** `status`, `diff` and `log` are ordinary commands: they
//! run where the session's commands run, held as they are, with nothing
//! writable ([`Repo::reading`]). The rest runs here, and here the danger is
//! `.git` itself, which the model's commands may have written: a hook, an
//! `sshCommand`, a filter or a `url.insteadOf` in it is a program git would run
//! as the person. So:
//!
//! - **anything that reads the work tree or uses a credential runs in a
//!   repository of luu's own**, made for the one call ([`Own`]): it borrows the
//!   project's objects, and never its configuration but for the few settings
//!   named in [`KEPT`], which are values and not programs;
//! - the project's `.git` itself is touched only to read and move refs and to
//!   update its index, with hooks and `fsmonitor` off, which is all that those
//!   commands could run;
//! - **the files of a commit are read by luu**, one component at a time and
//!   following no symlink ([`read_beneath`]), and handed to git as bytes.
//!   `git add` would open them by path, and a container swapping a directory
//!   for a link to `~/.ssh` at the right moment would have the key committed;
//! - the remote's address is the one it had when the session began, and is in
//!   the question a person answers before anything is sent.
//!
//! **Who says yes.** A fetch and a push run only under
//! [`Authority::Person`]: asked every time, in a draft and in an approved job.
//! A commit and a branch are writes: asked in a draft, and in a job a commit
//! may hold what its plan may write.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use crate::sandbox::{Access, Applied, Authority, Sandbox, Verdict};

use super::{Tool, ToolCall, ToolFuture, ToolOutcome};

/// The local settings carried into luu's own repository: who commits, and how
/// a file's bytes become a blob's. None names a program or an address.
const KEPT: [&str; 6] = [
    "user.name",
    "user.email",
    "core.autocrlf",
    "core.eol",
    "core.ignorecase",
    "core.precomposeunicode",
];

/// What one commit may hold, so that a call on the wrong folder fails rather
/// than reading a disk.
const MOST_FILES: usize = 1_000;
const MOST_BYTES: u64 = 100 * 1024 * 1024;

/// How many commits a question lists before it only counts them.
const LISTED: usize = 10;

/// What a call asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Status(Vec<String>),
    Diff(Vec<String>),
    Log(Vec<String>),
    Commit { paths: Vec<String>, message: String },
    Branch(String),
    Fetch,
    Push,
}

impl Action {
    pub fn of(arguments: &Value) -> Result<Self, String> {
        let text = |key: &str| {
            arguments
                .get(key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(str::to_string)
        };
        let paths = || match arguments.get("paths") {
            None | Some(Value::Null) => Ok(Vec::new()),
            Some(Value::Array(paths)) => paths
                .iter()
                .map(|path| match path.as_str() {
                    Some(path) if !path.is_empty() => Ok(path.to_string()),
                    _ => Err("`paths` must be an array of paths".to_string()),
                })
                .collect(),
            Some(_) => Err("`paths` must be an array of paths".to_string()),
        };
        match text("action").as_deref() {
            Some("status") => Ok(Self::Status(paths()?)),
            Some("diff") => Ok(Self::Diff(paths()?)),
            Some("log") => Ok(Self::Log(paths()?)),
            Some("commit") => {
                let paths = paths()?;
                if paths.is_empty() {
                    return Err("commit needs `paths`: the files it is made of".into());
                }
                let message = text("message").ok_or("commit needs a `message`")?;
                Ok(Self::Commit { paths, message })
            }
            Some("branch") => Ok(Self::Branch(text("name").ok_or("branch needs a `name`")?)),
            Some("fetch") => Ok(Self::Fetch),
            Some("push") => Ok(Self::Push),
            Some(other) => Err(format!("`{other}` is not an action: {ACTIONS}")),
            None => Err(format!("`action` is required: {ACTIONS}")),
        }
    }

    /// Whether it uses the person's credentials and the network, and so is
    /// asked every time: no answer for the session or the project covers it.
    pub fn reaches_the_remote(&self) -> bool {
        matches!(self, Self::Fetch | Self::Push)
    }

    /// Whether it writes the repository and nothing else.
    pub fn writes_the_repository(&self) -> bool {
        matches!(self, Self::Commit { .. } | Self::Branch(_))
    }
}

const ACTIONS: &str = "one of status, diff, log, commit, branch, fetch, push";

/// Where the project's changes go.
#[derive(Clone, PartialEq, Eq)]
struct Remote {
    name: String,
    /// As git is given it: it may carry a token.
    url: String,
}

impl Remote {
    /// The address without a user's password or token in it.
    fn shown(&self) -> String {
        let Some((scheme, rest)) = self.url.split_once("://") else {
            return self.url.clone();
        };
        let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
        match host.rsplit_once('@') {
            // An ssh user is part of the address and no secret.
            Some((user, host)) if scheme == "ssh" && !user.contains(':') => {
                format!("{scheme}://{user}@{host}/{path}")
            }
            Some((_, host)) => format!("{scheme}://{host}/{path}"),
            None => self.url.clone(),
        }
    }

    /// `text` with the address in it as [`Self::shown`] gives it.
    fn hide(&self, text: &str) -> String {
        text.replace(&self.url, &self.shown())
    }
}

/// What a person was asked to let out, so that the yes is about that and not
/// about whatever the branch is by the time it comes.
#[derive(Clone, PartialEq, Eq)]
struct Offer {
    branch: String,
    commit: String,
}

/// What no command in a container may write: `base`'s `.git`, a folder or a
/// worktree's file. A hook left there runs when the *person* next uses git, so
/// this is every contained session's, with the `git` tool or without. `None`
/// where there is none to mount, and for a symlink, which would be mounted
/// somewhere else.
pub fn guarded(base: &Path) -> Option<PathBuf> {
    let git = base.join(".git");
    std::fs::symlink_metadata(&git)
        .is_ok_and(|about| !about.is_symlink())
        .then_some(git)
}

/// The session's repository, as it was when the session began.
pub struct Repo {
    base: PathBuf,
    /// Where luu's own repositories are made: a folder of luu's, which no
    /// session's commands may write.
    scratch: PathBuf,
    /// Why there is no repository here to work on.
    usable: Result<(), String>,
    remote: Result<Remote, String>,
    offered: Mutex<Option<Offer>>,
    /// The person's git configuration, as a test writes it.
    #[cfg(test)]
    global: Option<PathBuf>,
}

impl Repo {
    /// Reads `base`'s repository, once: the remote's address is this one for
    /// as long as the session lasts.
    pub async fn at(base: &Path, scratch: &Path) -> Self {
        let mut repo = Self {
            base: base.to_path_buf(),
            scratch: scratch.to_path_buf(),
            usable: Ok(()),
            remote: Err("there is no remote".into()),
            offered: Mutex::new(None),
            #[cfg(test)]
            global: scratch.parent().map(|dir| dir.join("gitconfig")),
        };
        repo.usable = repo.sound();
        if repo.usable.is_ok() {
            repo.remote = repo.find_remote().await;
        }
        repo
    }

    fn git_dir(&self) -> PathBuf {
        self.base.join(".git")
    }

    /// Whether `.git` is a repository of the ordinary kind: a directory here,
    /// with nothing in it that points somewhere else.
    fn sound(&self) -> Result<(), String> {
        let dir = self.git_dir();
        let kind = |path: &Path| std::fs::symlink_metadata(path).map(|m| m.file_type());
        match kind(&dir) {
            Ok(kind) if kind.is_dir() => {}
            Ok(_) => {
                return Err(
                    "`.git` is not a folder here: a worktree or a submodule is not \
                            supported"
                        .into(),
                );
            }
            Err(_) => {
                return Err(format!(
                    "{} is not the top of a git repository",
                    self.base.display()
                ));
            }
        }
        for name in ["commondir", "reftable", "objects/info/alternates"] {
            if kind(&dir.join(name)).is_ok() {
                return Err(format!(
                    "`.git/{name}` is there: this kind of repository is not supported"
                ));
            }
        }
        for name in ["HEAD", "config", "index", "packed-refs", "objects"] {
            if kind(&dir.join(name)).is_ok_and(|kind| kind.is_symlink()) {
                return Err(format!("`.git/{name}` is a symlink"));
            }
        }
        // Git would write through one of these.
        let mut left = vec![dir.join("refs"), dir.join("logs")];
        while let Some(path) = left.pop() {
            match kind(&path) {
                Ok(kind) if kind.is_symlink() => {
                    return Err(format!("`{}` is a symlink", path.display()));
                }
                Ok(kind) if kind.is_dir() => {
                    let entries = std::fs::read_dir(&path).map_err(|error| error.to_string())?;
                    left.extend(entries.flatten().map(|entry| entry.path()));
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// One local setting, as a value: nothing it includes is read.
    async fn setting(&self, key: &str) -> Option<String> {
        let file = self.git_dir().join("config");
        let out = self
            .git(
                &[],
                &[
                    "config",
                    "--no-includes",
                    "--file",
                    &file.display().to_string(),
                    "--get",
                    key,
                ],
                None,
            )
            .await
            .ok()?;
        let value = out.trim_end_matches('\n').to_string();
        (!value.is_empty()).then_some(value)
    }

    /// `origin`, or the only one there is.
    async fn find_remote(&self) -> Result<Remote, String> {
        let file = self.git_dir().join("config").display().to_string();
        let listed = self
            .git(
                &[],
                &[
                    "config",
                    "--no-includes",
                    "--file",
                    &file,
                    "--name-only",
                    "--get-regexp",
                    r"^remote\..*\.url$",
                ],
                None,
            )
            .await
            .unwrap_or_default();
        let mut names: Vec<&str> = listed
            .lines()
            .filter_map(|line| line.strip_prefix("remote.")?.strip_suffix(".url"))
            .collect();
        names.dedup();
        let name = match (names.contains(&"origin"), names.as_slice()) {
            (true, _) => "origin",
            (false, [only]) => only,
            (false, []) => return Err("the repository has no remote".into()),
            (false, _) => {
                return Err("the repository has several remotes and none is `origin`".into());
            }
        };
        if !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
            || name.starts_with(['-', '.'])
        {
            return Err(format!("`{name}` is not a remote's name this can use"));
        }
        let url = match self.setting(&format!("remote.{name}.pushurl")).await {
            Some(url) => url,
            None => self
                .setting(&format!("remote.{name}.url"))
                .await
                .ok_or("the remote has no address")?,
        };
        let remote = Remote {
            name: name.to_string(),
            url,
        };
        match is_remote_address(&remote.url) {
            true => Ok(remote),
            false => Err(format!(
                "the remote is `{}`: only an https or an ssh address is used",
                remote.shown()
            )),
        }
    }

    /// A read as the command it is, and the sandbox it runs in: this one with
    /// nothing writable, no network, and `git`. `None` for the actions that
    /// run on this side.
    pub fn reading(call: &ToolCall, sandbox: &Sandbox) -> Option<(ToolCall, Sandbox)> {
        let (own, paths): (&[&str], _) = match Action::of(&call.arguments).ok()? {
            Action::Status(paths) => (&["status", "--short", "--branch"], paths),
            Action::Diff(paths) => (
                &[
                    "diff",
                    "--no-ext-diff",
                    "--no-textconv",
                    "--no-color",
                    "HEAD",
                ],
                paths,
            ),
            Action::Log(paths) => (
                &[
                    "log",
                    "--max-count=20",
                    "--date=short",
                    "--format=%h %ad %an: %s",
                ],
                paths,
            ),
            _ => return None,
        };
        let mut argv = vec![
            "git",
            "--no-pager",
            "--no-optional-locks",
            "--literal-pathspecs",
            "-c",
            // The container's user may not be the folder's owner.
            "safe.directory=*",
        ];
        argv.extend(own);
        argv.push("--");
        let mut argv: Vec<String> = argv.into_iter().map(str::to_string).collect();
        argv.extend(paths);

        let mut policy = sandbox.read_only().to_policy();
        policy.commands = vec!["git".into()];
        policy.network = false;
        policy.egress.clear();
        let held = Sandbox::new(&policy, sandbox.base())
            .ok()?
            .under(sandbox.authority().clone());
        let call = ToolCall {
            name: "run_command".into(),
            arguments: json!({ "argv": argv }),
        };
        Some((call, held))
    }

    /// Everything that is not [`Self::reading`], on this machine.
    ///
    /// A refusal is what a person can say yes to. What no yes would change — no
    /// repository, no remote, a detached `HEAD` — is a failed call.
    pub async fn run(&self, arguments: &Value, sandbox: &Sandbox) -> ToolOutcome {
        let here = |what: &str| Verdict::allow(format!("git {what}"), Applied::Process);
        let action = match Action::of(arguments) {
            Ok(action) => action,
            Err(why) => return ToolOutcome::failed(here("was not run"), why),
        };
        // Again, and not only when the session began: it is the folder's
        // commands that could have changed it.
        if let Err(why) = self.usable.clone().and_then(|()| self.sound()) {
            return ToolOutcome::failed(here("was not run"), why);
        }
        let done = match action {
            Action::Commit { paths, message } => self.commit(&paths, &message, sandbox).await,
            Action::Branch(name) => self.branch(&name, sandbox).await,
            Action::Fetch => self.fetch(sandbox).await,
            Action::Push => self.push(sandbox).await,
            _ => Err(Not::Failed("a read runs where commands do".into())),
        };
        match done {
            Ok((rule, output)) => {
                ToolOutcome::ok(Verdict::allow(rule, Applied::Process), output + "\n")
            }
            Err(Not::Allowed(rule)) => ToolOutcome::denied(Verdict::deny(rule)),
            Err(Not::Failed(why)) => ToolOutcome::failed(here("failed"), why),
        }
    }

    async fn commit(&self, paths: &[String], message: &str, sandbox: &Sandbox) -> Done {
        self.may_write(paths, sandbox)?;
        for (name, what) in [
            ("MERGE_HEAD", "a merge"),
            ("CHERRY_PICK_HEAD", "a cherry-pick"),
            ("REVERT_HEAD", "a revert"),
            ("rebase-merge", "a rebase"),
            ("rebase-apply", "a rebase"),
        ] {
            if self.git_dir().join(name).exists() {
                return Err(Not::Failed(format!(
                    "{what} is under way: finish it by hand first"
                )));
            }
        }
        let (branch, head) = self.head().await?;
        let own = self.own().await?;
        let changed = own.changed(self, paths, head.as_deref()).await?;
        if changed.is_empty() {
            return Err(Not::Failed(format!(
                "nothing to commit in {}",
                paths.join(", ")
            )));
        }

        let entries = own.entries(self, &changed).await?;
        // The commit is `HEAD` and these files. What a person had staged stays
        // staged and out of it.
        let tree = own.tree(self, head.as_deref(), &entries).await?;
        if let Some(head) = &head {
            let before = own
                .git(self, &["rev-parse", &format!("{head}^{{tree}}")], None)
                .await?;
            if before.trim() == tree {
                return Err(Not::Failed(format!(
                    "nothing to commit in {}",
                    paths.join(", ")
                )));
            }
        }
        let mut argv = vec!["commit-tree", &tree, "-F", "-"];
        if let Some(head) = &head {
            argv.extend(["-p", head]);
        }
        let commit = own
            .git(self, &argv, Some(format!("{message}\n").into_bytes()))
            .await?
            .trim()
            .to_string();

        // The branch moves only from where it was read, or not at all.
        let reference = format!("refs/heads/{branch}");
        let from = head.unwrap_or_else(|| "0".repeat(commit.len()));
        self.theirs(
            &[
                "update-ref",
                "-m",
                "luu: commit",
                &reference,
                &commit,
                &from,
            ],
            None,
        )
        .await?;
        let index = self
            .theirs(&["update-index", "-z", "--index-info"], Some(entries))
            .await;

        let author = own
            .git(self, &["log", "-1", "--format=%an <%ae>", &commit], None)
            .await
            .unwrap_or_default();
        let mut said = format!(
            "committed {} to {branch} as {}: {} file{}",
            short(&commit),
            author.trim(),
            changed.len(),
            plural(changed.len()),
        );
        if let Err(Not::Failed(why) | Not::Allowed(why)) = index {
            said.push_str(&format!(
                "\nthe index was not updated, so the files still show as changed: {why}"
            ));
        }
        Ok((format!("git commit, under {}", sandbox.authority()), said))
    }

    async fn branch(&self, name: &str, sandbox: &Sandbox) -> Done {
        self.may_write(&[], sandbox)?;
        let reference = format!("refs/heads/{name}");
        let own = self.own().await?;
        if name.starts_with('-')
            || own
                .git(self, &["check-ref-format", &reference], None)
                .await
                .is_err()
        {
            return Err(Not::Failed(format!("`{name}` is not a branch's name")));
        }
        let (from, head) = self.head().await?;
        let head = head.ok_or_else(|| Not::Failed("there is no commit to branch from".into()))?;
        // Only a new one: going to a branch that is elsewhere means writing the
        // work tree, which is not this tool's.
        let new = "0".repeat(head.len());
        self.theirs(
            &["update-ref", "-m", "luu: branch", &reference, &head, &new],
            None,
        )
        .await
        .map_err(|_| {
            Not::Failed(format!(
                "`{name}` could not be made: a branch with that name, or under it, is there \
                     already"
            ))
        })?;
        self.theirs(
            &["symbolic-ref", "-m", "luu: branch", "HEAD", &reference],
            None,
        )
        .await?;
        Ok((
            format!("git branch, under {}", sandbox.authority()),
            format!("on {name}, made from {from} at {}", short(&head)),
        ))
    }

    async fn fetch(&self, sandbox: &Sandbox) -> Done {
        let remote = self.remote.clone().map_err(Not::Failed)?;
        if !matches!(sandbox.authority(), Authority::Person(_)) {
            return Err(Not::Allowed(format!(
                "a person decides each fetch: from {}, with this machine's git credentials",
                remote.shown()
            )));
        }
        let own = self.own().await?;
        self.lend_refs(&own).await?;
        let under = format!("refs/remotes/{}/", remote.name);
        own.git(
            self,
            &[
                "fetch",
                "--no-tags",
                "--no-recurse-submodules",
                "--no-auto-maintenance",
                "--no-write-fetch-head",
                "--quiet",
                "--",
                &remote.url,
                &format!("+refs/heads/*:{under}*"),
            ],
            None,
        )
        .await
        .map_err(|not| not.map(|why| remote.hide(&why)))?;

        let had = self.refs(&under, None).await?;
        let has = self.refs(&under, Some(&own)).await?;
        let mut moved = String::new();
        let mut said = Vec::new();
        for (name, commit) in &has {
            let before = had.get(name);
            if before != Some(commit) {
                moved.push_str(&format!("update {name} {commit}\n"));
                let branch = name.trim_start_matches("refs/remotes/");
                said.push(match before {
                    Some(before) => format!("{branch}: {} → {}", short(before), short(commit)),
                    None => format!("{branch}: new, {}", short(commit)),
                });
            }
        }
        if !moved.is_empty() {
            self.theirs(
                &["update-ref", "-m", "luu: fetch", "--stdin"],
                Some(moved.into_bytes()),
            )
            .await?;
        }
        if said.is_empty() {
            said.push("nothing new".into());
        }
        Ok((
            format!(
                "git fetch from {}, under {}",
                remote.shown(),
                sandbox.authority()
            ),
            said.join("\n"),
        ))
    }

    async fn push(&self, sandbox: &Sandbox) -> Done {
        let remote = self.remote.clone().map_err(Not::Failed)?;
        let (branch, head) = self.head().await?;
        let commit = head.ok_or_else(|| Not::Failed("there is no commit to push".into()))?;
        let offer = Offer {
            branch: branch.clone(),
            commit: commit.clone(),
        };
        let own = self.own().await?;
        self.lend_refs(&own).await?;

        if !matches!(sandbox.authority(), Authority::Person(_)) {
            let (count, commits) = self.unpublished(&own, &remote, &commit).await?;
            *self.offered() = Some(offer);
            return Err(Not::Allowed(format!(
                "a person decides each push: branch {branch} to {}, with this machine's git \
                 credentials. {}",
                remote.shown(),
                match count {
                    0 => "No commit is new there".to_string(),
                    _ => format!("{count} commit{}: {commits}", plural(count)),
                },
            )));
        }
        // The yes was to one commit of one branch, and the model's commands go
        // on running while a person reads.
        if self.offered().take() != Some(offer) {
            return Err(Not::Failed(
                "the branch is not where it was when a person was asked: nothing was pushed. \
                 Push again to ask about what is there now"
                    .into(),
            ));
        }
        own.git(
            self,
            &[
                "push",
                "--no-verify",
                "--no-follow-tags",
                "--no-recurse-submodules",
                "--no-signed",
                "--quiet",
                "--",
                &remote.url,
                &format!("{commit}:refs/heads/{branch}"),
            ],
            None,
        )
        .await
        .map_err(|not| not.map(|why| remote.hide(&why)))?;
        // What a push by hand leaves behind, so `status` says it is published.
        let _ = self
            .theirs(
                &[
                    "update-ref",
                    "-m",
                    "luu: push",
                    &format!("refs/remotes/{}/{branch}", remote.name),
                    &commit,
                ],
                None,
            )
            .await;
        Ok((
            format!(
                "git push to {}, under {}",
                remote.shown(),
                sandbox.authority()
            ),
            format!(
                "pushed {branch} at {} to {}",
                short(&commit),
                remote.shown()
            ),
        ))
    }

    fn offered(&self) -> std::sync::MutexGuard<'_, Option<Offer>> {
        self.offered
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Whether this sandbox lets the repository be written, with these files.
    fn may_write(&self, paths: &[String], sandbox: &Sandbox) -> Result<(), Not> {
        let authority = sandbox.authority();
        match authority {
            Authority::Person(_) => Ok(()),
            Authority::Draft(_) => Err(Not::Allowed(format!(
                "nothing is written to the repository under {authority}"
            ))),
            Authority::Policy | Authority::Plan(_) => {
                for path in paths {
                    let check = sandbox.check_path(Path::new(path), Access::ReadWrite);
                    if !check.verdict.allowed {
                        return Err(Not::Allowed(format!(
                            "a commit may hold what this may write: {}",
                            check.verdict.rule
                        )));
                    }
                }
                Ok(())
            }
        }
    }

    /// The branch `HEAD` is on, and its commit where it has one.
    async fn head(&self) -> Result<(String, Option<String>), Not> {
        let reference = self
            .theirs(&["symbolic-ref", "--quiet", "HEAD"], None)
            .await
            .map_err(|_| Not::Failed("HEAD is not on a branch".into()))?;
        let branch = reference
            .trim()
            .strip_prefix("refs/heads/")
            .ok_or_else(|| Not::Failed("HEAD is not on a branch".into()))?
            .to_string();
        let commit = self
            .theirs(&["rev-parse", "--quiet", "--verify", "HEAD^{commit}"], None)
            .await
            .ok()
            .map(|commit| commit.trim().to_string());
        Ok((branch, commit))
    }

    /// The commits `commit` has and the remote is not known to: how many, and
    /// the last few in a line.
    async fn unpublished(
        &self,
        own: &Own,
        remote: &Remote,
        commit: &str,
    ) -> Result<(usize, String), Not> {
        let known = format!("--remotes={}", remote.name);
        let count = own
            .git(
                self,
                &["rev-list", "--count", commit, "--not", &known],
                None,
            )
            .await?
            .trim()
            .parse()
            .unwrap_or(0);
        let listed = own
            .git(
                self,
                &[
                    "log",
                    "--no-show-signature",
                    &format!("--max-count={LISTED}"),
                    "--format=%h %s",
                    commit,
                    "--not",
                    &known,
                ],
                None,
            )
            .await?;
        let mut commits: Vec<&str> = listed.lines().collect();
        if count > commits.len() {
            commits.push("…");
        }
        Ok((count, commits.join("; ")))
    }

    /// Refs and where they are, in the project's repository or in luu's own.
    async fn refs(&self, under: &str, own: Option<&Own>) -> Result<BTreeMap<String, String>, Not> {
        let argv = ["for-each-ref", "--format=%(refname) %(objectname)", under];
        let listed = match own {
            Some(own) => own.git(self, &argv, None).await?,
            None => self.theirs(&argv, None).await?,
        };
        Ok(listed
            .lines()
            .filter_map(|line| line.split_once(' '))
            .map(|(name, commit)| (name.to_string(), commit.to_string()))
            .collect())
    }

    /// The project's branches in luu's repository, so that a transfer knows
    /// what both sides have.
    async fn lend_refs(&self, own: &Own) -> Result<(), Not> {
        let mut create = String::new();
        for under in ["refs/heads/", "refs/remotes/"] {
            for (name, commit) in self.refs(under, None).await? {
                create.push_str(&format!("create {name} {commit}\n"));
            }
        }
        own.git(self, &["update-ref", "--stdin"], Some(create.into_bytes()))
            .await?;
        Ok(())
    }

    /// A git command on the project's own `.git`: refs and the index, and
    /// nothing else. The two things in its configuration those could run are
    /// off in [`Self::git`], where they outrank it.
    async fn theirs(&self, argv: &[&str], stdin: Option<Vec<u8>>) -> Result<String, Not> {
        let dir = self.git_dir();
        // Who is written in the reflog, so that nothing the folder says is.
        let luu = PathBuf::from("luu");
        self.git(
            &[
                ("GIT_DIR", dir),
                ("GIT_WORK_TREE", self.base.clone()),
                ("GIT_COMMITTER_NAME", luu.clone()),
                ("GIT_COMMITTER_EMAIL", luu),
            ],
            argv,
            stdin,
        )
        .await
    }

    async fn own(&self) -> Result<Own, Not> {
        let io = |error: std::io::Error| Not::Failed(format!("luu's own repository: {error}"));
        static MADE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let made = MADE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        std::fs::create_dir_all(&self.scratch).map_err(io)?;
        let format = self
            .setting("extensions.objectformat")
            .await
            .unwrap_or_else(|| "sha1".into());
        let own = Own {
            dir: self
                .scratch
                .join(format!("{}-{made}.git", std::process::id())),
            none: "0".repeat(if format == "sha256" { 64 } else { 40 }),
        };
        // Left by a process that had this id and died in the middle.
        let _ = std::fs::remove_dir_all(&own.dir);
        self.git(
            &[],
            &[
                "init",
                "--quiet",
                "--bare",
                "--template=",
                &format!("--object-format={format}"),
                &own.dir.display().to_string(),
            ],
            None,
        )
        .await?;
        for key in KEPT {
            if let Some(value) = self.setting(key).await {
                own.git(self, &["config", key, &value], None).await?;
            }
        }
        // The index with its times, so that only changed files are read again,
        // and what is ignored only here.
        for (from, to) in [
            ("index", "index"),
            ("shallow", "shallow"),
            ("info/exclude", "info/exclude"),
        ] {
            // Its time too, and read before it: git takes a file for unchanged
            // when it is as old as the index says and older than the index, so
            // a copy dated now would hide a change made in the same second.
            let dated = std::fs::symlink_metadata(self.git_dir().join(from))
                .and_then(|about| about.modified());
            if let Ok(Entry::File { bytes, .. }) =
                read_beneath(&self.base, &format!(".git/{from}"), MOST_BYTES)
            {
                let to = own.dir.join(to);
                if let Some(parent) = to.parent() {
                    std::fs::create_dir_all(parent).map_err(io)?;
                }
                std::fs::write(&to, bytes).map_err(io)?;
                if let Ok(dated) = dated {
                    std::fs::File::options()
                        .write(true)
                        .open(&to)
                        .and_then(|file| file.set_modified(dated))
                        .map_err(io)?;
                }
            }
        }
        Ok(own)
    }

    /// Runs git with nobody to ask and no hooks, and gives back its stdout.
    async fn git(
        &self,
        env: &[(&str, PathBuf)],
        argv: &[&str],
        stdin: Option<Vec<u8>>,
    ) -> Result<String, Not> {
        use tokio::io::AsyncWriteExt;

        let mut command = tokio::process::Command::new("git");
        for name in [
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_COMMON_DIR",
            "GIT_INDEX_FILE",
            "GIT_OBJECT_DIRECTORY",
            "GIT_ALTERNATE_OBJECT_DIRECTORIES",
            "GIT_NAMESPACE",
            "GIT_CONFIG",
            "GIT_EXTERNAL_DIFF",
        ] {
            command.env_remove(name);
        }
        command
            .args([
                "--no-pager",
                "--literal-pathspecs",
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "core.fsmonitor=false",
                "-c",
                "gc.auto=0",
                "-c",
                "maintenance.auto=false",
            ])
            .args(argv)
            .current_dir(&self.base)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_ALLOW_PROTOCOL", "https:ssh")
            .env("LC_ALL", "C")
            .stdin(match stdin {
                Some(_) => std::process::Stdio::piped(),
                None => std::process::Stdio::null(),
            })
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        for (name, value) in env {
            command.env(name, value);
        }
        #[cfg(test)]
        if let Some(global) = &self.global {
            command.env("GIT_CONFIG_GLOBAL", global);
        }
        // Off this terminal: ssh asks for a passphrase on `/dev/tty`, whatever
        // its stdin is, and here nobody would be there to answer.
        #[cfg(unix)]
        // SAFETY: `setsid` is async-signal-safe and allocates nothing.
        unsafe {
            command.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
        let mut child = command.spawn().map_err(|error| {
            Not::Failed(match error.kind() {
                std::io::ErrorKind::NotFound => "git is not installed on this machine".to_string(),
                _ => format!("git: {error}"),
            })
        })?;
        // Written beside the read: git may answer before it has read it all.
        let writing = child.stdin.take().zip(stdin).map(|(mut pipe, bytes)| {
            tokio::spawn(async move {
                let _ = pipe.write_all(&bytes).await;
            })
        });
        let out = child
            .wait_with_output()
            .await
            .map_err(|error| Not::Failed(format!("git: {error}")))?;
        if let Some(writing) = writing {
            let _ = writing.await;
        }
        match out.status.success() {
            true => Ok(String::from_utf8_lossy(&out.stdout).into_owned()),
            false => {
                let said = String::from_utf8_lossy(&out.stderr);
                Err(Not::Failed(format!(
                    "git {}: {}",
                    argv.first().unwrap_or(&""),
                    match said.trim() {
                        "" => "it failed and did not say why",
                        said => said,
                    }
                )))
            }
        }
    }
}

type Done = Result<(String, String), Not>;

/// Why something was not done.
#[derive(Debug)]
enum Not {
    /// Somebody could allow it.
    Allowed(String),
    Failed(String),
}

impl Not {
    fn map(self, with: impl Fn(String) -> String) -> Self {
        match self {
            Self::Allowed(why) => Self::Allowed(with(why)),
            Self::Failed(why) => Self::Failed(with(why)),
        }
    }
}

/// A repository of luu's own, for one call: the project's objects, and a
/// configuration nobody else wrote. Removed when the call is over.
struct Own {
    dir: PathBuf,
    /// No object's id, as long as this repository's are.
    none: String,
}

impl Drop for Own {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Own {
    async fn git(&self, repo: &Repo, argv: &[&str], stdin: Option<Vec<u8>>) -> Result<String, Not> {
        self.git_on("index", repo, argv, stdin).await
    }

    async fn git_on(
        &self,
        index: &str,
        repo: &Repo,
        argv: &[&str],
        stdin: Option<Vec<u8>>,
    ) -> Result<String, Not> {
        repo.git(
            &[
                ("GIT_DIR", self.dir.clone()),
                ("GIT_WORK_TREE", repo.base.clone()),
                ("GIT_INDEX_FILE", self.dir.join(index)),
                ("GIT_OBJECT_DIRECTORY", repo.git_dir().join("objects")),
            ],
            argv,
            stdin,
        )
        .await
    }

    /// The files under `paths` that are not as in `head`, new ones included
    /// and ignored ones not.
    async fn changed(
        &self,
        repo: &Repo,
        paths: &[String],
        head: Option<&str>,
    ) -> Result<Vec<String>, Not> {
        let paths: Vec<&str> = paths.iter().map(String::as_str).collect();
        let mut listed = String::new();
        let mut argv = vec!["ls-files", "-z", "--others", "--exclude-standard"];
        if head.is_none() {
            argv.push("--cached");
        }
        argv.push("--");
        argv.extend(&paths);
        listed.push_str(&self.git(repo, &argv, None).await?);
        if let Some(head) = head {
            // Submodules are not looked into: git would run in each, under a
            // configuration the folder's commands may have written.
            let mut argv = vec![
                "diff-index",
                "-z",
                "--name-only",
                "--no-renames",
                "--ignore-submodules=all",
                head,
                "--",
            ];
            argv.extend(&paths);
            listed.push_str(&self.git(repo, &argv, None).await?);
        }
        let mut names: Vec<String> = listed
            .split('\0')
            .filter(|name| !name.is_empty())
            .map(str::to_string)
            .collect();
        names.sort();
        names.dedup();
        if names.iter().any(|name| name.contains('\u{fffd}')) {
            return Err(Not::Failed("a file's name is not UTF-8".into()));
        }
        if names.len() > MOST_FILES {
            return Err(Not::Failed(format!(
                "{} files is more than one commit takes here ({MOST_FILES}): name fewer paths",
                names.len()
            )));
        }
        Ok(names)
    }

    /// Each file as `update-index --index-info` takes it, its content stored.
    async fn entries(&self, repo: &Repo, names: &[String]) -> Result<Vec<u8>, Not> {
        self.no_filters(repo, names).await?;
        let mut entries = Vec::new();
        let mut left = MOST_BYTES;
        for name in names {
            let (base, path) = (repo.base.clone(), name.clone());
            let read = tokio::task::spawn_blocking(move || read_beneath(&base, &path, left))
                .await
                .map_err(|error| Not::Failed(error.to_string()))?
                .map_err(|error| Not::Failed(format!("{name}: {error}")))?;
            let (mode, bytes, filtered) = match read {
                Entry::File { bytes, executable } => {
                    (if executable { "100755" } else { "100644" }, bytes, true)
                }
                Entry::Link(target) => ("120000", target, false),
                Entry::Missing => {
                    // Mode 0 is a removal, and the name it carries is not read.
                    entries.extend(format!("0 {}\t{name}\0", self.none).bytes());
                    continue;
                }
            };
            left = left.saturating_sub(bytes.len() as u64);
            let as_path = format!("--path={name}");
            let mut argv = vec!["hash-object", "-w", "--stdin"];
            argv.push(if filtered { &as_path } else { "--no-filters" });
            let blob = self.git(repo, &argv, Some(bytes)).await?;
            entries.extend(format!("{mode} {}\t{name}\0", blob.trim()).bytes());
        }
        Ok(entries)
    }

    /// A file with a filter — Git LFS's are ones — is committed by its
    /// program, which this does not run: stored as it is, the commit would be
    /// wrong and look right.
    async fn no_filters(&self, repo: &Repo, names: &[String]) -> Result<(), Not> {
        let asked: String = names.iter().map(|name| format!("{name}\0")).collect();
        let said = self
            .git(
                repo,
                &["check-attr", "-z", "--stdin", "filter"],
                Some(asked.into_bytes()),
            )
            .await?;
        let words: Vec<&str> = said.split('\0').collect();
        for [path, _, filter] in words.as_chunks::<3>().0 {
            if !matches!(*filter, "unspecified" | "unset") {
                return Err(Not::Failed(format!(
                    "{path} goes through the filter `{filter}` (Git LFS is one), which is not run here: \
                     commit it by hand",
                )));
            }
        }
        Ok(())
    }

    /// `head` with `entries` over it, as a tree.
    async fn tree(&self, repo: &Repo, head: Option<&str>, entries: &[u8]) -> Result<String, Not> {
        if let Some(head) = head {
            self.git_on("commit", repo, &["read-tree", head], None)
                .await?;
        }
        self.git_on(
            "commit",
            repo,
            &["update-index", "-z", "--index-info"],
            Some(entries.to_vec()),
        )
        .await?;
        let tree = self.git_on("commit", repo, &["write-tree"], None).await?;
        Ok(tree.trim().to_string())
    }
}

/// An https or an ssh address, written either way ssh's are. Never a path on
/// this machine, nor one of the forms that name a program (`ext::`).
fn is_remote_address(url: &str) -> bool {
    if url.starts_with('-') || url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return false;
    }
    if url.starts_with("https://") || url.starts_with("ssh://") {
        return true;
    }
    // `git@host:path`: a colon before any slash, and only one.
    !url.contains("::")
        && url
            .split_once(':')
            .is_some_and(|(host, path)| !host.is_empty() && !host.contains('/') && !path.is_empty())
        && !url.contains("://")
}

fn short(commit: &str) -> &str {
    commit.get(..9).unwrap_or(commit)
}

fn plural(count: usize) -> &'static str {
    match count {
        1 => "",
        _ => "s",
    }
}

/// What is at a path, as a commit holds it.
#[derive(Debug, PartialEq, Eq)]
enum Entry {
    File { bytes: Vec<u8>, executable: bool },
    Link(Vec<u8>),
    Missing,
}

/// Reads `path` under `base` following no symlink in any part of it: each
/// component is opened from the one before, so nothing moved meanwhile leads
/// out. In plain `openat`, because it has to hold on macOS too, where there is
/// no `openat2`.
#[cfg(unix)]
fn read_beneath(base: &Path, path: &str, most: u64) -> std::io::Result<Entry> {
    use std::ffi::CString;
    use std::io::{Error, Read};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::fs::PermissionsExt;

    let mut parts: Vec<&str> = path.split('/').collect();
    if parts.iter().any(|part| matches!(*part, "" | "." | "..")) {
        return Err(Error::other("not a file's path"));
    }
    let last = CString::new(parts.pop().expect("split gives one at least"))?;
    let gone = |error: &Error| {
        matches!(
            error.raw_os_error(),
            Some(libc::ENOENT) | Some(libc::ENOTDIR) | Some(libc::ELOOP)
        )
    };
    let open = |dir: &OwnedFd, name: &CString, flags: libc::c_int| {
        // SAFETY: a live descriptor and a terminated string; the result is
        // checked before it is owned.
        let fd = unsafe {
            libc::openat(
                dir.as_raw_fd(),
                name.as_ptr(),
                flags | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_RDONLY,
            )
        };
        match fd {
            -1 => Err(Error::last_os_error()),
            // SAFETY: just opened, and owned by nobody else.
            fd => Ok(unsafe { OwnedFd::from_raw_fd(fd) }),
        }
    };

    let mut dir: OwnedFd = std::fs::File::open(base)?.into();
    for part in parts {
        dir = match open(&dir, &CString::new(part)?, libc::O_DIRECTORY) {
            Ok(dir) => dir,
            // A folder that is now a link, or a file: what was in it is gone.
            Err(error) if gone(&error) => return Ok(Entry::Missing),
            Err(error) => return Err(error),
        };
    }
    // Not blocking, or a pipe with that name would hold this for ever.
    let mut file: std::fs::File = match open(&dir, &last, libc::O_NONBLOCK) {
        Ok(file) => file.into(),
        Err(error) if error.raw_os_error() == Some(libc::ENOENT) => return Ok(Entry::Missing),
        Err(error) if error.raw_os_error() == Some(libc::ELOOP) => {
            let mut target = vec![0u8; 4096];
            // SAFETY: the buffer is as long as it is said to be.
            let read = unsafe {
                libc::readlinkat(
                    dir.as_raw_fd(),
                    last.as_ptr(),
                    target.as_mut_ptr().cast(),
                    target.len(),
                )
            };
            if read < 0 {
                return Err(Error::last_os_error());
            }
            target.truncate(read as usize);
            return Ok(Entry::Link(target));
        }
        Err(error) => return Err(error),
    };
    let about = file.metadata()?;
    if about.is_dir() {
        return Err(Error::other(
            "a folder where a file was expected: a repository inside this one is not committed",
        ));
    }
    if !about.is_file() {
        return Err(Error::other("not a regular file"));
    }
    let mut bytes = Vec::new();
    (&mut file).take(most + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > most {
        return Err(Error::other(format!(
            "more than {} MB in one commit",
            MOST_BYTES / 1024 / 1024
        )));
    }
    Ok(Entry::File {
        bytes,
        executable: about.permissions().mode() & 0o100 != 0,
    })
}

#[cfg(not(unix))]
fn read_beneath(_: &Path, _: &str, _: u64) -> std::io::Result<Entry> {
    Err(std::io::Error::other("only on macOS and Linux"))
}

pub struct Git(pub Arc<Repo>);

impl Tool for Git {
    fn name(&self) -> &'static str {
        "git"
    }

    fn description(&self) -> &'static str {
        "Use the project's git repository. Commit, fetch and push with this, not with run_command."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "description": "One of: status, diff, log, commit, branch (make a new one and move to it), fetch, push (the current branch).",
                },
                "paths": {
                    "type": "array",
                    "items": {"type": "string"},
                    "description": "Files or folders. Required for commit; optional for status, diff and log.",
                },
                "message": {"type": "string", "description": "For commit."},
                "name": {"type": "string", "description": "For branch."},
            },
            "required": ["action"],
        })
    }

    fn run<'a>(&'a self, arguments: &'a Value, sandbox: &'a Sandbox) -> ToolFuture<'a> {
        Box::pin(async move {
            let call = ToolCall {
                name: "git".into(),
                arguments: arguments.clone(),
            };
            match Repo::reading(&call, sandbox) {
                Some((call, held)) => super::RunCommand.run(&call.arguments, &held).await,
                None => self.0.run(arguments, sandbox).await,
            }
        })
    }
}

#[cfg(all(test, unix))]
#[path = "git_tests.rs"]
mod tests;
