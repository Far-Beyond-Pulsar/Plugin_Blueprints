//! The debugger as the MCP tools use it (`ai_tools::debug`), and the names of a
//! node inside a macro or collapsed node.
//!
//! A canvas knows a node by its id in its own graph; a game runs it under the
//! id it was compiled under, once for each call of its macro
//! ([`GraphNames`]). Breakpoints are turned forward here, and stops back.
//!
//! Everything goes through the panel and its canvases, as a person's clicks do,
//! and never to `script_debug` from beside them.

use std::collections::BTreeSet;
use std::hash::{DefaultHasher, Hash, Hasher};

use engine_backend::services::game_line;
use engine_backend::services::script_debug::{Command, Step, Stop};
use gpui::{App, Context, Entity, Window};

use crate::editor::graph_canvas_panel::GraphCanvasPanel;
use crate::editor::panel::BlueprintEditorPanel;
use crate::features::compilation::report::{GraphNames, NodeAt};

/// The tab id of the main event graph.
const MAIN: &str = "main";

/// A breakpoint as a canvas holds it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Marked {
    /// The canvas's tab: [`MAIN`], or the id of a macro or collapsed node.
    pub graph: String,
    pub node: String,
}

/// The compiled ids of the breakpoints inside macros, kept until a call node or
/// a breakpoint changes.
#[derive(Default)]
pub(super) struct Inlined {
    key: u64,
    nodes: Vec<String>,
}

/// A node that stands for a macro or collapsed node: it is compiled away.
pub(crate) fn is_call(node_type: &str) -> bool {
    node_type.starts_with("macro:") || node_type.starts_with("subgraph:")
}

/// The ids `marked` is compiled under.
fn compiled_ids<'a>(names: &'a GraphNames, marked: &'a Marked) -> Vec<&'a str> {
    if marked.graph == MAIN {
        return vec![marked.node.as_str()];
    }
    let mut ids: Vec<&str> = names
        .nodes()
        .filter(|(_, at)| {
            at.node == marked.node && at.graph.as_ref().is_some_and(|(id, _)| *id == marked.graph)
        })
        .map(|(id, _)| id)
        .collect();
    ids.sort_unstable();
    ids
}

impl BlueprintEditorPanel {
    fn marked_breakpoints(&self, cx: &App) -> Vec<Marked> {
        let mut marked: Vec<Marked> = self
            .graph_panels
            .iter()
            .flat_map(|(tab, canvas)| {
                canvas.read(cx).breakpoints.iter().map(move |node| Marked {
                    graph: tab.clone(),
                    node: node.clone(),
                })
            })
            .collect();
        marked.sort_by(|a, b| (&a.graph, &a.node).cmp(&(&b.graph, &b.node)));
        marked
    }

    /// What changes the compiled ids of `marked`: the breakpoints themselves,
    /// the call nodes of every graph, and whether a marked node is there.
    fn inlined_key(&self, marked: &[Marked], cx: &App) -> u64 {
        fn one(parts: impl Hash) -> u64 {
            let mut hasher = DefaultHasher::new();
            parts.hash(&mut hasher);
            hasher.finish()
        }
        // Added up, as the node maps have no order of their own.
        let mut calls = 0u64;
        let mut present = Vec::new();
        for (tab, canvas) in &self.graph_panels {
            let graph = canvas.read(cx).graph(cx);
            for (id, node) in &graph.nodes {
                if is_call(&node.node_type) {
                    calls = calls.wrapping_add(one((tab, id, &node.node_type)));
                }
            }
            present.extend(
                marked
                    .iter()
                    .filter(|it| it.graph == *tab && graph.nodes.contains_key(&it.node)),
            );
        }
        let closed = self
            .subgraphs
            .iter()
            .chain(self.library_manager.get_all_subgraphs())
            .filter(|definition| !self.graph_panels.iter().any(|(id, _)| *id == definition.id));
        for definition in closed {
            // A library read since then adds definitions.
            calls = calls.wrapping_add(one(&definition.id));
            for (id, node) in &definition.graph.nodes {
                if is_call(&node.node_type) {
                    calls = calls.wrapping_add(one((&definition.id, id, &node.node_type)));
                }
            }
        }
        one((marked, present, calls))
    }

