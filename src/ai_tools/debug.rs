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
use crate::features::debug::{is_call, Breakpoint, Breakpoints, DebugView, StopDetail, WiredInput};

/// The longest one call waits. A waiting call holds one of the MCP server's few
/// workers, also after its client is gone, so a client waits longer by calling
/// again.
const LONGEST_WAIT: u64 = 20;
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
            let answer = work(panel, window, cx);
            if answer.is_err() {
                // The canvas only hears that the work ran.
                panel.end_tool_call(true, window, cx);
            }
            let _ = tell.send(answer);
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
    if is_call(&breakpoint.node_type) {
        return (
            Some(false),
            Some(
                "A macro or collapsed node is compiled away and never stops a game: set the \
                 breakpoint on a node inside it, with `graph`.",
            ),
        );
    }
    if matches!(breakpoint.node_type.as_str(), "macro_entry" | "macro_exit") {
        return (
            Some(false),
            Some(
                "The entry and exit of a macro or collapsed node are compiled away: set the \
                 breakpoint on a node between them.",
            ),
        );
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

fn breakpoints_json(
    file: &str,
    changed: &Breakpoints,
    module: Option<&HashSet<String>>,
    offset: usize,
) -> Value {
    let named = |list: &[(String, bool)]| -> Vec<Value> {
        list.iter()
            .map(|(node, existed)| json!({ "node": node, "existed": existed }))
            .collect()
    };
    let all: Vec<Value> = changed
        .all
        .iter()
        .skip(offset)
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
        "offset": offset,
        "breakpoints_omitted": changed.all.len().saturating_sub(offset + all.len()),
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
/// * `graph` - The id or name of the macro or collapsed node that holds the nodes; omit it for the main graph. A library macro only once a person has opened its tab.
/// * `offset` - Where the list of breakpoints starts, when `breakpoints_omitted` says there are more (200 in one answer).
#[tool(category = "blueprint", effect = "writes")]
pub fn blueprint_breakpoints(
    set: Option<Vec<String>>,
    remove: Option<Vec<String>>,
    graph: Option<String>,
    offset: Option<i64>,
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
        from(offset),
    ))
}

