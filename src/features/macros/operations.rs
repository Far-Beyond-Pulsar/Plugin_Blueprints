//! Macro operations — creating, opening, editing, and placing macro instances.

mod collapsed;

use crate::core::subgraph_ref::SubGraphReference;
use crate::editor::graph_canvas_panel::GraphCanvasPanel;
use crate::editor::panel::BlueprintEditorPanel;
use crate::editor::tabs::TabDoc;
use crate::editor::GraphTab;
use crate::features::undo::class::Part;
use gpui::*;
use graphy::{
    DataType, GraphCommand, GraphDescription, NodeInstance, Pin, PinInstance, PinType, Position,
};

/// Keep one boundary node of the requested role (`macro_entry` / `macro_exit`)
/// and redirect any connected duplicates to it. Older collapsed graphs could
/// acquire a second, empty macro entry/exit when opened because their sentinel
/// IDs differ from those generated for macros.
pub(crate) fn normalize_subgraph_boundary(
    graph: &mut GraphDescription,
    node_type: &str,
) -> Option<String> {
    let sentinel_ids: Vec<String> = graph
        .nodes
        .values()
        .filter(|node| node.node_type == node_type)
        .map(|node| node.id.clone())
        .collect();
    let keep_id = sentinel_ids
        .iter()
        .max_by_key(|id| {
            graph
                .connections
                .iter()
                .filter(|c| {
                    c.source_node.as_str() == id.as_str() || c.target_node.as_str() == id.as_str()
                })
                .count()
        })?
        .clone();
    for duplicate in sentinel_ids
        .iter()
        .filter(|id| id.as_str() != keep_id.as_str())
    {
        for connection in &mut graph.connections {
            if connection.source_node == *duplicate {
                connection.source_node = keep_id.clone();
            }
            if connection.target_node == *duplicate {
                connection.target_node = keep_id.clone();
            }
        }
        graph.nodes.remove(duplicate);
    }
    Some(keep_id)
}

/// The document type string of a pin type, as the interface stores it.
pub(crate) fn type_string(data_type: &DataType) -> String {
    match data_type {
        DataType::Exec => "execution".to_string(),
        DataType::Data(info) => info.type_string.clone(),
    }
}

pub(crate) fn pin_instance(
    id: &str,
    name: &str,
    data_type: DataType,
    kind: PinType,
) -> PinInstance {
    PinInstance {
        id: id.to_string(),
        pin: Pin {
            id: id.to_string(),
            name: name.to_string(),
            data_type,
            pin_type: kind,
        },
    }
}

fn interface_pins(pins: &[graphy_blueprint::SubGraphPin], kind: PinType) -> Vec<PinInstance> {
    pins.iter()
        .map(|p| {
            pin_instance(
                &p.id,
                &p.name,
                crate::canvas_profile::datatype_from_str(&p.data_type.to_string()),
                kind,
            )
        })
        .collect()
}

/// The inputs and outputs a call node of `definition` shows.
pub(crate) fn call_node_pins(
    definition: &graphy_blueprint::SubGraph,
) -> (Vec<PinInstance>, Vec<PinInstance>) {
    (
        interface_pins(&definition.interface.inputs, PinType::Input),
        interface_pins(&definition.interface.outputs, PinType::Output),
    )
}

fn pins_match(a: &[PinInstance], b: &[PinInstance]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(x, y)| {
            x.id == y.id && x.pin.name == y.pin.name && x.pin.data_type == y.pin.data_type
        })
}

