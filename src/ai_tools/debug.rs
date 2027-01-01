//! Breakpoints, stepping and values over MCP (Pulsar-Native#3875, part 3h).
//!
//! The tools act on the open editor (`features::debug::tool`): its canvases
//! hold the breakpoints and its panel tells them to the games, so a person sees
//! and can change everything a tool sets. A wait is spent on the tool's own
//! thread, asking the editor now and then.

use anyhow::{anyhow, Result};
use engine_backend::services::script_debug::Step;
use gpui::{Context, Window};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::path::Path;
use std::sync::mpsc;
use std::time::{Duration, Instant};
use tool_registry_macros::tool;

use super::{ask, live_route, LiveJob};
use crate::editor::panel::BlueprintEditorPanel;
use crate::features::compilation::report::NodeAt;
use crate::features::debug::{Breakpoint, Breakpoints, DebugView, StopDetail, WiredInput};

/// The longest one call waits: a client has limits of its own.
const LONGEST_WAIT: u64 = 60;
const STEP_WAIT: u64 = 2;
/// How often a waiting call looks.
const LOOK: Duration = Duration::from_millis(100);
/// The most nodes one call sets or removes.
const MOST_CHANGED: usize = 128;
/// The most of each list in one answer.
const MOST_BREAKPOINTS: usize = 200;
const MOST_VALUES: usize = 64;
const MOST_FRAMES: usize = 32;
const MOST_OBJECTS: usize = 64;
const MOST_STOPS: usize = 8;
/// Characters of a value in an answer.
const LONGEST_VALUE: usize = 200;
/// Characters at which the game has already cut a value, ending it with `…`.
const GAME_CUT: usize = 121;

/// What a stopped game does to the other tools.
const WHILE_STOPPED: &str = "The game is paused while it is stopped. level_editor_play_input is \
    accepted, but the game reads the input only once it goes on. viewport_screenshot with camera \
    \"play\" shows the paused game. level_editor_play_control can resume it, which also goes on, \
    or stop it.";

/// Do `work` on the editor behind `route`.
fn on_panel<R: Send + 'static>(
    route: &smol::channel::Sender<LiveJob>,
    work: impl FnOnce(
            &mut BlueprintEditorPanel,
            &mut Window,
            &mut Context<BlueprintEditorPanel>,
        ) -> Result<R, String>
        + Send
        + 'static,
) -> Result<R> {
    let (tell, told) = mpsc::channel();
    ask(route, move |canvas| {
        canvas.with_panel(Box::new(move |panel, window, cx| {
            let _ = tell.send(work(panel, window, cx));
        }))
    })?;
    told.try_recv()
        .map_err(|_| anyhow!("The Blueprint editor did not run the call. Nothing was changed."))?
        .map_err(|error| anyhow!("{error}"))
}

/// The node ids the class's compiled module has code for; `None` when the
/// class has no module. Reads the module's file.
fn compiled_nodes(class_dir: &Path) -> Option<HashSet<String>> {
    let (entry, store) = crate::features::class_dirs::class_and_store(class_dir)?;
    let json = engine_fs::virtual_fs::read_to_string(&store.module_path(&entry.id)).ok()?;
    let module = pulsar_script_vm::Module::from_json(&json).ok()?;
    Some(
        module
            .functions
            .iter()
            .filter_map(|function| function.debug.as_ref())
            .flat_map(|debug| &debug.ranges)
            .map(|range| range.loc.node.clone())
            .collect(),
    )
}

