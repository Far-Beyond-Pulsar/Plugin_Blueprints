//! A class's defaults changed from outside this editor: values of a placed
//! object were applied to the class in a level, or that was undone
//! (`ScriptLanguage::apply_class_defaults`).
//!
//! The level editor writes the components to `prefab.json`. This writes the
//! variable defaults into the files the Blueprint keeps them in, and gives an
//! open editor of the class the same change, so that its next save does not
//! write the old values back.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use gpui::Context;
use pulsar_class::DefaultsChange;

use crate::editor::panel::BlueprintEditorPanel;
use crate::features::variables::operations::{vars_writes, write_vars_file};
use crate::io::formats;

/// A change to the class in a folder.
type Changed = (PathBuf, DefaultsChange);

/// The open editors of this plugin.
static EDITORS: Mutex<Vec<smol::channel::Sender<Changed>>> = Mutex::new(Vec::new());

/// Write the variable defaults of `change` into the class in `class_dir`, and
/// tell the open editors. Reads and writes files.
pub(crate) fn apply(class_dir: &Path, change: &DefaultsChange) -> Result<(), String> {
    if !change.variables.is_empty() {
        write_variables(class_dir, change)?;
    }
    let mut editors = EDITORS.lock().unwrap_or_else(|p| p.into_inner());
    editors.retain(|editor| {
        editor
            .try_send((class_dir.to_path_buf(), change.clone()))
            .is_ok()
    });
    Ok(())
}

/// The default `value` of `prefab.json` as a variable holds it.
fn as_default(value: Option<&serde_json::Value>) -> Option<String> {
    value.map(|value| match value {
        serde_json::Value::String(text) => text.clone(),
        other => other.to_string(),
    })
}

fn write_variables(class_dir: &Path, change: &DefaultsChange) -> Result<(), String> {
    let graph = class_dir.join(blueprint_compiler::GRAPH_FILE);
    let text = engine_fs::virtual_fs::read_to_string(&graph)
        .map_err(|e| format!("{}: {e}", graph.display()))?;
    let mut asset =
        formats::deserialize_blueprint(&text).map_err(|e| format!("{}: {e}", graph.display()))?;
    for changed in &change.variables {
        let variable = asset
            .variables
            .iter_mut()
            .find(|variable| variable.name == changed.name)
            .ok_or_else(|| format!("The class has no variable `{}`", changed.name))?;
        variable.default_value = as_default(changed.to.as_ref());
    }
    let content = formats::serialize_blueprint_with_header(&asset)?;
    engine_fs::virtual_fs::write_file(&graph, content.as_bytes())
        .map_err(|e| format!("{}: {e}", graph.display()))?;

    // The copy the variables are saved in as they are edited.
    let vars = class_dir.join("vars_save.json");
    let Ok(text) = engine_fs::virtual_fs::read_to_string(&vars) else {
        return Ok(());
    };
    let mut variables: Vec<crate::features::variables::ClassVariable> =
        serde_json::from_str(&text).map_err(|e| format!("{}: {e}", vars.display()))?;
    for changed in &change.variables {
        if let Some(variable) = variables.iter_mut().find(|v| v.name == changed.name) {
            variable.default_value = as_default(changed.to.as_ref());
        }
    }
    let mut writes = vars_writes();
    *writes.entry(class_dir.to_path_buf()).or_default() += 1;
    write_vars_file(class_dir, &variables)
}

impl BlueprintEditorPanel {
    /// Follow changes made to this editor's class from a level, for as long
    /// as the editor lives.
    pub(crate) fn watch_class_defaults(cx: &mut Context<Self>) {
        let (sender, changes) = smol::channel::unbounded::<Changed>();
        EDITORS
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(sender);
        cx.spawn(async move |this, cx| {
            while let Ok((class_dir, change)) = changes.recv().await {
                let alive = this.update(cx, |editor, cx| {
                    editor.take_class_defaults(&class_dir, &change, cx);
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    /// Take over `change`, if it is of the class open here. What was edited
    /// here and not saved yet stays. It is no step of this editor's undo: the
    /// level's undo takes it back.
    fn take_class_defaults(
        &mut self,
        class_dir: &Path,
        change: &DefaultsChange,
        cx: &mut Context<Self>,
    ) {
        use plugin_editor_api::undo::DocumentId;
        let open = self.current_class_path.as_deref().map(DocumentId::for_path);
        if open != Some(DocumentId::for_path(class_dir)) {
            return;
        }
        if let Err(reason) = change.apply_to_components(&mut self.prefab_asset.components) {
            tracing::warn!("The open class keeps its own components: {reason}");
        }
        for changed in &change.variables {
            if let Some(variable) = self
                .class_variables
                .iter_mut()
                .find(|variable| variable.name == changed.name)
            {
                variable.default_value = as_default(changed.to.as_ref());
            }
        }
        // Rows and fields are made again from what they show.
        self.variable_default_of = None;
        self.prefab_property_state.clear();
        self.selected_prefab_component = self
            .selected_prefab_component
            .filter(|&index| index < self.prefab_asset.components.len());
        self.refresh_catalog(cx);
        cx.notify();
    }
}