fn from(offset: Option<i64>) -> usize {
    offset.map_or(0, |offset| usize::try_from(offset).unwrap_or(0))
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
    out["stack_omitted"] = json!(detail.frames.len().saturating_sub(MOST_FRAMES));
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

fn view_json(file: &str, view: &DebugView, status: &str, object_offset: usize) -> Value {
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
        "objects": view.objects.iter().skip(object_offset).take(MOST_OBJECTS)
            .collect::<Vec<_>>(),
        "object_count": view.objects.len(),
        "object_offset": object_offset,
        "objects_omitted": view.objects.len().saturating_sub(object_offset + MOST_OBJECTS),
        "stops_omitted": view.stops.len().saturating_sub(MOST_STOPS),
        "stopped_elsewhere_omitted": view.elsewhere.len().saturating_sub(MOST_STOPS),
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
/// After a step, `left` is the stop it left: the wait is then for the next stop
/// of that game, whatever other games are stopped.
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
        let more = match left {
            Some((game, _)) => {
                view.games.iter().any(|(id, _)| *id == game)
                    && !view.stops.iter().any(|stop| stop.game == game)
                    && !view.elsewhere.iter().any(|(id, ..)| *id == game)
            }
            None => matches!(status, "running" | "no_game"),
        };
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
/// ends or the time is up. To wait longer, call again.
///
/// # Arguments
/// * `wait_seconds` - How long to wait for a stop (default 0, at most 20).
/// * `object_offset` - Where the list of running objects starts, when `objects_omitted` says there are more (64 in one answer).
#[tool(category = "blueprint", effect = "read_only")]
pub fn blueprint_debug_state(
    wait_seconds: Option<i64>,
    object_offset: Option<i64>,
) -> Result<Value> {
    let (key, route) = live_route()?;
    let (view, status) = watch(&route, None, seconds(wait_seconds, 0))?;
    let file = key.display().to_string();
    Ok(view_json(&file, &view, status, from(object_offset)))
}

/// The answer when the call was done and the state cannot be read after it: a
/// failed call would say that nothing changed.
fn unread_json(file: &str, action: Option<&str>, stepped: bool, error: &str) -> Value {
    let done = if stepped {
        "The step was sent"
    } else {
        "The object to watch was chosen"
    };
    json!({
        "ok": true,
        "file": file,
        "action": action,
        "step_sent": stepped,
        "status": "unknown",
        "message": format!(
            "{done}, but the state could not be read afterwards. Call blueprint_debug_state. \
             The reading failed with: {error}"
        ),
    })
}

/// Go on or step from a stop in the open Blueprint class, and choose the object
/// to watch, as the Blueprint editor's debug controls do. After `action` it
/// waits for the next stop and answers as blueprint_debug_state does.
///
/// # Arguments
/// * `action` - continue, into, over or out. Omit it to only choose the object.
/// * `object` - The id of the running object whose breakpoints stop the game, as blueprint_debug_state lists them, or "all" for every object of the class.
/// * `game` - The game to step, when more than one is stopped.
/// * `wait_seconds` - How long to wait for the next stop after `action` (default 2, at most 20).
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
    let file = key.display().to_string();
    let (view, status) = match watch(&route, left, wait) {
        Ok(seen) => seen,
        Err(error) => {
            let error = error.to_string();
            return Ok(unread_json(
                &file,
                action.as_deref(),
                left.is_some(),
                &error,
            ));
        }
    };
    let mut answer = view_json(&file, &view, status, 0);
    answer["action"] = json!(action);
    answer["step_sent"] = json!(left.is_some());
    Ok(answer)
}

#[cfg(test)]
mod tests {
    // Named one by one: a glob would bring in gpui's own `test` attribute.
    use super::{breakpoints_json, can_stop, status, unread_json, value_json, LONGEST_VALUE};
    use crate::editor::panel::BlueprintEditorPanel;
    use crate::features::debug::{Breakpoint, Breakpoints, DebugView};
    use engine_backend::scene::SharedScene;
    use engine_backend::services::game_line::{self, EditorLine};
    use engine_backend::services::script_debug::{
        Frame, Object, Reply, Request, Step, Stop, QUESTION,
    };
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
            node_type: "print".into(),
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

        for (node_type, says) in [("macro:m", "inside"), ("macro_entry", "between")] {
            let mut call = breakpoint(true, &["p"]);
            call.node_type = node_type.into();
            let (can, why) = can_stop(&call, Some(&module));
            assert_eq!(can, Some(false));
            assert!(why.unwrap().contains(says), "{why:?}");
        }
        let unread = unread_json("f", Some("over"), true, "busy");
        assert_eq!(unread["ok"], true);
        assert_eq!(unread["step_sent"], true);

        let changed = Breakpoints {
            graph: "main".into(),
            set: vec![("p".into(), true)],
            removed: vec![("q".into(), false)],
            all: vec![breakpoint(true, &["p"])],
        };
        let out = breakpoints_json("f", &changed, Some(&module), 0);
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
        /// Games that answer the debugger while a call runs.
        games: Vec<FakeGame>,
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
        Editor {
            class,
            panel,
            cx,
            games: Vec::new(),
        }
    }

    impl Editor<'_> {
        fn call(&mut self, tool: &'static str, args: Value) -> Result<Value, String> {
            let file = self.class.clone();
            let worker = std::thread::spawn(move || {
                crate::ai_tools::execute_compiled_tool(&file, tool, args)
                    .map_err(|error| error.to_string())
            });
            while !worker.is_finished() {
                self.turn();
            }
            self.cx.run_until_parked();
            worker.join().expect("the call")
        }

        /// One turn of the editor and of the games.
        fn turn(&mut self) {
            self.cx.run_until_parked();
            if !self.games.is_empty() {
                self.panel
                    .update(self.cx, |panel, cx| panel.poll_debugger(cx));
                for game in &mut self.games {
                    game.answer();
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }

        /// Turn until the editor shows `count` stops of its class.
        fn until_stops(&mut self, count: usize) {
            for _ in 0..1000 {
                self.turn();
                let stops = self
                    .panel
                    .read_with(self.cx, |panel, cx| panel.tool_debug_view(None, cx).stops);
                if stops.len() == count {
                    return;
                }
            }
            panic!("the editor never showed {count} stops");
        }

        /// A running game with one object of the editor's class.
        fn play(&mut self, name: &str) -> usize {
            let class = self.class.file_stem().unwrap().to_str().unwrap();
            self.games.push(FakeGame::start(name, class));
            self.games.len() - 1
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

    /// Tests with a game take turns: every editor sees every running game.
    static PLAYING: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn playing() -> std::sync::MutexGuard<'static, ()> {
        PLAYING
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// A game on the game line that stops where a test says.
    struct FakeGame {
        /// `None` once it has ended.
        line: Option<EditorLine>,
        _open: game_line::OpenLine,
        id: u64,
        object: Object,
        scene: SharedScene,
        stop: Option<Stop>,
        /// `(questions still to answer first, stop)`.
        next: Option<(u32, Stop)>,
        /// The questions it still answers before it ends.
        ends_in: Option<u32>,
        /// The breakpoints the editor last told it for its class.
        wanted: Vec<String>,
        steps: Vec<Step>,
    }

    impl FakeGame {
        fn start(name: &str, class: &str) -> Self {
            let open = game_line::open_in_editor(name).expect("a line");
            let line = EditorLine::connect_to(&open.variable().1).expect("connected");
            let id = game_line::all_games()
                .into_iter()
                .find(|game| game.name == name)
                .expect("listed")
                .id;
            Self {
                line: Some(line),
                _open: open,
                id,
                object: Object {
                    id: format!("{name}-object"),
                    class: class.to_owned(),
                },
                scene: std::sync::Arc::new(engine_backend::scene::new_scene().into()),
                stop: None,
                next: None,
                ends_in: None,
                wanted: Vec::new(),
                steps: Vec::new(),
            }
        }

        /// Stop at `node` after `later` more questions.
        fn stop_at(&mut self, serial: u64, node: &str, later: u32) {
            let stop = Stop {
                serial,
                object: self.object.clone(),
                frames: vec![Frame {
                    function: "begin_play".into(),
                    node: Some(node.to_owned()),
                }],
                pins: Vec::new(),
                variables: Vec::new(),
            };
            self.next = Some((later, stop));
        }

        fn answer(&mut self) {
            let Some(line) = &self.line else { return };
            let (object, stop, next) = (&self.object, &mut self.stop, &mut self.next);
            let (wanted, steps) = (&mut self.wanted, &mut self.steps);
            let mut answered = 0;
            line.answer_with(&self.scene, |name, about| {
                if name != QUESTION {
                    return None;
                }
                answered += 1;
                let request: Request = serde_json::from_value(about.clone()).expect("a request");
                if let Some(class) = request.classes.iter().find(|it| it.class == object.class) {
                    wanted.clone_from(&class.nodes);
                }
                if let Some(command) = request.command {
                    if stop.as_ref().is_some_and(|it| it.serial == command.serial) {
                        *stop = None;
                        steps.push(command.step);
                    }
                }
                // The next stop comes only once the one there is, is left.
                if stop.is_none() {
                    match next.take() {
                        Some((0, it)) => *stop = Some(it),
                        Some((later, it)) => *next = Some((later - 1, it)),
                        None => {}
                    }
                }
                let reply = Reply {
                    objects: vec![object.clone()],
                    stop: stop.clone(),
                    ran: Vec::new(),
                };
                Some(Ok(serde_json::to_value(reply).expect("a reply")))
            });
            if let Some(left) = &mut self.ends_in {
                *left = left.saturating_sub(answered);
                if *left == 0 {
                    self.line = None;
                }
            }
        }
    }

    /// A macro `m` with the node `n`, called by the node `c` of the main graph.
    fn add_macro(editor: &mut Editor<'_>) {
        let definition: graphy_blueprint::SubGraph = serde_json::from_value(json!({
            "id": "m",
            "kind": "macro",
            "name": "Blink",
            "description": "",
            "graph": {
                "nodes": { "n": {
                    "id": "n", "node_type": "print", "position": {"x": 0.0, "y": 0.0},
                    "inputs": [], "outputs": [], "properties": {}
                } },
                "connections": [], "comments": [],
                "metadata": {"name": "Blink", "description": "", "version": "1.0.0",
                             "created_at": "", "modified_at": ""}
            },
            "interface": { "inputs": [], "outputs": [] },
            "metadata": { "created_at": "", "modified_at": "" },
            "macro_config": graphy_blueprint::MacroConfiguration::default(),
        }))
        .expect("a definition");
        editor.panel.clone().update(editor.cx, |panel, cx| {
            panel.subgraphs.push(definition);
            let canvas = panel.main_canvas().expect("a graph").clone();
            canvas.update(cx, |canvas, cx| {
                let at = graphy::Position::new(200.0, 0.0);
                let node = graphy::NodeInstance::new("c", "macro:m", at);
                let add = vec![graphy::GraphCommand::AddNode(node)];
                canvas.apply("Paste", add, cx).unwrap();
            });
        });
        editor.cx.run_until_parked();
    }

    #[gpui::test]
    fn a_game_stops_inside_a_macro_and_steps_out_of_it(cx: &mut gpui::TestAppContext) {
        let _turn = playing();
        let mut editor = editor(cx, "bp_macro");
        add_macro(&mut editor);
        let game = editor.play("macro-game");

        let answer = editor
            .call(
                "blueprint_breakpoints",
                json!({ "set": ["n"], "graph": "m" }),
            )
            .unwrap();
        assert_eq!(answer["breakpoint_count"], 1);

        // The stop arrives while the call waits.
        editor.games[game].stop_at(1, "c__n", 10);
        let answer = editor
            .call("blueprint_debug_state", json!({ "wait_seconds": 10 }))
            .unwrap();
        assert_eq!(editor.games[game].wanted, ["c__n"]);
        assert_eq!(answer["status"], "stopped", "{answer}");
        let stop = &answer["stops"][0];
        assert_eq!(stop["node"], "n");
        assert_eq!(stop["graph"], "m");
        assert_eq!(stop["call_nodes"], json!(["c"]));
        assert_eq!(stop["object"], "macro-game-object");

        // The stop that was left is not the answer.
        editor.games[game].stop_at(2, "p", 10);
        let answer = editor
            .call(
                "blueprint_debug_step",
                json!({ "action": "out", "wait_seconds": 10 }),
            )
            .unwrap();
        assert_eq!(editor.games[game].steps, [Step::Out]);
        assert_eq!(answer["step_sent"], true);
        assert_eq!(answer["stops"][0]["node"], "p", "{answer}");
        assert_eq!(answer["stops"][0]["graph"], "main");
    }

    #[gpui::test]
    fn a_step_waits_for_its_own_game(cx: &mut gpui::TestAppContext) {
        let _turn = playing();
        let mut editor = editor(cx, "bp_two");
        let (first, second) = (editor.play("two-first"), editor.play("two-second"));
        editor.games[first].stop_at(1, "p", 0);
        editor.games[second].stop_at(1, "p", 0);
        editor.until_stops(2);

        let id = editor.games[first].id;
        editor.games[first].stop_at(2, "p", 10);
        let answer = editor
            .call(
                "blueprint_debug_step",
                json!({ "action": "over", "game": id, "wait_seconds": 10 }),
            )
            .unwrap();
        let stops = answer["stops"].as_array().expect("stops");
        assert!(stops.iter().any(|stop| stop["game"] == id), "{answer}");
    }

    #[gpui::test]
    fn one_stop_is_left_once(cx: &mut gpui::TestAppContext) {
        let _turn = playing();
        let mut editor = editor(cx, "bp_once");
        let game = editor.play("once-game");
        editor.games[game].stop_at(1, "p", 0);
        editor.until_stops(1);

        // A person presses Continue just before the call.
        let refused = editor.panel.clone().update(editor.cx, |panel, cx| {
            let canvas = panel.main_canvas().expect("a graph").clone();
            canvas.update(cx, |canvas, cx| canvas.debug_step(Step::Continue, cx));
            panel.tool_debug_step(Some(Step::Into), None, None, cx)
        });
        let error = refused.expect_err("the stop is left already");
        assert!(error.contains("already on its way"), "{error}");
        for _ in 0..1000 {
            if !editor.games[game].steps.is_empty() {
                break;
            }
            editor.turn();
        }
        assert_eq!(editor.games[game].steps, [Step::Continue]);
    }

    #[gpui::test]
    fn a_game_that_ends_ends_the_wait(cx: &mut gpui::TestAppContext) {
        let _turn = playing();
        let mut editor = editor(cx, "bp_end");
        let game = editor.play("ending-game");
        editor.games[game].ends_in = Some(40);
        let answer = editor
            .call("blueprint_debug_state", json!({ "wait_seconds": 15 }))
            .unwrap();
        assert_eq!(answer["status"], "game_ended", "{answer}");
    }

    #[gpui::test]
    fn a_library_macro_is_named_only_once_its_tab_is_open(cx: &mut gpui::TestAppContext) {
        let mut editor = editor(cx, "bp_library");
        editor.panel.clone().update(editor.cx, |panel, _| {
            let mut library = graphy_blueprint::SubGraphLibrary::new("std", "Standard", "General");
            library.subgraphs.push(
                serde_json::from_value(json!({
                    "id": "theirs",
                    "kind": "macro",
                    "name": "Wait",
                    "description": "",
                    "graph": graphy_blueprint::GraphDescription::new("Wait"),
                    "interface": { "inputs": [], "outputs": [] },
                    "metadata": { "created_at": "", "modified_at": "" },
                    "macro_config": graphy_blueprint::MacroConfiguration::default(),
                }))
                .expect("a definition"),
            );
            panel.library_manager.register_library(library);
        });
        let error = editor
            .call(
                "blueprint_breakpoints",
                json!({ "set": ["n"], "graph": "Wait" }),
            )
            .expect_err("not open");
        assert!(error.contains("A person has to open it"), "{error}");
    }
}
