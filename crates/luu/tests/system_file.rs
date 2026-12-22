//! `luu chat --system-file`: one run under another system text, and a recording
//! that says so. See `RECORD/2026-12-13.leaked-prompts-as-a-reference.WIP.md`.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use agent_core::context::{ApproximateCounter, TokenCounter};
use agent_core::record::RecordLine;
use agent_core::trace::TraceMessage;
use luu::export::read_record;
use luu::session::SYSTEM;

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("luu-system-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("a scratch directory");
    dir
}

fn candidates() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/tasks/system")
}

fn chat(dir: &Path, system: Option<&Path>, transport: &str) -> (Output, Vec<RecordLine>) {
    let record = dir.join(format!("{transport}-{}.jsonl", system.is_some()));
    let mut command = Command::new(env!("CARGO_BIN_EXE_luu"));
    command
        .current_dir(dir)
        .env("LUU_HOME", dir.join("home"))
        .args(["chat", "hello", "--backend", "mock", "--mock-delay-ms", "0"])
        .args(["--tool-calls", transport])
        .arg("--record")
        .arg(&record);
    if let Some(path) = system {
        command.arg("--system-file").arg(path);
    }
    let output = command.output().expect("running luu");
    let lines = match record.exists() {
        true => read_record(&record).expect("reading the recording back"),
        false => Vec::new(),
    };
    (output, lines)
}

fn told(lines: &[RecordLine]) -> (Option<String>, String) {
    let system = lines.iter().find_map(|line| match line {
        RecordLine::Header { system, .. } => Some(system.clone()),
        _ => None,
    });
    let prompt = lines.iter().find_map(|line| match line {
        RecordLine::Trace {
            message: TraceMessage::Prompt { text, .. },
            ..
        } => Some(text.clone()),
        _ => None,
    });
    (system.expect("a header"), prompt.expect("a prompt"))
}

#[test]
fn a_run_under_another_system_text_sends_it_and_says_so() {
    let dir = scratch("sent");
    let path = dir.join("text.txt");
    std::fs::write(&path, "You are a test.\n").unwrap();

    for transport in ["fenced", "native"] {
        let (output, lines) = chat(&dir, Some(&path), transport);
        assert!(output.status.success(), "{output:?}");
        let (system, prompt) = told(&lines);
        assert_eq!(system.as_deref(), Some("You are a test."), "{transport}");
        assert!(prompt.contains("You are a test."), "{prompt}");
        assert!(!prompt.contains(SYSTEM), "in place of it: {prompt}");
        assert_eq!(
            prompt.contains("# Tools"),
            transport == "fenced",
            "the definitions still follow it, where they travel in the text",
        );

        let (output, lines) = chat(&dir, None, transport);
        assert!(output.status.success(), "{output:?}");
        let (system, prompt) = told(&lines);
        assert_eq!(system, None, "luu's own is not written down");
        assert!(prompt.contains(SYSTEM), "{prompt}");
    }
}

#[test]
fn a_missing_or_an_empty_file_stops_the_run() {
    let dir = scratch("refused");
    let empty = dir.join("empty.txt");
    std::fs::write(&empty, "\n").unwrap();
    for path in [empty, dir.join("absent.txt")] {
        let (output, lines) = chat(&dir, Some(&path), "native");
        assert!(!output.status.success(), "{output:?}");
        assert!(lines.is_empty(), "nothing ran");
        let said = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(said.contains(&path.display().to_string()), "{said}");
    }
}

/// Each arm is luu's line and one sentence more, so that a run differs from the
/// plain one by that sentence, and `all` is the four of them.
#[test]
fn the_candidates_are_luu_s_own_line_and_a_sentence_each() {
    let read = |name: &str| {
        let text = std::fs::read_to_string(candidates().join(name)).expect(name);
        let more = text
            .trim()
            .strip_prefix(SYSTEM)
            .expect(name)
            .trim()
            .to_string();
        assert!(!more.is_empty(), "{name} adds nothing");
        more
    };
    let each = [
        "look-it-up.txt",
        "no-repeat.txt",
        "file-tools.txt",
        "answer.txt",
    ]
    .map(read);
    let all = read("all.txt");
    assert_eq!(all, each.join(" "));
    assert!(
        ApproximateCounter.count(&all) <= 150,
        "the budget for all of them together",
    );
}
