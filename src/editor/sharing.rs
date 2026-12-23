//! Live multi-user editing of a Blueprint class: the event graph, macros and
//! collapsed graphs, variables, events, metadata and prefab components
//! replicate field by field. Open tabs, views and selections stay on this
//! machine.

use std::path::PathBuf;

use gpui::*;
use graphy::GraphDescription;
use graphy_blueprint::{BlueprintMetadata, SubGraph};
use graphy_gpui::RemotePresence;
use serde_json::{json, Map, Value};
use ui::collab::{Peer, SharedModel};

use super::graph_canvas_panel::GraphCanvasPanel;
use super::panel::{BlueprintEditorPanel, RenameTarget};
use crate::core::graph::{CustomEventField, EventDefinition};
use crate::features::variables::ClassVariable;
use crate::io::canvas_doc;

/// The fields that replicate.
pub(crate) const SHARED_FIELDS: &[&str] = &[
    "metadata/**",
    "variables/**",
    "events/**",
    "macros/**",
    "graphs/**",
    "prefab/**",
];

/// The event graph's id.
const MAIN: &str = "main";

impl SharedModel for BlueprintEditorPanel {
    fn shared_activity(
        &mut self,
        peers: Vec<(Peer, String)>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let peers: Vec<(Peer, Value)> = peers
            .into_iter()
            .filter_map(|(peer, what)| Some((peer, serde_json::from_str(&what).ok()?)))
            .collect();
        for (id, graph) in &self.graph_panels {
            let here = peers
                .iter()
                .filter(|(_, what)| what["g"].as_str() == Some(id.as_str()))
                .filter_map(|(peer, what)| {
                    Some(RemotePresence {
                        name: peer.name.to_string(),
                        color: peer.color,
                        state: serde_json::from_value(what["p"].clone()).ok()?,
                    })
                })
                .collect();
            graph.update(cx, |graph, cx| graph.set_peers(here, cx));
        }
    }

    fn shared_file(&self, _cx: &App) -> Option<PathBuf> {
        if self.file_loading || self.load_error.is_some() {
            return None;
        }
        self.get_graph_file_path()
    }

    fn shared_snapshot(&self, cx: &App) -> Option<Value> {
        self.shared_file(cx)?;
        let mut graphs = Map::new();
        let main = self.open_tabs.iter().find(|tab| tab.is_main)?;
        let main = match self.canvas_of(&main.id) {
            Some(canvas) => graph_to_model(canvas.read(cx).graph(cx))?,
            None => graph_to_model(&main.pending.as_ref()?.graph)?,
        };
        graphs.insert(MAIN.into(), main);
        let mut macros = Vec::new();
        for subgraph in &self.subgraphs {
            graphs.insert(
                subgraph.id.clone(),
                graph_to_model(&self.subgraph_doc(subgraph, cx))?,
            );
            let mut entry = serde_json::to_value(subgraph).ok()?;
            entry.as_object_mut()?.remove("graph");
            macros.push(entry);
        }
        let events: Vec<Value> = self
            .local_event_defs
            .iter()
            .map(|def| {
                let fields: Vec<Value> = def
                    .fields
                    .iter()
                    .map(|f| json!({ "name": f.name, "type_name": f.type_name }))
                    .collect();
                json!({
                    "id": def.uid,
                    "name": def.name,
                    "fields": fields,
                    "return_type": def.return_type,
                    "runs_on": def.runs_on,
                    "unreliable": def.unreliable,
                })
            })
            .collect();
        let mut components = Vec::new();
        for component in &self.prefab_asset.components {
            let mut entry = serde_json::to_value(component).ok()?;
            let object = entry.as_object_mut()?;
            object.remove("slot_id");
            object.insert("id".into(), Value::String(component.slot_id.clone()));
            components.push(entry);
        }
        Some(json!({
            "metadata": serde_json::to_value(&self.blueprint_metadata).ok()?,
            "variables": serde_json::to_value(&self.class_variables).ok()?,
            "events": events,
            "macros": macros,
            "graphs": graphs,
            "prefab": { "name": self.prefab_asset.name, "components": components },
        }))
    }

