//! `blueprint_compile` (Pulsar-Native#3875, part 5): the toolbar's Compile
//! over MCP. The editor runs it, as for a person, and keeps the result
//! (`features::compilation::report`).

use anyhow::{anyhow, Result};
use serde_json::{json, Value};
use std::sync::mpsc;
use std::time::Duration;
use tool_registry_macros::tool;

use super::{ask, live_route};
use crate::core::types::CompileMode;
use crate::features::compilation::compiler::CompileAsk;
use crate::features::compilation::report::{CompileProblem, CompileReport};

/// The longest one call waits: a client has limits of its own.
const LONGEST_WAIT: u64 = 60;
const DEFAULT_WAIT: u64 = 30;
/// The most errors, and the most warnings, one answer holds.
const PAGE: usize = 50;

/// Compile the open Blueprint class with the editor's Compile button and the
/// target it is set to (script or Rust), and wait for the result. It compiles
/// what the editor holds, saved or not, and does not save the graph. It writes
/// the compiled module into the project's store, or for the Rust target
/// overwrites the class's `vars/mod.rs`, `events/` and `mod.rs` and its
/// variables file, and adds the class to the `mod.rs` beside the class folder.
/// A script compile that finds errors in the class removes its earlier module.
/// A failed Rust compile may already have written some of the files. None of
/// this can be undone. While a compile runs, another call waits for that one,
/// starts none and answers `joined`: the run does not have later edits. Errors
/// name their graph and node, and are listed in the Problems panel.
///
/// # Arguments
/// * `wait_seconds` - How long to wait for the compile to end (default 30, at most 60; 0 does not wait).
/// * `last_result` - True starts no compile: report the one running, or the last one of this editor.
/// * `offset` - Errors and warnings to skip, when there are more than one answer holds.
#[tool(category = "blueprint", effect = "destructive")]
pub fn blueprint_compile(
    wait_seconds: Option<i64>,
    last_result: Option<bool>,
    offset: Option<i64>,
) -> Result<Value> {
    let wait = Duration::from_secs(
        wait_seconds.map_or(DEFAULT_WAIT, |s| s.clamp(0, LONGEST_WAIT as i64) as u64),
    );
    let offset = offset.unwrap_or(0).max(0) as usize;
    let start = !last_result.unwrap_or(false);
    let (key, route) = live_route()?;
    let file = key.display().to_string();
    match ask(&route, move |canvas| canvas.compile(start))? {
        CompileAsk::Ended(report) => {
            let mut answer = answer(&file, &report, offset);
            add_note(
                &mut answer,
                "This is an earlier compile's result: edits made since are not in it.",
            );
            Ok(answer)
        }
        CompileAsk::Never => Ok(json!({
            "ok": false,
            "status": "not_run",
            "file": file,
            "message": "This editor has not compiled the class. Call blueprint_compile \
                        without last_result.",
        })),
        CompileAsk::Running {
            run,
            result,
            joined,
        } => match result.recv_timeout(wait) {
            Ok(report) => {
                let mut answer = answer(&file, &report, offset);
                if joined {
                    answer["joined"] = json!(true);
                    add_note(
                        &mut answer,
                        "This call joined a compile that was already running, which does \
                         not have edits made since it began. Call blueprint_compile again \
                         to compile them.",
                    );
                }
                Ok(answer)
            }
            Err(mpsc::RecvTimeoutError::Timeout) => Ok(json!({
                "ok": false,
                "status": "running",
                "run": run,
                "joined": joined,
                "file": file,
                "message": format!(
                    "The compile had not ended after {wait:?}. It goes on: call \
                     blueprint_compile with last_result true to read its result."
                ),
            })),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(anyhow!(
                "The Blueprint editor closed before the compile reported its result. It may \
                 still finish: check logs_query."
            )),
        },
    }
}

/// Puts `note` before the answer's message.
fn add_note(answer: &mut Value, note: &str) {
    let message = format!("{note} {}", answer["message"].as_str().unwrap_or_default());
    answer["message"] = json!(message.trim_end());
}

fn problem_json(problem: &CompileProblem) -> Value {
    let mut out = json!({ "message": problem.message });
    if let Some(at) = &problem.at {
        out["node"] = json!(at.node);
        match &at.graph {
            None => out["graph"] = json!("main"),
            Some((id, name)) => {
                out["graph"] = json!(id);
                out["macro"] = json!(name);
                out["call_nodes"] = json!(at.calls);
            }
        }
    }
    out
}

fn answer(file: &str, report: &CompileReport, offset: usize) -> Value {
    let page = |problems: &[CompileProblem]| -> Vec<Value> {
        problems
            .iter()
            .skip(offset)
            .take(PAGE)
            .map(problem_json)
            .collect()
    };
    let rust = report.target == CompileMode::DirectRust;
    let mut notes = Vec::new();
    let next = offset.saturating_add(PAGE);
    if next < report.errors.len().max(report.warnings.len()) {
        notes.push(format!(
            "More errors or warnings: call with last_result true and offset {next}."
        ));
    }
    if report.unsaved_changes {
        notes.push(
            "The compile read changes that the class's files do not have; blueprint_save keeps \
             them."
                .to_owned(),
        );
    }
    json!({
        "ok": report.compiled,
        "status": if report.compiled { "compiled" } else { "failed" },
        "compiled": report.compiled,
        "run": report.run,
        "target": if rust { "rust" } else { "script" },
        "file": file,
        "error_count": report.errors.len(),
        "errors": page(&report.errors),
        "warning_count": report.warnings.len(),
        "warnings": page(&report.warnings),
        "files": report.files.iter().map(|path| path.display().to_string()).collect::<Vec<_>>(),
        "module_removed": report.module_removed,
        "unsaved_changes": report.unsaved_changes,
        // The compile never saves the graph. The Rust target saves the variables.
        "class_saved": false,
        "variables_saved": report.files.iter().any(|path| path.ends_with("vars_save.json")),
        "message": notes.join(" "),
    })
}

