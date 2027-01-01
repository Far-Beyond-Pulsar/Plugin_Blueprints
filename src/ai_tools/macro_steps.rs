//! The steps of `blueprint_edit` for macros and collapsed nodes.
//!
//! All steps of a call are read and checked against a copy of the class's
//! graphs before the first is done. Each is then done by the function that the
//! editor's buttons call, as one undo step, in a request of its own: what the
//! editor defers to its canvases is done before the next.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use anyhow::{anyhow, Result};
use gpui::{Context, Window};
use graphy::{Connection, GraphDescription};
use graphy_blueprint::{SubGraphInterface, SubGraphKind, SubGraphPin};
use serde::Deserialize;
use serde_json::{json, Value};

use super::class_steps::MAX_STEPS;
use super::{ask, live_route, LiveCanvas, LiveJob};
use crate::core::subgraph_ref::SubGraphReference;
use crate::core::types::NodeType;
use crate::editor::panel::BlueprintEditorPanel;
use crate::features::macros::operations::{
    macro_reaches, new_macro_pin, pin_follow_commands, wires_dropped,
};

/// The keys of the steps this module does.
const KINDS: [&str; 8] = [
    "create_macro",
    "rename_macro",
    "delete_macro",
    "add_macro_pin",
    "set_macro_pin",
    "remove_macro_pin",
    "collapse_nodes",
    "expand_node",
];

fn kind_of(step: &Value) -> Option<&str> {
    step.as_object()?.keys().next().map(String::as_str)
}

pub(super) fn are_macro_steps(steps: &[Value]) -> bool {
    steps
        .iter()
        .any(|step| kind_of(step).is_some_and(|kind| KINDS.contains(&kind)))
}

