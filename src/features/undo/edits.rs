//! Making, taking back and making again the edits of the class beside its
//! graphs ([`ClassEdit`]).

use std::rc::Rc;

use gpui::{App, Context, Window};
use graphy::GraphDescription;
use plugin_editor_api::undo::lock;
use serde::{de::DeserializeOwned, Serialize};

use super::class::{ClassEdit, EditedValue, GraphStep, Items, Part};
use crate::editor::panel::BlueprintEditorPanel;
use crate::features::traits;

/// The ids of the selected variable, event, macro and component.
type Selected = [Option<String>; 4];

fn values<T: Serialize>(list: &[T], id: impl Fn(&T) -> &str) -> Items {
    list.iter()
        .map(|item| {
            let value = serde_json::to_value(item).unwrap_or_default();
            (id(item).to_owned(), value)
        })
        .collect()
}

/// Make `list`, which holds `now`, hold `made`. An item that is as it was, or
/// that cannot be read back, stays.
fn put<T: DeserializeOwned>(list: &mut Vec<T>, now: &Items, made: Items) {
    let mut old: Vec<Option<T>> = std::mem::take(list).into_iter().map(Some).collect();
    list.extend(made.into_iter().filter_map(|(id, value)| {
        let at = now.iter().position(|(i, _)| *i == id);
        let new = match at {
            Some(at) if now[at].1 == value => None,
            _ => serde_json::from_value(value).ok(),
        };
        new.or_else(|| old.get_mut(at?)?.take())
    }));
}

impl BlueprintEditorPanel {
    fn items(&self, part: Part) -> Items {
        match part {
            Part::Components => values(&self.prefab_asset.components, |c| &c.slot_id),
            Part::Variables => values(&self.class_variables, |v| &v.id),
            Part::Events => values(&self.local_event_defs, |d| &d.uid),
            Part::Macros => values(&self.subgraphs, |s| &s.id),
            Part::Traits => traits::undo::items(&self.blueprint_metadata),
        }
    }

    fn put_items(&mut self, part: Part, made: Items) {
        let now = self.items(part);
        match part {
            Part::Components => put(&mut self.prefab_asset.components, &now, made),
            Part::Variables => put(&mut self.class_variables, &now, made),
            Part::Events => put(&mut self.local_event_defs, &now, made),
            Part::Macros => put(&mut self.subgraphs, &now, made),
            Part::Traits => {
                let before = self.blueprint_metadata.implemented_trait_ids.clone();
                traits::undo::put(&mut self.blueprint_metadata, made);
                // A trait file moved since the edit has its path under a new
                // name, which goes with its id.
                let metadata = &mut self.blueprint_metadata;
                for asset in &self.implemented_trait_catalog {
                    if before.contains(&asset.id)
                        && !metadata.implemented_trait_ids.contains(&asset.id)
                    {
                        metadata
                            .implemented_traits
                            .retain(|path| path != &asset.path);
                    }
                }
            }
        }
    }

    /// Change `parts` of the class with `edit`, as one step that Undo takes
    /// back. `label` is a key of the locale files; `value` is what the edit
    /// sets, so that a drag of one value is one step. What was undone before,
    /// in the graphs too, can no longer be made again.
    ///
    /// Returns the step, for what the editor changes in the graphs to follow
    /// it (`GraphCanvasPanel::apply_system`); `None` when nothing changed.
    pub(crate) fn edit_class(
        &mut self,
        label: &'static str,
        value: Option<EditedValue>,
        parts: &[Part],
        cx: &mut Context<Self>,
        edit: impl FnOnce(&mut Self),
    ) -> Option<u64> {
        let before: Vec<Items> = parts.iter().map(|&part| self.items(part)).collect();
        edit(self);
        let lists = parts
            .iter()
            .zip(before)
            .map(|(&part, before)| (part, before, self.items(part)));
        let edit = ClassEdit::between(label, value, lists)?;
        if parts.contains(&Part::Variables) {
            self.publish_variable_nodes();
        }
        self.is_dirty = true;
        let history = self.class_history.clone();
        let mut history = lock(&history);
        let last = history.undo_entries().next_back();
        if last
            .is_some_and(|last| edit.takes_back(last) && !self.graph_edited_since(last.order, cx))
        {
            history.undo(|taken| {
                taken.undone = super::next_order();
                true
            });
            return None;
        }
        let order = edit.order;
        history.push(edit);
        // A canvas may be the one making this edit.
        let canvases = self.graph_panels.clone();
        cx.defer(move |cx| {
            for (_, canvas) in canvases {
                lock(&canvas.read(cx).history).forget_redo();
            }
        });
        Some(order)
    }

    fn graph_edited_since(&self, order: u64, cx: &App) -> bool {
        self.graph_panels.iter().any(|(_, canvas)| {
            let history = lock(&canvas.read(cx).history);
            let last = history.undo_entries().next_back();
            last.is_some_and(|last| last.order > order)
        })
    }

    /// The editor changed a graph to follow the edit `order`.
    pub(crate) fn graph_followed(&self, order: u64, step: GraphStep) {
        let mut history = lock(&self.class_history);
        let edit = history.undo_entries_mut().rev().find(|e| e.order == order);
        if let Some(edit) = edit {
            edit.graphs.push(step);
        }
    }

