//! `luu code` on a terminal, against a server: what a person sees, and what the
//! keys they press do. See `RECORD/2026-12-22.luu-code.WIP.md`.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::time::Duration;

use futures_util::StreamExt;
use luu::terminal::Pty;
use tokio::io::{AsyncBufReadExt, BufReader};

const PATIENCE: Duration = Duration::from_secs(30);
/// Longer than a question ignores keys for.
const SETTLED: Duration = Duration::from_millis(700);

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("luu-code-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("home")).expect("a scratch directory");
    std::fs::create_dir_all(dir.join("project")).expect("a project");
    dir.canonicalize().expect("a scratch directory")
}

/// `luu code` in `dir/project`, on a terminal of 100 × 30.
fn code(dir: &Path, args: &[&str]) -> Pty {
    let mut argv = vec![
        "env".to_string(),
        format!("LUU_HOME={}", dir.join("home").display()),
        env!("CARGO_BIN_EXE_luu").to_string(),
        "code".to_string(),
    ];
    argv.extend(args.iter().map(|arg| arg.to_string()));
    Pty::spawn(&argv, Some(&dir.join("project")), 100, 30).expect("luu code")
}

/// A `luu serve` on a free port, over the whole of `dir`.
async fn serve(dir: &Path, replies: &[String]) -> (tokio::process::Child, String) {
    serve_with(dir, replies, &["--backend", "mock"]).await
}

