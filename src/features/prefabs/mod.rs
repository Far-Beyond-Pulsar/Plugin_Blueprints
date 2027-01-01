//! Prefab feature - sidecar prefab authoring integrated into the blueprint editor.

pub mod hierarchy_item;
pub mod panel;

// Re-export commonly used types
pub use hierarchy_item::ComponentDrag;

use crate::editor::graph_canvas_panel::GraphCanvasPanel;
use crate::editor::panel::BlueprintEditorPanel;
use crate::features::undo::class::{EditedValue, Part};
use gpui::Context;
use pulsar_reflection::{REGISTRY, RUNTIME_TYPE_REGISTRY};
use std::path::PathBuf;

/// Component classes the prefab editor never offers: `ClassInstance` marks a
/// placed class in a level and only comes from placing one.
pub fn is_internal_component(class_name: &str) -> bool {
    class_name == "ClassInstance"
}

/// Tell the editor and a running game that the class in `class_dir` was
/// rewritten (#921): the level editor rebuilds its placed instances, a
/// running game reloads its script module. The class id is read in a task,
/// which then publishes.
pub fn publish_class_updated(class_dir: &std::path::Path) {
    let class_dir = class_dir.to_path_buf();
    editor_task_queue::global().submit(
        editor_task_queue::TaskDescription::new(
            "Publish class update",
            "Blueprint",
            editor_task_queue::TaskDuration::Short,
        ),
        move |_| {
            let id = engine_fs::virtual_fs::read_to_string(&class_dir.join(CLASS_META_FILE))
                .ok()
                .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
                .and_then(|meta| {
                    meta.get("class_id")
                        .and_then(|v| v.as_str())
                        .map(str::to_string)
                });
            let mut event =
                plugin_editor_api::AssetUpdated::new(plugin_editor_api::AssetKind::Blueprint)
                    .with_path(class_dir);
            event.id = id;
            plugin_editor_api::publish_asset_updated(event);
            Ok::<(), String>(())
        },
    );
}

/// Class metadata file holding the class GUID (`pulsar_class::ClassMeta`).
pub const CLASS_META_FILE: &str = "class.json";

/// Make sure `class_dir/class.json` carries a class GUID, generating one on
/// the class's first save. Other keys in the file are kept.
pub fn ensure_class_id(class_dir: &std::path::Path) -> Result<String, String> {
    let path = class_dir.join(CLASS_META_FILE);
    let mut meta: serde_json::Map<String, serde_json::Value> =
        engine_fs::virtual_fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
    if let Some(id) = meta
        .get("class_id")
        .and_then(|v| v.as_str())
        .filter(|id| !id.trim().is_empty())
    {
        return Ok(id.to_string());
    }
    let id = uuid::Uuid::new_v4().to_string();
    meta.insert("class_id".into(), serde_json::Value::String(id.clone()));
    let text = serde_json::to_string_pretty(&meta).map_err(|e| e.to_string())?;
    engine_fs::virtual_fs::save_file(&path, text.as_bytes())
        .map_err(|e| rust_i18n::t!("Blueprint.Error.WriteClassJson", e = e).into_owned())?;
    Ok(id)
}

/// The node type of the getter of the prefab's component `index`.
pub(crate) fn component_getter_type(class_name: &str, index: usize) -> String {
    format!("get_component_ref::{class_name}::{index}")
}

/// A getter node for the prefab's component `component_index`, of class
/// `class_name`, held in slot `slot_id`.
pub(crate) fn component_getter_node(
    id: String,
    component_index: usize,
    slot_id: String,
    class_name: &str,
    position: graphy::Position,
) -> graphy::NodeInstance {
    let mut node = graphy::NodeInstance::new(
        id,
        component_getter_type(class_name, component_index),
        position,
    );
    node.outputs
        .push(crate::features::macros::operations::pin_instance(
            "component",
            class_name,
            crate::canvas_profile::datatype_from_str(class_name),
            graphy::PinType::Output,
        ));
    node.set_property("component_index", component_index.to_string());
    node.set_property("component_class", class_name.to_string());
    node.set_property("slot_id", slot_id);
    node
}