/// Commands that bring the macro's Entry and Exit nodes in line with its
/// interface, creating them when absent. User nodes are untouched.
pub(crate) fn boundary_sync_commands(
    graph: &GraphDescription,
    macro_def: &graphy_blueprint::SubGraph,
) -> Vec<GraphCommand> {
    let entry_outputs = interface_pins(&macro_def.interface.inputs, PinType::Output);
    let exit_inputs = interface_pins(&macro_def.interface.outputs, PinType::Input);
    let mut commands = Vec::new();

    let find = |kind: &str| {
        let mut ids: Vec<&String> = graph
            .nodes
            .values()
            .filter(|n| n.node_type == kind)
            .map(|n| &n.id)
            .collect();
        ids.sort();
        ids.first().and_then(|id| graph.nodes.get(*id))
    };

    match find("macro_entry") {
        Some(node) if !pins_match(&node.outputs, &entry_outputs) => {
            commands.push(GraphCommand::SetPins {
                node: node.id.clone(),
                inputs: node.inputs.clone(),
                outputs: entry_outputs,
            })
        }
        Some(_) => {}
        None => {
            let mut node = NodeInstance::new(
                format!("macro_entry_{}", macro_def.id),
                "macro_entry",
                Position::new(60.0, 180.0),
            );
            node.outputs = entry_outputs;
            commands.push(GraphCommand::AddNode(node));
        }
    }
    match find("macro_exit") {
        Some(node) if !pins_match(&node.inputs, &exit_inputs) => {
            commands.push(GraphCommand::SetPins {
                node: node.id.clone(),
                inputs: exit_inputs,
                outputs: node.outputs.clone(),
            })
        }
        Some(_) => {}
        None => {
            let mut node = NodeInstance::new(
                format!("macro_exit_{}", macro_def.id),
                "macro_exit",
                Position::new(820.0, 180.0),
            );
            node.inputs = exit_inputs;
            commands.push(GraphCommand::AddNode(node));
        }
    }
    commands
}

/// Commands that re-pin every call node of `macro_def` in `graph`.
pub(crate) fn instance_sync_commands(
    graph: &GraphDescription,
    macro_def: &graphy_blueprint::SubGraph,
    subgraphs: &[graphy_blueprint::SubGraph],
) -> Vec<GraphCommand> {
    let macro_ref = SubGraphReference::new(&macro_def.id, graphy_blueprint::SubGraphKind::Macro);
    let (inputs, outputs) = call_node_pins(macro_def);
    let mut ids: Vec<&String> = graph.nodes.keys().collect();
    ids.sort();
    ids.into_iter()
        .filter_map(|id| graph.nodes.get(id))
        .filter(|node| {
            crate::core::subgraph_ref::definition_id_matches(&node.node_type, &macro_ref, subgraphs)
                && crate::core::types::NodeType::of(&node.node_type)
                    == crate::core::types::NodeType::SubGraphCall
        })
        .filter(|node| !pins_match(&node.inputs, &inputs) || !pins_match(&node.outputs, &outputs))
        .map(|node| GraphCommand::SetPins {
            node: node.id.clone(),
            inputs: inputs.clone(),
            outputs: outputs.clone(),
        })
        .collect()
}

/// Applies commands to a tab document that has no canvas yet.
pub(crate) fn apply_to_doc(doc: &mut TabDoc, commands: &[GraphCommand]) {
    for command in commands {
        let _ = command.apply(&mut doc.graph);
    }
}

/// Whether the graph `from` is `target` or calls it, directly or through the
/// graphs it calls. `calls` lists the subgraphs a graph has call nodes of. A
/// call of `from` placed in `target` would then contain itself.
fn macro_reaches(from: &str, target: &str, calls: impl Fn(&str) -> Vec<String>) -> bool {
    let mut seen = std::collections::HashSet::new();
    let mut open = vec![from.to_string()];
    while let Some(id) = open.pop() {
        if id == target {
            return true;
        }
        if seen.insert(id.clone()) {
            open.extend(calls(&id));
        }
    }
    false
}

impl BlueprintEditorPanel {
    // ─── Queries ──────────────────────────────────────────────────────────────

    /// Returns the macro ID currently being edited in the active tab, if any.
    pub fn current_editing_macro_id(&self) -> Option<&str> {
        let tab = self.open_tabs.get(self.active_tab_index)?;
        if !tab.is_main {
            Some(tab.id.as_str())
        } else {
            None
        }
    }

    // ─── Opening macros ───────────────────────────────────────────────────────

    /// The graph of a macro or collapsed node as its tab shows it when opened.
    pub(crate) fn subgraph_doc(definition: &graphy_blueprint::SubGraph) -> TabDoc {
        let mut doc = Self::tab_doc_from_authored(&definition.graph);
        normalize_subgraph_boundary(&mut doc.graph, "macro_entry");
        normalize_subgraph_boundary(&mut doc.graph, "macro_exit");
        // Seed entry/exit nodes from the interface (macros only; collapsed
        // graphs keep the sentinels they were created with).
        if definition.kind == graphy_blueprint::SubGraphKind::Macro {
            let commands = boundary_sync_commands(&doc.graph, definition);
            apply_to_doc(&mut doc, &commands);
        }
        doc
    }

