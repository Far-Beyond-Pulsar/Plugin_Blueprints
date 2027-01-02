//! `blueprint_inspect` and `blueprint_edit`: the class beside its graphs, in
//! the editor that has it open.

use anyhow::Result;
use gpui::{Context, Window};
use serde_json::{json, Value};
use tool_registry_macros::tool;

use super::class_steps::{self, Class};
use super::trait_steps::{self, Traits};
use super::{
    ask, comparable, limits, live_route, names_a_blueprint, normalize_file_key, requested_file,
    state, LiveCanvas, EDITS,
};
use crate::editor::panel::BlueprintEditorPanel;
use crate::features::prefabs;
use crate::features::undo::class::Part;

/// Work on the editor itself, done on the UI thread.
pub(crate) type EditorWork = Box<
    dyn FnOnce(
            &mut BlueprintEditorPanel,
            &mut Window,
            &mut Context<BlueprintEditorPanel>,
        ) -> EditorAnswer
        + Send,
>;

pub(crate) type EditorAnswer = Result<Value, String>;

/// Have the editor of the call's Blueprint do `work`.
pub(super) fn on_editor(
    work: impl FnOnce(&mut BlueprintEditorPanel, &mut Context<BlueprintEditorPanel>) -> EditorAnswer
        + Send
        + 'static,
) -> Result<Value> {
    let (file, route) = live_route()?;
    let mut answer = ask(&route, move |canvas: &mut dyn LiveCanvas| {
        canvas.on_editor(Box::new(move |panel, _, cx| work(panel, cx)))
    })?;
    answer["file"] = json!(file.display().to_string());
    Ok(answer)
}

/// A change goes to the class the call names, not to whichever was used last:
/// with none named, only one may be open. Checked for every tool that writes.
pub(super) fn check_edit_target() -> Result<()> {
    let guard = state()
        .lock()
        .map_err(|_| anyhow::anyhow!("AI session state lock poisoned"))?;
    let requested = requested_file(&guard)?;
    let key = normalize_file_key(&requested);
    let open: Vec<_> = guard
        .live_editors
        .iter()
        .filter(|(_, route)| !route.is_closed())
        .map(|(class, _)| class)
        .collect();
    // A class that is not open, or none at all (one may still be loading), is
    // refused by `live_route`.
    if open.is_empty()
        || names_a_blueprint(&key)
        || open
            .iter()
            .any(|class| comparable(class) == comparable(&key))
    {
        return Ok(());
    }
    // The path a host passes for a call that names no file.
    let unnamed = requested.ends_with(std::path::Path::new(".pulsar").join("mcp-call"));
    if unnamed && open.len() == 1 {
        return Ok(());
    }
    let open: Vec<String> = open.iter().map(|c| c.display().to_string()).collect();
    Err(anyhow::anyhow!(
        "Name the Blueprint to change: give `file_path` as one of the open ones: [{}]. Nothing was changed.",
        class_steps::listed(&open)
    ))
}

/// Read a Blueprint class beside its graph: its variables, components and
/// custom events, and its traits with their methods and which of them the class
/// handles, plus the traits there are to add. Components are listed in the
/// class's order, each with its stored transform (null for none). For the graph
/// use blueprint_query_graph.
///
/// # Arguments
/// * `component` - Id (or class, if the class has one of it) of one component: its properties are then listed with their types. Omit to list the class, with its components without their properties.
#[tool(category = "blueprint", effect = "read_only")]
pub fn blueprint_inspect(component: Option<String>) -> Result<Value> {
    // One component has no traits; else they are read before the editor is asked.
    let index = match component {
        Some(_) => Ok(None),
        None => {
            trait_steps::project_index(trait_steps::stored_index).map_err(|error| error.to_string())
        }
    };
    on_editor(move |panel, cx| {
        let mut answer = panel.inspect_class(component.as_deref(), cx)?;
        if component.is_none() {
            answer["traits"] = panel.inspect_traits(index, cx);
        }
        Ok(answer)
    })
}

