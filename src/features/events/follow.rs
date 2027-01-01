//! What the graphs do when the class's custom events change, beyond the open
//! graphs' On and Dispatch pins (`operations.rs`).
//!
//! - A graph of the class with no open tab follows too, as part of the same
//!   edit of the class. What is done to it, and to a tab without a canvas, is
//!   kept with that edit, so that Undo takes it back from a canvas too.
//! - The nodes that name an event by its name (`event::send::<Class>.<Event>`
//!   and the like) follow a new name and the event's fields.
//! - The nodes that send a deleted event stay, marked and listed in the
//!   Problems panel, like any node whose source is gone.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use gpui::Context;
use graphy::{
    ChangeSet, DataType, GraphChange, GraphCommand, GraphDescription, NodeInstance, PinInstance,
    PinType,
};
use pulsar_findings::{Action, Callback, Category, Finding, Location, Severity};

use super::retarget::NodeRequest;
use crate::core::graph::{CustomEventField, EventDefinition};
use crate::editor::panel::BlueprintEditorPanel;
use crate::editor::tabs::TabDoc;
use crate::features::macros::operations::pin_instance;
use crate::features::undo::class::GraphStep;

/// The node types that name an event by `<Class>.<Event>`.
const BY_NAME: [&str; 4] = [
    "event::on::",
    "event::send::",
    "event::broadcast::",
    "event::to_class::",
];

const DISPATCH: &str = "custom_event_dispatch:";

/// Old node type to new, for the events of `class` that have a new name.
fn renames(
    before: &[EventDefinition],
    after: &[EventDefinition],
    class: &str,
) -> HashMap<String, String> {
    let mut renames = HashMap::new();
    for old in before {
        let Some(new) = after.iter().find(|new| new.uid == old.uid) else {
            continue;
        };
        if new.name == old.name {
            continue;
        }
        let from = blueprint_compiler::qualified_event_name(class, &old.name);
        let to = blueprint_compiler::qualified_event_name(class, &new.name);
        for kind in BY_NAME {
            renames.insert(format!("{kind}{from}"), format!("{kind}{to}"));
        }
    }
    renames
}

/// Commands giving each node in `types` (id to new type) its new type. A node's
/// type cannot be set, so the node is put back under its id, with its wires.
fn put_back(graph: &GraphDescription, types: &HashMap<String, String>) -> Vec<GraphCommand> {
    let mut ids: Vec<&String> = types
        .keys()
        .filter(|id| graph.nodes.contains_key(*id))
        .collect();
    ids.sort();
    if ids.is_empty() {
        return Vec::new();
    }
    let changed: HashSet<&String> = ids.iter().copied().collect();
    let wires = graph
        .connections
        .iter()
        .filter(|w| changed.contains(&w.source_node) || changed.contains(&w.target_node));
    let mut commands: Vec<GraphCommand> = ids
        .iter()
        .map(|id| GraphCommand::RemoveNode { id: (*id).clone() })
        .collect();
    for id in &ids {
        let mut node = graph.nodes[*id].clone();
        node.node_type = types[*id].clone();
        commands.push(GraphCommand::AddNode(node));
    }
    commands.extend(wires.map(|wire| GraphCommand::Connect(wire.clone())));
    commands
}

fn retype_commands(
    graph: &GraphDescription,
    renames: &HashMap<String, String>,
) -> Vec<GraphCommand> {
    let types = graph
        .nodes
        .values()
        .filter_map(|node| Some((node.id.clone(), renames.get(&node.node_type)?.clone())))
        .collect();
    put_back(graph, &types)
}

/// For a step that renamed nodes: what takes it back (or makes it again, when
/// `forward`) on `graph` as it is now, keeping what was wired to the nodes
/// since. `None` for any other step.
pub(crate) fn retype_step(
    step: &GraphStep,
    graph: &GraphDescription,
    forward: bool,
) -> Option<Vec<GraphCommand>> {
    let mut old = HashMap::new();
    let mut new = HashMap::new();
    for change in &step.changes.changes {
        match change {
            GraphChange::NodeRemoved { node, .. } => {
                old.insert(node.id.clone(), node.node_type.clone());
            }
            GraphChange::NodeAdded(node) => {
                new.insert(node.id.clone(), node.node_type.clone());
            }
            _ => {}
        }
    }
    if old.is_empty() || !old.keys().all(|id| new.contains_key(id)) {
        return None;
    }
    let (from, to) = if forward { (old, new) } else { (new, old) };
    // A node that is no longer of the type the step left it with is left alone.
    let types = to
        .into_iter()
        .filter(|(id, _)| {
            graph
                .nodes
                .get(id)
                .is_some_and(|node| Some(&node.node_type) == from.get(id))
        })
        .collect();
    Some(put_back(graph, &types))
}