    fn shared_apply(&mut self, model: Value, window: &mut Window, cx: &mut Context<Self>) {
        // Selections are by index here; keep them on the same items.
        let variable = self
            .selected_variable
            .and_then(|i| self.class_variables.get(i))
            .map(|v| v.id.clone());
        let event = self
            .selected_event
            .and_then(|i| self.local_event_defs.get(i))
            .map(|d| d.uid.clone());
        let subgraph = self
            .selected_macro
            .and_then(|i| self.subgraphs.get(i))
            .map(|s| s.id.clone());
        let component = self
            .selected_prefab_component
            .and_then(|i| self.prefab_asset.components.get(i))
            .map(|c| c.slot_id.clone());
        let old_events = self.local_event_defs.clone();
        let old_subgraphs = self.subgraphs.clone();

        if let Some(metadata) = model
            .get("metadata")
            .and_then(|m| serde_json::from_value::<BlueprintMetadata>(m.clone()).ok())
        {
            self.blueprint_metadata = metadata;
        }
        if let Some(variables) = model.get("variables").and_then(Value::as_array) {
            self.class_variables = variables
                .iter()
                .filter_map(|v| serde_json::from_value::<ClassVariable>(v.clone()).ok())
                .collect();
        }
        if let Some(events) = model.get("events").and_then(Value::as_array) {
            self.local_event_defs = events.iter().filter_map(event_from_model).collect();
        }
        let graphs = model.get("graphs").and_then(Value::as_object);
        if let Some(macros) = model.get("macros").and_then(Value::as_array) {
            self.take_subgraphs(macros, graphs, window, cx);
        }
        if let Some(graph) = graphs.and_then(|g| g.get(MAIN)) {
            self.take_graph(MAIN, graph, window, cx);
        }
        if let Some(prefab) = model.get("prefab") {
            self.take_prefab(prefab);
        }

        self.selected_variable =
            variable.and_then(|id| self.class_variables.iter().position(|v| v.id == id));
        self.selected_event =
            event.and_then(|uid| self.local_event_defs.iter().position(|d| d.uid == uid));
        self.selected_macro =
            subgraph.and_then(|id| self.subgraphs.iter().position(|s| s.id == id));
        self.selected_prefab_component = component.and_then(|id| {
            self.prefab_asset
                .components
                .iter()
                .position(|c| c.slot_id == id)
        });

        self.refresh_definition_inputs(&old_events, &old_subgraphs, window, cx);
        self.is_dirty = true;
        if let Some(tab) = self.open_tabs.iter_mut().find(|tab| tab.is_main) {
            tab.is_dirty = true;
        }
        self.refresh_canvases(cx);
        self.refresh_graph_workspace_tabs(window, cx);
        cx.notify();
    }
}

impl BlueprintEditorPanel {
    fn canvas_of(&self, tab_id: &str) -> Option<&Entity<GraphCanvasPanel>> {
        self.graph_panels
            .iter()
            .find(|(id, _)| id == tab_id)
            .map(|(_, canvas)| canvas)
    }

    /// The graph of a macro as the editor holds it: its tab's while it has one.
    fn subgraph_doc(&self, subgraph: &SubGraph, cx: &App) -> GraphDescription {
        let tab = self
            .open_tabs
            .iter()
            .find(|tab| tab.id == subgraph.id && !tab.is_library_macro);
        if let Some(tab) = tab {
            if let Some(canvas) = self.canvas_of(&tab.id) {
                return canvas.read(cx).graph(cx).clone();
            }
            if let Some(doc) = &tab.pending {
                return doc.graph.clone();
            }
        }
        let mut doc = Self::tab_doc_from_authored(&subgraph.graph);
        for boundary in ["macro_entry", "macro_exit"] {
            crate::features::macros::operations::normalize_subgraph_boundary(
                &mut doc.graph,
                boundary,
            );
        }
        doc.graph
    }

    /// Puts others' version of a graph into the tab showing it, if any.
    fn take_graph(
        &mut self,
        tab_id: &str,
        model: &Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(canvas) = self.canvas_of(tab_id).cloned() {
            canvas.update(cx, |canvas, cx| canvas.take_peer_graph(model, window, cx));
        } else if let Some(doc) = self
            .open_tabs
            .iter_mut()
            .find(|tab| tab.id == tab_id && !tab.is_library_macro)
            .and_then(|tab| tab.pending.as_mut())
        {
            if graph_to_model(&doc.graph).as_ref() != Some(model) {
                doc.graph = graph_from_model(model, &doc.graph);
            }
        }
    }

