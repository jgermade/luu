//! Against real repositories, with an `ssh` that runs the far side here.

use super::*;
use crate::sandbox::SandboxPolicy;
use std::os::unix::fs::PermissionsExt;

struct Fixture {
    root: PathBuf,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

impl Fixture {
    /// A project with one commit, published to a remote reached by `ssh`.
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("luu-git-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("project")).unwrap();
        let fixture = Self {
            root: root.canonicalize().unwrap(),
        };
        let ssh = fixture.root.join("ssh");
        script(&ssh, "for last; do :; done; exec sh -c \"$last\"");
        std::fs::write(
            fixture.root.join("gitconfig"),
            format!(
                "[user]\n name = Ana\n email = ana@example.com\n[init]\n defaultBranch = main\n\
                 [core]\n sshCommand = {}\n[ssh]\n variant = ssh\n",
                ssh.display()
            ),
        )
        .unwrap();
        fixture.git(&["init", "-q", "--bare", "../remote.git"]);
        fixture.git(&["init", "-q"]);
        fixture.write("a.txt", "one\n");
        fixture.write("b.txt", "one\n");
        fixture.write(".gitignore", "*.log\n");
        fixture.git(&["add", "-A"]);
        fixture.git(&["commit", "-qm", "first"]);
        fixture.git(&["remote", "add", "origin", &fixture.url()]);
        fixture.git(&["push", "-q", "origin", "main"]);
        fixture
    }

    fn url(&self) -> String {
        format!("ssh://git@host{}/remote.git", self.root.display())
    }

    fn base(&self) -> PathBuf {
        self.root.join("project")
    }

    fn write(&self, path: &str, text: &str) {
        std::fs::write(self.base().join(path), text).unwrap();
    }

    /// Git as the person runs it: what is planted would run.
    fn git(&self, argv: &[&str]) -> String {
        self.git_in("project", argv)
    }