/// Whether a game can stop at `breakpoint`, and if not, why.
fn can_stop(
    breakpoint: &Breakpoint,
    module: Option<&HashSet<String>>,
) -> (Option<bool>, Option<&'static str>) {
    if !breakpoint.there {
        return (Some(false), Some("The node is no longer in the graph."));
    }
    if breakpoint.compiled.is_empty() {
        return (
            Some(false),
            Some("No call of this macro or collapsed node is in the main graph."),
        );
    }
    let Some(module) = module else {
        return (
            None,
            Some("The class has no compiled module to look in: call blueprint_compile."),
        );
    };
    if breakpoint.compiled.iter().any(|id| module.contains(id)) {
        (Some(true), None)
    } else {
        (
            Some(false),
            Some(
                "The compiled class has no code for this node: either it was added after the \
                 last compile (call blueprint_compile), or it only gives a value and is not run \
                 as a step of its own.",
            ),
        )
    }
}

fn breakpoints_json(file: &str, changed: &Breakpoints, module: Option<&HashSet<String>>) -> Value {
    let named = |list: &[(String, bool)]| -> Vec<Value> {
        list.iter()
            .map(|(node, existed)| json!({ "node": node, "existed": existed }))
            .collect()
    };
    let all: Vec<Value> = changed
        .all
        .iter()
        .take(MOST_BREAKPOINTS)
        .map(|breakpoint| {
            let (can, why) = can_stop(breakpoint, module);
            let mut out = json!({
                "graph": breakpoint.graph,
                "node": breakpoint.node,
                "title": breakpoint.title,
                "can_stop": can,
            });
            if let Some(name) = &breakpoint.graph_name {
                out["graph_name"] = json!(name);
            }
            if let Some(why) = why {
                out["why"] = json!(why);
            }
            out
        })
        .collect();
    let mut out = json!({
        "ok": true,
        "file": file,
        "set": named(&changed.set),
        "removed": named(&changed.removed),
        "breakpoint_count": changed.all.len(),
        "breakpoints": all,
    });
    if !changed.graph.is_empty() {
        out["graph"] = json!(changed.graph);
    }
    out
}

/// Set and remove breakpoints on nodes of the open Blueprint class, and list
/// all of its breakpoints, those a person set too. Only the nodes named in
/// `remove` lose theirs. A running game gets the change at once. Breakpoints
/// are the editor's, not the class's: they are not saved, make no undo step and
/// go when the editor closes. A game runs what was compiled, so compile after
/// an edit (blueprint_compile); `can_stop` says whether the compiled class has
/// the node. A breakpoint inside a macro or collapsed node stops the game in
/// every call of it. With no arguments the call only lists.
///
/// # Arguments
/// * `set` - Ids of nodes to stop at, as blueprint_list_nodes gives them, at most 128. All must be in the graph, or nothing changes.
/// * `remove` - Ids of nodes whose breakpoint is removed, at most 128.
/// * `graph` - The id or name of the macro or collapsed node that holds the nodes; omit it for the main graph.
#[tool(category = "blueprint", effect = "writes")]
pub fn blueprint_breakpoints(
    set: Option<Vec<String>>,
    remove: Option<Vec<String>>,
    graph: Option<String>,
) -> Result<Value> {
    let (set, remove) = (set.unwrap_or_default(), remove.unwrap_or_default());
    if set.len() > MOST_CHANGED || remove.len() > MOST_CHANGED {
        return Err(anyhow!(
            "At most {MOST_CHANGED} nodes in `set` and in `remove`. Nothing was changed."
        ));
    }
    if let Some(both) = set.iter().find(|node| remove.contains(node)) {
        return Err(anyhow!(
            "`{both}` is in `set` and in `remove`. Nothing was changed."
        ));
    }
    let (key, route) = live_route()?;
    let changed = on_panel(&route, move |panel, window, cx| {
        panel.tool_breakpoints(&set, &remove, graph.as_deref(), window, cx)
    })?;
    let module = (!changed.all.is_empty())
        .then(|| compiled_nodes(&key))
        .flatten();
    Ok(breakpoints_json(
        &key.display().to_string(),
        &changed,
        module.as_ref(),
    ))
}