/// The pin that names the receiver on a node of this kind.
fn receiver(kind: &str) -> Option<&'static str> {
    match kind {
        "event::send::" => Some("target"),
        "event::to_class::" => Some("class"),
        _ => None,
    }
}

/// `pins` with the pins of the event's fields after those that are the node's
/// own; `None` when they are as the fields are.
fn with_fields(
    pins: &[PinInstance],
    own: Option<&str>,
    fields: &[CustomEventField],
    side: PinType,
) -> Option<Vec<PinInstance>> {
    let is_own = |pin: &PinInstance| {
        matches!(pin.pin.data_type, DataType::Exec) || Some(pin.id.as_str()) == own
    };
    let placed: Vec<&PinInstance> = pins.iter().filter(|pin| !is_own(pin)).collect();
    let fits = |pin: &PinInstance, field: &CustomEventField| {
        let DataType::Data(info) = &pin.pin.data_type else {
            return false;
        };
        pin.id == field.name
            && blueprint_compiler::event_field_type(&info.type_string)
                == blueprint_compiler::event_field_type(&field.type_name)
    };
    if placed.len() == fields.len() && placed.iter().zip(fields).all(|(p, f)| fits(p, f)) {
        return None;
    }
    let mut made: Vec<PinInstance> = pins.iter().filter(|pin| is_own(pin)).cloned().collect();
    made.extend(
        fields
            .iter()
            .filter(|f| Some(f.name.as_str()) != own)
            .map(|field| {
                placed
                    .iter()
                    .find(|pin| fits(pin, field))
                    .map(|pin| (*pin).clone())
                    .unwrap_or_else(|| {
                        pin_instance(
                            &field.name,
                            &field.name,
                            crate::canvas_profile::datatype_from_str(&field.type_name),
                            side.clone(),
                        )
                    })
            }),
    );
    Some(made)
}

/// Commands giving the nodes that name an event of `class` by name the pins of
/// its fields.
pub(crate) fn by_name_commands(
    defs: &[EventDefinition],
    graph: &GraphDescription,
    class: &str,
) -> Vec<GraphCommand> {
    let mut nodes: Vec<&NodeInstance> = graph.nodes.values().collect();
    nodes.sort_by(|a, b| a.id.cmp(&b.id));
    let mut commands = Vec::new();
    for node in nodes {
        let found = BY_NAME.iter().find_map(|kind| {
            let name = node.node_type.strip_prefix(kind)?;
            let event = defs
                .iter()
                .find(|e| blueprint_compiler::qualified_event_name(class, &e.name) == name)?;
            Some((*kind, event))
        });
        let Some((kind, event)) = found else {
            continue;
        };
        let (inputs, outputs) = if kind == "event::on::" {
            let outputs = with_fields(&node.outputs, None, &event.fields, PinType::Output);
            (None, outputs)
        } else {
            let own = receiver(kind);
            let inputs = with_fields(&node.inputs, own, &event.fields, PinType::Input);
            (inputs, None)
        };
        if inputs.is_none() && outputs.is_none() {
            continue;
        }
        commands.push(GraphCommand::SetPins {
            node: node.id.clone(),
            inputs: inputs.unwrap_or_else(|| node.inputs.clone()),
            outputs: outputs.unwrap_or_else(|| node.outputs.clone()),
        });
    }
    commands
}

/// Apply `commands` to a graph that no canvas owns, and say what was done, for
/// Undo. `None` when nothing was.
fn apply_step(doc: &mut TabDoc, tab: &str, commands: Vec<GraphCommand>) -> Option<GraphStep> {
    let mut made = Vec::new();
    let mut changes = ChangeSet::default();
    for command in commands {
        match command.apply(&mut doc.graph) {
            Ok(done) => {
                changes.changes.extend(done.changes);
                made.push(command);
            }
            Err(why) => tracing::warn!("a graph could not follow an event: {why}"),
        }
    }
    (!made.is_empty()).then(|| GraphStep {
        tab: tab.to_owned(),
        commands: made,
        changes,
    })
}