    fn take_subgraphs(
        &mut self,
        macros: &[Value],
        graphs: Option<&Map<String, Value>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut taken = Vec::new();
        for entry in macros {
            let Some(id) = entry.get("id").and_then(Value::as_str) else {
                continue;
            };
            let existing = self.subgraphs.iter().find(|s| s.id == id).cloned();
            let graph_model = graphs.and_then(|g| g.get(id));
            let current = existing
                .as_ref()
                .map(|s| self.subgraph_doc(s, cx))
                .unwrap_or_else(|| GraphDescription::new(id));
            let graph = match (&existing, graph_model) {
                (Some(existing), model)
                    if model.is_none() || graph_to_model(&current).as_ref() == model =>
                {
                    existing.graph.clone()
                }
                (existing, model) => {
                    let sidecar = existing
                        .as_ref()
                        .map(|s| canvas_doc::from_authored(&s.graph).1)
                        .unwrap_or_default();
                    let doc = match model {
                        Some(model) => graph_from_model(model, &current),
                        None => current.clone(),
                    };
                    canvas_doc::to_authored(&doc, &sidecar)
                }
            };
            let mut value = entry.clone();
            let parsed = serde_json::to_value(&graph).ok().and_then(|graph| {
                value.as_object_mut()?.insert("graph".into(), graph);
                serde_json::from_value::<SubGraph>(value).ok()
            });
            if let Some(subgraph) = parsed.or(existing) {
                taken.push(subgraph);
            }
        }
        let removed: Vec<String> = self
            .subgraphs
            .iter()
            .filter(|old| !taken.iter().any(|new| new.id == old.id))
            .map(|old| old.id.clone())
            .collect();
        self.subgraphs = taken;

        if !removed.is_empty() {
            let active = self
                .open_tabs
                .get(self.active_tab_index)
                .map(|tab| tab.id.clone());
            self.open_tabs.retain(|tab| !removed.contains(&tab.id));
            self.active_tab_index = active
                .and_then(|id| self.open_tabs.iter().position(|tab| tab.id == id))
                .unwrap_or(0);
            self.graph_workspace_tabs_dirty = true;
        }
        for subgraph in self.subgraphs.clone() {
            if let Some(tab) = self
                .open_tabs
                .iter_mut()
                .find(|tab| tab.id == subgraph.id && !tab.is_library_macro)
            {
                tab.name = subgraph.name.clone();
            }
            if let Some(canvas) = self.canvas_of(&subgraph.id).cloned() {
                canvas.update(cx, |canvas, cx| {
                    if canvas.name != subgraph.name {
                        canvas.name = subgraph.name.clone();
                        cx.notify();
                    }
                });
            }
            if let Some(model) = graphs.and_then(|g| g.get(&subgraph.id)) {
                self.take_graph(&subgraph.id, model, window, cx);
            }
        }
    }

    fn take_prefab(&mut self, prefab: &Value) {
        if let Some(name) = prefab.get("name").and_then(Value::as_str) {
            self.prefab_asset.name = name.to_string();
        }
        let Some(components) = prefab.get("components").and_then(Value::as_array) else {
            return;
        };
        let components: Vec<pulsar_class::prefab::PrefabComponent> = components
            .iter()
            .filter_map(|entry| {
                let mut object = entry.as_object()?.clone();
                let id = object.remove("id")?;
                object.insert("slot_id".into(), id);
                serde_json::from_value(Value::Object(object)).ok()
            })
            .collect();
        let same_rows = components.len() == self.prefab_asset.components.len()
            && components
                .iter()
                .zip(&self.prefab_asset.components)
                .all(|(a, b)| a.slot_id == b.slot_id && a.class_name == b.class_name);
        if !same_rows {
            // The property editors are addressed by row.
            self.prefab_property_state.clear();
        }
        self.prefab_asset.components = components;
    }

