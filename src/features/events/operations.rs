//! Event operations — CRUD and sync for custom events.
//!
//! Mirrors the macro operations pattern: event definitions live on the panel
//! (`local_event_defs`) and graph nodes (On / Dispatch) are synced from them.

use crate::core::graph::{CustomEventField, EventDefinition};
use crate::core::types::NodeType;
use crate::editor::panel::BlueprintEditorPanel;
use crate::features::events::follow;
use crate::features::macros::operations::pin_instance;
use crate::features::undo::class::Part;
use crate::features::variables::ClassVariable;
use gpui::*;
use graphy::{
    DataType, GraphCommand, GraphDescription, NodeInstance, PinInstance, PinType, Position,
};
use uuid::Uuid;

/// Where a new On node goes: the first place down from the usual one that no
/// node is near, so that two new events do not hide each other.
fn free_spot(graph: &GraphDescription) -> Position {
    let mut y = 200.0;
    while graph
        .nodes
        .values()
        .any(|n| (n.position.x - 200.0).abs() < 250.0 && (n.position.y - y).abs() < 150.0)
    {
        y += 200.0;
    }
    Position::new(200.0, y)
}

impl BlueprintEditorPanel {
    // ─── CRUD ──────────────────────────────────────────────────────────────────

    // Each edit returns its undo step, for the sync of the graphs that follows.

    /// A new event, selected. Returns its uid.
    pub fn create_event_def(
        &mut self,
        name: String,
        return_type: String,
        cx: &mut Context<Self>,
    ) -> (String, Option<u64>) {
        let def = Self::new_event_def(name, return_type);
        let uid = def.uid.clone();
        let edit = self.edit_class(
            "Blueprint.Undo.AddEvent",
            None,
            &[Part::Events],
            cx,
            |panel| panel.local_event_defs.push(def),
        );
        self.selected_event = Some(self.local_event_defs.len() - 1);
        (uid, edit)
    }

    /// An event as it is made: no fields, run where it is sent.
    pub(crate) fn new_event_def(name: String, return_type: String) -> EventDefinition {
        EventDefinition {
            uid: Uuid::new_v4().to_string(),
            name,
            fields: Vec::new(),
            return_type,
            ..Default::default()
        }
    }

    /// Take the event out of `defs`, and off the variables that ran it.
    pub(crate) fn drop_event(
        defs: &mut Vec<EventDefinition>,
        variables: &mut [ClassVariable],
        uid: &str,
    ) {
        defs.retain(|d| d.uid != uid);
        for variable in variables {
            if variable.on_change.as_deref() == Some(uid) {
                variable.on_change = None;
            }
        }
    }

    pub fn delete_event_def(&mut self, uid: &str, cx: &mut Context<Self>) -> Option<u64> {
        let selected = self.selected_items();
        let mut closed = Vec::new();
        let edit = self.edit_class(
            "Blueprint.Undo.RemoveEvent",
            None,
            &[Part::Events, Part::Variables, Part::Macros],
            cx,
            |panel| {
                let before = panel.local_event_defs.clone();
                Self::drop_event(&mut panel.local_event_defs, &mut panel.class_variables, uid);
                closed = panel.follow_events_in_closed_graphs(&before);
            },
        );
        if let Some(step) = edit {
            for done in closed {
                self.graph_followed(step, done);
            }
        }
        self.select_items(selected);
        edit
    }

    pub fn rename_event_def(
        &mut self,
        uid: &str,
        new_name: String,
        cx: &mut Context<Self>,
    ) -> Option<u64> {
        self.edit_event_def(uid, |def| def.name = new_name, cx)
    }

    /// Change the event with this uid, wherever it is in the list.
    pub fn edit_event_def(
        &mut self,
        uid: &str,
        edit: impl FnOnce(&mut EventDefinition),
        cx: &mut Context<Self>,
    ) -> Option<u64> {
        cx.notify();
        let before = self.local_event_defs.clone();
        let mut closed = Vec::new();
        let step = self.edit_class(
            "Blueprint.Undo.EditEvent",
            None,
            &[Part::Events, Part::Macros],
            cx,
            |panel| {
                let before = panel.local_event_defs.clone();
                if let Some(def) = panel.local_event_defs.iter_mut().find(|d| d.uid == uid) {
                    edit(def);
                    closed = panel.follow_events_in_closed_graphs(&before);
                }
            },
        );
        if let Some(step) = step {
            for done in closed {
                self.graph_followed(step, done);
            }
        }
        self.follow_event_renames(&before, step, cx);
        step
    }