    /// Open a local macro for editing in a new tab (or switch to it if already open).
    pub fn open_local_macro(
        &mut self,
        macro_id: String,
        macro_name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Switch to existing tab if open.
        if let Some(index) = self.open_tabs.iter().position(|tab| tab.id == macro_id) {
            self.switch_to_tab(index, window, cx);
            return;
        }

        // Materialize the saved graph before opening the tab. Collapsed graphs
        // are stored with their body in the same subgraph format as macros;
        // starting from an empty graph made the call node look like it had no
        // contents when opened.
        let Some(definition) = self
            .subgraphs
            .iter()
            .find(|definition| definition.id == macro_id)
            .cloned()
        else {
            tracing::warn!(
                "Could not open subgraph '{}': definition was not found",
                macro_name
            );
            return;
        };
        let doc = Self::subgraph_doc(&definition);

        self.open_tabs
            .push(GraphTab::new_local_macro(macro_id, macro_name, doc));
        self.active_tab_index = self.open_tabs.len() - 1;
        self.sync_profile_data();
        self.graph_workspace_tabs_dirty = true;
        self.refresh_graph_workspace_tabs(window, cx);
        cx.notify();
    }

    /// Open the graph backing a placed macro instance.
    ///
    /// Local macros open/switch to a local macro tab.
    /// Library macros route through `OpenEngineLibraryRequest`.
    pub fn open_macro_from_instance(
        &mut self,
        macro_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(local) = self.subgraphs.iter().find(|m| m.id == macro_id) {
            self.open_local_macro(local.id.clone(), local.name.clone(), window, cx);
            return;
        }

        if let Some(lib_id) = self.get_macro_library_id(macro_id) {
            let macro_name = self
                .library_manager
                .get_libraries()
                .get(&lib_id)
                .and_then(|lib| {
                    lib.subgraphs
                        .iter()
                        .find(|sg| sg.id == macro_id)
                        .map(|sg| sg.name.clone())
                })
                .unwrap_or_else(|| "Macro".to_string());

            self.request_open_engine_library(
                lib_id,
                "Engine Library".to_string(),
                Some(macro_id.to_string()),
                Some(macro_name),
                cx,
            );
        }
    }

    /// Return the library ID that owns `macro_id`, or `None` if it is a local macro.
    pub fn get_macro_library_id(&self, macro_id: &str) -> Option<String> {
        if self.subgraphs.iter().any(|m| m.id == macro_id) {
            return None;
        }
        self.library_manager
            .get_libraries()
            .iter()
            .find(|(_, lib)| lib.subgraphs.iter().any(|sg| sg.id == macro_id))
            .map(|(id, _)| id.clone())
    }

    /// Emit an `OpenEngineLibraryRequest` event.
    pub fn request_open_engine_library(
        &self,
        library_id: String,
        library_name: String,
        macro_id: Option<String>,
        macro_name: Option<String>,
        cx: &mut Context<Self>,
    ) {
        cx.emit(crate::OpenEngineLibraryRequest {
            library_id,
            library_name,
            macro_id,
            macro_name,
        });
    }

    // ─── Creating macros ──────────────────────────────────────────────────────

    /// Create a new empty local macro and open it for editing.
    pub fn create_new_local_macro(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let macro_count = self
            .subgraphs
            .iter()
            .filter(|subgraph| subgraph.kind == graphy_blueprint::SubGraphKind::Macro)
            .count();
        let macro_name = format!("Macro {}", macro_count + 1);
        let macro_id = uuid::Uuid::new_v4().to_string();

        let macro_def = graphy_blueprint::SubGraph {
            id: macro_id.clone(),
            kind: graphy_blueprint::SubGraphKind::Macro,
            name: macro_name.clone(),
            description: "New macro".to_string(),
            graph: graphy_blueprint::GraphDescription::new(&macro_name),
            interface: graphy_blueprint::SubGraphInterface {
                inputs: Vec::new(),
                outputs: Vec::new(),
            },
            metadata: graphy_blueprint::SubGraphMetadata {
                created_at: chrono::Utc::now().to_rfc3339(),
                modified_at: chrono::Utc::now().to_rfc3339(),
                author: Some(String::new()),
                tags: Vec::new(),
            },
            macro_config: graphy_blueprint::MacroConfiguration::default(),
        };

        self.edit_class(
            "Blueprint.Undo.AddMacro",
            None,
            &[Part::Macros],
            cx,
            |panel| panel.subgraphs.push(macro_def),
        );
        self.open_local_macro(macro_id, macro_name, window, cx);
        self.invalidate_palette(cx);
    }