/// Why a component of a class cannot be made.
pub(crate) enum NewComponent {
    UnknownClass,
    CreateFailed,
}

/// A component of `class_name` with the class's default values.
pub(crate) fn new_component(
    class_name: &str,
) -> Result<pulsar_class::prefab::PrefabComponent, NewComponent> {
    if !REGISTRY.has_class(class_name) {
        return Err(NewComponent::UnknownClass);
    }
    let instance = REGISTRY
        .create_instance(class_name)
        .ok_or(NewComponent::CreateFailed)?;

    let mut values = serde_json::Map::new();
    for prop in instance.get_properties() {
        let value = (prop.getter)(instance.as_ref());
        // Use runtime type registry for serialization
        let json_value = RUNTIME_TYPE_REGISTRY
            .serialize_json_for_any(value.as_ref())
            .unwrap_or_else(|_| serde_json::json!(null));
        values.insert(prop.name.to_string(), json_value);
    }

    Ok(pulsar_class::prefab::PrefabComponent {
        slot_id: pulsar_class::prefab::new_slot_id(),
        class_name: class_name.to_string(),
        enabled: true,
        data: serde_json::Value::Object(values),
    })
}

/// The properties of `component`: each one's name, type and value (the class's
/// default where none is stored), in the form `check_property` reads. None
/// when the component's class is not available.
pub(crate) fn component_properties(
    component: &pulsar_class::prefab::PrefabComponent,
) -> Option<Vec<(&'static str, &'static str, serde_json::Value)>> {
    let instance = REGISTRY.create_instance(&component.class_name)?;
    let layout = pulsar_class::template::layout(&component.class_name);
    let properties = instance
        .get_properties()
        .into_iter()
        .map(|prop| {
            let value = match layout.value_in(&component.data, prop.name) {
                // Stored as the class serializes it (an enum by name, say).
                Some(stored) => RUNTIME_TYPE_REGISTRY
                    .deserialize_json_for_type(prop.type_info, stored.clone())
                    .ok()
                    .and_then(|typed| {
                        RUNTIME_TYPE_REGISTRY
                            .serialize_json_for_any(typed.as_ref())
                            .ok()
                    })
                    .unwrap_or_else(|| stored.clone()),
                None => RUNTIME_TYPE_REGISTRY
                    .serialize_json_for_any((prop.getter)(instance.as_ref()).as_ref())
                    .unwrap_or(serde_json::Value::Null),
            };
            (prop.name, prop.type_info.type_name, value)
        })
        .collect();
    Some(properties)
}

/// Whether `value` can be written to the property `name` of a `class_name`.
pub(crate) fn check_property(
    class_name: &str,
    name: &str,
    value: &serde_json::Value,
) -> Result<(), String> {
    let instance = REGISTRY
        .create_instance(class_name)
        .ok_or_else(|| format!("the component class `{class_name}` is not available."))?;
    let properties = instance.get_properties();
    let Some(prop) = properties.iter().find(|prop| prop.name == name) else {
        let names: Vec<&str> = properties.iter().map(|prop| prop.name).collect();
        return Err(format!(
            "`{class_name}` has no property `{name}`. Properties: {}.",
            names.join(", ")
        ));
    };
    RUNTIME_TYPE_REGISTRY
        .deserialize_json_for_type(prop.type_info, value.clone())
        .map(drop)
        .map_err(|error| {
            format!(
                "`{value}` is no value of `{class_name}.{name}` ({}): {error}",
                prop.type_info.type_name
            )
        })
}

pub(crate) fn set_component_value(
    component: &mut pulsar_class::prefab::PrefabComponent,
    name: &str,
    value: serde_json::Value,
) {
    pulsar_class::template::layout(&component.class_name).set_value_in(
        &mut component.data,
        name,
        value,
    );
}

/// The position of the component that `component` is under.
pub(crate) fn parent_index(component: &pulsar_class::prefab::PrefabComponent) -> Option<usize> {
    let index = component.data.get(pulsar_class::PARENT_INDEX_KEY)?;
    index.as_u64().map(|index| index as usize)
}