    pub fn add_event_field(
        &mut self,
        uid: &str,
        name: String,
        type_name: String,
        cx: &mut Context<Self>,
    ) -> Option<u64> {
        let field = CustomEventField { name, type_name };
        self.edit_event_def(uid, |def| def.fields.push(field), cx)
    }

    pub fn remove_event_field(
        &mut self,
        uid: &str,
        field_name: &str,
        cx: &mut Context<Self>,
    ) -> Option<u64> {
        let edit = |def: &mut EventDefinition| def.fields.retain(|f| f.name != field_name);
        self.edit_event_def(uid, edit, cx)
    }

    // ─── Helpers ───────────────────────────────────────────────────────────────

    /// Look up an event definition by uid (local events only; library events
    /// not supported yet).
    pub fn find_event_def(&self, uid: &str) -> Option<&EventDefinition> {
        self.local_event_defs.iter().find(|d| d.uid == uid)
    }

    /// The output pins of an event's On node.
    pub fn event_output_pins(def: &EventDefinition) -> Vec<PinInstance> {
        let mut pins = vec![pin_instance(
            "Body",
            "Body",
            DataType::Exec,
            PinType::Output,
        )];
        for field in &def.fields {
            pins.push(pin_instance(
                &field.name,
                &field.name,
                crate::canvas_profile::datatype_from_str(&field.type_name),
                PinType::Output,
            ));
        }
        pins
    }

    /// The input pins of an event's Dispatch node.
    pub fn event_dispatch_input_pins(def: &EventDefinition) -> Vec<PinInstance> {
        let mut pins = vec![pin_instance("exec", "", DataType::Exec, PinType::Input)];
        for field in &def.fields {
            pins.push(pin_instance(
                &field.name,
                &field.name,
                crate::canvas_profile::datatype_from_str(&field.type_name),
                PinType::Input,
            ));
        }
        pins
    }

    // ─── Sync (command builders over a graph) ──────────────────────────────────

    fn same_pins(a: &[PinInstance], b: &[PinInstance]) -> bool {
        a.len() == b.len()
            && a.iter().zip(b).all(|(x, y)| {
                x.id == y.id && x.pin.name == y.pin.name && x.pin.data_type == y.pin.data_type
            })
    }

    /// Commands ensuring the On node for `def` exists in `graph` with the
    /// correct pins.
    pub fn event_on_node_commands(
        def: &EventDefinition,
        graph: &GraphDescription,
    ) -> Vec<GraphCommand> {
        let on_type = format!("custom_event:{}", def.uid);
        let on_inputs = vec![pin_instance(
            "__return__",
            "",
            crate::canvas_profile::datatype_from_str("?"),
            PinType::Input,
        )];
        let outputs = Self::event_output_pins(def);
        let existing = graph
            .nodes
            .values()
            .filter(|n| n.node_type == on_type)
            .min_by(|a, b| a.id.cmp(&b.id));
        match existing {
            Some(node) => {
                let mut commands = Vec::new();
                if !Self::same_pins(&node.inputs, &on_inputs)
                    || !Self::same_pins(&node.outputs, &outputs)
                {
                    commands.push(GraphCommand::SetPins {
                        node: node.id.clone(),
                        inputs: on_inputs,
                        outputs,
                    });
                }
                if node.properties.get("event_uid").and_then(|v| v.as_str())
                    != Some(def.uid.as_str())
                {
                    commands.push(GraphCommand::SetProperty {
                        node: node.id.clone(),
                        key: "event_uid".to_string(),
                        value: Some(graphy::JsonValue::String(def.uid.clone())),
                    });
                }
                commands
            }
            None => {
                let mut node =
                    NodeInstance::new(Uuid::new_v4().to_string(), on_type, free_spot(graph));
                node.inputs = on_inputs;
                node.outputs = outputs;
                node.set_property("event_uid", def.uid.clone());
                vec![GraphCommand::AddNode(node)]
            }
        }
    }

    /// Commands bringing every Dispatch node of `def` in line with its pins.
    pub fn event_dispatch_commands(
        def: &EventDefinition,
        graph: &GraphDescription,
    ) -> Vec<GraphCommand> {
        let dispatch_type = format!("custom_event_dispatch:{}", def.uid);
        let inputs = Self::event_dispatch_input_pins(def);
        let mut ids: Vec<&String> = graph
            .nodes
            .values()
            .filter(|n| n.node_type == dispatch_type && !Self::same_pins(&n.inputs, &inputs))
            .map(|n| &n.id)
            .collect();
        ids.sort();
        ids.into_iter()
            .map(|id| GraphCommand::SetPins {
                node: id.clone(),
                inputs: inputs.clone(),
                outputs: graph.nodes[id].outputs.clone(),
            })
            .collect()
    }