    /// Rename a local macro in-place.
    pub fn rename_local_macro(&mut self, macro_id: &str, new_name: String, cx: &mut Context<Self>) {
        self.edit_macro(macro_id, |m| m.name = new_name, cx);
        self.name_macro_tabs(cx);
        self.invalidate_palette(cx);
    }

    /// Delete a local macro and its open tab.
    pub fn delete_local_macro(
        &mut self,
        macro_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_macro(macro_id) {
            self.remove_subgraph(macro_id, "Blueprint.Undo.RemoveMacro", window, cx);
        }
    }

    /// Remove the definition of a macro or a collapsed graph, with its tab.
    pub(crate) fn remove_subgraph(
        &mut self,
        id: &str,
        label: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<u64> {
        self.keep_open_graph(id, cx);
        let selected = self.selected_items();
        let edit = self.edit_class(label, None, &[Part::Macros], cx, |panel| {
            panel.subgraphs.retain(|s| s.id != id)
        });
        self.select_items(selected);
        self.close_tabs_without_macro();
        self.sync_profile_data();
        self.invalidate_palette(cx);
        self.refresh_graph_workspace_tabs(window, cx);
        edit
    }

    /// Close the tabs of macros the class no longer has.
    pub(crate) fn close_tabs_without_macro(&mut self) {
        let active = self.open_tabs.get(self.active_tab_index);
        let active = active.map(|tab| tab.id.clone());
        let before = self.open_tabs.len();
        let subgraphs = &self.subgraphs;
        self.open_tabs.retain(|tab| {
            tab.is_main || tab.is_library_macro || subgraphs.iter().any(|s| s.id == tab.id)
        });
        if self.open_tabs.len() < before {
            self.active_tab_index = active
                .and_then(|id| self.open_tabs.iter().position(|tab| tab.id == id))
                .unwrap_or(0);
            self.graph_workspace_tabs_dirty = true;
        }
    }

    /// Give the open tabs the names of their macros.
    pub(crate) fn name_macro_tabs(&mut self, cx: &mut Context<Self>) {
        for tab in self.open_tabs.iter_mut().filter(|t| !t.is_library_macro) {
            let Some(subgraph) = self.subgraphs.iter().find(|s| s.id == tab.id) else {
                continue;
            };
            tab.name = subgraph.name.clone();
            if let Some((_, canvas)) = self.graph_panels.iter().find(|(id, _)| *id == tab.id) {
                canvas.update(cx, |canvas, cx| {
                    if canvas.name != subgraph.name {
                        canvas.name = subgraph.name.clone();
                        cx.notify();
                    }
                });
            }
        }
    }

    fn is_macro(&self, id: &str) -> bool {
        self.subgraphs
            .iter()
            .any(|m| m.id == id && m.kind == graphy_blueprint::SubGraphKind::Macro)
    }

    /// Change the definition of a local macro. Returns the undo step.
    fn edit_macro(
        &mut self,
        id: &str,
        edit: impl FnOnce(&mut graphy_blueprint::SubGraph),
        cx: &mut Context<Self>,
    ) -> Option<u64> {
        if !self.is_macro(id) {
            return None;
        }
        self.edit_class(
            "Blueprint.Undo.EditMacro",
            None,
            &[Part::Macros],
            cx,
            |panel| {
                if let Some(m) = panel.subgraphs.iter_mut().find(|m| m.id == id) {
                    edit(m);
                }
            },
        )
    }

    /// Move the macro at `from` to the place `to` in the list.
    pub(crate) fn move_macro(&mut self, from: usize, to: usize, cx: &mut Context<Self>) {
        let count = self.subgraphs.len();
        if from >= count || to >= count {
            return;
        }
        let selected = self.selected_items();
        self.edit_class(
            "Blueprint.Undo.ArrangeMacros",
            None,
            &[Part::Macros],
            cx,
            |panel| {
                let moved = panel.subgraphs.remove(from);
                panel.subgraphs.insert(to, moved);
            },
        );
        self.select_items(selected);
        cx.notify();
    }

    // ─── Interface pin management ─────────────────────────────────────────────

    /// Add a pin to a local macro's interface.
    ///
    /// `is_input` — true for an input pin on the macro instance (exposed via
    /// the Macro Entry node inside the graph), false for an output.
    pub fn add_macro_pin(
        &mut self,
        macro_id: &str,
        pin_name: String,
        type_str: String,
        is_input: bool,
        cx: &mut Context<Self>,
    ) {
        let pin = graphy_blueprint::SubGraphPin {
            id: uuid::Uuid::new_v4().to_string(),
            name: pin_name,
            data_type: graphy_blueprint::DataType::from_type_str(&type_str),
            description: None,
            default_value: None,
            is_instance_editable: false,
            category: None,
        };

        self.edit_macro_pins(macro_id, is_input, |pins| pins.push(pin), cx);
    }

    /// Change the inputs or the outputs of a macro, and its nodes with them.
    pub(crate) fn edit_macro_pins(
        &mut self,
        macro_id: &str,
        is_input: bool,
        edit: impl FnOnce(&mut Vec<graphy_blueprint::SubGraphPin>),
        cx: &mut Context<Self>,
    ) {
        let step = self.edit_macro(
            macro_id,
            |m| {
                edit(if is_input {
                    &mut m.interface.inputs
                } else {
                    &mut m.interface.outputs
                })
            },
            cx,
        );
        self.sync_entry_exit_in_active_graph(macro_id, step, cx);
        self.sync_all_macro_instances(macro_id, step, cx);
        self.invalidate_palette(cx);
    }

    /// Remove a pin from a local macro's interface.
    pub fn remove_macro_pin(
        &mut self,
        macro_id: &str,
        pin_id: &str,
        is_input: bool,
        cx: &mut Context<Self>,
    ) {
        self.edit_macro_pins(
            macro_id,
            is_input,
            |pins| pins.retain(|p| p.id != pin_id),
            cx,
        );
    }

    // ─── Entry / Exit synchronisation ────────────────────────────────────────

    /// Ensure the Macro Entry and Macro Exit nodes in the macro's graph reflect
    /// the current interface of `macro_id`. Only runs when the active tab
    /// belongs to this macro; user nodes are preserved.
    pub fn sync_entry_exit_in_active_graph(
        &mut self,
        macro_id: &str,
        edit: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.open_tabs.get(self.active_tab_index) else {
            return;
        };
        if tab.id != macro_id || tab.is_main {
            return;
        }
        let Some(macro_def) = self
            .subgraphs
            .iter()
            .find(|m| m.id == macro_id && m.kind == graphy_blueprint::SubGraphKind::Macro)
            .cloned()
        else {
            return;
        };
        self.sync_profile_data();
        if let Some(canvas) = self.active_canvas().cloned() {
            // Called from inside canvas updates (the "Add pin" button), so
            // defer the canvas edit until the current update has unwound.
            cx.defer(move |cx| {
                canvas.update(cx, |canvas, cx| {
                    let commands = boundary_sync_commands(canvas.graph(cx), &macro_def);
                    canvas.apply_system(edit, "Sync macro interface", commands, cx);
                });
            });
        } else if let Some(doc) = self
            .open_tabs
            .get_mut(self.active_tab_index)
            .and_then(|tab| tab.pending.as_mut())
        {
            let commands = boundary_sync_commands(&doc.graph, &macro_def);
            apply_to_doc(doc, &commands);
        }
        cx.notify();
    }

    // ─── Subgraph call placement ───────────────────────────────────────────────

    /// Create a subgraph call node at `position` for the local macro identified
    /// by `macro_id` on the active canvas.
    pub fn create_macro_instance_node(
        &mut self,
        macro_id: String,
        position: graphy_render::Vec2,
        cx: &mut Context<Self>,
    ) {
        if let Some(canvas) = self.active_canvas().cloned() {
            cx.defer(move |cx| {
                canvas.update(cx, |canvas, cx| {
                    canvas.create_macro_instance_node(macro_id, position, cx);
                });
            });
        }
    }

    /// Update the pins of every macro call node that references `macro_id`
    /// across all tabs (live canvases and tabs whose canvas does not exist yet).
    pub fn sync_all_macro_instances(
        &mut self,
        macro_id: &str,
        edit: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        let Some(macro_def) = self
            .subgraphs
            .iter()
            .find(|m| m.id == macro_id && m.kind == graphy_blueprint::SubGraphKind::Macro)
            .cloned()
        else {
            return;
        };
        self.sync_profile_data();
        let subgraphs = self.subgraphs.clone();

        for tab in self.open_tabs.iter_mut() {
            if let Some(doc) = tab.pending.as_mut() {
                let commands = instance_sync_commands(&doc.graph, &macro_def, &subgraphs);
                apply_to_doc(doc, &commands);
            }
        }

        // Live canvases: deferred to avoid re-entrancy, as this can be called
        // from within a canvas update (add/remove macro pin buttons).
        for (_, canvas) in self.graph_panels.clone() {
            let (macro_def, subgraphs) = (macro_def.clone(), subgraphs.clone());
            cx.defer(move |cx| {
                canvas.update(cx, |canvas, cx| {
                    let commands = instance_sync_commands(canvas.graph(cx), &macro_def, &subgraphs);
                    canvas.apply_system(edit, "Sync macro instances", commands, cx);
                });
            });
        }
    }

    // ─── Palette invalidation ─────────────────────────────────────────────────

    /// Republishes the picker entries that depend on macros and events, so the
    /// canvases' pickers and the docked palette list them.
    pub fn invalidate_palette(&self, cx: &mut Context<Self>) {
        self.refresh_catalog(cx);
        cx.notify();
    }
}

// ─── Canvas-side macro operations ────────────────────────────────────────────

impl GraphCanvasPanel {
    /// Place a subgraph call node built from an already-resolved macro definition.
    pub fn create_macro_instance_node(
        &mut self,
        macro_id: String,
        position: graphy_render::Vec2,
        cx: &mut Context<Self>,
    ) {
        let macro_def = self.panel.upgrade().and_then(|p| {
            p.read(cx)
                .subgraphs
                .iter()
                .find(|m| m.id == macro_id && m.kind == graphy_blueprint::SubGraphKind::Macro)
                .cloned()
        });
        let Some(macro_def) = macro_def else { return };
        if self.would_nest_macro(&macro_id, cx) {
            tracing::warn!("A macro cannot contain itself: '{}'", macro_def.name);
            return;
        }
        let (inputs, outputs) = call_node_pins(&macro_def);
        let mut node = NodeInstance::new(
            uuid::Uuid::new_v4().to_string(),
            SubGraphReference::new(macro_id, graphy_blueprint::SubGraphKind::Macro).encode(),
            Position::new(f64::from(position.x), f64::from(position.y)),
        );
        node.inputs = inputs;
        node.outputs = outputs;
        self.add_node(node, cx);
    }

