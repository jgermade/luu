//! What `luu chat` can change for a comparison: `--system-file`,
//! `--describe-tool` and `--remind-repeats`, each with a recording that says
//! so. See `RECORD/2026-12-13.leaked-prompts-as-a-reference.WIP.md`.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use agent_core::context::{ApproximateCounter, TokenCounter};
use agent_core::record::{Arm, RecordLine};
use agent_core::tools::Tools;
use agent_core::trace::TraceMessage;
use luu::export::read_record;
use luu::session::SYSTEM;

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("luu-arm-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("a scratch directory");
    dir
}

fn tasks(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../scripts/tasks")
        .join(name)
}

fn chat(dir: &Path, args: &[&str]) -> (Output, Vec<RecordLine>) {
    let record = dir.join("run.jsonl");
    let _ = std::fs::remove_file(&record);
    let output = Command::new(env!("CARGO_BIN_EXE_luu"))
        .current_dir(dir)
        .env("LUU_HOME", dir.join("home"))
        .args(["chat", "hello", "--backend", "mock", "--mock-delay-ms", "0"])
        .arg("--record")
        .arg(&record)
        .args(args)
        .output()
        .expect("running luu");
    let lines = match record.exists() {
        true => read_record(&record).expect("reading the recording back"),
        false => Vec::new(),
    };
    (output, lines)
}

fn arm(lines: &[RecordLine]) -> Option<Arm> {
    lines
        .iter()
        .find_map(|line| match line {
            RecordLine::Header { arm, .. } => Some(arm.as_deref().cloned()),
            _ => None,
        })
        .expect("a header")
}

/// Every prompt sent, with the tool specs beside it where they travel apart.
fn prompts(lines: &[RecordLine]) -> Vec<String> {
    lines
        .iter()
        .filter_map(|line| match line {
            RecordLine::Trace {
                message:
                    TraceMessage::Prompt {
                        text, tool_specs, ..
                    },
                ..
            } => Some(format!("{text}{}", tool_specs.clone().unwrap_or_default())),
            _ => None,
        })
        .collect()
}

#[test]
fn a_run_under_another_text_sends_it_and_says_so() {
    let dir = scratch("sent");
    std::fs::write(dir.join("system.txt"), "You are a test.\n").unwrap();
    std::fs::write(dir.join("read.txt"), "Look at a file.\n").unwrap();
    let tools = Tools::standard();
    let own = tools.get("read_file").unwrap().description();

    for transport in ["fenced", "native"] {
        let (output, lines) = chat(
            &dir,
            &[
                "--tool-calls",
                transport,
                "--system-file",
                "system.txt",
                "--describe-tool",
                "read_file=read.txt",
            ],
        );
        assert!(output.status.success(), "{output:?}");
        let said = arm(&lines).expect("it was not a plain run");
        assert_eq!(said.system.as_deref(), Some("You are a test."));
        assert_eq!(said.descriptions["read_file"], "Look at a file.");
        assert!(!said.remind_repeats);
        let prompt = &prompts(&lines)[0];
        assert!(prompt.contains("You are a test."), "{prompt}");
        assert!(!prompt.contains(SYSTEM), "in place of it: {prompt}");
        assert!(prompt.contains("Look at a file."), "{transport}: {prompt}");
        assert!(!prompt.contains(own), "in place of it: {prompt}");

        let (output, lines) = chat(&dir, &["--tool-calls", transport]);
        assert!(output.status.success(), "{output:?}");
        assert_eq!(arm(&lines), None, "a plain run changes nothing");
        let prompt = &prompts(&lines)[0];
        assert!(prompt.contains(SYSTEM) && prompt.contains(own), "{prompt}");
    }
}

#[test]
fn a_wrong_file_or_a_wrong_tool_stops_the_run() {
    let dir = scratch("refused");
    std::fs::write(dir.join("empty.txt"), "\n").unwrap();
    std::fs::write(dir.join("text.txt"), "Look.\n").unwrap();
    for (args, named) in [
        (["--system-file", "empty.txt"], "empty.txt"),
        (["--system-file", "absent.txt"], "absent.txt"),
        (["--describe-tool", "read_file=absent.txt"], "absent.txt"),
        (["--describe-tool", "read_fil=text.txt"], "read_fil"),
        (["--describe-tool", "text.txt"], "NAME=PATH"),
    ] {
        let (output, lines) = chat(&dir, &args);
        assert!(!output.status.success(), "{args:?}: {output:?}");
        assert!(lines.is_empty(), "nothing ran");
        let said = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(said.contains(named), "{said}");
    }
}

/// `list_dir` three times, a different call, `list_dir` again: the second and
/// the third are told, and the last is not, since something came between.
#[test]
fn a_repeated_call_is_told_so_only_when_asked_and_only_in_a_row() {
    let dir = scratch("repeats");
    let call = |name: &str, path: &str| {
        format!("```tool\n{{\"name\":\"{name}\",\"arguments\":{{\"path\":\"{path}\"}}}}\n```")
    };
    let list = call("list_dir", "home");
    std::fs::create_dir_all(dir.join("home")).unwrap();
    std::fs::write(dir.join("a.txt"), "a\n").unwrap();
    let read = call("read_file", "a.txt");
    let mut args = Vec::new();
    for reply in [&list, &list, &list, &read, &list, "Done."] {
        args.extend(["--mock-reply", reply]);
    }

    let line = "the same call and the same result";
    let (output, lines) = chat(&dir, &args);
    assert!(output.status.success(), "{output:?}");
    assert!(!prompts(&lines).iter().any(|prompt| prompt.contains(line)));

    args.push("--remind-repeats");
    let (output, lines) = chat(&dir, &args);
    assert!(output.status.success(), "{output:?}");
    assert!(arm(&lines).expect("not a plain run").remind_repeats);
    let printed = String::from_utf8_lossy(&output.stdout).into_owned();
    let results: Vec<String> = lines
        .iter()
        .filter_map(|line| match line {
            RecordLine::Protocol { message, .. } => {
                let json = serde_json::to_value(message).unwrap();
                (json["type"] == "tool_result").then(|| json["output"].to_string())
            }
            _ => None,
        })
        .collect();
    let told: Vec<bool> = results.iter().map(|result| result.contains(line)).collect();
    assert_eq!(
        told,
        [false, true, true, false, false],
        "{results:?}\n{printed}"
    );
    assert!(results[1].contains("2 times") && results[2].contains("3 times"));
}

/// Each arm is luu's line and one sentence more, so that a run differs from the
/// plain one by that sentence, and `all` is the four of them.
#[test]
fn the_candidates_are_luu_s_own_line_and_a_sentence_each() {
    let read = |name: &str| {
        let text = std::fs::read_to_string(tasks("system").join(name)).expect(name);
        let more = text.trim().strip_prefix(SYSTEM).expect(name).trim();
        assert!(!more.is_empty(), "{name} adds nothing");
        more.to_string()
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

    // And the rival for `read_file`: its own description and one clause.
    let told = std::fs::read_to_string(tasks("tools/read_file.txt")).unwrap();
    let tools = Tools::standard();
    let own = tools.get("read_file").unwrap().description();
    assert_eq!(told.trim().replace(", in place of cat.", "."), own);
}
