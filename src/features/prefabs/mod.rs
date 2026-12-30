//! Prefab feature - sidecar prefab authoring integrated into the blueprint editor.

pub mod hierarchy_item;
pub mod history;
pub mod panel;

// Re-export commonly used types
pub use hierarchy_item::ComponentDrag;

use crate::editor::graph_canvas_panel::GraphCanvasPanel;
use crate::editor::panel::BlueprintEditorPanel;
use crate::features::prefabs::history::ComponentEdit;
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
    engine_fs::virtual_fs::write_file(&path, text.as_bytes())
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
        plugin_editor_api::undo::lock(&self.component_history).clear();
        self.prefab_property_state.clear();
        self.selected_prefab_component = None;
    }

    pub fn add_prefab_component(&mut self, component_type: String, cx: &gpui::App) {
        let class_name = component_type.trim();
        if class_name.is_empty() {
            return;
        }

        if !REGISTRY.has_class(class_name) {
            self.compilation_status.message =
                rust_i18n::t!("Blueprint.Components.UnknownClass", name = class_name).to_string();
            return;
        }

        let Some(instance) = REGISTRY.create_instance(class_name) else {
            self.compilation_status.message =
                rust_i18n::t!("Blueprint.Components.CreateFailed", name = class_name).to_string();
            return;
        };

        let mut values = serde_json::Map::new();
        for prop in instance.get_properties() {
            let value = (prop.getter)(instance.as_ref());
            // Use runtime type registry for serialization
            let json_value = RUNTIME_TYPE_REGISTRY
                .serialize_json_for_any(value.as_ref())
                .unwrap_or_else(|_| serde_json::json!(null));
            values.insert(prop.name.to_string(), json_value);
        }

        let component = pulsar_class::prefab::PrefabComponent {
            slot_id: pulsar_class::prefab::new_slot_id(),
            class_name: class_name.to_string(),
            enabled: true,
            data: serde_json::Value::Object(values),
        };
        self.edit_components("Blueprint.Undo.AddComponent", None, cx, |prefab| {
            prefab.components.push(component);
        });
        self.selected_prefab_component = Some(self.prefab_asset.components.len().saturating_sub(1));
        self.prefab_property_state.clear();
    }

    pub fn remove_prefab_component(&mut self, index: usize, cx: &gpui::App) {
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

    pub fn set_prefab_component_enabled(&mut self, index: usize, enabled: bool, cx: &gpui::App) {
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
        cx: &gpui::App,
    ) {
        let Some(component) = self.prefab_asset.components.get(component_index) else {
            return;
        };
        let value = Some((component.slot_id.clone(), prop_name.to_owned()));
        self.edit_components("Blueprint.Undo.EditComponent", value, cx, |prefab| {
            let component = &mut prefab.components[component_index];
            pulsar_class::template::layout(&component.class_name).set_value_in(
                &mut component.data,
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
        cx: &gpui::App,
    ) {
        let count = self.prefab_asset.components.len();
        if from >= count || to >= count {
            return;
        }
        self.edit_components("Blueprint.Undo.ArrangeComponents", None, cx, |prefab| {
            let components = &mut prefab.components;
            if keys.alt && !keys.shift {
                let component = components.remove(from);
                components.insert(to, component);
            } else if let Some(data) = components[from].data.as_object_mut() {
                if keys.shift {
                    data.remove(pulsar_class::PARENT_INDEX_KEY);
                } else {
                    data.insert(pulsar_class::PARENT_INDEX_KEY.to_owned(), to.into());
                }
            }
        });
    }

    /// Change the class's components with `edit`, as one step that Undo takes
    /// back. `label` is a key of the locale files; `value` the slot and the
    /// property set, so that a drag of one value is one step. What was undone
    /// before, in the graphs too, can no longer be made again.
    pub(crate) fn edit_components(
        &mut self,
        label: &'static str,
        value: Option<(String, String)>,
        cx: &gpui::App,
        edit: impl FnOnce(&mut pulsar_class::PrefabAsset),
    ) {
        let before = self.prefab_asset.components.clone();
        edit(&mut self.prefab_asset);
        let after = &self.prefab_asset.components;
        if let Some(edit) = ComponentEdit::between(label, value, &before, after) {
            plugin_editor_api::undo::lock(&self.component_history).push(edit);
            for (_, canvas) in &self.graph_panels {
                plugin_editor_api::undo::lock(&canvas.read(cx).history).forget_redo();
            }
            self.is_dirty = true;
        }
    }

    /// Takes the last edit of the components back, or makes it again.
    pub(crate) fn step_components(&mut self, forward: bool, cx: &mut Context<Self>) {
        let selected = self
            .selected_prefab_component
            .and_then(|index| self.prefab_asset.components.get(index))
            .map(|component| component.slot_id.clone());
        let history = self.component_history.clone();
        let mut history = plugin_editor_api::undo::lock(&history);
        let components = &mut self.prefab_asset.components;
        let stepped = if forward {
            history.redo(|edit| edit.step(components, true))
        } else {
            history.undo(|edit| edit.step(components, false))
        };
        if stepped.is_none() {
            cx.notify();
            return;
        }
        // Rows and property editors are addressed by position.
        self.selected_prefab_component =
            selected.and_then(|slot| components.iter().position(|c| c.slot_id == slot));
        self.prefab_property_state.clear();
        self.is_dirty = true;
        self.refresh_catalog(cx);
        cx.notify();
    }
}
