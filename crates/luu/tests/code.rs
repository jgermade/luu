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
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_luu"));
    command
        .current_dir(dir)
        .env("LUU_HOME", dir.join("home"))
        .args(["serve", "--bind", "127.0.0.1:0", "--backend", "mock"])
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