/// Make a graph that no canvas owns follow the events, which were `before`
/// and are `after`. Returns what was done to it.
pub(crate) fn follow_doc(
    doc: &mut TabDoc,
    tab: &str,
    before: &[EventDefinition],
    after: &[EventDefinition],
    class: &str,
) -> Vec<GraphStep> {
    let retype = retype_commands(&doc.graph, &renames(before, after, class));
    let renamed = apply_step(doc, tab, retype);
    let sync = BlueprintEditorPanel::event_sync_commands(after, &doc.graph, class);
    let synced = apply_step(doc, tab, sync);
    renamed.into_iter().chain(synced).collect()
}

/// Whether `node_type` names `event` of `class`, by its uid or by its name.
pub(crate) fn names_event(node_type: &str, class: &str, event: &EventDefinition) -> bool {
    if node_type.strip_prefix(DISPATCH) == Some(event.uid.as_str()) {
        return true;
    }
    let name = blueprint_compiler::qualified_event_name(class, &event.name);
    BY_NAME
        .iter()
        .any(|kind| node_type.strip_prefix(kind) == Some(name.as_str()))
}

/// Whether a node of this type sends a custom event of `class` that the class
/// no longer has. `events` maps the uid of each event to its name. A by-name
/// "On" node is not judged: it may be a trait method's, which the traits track.
pub(crate) fn sends_a_lost_event(
    node_type: &str,
    events: &HashMap<String, String>,
    class: &str,
) -> bool {
    if let Some(uid) = node_type.strip_prefix(DISPATCH) {
        return !events.contains_key(uid);
    }
    // `<Class>.<Event>`: an event of another class is not this class's to judge.
    let prefix = blueprint_compiler::qualified_event_name(class, "");
    BY_NAME
        .iter()
        .filter(|kind| **kind != "event::on::")
        .find_map(|kind| node_type.strip_prefix(kind)?.strip_prefix(&prefix))
        .is_some_and(|name| !events.values().any(|event| event == name))
}

/// The Problems entries for the nodes of `graph` that send a deleted event.
pub(crate) fn findings(
    graph: &GraphDescription,
    events: &HashMap<String, String>,
    class_dir: &Path,
    canvas: &str,
    send: &Arc<dyn Fn(NodeRequest) + Send + Sync>,
) -> Vec<Finding> {
    let class = crate::features::class_dirs::class_name_of(class_dir).unwrap_or_default();
    let mut nodes: Vec<&NodeInstance> = graph
        .nodes
        .values()
        .filter(|node| sends_a_lost_event(&node.node_type, events, &class))
        .collect();
    nodes.sort_by(|a, b| a.id.cmp(&b.id));
    nodes
        .into_iter()
        .map(|node| {
            let key = format!("{}|{canvas}|{}", class_dir.display(), node.id);
            let send = send.clone();
            let request = NodeRequest::Show {
                node: node.id.clone(),
            };
            let show = Callback::new(format!("{key}|show"), move || send(request.clone()));
            Finding::new(
                key,
                Category::Project,
                Severity::Error,
                rust_i18n::t!("Blueprint.Event.Gone").to_string(),
            )
            .detail(rust_i18n::t!("Blueprint.Event.GoneDetail").to_string())
            .subject(class.clone())
            .location(Location::File {
                path: class_dir.join(blueprint_compiler::GRAPH_FILE),
                line: 0,
                column: 0,
            })
            .action(
                rust_i18n::t!("Blueprint.Orphan.ShowNode").to_string(),
                Action::Run(show),
            )
        })
        .collect()
}