async fn serve_with(
    dir: &Path,
    replies: &[String],
    args: &[&str],
) -> (tokio::process::Child, String) {
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_luu"));
    command
        .current_dir(dir)
        .env("LUU_HOME", dir.join("home"))
        .args(["serve", "--bind", "127.0.0.1:0"])
        .args(args)
        .args(["--mock-delay-ms", "0"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    for reply in replies {
        command.args(["--mock-reply", reply]);
    }
    let mut child = command.spawn().expect("luu serve");
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let url = tokio::time::timeout(PATIENCE, async {
        while let Some(line) = lines.next_line().await.unwrap() {
            if let Some(url) = line.strip_prefix("luu serve → ") {
                return url.to_string();
            }
        }
        panic!("the server ended");
    })
    .await
    .expect("the server's address");
    (child, url)
}

/// What was printed, and how far it has been looked at: two things a test waits
/// for may come in one chunk.
#[derive(Default)]
struct Seen {
    text: String,
    at: usize,
}

/// Waits for `wanted` after what was found last, or says what came instead.
async fn until(pty: &mut Pty, seen: &mut Seen, wanted: &str) {
    let _ = tokio::time::timeout(PATIENCE, async {
        while !seen.text[seen.at..].contains(wanted) {
            match pty.output.recv().await {
                Some(chunk) => seen.text.push_str(&String::from_utf8_lossy(&chunk)),
                None => return,
            }
        }
    })
    .await;
    match seen.text[seen.at..].find(wanted) {
        Some(found) => seen.at += found + wanted.len(),
        None => panic!("no {wanted:?} in {:?}", &seen.text[seen.at..]),
    }
}

async fn gone(pty: &mut Pty) {
    tokio::time::timeout(PATIENCE, async {
        while pty.output.recv().await.is_some() {}
    })
    .await
    .expect("it did not end");
}

/// The session the page would be shown.
async fn current(url: &str) -> String {
    let at = url.replace("http", "ws");
    let (mut socket, _) = tokio_tungstenite::connect_async(format!("{at}/ws"))
        .await
        .expect("the page's socket");
    let hello = socket.next().await.unwrap().unwrap().into_text().unwrap();
    let hello: serde_json::Value = serde_json::from_str(&hello).unwrap();
    hello["session"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn with_no_server_running_it_brings_its_own() {
    let dir = scratch("own");
    let mut pty = code(&dir, &["--provider", "here"]);
    let mut seen = Seen::default();
    // A provider nobody named: what the server says is what is said.
    until(&mut pty, &mut seen, "did not start").await;
    gone(&mut pty).await;

    std::fs::write(
        dir.join("home/config.toml"),
        "[provider.here]\nbackend = \"mock\"\nmodel = \"mock\"\n",
    )
    .unwrap();
    let mut pty = code(&dir, &["--provider", "here"]);
    until(&mut pty, &mut seen, "Ctrl-D leaves").await;
    pty.write(b"hola\r".to_vec());
    until(&mut pty, &mut seen, "tokens read").await;
    until(&mut pty, &mut seen, "Ctrl-D leaves").await;
    pty.write(vec![4]);
    gone(&mut pty).await;
}

/// Killed, it runs nothing on its way out, and a server left behind would hold a
/// model in memory with nobody to stop it.
#[tokio::test]
async fn its_own_server_goes_with_it_however_it_goes() {
    let dir = scratch("killed");
    // A name of its own, which is how its server is told from another test's.
    let name = format!("killed-{}", std::process::id());
    std::fs::write(
        dir.join("home/config.toml"),
        format!("[provider.{name}]\nbackend = \"mock\"\nmodel = \"mock\"\n"),
    )
    .unwrap();
    let mut pty = code(&dir, &["--provider", &name]);
    let mut seen = Seen::default();
    until(&mut pty, &mut seen, "Ctrl-D leaves").await;
    let serving = || {
        let list = std::process::Command::new("ps")
            .args(["-axo", "command"])
            .output()
            .expect("ps");
        String::from_utf8_lossy(&list.stdout)
            .lines()
            .any(|line| line.contains(&name) && line.contains("--until-stdin-closes"))
    };
    assert!(serving());
    // A kill, not a hangup: nothing of its own runs.
    drop(pty);
    let ended = async {
        while serving() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    tokio::time::timeout(PATIENCE, ended)
        .await
        .expect("the server outlived it");
}

#[tokio::test]
async fn a_held_call_is_asked_and_the_answer_runs_it() {
    let dir = scratch("held");
    let write = "I will write it.\n```tool\n{\"name\":\"write_file\",\"arguments\":\
                 {\"path\":\"hello.txt\",\"content\":\"hola\\n\"}}\n```";
    let (_server, url) = serve(&dir, &[write.into(), "Written.".into()]).await;
    let page = current(&url).await;

    let mut pty = code(&dir, &["--url", &url]);
    let mut seen = Seen::default();
    until(&mut pty, &mut seen, "Ctrl-D leaves").await;
    pty.write(b"write it\r".to_vec());
    until(&mut pty, &mut seen, "Allow it?").await;
    assert!(
        seen.text.contains("I will write it.") && seen.text.contains("+ hola"),
        "{}",
        seen.text
    );
    assert!(
        !seen.text.contains("\"arguments\""),
        "the call as a call: {}",
        seen.text
    );
    let file = dir.join("project/hello.txt");
    assert!(!file.exists(), "nothing ran before the answer");

    tokio::time::sleep(SETTLED).await;
    pty.write(b"y".to_vec());
    until(&mut pty, &mut seen, "Written.").await;
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "hola\n");
    assert_eq!(current(&url).await, page, "the page was moved");

    until(&mut pty, &mut seen, "Ctrl-D leaves").await;
    pty.write(vec![4]);
    gone(&mut pty).await;
}

#[tokio::test]
async fn a_server_that_does_not_hold_this_folder_is_not_used() {
    let (dir, other) = (scratch("outside"), scratch("elsewhere"));
    let (_server, url) = serve(&other, &[]).await;
    let mut pty = code(&dir, &["--url", &url]);
    let mut seen = Seen::default();
    until(&mut pty, &mut seen, "is not in it").await;
    gone(&mut pty).await;
}

/// Typed and sent, and the reply waited for.
async fn say(pty: &mut Pty, seen: &mut Seen, text: &str, reply: &str) {
    pty.write(format!("{text}\r").into_bytes());
    until(pty, seen, reply).await;
    until(pty, seen, "/help").await;
}

#[tokio::test]
async fn a_session_is_left_for_a_new_one_and_picked_up_again() {
    let dir = scratch("sessions");
    let replies = ["First answer.", "Second answer.", "Third answer."].map(String::from);
    let (_server, url) = serve(&dir, &replies).await;
    let page = current(&url).await;
    let mut pty = code(&dir, &["--url", &url]);
    let mut seen = Seen::default();
    until(&mut pty, &mut seen, "/help").await;
    say(&mut pty, &mut seen, "/resume", "no other session").await;
    say(&mut pty, &mut seen, "the first question", "First answer.").await;
    // How much of the window it took.
    until(&mut pty, &mut seen, "tokens · /help").await;

    say(&mut pty, &mut seen, "/new", "New session").await;
    say(&mut pty, &mut seen, "another matter", "Second answer.").await;

    pty.write(b"/resume first\r".to_vec());
    until(&mut pty, &mut seen, "1 turn").await;
    pty.write(b"\r".to_vec());
    // What was said in it, and it goes on.
    until(&mut pty, &mut seen, "> the first question").await;
    until(&mut pty, &mut seen, "First answer.").await;
    until(&mut pty, &mut seen, "/help").await;
    say(&mut pty, &mut seen, "and then", "Third answer.").await;
    assert_eq!(current(&url).await, page, "the page was moved");

    // Another folder's are not offered here.
    let elsewhere = dir.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    let mut other = code(&dir, &["--url", &url, "--folder", "elsewhere"]);
    let mut there = Seen::default();
    until(&mut other, &mut there, "/help").await;
    say(&mut other, &mut there, "/resume", "no other session").await;
    for mut one in [pty, other] {
        one.write(vec![4]);
        gone(&mut one).await;
    }
}

#[tokio::test]
async fn a_model_is_changed_and_the_conversation_goes_on() {
    let dir = scratch("models");
    std::fs::write(
        dir.join("home/config.toml"),
        "default = \"one\"\n[provider.one]\nbackend = \"mock\"\nmodel = \"model-one\"\n\
         [provider.two]\nbackend = \"mock\"\nmodel = \"model-two\"\n",
    )
    .unwrap();
    let (_server, url) = serve_with(&dir, &[], &[]).await;
    let mut pty = code(&dir, &["--url", &url]);
    let mut seen = Seen::default();
    until(&mut pty, &mut seen, "/help").await;
    say(&mut pty, &mut seen, "a question", "mock backend").await;
    pty.write(b"/model two\r".to_vec());
    until(&mut pty, &mut seen, "1 of ").await;
    pty.write(b"\r".to_vec());
    until(&mut pty, &mut seen, "from here on, mock at two").await;
    say(&mut pty, &mut seen, "again", "tokens read").await;
    pty.write(vec![4]);
    gone(&mut pty).await;
}

#[tokio::test]
async fn a_server_with_a_token_is_given_it() {
    use std::os::unix::fs::PermissionsExt;
    let dir = scratch("token");
    let file = dir.join("token");
    let wrong = dir.join("wrong");
    for (path, token) in [(&file, "the-right-one"), (&wrong, "not-that-one")] {
        std::fs::write(path, token).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let (file, wrong) = (file.to_str().unwrap(), wrong.to_str().unwrap());
    let args = ["--backend", "mock", "--auth-token-file", file];
    let (_server, url) = serve_with(&dir, &["Hello.".into()], &args).await;
    for (args, said) in [
        (vec!["--url", &url], "--auth-token-file names the file"),
        (
            vec!["--url", &url, "--auth-token-file", wrong],
            "does not take that token",
        ),
    ] {
        let mut pty = code(&dir, &args);
        let mut seen = Seen::default();
        until(&mut pty, &mut seen, said).await;
        gone(&mut pty).await;
    }
    let mut pty = code(&dir, &["--url", &url, "--auth-token-file", file]);
    let mut seen = Seen::default();
    until(&mut pty, &mut seen, "/help").await;
    say(&mut pty, &mut seen, "hi", "Hello.").await;
    pty.write(vec![4]);
    gone(&mut pty).await;
    assert!(!seen.text.contains("the-right-one"), "{}", seen.text);
}

/// What a person has to hand while they write: the folder's files, and what
/// they asked in it before.
#[tokio::test]
async fn a_file_goes_with_the_prompt_and_the_prompt_is_kept() {
    let dir = scratch("files");
    let project = dir.join("project");
    std::fs::create_dir_all(project.join("src")).unwrap();
    std::fs::write(project.join("src/cart.py"), "def total():\n    return 41\n").unwrap();
    let edit = "```tool\n{\"name\":\"edit_file\",\"arguments\":{\"path\":\"src/cart.py\",\
                \"old_string\":\"41\",\"new_string\":\"42\"}}\n```";
    let (_server, url) = serve(&dir, &[edit.into(), "It was **one** short.".into()]).await;
    let mut pty = code(&dir, &["--url", &url]);
    let mut seen = Seen::default();
    until(&mut pty, &mut seen, "/help").await;
    pty.write(b"why is @cart".to_vec());
    until(&mut pty, &mut seen, "Tab or Enter picks").await;
    pty.write(b"\twrong\r".to_vec());
    until(&mut pty, &mut seen, "with src/cart.py").await;
    // The change with the file around it, though the call only names a number.
    until(&mut pty, &mut seen, "1   def total():").await;
    until(&mut pty, &mut seen, "2 -     return 41").await;
    until(&mut pty, &mut seen, "2 +     return 42").await;
    until(&mut pty, &mut seen, "Allow it?").await;
    tokio::time::sleep(SETTLED).await;
    pty.write(b"y".to_vec());
    until(&mut pty, &mut seen, "It was \x1b[1mone\x1b[22m short.").await;
    until(&mut pty, &mut seen, "/help").await;
    pty.write(vec![4]);
    gone(&mut pty).await;

    // Another run in the same folder begins with what was asked in this one.
    let mut pty = code(&dir, &["--url", &url]);
    let mut seen = Seen::default();
    until(&mut pty, &mut seen, "/help").await;
    tokio::time::sleep(SETTLED).await;
    pty.write(b"\x1b[A".to_vec());
    until(&mut pty, &mut seen, "why is @src/cart.py wrong").await;
    pty.write(vec![3, 4]);
    gone(&mut pty).await;
}