/// A value in an answer, and whether it was cut short.
fn value_json(value: &str) -> (String, bool) {
    let length = value.chars().count();
    match value.char_indices().nth(LONGEST_VALUE) {
        Some((end, _)) => (format!("{}…", &value[..end]), true),
        None => (value.to_owned(), length >= GAME_CUT && value.ends_with('…')),
    }
}

/// The node and graph of `compiled`, as the node tools name them.
fn place(compiled: Option<&str>, at: Option<&NodeAt>) -> Value {
    let mut out = json!({ "node": at.map(|at| at.node.as_str()).or(compiled) });
    match at.and_then(|at| at.graph.as_ref().map(|graph| (graph, &at.calls))) {
        Some(((id, name), calls)) => {
            out["graph"] = json!(id);
            out["graph_name"] = json!(name);
            out["call_nodes"] = json!(calls);
        }
        None => out["graph"] = json!("main"),
    }
    out
}

fn input_json(input: &WiredInput) -> Value {
    let from = place(Some(&input.from), input.from_at.as_ref());
    let mut out = json!({
        "pin": input.pin,
        "from_node": from["node"],
        "from_graph": from["graph"],
        "from_pin": input.from_pin,
    });
    if let Some(value) = &input.value {
        let (value, cut) = value_json(value);
        out["value"] = json!(value);
        out["cut"] = json!(cut);
    }
    out
}

fn stop_json(detail: &StopDetail) -> Value {
    let stop = &detail.stop;
    let node = stop.frames.last().and_then(|frame| frame.node.as_deref());
    let mut out = place(node, detail.at.as_ref());
    out["game"] = json!(detail.game);
    out["object"] = json!(stop.object.id);
    out["node_type"] = json!(detail.node_type);
    // False: the class in the editor changed since the game's was compiled.
    out["node_in_editor"] = json!(detail.at.is_some());
    out["inputs"] = detail
        .inputs
        .iter()
        .take(MOST_VALUES)
        .map(input_json)
        .collect();
    out["variables"] = stop
        .variables
        .iter()
        .take(MOST_VALUES)
        .map(|(name, value)| {
            let (value, cut) = value_json(value);
            json!({ "name": name, "value": value, "cut": cut })
        })
        .collect();
    // Innermost first, so that a cut keeps where it stopped.
    out["stack"] = detail
        .frames
        .iter()
        .rev()
        .take(MOST_FRAMES)
        .map(|(function, compiled, at)| {
            let mut frame = place(compiled.as_deref(), at.as_ref());
            frame["function"] = json!(function);
            frame
        })
        .collect();
    out["inputs_omitted"] = json!(detail.inputs.len().saturating_sub(MOST_VALUES));
    out["variables_omitted"] = json!(stop.variables.len().saturating_sub(MOST_VALUES));
    out
}

fn status(view: &DebugView, seen_a_game: bool) -> &'static str {
    if !view.stops.is_empty() {
        "stopped"
    } else if !view.elsewhere.is_empty() {
        "stopped_elsewhere"
    } else if !view.games.is_empty() {
        "running"
    } else if seen_a_game {
        "game_ended"
    } else {
        "no_game"
    }
}

fn view_json(file: &str, view: &DebugView, status: &str) -> Value {
    let message = match status {
        "stopped" => WHILE_STOPPED,
        "stopped_elsewhere" => {
            "A game is stopped in another class, so this one does not run on. Open that class and \
             call blueprint_debug_step there, or resume with level_editor_play_control."
        }
        "running" => "No game is stopped in this class.",
        "game_ended" => "The game ended during the wait.",
        _ => {
            "No game is running. Breakpoints are kept, and a game that starts gets them before \
             its first frame."
        }
    };
    json!({
        "ok": true,
        "file": file,
        "class": view.class,
        "status": status,
        "stopped": status == "stopped",
        "games": view.games.iter()
            .map(|(id, name)| json!({ "game": id, "name": name }))
            .collect::<Vec<_>>(),
        "objects": view.objects.iter().take(MOST_OBJECTS).collect::<Vec<_>>(),
        "object_count": view.objects.len(),
        "watched": view.watched,
        "stops": view.stops.iter().take(MOST_STOPS).map(stop_json).collect::<Vec<_>>(),
        "stopped_elsewhere": view.elsewhere.iter().take(MOST_STOPS)
            .map(|(game, class, object)| json!({ "game": game, "class": class, "object": object }))
            .collect::<Vec<_>>(),
        "step_pending": view.stepping,
        "message": message,
    })
}