    /// Whether a call of `macro_id` in this graph would make a macro contain
    /// itself.
    pub(crate) fn would_nest_macro(&self, macro_id: &str, cx: &App) -> bool {
        let Some(panel) = self.panel.upgrade().filter(|_| !self.is_main) else {
            return false;
        };
        let panel = panel.read(cx);
        macro_reaches(macro_id, &self.id, |id| {
            // An open tab may be ahead of what was last saved.
            let open = panel.tab_authored_graph(id, cx);
            let saved = || panel.subgraphs.iter().find(|s| s.id == id);
            let Some(graph) = open.as_ref().or_else(|| saved().map(|s| &s.graph)) else {
                return Vec::new();
            };
            let nodes = graph.nodes.values();
            nodes
                .filter_map(|node| SubGraphReference::decode(&node.node_type, &panel.subgraphs))
                .map(|reference| reference.id)
                .collect()
        })
    }

    /// Called when the user drops a `MacroDrag` payload onto this canvas.
    pub fn finish_dragging_macro(&mut self, window_pos: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(drag) = self.dragging_macro.take() else {
            return;
        };
        let graph_pos = self.canvas.read(cx).window_to_graph(window_pos);
        self.create_macro_instance_node(drag.macro_id, graph_pos, cx);
    }
}

#[cfg(test)]
mod nesting_tests {
    use super::macro_reaches;

    #[test]
    fn a_macro_is_not_placed_where_it_would_contain_itself() {
        // `outer` calls `middle`, which calls `inner`; `loop` calls itself.
        let calls = |id: &str| match id {
            "outer" => vec!["middle".to_string()],
            "middle" => vec!["inner".to_string()],
            "loop" => vec!["loop".to_string()],
            _ => Vec::new(),
        };
        assert!(macro_reaches("inner", "inner", calls));
        assert!(macro_reaches("outer", "inner", calls));
        assert!(!macro_reaches("inner", "outer", calls));
        // A file that already holds a cycle ends the search.
        assert!(!macro_reaches("loop", "inner", calls));
    }
}