/// Change the variables, components, custom events and traits of an open Blueprint class. All steps
/// are checked first: a wrong one changes nothing and is named. The steps of
/// one call are one undo step. A changed variable is written to the class's
/// vars_save.json at once, before the class is saved; undo writes it back.
/// Components, traits and the rest of the class are written by blueprint_save.
/// A new event gets its On node in the main graph. A changed event is followed
/// by its nodes in every graph of the class; a wire on a field that is renamed or
/// removed is removed, and a wire on a retyped field stays for the compiler to
/// check. The Dispatch and Send nodes of a deleted event stay, broken, and the
/// answer names them. Other classes that send the event are not changed.
///
/// # Arguments
/// * `steps` - Changes done in order, each an object with one key:
///   {"add_variable": {"name", "type", "default"?, "replicated"?: "off"|"everyone"|"owner", "saved"?: bool, "on_change"?: custom event name}},
///   {"set_variable": {"name": name or id, "default"?, "replicated"?, "saved"?, "on_change"?}} (null clears default or on_change; a name or type is changed by removing and adding),
///   {"remove_variable": {"name": name or id}},
///   {"add_component": {"class", "properties"?: {name: value}, "enabled"?, "parent"?: component, "transform"?}},
///   {"set_component": {"component", "properties"?, "enabled"?, "parent"?: component or null, "transform"?: transform or null}},
///   {"remove_component": {"component"}},
///   {"move_component": {"component", "to": position from 0}} (the order decides which component of a class is on the root; a component stays after its parent),
///   A transform is {"position"?: [x, y, z], "rotation"?: [x, y, z] in degrees, "scale"?: [x, y, z]}, relative to the parent's object if it has one and else to the root. A part left out keeps its value; null removes the stored offset. A component on another one's object takes none.
///   {"create_event": {"name", "fields"?: [{"name", "type"}], "runs_on"?: "here"|"server"|"owner"|"everyone", "unreliable"?: bool}},
///   {"rename_event": {"event", "name"}},
///   {"set_event": {"event", "runs_on"?, "unreliable"?: bool}} (where it runs in a multiplayer game, and whether it may be lost on the way; unreliable needs a runs_on other than "here"),
///   {"remove_event": {"event"}},
///   {"add_field": {"event", "name", "type": "bool"|"i32"|"f32"|"String"|"Entity"|another integer or float type, "at"?: position from 0}},
///   {"rename_field": {"event", "field", "name"}},
///   {"set_field": {"event", "field", "type"}},
///   {"move_field": {"event", "field", "to": position from 0}},
///   {"remove_field": {"event", "field"}},
///   {"add_trait": {"trait": id, path or name}},
///   {"remove_trait": {"trait"}}; its answer names the event nodes, custom events, macros and trait calls that used it.
///   An event is named by its name or id.
///   A component is named by its id, or by its class if the class has one of it. blueprint_inspect gives the ids, property names and variable types.
///   Steps for macros and collapsed nodes are given in a call of their own. They are all checked first, and each is one undo step.
///   `graph` is a macro's or collapsed node's id or name, as blueprint_query_graph lists it:
///   {"create_macro": {"name"?, "inputs"?: [{"name", "type"}], "outputs"?: [{"name", "type"}]}} (type "execution" makes a flow pin),
///   {"rename_macro": {"graph", "name"}},
///   {"delete_macro": {"graph"}} (its call nodes stay and are named in the answer),
///   {"add_macro_pin": {"graph", "side": "input"|"output", "name", "type"}},
///   {"set_macro_pin": {"graph", "side", "pin": id or name, "name"?, "type"?}},
///   {"remove_macro_pin": {"graph", "side", "pin"}} (wires to it are removed and named in the answer),
///   {"collapse_nodes": {"nodes": [node id], "graph"?}} (omit graph for the main graph),
///   {"expand_node": {"node": collapsed node's id, "graph"?}}.
#[tool(category = "blueprint", effect = "destructive")]
pub fn blueprint_edit(steps: Vec<Value>) -> Result<Value> {
    let _edit = EDITS.try_lock_for(limits().editor).ok_or_else(|| {
        anyhow::anyhow!(
            "Another edit of a Blueprint is still running. Nothing was changed; retry the call."
        )
    })?;
    if super::macro_steps::are_macro_steps(&steps) {
        return super::macro_steps::run(&steps);
    }
    let index = if trait_steps::changes_traits(&steps) {
        trait_steps::project_index(crate::features::traits::load_trait_index)?
    } else {
        None
    };
    on_editor(move |panel, cx| panel.edit_class_steps(&steps, index, cx))
}