/// Put `component` under the component at `parent`, or under none.
pub(crate) fn set_parent(
    component: &mut pulsar_class::prefab::PrefabComponent,
    parent: Option<usize>,
) {
    if parent.is_some() && component.data.is_null() {
        component.data = serde_json::Value::Object(Default::default());
    }
    if let Some(data) = component.data.as_object_mut() {
        match parent {
            Some(parent) => data.insert(pulsar_class::PARENT_INDEX_KEY.to_owned(), parent.into()),
            None => data.remove(pulsar_class::PARENT_INDEX_KEY),
        };
    }
}

/// Where the component at position `at` is once the one at `from` moved to `to`.
pub(crate) fn position_after_move(at: usize, from: usize, to: usize) -> usize {
    if at == from {
        to
    } else if from < at && at <= to {
        at - 1
    } else if to <= at && at < from {
        at + 1
    } else {
        at
    }
}

/// Move the component at `from` to position `to`. Parents are stored as
/// positions, so they are renumbered.
pub(crate) fn move_component(prefab: &mut pulsar_class::PrefabAsset, from: usize, to: usize) {
    let component = prefab.components.remove(from);
    prefab.components.insert(to, component);
    for component in &mut prefab.components {
        if let Some(parent) = parent_index(component) {
            set_parent(component, Some(position_after_move(parent, from, to)));
        }
    }
}

impl GraphCanvasPanel {
    /// Create a getter node that outputs a runtime reference to a prefab component instance.
    ///
    /// The node carries the component's prefab `slot_id`: the compiler
    /// resolves it to the entity holding that slot on the placed instance
    /// (the root or a generated child), so a second component of the same
    /// class is reachable too.
    pub fn create_component_getter_node(
        &mut self,
        component_index: usize,
        slot_id: String,
        class_name: String,
        position: graphy_render::Vec2,
        cx: &mut Context<Self>,
    ) {
        let node = component_getter_node(
            format!("get_component_node_{}", uuid::Uuid::new_v4()),
            component_index,
            slot_id,
            &class_name,
            graphy::Position::new(f64::from(position.x), f64::from(position.y)),
        );

        self.add_node(node, cx);
    }

    /// Handle dropping a component from the prefab hierarchy onto the graph canvas.
    pub fn finish_dragging_component(
        &mut self,
        drag: ComponentDrag,
        window_pos: gpui::Point<gpui::Pixels>,
        cx: &mut Context<Self>,
    ) {
        let graph_pos = self.canvas.read(cx).window_to_graph(window_pos);

        self.create_component_getter_node(
            drag.component_index,
            drag.slot_id,
            drag.class_name,
            graph_pos,
            cx,
        );
    }
}

impl BlueprintEditorPanel {
    pub fn prefab_file_path(&self) -> Option<PathBuf> {
        self.current_class_path
            .as_ref()
            .map(|p| p.join("prefab.json"))
    }

    /// The prefab sidecar of the class in `class_dir`; `None` without one.
    /// Reads the disk.
    pub(crate) fn read_prefab_sidecar(
        class_dir: &std::path::Path,
    ) -> Result<Option<pulsar_class::prefab::PrefabLoad>, String> {
        let path = class_dir.join("prefab.json");
        if !engine_fs::virtual_fs::exists(&path).unwrap_or(false) {
            return Ok(None);
        }

        // `pulsar_class` owns the model: it runs the record migrations and
        // assigns the component slot ids in memory. Opening a class writes
        // nothing (it may be read-only); the next save writes the migrated
        // form and records the replaced ids (`prefab_slot_aliases`).
        pulsar_class::prefab::PrefabAsset::read_migrated(class_dir).map(Some)
    }

    pub(crate) fn apply_prefab_sidecar(&mut self, load: pulsar_class::prefab::PrefabLoad) {
        self.prefab_asset = load.prefab;
        self.prefab_slot_aliases = load.aliases;
        self.prefab_property_state.clear();
        self.selected_prefab_component = None;
    }