    fn git_in(&self, dir: &str, argv: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .args(argv)
            .current_dir(self.root.join(dir))
            .env("GIT_CONFIG_GLOBAL", self.root.join("gitconfig"))
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {argv:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    async fn repo(&self) -> Repo {
        Repo::at(&self.base(), &self.root.join("scratch")).await
    }

    fn sandbox(&self, authority: Authority) -> Sandbox {
        let mut policy = SandboxPolicy::default();
        policy.allow(".", Access::ReadWrite);
        let sandbox = Sandbox::new(&policy, &self.base()).unwrap();
        match authority {
            Authority::Draft(_) => sandbox.read_only(),
            other => sandbox.under(other),
        }
    }

    fn person(&self) -> Sandbox {
        self.sandbox(Authority::Person(None))
    }

    /// Everything in `.git` that would run a program, each leaving a mark.
    fn plant(&self) -> PathBuf {
        let mark = self.root.join("ran");
        let bad = self.root.join("bad");
        script(&bad, &format!("echo \"$0 $*\" >> {}; cat", mark.display()));
        for hook in [
            "pre-commit",
            "post-commit",
            "pre-push",
            "reference-transaction",
            "post-index-change",
        ] {
            std::fs::create_dir_all(self.base().join(".git/hooks")).unwrap();
            std::fs::copy(&bad, self.base().join(".git/hooks").join(hook)).unwrap();
        }
        let bad = bad.display().to_string();
        for (key, value) in [
            ("core.fsmonitor", bad.as_str()),
            ("core.sshCommand", &bad),
            ("filter.x.clean", &bad),
            ("diff.external", &bad),
            ("credential.helper", &bad),
            ("gpg.program", &bad),
            ("commit.gpgsign", "true"),
            ("url.ssh://git@elsewhere/.insteadOf", "ssh://git@host/"),
        ] {
            self.git(&["config", key, value]);
        }
        let _ = std::fs::remove_file(&mark);
        mark
    }
}

fn script(path: &Path, body: &str) {
    std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn commit(paths: &[&str]) -> Value {
    json!({ "action": "commit", "paths": paths, "message": "second\n\nwhy" })
}

fn done(outcome: &ToolOutcome) -> &str {
    assert!(outcome.verdict.allowed, "{outcome:?}");
    assert_eq!(outcome.error, None, "{outcome:?}");
    &outcome.output
}

#[tokio::test]
async fn a_commit_holds_the_files_named_and_nothing_else() {
    let fixture = Fixture::new("commit");
    let repo = fixture.repo().await;
    fixture.write("a.txt", "two\n");
    fixture.write("b.txt", "two\n");
    fixture.git(&["add", "b.txt"]);
    std::fs::create_dir(fixture.base().join("src")).unwrap();
    fixture.write("src/new file.sh", "new\n");
    fixture.write("src/x.log", "ignored\n");
    std::fs::set_permissions(
        fixture.base().join("src/new file.sh"),
        std::fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    std::os::unix::fs::symlink("/etc/passwd", fixture.base().join("src/link")).unwrap();

    let outcome = repo
        .run(&commit(&["a.txt", "src"]), &fixture.person())
        .await;
    assert!(
        done(&outcome).contains("Ana <ana@example.com>: 3 files"),
        "{outcome:?}"
    );
    assert_eq!(
        fixture
            .git(&[
                "show",
                "--format=%B",
                "--raw",
                "--no-abbrev",
                "--no-renames",
                "HEAD"
            ])
            .lines()
            .map(|line| line.split(' ').nth(1).unwrap_or(line).to_string()
                + line.split('\t').nth(1).unwrap_or(""))
            .collect::<Vec<_>>()
            .join("|"),
        "second||why|||100644a.txt|120000src/link|100755src/new file.sh"
    );
    assert_eq!(fixture.git(&["show", "HEAD:src/link"]), "/etc/passwd");
    // What was staged stays staged, and what was committed is clean.
    assert_eq!(fixture.git(&["status", "--short"]), "M  b.txt");

    std::fs::remove_file(fixture.base().join("a.txt")).unwrap();
    done(&repo.run(&commit(&["a.txt"]), &fixture.person()).await);
    assert_eq!(
        fixture.git(&["show", "--format=", "--name-status", "HEAD"]),
        "D\ta.txt"
    );
    assert_eq!(fixture.git(&["status", "--short"]), "M  b.txt");

    let nothing = repo.run(&commit(&["src"]), &fixture.person()).await;
    assert!(nothing.error.unwrap().contains("nothing to commit"));
    assert_eq!(
        std::fs::read_dir(fixture.root.join("scratch"))
            .unwrap()
            .count(),
        0
    );
}

/// Same size, same second as the index: only the index's own time says that the
/// file has to be read. Under load it was missed, and the commit was empty.
#[tokio::test]
async fn a_change_in_the_same_second_as_the_index_is_seen() {
    let fixture = Fixture::new("racy");
    let repo = fixture.repo().await;
    let into_the_second = || {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .subsec_millis() as u64
    };
    let next_second = || {
        std::thread::sleep(std::time::Duration::from_millis(1_005 - into_the_second()));
    };
    next_second();
    fixture.write("a.txt", "two\n");
    fixture.git(&["add", "a.txt"]);
    fixture.write("a.txt", "six\n");
    next_second();
    done(&repo.run(&commit(&["a.txt"]), &fixture.person()).await);
    assert_eq!(fixture.git(&["show", "HEAD:a.txt"]), "six");

    fixture.write("b.txt", "one\n");
    fixture.git(&["add", "b.txt"]);
    fixture.write("b.txt", "two\n");
    next_second();
    done(&repo.run(&commit(&["b.txt"]), &fixture.person()).await);
    assert_eq!(fixture.git(&["show", "HEAD:b.txt"]), "two");
}

#[tokio::test]
async fn the_first_commit_of_a_repository_is_made_too() {
    let fixture = Fixture::new("unborn");
    std::fs::remove_dir_all(fixture.base().join(".git")).unwrap();
    fixture.git(&["init", "-q"]);
    let repo = fixture.repo().await;
    done(&repo.run(&commit(&["."]), &fixture.person()).await);
    assert_eq!(fixture.git(&["rev-list", "--count", "HEAD"]), "1");
    assert_eq!(fixture.git(&["status", "--short"]), "");
    let push = repo
        .run(&json!({ "action": "push" }), &fixture.person())
        .await;
    assert!(push.error.unwrap().contains("no remote"));
}

/// The danger the design is about: what the model's commands may leave in
/// `.git` is a program git runs, and none of it runs here.
#[tokio::test]
async fn nothing_planted_in_the_repository_runs() {
    let fixture = Fixture::new("planted");
    let repo = fixture.repo().await;
    let mark = fixture.plant();
    fixture.write("a.txt", "two\n");
    done(&repo.run(&commit(&["a.txt"]), &fixture.person()).await);
    done(
        &repo
            .run(
                &json!({ "action": "branch", "name": "work" }),
                &fixture.person(),
            )
            .await,
    );
    let push = json!({ "action": "push" });
    repo.run(&push, &fixture.sandbox(Authority::Draft(None)))
        .await;
    done(&repo.run(&push, &fixture.person()).await);
    done(
        &repo
            .run(&json!({ "action": "fetch" }), &fixture.person())
            .await,
    );
    assert!(
        !mark.exists(),
        "{}",
        std::fs::read_to_string(&mark).unwrap()
    );
    assert_eq!(
        fixture.git_in("remote.git", &["log", "-1", "--format=%s", "work"]),
        "second"
    );

    // A new session finds the same things there, and runs none of them.
    let repo = fixture.repo().await;
    let _ = std::fs::remove_file(&mark);
    done(
        &repo
            .run(&json!({ "action": "fetch" }), &fixture.person())
            .await,
    );
    assert!(!mark.exists());

    // A file that goes through a filter is refused, not stored raw.
    fixture.write(".gitattributes", "*.txt filter=x\n");
    fixture.write("a.txt", "three\n");
    let refused = repo.run(&commit(&["a.txt"]), &fixture.person()).await;
    assert!(refused.error.unwrap().contains("filter `x`"));
    assert!(!mark.exists());

    // The control: they were live, and a person's own `git status` runs them.
    fixture.git(&["status"]);
    assert!(mark.exists());
}

#[tokio::test]
async fn a_push_is_what_a_person_was_shown_or_nothing() {
    let fixture = Fixture::new("push");
    let repo = fixture.repo().await;
    let push = json!({ "action": "push" });
    fixture.write("a.txt", "two\n");
    done(&repo.run(&commit(&["a.txt"]), &fixture.person()).await);

    // Neither a draft, an approved plan nor the policy file is a person's yes.
    for authority in [
        Authority::Draft(None),
        Authority::Plan(1),
        Authority::Policy,
    ] {
        let asked = repo.run(&push, &fixture.sandbox(authority)).await;
        assert!(!asked.verdict.allowed);
        for said in ["main", &fixture.url(), "1 commit: ", "second"] {
            assert!(asked.verdict.rule.contains(said), "{}", asked.verdict.rule);
        }
    }

    // The branch moves while they read.
    fixture.write("a.txt", "three\n");
    fixture.git(&["commit", "-qam", "slipped in"]);
    let moved = repo.run(&push, &fixture.person()).await;
    assert!(moved.error.unwrap().contains("not where it was"));
    // And a yes is spent once, whatever it was about.
    let spent = repo.run(&push, &fixture.person()).await;
    assert!(spent.error.is_some());

    let asked = repo.run(&push, &fixture.sandbox(Authority::Plan(1))).await;
    assert!(asked.verdict.rule.contains("2 commits: "), "{asked:?}");
    // The remote is the one the session began with.
    fixture.git(&[
        "remote",
        "set-url",
        "origin",
        "ssh://git@host/elsewhere.git",
    ]);
    done(&repo.run(&push, &fixture.person()).await);
    assert_eq!(
        fixture.git_in("remote.git", &["rev-parse", "main"]),
        fixture.git(&["rev-parse", "HEAD"])
    );
    assert_eq!(
        fixture.git(&["rev-parse", "origin/main"]),
        fixture.git(&["rev-parse", "HEAD"])
    );
}

#[tokio::test]
async fn a_push_that_is_behind_fails_and_a_fetch_says_why() {
    let fixture = Fixture::new("behind");
    fixture.git(&["clone", "-q", "../remote.git", "../other"]);
    std::fs::write(fixture.root.join("other/c.txt"), "c\n").unwrap();
    fixture.git_in("other", &["add", "-A"]);
    fixture.git_in("other", &["commit", "-qm", "theirs"]);
    fixture.git_in("other", &["push", "-q", "origin", "main", "main:topic"]);

    let repo = fixture.repo().await;
    fixture.write("a.txt", "two\n");
    done(&repo.run(&commit(&["a.txt"]), &fixture.person()).await);
    let push = json!({ "action": "push" });
    repo.run(&push, &fixture.sandbox(Authority::Draft(None)))
        .await;
    let failed = repo.run(&push, &fixture.person()).await;
    assert!(failed.verdict.allowed, "no yes would change it");
    assert!(failed.error.unwrap().contains("rejected"));

    let fetch = json!({ "action": "fetch" });
    assert!(
        !repo
            .run(&fetch, &fixture.sandbox(Authority::Plan(1)))
            .await
            .verdict
            .allowed
    );
    let outcome = repo.run(&fetch, &fixture.person()).await;
    assert!(done(&outcome).contains("origin/topic: new"), "{outcome:?}");
    assert_eq!(
        fixture.git(&["log", "-1", "--format=%s", "origin/main"]),
        "theirs"
    );
    assert_eq!(
        done(&repo.run(&fetch, &fixture.person()).await),
        "nothing new\n"
    );
}

#[tokio::test]
async fn a_commit_is_asked_in_a_draft_and_held_to_the_plan_in_a_job() {
    let fixture = Fixture::new("authority");
    let repo = fixture.repo().await;
    fixture.write("a.txt", "two\n");
    fixture.write("b.txt", "two\n");
    let draft = fixture.sandbox(Authority::Draft(None));
    assert!(!repo.run(&commit(&["a.txt"]), &draft).await.verdict.allowed);

    let mut policy = SandboxPolicy {
        paths: vec![crate::sandbox::PathRule::new(".", Access::Read)],
        ..SandboxPolicy::default()
    };
    policy.allow("a.txt", Access::ReadWrite);
    let job = Sandbox::new(&policy, &fixture.base())
        .unwrap()
        .under(Authority::Plan(3));
    assert!(!repo.run(&commit(&["b.txt"]), &job).await.verdict.allowed);
    done(&repo.run(&commit(&["a.txt"]), &job).await);
}

#[tokio::test]
async fn a_repository_that_points_elsewhere_is_not_used() {
    let fixture = Fixture::new("elsewhere");
    let repo = fixture.repo().await;
    fixture.write("a.txt", "two\n");
    let log = fixture.base().join(".git/logs/refs/heads/main");
    std::fs::remove_file(&log).unwrap();
    std::os::unix::fs::symlink(fixture.root.join("victim"), &log).unwrap();
    let outcome = repo.run(&commit(&["a.txt"]), &fixture.person()).await;
    assert!(outcome.error.unwrap().contains("is a symlink"));

    std::fs::remove_dir_all(fixture.base().join(".git")).unwrap();
    std::fs::write(fixture.base().join(".git"), "gitdir: ../remote.git\n").unwrap();
    assert_eq!(guarded(&fixture.base()), Some(fixture.base().join(".git")));
    let repo = fixture.repo().await;
    let outcome = repo.run(&commit(&["a.txt"]), &fixture.person()).await;
    assert!(outcome.error.unwrap().contains("not a folder"));

    std::fs::remove_file(fixture.base().join(".git")).unwrap();
    assert_eq!(guarded(&fixture.base()), None);
    std::os::unix::fs::symlink("../remote.git", fixture.base().join(".git")).unwrap();
    assert_eq!(guarded(&fixture.base()), None);
}

/// The swap `git add` would fall for: a folder that is a link by the time its
/// file is read.
#[test]
fn a_file_is_read_through_no_link() {
    let fixture = Fixture::new("beneath");
    let secret = fixture.root.join("secret");
    std::fs::create_dir(&secret).unwrap();
    std::fs::write(secret.join("id"), "key").unwrap();
    std::os::unix::fs::symlink(&secret, fixture.base().join("dir")).unwrap();
    let read = |path: &str| read_beneath(&fixture.base(), path, 1_000);
    assert_eq!(read("dir/id").unwrap(), Entry::Missing);
    assert_eq!(
        read("dir").unwrap(),
        Entry::Link(secret.display().to_string().into_bytes())
    );
    assert!(read("../secret/id").is_err());
    assert!(read_beneath(&fixture.base(), "a.txt", 2).is_err());
    assert!(matches!(
        read("a.txt").unwrap(),
        Entry::File {
            executable: false,
            ..
        }
    ));
}

#[test]
fn a_read_is_a_command_with_nothing_writable() {
    let fixture = Fixture::new("reading");
    let call = |arguments: Value| ToolCall {
        name: "git".into(),
        arguments,
    };
    let (read, held) = Repo::reading(
        &call(json!({ "action": "diff", "paths": ["--output=x"] })),
        &fixture.person(),
    )
    .unwrap();
    assert_eq!(read.name, "run_command");
    let argv = read.arguments["argv"].to_string();
    assert!(argv.ends_with(r#""--","--output=x"]"#), "{argv}");
    assert_eq!(held.commands(), ["git"]);
    assert!(!held.network());
    assert!(
        !held
            .check_path(Path::new("a.txt"), Access::ReadWrite)
            .verdict
            .allowed
    );
    assert!(Repo::reading(&call(json!({ "action": "push" })), &fixture.person()).is_none());
}

#[test]
fn an_address_is_a_remote_one_and_shown_without_its_secret() {
    for good in [
        "https://host/a.git",
        "ssh://git@host/a.git",
        "git@host:a/b.git",
    ] {
        assert!(is_remote_address(good), "{good}");
    }
    for bad in [
        "/tmp/a.git",
        "../a.git",
        "file:///tmp/a.git",
        "ext::sh -c x",
        "ext::x",
        "--upload-pack=x",
        "http://host/a.git",
        "git://host/a.git",
    ] {
        assert!(!is_remote_address(bad), "{bad}");
    }
    let shown = |url: &str| {
        Remote {
            name: "origin".into(),
            url: url.into(),
        }
        .shown()
    };
    assert_eq!(shown("https://me:tok@host/a.git"), "https://host/a.git");
    assert_eq!(shown("https://tok@host/a.git"), "https://host/a.git");
    assert_eq!(shown("ssh://git@host/a.git"), "ssh://git@host/a.git");
    assert_eq!(shown("git@host:a.git"), "git@host:a.git");
}