impl BlueprintEditorPanel {
    fn class_copy(&self, traits: Traits) -> Class {
        let types_loading = self
            .profile_data
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .catalog_loading;
        Class {
            variables: self.class_variables.clone(),
            prefab: self.prefab_asset.clone(),
            events: self.local_event_defs.clone(),
            types: self.variable_types(),
            types_loading,
            parent_class: self.blueprint_metadata.parent_class.clone(),
            traits,
        }
    }

    /// Do `steps`, all or none, as one undo step.
    pub(crate) fn edit_class_steps(
        &mut self,
        steps: &[Value],
        index: Option<pulsar_traits::TraitIndex>,
        cx: &mut Context<Self>,
    ) -> EditorAnswer {
        if let Some(error) = &self.load_error {
            return Err(format!(
                "The class could not be loaded, so nothing was changed: {error}"
            ));
        }
        if self
            .current_class_path
            .as_deref()
            .is_some_and(plugin_editor_api::read_only::is_read_only_path)
        {
            return Err("This class is read only. Nothing was changed.".to_owned());
        }
        let traits = self
            .trait_copy(index, cx)
            .map_err(|error| format!("{error}. Nothing was changed."))?;
        let mut class = self.class_copy(traits);
        let done = class_steps::apply(&mut class, steps)
            .map_err(|error| format!("{error} Nothing was changed."))?;

        let variables_changed = class.variables != self.class_variables;
        let events = self.event_changes(&class, cx);
        let events_changed = events.any();
        // Written first: a write that fails leaves the class as it was.
        if variables_changed {
            self.write_variables(&class.variables)
                .map_err(|error| format!("{error}. Nothing was changed."))?;
        }
        let traits = class.traits.metadata;
        let traits_changed = traits.implemented_trait_ids
            != self.blueprint_metadata.implemented_trait_ids
            || traits.implemented_traits != self.blueprint_metadata.implemented_traits;
        // Before the edit: the menu and the note on orphaned nodes read it after.
        if let Some(project) = class.traits.project.filter(|_| traits_changed) {
            self.show_trait_index(&project.index);
        }
        let selected = self.selected_items();
        let mut closed = Vec::new();
        let edit = self.edit_class(
            "Blueprint.Undo.AiEdit",
            None,
            &[
                Part::Variables,
                Part::Components,
                Part::Events,
                Part::Macros,
                Part::Traits,
            ],
            cx,
            |panel| {
                panel.class_variables = class.variables;
                panel.prefab_asset.components = class.prefab.components;
                let before = std::mem::replace(&mut panel.local_event_defs, class.events);
                if events_changed {
                    closed = panel.follow_events_in_closed_graphs(&before);
                }
                panel.blueprint_metadata.implemented_trait_ids = traits.implemented_trait_ids;
                panel.blueprint_metadata.implemented_traits = traits.implemented_traits;
            },
        );
        if let Some(step) = edit {
            for done in closed {
                self.graph_followed(step, done);
            }
        }
        if edit.is_some() {
            self.follow_event_changes(&events, edit, cx);
            self.select_items(selected);
            // The property editors are addressed by position.
            self.prefab_property_state.clear();
            self.variable_default_of = None;
            self.refresh_catalog(cx);
            if traits_changed {
                self.trait_assignments_changed(cx);
            }
            cx.notify();
        }
        let mut answer = json!({
            "ok": true,
            "steps": done,
            "undo_steps": usize::from(edit.is_some()),
            "variables_written": variables_changed,
            "unsaved_changes": self.has_unsaved_changes(cx),
            "message": if variables_changed {
                "Variables were written to the class's vars_save.json at once. Call \
                 blueprint_save to save the class, components included."
            } else {
                "Call blueprint_save to save the class."
            },
        });
        events.report(&mut answer);
        Ok(answer)
    }