    /// Takes the last edit of the class back, or makes it again. Returns
    /// whether it could; `Err` when it did, but what it writes to disk at once
    /// could not be written.
    pub(crate) fn step_class(
        &mut self,
        forward: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<bool, String> {
        let (old_events, old_subgraphs) = (self.local_event_defs.clone(), self.subgraphs.clone());
        let old_variables = self.class_variables.clone();
        let old_traits = self.items(Part::Traits);
        let selected = self.selected_items();
        // A macro that goes keeps what was drawn in its open tab.
        for id in old_subgraphs.iter().map(|s| &s.id) {
            self.keep_open_graph(id, cx);
        }
        let mut graphs = Vec::new();
        let history = self.class_history.clone();
        let mut step = |edit: &mut ClassEdit| {
            let Some(made) = edit.step(|part| self.items(part), forward) else {
                return false;
            };
            for (part, items) in made {
                self.put_items(part, items);
            }
            graphs = edit.graphs.clone();
            if !forward {
                edit.undone = super::next_order();
            }
            true
        };
        let stepped = if forward {
            lock(&history).redo(&mut step)
        } else {
            lock(&history).undo(&mut step)
        };
        if stepped.is_none() {
            cx.notify();
            return Ok(false);
        }

        let mut unsaved = None;
        self.select_items(selected);
        // The property editors are addressed by position.
        self.prefab_property_state.clear();
        if self.class_variables != old_variables {
            self.variable_default_of = None;
            if let Err(e) = self.save_variables_to_class() {
                tracing::error!("Failed to save variables: {e}");
                unsaved = Some(e);
            }
        }
        self.refresh_definition_inputs(&old_events, &old_subgraphs, window, cx);
        self.name_macro_tabs(cx);
        self.close_tabs_without_macro();
        self.refresh_canvases(cx);
        self.refresh_graph_workspace_tabs(window, cx);
        self.step_graphs(graphs, forward, cx);
        if self.items(Part::Traits) != old_traits {
            self.trait_assignments_changed(cx);
        }
        self.is_dirty = true;
        cx.notify();
        unsaved.map_or(Ok(true), Err)
    }

    /// Deferred: the canvases tell this editor of the change. A graph without a
    /// canvas is changed at once.
    fn step_graphs(&mut self, mut graphs: Vec<GraphStep>, forward: bool, cx: &mut Context<Self>) {
        if !forward {
            graphs.reverse();
        }
        for step in graphs {
            let canvas = self.graph_panels.iter().find(|(id, _)| *id == step.tab);
            let Some((_, canvas)) = canvas.cloned() else {
                self.step_without_canvas(&step, forward);
                continue;
            };
            let step = Rc::new(step);
            cx.defer(move |cx| {
                canvas.update(cx, |canvas, cx| canvas.step_system(&step, forward, cx))
            });
        }
    }

    /// [`GraphCanvasPanel::step_system`] for a graph that has no canvas: the
    /// one its tab holds, or the stored definition.
    fn step_without_canvas(&mut self, step: &GraphStep, forward: bool) {
        let apply = |graph: &mut GraphDescription| {
            let retype = crate::features::events::follow::retype_step(step, graph, forward);
            if let Some(commands) = retype {
                for command in commands {
                    let _ = command.apply(graph);
                }
                return;
            }
            if !forward {
                step.changes.still_mine(graph).undo(graph);
                return;
            }
            for command in &step.commands {
                // Refused when the class edit already brought it back.
                let _ = command.apply(graph);
            }
        };
        let tab = self
            .open_tabs
            .iter_mut()
            .find(|tab| tab.id == step.tab && !tab.is_library_macro);
        if let Some(doc) = tab.and_then(|tab| tab.pending.as_mut()) {
            apply(&mut doc.graph);
            return;
        }
        if let Some(stored) = self.subgraphs.iter_mut().find(|s| s.id == step.tab) {
            let mut doc = Self::stored_doc(stored);
            apply(&mut doc.graph);
            stored.graph = crate::io::canvas_doc::to_authored(&doc.graph, &doc.sidecar);
        }
    }

    /// Put the graph drawn in the open tab of a macro into its definition.
    pub(crate) fn keep_open_graph(&mut self, id: &str, cx: &App) {
        if !self
            .open_tabs
            .iter()
            .any(|t| t.id == id && !t.is_library_macro)
        {
            return;
        }
        let Some(graph) = self.tab_authored_graph(id, cx) else {
            return;
        };
        if let Some(subgraph) = self.subgraphs.iter_mut().find(|s| s.id == id) {
            subgraph.graph = graph;
        }
    }

    /// Selections are by position; these are the items they are on.
    pub(crate) fn selected_items(&self) -> Selected {
        let variable = self
            .selected_variable
            .and_then(|i| self.class_variables.get(i));
        let event = self
            .selected_event
            .and_then(|i| self.local_event_defs.get(i));
        let subgraph = self.selected_macro.and_then(|i| self.subgraphs.get(i));
        let component = self
            .selected_prefab_component
            .and_then(|i| self.prefab_asset.components.get(i));
        [
            variable.map(|v| v.id.clone()),
            event.map(|d| d.uid.clone()),
            subgraph.map(|s| s.id.clone()),
            component.map(|c| c.slot_id.clone()),
        ]
    }

    /// Select the items that [`Self::selected_items`] gave, where they are now.
    pub(crate) fn select_items(&mut self, [variable, event, subgraph, component]: Selected) {
        self.selected_variable =
            variable.and_then(|id| self.class_variables.iter().position(|v| v.id == id));
        self.selected_event =
            event.and_then(|uid| self.local_event_defs.iter().position(|d| d.uid == uid));
        self.selected_macro =
            subgraph.and_then(|id| self.subgraphs.iter().position(|s| s.id == id));
        self.selected_prefab_component = component.and_then(|id| {
            let components = &self.prefab_asset.components;
            components.iter().position(|c| c.slot_id == id)
        });
    }
}
