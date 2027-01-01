//! The steps of `blueprint_edit`, applied to copies of the class's lists.
//!
//! The copies become the class only when every step could be done, so a wrong
//! step changes nothing. What a step does to an item is done by the same
//! functions as the class panels use.

use graphy_blueprint::VariableReplication;
use pulsar_class::prefab::{PrefabAsset, PrefabComponent};
use pulsar_class::{LocalTransform, SAME_OBJECT_KEY, TRANSFORM_KEY};
use serde::{Deserialize, Deserializer};
use serde_json::{json, Map, Value};

use super::event_steps;
use super::trait_steps::{TraitStep, Traits};
use crate::core::graph::EventDefinition;
use crate::editor::panel::BlueprintEditorPanel;
use crate::features::prefabs::{self, is_internal_component};
use crate::features::variables::{default_problem, ClassVariable};

/// The most steps of one call.
pub(super) const MAX_STEPS: usize = 200;

/// One change of the class's variables, components, custom events or traits.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Step {
    AddVariable(AddVariable),
    SetVariable(SetVariable),
    RemoveVariable(RemoveVariable),
    AddComponent(AddComponent),
    SetComponent(SetComponent),
    RemoveComponent(RemoveComponent),
    MoveComponent(MoveComponent),
    CreateEvent(event_steps::CreateEvent),
    RenameEvent(event_steps::RenameEvent),
    SetEvent(event_steps::SetEvent),
    RemoveEvent(event_steps::RemoveEvent),
    AddField(event_steps::AddField),
    RenameField(event_steps::RenameField),
    SetField(event_steps::SetField),
    MoveField(event_steps::MoveField),
    RemoveField(event_steps::RemoveField),
    AddTrait(TraitStep),
    RemoveTrait(TraitStep),
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AddVariable {
    name: String,
    #[serde(rename = "type")]
    var_type: String,
    default: Option<Value>,
    replicated: Option<VariableReplication>,
    saved: Option<bool>,
    on_change: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SetVariable {
    /// A name or an id.
    name: String,
    /// `null` takes the default away.
    #[serde(default, deserialize_with = "given")]
    default: Option<Value>,
    replicated: Option<VariableReplication>,
    saved: Option<bool>,
    /// `null` runs no event.
    #[serde(default, deserialize_with = "given")]
    on_change: Option<Value>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RemoveVariable {
    name: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AddComponent {
    class: String,
    #[serde(default)]
    properties: Map<String, Value>,
    enabled: Option<bool>,
    parent: Option<String>,
    transform: Option<Value>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SetComponent {
    component: String,
    #[serde(default)]
    properties: Map<String, Value>,
    enabled: Option<bool>,
    /// `null` puts it out from under its parent.
    #[serde(default, deserialize_with = "given")]
    parent: Option<Value>,
    /// `null` takes the stored offset away.
    #[serde(default, deserialize_with = "given")]
    transform: Option<Value>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RemoveComponent {
    component: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct MoveComponent {
    component: String,
    /// The position in the list, from 0.
    to: usize,
}

/// The parts of a component's transform that a step gives.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct TransformParts {
    position: Option<[f64; 3]>,
    rotation: Option<[f64; 3]>,
    scale: Option<[f64; 3]>,
}

/// A field that was written, `null` included.
fn given<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(deserializer).map(Some)
}

/// What the steps are made on, and checked against.
pub(super) struct Class {
    pub variables: Vec<ClassVariable>,
    pub prefab: PrefabAsset,
    pub events: Vec<EventDefinition>,
    /// The types a variable can have: those the editor's menu offers.
    pub types: Vec<String>,
    /// The project's structs and enums may be missing from `types` still.
    pub types_loading: bool,
    /// The class this one names as its parent, if it names one.
    pub parent_class: Option<String>,
    pub traits: Traits,
}

/// Read every step, and do them in order on `class`. The first that cannot be
/// done is named; `class` then holds only part of the edit and is dropped.
pub(super) fn apply(class: &mut Class, steps: &[Value]) -> Result<Vec<Value>, String> {
    if steps.is_empty() {
        return Err("`steps` is empty.".into());
    }
    if steps.len() > MAX_STEPS {
        return Err(format!(
            "{} steps are too many for one call: at most {MAX_STEPS}.",
            steps.len()
        ));
    }
    // All read before the first is done: a misspelt step is found first.
    let read = steps
        .iter()
        .enumerate()
        .map(|(at, step)| {
            Step::deserialize(step).map_err(|error| format!("Step {}: {error}", at + 1))
        })
        .collect::<Result<Vec<_>, _>>()?;
    read.into_iter()
        .enumerate()
        .map(|(at, step)| {
            class
                .apply(step)
                .map_err(|error| format!("Step {}: {error}", at + 1))
        })
        .collect()
}

impl Class {
    fn apply(&mut self, step: Step) -> Result<Value, String> {
        match step {
            Step::AddVariable(step) => self.add_variable(step),
            Step::SetVariable(step) => self.set_variable(step),
            Step::RemoveVariable(step) => {
                let at = self.variable(&step.name)?;
                let removed = self.variables.remove(at);
                Ok(json!({ "removed_variable": removed.name, "id": removed.id }))
            }
            Step::AddComponent(step) => self.add_component(step),
            Step::SetComponent(step) => self.set_component(step),
            Step::RemoveComponent(step) => {
                let at = self.component(&step.component)?;
                let removed = self.prefab.remove_component(at);
                Ok(json!({ "removed_component": removed.slot_id, "class": removed.class_name }))
            }
            Step::MoveComponent(step) => self.move_component(step),
            Step::CreateEvent(step) => self.create_event(step),
            Step::RenameEvent(step) => self.rename_event(step),
            Step::SetEvent(step) => self.set_event(step),
            Step::RemoveEvent(step) => self.remove_event(step),
            Step::AddField(step) => self.add_field(step),
            Step::RenameField(step) => self.rename_field(step),
            Step::SetField(step) => self.set_field(step),
            Step::MoveField(step) => self.move_field(step),
            Step::RemoveField(step) => self.remove_field(step),
            Step::AddTrait(step) => self.traits.add(step),
            Step::RemoveTrait(step) => self.traits.remove(step, &self.events),
        }
    }

    fn add_variable(&mut self, step: AddVariable) -> Result<Value, String> {
        let name = step.name;
        check_name("variable", &name)?;
        // Without case: the generated Rust names a variable in capitals.
        if let Some(taken) = self
            .variables
            .iter()
            .find(|v| v.name.to_lowercase() == name.to_lowercase())
        {
            return Err(format!(
                "the name `{name}` is taken by the variable `{}`.",
                taken.name
            ));
        }
        if !self.types.contains(&step.var_type) {
            let loading = if self.types_loading {
                " The project's structs and enums are still loading: retry if it is one of them."
            } else {
                ""
            };
            return Err(format!(
                "there is no variable type `{}`. Types (blueprint_inspect lists all): {}.{loading}",
                step.var_type,
                listed(&self.types)
            ));
        }
        let mut variable = BlueprintEditorPanel::new_variable(name, step.var_type);
        variable.default_value = default_text(&variable.var_type, step.default)?;
        variable.replicated = step.replicated.unwrap_or_default();
        variable.dont_save = !step.saved.unwrap_or(true);
        variable.on_change = match step.on_change {
            Some(event) => Some(self.event(&event)?),
            None => None,
        };
        let added = json!({ "added_variable": variable.name, "id": variable.id });
        self.variables.push(variable);
        Ok(added)
    }

    fn set_variable(&mut self, step: SetVariable) -> Result<Value, String> {
        let at = self.variable(&step.name)?;
        if step.default.is_none()
            && step.replicated.is_none()
            && step.saved.is_none()
            && step.on_change.is_none()
        {
            return Err("nothing to set: give default, replicated, saved or on_change.".into());
        }
        let default = match step.default {
            Some(value) => Some(default_text(
                &self.variables[at].var_type,
                Some(value).filter(|value| !value.is_null()),
            )?),
            None => None,
        };
        let on_change = match step.on_change {
            Some(Value::Null) => Some(None),
            Some(Value::String(event)) => Some(Some(self.event(&event)?)),
            Some(other) => return Err(format!("on_change is an event's name, not {other}.")),
            None => None,
        };
        let variable = &mut self.variables[at];
        if let Some(default) = default {
            variable.default_value = default;
        }
        if let Some(replicated) = step.replicated {
            variable.replicated = replicated;
        }
        if let Some(saved) = step.saved {
            variable.dont_save = !saved;
        }
        if let Some(on_change) = on_change {
            variable.on_change = on_change;
        }
        Ok(json!({ "set_variable": variable.name, "id": variable.id }))
    }

    fn add_component(&mut self, step: AddComponent) -> Result<Value, String> {
        let class = step.class.trim();
        let unknown = || {
            format!(
                "there is no component class `{class}` that a class can hold. \
                 level_editor_list_component_classes lists them."
            )
        };
        if is_internal_component(class) {
            return Err(unknown());
        }
        let component = prefabs::new_component(class).map_err(|_| unknown())?;
        let slot = component.slot_id.clone();
        let at = self.prefab.components.len();
        self.prefab.components.push(component);
        self.set_values(at, step.properties)?;
        if let Some(transform) = step.transform {
            self.set_transform(at, transform)?;
        }
        self.prefab.components[at].enabled = step.enabled.unwrap_or(true);
        if let Some(parent) = step.parent {
            let parent = self.component(&parent)?;
            self.nest(at, Some(parent))?;
        }
        Ok(json!({ "added_component": slot, "class": class }))
    }

    fn set_component(&mut self, step: SetComponent) -> Result<Value, String> {
        let at = self.component(&step.component)?;
        if step.properties.is_empty()
            && step.enabled.is_none()
            && step.parent.is_none()
            && step.transform.is_none()
        {
            return Err("nothing to set: give properties, enabled, parent or transform.".into());
        }
        self.set_values(at, step.properties)?;
        if let Some(transform) = step.transform {
            self.set_transform(at, transform)?;
        }
        if let Some(enabled) = step.enabled {
            self.prefab.components[at].enabled = enabled;
        }
        match step.parent {
            Some(Value::Null) => self.nest(at, None)?,
            Some(Value::String(parent)) => {
                let parent = self.component(&parent)?;
                self.nest(at, Some(parent))?;
            }
            Some(other) => return Err(format!("parent is a component's id, not {other}.")),
            None => {}
        }
        Ok(json!({ "set_component": self.prefab.components[at].slot_id }))
    }

    fn set_values(&mut self, at: usize, values: Map<String, Value>) -> Result<(), String> {
        for (name, value) in values {
            prefabs::check_property(&self.prefab.components[at].class_name, &name, &value)?;
            prefabs::set_component_value(&mut self.prefab.components[at], &name, value);
        }
        Ok(())
    }

    /// The earlier component whose object the component at `at` is on, if
    /// there is one: the heir of a removed host keeps the name and is the
    /// object itself.
    fn host_of(&self, at: usize) -> Option<&PrefabComponent> {
        let host = shares(&self.prefab.components[at])?;
        self.prefab.components[..at]
            .iter()
            .find(|c| c.slot_id == host || shares(c) == Some(host))
    }

    /// Give the component at `at` its own place on the class, or with `null`
    /// take it away. A part that is left out keeps its value.
    fn set_transform(&mut self, at: usize, value: Value) -> Result<(), String> {
        if let Some(host) = self.host_of(at) {
            return Err(format!(
                "this component is on the object of `{}`, so a transform of its own is ignored: \
                 set it on that one.",
                describe(host)
            ));
        }
        // The others on this object hold a copy of its place, which would
        // come back if this one were removed: theirs follows.
        let slot = self.prefab.components[at].slot_id.as_str();
        let copies: Vec<usize> = (at + 1..self.prefab.components.len())
            .filter(|&other| self.host_of(other).is_some_and(|host| host.slot_id == slot))
            .collect();
        if value.is_null() {
            for other in std::iter::once(at).chain(copies) {
                if let Some(data) = self.prefab.components[other].data.as_object_mut() {
                    data.remove(TRANSFORM_KEY);
                }
            }
            return Ok(());
        }
        let component = &mut self.prefab.components[at];
        let shape = "a transform is {position?, rotation?, scale?}, each three numbers";
        // Asked first: serde would also read an array as the three parts.
        if !value.is_object() {
            return Err(format!("{shape}, or null, not {value}."));
        }
        let parts =
            TransformParts::deserialize(&value).map_err(|error| format!("{shape}: {error}."))?;
        if parts.position.is_none() && parts.rotation.is_none() && parts.scale.is_none() {
            return Err(format!("{shape}: give at least one."));
        }
        let mut local = component
            .data
            .get(TRANSFORM_KEY)
            .map(LocalTransform::from_value)
            .unwrap_or_default();
        if let Some(position) = parts.position {
            local.position = position;
        }
        // Stored as `f32`: a number too large for it would be infinite.
        let narrow = |name: &str, values: [f64; 3]| {
            let narrowed = values.map(|v| v as f32);
            narrowed
                .iter()
                .all(|v| v.is_finite())
                .then_some(narrowed)
                .ok_or_else(|| format!("{name} has a number that is too large."))
        };
        if let Some(rotation) = parts.rotation {
            local.rotation = narrow("rotation", rotation)?;
        }
        if let Some(scale) = parts.scale {
            local.scale = narrow("scale", scale)?;
        }
        if !component.data.is_object() {
            component.data = Value::Object(Map::new());
        }
        component.data[TRANSFORM_KEY] = local.to_value();
        for other in copies {
            let data = &mut self.prefab.components[other].data;
            if data.get(TRANSFORM_KEY).is_some() {
                data[TRANSFORM_KEY] = local.to_value();
            }
        }
        Ok(())
    }

    fn move_component(&mut self, step: MoveComponent) -> Result<Value, String> {
        let from = self.component(&step.component)?;
        let count = self.prefab.components.len();
        if step.to >= count {
            return Err(format!(
                "there is no position {}: this class has {count} components, at 0 to {}.",
                step.to,
                count - 1
            ));
        }
        // Who has to stay before whom: the parent, and the host of a shared
        // object. Only what holds now, so a damaged file can still be sorted.
        let components = &self.prefab.components;
        let needs: Vec<(usize, usize)> = (0..count)
            .flat_map(|at| {
                let parent = prefabs::parent_index(&components[at]);
                // With the host removed, the first sharer is the object.
                let host = shares(&components[at]).and_then(|host| {
                    components
                        .iter()
                        .position(|c| c.slot_id == host || shares(c) == Some(host))
                });
                [parent, host]
                    .into_iter()
                    .flatten()
                    .filter(move |&first| first < at)
                    .map(move |first| (first, at))
            })
            .collect();
        let after = |at| prefabs::position_after_move(at, from, step.to);
        if let Some(&(first, then)) = needs
            .iter()
            .find(|&&(first, then)| after(first) > after(then))
        {
            return Err(format!(
                "`{}` would then come before `{}`, which it is under or whose object it \
                 shares: a component comes after that one.",
                describe(&components[then]),
                describe(&components[first])
            ));
        }
        let moved = components[from].slot_id.clone();
        prefabs::move_component(&mut self.prefab, from, step.to);
        Ok(json!({ "moved_component": moved, "to": step.to }))
    }

    fn nest(&mut self, at: usize, parent: Option<usize>) -> Result<(), String> {
        let shared_with_earlier = self.host_of(at).is_some();
        let components = &mut self.prefab.components;
        if parent.is_some() && shared_with_earlier {
            return Err(
                "this component shares the object of another one, so it cannot have a parent \
                 of its own."
                    .into(),
            );
        }
        // Bounded, so that a loop in a damaged file ends.
        let mut above = parent;
        for _ in 0..=components.len() {
            let Some(index) = above else { break };
            if index == at {
                return Err("a component cannot be under itself or its own child.".into());
            }
            above = components.get(index).and_then(prefabs::parent_index);
        }
        // A placed class finds a parent only among the components before.
        if let Some(later) = parent.filter(|&parent| parent > at) {
            return Err(format!(
                "a component can only be under one listed before it: `{}` comes after `{}`.",
                describe(&components[later]),
                describe(&components[at])
            ));
        }
        prefabs::set_parent(&mut components[at], parent);
        Ok(())
    }

    /// A variable by its id, or by its name if one has it.
    fn variable(&self, named: &str) -> Result<usize, String> {
        let variables = &self.variables;
        if let Some(at) = variables.iter().position(|v| v.id == named) {
            return Ok(at);
        }
        let of_name: Vec<usize> = (0..variables.len())
            .filter(|&at| variables[at].name == named)
            .collect();
        match of_name[..] {
            [at] => Ok(at),
            [] => {
                let have: Vec<String> = variables.iter().map(|v| v.name.clone()).collect();
                Err(format!(
                    "there is no variable `{named}`. Variables: [{}].",
                    listed(&have)
                ))
            }
            _ => {
                let ids: Vec<String> = of_name.iter().map(|&at| variables[at].id.clone()).collect();
                Err(format!(
                    "there are several variables named `{named}`: name one by id ({}).",
                    listed(&ids)
                ))
            }
        }
    }

    /// A component of this class, by its id, or by its class if it has one of
    /// that class.
    fn component(&self, named: &str) -> Result<usize, String> {
        let components = &self.prefab.components;
        if let Some(at) = components.iter().position(|c| c.slot_id == named) {
            return Ok(at);
        }
        let of_class: Vec<usize> = (0..components.len())
            .filter(|&at| components[at].class_name == named)
            .collect();
        match of_class[..] {
            [at] => Ok(at),
            [] => {
                let have: Vec<String> = components.iter().map(describe).collect();
                let parent = self
                    .parent_class
                    .as_deref()
                    .map_or_else(String::new, |parent| {
                        format!(
                            " A class takes no components from its parent class (`{parent}`): \
                         open that class to change its components."
                        )
                    });
                Err(format!(
                    "`{named}` is not a component of this class. Components: [{}].{parent}",
                    listed(&have)
                ))
            }
            _ => {
                let ids: Vec<String> = of_class
                    .iter()
                    .map(|&at| components[at].slot_id.clone())
                    .collect();
                Err(format!(
                    "there are several `{named}` components: name one by id ({}).",
                    listed(&ids)
                ))
            }
        }
    }

    /// The uid of a custom event that a changed variable can run.
    fn event(&self, named: &str) -> Result<String, String> {
        let event = self
            .events
            .iter()
            .find(|e| e.uid == named || e.name == named)
            .ok_or_else(|| {
                let have: Vec<String> = self.events.iter().map(|e| e.name.clone()).collect();
                format!(
                    "there is no custom event `{named}`. Custom events: [{}].",
                    listed(&have)
                )
            })?;
        if !event.fields.is_empty() {
            return Err(format!(
                "the event `{}` has fields: a changed variable can only run one without.",
                event.name
            ));
        }
        if !event.runs_on.is_here() {
            return Err(format!(
                "the event `{}` runs on another machine: a changed variable can only run one \
                 that runs here.",
                event.name
            ));
        }
        Ok(event.uid.clone())
    }
}

/// The most names an error lists.
const MAX_NAMED: usize = 30;

/// Names for an error, without growing with the class.
pub(super) fn listed(names: &[String]) -> String {
    let shown = names.len().min(MAX_NAMED);
    let mut list = names[..shown].join(", ");
    if names.len() > shown {
        list.push_str(&format!(", and {} more", names.len() - shown));
    }
    list
}

/// The slot of the component whose object this one goes on.
fn shares(component: &PrefabComponent) -> Option<&str> {
    component.data.get(SAME_OBJECT_KEY).and_then(Value::as_str)
}

fn describe(component: &PrefabComponent) -> String {
    format!("{} {}", component.class_name, component.slot_id)
}

/// A name of a variable, an event or a field: it goes into node types
/// (`get_<name>`) and generated code.
pub(super) fn check_name(what: &str, name: &str) -> Result<(), String> {
    let mut chars = name.chars();
    let starts = chars.next().is_some_and(|c| c.is_alphabetic() || c == '_');
    if !starts || name == "_" || !chars.all(|c| c.is_alphanumeric() || c == '_') {
        return Err(format!(
            "`{name}` is not a valid {what} name: use a letter or `_`, then letters, \
             digits and `_`."
        ));
    }
    Ok(())
}

/// A default as the editor's field holds it: text, and none when empty.
fn default_text(var_type: &str, value: Option<Value>) -> Result<Option<String>, String> {
    let text = match value {
        None => return Ok(None),
        Some(Value::String(text)) => text,
        Some(value @ (Value::Bool(_) | Value::Number(_))) => value.to_string(),
        Some(other) => {
            return Err(format!(
                "a default is text, a number or a switch, not {other}."
            ))
        }
    };
    if text.is_empty() {
        return Ok(None);
    }
    match default_problem(var_type, &text) {
        Some(problem) => Err(problem),
        None => Ok(Some(text)),
    }
}