    /// What `blueprint_inspect` answers.
    pub(crate) fn inspect_class(
        &self,
        component: Option<&str>,
        cx: &mut Context<Self>,
    ) -> EditorAnswer {
        if let Some(error) = &self.load_error {
            return Err(format!("The class could not be loaded: {error}"));
        }
        let components = &self.prefab_asset.components;
        let parent_of = |c: &pulsar_class::prefab::PrefabComponent| {
            prefabs::parent_index(c)
                .and_then(|at| components.get(at))
                .map(|parent| parent.slot_id.clone())
        };
        let entry = |c: &pulsar_class::prefab::PrefabComponent| {
            json!({
                "id": c.slot_id,
                "class": c.class_name,
                "enabled": c.enabled,
                "parent": parent_of(c),
                "transform": c.data.get(pulsar_class::TRANSFORM_KEY),
            })
        };
        if let Some(named) = component {
            let of_class = components.iter().filter(|c| c.class_name == named);
            let found = components
                .iter()
                .find(|c| c.slot_id == named)
                .or_else(|| {
                    let mut of_class = of_class.clone();
                    of_class.next().filter(|_| of_class.next().is_none())
                })
                .ok_or_else(|| {
                    let have: Vec<String> = components
                        .iter()
                        .map(|c| format!("{} {}", c.class_name, c.slot_id))
                        .collect();
                    format!(
                        "`{named}` names no one component of this class. Components: [{}].",
                        class_steps::listed(&have)
                    )
                })?;
            let mut answer = entry(found);
            match prefabs::component_properties(found) {
                Some(properties) => {
                    answer["properties"] = json!(properties
                        .into_iter()
                        .map(|(name, type_name, value)| {
                            json!({ "name": name, "type": type_name, "value": value })
                        })
                        .collect::<Vec<_>>());
                }
                None => {
                    answer["unavailable"] = json!(
                        "The component's class is not available (its plugin may be off), so its \
                         properties cannot be read. Its data is kept."
                    );
                }
            }
            return Ok(json!({ "ok": true, "component": answer }));
        }

        let event_name = |uid: &String| {
            self.local_event_defs
                .iter()
                .find(|e| &e.uid == uid)
                .map(|e| e.name.clone())
        };
        let variables: Vec<Value> = self
            .class_variables
            .iter()
            .map(|v| {
                json!({
                    "id": v.id,
                    "name": v.name,
                    "type": v.var_type,
                    "default": v.default_value,
                    "description": v.description,
                    "replicated": v.replicated,
                    "saved": !v.dont_save,
                    "on_change": v.on_change.as_ref().and_then(event_name),
                })
            })
            .collect();
        let events: Vec<Value> = self
            .local_event_defs
            .iter()
            .map(|e| {
                json!({
                    "id": e.uid,
                    "name": e.name,
                    "fields": e.fields.iter()
                        .map(|f| json!({ "name": f.name, "type": f.type_name }))
                        .collect::<Vec<_>>(),
                    "return_type": e.return_type,
                    "runs_on": e.runs_on,
                    "unreliable": e.unreliable,
                })
            })
            .collect();
        Ok(json!({
            "ok": true,
            "unsaved_changes": self.has_unsaved_changes(cx),
            "parent_class": self.blueprint_metadata.parent_class,
            "variables": { "count": variables.len(), "items": variables },
            "variable_types": self.variable_types(),
            "components": {
                "count": components.len(),
                "items": components.iter().map(entry).collect::<Vec<_>>(),
                "properties": "Call again with `component` for one component's properties.",
            },
            "events": { "count": events.len(), "items": events },
        }))
    }
}
