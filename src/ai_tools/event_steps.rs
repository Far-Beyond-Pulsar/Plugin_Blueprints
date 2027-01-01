//! The custom event steps of `blueprint_edit`: what each does to the copy of
//! the class, and what the graphs do about it.
//!
//! What a step does to an event is done by the same functions as the event
//! panel uses (`features/events/operations.rs`), and the graphs follow by the
//! same rules (`features/events/follow.rs`).

use std::collections::HashSet;

use gpui::{App, Context};
use graphy_blueprint::EventRunsOn;
use serde::Deserialize;
use serde_json::{json, Value};

use super::class_steps::{check_name, Class};
use crate::core::graph::{CustomEventField, EventDefinition};
use crate::editor::panel::BlueprintEditorPanel;
use crate::features::events::follow;
use crate::io::canvas_doc::AuthoredSidecar;

/// Pin names that an event's nodes have already, or that the compiler keeps.
const TAKEN_PINS: [&str; 5] = ["Body", "exec", "target", "class", "__return__"];

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CreateEvent {
    name: String,
    #[serde(default)]
    fields: Vec<NewField>,
    runs_on: Option<EventRunsOn>,
    unreliable: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct NewField {
    name: String,
    #[serde(rename = "type")]
    type_name: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RenameEvent {
    event: String,
    name: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SetEvent {
    event: String,
    runs_on: Option<EventRunsOn>,
    unreliable: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RemoveEvent {
    event: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AddField {
    event: String,
    name: String,
    #[serde(rename = "type")]
    type_name: String,
    at: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RenameField {
    event: String,
    field: String,
    name: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SetField {
    event: String,
    field: String,
    #[serde(rename = "type")]
    type_name: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct MoveField {
    event: String,
    field: String,
    to: usize,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RemoveField {
    event: String,
    field: String,
}

impl Class {
    pub(super) fn create_event(&mut self, step: CreateEvent) -> Result<Value, String> {
        self.event_name_is_free(&step.name, None)?;
        let mut event = BlueprintEditorPanel::new_event_def(step.name, String::new());
        for field in step.fields {
            insert_field(&mut event, field.name, field.type_name, None)?;
        }
        event.runs_on = step.runs_on.unwrap_or_default();
        set_unreliable(&mut event, step.unreliable)?;
        let created = json!({ "created_event": event.name, "id": event.uid });
        self.events.push(event);
        Ok(created)
    }

    pub(super) fn rename_event(&mut self, step: RenameEvent) -> Result<Value, String> {
        let at = self.event_at(&step.event)?;
        self.event_name_is_free(&step.name, Some(at))?;
        let old = std::mem::replace(&mut self.events[at].name, step.name);
        Ok(json!({ "renamed_event": old, "name": self.events[at].name }))
    }

    pub(super) fn set_event(&mut self, step: SetEvent) -> Result<Value, String> {
        let at = self.event_at(&step.event)?;
        if step.runs_on.is_none() && step.unreliable.is_none() {
            return Err("nothing to set: give runs_on or unreliable.".into());
        }
        let event = &mut self.events[at];
        if let Some(runs_on) = step.runs_on {
            event.runs_on = runs_on;
        }
        set_unreliable(event, step.unreliable)?;
        Ok(json!({ "set_event": event.name }))
    }

    pub(super) fn remove_event(&mut self, step: RemoveEvent) -> Result<Value, String> {
        let at = self.event_at(&step.event)?;
        let (uid, name) = (self.events[at].uid.clone(), self.events[at].name.clone());
        BlueprintEditorPanel::drop_event(&mut self.events, &mut self.variables, &uid);
        Ok(json!({ "removed_event": name }))
    }

    pub(super) fn add_field(&mut self, step: AddField) -> Result<Value, String> {
        let at = self.event_at(&step.event)?;
        let event = &mut self.events[at];
        insert_field(event, step.name.clone(), step.type_name, step.at)?;
        Ok(json!({ "added_field": step.name, "event": event.name }))
    }

    pub(super) fn rename_field(&mut self, step: RenameField) -> Result<Value, String> {
        let at = self.event_at(&step.event)?;
        let event = &mut self.events[at];
        let field = field_at(event, &step.field)?;
        field_name_is_free(event, &step.name, Some(field))?;
        event.fields[field].name = step.name.clone();
        Ok(json!({ "renamed_field": step.field, "name": step.name, "event": event.name }))
    }

    pub(super) fn set_field(&mut self, step: SetField) -> Result<Value, String> {
        let at = self.event_at(&step.event)?;
        let event = &mut self.events[at];
        let field = field_at(event, &step.field)?;
        check_field_type(&step.type_name)?;
        event.fields[field].type_name = step.type_name;
        Ok(json!({ "set_field": step.field, "event": event.name }))
    }

    pub(super) fn move_field(&mut self, step: MoveField) -> Result<Value, String> {
        let at = self.event_at(&step.event)?;
        let event = &mut self.events[at];
        let from = field_at(event, &step.field)?;
        if step.to >= event.fields.len() {
            return Err(format!(
                "there is no position {}: the event has {} fields, counted from 0.",
                step.to,
                event.fields.len()
            ));
        }
        let field = event.fields.remove(from);
        event.fields.insert(step.to, field);
        Ok(json!({ "moved_field": step.field, "to": step.to, "event": event.name }))
    }

    pub(super) fn remove_field(&mut self, step: RemoveField) -> Result<Value, String> {
        let at = self.event_at(&step.event)?;
        let event = &mut self.events[at];
        let field = field_at(event, &step.field)?;
        event.fields.remove(field);
        Ok(json!({ "removed_field": step.field, "event": event.name }))
    }

    /// An event of this class, by its id or its name.
    fn event_at(&self, named: &str) -> Result<usize, String> {
        self.events
            .iter()
            .position(|e| e.uid == named || e.name == named)
            .ok_or_else(|| {
                let have: Vec<&str> = self.events.iter().map(|e| e.name.as_str()).collect();
                let elsewhere = match &self.parent_class {
                    Some(parent) => format!(
                        " An event of the parent class (`{parent}`) is changed in that class."
                    ),
                    None => " An event of another class is changed in that class.".to_owned(),
                };
                format!(
                    "there is no custom event `{named}` in this class. Custom events: [{}].\
                     {elsewhere}",
                    have.join(", ")
                )
            })
    }

    fn event_name_is_free(&self, name: &str, own: Option<usize>) -> Result<(), String> {
        check_name("event", name)?;
        // Without case: the generated Rust names an event in capitals.
        let taken = self
            .events
            .iter()
            .enumerate()
            .find(|(at, e)| Some(*at) != own && e.name.to_lowercase() == name.to_lowercase());
        match taken {
            Some((_, event)) => Err(format!(
                "the name `{name}` is taken by the event `{}`.",
                event.name
            )),
            None => Ok(()),
        }
    }
}

fn set_unreliable(event: &mut EventDefinition, unreliable: Option<bool>) -> Result<(), String> {
    let Some(unreliable) = unreliable else {
        return Ok(());
    };
    if unreliable && event.runs_on.is_here() {
        return Err(
            "only an event that runs on another computer can be lost on the way: give runs_on \
             \"server\", \"owner\" or \"everyone\" first."
                .into(),
        );
    }
    event.unreliable = unreliable;
    Ok(())
}

fn field_at(event: &EventDefinition, name: &str) -> Result<usize, String> {
    event
        .fields
        .iter()
        .position(|f| f.name == name)
        .ok_or_else(|| {
            let have: Vec<&str> = event.fields.iter().map(|f| f.name.as_str()).collect();
            format!(
                "the event `{}` has no field `{name}`. Fields: [{}].",
                event.name,
                have.join(", ")
            )
        })
}

fn field_name_is_free(
    event: &EventDefinition,
    name: &str,
    own: Option<usize>,
) -> Result<(), String> {
    check_name("field", name)?;
    if TAKEN_PINS.contains(&name) {
        return Err(format!(
            "`{name}` is taken: the event's nodes have a pin of their own by that name."
        ));
    }
    let taken = event
        .fields
        .iter()
        .enumerate()
        .any(|(at, f)| Some(at) != own && f.name.to_lowercase() == name.to_lowercase());
    if taken {
        return Err(format!(
            "the event `{}` has a field `{name}` already.",
            event.name
        ));
    }
    Ok(())
}

fn check_field_type(type_name: &str) -> Result<(), String> {
    match blueprint_compiler::event_field_type(type_name) {
        Some(_) => Ok(()),
        None => Err(format!(
            "`{type_name}` cannot be sent with an event. Field types: bool, integers (i32), \
             floats (f32), String, Entity."
        )),
    }
}

fn insert_field(
    event: &mut EventDefinition,
    name: String,
    type_name: String,
    at: Option<usize>,
) -> Result<(), String> {
    field_name_is_free(event, &name, None)?;
    check_field_type(&type_name)?;
    let end = event.fields.len();
    let at = at.unwrap_or(end);
    if at > end {
        return Err(format!(
            "there is no position {at}: the event has {end} fields, counted from 0."
        ));
    }
    event
        .fields
        .insert(at, CustomEventField { name, type_name });
    Ok(())
}

/// What an edit of the events means for the rest of the class, read before the
/// edit is made.
pub(super) struct EventChanges {
    before: Vec<EventDefinition>,
    /// The uids of the events that are new.
    created: Vec<String>,
    /// The uids of the events that were changed or removed.
    touched: HashSet<String>,
    /// The nodes that name a removed event.
    broken: Vec<Value>,
    wires_removed: usize,
    warnings: Vec<String>,
}

impl EventChanges {
    /// Whether an event is new, changed or gone.
    pub(super) fn any(&self) -> bool {
        !self.created.is_empty() || !self.touched.is_empty()
    }

    /// Add to the tool's answer what there is to say.
    pub(super) fn report(&self, answer: &mut Value) {
        if !self.broken.is_empty() {
            answer["broken_nodes"] = json!(self.broken);
        }
        if self.wires_removed > 0 {
            answer["wires_removed"] = json!(self.wires_removed);
        }
        if !self.warnings.is_empty() {
            answer["warnings"] = json!(self.warnings);
        }
    }
}

fn same(a: &EventDefinition, b: &EventDefinition) -> bool {
    a.name == b.name
        && a.fields == b.fields
        && a.runs_on == b.runs_on
        && a.unreliable == b.unreliable
}

impl BlueprintEditorPanel {
    /// What changes if the class's events become `after`.
    pub(super) fn event_changes(&self, after: &Class, cx: &App) -> EventChanges {
        let before = self.local_event_defs.clone();
        let created: Vec<String> = after
            .events
            .iter()
            .filter(|new| before.iter().all(|old| old.uid != new.uid))
            .map(|new| new.uid.clone())
            .collect();
        let touched: HashSet<String> = before
            .iter()
            .filter(|old| {
                !after
                    .events
                    .iter()
                    .any(|new| new.uid == old.uid && same(old, new))
            })
            .map(|old| old.uid.clone())
            .collect();
        let removed: Vec<&EventDefinition> = before
            .iter()
            .filter(|old| after.events.iter().all(|new| new.uid != old.uid))
            .collect();

        let class = self.trait_event_class_name();
        // A by-name node of a removed event whose name another event has now
        // is not broken: it names that one.
        let taken_again = |node_type: &str| {
            !node_type.starts_with("custom_event_dispatch:")
                && after
                    .events
                    .iter()
                    .any(|event| follow::names_event(node_type, &class, event))
        };
        let mut rebound = 0;
        let mut broken = Vec::new();
        let mut wires_removed = 0;
        if !touched.is_empty() {
            for (id, graph) in self.class_graphs(cx) {
                let name = self
                    .open_tabs
                    .iter()
                    .find(|tab| tab.is_main && id.is_none())
                    .map(|tab| &tab.name)
                    .or_else(|| {
                        let own = self.subgraphs.iter().find(|s| Some(&s.id) == id.as_ref());
                        own.map(|s| &s.name)
                    });
                let mut nodes: Vec<_> = graph
                    .nodes
                    .values()
                    .filter(|node| {
                        removed
                            .iter()
                            .any(|event| follow::names_event(&node.node_type, &class, event))
                    })
                    .collect();
                nodes.sort_by(|a, b| a.id.cmp(&b.id));
                for node in nodes {
                    if taken_again(&node.node_type) {
                        rebound += 1;
                        continue;
                    }
                    broken.push(json!({
                        "graph": name,
                        "graph_id": id,
                        "node": node.id,
                        "type": node.node_type,
                    }));
                }

                // On a copy: the graph itself follows once the class has changed.
                let wires = graph.connections.len();
                let mut doc = crate::editor::tabs::TabDoc::new(graph, AuthoredSidecar::default());
                follow::follow_doc(&mut doc, "", &before, &after.events, &class);
                wires_removed += wires.saturating_sub(doc.graph.connections.len());
            }
        }

        let mut warnings: Vec<String> = after
            .variables
            .iter()
            .filter_map(|variable| {
                let uid = variable.on_change.as_ref()?;
                let event = after.events.iter().find(|e| &e.uid == uid)?;
                let fits = event.fields.is_empty() && event.runs_on.is_here();
                (!fits).then(|| {
                    format!(
                        "The variable `{}` runs `{}` when it changes, which takes an event \
                         without fields that runs here: the class will not compile until one of \
                         them is changed.",
                        variable.name, event.name
                    )
                })
            })
            .collect();
        if rebound > 0 {
            warnings.push(format!(
                "{rebound} node(s) named a removed event whose name another event has now: they \
                 name that event and have its fields."
            ));
        }
        // Other classes name an event by `<Class>.<Event>`, which is not
        // followed there.
        for old in &before {
            let kept = after.events.iter().find(|new| new.uid == old.uid);
            if kept.is_some_and(|new| new.name == old.name && new.fields == old.fields) {
                continue;
            }
            let name = blueprint_compiler::qualified_event_name(&class, &old.name);
            warnings.push(format!(
                "Nodes of other classes that send or listen to `{name}` are not changed or \
                 listed here: blueprint_find_uses with by \"node\" and query \"{name}\" \
                 finds them."
            ));
        }

        EventChanges {
            before,
            created,
            touched,
            broken,
            wires_removed,
            warnings,
        }
    }

    /// Have the open graphs follow the edit `edit` of the class, as the event
    /// panel does.
    pub(super) fn follow_event_changes(
        &mut self,
        changes: &EventChanges,
        edit: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        if !changes.any() {
            return;
        }
        // The field editors are addressed by position: a stale one would write
        // its old text back.
        let touched = &changes.touched;
        self.event_field_name_inputs
            .retain(|(uid, _), _| !touched.contains(uid));
        self.event_field_type_inputs
            .retain(|(uid, _), _| !touched.contains(uid));
        self.follow_event_renames(&changes.before, edit, cx);
        self.sync_all_events(edit, cx);
        let main = self
            .open_tabs
            .iter()
            .find(|tab| tab.is_main)
            .map(|tab| tab.id.clone());
        if let Some(main) = main {
            for uid in &changes.created {
                self.sync_event_to_tab(uid, &main, edit, cx);
            }
        }
    }
}