    pub fn add_prefab_component(&mut self, component_type: String, cx: &mut Context<Self>) {
        let class_name = component_type.trim();
        if class_name.is_empty() {
            return;
        }

        let component = match new_component(class_name) {
            Ok(component) => component,
            Err(NewComponent::UnknownClass) => {
                self.compilation_status.message =
                    rust_i18n::t!("Blueprint.Components.UnknownClass", name = class_name)
                        .to_string();
                return;
            }
            Err(NewComponent::CreateFailed) => {
                self.compilation_status.message =
                    rust_i18n::t!("Blueprint.Components.CreateFailed", name = class_name)
                        .to_string();
                return;
            }
        };
        self.edit_components("Blueprint.Undo.AddComponent", None, cx, |prefab| {
            prefab.components.push(component);
        });
        self.selected_prefab_component = Some(self.prefab_asset.components.len().saturating_sub(1));
        self.prefab_property_state.clear();
    }

    pub fn remove_prefab_component(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.prefab_asset.components.len() {
            self.edit_components("Blueprint.Undo.RemoveComponent", None, cx, |prefab| {
                prefab.remove_component(index);
            });
            self.prefab_property_state.clear();
            self.selected_prefab_component = match self.selected_prefab_component {
                Some(selected) if selected == index => None,
                Some(selected) if selected > index => Some(selected - 1),
                other => other,
            };
        }
    }

    pub fn select_prefab_root(&mut self) {
        self.selected_prefab_component = None;
    }

    pub fn select_prefab_component(&mut self, index: usize) {
        if index < self.prefab_asset.components.len() {
            self.selected_prefab_component = Some(index);
        }
    }

    pub fn set_prefab_component_enabled(
        &mut self,
        index: usize,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        let label = if enabled {
            "Blueprint.Undo.EnableComponent"
        } else {
            "Blueprint.Undo.DisableComponent"
        };
        self.edit_components(label, None, cx, |prefab| {
            if let Some(component) = prefab.components.get_mut(index) {
                component.enabled = enabled;
            }
        });
    }

    pub fn update_prefab_component_property(
        &mut self,
        component_index: usize,
        prop_name: &str,
        new_value: serde_json::Value,
        cx: &mut Context<Self>,
    ) {
        let Some(component) = self.prefab_asset.components.get(component_index) else {
            return;
        };
        let value = Some(EditedValue {
            of: (component.slot_id.clone(), prop_name.to_owned()),
            // A switch or a choice that is set back is two edits.
            typed: !new_value.is_boolean() && !new_value.is_string(),
        });
        self.edit_components("Blueprint.Undo.EditComponent", value, cx, |prefab| {
            set_component_value(
                &mut prefab.components[component_index],
                prop_name,
                new_value,
            );
        });
    }

    /// Drop the component at `from` on the one at `to`: under it, or with Alt
    /// in its place; with Shift, out from under its parent.
    pub fn drop_prefab_component(
        &mut self,
        from: usize,
        to: usize,
        keys: &gpui::Modifiers,
        cx: &mut Context<Self>,
    ) {
        let count = self.prefab_asset.components.len();
        if from >= count || to >= count {
            return;
        }
        let reorder = keys.alt && !keys.shift;
        self.edit_components("Blueprint.Undo.ArrangeComponents", None, cx, |prefab| {
            if reorder {
                move_component(prefab, from, to);
            } else {
                set_parent(&mut prefab.components[from], (!keys.shift).then_some(to));
            }
        });
        if reorder {
            // The selection and the property editors are addressed by position.
            self.selected_prefab_component = self
                .selected_prefab_component
                .map(|at| position_after_move(at, from, to));
            self.prefab_property_state.clear();
        }
    }

    /// [`Self::edit_class`] for the components.
    pub(crate) fn edit_components(
        &mut self,
        label: &'static str,
        value: Option<EditedValue>,
        cx: &mut Context<Self>,
        edit: impl FnOnce(&mut pulsar_class::PrefabAsset),
    ) {
        self.edit_class(label, value, &[Part::Components], cx, |panel| {
            edit(&mut panel.prefab_asset)
        });
    }
}