    /// Shows others' names and types in the inputs that edit definitions, a
    /// focused one too, so that leaving it does not write the old text back.
    fn refresh_definition_inputs(
        &mut self,
        old_events: &[EventDefinition],
        old_subgraphs: &[SubGraph],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let events = &self.local_event_defs;
        let field_of = |defs: &[EventDefinition], uid: &str, index: usize| {
            defs.iter()
                .find(|d| d.uid == uid)
                .and_then(|d| d.fields.get(index))
                .cloned()
        };
        self.event_field_name_inputs.retain(|(uid, index), input| {
            let Some(new) = field_of(events, uid, *index) else {
                return false;
            };
            if !field_of(old_events, uid, *index).is_some_and(|old| old.name == new.name) {
                input.update(cx, |input, cx| input.set_value_silent(new.name, window, cx));
            }
            true
        });
        self.event_field_type_inputs.retain(|(uid, index), input| {
            let Some(new) = field_of(events, uid, *index) else {
                return false;
            };
            if !field_of(old_events, uid, *index).is_some_and(|old| old.type_name == new.type_name)
            {
                input.update(cx, |input, cx| {
                    input.set_value_silent(new.type_name, window, cx)
                });
            }
            true
        });

        // A pin input writes to the pin it was made for: drop it when another
        // pin took its row.
        let subgraphs = &self.subgraphs;
        let pin_of = |list: &[SubGraph], id: &str, index: usize, is_input: bool| {
            let subgraph = list.iter().find(|s| s.id == id)?;
            let pins = if is_input {
                &subgraph.interface.inputs
            } else {
                &subgraph.interface.outputs
            };
            pins.get(index).cloned()
        };
        self.macro_pin_name_inputs
            .retain(|(id, index, is_input), input| {
                let old = pin_of(old_subgraphs, id, *index, *is_input);
                let new = pin_of(subgraphs, id, *index, *is_input);
                let (Some(old), Some(new)) = (old, new) else {
                    return false;
                };
                if old.id != new.id {
                    return false;
                }
                if old.name != new.name {
                    input.update(cx, |input, cx| input.set_value_silent(new.name, window, cx));
                }
                true
            });
        self.macro_pin_type_inputs
            .retain(|(id, index, is_input), input| {
                let old = pin_of(old_subgraphs, id, *index, *is_input);
                let new = pin_of(subgraphs, id, *index, *is_input);
                let (Some(old), Some(new)) = (old, new) else {
                    return false;
                };
                if old.id != new.id {
                    return false;
                }
                let text = new.data_type.to_string();
                if old.data_type.to_string() != text {
                    input.update(cx, |input, cx| input.set_value_silent(text, window, cx));
                }
                true
            });

        if let Some(target) = &self.renaming_target {
            let (old, new) = match target {
                RenameTarget::Event(uid) => (
                    old_events.iter().find(|d| &d.uid == uid).map(|d| &d.name),
                    events.iter().find(|d| &d.uid == uid).map(|d| &d.name),
                ),
                RenameTarget::Macro(id) => (
                    old_subgraphs.iter().find(|s| &s.id == id).map(|s| &s.name),
                    subgraphs.iter().find(|s| &s.id == id).map(|s| &s.name),
                ),
            };
            match new {
                Some(new) if old != Some(new) => {
                    let new = new.clone();
                    self.rename_input
                        .update(cx, |input, cx| input.set_value_silent(new, window, cx));
                }
                Some(_) => {}
                None => self.renaming_target = None,
            }
        }
    }
}

impl GraphCanvasPanel {
    /// The shared name of the comment title input, for others' carets.
    pub(crate) fn comment_caret_name(&self, cx: &App) -> Option<String> {
        let index = self
            .editing_comment
            .or_else(|| self.selected_comments(cx).first().copied())?;
        let comment = self.graph(cx).comments.get(index)?;
        Some(format!("comments/{}", comment.id))
    }

    /// Puts others' version of the graph on the canvas, keeping the selection,
    /// the view and the undo history.
    fn take_peer_graph(&mut self, model: &Value, window: &mut Window, cx: &mut Context<Self>) {
        let old = self.graph(cx).clone();
        if graph_to_model(&old).as_ref() == Some(model) {
            return;
        }
        let new = graph_from_model(model, &old);
        let nodes = self.selected_nodes(cx);
        let comment_ids: Vec<String> = self
            .selected_comments(cx)
            .into_iter()
            .filter_map(|i| old.comments.get(i).map(|c| c.id.clone()))
            .filter(|id| !id.is_empty())
            .collect();

        // The comment being renamed may have moved in the list, or be gone.
        if let Some(editing) = self.editing_comment {
            let found = old.comments.get(editing).and_then(|before| {
                let at = if before.id.is_empty() {
                    (editing < new.comments.len()).then_some(editing)
                } else {
                    new.comments.iter().position(|c| c.id == before.id)
                };
                at.map(|i| (i, before.text != new.comments[i].text))
            });
            match found {
                Some((i, changed)) => {
                    self.editing_comment = Some(i);
                    if changed {
                        let text = new.comments[i].text.clone();
                        self.comment_text_input
                            .update(cx, |input, cx| input.set_value_silent(text, window, cx));
                    }
                }
                None => self.editing_comment = None,
            }
        }
        if let Some(&tie) = self.selected_ties(cx).first() {
            let before = old.zip_ties.get(tie).map(|t| t.straight_length);
            let after = new.zip_ties.get(tie).map(|t| t.straight_length);
            if let Some(length) = after.filter(|after| Some(*after) != before) {
                let text = format!("{length:.1}");
                self.zip_tie_length_input
                    .update(cx, |input, cx| input.set_value_silent(text, window, cx));
            }
        }

        let comments: Vec<usize> = new
            .comments
            .iter()
            .enumerate()
            .filter(|(_, c)| comment_ids.contains(&c.id))
            .map(|(i, _)| i)
            .collect();
        self.canvas.update(cx, |canvas, cx| {
            canvas.merge_graph(new, cx);
            let nodes: Vec<String> = nodes
                .into_iter()
                .filter(|id| canvas.graph().nodes.contains_key(id))
                .collect();
            let selection = &mut canvas.controller_mut().selection;
            selection.nodes.extend(nodes);
            selection.comments.extend(comments);
        });
        if self
            .inline_pin
            .as_ref()
            .is_some_and(|(node, _)| !self.graph(cx).nodes.contains_key(node))
        {
            self.inline_pin = None;
        }
        self.is_dirty = true;
        cx.notify();
    }
}