impl BlueprintEditorPanel {
    /// Bring the graphs with no open tab in line with the events, which were
    /// `before`. Called inside the edit of the class, with [`Part::Macros`],
    /// so that undo takes it back with the events. Returns what was done to
    /// each, for a canvas opened on it before that undo
    /// ([`Self::graph_followed`]).
    ///
    /// [`Part::Macros`]: crate::features::undo::class::Part::Macros
    pub(crate) fn follow_events_in_closed_graphs(
        &mut self,
        before: &[EventDefinition],
    ) -> Vec<GraphStep> {
        let defs = self.local_event_defs.clone();
        let class = self.trait_event_class_name();
        let open: HashSet<String> = self
            .subgraphs
            .iter()
            .filter(|s| self.has_tab(&s.id))
            .map(|s| s.id.clone())
            .collect();
        let mut steps = Vec::new();
        for subgraph in self.subgraphs.iter_mut().filter(|s| !open.contains(&s.id)) {
            let mut doc = Self::tab_doc_from_authored(&subgraph.graph);
            let done = follow_doc(&mut doc, &subgraph.id, before, &defs, &class);
            // A graph with nothing to follow is left exactly as it was.
            if !done.is_empty() {
                subgraph.graph = crate::io::canvas_doc::to_authored(&doc.graph, &doc.sidecar);
                steps.extend(done);
            }
        }
        steps
    }

    /// Apply to the tab `tab_id`, which has no canvas yet, what `commands`
    /// gives for its graph, as part of the undo step `edit`.
    pub(crate) fn follow_in_pending_tab(
        &mut self,
        tab_id: &str,
        edit: Option<u64>,
        commands: impl FnOnce(&GraphDescription) -> Vec<GraphCommand>,
    ) {
        let Some(doc) = self
            .open_tabs
            .iter_mut()
            .find(|tab| tab.id == tab_id)
            .and_then(|tab| tab.pending.as_mut())
        else {
            return;
        };
        let commands = commands(&doc.graph);
        let done = apply_step(doc, tab_id, commands);
        if let (Some(edit), Some(done)) = (edit, done) {
            self.graph_followed(edit, done);
        }
    }

    /// Every tab whose canvas has not been made yet.
    pub(crate) fn pending_tabs(&self) -> Vec<String> {
        self.open_tabs
            .iter()
            .filter(|tab| tab.pending.is_some())
            .map(|tab| tab.id.clone())
            .collect()
    }