#[cfg(test)]
mod tests {
    use super::super::fake::FakeCanvas;
    use super::super::{execute_compiled_tool, register_live_editor, LiveCanvas, LiveJob};
    use super::*;
    use crate::features::compilation::report::{CompileRuns, NodeAt};
    use graphy::GraphDescription;
    use std::path::PathBuf;

    fn editor(name: &str) -> (PathBuf, smol::channel::Receiver<LiveJob>) {
        let class = std::env::temp_dir().join(format!("{name}_{}.class", std::process::id()));
        let receiver = register_live_editor(
            class.clone(),
            GraphDescription::new("EventGraph"),
            Default::default(),
        );
        (class, receiver)
    }

    /// One call, against an editor that answers `compiling`.
    fn call(name: &str, compiling: CompileAsk, args: Value) -> Value {
        let (class, requests) = editor(name);
        let ui = std::thread::spawn(move || {
            let job = requests.recv_blocking().expect("a compile request");
            let mut canvas: Box<dyn LiveCanvas> = Box::new(FakeCanvas {
                asked: Default::default(),
                saving: None,
                compiling: Some(compiling),
            });
            job(&mut canvas);
        });
        let answer = execute_compiled_tool(&class, "blueprint_compile", args).unwrap();
        ui.join().unwrap();
        answer
    }

    fn report(compiled: bool, errors: Vec<CompileProblem>) -> CompileReport {
        CompileReport {
            run: 0,
            target: CompileMode::BytecodeVm,
            compiled,
            errors,
            warnings: Vec::new(),
            files: Vec::new(),
            module_removed: false,
            unsaved_changes: false,
        }
    }

    #[test]
    fn a_compile_past_the_time_limit_is_reported_as_running_and_read_later() {
        let mut runs = CompileRuns::default();
        runs.begin();
        let answer = call(
            "bp_compile_slow",
            CompileAsk::Running {
                run: runs.run(),
                result: runs.wait(),
                joined: true,
            },
            json!({ "wait_seconds": 0 }),
        );
        assert_eq!(answer["status"], "running");
        assert_eq!(answer["run"], 1);
        assert_eq!(answer["joined"], true);

        runs.finish(report(true, Vec::new()));
        let answer = call(
            "bp_compile_read",
            CompileAsk::Ended(runs.last().unwrap()),
            json!({ "last_result": true }),
        );
        assert_eq!(answer["status"], "compiled");
        assert_eq!(answer["run"], 1);
    }

    #[test]
    fn the_last_result_of_an_editor_that_never_compiled_is_not_run() {
        let answer = call(
            "bp_compile_never",
            CompileAsk::Never,
            json!({ "last_result": true }),
        );
        assert_eq!(answer["status"], "not_run");
    }

    #[test]
    fn a_class_that_is_not_open_is_refused() {
        let class = std::env::temp_dir().join("bp_compile_closed.class");
        assert!(execute_compiled_tool(&class, "blueprint_compile", json!({})).is_err());
    }

    #[test]
    fn errors_name_their_graph_and_are_paged() {
        let errors = (0..PAGE + 1)
            .map(|i| CompileProblem {
                message: format!("wrong {i}"),
                at: Some(NodeAt {
                    node: "n".into(),
                    graph: Some(("m1".into(), "Open".into())),
                    calls: vec!["c".into()],
                }),
            })
            .collect::<Vec<_>>();
        let answer = super::answer("f", &report(false, errors), 0);
        assert_eq!(answer["error_count"], PAGE + 1);
        assert_eq!(answer["errors"].as_array().unwrap().len(), PAGE);
        assert_eq!(answer["errors"][0]["node"], "n");
        assert_eq!(answer["errors"][0]["graph"], "m1");
        assert_eq!(answer["errors"][0]["macro"], "Open");
        assert_eq!(answer["errors"][0]["call_nodes"][0], "c");
    }

    #[test]
    fn warnings_are_paged() {
        let mut report = report(true, Vec::new());
        report.warnings = (0..PAGE + 1)
            .map(|i| CompileProblem {
                message: format!("odd {i}"),
                at: None,
            })
            .collect();
        let answer = super::answer("f", &report, 0);
        assert_eq!(answer["warning_count"], PAGE + 1);
        assert_eq!(answer["warnings"].as_array().unwrap().len(), PAGE);
        let message = answer["message"].as_str().unwrap();
        assert!(message.contains(&format!("offset {PAGE}")), "{message}");

        let answer = super::answer("f", &report, PAGE);
        assert_eq!(answer["warnings"].as_array().unwrap().len(), 1);
        assert_eq!(answer["warnings"][0]["message"], format!("odd {PAGE}"));
        assert_eq!(answer["message"], "");
    }
}