    /// Commands removing On nodes of events that no longer exist.
    fn event_cleanup_commands(
        graph: &GraphDescription,
        active_uids: &[String],
    ) -> Vec<GraphCommand> {
        let mut ids: Vec<&String> = graph
            .nodes
            .values()
            .filter(|n| {
                NodeType::of(&n.node_type) == NodeType::CustomEvent
                    && n.node_type
                        .strip_prefix("custom_event:")
                        .is_some_and(|uid| !active_uids.iter().any(|a| a == uid))
            })
            .map(|n| &n.id)
            .collect();
        ids.sort();
        ids.into_iter()
            .map(|id| GraphCommand::RemoveNode { id: id.clone() })
            .collect()
    }

    /// All commands that make `graph` agree with the event definitions. An On
    /// node that is there follows its event; none is added (a new event gets its
    /// own from [`Self::sync_event_to_tab`]).
    pub(crate) fn event_sync_commands(
        defs: &[EventDefinition],
        graph: &GraphDescription,
        class: &str,
    ) -> Vec<GraphCommand> {
        let active: Vec<String> = defs.iter().map(|d| d.uid.clone()).collect();
        let mut working = graph.clone();
        let mut all = Vec::new();
        for def in defs {
            let on_type = format!("custom_event:{}", def.uid);
            let on = if working.nodes.values().any(|n| n.node_type == on_type) {
                Self::event_on_node_commands(def, &working)
            } else {
                Vec::new()
            };
            for commands in [on, Self::event_dispatch_commands(def, &working)] {
                for command in commands {
                    if command.apply(&mut working).is_ok() {
                        all.push(command);
                    }
                }
            }
        }
        for command in follow::by_name_commands(defs, &working, class) {
            if command.apply(&mut working).is_ok() {
                all.push(command);
            }
        }
        all.extend(Self::event_cleanup_commands(&working, &active));
        all
    }

    /// Ensure the On node for `uid` exists in the active graph (new events).
    pub fn sync_event_to_active_graph(
        &mut self,
        uid: &str,
        edit: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        if let Some(tab_id) = self
            .open_tabs
            .get(self.active_tab_index)
            .map(|t| t.id.clone())
        {
            self.sync_event_to_tab(uid, &tab_id, edit, cx);
        }
    }

    /// Ensure the On node for `uid` exists in the graph of tab `tab_id`, as part
    /// of the undo step `edit`.
    pub fn sync_event_to_tab(
        &mut self,
        uid: &str,
        tab_id: &str,
        edit: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        let Some(def) = self.find_event_def(uid).cloned() else {
            return;
        };
        self.sync_profile_data();
        let canvas = self
            .graph_panels
            .iter()
            .find(|(id, _)| id == tab_id)
            .map(|(_, canvas)| canvas.clone());
        if let Some(canvas) = canvas {
            cx.defer(move |cx| {
                canvas.update(cx, |canvas, cx| {
                    let commands =
                        BlueprintEditorPanel::event_on_node_commands(&def, canvas.graph(cx));
                    canvas.apply_system(edit, "Sync event", commands, cx);
                });
            });
        } else {
            self.follow_in_pending_tab(tab_id, edit, |graph| {
                Self::event_on_node_commands(&def, graph)
            });
        }
        cx.notify();
    }

    /// Full sync: ensure all event On/Dispatch nodes match their definitions
    /// across all open tabs and live canvases, as part of the undo step `edit`.
    pub fn sync_all_events(&mut self, edit: Option<u64>, cx: &mut Context<Self>) {
        let defs: Vec<EventDefinition> = self.local_event_defs.clone();
        self.sync_profile_data();

        let class = self.trait_event_class_name();
        for id in self.pending_tabs() {
            self.follow_in_pending_tab(&id, edit, |graph| {
                Self::event_sync_commands(&defs, graph, &class)
            });
        }

        for (_, canvas) in self.graph_panels.clone() {
            let (defs, class) = (defs.clone(), class.clone());
            cx.defer(move |cx| {
                canvas.update(cx, |canvas, cx| {
                    let commands =
                        BlueprintEditorPanel::event_sync_commands(&defs, canvas.graph(cx), &class);
                    canvas.apply_system(edit, "Sync events", commands, cx);
                    canvas.refresh_presentation(cx);
                });
            });
        }
        cx.notify();
    }
}
