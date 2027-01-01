//! What the graphs do when the class's custom events change, beyond the open
//! graphs' On and Dispatch pins (`operations.rs`).
//!
//! - A graph of the class with no open tab follows too, as part of the same
//!   edit of the class.
//! - The nodes that name an event by its name (`event::send::<Class>.<Event>`
//!   and the like) follow a new name.
//! - The Dispatch nodes of a deleted event stay, marked and listed in the
//!   Problems panel, like any node whose source is gone.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use gpui::{App, Context};
use graphy::{GraphCommand, GraphDescription, NodeInstance};
use pulsar_findings::{Action, Callback, Category, Finding, Location, Severity};

use super::retarget::NodeRequest;
use crate::core::graph::EventDefinition;
use crate::editor::panel::BlueprintEditorPanel;
use crate::editor::tabs::TabDoc;
use crate::features::macros::operations::apply_to_doc;

/// The node types that name an event by `<Class>.<Event>`.
const BY_NAME: [&str; 4] = [
    "event::on::",
    "event::send::",
    "event::broadcast::",
    "event::to_class::",
];

const DISPATCH: &str = "custom_event_dispatch:";

/// A graph of the class, as the editor holds it now.
pub(crate) struct ClassGraph {
    /// The tab's id, which a macro's graph has whether or not it is open.
    pub id: String,
    pub name: String,
    pub graph: GraphDescription,
}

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

/// Commands giving each node of a renamed type its new type. A node's type
/// cannot be set, so the node is put back under its id, with its wires.
fn retype_commands(
    graph: &GraphDescription,
    renames: &HashMap<String, String>,
) -> Vec<GraphCommand> {
    let mut ids: Vec<&String> = graph
        .nodes
        .values()
        .filter(|node| renames.contains_key(&node.node_type))
        .map(|node| &node.id)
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
        node.node_type = renames[&node.node_type].clone();
        commands.push(GraphCommand::AddNode(node));
    }
    commands.extend(wires.map(|wire| GraphCommand::Connect(wire.clone())));
    commands
}

/// Make a graph that no canvas owns follow the events, which were `before`
/// and are `after`. Returns whether anything in it changed.
pub(crate) fn follow_doc(
    doc: &mut TabDoc,
    before: &[EventDefinition],
    after: &[EventDefinition],
    class: &str,
) -> bool {
    let retype = retype_commands(&doc.graph, &renames(before, after, class));
    apply_to_doc(doc, &retype);
    let sync = BlueprintEditorPanel::event_sync_commands(after, &doc.graph);
    apply_to_doc(doc, &sync);
    !retype.is_empty() || !sync.is_empty()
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

/// Whether `node` sends a custom event that the class no longer has. `events`
/// maps the uid of each event to its name.
pub(crate) fn dispatches_a_lost_event(
    node: &NodeInstance,
    events: &HashMap<String, String>,
) -> bool {
    node.node_type
        .strip_prefix(DISPATCH)
        .is_some_and(|uid| !events.contains_key(uid))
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
        .filter(|node| dispatches_a_lost_event(node, events))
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
    /// Whether the macro or collapsed graph `id` is drawn in an open tab.
    fn graph_is_open(&self, id: &str) -> bool {
        self.open_tabs
            .iter()
            .any(|tab| tab.id == id && !tab.is_library_macro)
    }

    /// Every graph of the class: the open tabs, then the macros and collapsed
    /// graphs with none.
    pub(crate) fn class_graphs(&self, cx: &App) -> Vec<ClassGraph> {
        let mut graphs: Vec<ClassGraph> = self
            .open_tabs
            .iter()
            .filter(|tab| !tab.is_library_macro)
            .filter_map(|tab| {
                let graph = match self.graph_panels.iter().find(|(id, _)| *id == tab.id) {
                    Some((_, canvas)) => canvas.read(cx).graph(cx).clone(),
                    None => tab.pending.as_ref()?.graph.clone(),
                };
                Some(ClassGraph {
                    id: tab.id.clone(),
                    name: tab.name.clone(),
                    graph,
                })
            })
            .collect();
        for subgraph in &self.subgraphs {
            if !self.graph_is_open(&subgraph.id) {
                graphs.push(ClassGraph {
                    id: subgraph.id.clone(),
                    name: subgraph.name.clone(),
                    graph: Self::tab_doc_from_authored(&subgraph.graph).graph,
                });
            }
        }
        graphs
    }

    /// Bring the graphs with no open tab in line with the events, which were
    /// `before`. Called inside the edit of the class, with [`Part::Macros`],
    /// so that undo takes it back with the events.
    ///
    /// [`Part::Macros`]: crate::features::undo::class::Part::Macros
    pub(crate) fn follow_events_in_closed_graphs(&mut self, before: &[EventDefinition]) {
        let defs = self.local_event_defs.clone();
        let class = self.trait_event_class_name();
        let open: HashSet<String> = self
            .subgraphs
            .iter()
            .filter(|s| self.graph_is_open(&s.id))
            .map(|s| s.id.clone())
            .collect();
        for subgraph in self.subgraphs.iter_mut().filter(|s| !open.contains(&s.id)) {
            let mut doc = Self::tab_doc_from_authored(&subgraph.graph);
            // A graph with nothing to follow is left exactly as it was.
            if follow_doc(&mut doc, before, &defs, &class) {
                subgraph.graph = crate::io::canvas_doc::to_authored(&doc.graph, &doc.sidecar);
            }
        }
    }

    /// Give the nodes of the open graphs that name a renamed event its new
    /// name, as part of the undo step `edit`.
    pub(crate) fn follow_event_renames(
        &mut self,
        before: &[EventDefinition],
        edit: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        let renames = renames(before, &self.local_event_defs, &self.trait_event_class_name());
        if renames.is_empty() {
            return;
        }
        for tab in self.open_tabs.iter_mut() {
            if let Some(doc) = tab.pending.as_mut() {
                let commands = retype_commands(&doc.graph, &renames);
                apply_to_doc(doc, &commands);
            }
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
    use graphy::{Connection, DataType, Position};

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

        assert!(follow_doc(&mut doc, &[event("1", "Open")], &[], "Door"));
        assert!(!doc.graph.nodes.contains_key("on"));
        assert!(doc.graph.nodes.contains_key("call"));
        assert!(dispatches_a_lost_event(&doc.graph.nodes["call"], &HashMap::new()));
    }

    #[test]
    fn a_graph_without_the_on_node_gets_none() {
        let mut doc = TabDoc::new(GraphDescription::new("t"), Default::default());
        let events = [event("1", "Open")];
        assert!(!follow_doc(&mut doc, &events, &events, "Door"));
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
}