fn event_from_model(entry: &Value) -> Option<EventDefinition> {
    let text = |value: &Value, key: &str| {
        value
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    Some(EventDefinition {
        uid: entry.get("id")?.as_str()?.to_string(),
        name: entry.get("name")?.as_str()?.to_string(),
        fields: entry
            .get("fields")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|f| CustomEventField {
                name: text(f, "name"),
                type_name: text(f, "type_name"),
            })
            .collect(),
        return_type: text(entry, "return_type"),
        // Absent from the model of an older editor.
        runs_on: entry
            .get("runs_on")
            .and_then(|value| serde_json::from_value(value.clone()).ok())
            .unwrap_or_default(),
        unreliable: entry["unreliable"].as_bool().unwrap_or_default(),
    })
}

/// The graph with its connections keyed by the pin that takes only one, so that
/// two people wiring different pins both keep their wire, and of two wires into
/// one pin the newer wins.
fn graph_to_model(graph: &GraphDescription) -> Option<Value> {
    let mut model = serde_json::to_value(graph).ok()?;
    let mut connections = Map::new();
    for c in &graph.connections {
        // One string: a connection is never half one and half another.
        let text = serde_json::to_string(c).ok()?;
        connections.insert(c.slot_key(), Value::String(text));
    }
    model
        .as_object_mut()?
        .insert("connections".into(), Value::Object(connections));
    Some(model)
}

/// [`graph_to_model`] read back over `current`, whose connection order is kept.
fn graph_from_model(model: &Value, current: &GraphDescription) -> GraphDescription {
    let mut graph = current.clone();
    if let Some(metadata) = model
        .get("metadata")
        .and_then(|m| serde_json::from_value(m.clone()).ok())
    {
        graph.metadata = metadata;
    }

    graph.nodes.clear();
    for (id, node) in model
        .get("nodes")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
    {
        // A node without its id was removed while a field of it was written.
        if node.get("id").is_none() {
            continue;
        }
        if let Some(node) = serde_json::from_value(node.clone())
            .ok()
            .or_else(|| current.nodes.get(id).cloned())
        {
            graph.nodes.insert(id.clone(), node);
        }
    }

    let empty = Map::new();
    let mut wires: Map<String, Value> = model
        .get("connections")
        .and_then(Value::as_object)
        .unwrap_or(&empty)
        .clone();
    let mut texts: Vec<Value> = current
        .connections
        .iter()
        .filter_map(|c| wires.remove(&c.slot_key()))
        .collect();
    texts.extend(wires.into_iter().map(|(_, text)| text));
    graph.connections = texts
        .iter()
        .filter_map(Value::as_str)
        .filter_map(|text| serde_json::from_str(text).ok())
        .collect();
    let nodes = &graph.nodes;
    graph
        .connections
        .retain(|c| nodes.contains_key(&c.source_node) && nodes.contains_key(&c.target_node));

    graph.comments = model
        .get("comments")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|c| serde_json::from_value(c.clone()).ok())
        .collect();
    graph.zip_ties = model
        .get("zip_ties")
        .and_then(|z| serde_json::from_value(z.clone()).ok())
        .unwrap_or_default();
    graph
}