/// Look until a game stops or the one there was ends, for at most `wait`.
/// `left` is a stop a step has left, which is not waited for.
fn watch(
    route: &smol::channel::Sender<LiveJob>,
    left: Option<(u64, u64)>,
    wait: Duration,
) -> Result<(DebugView, &'static str)> {
    let deadline = Instant::now() + wait;
    let mut seen_a_game = left.is_some();
    loop {
        let view = on_panel(route, move |panel, _, cx| {
            Ok(panel.tool_debug_view(left, cx))
        })?;
        let status = status(&view, seen_a_game);
        seen_a_game |= !view.games.is_empty();
        let more = matches!(status, "running" | "no_game");
        if !more || Instant::now() >= deadline {
            return Ok((view, status));
        }
        std::thread::sleep(LOOK);
    }
}

fn seconds(wait: Option<i64>, default: u64) -> Duration {
    Duration::from_secs(wait.map_or(default, |s| s.clamp(0, LONGEST_WAIT as i64) as u64))
}

/// Say whether a running game is stopped in the open Blueprint class: in which
/// object, at which node, with the values of the node's wired inputs and of the
/// variables, and the calls that led there. A value a pin was given by hand is
/// not listed (blueprint_get_node has it). It works for a game in the viewport
/// and for one in its own window, and lists each game's stop. With
/// `wait_seconds` it waits for a stop: until a game stops, the running game
/// ends or the time is up.
///
/// # Arguments
/// * `wait_seconds` - How long to wait for a stop (default 0, at most 60).
#[tool(category = "blueprint", effect = "read_only")]
pub fn blueprint_debug_state(wait_seconds: Option<i64>) -> Result<Value> {
    let (key, route) = live_route()?;
    let (view, status) = watch(&route, None, seconds(wait_seconds, 0))?;
    Ok(view_json(&key.display().to_string(), &view, status))
}

/// Go on or step from a stop in the open Blueprint class, and choose the object
/// to watch, as the Blueprint editor's debug controls do. After `action` it
/// waits for the next stop and answers as blueprint_debug_state does.
///
/// # Arguments
/// * `action` - continue, into, over or out. Omit it to only choose the object.
/// * `object` - The id of the running object whose breakpoints stop the game, as blueprint_debug_state lists them, or "all" for every object of the class.
/// * `game` - The game to step, when more than one is stopped.
/// * `wait_seconds` - How long to wait for the next stop after `action` (default 2, at most 60).
#[tool(category = "blueprint", effect = "writes")]
pub fn blueprint_debug_step(
    action: Option<String>,
    object: Option<String>,
    game: Option<i64>,
    wait_seconds: Option<i64>,
) -> Result<Value> {
    let step = match action.as_deref() {
        None => None,
        Some("continue") => Some(Step::Continue),
        Some("into") => Some(Step::Into),
        Some("over") => Some(Step::Over),
        Some("out") => Some(Step::Out),
        Some(other) => {
            return Err(anyhow!(
                "`action` is continue, into, over or out, not `{other}`. Nothing was changed."
            ))
        }
    };
    if step.is_none() && object.is_none() {
        return Err(anyhow!(
            "Give `action`, `object` or both. Nothing was changed."
        ));
    }
    let game = match game {
        None => None,
        Some(game) => Some(
            u64::try_from(game)
                .map_err(|_| anyhow!("`game` is not a game's id. Nothing was changed."))?,
        ),
    };
    let object = object.map(|object| (object != "all").then_some(object));
    let (key, route) = live_route()?;
    let left = on_panel(&route, move |panel, _, cx| {
        panel.tool_debug_step(step, game, object, cx)
    })?;
    let wait = match step {
        Some(_) => seconds(wait_seconds, STEP_WAIT),
        None => Duration::ZERO,
    };
    let (view, status) = watch(&route, left, wait)?;
    let mut answer = view_json(&key.display().to_string(), &view, status);
    answer["action"] = json!(action);
    Ok(answer)
}