// ── The steps as written ──────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Step {
    CreateMacro(CreateMacro),
    RenameMacro(RenameMacro),
    DeleteMacro(DeleteMacro),
    AddMacroPin(AddPin),
    SetMacroPin(SetPin),
    RemoveMacroPin(RemovePin),
    CollapseNodes(Collapse),
    ExpandNode(Expand),
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateMacro {
    name: Option<String>,
    #[serde(default)]
    inputs: Vec<NewPin>,
    #[serde(default)]
    outputs: Vec<NewPin>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct NewPin {
    name: String,
    #[serde(rename = "type")]
    pin_type: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RenameMacro {
    graph: String,
    name: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DeleteMacro {
    graph: String,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Side {
    Input,
    Output,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AddPin {
    graph: String,
    side: Side,
    name: String,
    #[serde(rename = "type")]
    pin_type: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SetPin {
    graph: String,
    side: Side,
    pin: String,
    name: Option<String>,
    #[serde(rename = "type")]
    pin_type: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RemovePin {
    graph: String,
    side: Side,
    pin: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Collapse {
    nodes: Vec<String>,
    graph: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Expand {
    node: String,
    graph: Option<String>,
}

// ── What a checked step does ──────────────────────────────────────────────

#[derive(Debug)]
enum Action {
    Create {
        id: String,
        name: String,
        interface: SubGraphInterface,
    },
    Rename {
        id: String,
        name: String,
    },
    Delete {
        id: String,
    },
    Pin {
        id: String,
        is_input: bool,
        change: PinChange,
    },
    Collapse {
        graph: Option<String>,
        nodes: Vec<String>,
        new_id: String,
    },
    Expand {
        graph: Option<String>,
        node: String,
    },
}

#[derive(Clone, Debug)]
enum PinChange {
    Add(SubGraphPin),
    Set {
        pin: String,
        name: Option<String>,
        pin_type: Option<String>,
    },
    Remove {
        pin: String,
    },
}

impl PinChange {
    fn pin_id(&self) -> &str {
        match self {
            Self::Add(pin) => &pin.id,
            Self::Set { pin, .. } | Self::Remove { pin } => pin,
        }
    }

    fn apply(self, pins: &mut Vec<SubGraphPin>) {
        match self {
            Self::Add(pin) => pins.push(pin),
            Self::Set {
                pin,
                name,
                pin_type,
            } => {
                if let Some(found) = pins.iter_mut().find(|p| p.id == pin) {
                    if let Some(name) = name {
                        found.name = name;
                    }
                    if let Some(pin_type) = pin_type {
                        found.data_type = graphy_blueprint::DataType::from_type_str(&pin_type);
                    }
                }
            }
            Self::Remove { pin } => pins.retain(|p| p.id != pin),
        }
    }
}

// ── Checking ──────────────────────────────────────────────────────────────

/// A macro or collapsed node of the class, as the steps so far leave it.
#[derive(Clone, Debug)]
struct Definition {
    id: String,
    name: String,
    kind: SubGraphKind,
    /// The id and name of each pin.
    inputs: Vec<(String, String)>,
    outputs: Vec<(String, String)>,
}

/// The class as the steps are checked on it.
struct Plan {
    definitions: Vec<Definition>,
    /// The id and name of each macro of a library: read only.
    libraries: Vec<(String, String)>,
    /// Every graph of the class; the main graph has no id.
    graphs: HashMap<Option<String>, GraphDescription>,
}

fn valid(what: &str, text: &str) -> Result<String, String> {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return Err(format!("`{text}` is not a valid {what}."));
    }
    Ok(trimmed.to_owned())
}

fn free_pin_name(pins: &[(String, String)], name: &str, except: &str) -> Result<String, String> {
    let name = valid("pin name", name)?;
    if pins.iter().any(|(id, n)| *n == name && id != except) {
        return Err(format!("the pin name `{name}` is taken."));
    }
    Ok(name)
}

impl Plan {
    fn capture(panel: &BlueprintEditorPanel, cx: &gpui::App) -> Self {
        let pins = |pins: &[SubGraphPin]| {
            pins.iter()
                .map(|p| (p.id.clone(), p.name.clone()))
                .collect()
        };
        let definitions = panel
            .subgraphs
            .iter()
            .map(|s| Definition {
                id: s.id.clone(),
                name: s.name.clone(),
                kind: s.kind,
                inputs: pins(&s.interface.inputs),
                outputs: pins(&s.interface.outputs),
            })
            .collect();
        let libraries = panel
            .library_manager
            .get_libraries()
            .values()
            .flat_map(|library| &library.subgraphs)
            .map(|s| (s.id.clone(), s.name.clone()))
            .collect();
        Self {
            definitions,
            libraries,
            graphs: panel.class_graphs(cx).into_iter().collect(),
        }
    }

    /// The macro or collapsed node of the class that `named` is: its id, or
    /// its name when only one has it.
    fn find(&self, named: &str) -> Result<usize, String> {
        if let Some(at) = self.definitions.iter().position(|d| d.id == named) {
            return Ok(at);
        }
        let with_name: Vec<usize> = (0..self.definitions.len())
            .filter(|&at| self.definitions[at].name == named)
            .collect();
        match with_name[..] {
            [at] => Ok(at),
            [] if self
                .libraries
                .iter()
                .any(|(id, name)| id == named || name == named) =>
            {
                Err(format!(
                    "`{named}` is a macro from a library: it can be read and is never changed."
                ))
            }
            [] => {
                let have: Vec<String> = self
                    .definitions
                    .iter()
                    .map(|d| format!("`{}` ({})", d.id, d.name))
                    .collect();
                Err(format!(
                    "no macro or collapsed node is named `{named}`. There are: [{}].",
                    have.join(", ")
                ))
            }
            _ => {
                let ids: Vec<&str> = with_name
                    .iter()
                    .map(|&at| self.definitions[at].id.as_str())
                    .collect();
                Err(format!(
                    "several graphs are named `{named}`: name one by id ({}).",
                    ids.join(", ")
                ))
            }
        }
    }

    fn find_macro(&self, named: &str) -> Result<usize, String> {
        let at = self.find(named)?;
        if self.definitions[at].kind != SubGraphKind::Macro {
            return Err(format!("`{named}` is a collapsed node, not a macro."));
        }
        Ok(at)
    }

    fn free_name(&self, name: &str, except: Option<usize>) -> Result<String, String> {
        let name = valid("macro name", name)?;
        let lower = name.to_lowercase();
        let taken = self
            .definitions
            .iter()
            .enumerate()
            .any(|(at, d)| Some(at) != except && d.name.to_lowercase() == lower);
        if taken {
            return Err(format!("the name `{name}` is taken."));
        }
        Ok(name)
    }

    /// The id of the graph a `graph` argument names; none is the main graph.
    fn graph_id(&self, graph: Option<&str>) -> Result<Option<String>, String> {
        graph
            .map(|named| Ok(self.definitions[self.find(named)?].id.clone()))
            .transpose()
    }

    /// The ids of the macros and collapsed nodes that graph `id` calls.
    fn calls(&self, id: &str) -> Vec<String> {
        let Some(graph) = self.graphs.get(&Some(id.to_owned())) else {
            return Vec::new();
        };
        graph
            .nodes
            .values()
            .filter_map(|node| SubGraphReference::decode(&node.node_type, &[]))
            .map(|reference| reference.id)
            .collect()
    }

    fn check(&mut self, step: Step) -> Result<Action, String> {
        match step {
            Step::CreateMacro(step) => self.create(step),
            Step::RenameMacro(step) => {
                let at = self.find_macro(&step.graph)?;
                let name = self.free_name(&step.name, Some(at))?;
                self.definitions[at].name.clone_from(&name);
                Ok(Action::Rename {
                    id: self.definitions[at].id.clone(),
                    name,
                })
            }
            Step::DeleteMacro(step) => {
                let at = self.find_macro(&step.graph)?;
                let removed = self.definitions.remove(at);
                self.graphs.remove(&Some(removed.id.clone()));
                Ok(Action::Delete { id: removed.id })
            }
            Step::AddMacroPin(step) => {
                let at = self.find_macro(&step.graph)?;
                let pins = self.pins(at, step.side);
                let name = free_pin_name(pins, &step.name, "")?;
                let pin_type = valid("pin type", &step.pin_type)?;
                let id = uuid::Uuid::new_v4().to_string();
                pins.push((id.clone(), name.clone()));
                Ok(self.pin_action(
                    at,
                    step.side,
                    PinChange::Add(new_macro_pin(id, name, &pin_type)),
                ))
            }
            Step::SetMacroPin(step) => {
                let at = self.find_macro(&step.graph)?;
                if step.name.is_none() && step.pin_type.is_none() {
                    return Err("nothing to set: give name or type.".into());
                }
                let pin_type = step.pin_type.map(|t| valid("pin type", &t)).transpose()?;
                let found = self.pin(at, step.side, &step.pin)?;
                let pins = self.pins(at, step.side);
                let name = match step.name {
                    Some(name) => {
                        let name = free_pin_name(pins, &name, &found)?;
                        if let Some((_, old)) = pins.iter_mut().find(|(id, _)| *id == found) {
                            old.clone_from(&name);
                        }
                        Some(name)
                    }
                    None => None,
                };
                let change = PinChange::Set {
                    pin: found,
                    name,
                    pin_type,
                };
                Ok(self.pin_action(at, step.side, change))
            }
            Step::RemoveMacroPin(step) => {
                let at = self.find_macro(&step.graph)?;
                let found = self.pin(at, step.side, &step.pin)?;
                self.pins(at, step.side).retain(|(id, _)| *id != found);
                Ok(self.pin_action(at, step.side, PinChange::Remove { pin: found }))
            }
            Step::CollapseNodes(step) => self.collapse(step),
            Step::ExpandNode(step) => self.expand(step),
        }
    }

    fn pins(&mut self, at: usize, side: Side) -> &mut Vec<(String, String)> {
        let definition = &mut self.definitions[at];
        match side {
            Side::Input => &mut definition.inputs,
            Side::Output => &mut definition.outputs,
        }
    }

    /// The id of the pin `named`, by id or name.
    fn pin(&mut self, at: usize, side: Side, named: &str) -> Result<String, String> {
        let pins = self.pins(at, side);
        if let Some((id, _)) = pins.iter().find(|(id, _)| id == named) {
            return Ok(id.clone());
        }
        let with_name: Vec<&String> = pins
            .iter()
            .filter(|(_, name)| name == named)
            .map(|(id, _)| id)
            .collect();
        match with_name[..] {
            [id] => Ok(id.clone()),
            _ => {
                let have: Vec<String> = pins
                    .iter()
                    .map(|(id, name)| format!("`{id}` ({name})"))
                    .collect();
                Err(format!(
                    "`{named}` names no one pin on that side. Pins: [{}].",
                    have.join(", ")
                ))
            }
        }
    }

    fn pin_action(&self, at: usize, side: Side, change: PinChange) -> Action {
        Action::Pin {
            id: self.definitions[at].id.clone(),
            is_input: matches!(side, Side::Input),
            change,
        }
    }

    fn create(&mut self, step: CreateMacro) -> Result<Action, String> {
        let name = match step.name {
            Some(name) => self.free_name(&name, None)?,
            // The editor's own name for a new macro, the first that is free.
            None => {
                let macros = self.definitions.iter();
                let count = macros.filter(|d| d.kind == SubGraphKind::Macro).count();
                (count + 1..)
                    .find_map(|n| self.free_name(&format!("Macro {n}"), None).ok())
                    .unwrap_or_default()
            }
        };
        let id = uuid::Uuid::new_v4().to_string();
        let mut interface = SubGraphInterface {
            inputs: Vec::new(),
            outputs: Vec::new(),
        };
        let mut named = [Vec::new(), Vec::new()];
        for (side, (new, pins)) in [
            (step.inputs, &mut interface.inputs),
            (step.outputs, &mut interface.outputs),
        ]
        .into_iter()
        .enumerate()
        {
            for pin in new {
                let pin_name = free_pin_name(&named[side], &pin.name, "")?;
                let pin_type = valid("pin type", &pin.pin_type)?;
                let pin_id = uuid::Uuid::new_v4().to_string();
                named[side].push((pin_id.clone(), pin_name.clone()));
                pins.push(new_macro_pin(pin_id, pin_name, &pin_type));
            }
        }
        let [inputs, outputs] = named;
        self.definitions.push(Definition {
            id: id.clone(),
            name: name.clone(),
            kind: SubGraphKind::Macro,
            inputs,
            outputs,
        });
        self.graphs
            .insert(Some(id.clone()), GraphDescription::new(&name));
        Ok(Action::Create {
            id,
            name,
            interface,
        })
    }

    fn collapse(&mut self, step: Collapse) -> Result<Action, String> {
        let graph_id = self.graph_id(step.graph.as_deref())?;
        let graph = self
            .graphs
            .get_mut(&graph_id)
            .ok_or("that graph cannot be read yet.")?;
        let mut nodes = step.nodes;
        nodes.sort();
        nodes.dedup();
        if nodes.is_empty() {
            return Err("these nodes cannot be collapsed: `nodes` is empty.".into());
        }
        for id in &nodes {
            let node = graph.nodes.get(id).ok_or_else(|| {
                format!("these nodes cannot be collapsed: there is no node `{id}` in that graph.")
            })?;
            if matches!(
                NodeType::of(&node.node_type),
                NodeType::MacroEntry | NodeType::MacroExit
            ) {
                return Err(format!(
                    "these nodes cannot be collapsed: `{id}` is the graph's Entry or Exit."
                ));
            }
        }
        // The editor gives up on a wire that names a pin its node lacks.
        let has_pin = |node: &str, pin: &str, output: bool| {
            graph.nodes.get(node).is_some_and(|n| {
                let pins = if output { &n.outputs } else { &n.inputs };
                pins.iter().any(|p| p.id == pin)
            })
        };
        let inside = |node: &String| nodes.contains(node);
        if let Some(wire) = graph.connections.iter().find(|c| {
            inside(&c.source_node) != inside(&c.target_node)
                && !(has_pin(&c.source_node, &c.source_pin, true)
                    && has_pin(&c.target_node, &c.target_pin, false))
        }) {
            return Err(format!(
                "these nodes cannot be collapsed: a wire from `{}` to `{}` ends at a pin that \
                 is not there.",
                wire.source_node, wire.target_node
            ));
        }

        let mut inner = GraphDescription::new("Collapsed");
        for id in &nodes {
            if let Some(node) = graph.nodes.remove(id) {
                inner.add_node(node);
            }
        }
        graph
            .connections
            .retain(|c| !inside(&c.source_node) && !inside(&c.target_node));
        let new_id = uuid::Uuid::new_v4().to_string();
        self.definitions.push(Definition {
            id: new_id.clone(),
            name: format!("Collapsed {}", nodes.len()),
            kind: SubGraphKind::Collapsed,
            inputs: Vec::new(),
            outputs: Vec::new(),
        });
        self.graphs.insert(Some(new_id.clone()), inner);
        Ok(Action::Collapse {
            graph: graph_id,
            nodes,
            new_id,
        })
    }

    fn expand(&mut self, step: Expand) -> Result<Action, String> {
        let graph_id = self.graph_id(step.graph.as_deref())?;
        let graph = self
            .graphs
            .get(&graph_id)
            .ok_or("that graph cannot be read yet.")?;
        let node = graph
            .nodes
            .get(&step.node)
            .ok_or_else(|| format!("there is no node `{}` in that graph.", step.node))?;
        let collapsed = SubGraphReference::id_from_definition_id(&node.node_type)
            .filter(|id| {
                self.definitions
                    .iter()
                    .any(|d| d.id == *id && d.kind == SubGraphKind::Collapsed)
            })
            .map(str::to_owned)
            .ok_or_else(|| format!("`{}` is not a collapsed node.", step.node))?;
        // The editor's rule: a macro does not contain itself.
        if let Some(into) = &graph_id {
            for called in self.calls(&collapsed) {
                let Some(definition) = self.definitions.iter().find(|d| d.id == called) else {
                    continue;
                };
                if macro_reaches(&called, into, |id| self.calls(id)) {
                    return Err(format!(
                        "A macro cannot contain itself: '{}'",
                        definition.name
                    ));
                }
            }
        }
        if let Some(graph) = self.graphs.get_mut(&graph_id) {
            graph.nodes.remove(&step.node);
        }
        Ok(Action::Expand {
            graph: graph_id,
            node: step.node,
        })
    }
}

/// Read every step, then check them in order.
fn plan(plan: &mut Plan, steps: Vec<Step>) -> Result<Vec<Action>, String> {
    steps
        .into_iter()
        .enumerate()
        .map(|(at, step)| {
            plan.check(step)
                .map_err(|error| format!("Step {}: {error}", at + 1))
        })
        .collect()
}

fn read(steps: &[Value]) -> Result<Vec<Step>, String> {
    if steps.len() > MAX_STEPS {
        return Err(format!(
            "{} steps are too many for one call: at most {MAX_STEPS}.",
            steps.len()
        ));
    }
    steps
        .iter()
        .enumerate()
        .map(|(at, step)| {
            if !kind_of(step).is_some_and(|kind| KINDS.contains(&kind)) {
                return Err(format!(
                    "Step {}: steps for macros and collapsed nodes ({}) are given in a call of \
                     their own.",
                    at + 1,
                    KINDS.join(", ")
                ));
            }
            Step::deserialize(step).map_err(|error| format!("Step {}: {error}", at + 1))
        })
        .collect()
}

// ── Doing ─────────────────────────────────────────────────────────────────

/// What a step did, filled at once or by what the editor deferred.
type Outcome = Arc<Mutex<Option<Result<Value, String>>>>;

fn put(outcome: &Outcome, result: Result<Value, String>) {
    *outcome.lock().unwrap_or_else(|e| e.into_inner()) = Some(result);
}

/// Have the editor do `work` and give back what it returns.
fn in_editor<T: Send + 'static>(
    route: &smol::channel::Sender<LiveJob>,
    work: impl FnOnce(
            &mut BlueprintEditorPanel,
            &mut Window,
            &mut Context<BlueprintEditorPanel>,
        ) -> Result<T, String>
        + Send
        + 'static,
) -> Result<T> {
    let slot = Arc::new(Mutex::new(None));
    let filled = slot.clone();
    ask(route, move |canvas: &mut dyn LiveCanvas| {
        canvas.on_editor(Box::new(move |panel, window, cx| {
            let made = work(panel, window, cx)?;
            *filled.lock().unwrap_or_else(|e| e.into_inner()) = Some(made);
            Ok(Value::Null)
        }))
    })?;
    let made = slot.lock().unwrap_or_else(|e| e.into_inner()).take();
    made.ok_or_else(|| anyhow!("The Blueprint editor gave no answer."))
}

/// Check `steps` and do them. The caller holds the lock of the editing tools.
pub(super) fn run(steps: &[Value]) -> Result<Value> {
    let nothing = |error: String| anyhow!("{error} Nothing was changed.");
    let steps = read(steps).map_err(nothing)?;
    let (file, route) = live_route()?;
    let actions = in_editor(&route, move |panel, _, cx| {
        if let Some(error) = &panel.load_error {
            return Err(format!("The class could not be loaded: {error}."));
        }
        if panel.main_canvas().is_none() {
            return Err(
                "The Blueprint graph has not drawn yet: bring the tab to the front, \
                        then retry."
                    .to_owned(),
            );
        }
        plan(&mut Plan::capture(panel, cx), steps)
    })
    .map_err(|error| nothing(error.to_string()))?;

    let mut done = Vec::new();
    for (at, action) in actions.into_iter().enumerate() {
        let outcome = Outcome::default();
        let filled = outcome.clone();
        let result = in_editor(&route, move |panel, window, cx| {
            perform(panel, action, filled, window, cx)
        })
        // A second request: what the first deferred is done by now.
        .and_then(|()| in_editor(&route, move |_, _, _| Ok(outcome)))
        .and_then(|outcome| {
            let result = outcome.lock().unwrap_or_else(|e| e.into_inner()).take();
            result
                .unwrap_or_else(|| Err("the editor did not finish the step.".to_owned()))
                .map_err(|error| anyhow!("{error}"))
        });
        match result {
            Ok(result) => done.push(result),
            Err(error) => {
                return Err(anyhow!(
                    "Step {}: {error} The {at} steps before it were done, each as one undo step.",
                    at + 1
                ))
            }
        }
    }
    let unsaved = in_editor(&route, |panel, _, cx| Ok(panel.has_unsaved_changes(cx)))?;
    Ok(json!({
        "ok": true,
        "undo_steps": done.len(),
        "steps": done,
        "unsaved_changes": unsaved,
        "message": "Call blueprint_save to save the class.",
        "file": file.display().to_string(),
    }))
}

fn pins_json(pins: &[SubGraphPin]) -> Value {
    json!(pins
        .iter()
        .map(|p| json!({ "id": p.id, "name": p.name, "type": p.data_type.to_string() }))
        .collect::<Vec<_>>())
}

fn wire_json(graph: &Option<String>, wire: &Connection) -> Value {
    json!({
        "graph": graph,
        "source_node": wire.source_node,
        "source_pin": wire.source_pin,
        "target_node": wire.target_node,
        "target_pin": wire.target_pin,
    })
}

fn perform(
    panel: &mut BlueprintEditorPanel,
    action: Action,
    outcome: Outcome,
    window: &mut Window,
    cx: &mut Context<BlueprintEditorPanel>,
) -> Result<(), String> {
    match action {
        Action::Create {
            id,
            name,
            interface,
        } => {
            let pins = (pins_json(&interface.inputs), pins_json(&interface.outputs));
            panel.add_local_macro(id.clone(), name.clone(), interface, cx);
            // Opened behind the tab in front, as a new macro is opened: its
            // Entry and Exit are made then.
            panel.tool_canvas(Some(&id), window, cx)?;
            put(
                &outcome,
                Ok(json!({
                    "created_macro": name,
                    "graph": id,
                    "entry": format!("macro_entry_{id}"),
                    "exit": format!("macro_exit_{id}"),
                    "inputs": pins.0,
                    "outputs": pins.1,
                })),
            );
        }
        Action::Rename { id, name } => {
            panel.rename_local_macro(&id, name.clone(), cx);
            put(&outcome, Ok(json!({ "graph": id, "renamed_macro": name })));
        }
        Action::Delete { id } => {
            let mut calls = Vec::new();
            for (graph_id, graph) in panel.class_graphs(cx) {
                if graph_id.as_deref() == Some(id.as_str()) {
                    continue;
                }
                let mut nodes: Vec<&String> = graph
                    .nodes
                    .values()
                    .filter(|n| {
                        SubGraphReference::id_from_definition_id(&n.node_type) == Some(id.as_str())
                    })
                    .map(|n| &n.id)
                    .collect();
                nodes.sort();
                calls.extend(
                    nodes
                        .into_iter()
                        .map(|node| json!({ "graph": graph_id, "node": node })),
                );
            }
            panel.delete_local_macro(&id, window, cx);
            put(
                &outcome,
                Ok(json!({
                    "deleted_macro": id,
                    "calls": calls,
                    "note": "The call nodes listed in `calls` stay, and do not compile until they \
                             are removed or the deletion is undone.",
                })),
            );
        }
        Action::Pin {
            id,
            is_input,
            change,
        } => {
            let mut after = panel
                .subgraphs
                .iter()
                .find(|s| s.id == id)
                .cloned()
                .ok_or("that macro is gone.")?;
            let side = if is_input {
                &mut after.interface.inputs
            } else {
                &mut after.interface.outputs
            };
            change.clone().apply(side);
            let mut removed = Vec::new();
            for (graph_id, graph) in panel.class_graphs(cx) {
                let own = graph_id.as_deref() == Some(id.as_str());
                let commands = pin_follow_commands(&graph, own, &after, &panel.subgraphs);
                let dropped = wires_dropped(&graph, &commands);
                removed.extend(dropped.iter().map(|wire| wire_json(&graph_id, wire)));
            }
            let pin = change.pin_id().to_owned();
            panel.edit_macro_pins(&id, is_input, |pins| change.apply(pins), cx);
            // The rows of the details panel are made again with the new pins.
            panel.macro_pin_name_inputs.retain(|key, _| key.0 != id);
            panel.macro_pin_type_inputs.retain(|key, _| key.0 != id);
            put(
                &outcome,
                Ok(json!({ "graph": id, "pin": pin, "removed_wires": removed })),
            );
        }
        Action::Collapse {
            graph,
            nodes,
            new_id,
        } => {
            let canvas = panel.tool_canvas(graph.as_deref(), window, cx)?;
            // Deferred: the canvas updates this editor while it collapses.
            cx.defer(move |cx| {
                let made = canvas.update(cx, |canvas, cx| {
                    canvas.collapse_nodes(nodes, new_id.clone(), cx)
                });
                let result = made.map(|node| {
                    json!({
                        "collapsed_node": node,
                        "in_graph": graph,
                        "graph": new_id,
                        "entry": format!("collapsed_entry_{new_id}"),
                        "exit": format!("collapsed_exit_{new_id}"),
                    })
                });
                put(
                    &outcome,
                    result.ok_or_else(|| "the editor could not collapse these nodes.".to_owned()),
                );
            });
        }
        Action::Expand { graph, node } => {
            let canvas = panel.tool_canvas(graph.as_deref(), window, cx)?;
            let window = window.window_handle();
            cx.defer(move |cx| {
                let made = cx.update_window(window, |_, window, cx| {
                    canvas.update(cx, |canvas, cx| {
                        canvas.expand_collapsed(node.clone(), window, cx)
                    })
                });
                let result = made
                    .ok()
                    .flatten()
                    .map(|mut nodes| {
                        nodes.sort();
                        json!({ "expanded_node": node, "in_graph": graph, "nodes": nodes })
                    })
                    .ok_or_else(|| "the editor could not expand that node.".to_owned());
                put(&outcome, result);
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use graphy::{NodeInstance, Position};

    fn definition(id: &str, name: &str, kind: SubGraphKind) -> Definition {
        Definition {
            id: id.into(),
            name: name.into(),
            kind,
            inputs: vec![("p".into(), "speed".into())],
            outputs: Vec::new(),
        }
    }

    fn call(id: &str, of: &str) -> NodeInstance {
        let node_type = SubGraphReference::new(of, SubGraphKind::Collapsed).encode();
        NodeInstance::new(id, node_type, Position::new(0.0, 0.0))
    }

    fn class() -> Plan {
        let mut main = GraphDescription::new("main");
        main.add_node(NodeInstance::new("a", "print", Position::new(0.0, 0.0)));
        Plan {
            definitions: vec![
                definition("m", "Blink", SubGraphKind::Macro),
                definition("c", "Collapsed 1", SubGraphKind::Collapsed),
            ],
            libraries: vec![("lib".into(), "Wait".into())],
            graphs: HashMap::from([
                (None, main),
                (Some("m".into()), GraphDescription::new("m")),
                (Some("c".into()), GraphDescription::new("c")),
            ]),
        }
    }

    fn check(steps: Value) -> Result<usize, String> {
        let steps = read(steps.as_array().unwrap())?;
        plan(&mut class(), steps).map(|actions| actions.len())
    }

    #[test]
    fn a_wrong_step_is_named_and_says_why() {
        for (step, why) in [
            (json!({ "create_macro": { "name": "blink" } }), "taken"),
            (json!({ "create_macro": { "name": "  " } }), "not a valid"),
            (
                json!({ "rename_macro": { "graph": "Wait", "name": "x" } }),
                "library",
            ),
            (json!({ "delete_macro": { "graph": "c" } }), "not a macro"),
            (json!({ "delete_macro": { "graph": "nothing" } }), "`m`"),
            (
                json!({ "add_macro_pin": { "graph": "m", "side": "input", "name": "speed", "type": "f32" } }),
                "taken",
            ),
            (
                json!({ "remove_macro_pin": { "graph": "m", "side": "output", "pin": "speed" } }),
                "no one pin",
            ),
            (
                json!({ "collapse_nodes": { "nodes": [] } }),
                "cannot be collapsed",
            ),
            (
                json!({ "collapse_nodes": { "nodes": ["z"] } }),
                "cannot be collapsed",
            ),
            (
                json!({ "expand_node": { "node": "a" } }),
                "not a collapsed node",
            ),
            (
                json!({ "add_variable": { "name": "x", "type": "f32" } }),
                "of their own",
            ),
        ] {
            let error = check(json!([{ "rename_macro": { "graph": "m", "name": "Flash" } }, step]))
                .expect_err(why);
            assert!(
                error.starts_with("Step 2: ") && error.contains(why),
                "{error}"
            );
        }
    }

    #[test]
    fn a_later_step_sees_what_an_earlier_one_made() {
        let steps = json!([
            { "create_macro": { "name": "Jump", "inputs": [{ "name": "go", "type": "execution" }] } },
            { "set_macro_pin": { "graph": "Jump", "side": "input", "pin": "go", "name": "start" } },
            { "remove_macro_pin": { "graph": "Jump", "side": "input", "pin": "start" } },
            { "collapse_nodes": { "nodes": ["a"] } },
        ]);
        assert_eq!(check(steps), Ok(4));
        let steps = json!([
            { "delete_macro": { "graph": "m" } },
            { "rename_macro": { "graph": "m", "name": "x" } },
        ]);
        assert!(check(steps).unwrap_err().starts_with("Step 2: "));
    }

    #[test]
    fn expanding_does_not_put_a_macro_in_itself() {
        let mut class = class();
        let graph = |id: &str, node: NodeInstance| {
            let mut graph = GraphDescription::new(id);
            graph.add_node(node);
            (Some(id.to_owned()), graph)
        };
        // The collapsed node in `m` holds a call of `m`.
        class
            .graphs
            .extend([graph("m", call("n", "c")), graph("c", call("again", "m"))]);
        let steps = read(&[json!({ "expand_node": { "node": "n", "graph": "m" } })]).unwrap();
        let error = plan(&mut class, steps).unwrap_err();
        assert!(
            error.contains("A macro cannot contain itself: 'Blink'"),
            "{error}"
        );
    }
}