    /// Give the nodes of the open graphs that name a renamed event its new
    /// name, as part of the undo step `edit`.
    pub(crate) fn follow_event_renames(
        &mut self,
        before: &[EventDefinition],
        edit: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        let renames = renames(
            before,
            &self.local_event_defs,
            &self.trait_event_class_name(),
        );
        if renames.is_empty() {
            return;
        }
        for id in self.pending_tabs() {
            self.follow_in_pending_tab(&id, edit, |graph| retype_commands(graph, &renames));
        }
        for (_, canvas) in self.graph_panels.clone() {
            let renames = renames.clone();
            cx.defer(move |cx| {
                canvas.update(cx, |canvas, cx| {
                    let commands = retype_commands(canvas.graph(cx), &renames);
                    canvas.apply_system(edit, "Rename event nodes", commands, cx);
                });
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use graphy::{Connection, Position};

    fn event(uid: &str, name: &str) -> EventDefinition {
        EventDefinition {
            uid: uid.into(),
            name: name.into(),
            ..Default::default()
        }
    }

    #[test]
    fn a_renamed_event_keeps_the_nodes_that_name_it_and_their_wires() {
        let mut graph = GraphDescription::new("t");
        let mut from = NodeInstance::new("a", "start", Position::new(0.0, 0.0));
        from.add_output_pin("then", DataType::Exec);
        let mut send = NodeInstance::new("b", "event::send::Door.Open", Position::new(1.0, 2.0));
        send.add_input_pin("exec", DataType::Exec);
        graph.add_node(from);
        graph.add_node(send);
        let mut wire = Connection::data("a", "then", "b", "exec");
        wire.connection_type = graphy::ConnectionType::Execution;
        graph.add_connection(wire);

        let renames = renames(&[event("1", "Open")], &[event("1", "Shut")], "Door");
        for command in retype_commands(&graph, &renames) {
            command.apply(&mut graph).expect("the command applies");
        }
        assert_eq!(graph.nodes["b"].node_type, "event::send::Door.Shut");
        assert_eq!(graph.connections.len(), 1);
    }

    #[test]
    fn a_deleted_event_takes_its_on_node_and_leaves_what_sends_it() {
        let mut graph = GraphDescription::new("t");
        for (id, kind) in [
            ("on", "custom_event:1"),
            ("call", "custom_event_dispatch:1"),
        ] {
            graph.add_node(NodeInstance::new(id, kind, Position::new(0.0, 0.0)));
        }
        let mut doc = TabDoc::new(graph, Default::default());

        let before = [event("1", "Open")];
        assert!(!follow_doc(&mut doc, "main", &before, &[], "Door").is_empty());
        assert!(!doc.graph.nodes.contains_key("on"));
        assert!(doc.graph.nodes.contains_key("call"));
        let none = HashMap::new();
        let lost = |node_type| sends_a_lost_event(node_type, &none, "Door");
        assert!(lost("custom_event_dispatch:1"));
        assert!(lost("event::send::Door.Open"));
        assert!(!lost("event::send::Gate.Open"));
        assert!(!lost("event::on::Door.use_it"));
    }

    #[test]
    fn a_graph_without_the_on_node_gets_none() {
        let mut doc = TabDoc::new(GraphDescription::new("t"), Default::default());
        let events = [event("1", "Open")];
        assert!(follow_doc(&mut doc, "main", &events, &events, "Door").is_empty());
        assert!(doc.graph.nodes.is_empty());
    }

    #[test]
    fn an_event_is_named_by_uid_or_by_name() {
        let open = event("1", "Open");
        assert!(names_event("custom_event_dispatch:1", "Door", &open));
        assert!(names_event("event::to_class::Door.Open", "Door", &open));
        assert!(!names_event("event::send::Gate.Open", "Door", &open));
        assert!(!names_event("custom_event:1", "Door", &open));
    }

    #[test]
    fn a_node_that_names_an_event_takes_its_fields() {
        let mut graph = GraphDescription::new("t");
        let mut send = NodeInstance::new("s", "event::send::Door.Hit", Position::new(0.0, 0.0));
        send.add_input_pin("exec", DataType::Exec);
        send.add_input_pin("target", DataType::typed("Entity"));
        send.add_input_pin("damage", DataType::typed("f32"));
        let mut from = NodeInstance::new("v", "value", Position::new(0.0, 0.0));
        from.add_output_pin("out", DataType::typed("f32"));
        graph.add_node(send);
        graph.add_node(from);
        graph.add_connection(Connection::data("v", "out", "s", "damage"));

        let mut hit = event("1", "Hit");
        hit.fields = vec![CustomEventField {
            name: "damage".into(),
            type_name: "f32".into(),
        }];
        assert!(by_name_commands(&[hit.clone()], &graph, "Door").is_empty());

        hit.fields[0].name = "amount".into();
        for command in by_name_commands(&[hit], &graph, "Door") {
            command.apply(&mut graph).expect("the command applies");
        }
        let pins: Vec<&str> = graph.nodes["s"]
            .inputs
            .iter()
            .map(|p| p.id.as_str())
            .collect();
        assert_eq!(pins, ["exec", "target", "amount"]);
        assert!(graph.connections.is_empty());
    }

    #[test]
    fn taking_back_a_rename_keeps_what_was_wired_since() {
        let mut graph = GraphDescription::new("t");
        let mut send = NodeInstance::new("s", "event::send::Door.Open", Position::new(0.0, 0.0));
        send.add_input_pin("target", DataType::typed("Entity"));
        graph.add_node(send);
        let mut doc = TabDoc::new(graph, Default::default());
        let renames = renames(&[event("1", "Open")], &[event("1", "Shut")], "Door");
        let commands = retype_commands(&doc.graph, &renames);
        let step = apply_step(&mut doc, "main", commands).expect("renamed");

        let mut from = NodeInstance::new("v", "value", Position::new(0.0, 0.0));
        from.add_output_pin("out", DataType::typed("Entity"));
        doc.graph.add_node(from);
        doc.graph
            .add_connection(Connection::data("v", "out", "s", "target"));

        let back = retype_step(&step, &doc.graph, false).expect("a rename");
        for command in back {
            command.apply(&mut doc.graph).expect("the command applies");
        }
        assert_eq!(doc.graph.nodes["s"].node_type, "event::send::Door.Open");
        assert_eq!(doc.graph.connections.len(), 1);
    }
}