#[cfg(test)]
mod tests {
    // Named one by one: a glob would bring in gpui's own `test` attribute.
    use super::{breakpoints_json, can_stop, status, value_json, LONGEST_VALUE};
    use crate::editor::panel::BlueprintEditorPanel;
    use crate::features::debug::{Breakpoint, Breakpoints, DebugView};
    use gpui::AppContext as _;
    use serde_json::{json, Value};
    use std::collections::HashSet;
    use std::path::PathBuf;

    fn breakpoint(there: bool, compiled: &[&str]) -> Breakpoint {
        Breakpoint {
            graph: "main".into(),
            graph_name: None,
            node: "p".into(),
            title: "Print".into(),
            there,
            compiled: compiled.iter().map(|id| (*id).to_owned()).collect(),
        }
    }

    #[test]
    fn a_breakpoint_says_whether_a_game_can_stop_there() {
        let module = HashSet::from(["p".to_owned(), "c__n".to_owned()]);
        let answer = |it: Breakpoint| can_stop(&it, Some(&module)).0;
        assert_eq!(answer(breakpoint(true, &["p"])), Some(true));
        assert_eq!(answer(breakpoint(true, &["d__n", "c__n"])), Some(true));
        assert_eq!(answer(breakpoint(true, &["new"])), Some(false));
        assert_eq!(answer(breakpoint(true, &[])), Some(false));
        assert_eq!(answer(breakpoint(false, &["p"])), Some(false));
        assert_eq!(can_stop(&breakpoint(true, &["p"]), None).0, None);

        let changed = Breakpoints {
            graph: "main".into(),
            set: vec![("p".into(), true)],
            removed: vec![("q".into(), false)],
            all: vec![breakpoint(true, &["p"])],
        };
        let out = breakpoints_json("f", &changed, Some(&module));
        assert_eq!(out["set"][0]["existed"], true);
        assert_eq!(out["removed"][0]["existed"], false);
        assert_eq!(out["breakpoints"][0]["can_stop"], true);
        assert_eq!(out["breakpoint_count"], 1);
    }

    #[test]
    fn a_long_value_is_cut_and_says_so() {
        assert_eq!(value_json("7"), ("7".to_owned(), false));
        assert!(value_json(&"x".repeat(LONGEST_VALUE + 1)).1);
        // As the game cuts one.
        assert!(value_json(&format!("{}…", "x".repeat(120))).1);
        assert!(!value_json("wait…").1);
    }

    #[test]
    fn a_game_that_ends_during_a_wait_is_told_apart_from_none() {
        let none = DebugView::default();
        assert_eq!(status(&none, false), "no_game");
        assert_eq!(status(&none, true), "game_ended");
        let one = DebugView {
            games: vec![(1, "Play".into())],
            ..Default::default()
        };
        assert_eq!(status(&one, true), "running");
    }