    /// The node ids a game is to stop at, from what the canvases hold.
    pub(super) fn compiled_breakpoints(&mut self, cx: &App) -> BTreeSet<String> {
        let marked = self.marked_breakpoints(cx);
        self.debugger.marked = marked.len();
        let mut nodes: BTreeSet<String> = marked
            .iter()
            .filter(|it| it.graph == MAIN)
            .map(|it| it.node.clone())
            .collect();
        if marked.iter().all(|it| it.graph == MAIN) {
            return nodes;
        }
        let key = self.inlined_key(&marked, cx);
        if self.debugger.inlined.key != key {
            let names = self.graph_names(cx);
            let inlined = marked
                .iter()
                .filter(|it| it.graph != MAIN)
                .flat_map(|it| compiled_ids(&names, it))
                .map(str::to_owned)
                .collect();
            self.debugger.inlined = Inlined {
                key,
                nodes: inlined,
            };
        }
        nodes.extend(self.debugger.inlined.nodes.iter().cloned());
        nodes
    }

    /// The stop's node in the names the canvases use.
    pub(super) fn stop_place(&self, stop: &Stop, cx: &App) -> Option<Place> {
        let compiled = stop.frames.last()?.node.clone()?;
        let at = self.graph_names(cx).get(&compiled).cloned();
        Some(Place { compiled, at })
    }
}

/// Where a game stopped, as compiled and as the graphs name it.
#[derive(Clone, Debug)]
pub(super) struct Place {
    compiled: String,
    at: Option<NodeAt>,
}

impl Place {
    fn own<'a>(&'a self) -> (&'a str, &'a str) {
        match &self.at {
            Some(NodeAt {
                node,
                graph: Some((id, _)),
                ..
            }) => (id, node),
            _ => (MAIN, &self.compiled),
        }
    }

    /// The node to light on the canvas of `tab`: the node itself in its own
    /// graph, and in the main graph the call that leads to it.
    pub(super) fn node_on(&self, tab: &str) -> Option<&str> {
        let (graph, node) = self.own();
        if tab == graph {
            Some(node)
        } else if tab == MAIN {
            self.at.as_ref()?.calls.first().map(String::as_str)
        } else {
            None
        }
    }

    /// The node in its own graph.
    pub(super) fn node(&self) -> &str {
        self.own().1
    }

    /// What the ids of the nodes beside it are compiled under.
    pub(super) fn prefix(&self) -> &str {
        self.compiled.strip_suffix(self.node()).unwrap_or_default()
    }
}

// ---- what the tools ask ------------------------------------------------------

/// A breakpoint, for `blueprint_breakpoints`.
#[derive(Clone, Debug)]
pub(crate) struct Breakpoint {
    pub graph: String,
    /// The macro's or collapsed node's name; `None` in the main graph.
    pub graph_name: Option<String>,
    pub node: String,
    pub title: String,
    pub node_type: String,
    /// The node is still in its graph.
    pub there: bool,
    /// The ids a game runs it under; none when its macro is never called.
    pub compiled: Vec<String>,
}

/// What `blueprint_breakpoints` changed, and what the class has now.
#[derive(Clone, Debug, Default)]
pub(crate) struct Breakpoints {
    /// The graph the call named, by id.
    pub graph: String,
    /// Each node asked for, and whether it had a breakpoint before.
    pub set: Vec<(String, bool)>,
    pub removed: Vec<(String, bool)>,
    pub all: Vec<Breakpoint>,
}

/// A stop, with what the graphs say about its node.
#[derive(Clone, Debug)]
pub(crate) struct StopDetail {
    pub game: u64,
    pub stop: Stop,
    pub at: Option<NodeAt>,
    /// The node's definition id, when the class still has the node.
    pub node_type: Option<String>,
    pub inputs: Vec<WiredInput>,
    /// `(function, node as compiled, node)` of each call, outermost first.
    pub frames: Vec<(String, Option<String>, Option<NodeAt>)>,
}

/// A value wired into the node a game stopped at.
#[derive(Clone, Debug)]
pub(crate) struct WiredInput {
    pub pin: String,
    /// The node that gives it, as compiled and as the graphs name it.
    pub from: String,
    pub from_at: Option<NodeAt>,
    pub from_pin: String,
    /// `None` when the game reported none.
    pub value: Option<String>,
}