    /// An editor in a window, answering the tools, with `p` in its main graph.
    struct Editor<'a> {
        class: PathBuf,
        panel: gpui::Entity<BlueprintEditorPanel>,
        cx: &'a mut gpui::VisualTestContext,
    }

    fn editor<'a>(cx: &'a mut gpui::TestAppContext, name: &str) -> Editor<'a> {
        cx.executor().allow_parking();
        cx.update(|cx| {
            ui::init(cx);
            ui::themes::init(cx);
        });
        let mut panel = None;
        let (_, cx) = cx.add_window_view(|window, cx| {
            let editor = cx.new(|cx| BlueprintEditorPanel::new(window, cx));
            editor.update(cx, |panel, cx| panel.initialize_workspace(window, cx));
            panel = Some(editor.clone());
            ui::Root::new(editor.into(), window, cx)
        });
        let panel = panel.unwrap();
        cx.run_until_parked();
        let class = std::env::temp_dir().join(format!("{name}_{}.class", std::process::id()));
        cx.update(|window, cx| {
            let handle = window.window_handle();
            panel.update(cx, |panel, cx| {
                panel.reading = None;
                panel.current_class_path = Some(class.clone());
                panel.attach_ai_graph_updates(class.clone(), handle, cx);
                let canvas = panel.main_canvas().expect("a graph").clone();
                canvas.update(cx, |canvas, cx| {
                    let at = graphy::Position::new(0.0, 0.0);
                    let node = graphy::NodeInstance::new("p", "print", at);
                    let add = vec![graphy::GraphCommand::AddNode(node)];
                    canvas.apply("Paste", add, cx).unwrap();
                });
            });
        });
        cx.run_until_parked();
        Editor { class, panel, cx }
    }

    impl Editor<'_> {
        fn call(&mut self, tool: &'static str, args: Value) -> Result<Value, String> {
            let file = self.class.clone();
            let worker = std::thread::spawn(move || {
                crate::ai_tools::execute_compiled_tool(&file, tool, args)
                    .map_err(|error| error.to_string())
            });
            while !worker.is_finished() {
                self.cx.run_until_parked();
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            self.cx.run_until_parked();
            worker.join().expect("the call")
        }

        fn breakpoints(&mut self) -> Vec<String> {
            self.panel.read_with(self.cx, |panel, cx| {
                let canvas = panel.main_canvas().expect("a graph").read(cx);
                canvas.breakpoints.iter().cloned().collect()
            })
        }
    }

    #[gpui::test]
    fn a_tool_sets_and_removes_only_the_breakpoints_it_names(cx: &mut gpui::TestAppContext) {
        let mut editor = editor(cx, "bp_break");
        // One a person set, on a node the calls do not name.
        editor.panel.clone().update(editor.cx, |panel, cx| {
            let canvas = panel.main_canvas().expect("a graph").clone();
            canvas.update(cx, |canvas, cx| {
                canvas.toggle_breakpoint("theirs".into(), cx)
            });
        });

        let error = editor
            .call("blueprint_breakpoints", json!({ "set": ["p", "nothing"] }))
            .expect_err("no such node");
        assert!(error.contains("No breakpoint was changed"), "{error}");
        assert_eq!(editor.breakpoints(), ["theirs"]);

        let answer = editor
            .call("blueprint_breakpoints", json!({ "set": ["p"] }))
            .unwrap();
        assert_eq!(answer["set"][0]["existed"], false);
        assert_eq!(answer["breakpoint_count"], 2);

        let answer = editor
            .call("blueprint_breakpoints", json!({ "remove": ["p"] }))
            .unwrap();
        assert_eq!(answer["removed"][0]["existed"], true);
        assert_eq!(editor.breakpoints(), ["theirs"]);
    }

    #[gpui::test]
    fn without_a_stop_a_step_is_refused_and_a_wait_ends(cx: &mut gpui::TestAppContext) {
        let mut editor = editor(cx, "bp_step");
        let error = editor
            .call("blueprint_debug_step", json!({ "action": "over" }))
            .expect_err("nothing is stopped");
        assert!(error.contains("Nothing was changed"), "{error}");
        let error = editor
            .call("blueprint_debug_step", json!({ "object": "door-9" }))
            .expect_err("no such object");
        assert!(error.contains("Nothing was changed"), "{error}");
        let answer = editor
            .call("blueprint_debug_state", json!({ "wait_seconds": 1 }))
            .unwrap();
        assert_eq!(answer["stopped"], false);
    }
}