/// The debugger as the editor shows it.
#[derive(Clone, Debug, Default)]
pub(crate) struct DebugView {
    pub class: String,
    pub games: Vec<(u64, String)>,
    /// The class's objects in the running games.
    pub objects: Vec<String>,
    /// The object being watched; `None` for every object.
    pub watched: Option<String>,
    /// The stops in this class, without the one the caller has left.
    pub stops: Vec<StopDetail>,
    /// Games stopped in another class: `(game, class, object)`.
    pub elsewhere: Vec<(u64, String, String)>,
    /// A step is on its way to its game.
    pub stepping: bool,
}

impl BlueprintEditorPanel {
    /// The canvas of `graph`: the one that has this id, or else the one the
    /// node tools open for it.
    fn breakpoint_canvas(
        &mut self,
        graph: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Entity<GraphCanvasPanel>, String> {
        if let Some(name) = graph {
            let open = self
                .graph_panels
                .iter()
                .find(|(id, _)| id == name)
                .map(|(_, canvas)| canvas.clone());
            if let Some(canvas) = open {
                return Ok(canvas);
            }
            if let Some(canvas) = self.library_canvas(name)? {
                return Ok(canvas);
            }
        }
        self.tool_canvas(graph, window, cx)
    }

    /// The open canvas of the library macro `name` (an id or a name); `None`
    /// when `name` is no library macro. The node tools open no library tab, as
    /// they change none, but a person can set a breakpoint in one.
    fn library_canvas(&self, name: &str) -> Result<Option<Entity<GraphCanvasPanel>>, String> {
        // The class's own graph comes before a library's of the same name.
        if self
            .subgraphs
            .iter()
            .any(|it| it.id == name || it.name == name)
        {
            return Ok(None);
        }
        let all = self.library_manager.get_all_subgraphs();
        let mut found: Vec<_> = all.into_iter().filter(|it| it.id == name).collect();
        if found.is_empty() {
            let all = self.library_manager.get_all_subgraphs();
            found = all.into_iter().filter(|it| it.name == name).collect();
        }
        let definition = match found.as_slice() {
            [] => return Ok(None),
            [one] => one,
            several => {
                let ids: Vec<&str> = several.iter().map(|it| it.id.as_str()).collect();
                return Err(format!(
                    "Several library macros are named `{name}`. Nothing was changed. Give \
                     `graph` one of these ids: {}.",
                    ids.join(", ")
                ));
            }
        };
        self.graph_panels
            .iter()
            .find(|(id, _)| *id == definition.id)
            .map(|(_, canvas)| Some(canvas.clone()))
            .ok_or_else(|| {
                format!(
                    "`{}` is a macro from a library and its tab is not open. Nothing was \
                     changed. A person has to open it once; then call again.",
                    definition.name
                )
            })
    }

    /// Set and remove breakpoints on the canvas of `graph`, and list the
    /// class's. Nothing changes if a node to set is not there.
    pub(crate) fn tool_breakpoints(
        &mut self,
        set: &[String],
        remove: &[String],
        graph: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Breakpoints, String> {
        let mut answer = Breakpoints::default();
        if !set.is_empty() || !remove.is_empty() {
            let canvas = self.breakpoint_canvas(graph, window, cx)?;
            answer.graph = canvas.read(cx).id.clone();
            let missing: Vec<&str> = {
                let nodes = &canvas.read(cx).graph(cx).nodes;
                set.iter()
                    .filter(|node| !nodes.contains_key(*node))
                    .map(String::as_str)
                    .collect()
            };
            if !missing.is_empty() {
                return Err(format!(
                    "No node `{}` in that graph. No breakpoint was changed. Read the ids with \
                     blueprint_list_nodes, and give `graph` for a node of a macro or collapsed \
                     node.",
                    missing.join("`, `")
                ));
            }
            canvas.update(cx, |canvas, cx| {
                for node in set {
                    let had = !canvas.breakpoints.insert(node.clone());
                    answer.set.push((node.clone(), had));
                }
                for node in remove {
                    let had = canvas.breakpoints.remove(node);
                    answer.removed.push((node.clone(), had));
                }
                cx.notify();
            });
            // The registry, and so the games, have them before the answer.
            self.poll_debugger(cx);
            cx.notify();
        }
        let marked = self.marked_breakpoints(cx);
        if marked.is_empty() {
            return Ok(answer);
        }
        let names = self.graph_names(cx);
        for it in &marked {
            let Some((_, canvas)) = self.graph_panels.iter().find(|(tab, _)| *tab == it.graph)
            else {
                continue;
            };
            let canvas = canvas.read(cx);
            let scene = canvas.canvas.read(cx).scene();
            answer.all.push(Breakpoint {
                graph: it.graph.clone(),
                graph_name: self
                    .open_tabs
                    .iter()
                    .find(|tab| !tab.is_main && tab.id == it.graph)
                    .map(|tab| tab.name.clone()),
                node: it.node.clone(),
                title: scene
                    .node(&it.node)
                    .map(|node| node.presentation.title.clone())
                    .unwrap_or_default(),
                node_type: canvas
                    .graph(cx)
                    .nodes
                    .get(&it.node)
                    .map(|node| node.node_type.clone())
                    .unwrap_or_default(),
                there: canvas.graph(cx).nodes.contains_key(&it.node),
                compiled: compiled_ids(&names, it)
                    .into_iter()
                    .map(str::to_owned)
                    .collect(),
            });
        }
        Ok(answer)
    }

    fn stop_detail(&self, game: u64, stop: &Stop, cx: &App) -> StopDetail {
        let names = self.graph_names(cx);
        let frames = stop
            .frames
            .iter()
            .map(|frame| {
                let at = frame.node.as_deref().and_then(|node| names.get(node));
                (frame.function.clone(), frame.node.clone(), at.cloned())
            })
            .collect();
        let node = stop.frames.last().and_then(|frame| frame.node.as_deref());
        let graph = self.build_graphy_description(cx).ok();
        let mut inputs = Vec::new();
        let mut node_type = None;
        if let (Some(node), Some(graph)) = (node, &graph) {
            node_type = graph.nodes.get(node).map(|node| node.node_type.clone());
            for wire in &graph.connections {
                if wire.target_node != node
                    || !matches!(wire.connection_type, graphy::ConnectionType::Data)
                {
                    continue;
                }
                let value = stop
                    .pins
                    .iter()
                    .find(|pin| pin.node == wire.source_node && pin.pin == wire.source_pin)
                    .map(|pin| pin.value.clone());
                inputs.push(WiredInput {
                    pin: wire.target_pin.clone(),
                    from: wire.source_node.clone(),
                    from_at: names.get(&wire.source_node).cloned(),
                    from_pin: wire.source_pin.clone(),
                    value,
                });
            }
            inputs.sort_by(|a, b| a.pin.cmp(&b.pin));
        }
        StopDetail {
            game,
            stop: stop.clone(),
            at: node.and_then(|node| names.get(node)).cloned(),
            node_type,
            inputs,
            frames,
        }
    }

    /// The debugger now. `left` is the `(game, serial)` of a stop that a step
    /// has left, which the game may not have said yet.
    pub(crate) fn tool_debug_view(&self, left: Option<(u64, u64)>, cx: &App) -> DebugView {
        let class = self.debugger.class.clone().unwrap_or_default();
        let mut stops = Vec::new();
        let mut elsewhere = Vec::new();
        for (game, reply) in &self.debugger.replies {
            let Some(stop) = &reply.stop else { continue };
            if left == Some((*game, stop.serial)) {
                continue;
            }
            if stop.object.class == class {
                stops.push(self.stop_detail(*game, stop, cx));
            } else {
                elsewhere.push((*game, stop.object.class.clone(), stop.object.id.clone()));
            }
        }
        DebugView {
            games: game_line::all_games()
                .into_iter()
                .map(|game| (game.id, game.name))
                .collect(),
            objects: self.debugger.objects.clone(),
            watched: self.debugger.object.clone(),
            stops,
            elsewhere,
            stepping: self.debugger.command.is_some(),
            class,
        }
    }

    /// Choose the object to watch (`Some(None)` for every object), and go on
    /// or step from a stop of this class. Returns the `(game, serial)` of the
    /// stop left. Nothing changes if either is refused.
    pub(crate) fn tool_debug_step(
        &mut self,
        step: Option<Step>,
        game: Option<u64>,
        object: Option<Option<String>>,
        cx: &mut Context<Self>,
    ) -> Result<Option<(u64, u64)>, String> {
        // Takes a step a person has just chosen, and what the games said.
        self.poll_debugger(cx);
        if let Some(Some(id)) = &object {
            if !self.debugger.objects.contains(id) {
                return Err(format!(
                    "No running object `{id}` of this class. Nothing was changed. The running \
                     objects: [{}].",
                    self.debugger.objects.join(", ")
                ));
            }
        }
        let command = match step {
            None => None,
            Some(step) => {
                let class = self.debugger.class.as_deref();
                let stopped: Vec<(u64, u64)> = self
                    .debugger
                    .replies
                    .iter()
                    .filter_map(|(id, reply)| {
                        let stop = reply.stop.as_ref()?;
                        (Some(stop.object.class.as_str()) == class
                            && game.is_none_or(|game| game == *id))
                        .then_some((*id, stop.serial))
                    })
                    .collect();
                let (to, serial) = match stopped.as_slice() {
                    [one] => *one,
                    [] => {
                        return Err(
                            "No game is stopped in this class (with that `game`, if one \
                                    was given). Nothing was changed. Call blueprint_debug_state."
                                .to_owned(),
                        )
                    }
                    several => {
                        let games: Vec<String> =
                            several.iter().map(|(id, _)| id.to_string()).collect();
                        return Err(format!(
                            "Several games are stopped in this class. Nothing was changed. Give \
                             `game`, one of: {}.",
                            games.join(", ")
                        ));
                    }
                };
                if self.debugger.command.is_some() || self.debugger.sent.get(&to) == Some(&serial) {
                    return Err(
                        "A step from this stop is already on its way to its game. Nothing was \
                         changed; call blueprint_debug_state."
                            .to_owned(),
                    );
                }
                Some((to, Command { serial, step }))
            }
        };
        if let Some(object) = object {
            self.debugger.object = object;
        }
        let left = command.map(|(game, command)| (game, command.serial));
        if let Some((to, command)) = command {
            self.debugger.sent.insert(to, command.serial);
            self.debugger.command = Some((to, command));
        }
        self.poll_debugger(cx);
        cx.notify();
        Ok(left)
    }
}

#[cfg(test)]
mod tests {
    use super::{compiled_ids, Marked, Place, MAIN};
    use crate::features::compilation::report::GraphNames;
    use std::collections::HashMap;

    fn graph(nodes: &[(&str, &str)]) -> graphy_blueprint::GraphDescription {
        let nodes: serde_json::Map<String, serde_json::Value> = nodes
            .iter()
            .map(|(id, node_type)| {
                let node = serde_json::json!({
                    "id": id, "node_type": node_type, "position": {"x": 0.0, "y": 0.0},
                    "inputs": [], "outputs": [], "properties": {}
                });
                ((*id).to_owned(), node)
            })
            .collect();
        serde_json::from_value(serde_json::json!({
            "nodes": nodes, "connections": [], "comments": [],
            "metadata": {"name": "g", "description": "", "version": "1.0.0",
                         "created_at": "", "modified_at": ""}
        }))
        .expect("a graph")
    }

    /// `outer` is called twice, and calls `inner`; all have a node `n`.
    fn names() -> GraphNames {
        let main = graph(&[("c1", "macro:outer"), ("c3", "macro:outer"), ("n", "print")]);
        let library = HashMap::from([
            (
                "outer".to_owned(),
                graph(&[("c2", "subgraph:inner"), ("n", "print")]),
            ),
            ("inner".to_owned(), graph(&[("n", "print")])),
        ]);
        GraphNames::of(&main, &library, &HashMap::new())
    }

    #[test]
    fn a_breakpoint_in_a_macro_is_every_call_of_it() {
        let names = names();
        let ids = |graph: &str, node: &str| {
            let marked = Marked {
                graph: graph.into(),
                node: node.into(),
            };
            compiled_ids(&names, &marked)
                .into_iter()
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(MAIN, "n"), ["n"]);
        assert_eq!(ids("outer", "n"), ["c1__n", "c3__n"]);
        assert_eq!(ids("inner", "n"), ["c1__c2__n", "c3__c2__n"]);
        assert!(ids("outer", "gone").is_empty());
    }

    #[test]
    fn a_stop_in_a_nested_macro_is_its_node_and_the_call_in_the_main_graph() {
        let compiled = "c3__c2__n".to_owned();
        let at = names().get(&compiled).cloned();
        let place = Place { compiled, at };
        assert_eq!(place.node_on("inner"), Some("n"));
        assert_eq!(place.node_on(MAIN), Some("c3"));
        assert_eq!(place.node_on("elsewhere"), None);
        assert_eq!(place.node(), "n");
        assert_eq!(place.prefix(), "c3__c2__");
    }
}
