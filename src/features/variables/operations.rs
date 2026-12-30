//! Variable management operations
//!
//! This module contains all the business logic for variables:
//! - Creating and deleting variables
//! - Loading and saving variables to disk
//! - Creating getter and setter nodes
//! - Drag and drop handling
//! - Type enumeration

use super::types::{ClassVariable, TypeItem, VariableDrag};
use crate::editor::graph_canvas_panel::GraphCanvasPanel;
use crate::editor::panel::BlueprintEditorPanel;
use crate::features::undo::class::{EditedValue, Part};
use gpui::*;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

impl BlueprintEditorPanel {
    /// Start creating a new variable
    pub fn start_creating_variable(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.is_creating_variable = true;

        self.variable_name_input = cx.new(|cx| {
            ui::input::InputState::new(window, cx)
                .placeholder(rust_i18n::t!("Blueprint.Variables.NamePlaceholder").to_string())
        });

        let mut available_types = self.get_available_types();
        available_types.extend(self.user_type_names());
        let type_items: Vec<TypeItem> = available_types
            .into_iter()
            .map(|type_str| TypeItem::new(type_str))
            .collect();

        self.variable_type_dropdown.update(cx, |dropdown, cx| {
            dropdown.set_items(type_items, window, cx);
            dropdown.set_selected_index(Some(ui::IndexPath::default()), window, cx);
        });

        cx.notify();
    }

    /// Cancel variable creation
    pub fn cancel_creating_variable(&mut self, cx: &mut Context<Self>) {
        self.is_creating_variable = false;
        cx.notify();
    }

    /// Complete variable creation
    pub fn complete_creating_variable(&mut self, cx: &mut Context<Self>) {
        let name = self
            .variable_name_input
            .read(cx)
            .text()
            .to_string()
            .trim()
            .to_string();
        let selected_type = self
            .variable_type_dropdown
            .read(cx)
            .selected_value()
            .map(|v| v.to_string())
            .unwrap_or_else(|| "i32".to_string());

        if !name.is_empty() {
            let variable = Self::new_variable(name, selected_type);
            self.add_variable(variable, cx);
        }
        self.is_creating_variable = false;
        cx.notify();
    }

    pub(crate) fn new_variable(name: String, var_type: String) -> ClassVariable {
        ClassVariable {
            id: uuid::Uuid::new_v4().to_string(),
            description: String::new(),
            name,
            var_type,
            default_value: None,
            replicated: Default::default(),
            dont_save: false,
            on_change: None,
        }
    }

    pub(crate) fn add_variable(&mut self, variable: ClassVariable, cx: &mut Context<Self>) {
        self.change_variables("Blueprint.Undo.AddVariable", None, cx, |variables| {
            variables.push(variable)
        });
    }

    /// Change the variable with this id.
    pub fn edit_variable(
        &mut self,
        id: &str,
        edit: impl FnOnce(&mut ClassVariable),
        cx: &mut Context<Self>,
    ) {
        self.change_variables("Blueprint.Undo.EditVariable", None, cx, |variables| {
            if let Some(variable) = variables.iter_mut().find(|v| v.id == id) {
                edit(variable);
            }
        });
    }

    fn change_variables(
        &mut self,
        label: &'static str,
        value: Option<EditedValue>,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut Vec<ClassVariable>),
    ) {
        self.edit_class(label, value, &[Part::Variables], cx, |panel| {
            change(&mut panel.class_variables)
        });
        if let Err(e) = self.save_variables_to_class() {
            tracing::error!("Failed to save variables: {e}");
        }
        cx.notify();
    }

    /// Show the selected variable's default in the field.
    pub(crate) fn sync_variable_default(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let selected = self
            .selected_variable
            .and_then(|index| self.class_variables.get(index));
        let id = selected.map(|variable| variable.id.clone());
        if id == self.variable_default_of {
            return;
        }
        let value = selected
            .and_then(|variable| variable.default_value.clone())
            .unwrap_or_default();
        self.variable_default_of = id;
        self.variable_default_input
            .update(cx, |input, cx| input.set_value(value, window, cx));
    }

    /// An empty field is no default.
    pub(crate) fn set_variable_default(&mut self, text: &str, cx: &mut Context<Self>) {
        let Some(id) = self.variable_default_of.clone() else {
            return;
        };
        let value = (!text.is_empty()).then(|| text.to_owned());
        let changed = |v: &ClassVariable| v.id == id && v.default_value != value;
        if self.class_variables.iter().any(changed) {
            let edited = EditedValue {
                of: (id.clone(), "default_value".to_owned()),
                typed: true,
            };
            let label = "Blueprint.Undo.EditVariable";
            self.change_variables(label, Some(edited), cx, |variables| {
                if let Some(variable) = variables.iter_mut().find(|v| v.id == id) {
                    variable.default_value = value;
                }
            });
        }
    }

    /// Remove a variable
    pub fn remove_variable(&mut self, name: &str, cx: &mut Context<Self>) {
        let selected = self.selected_items();
        self.change_variables("Blueprint.Undo.RemoveVariable", None, cx, |variables| {
            variables.retain(|v| v.name != name)
        });
        self.select_items(selected);
    }

    /// The project's structs and enums, as the Add menu has them.
    fn user_type_names(&self) -> Vec<String> {
        let data = self.profile_data.read().unwrap_or_else(|e| e.into_inner());
        let mut names: Vec<String> = data
            .slow_definitions
            .keys()
            .filter_map(|id| {
                let rest = id
                    .strip_prefix(blueprint_compiler::user_types::BREAK_PREFIX)
                    .or_else(|| id.strip_prefix(blueprint_compiler::user_types::SWITCH_PREFIX))?;
                Some(rest.to_owned())
            })
            .collect();
        names.sort();
        names
    }

    /// Get available types from the blueprint metadata provider
    pub fn get_available_types(&self) -> Vec<String> {
        let mut types: std::collections::HashSet<String> = std::collections::HashSet::new();
        let definitions = crate::core::definitions::NodeDefinitions::load();
        for category in &definitions.categories {
            for node in &category.nodes {
                for pin in &node.inputs {
                    let t = pin.data_type.type_name.as_str();
                    if !t.is_empty() && t != "()" && t != "execution" {
                        types.insert(t.to_string());
                    }
                }
            }
        }
        // A variable holds a value: text is `String`, and no other borrowed
        // type can be one.
        types.retain(|t| !t.starts_with('&') && t != "str");
        let mut result: Vec<String> = types.into_iter().collect();
        result.sort();
        // Ensure common primitive types are always available
        for t in &["bool", "f32", "f64", "i32", "i64", "String"] {
            if !result.contains(&t.to_string()) {
                result.push(t.to_string());
            }
        }
        result
    }

    /// Save variables to vars_save.json
    pub(crate) fn save_variables_to_class(&self) -> Result<(), String> {
        let class_path = self
            .current_class_path
            .as_ref()
            .ok_or_else(|| rust_i18n::t!("Blueprint.Error.NoClass").into_owned())?;

        let mut writes = vars_writes();
        *writes.entry(class_path.clone()).or_default() += 1;
        write_vars_file(class_path, &self.class_variables)
    }
}

/// How many times this process has saved each class's `vars_save.json`. Locked
/// while the file is written, so that a write from an older copy of the
/// variables (a Rust export, in its task) cannot replace a newer one.
static VARS_WRITES: Mutex<BTreeMap<PathBuf, u64>> = Mutex::new(BTreeMap::new());

pub(crate) fn vars_writes() -> MutexGuard<'static, BTreeMap<PathBuf, u64>> {
    VARS_WRITES
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
}

/// The count of saves of `class_path`'s variables, to take with a copy of them.
pub(crate) fn variables_revision(class_path: &Path) -> u64 {
    vars_writes().get(class_path).copied().unwrap_or_default()
}

/// Save the copy of the variables taken at `revision`, unless they have been
/// saved since: the file then holds newer ones.
pub(crate) fn save_variables_unless_saved_since(
    class_path: &Path,
    variables: &[ClassVariable],
    revision: u64,
) -> Result<(), String> {
    let writes = vars_writes();
    if writes.get(class_path).copied().unwrap_or_default() != revision {
        return Ok(());
    }
    write_vars_file(class_path, variables)
}

pub(crate) fn write_vars_file(
    class_path: &Path,
    variables: &[ClassVariable],
) -> Result<(), String> {
    let vars_file = class_path.join("vars_save.json");
    let json = serde_json::to_string_pretty(variables)
        .map_err(|e| rust_i18n::t!("Blueprint.Error.SerializeVariables", e = e).into_owned())?;

    engine_fs::virtual_fs::save_file(&vars_file, json.as_bytes())
        .map_err(|e| rust_i18n::t!("Blueprint.Error.WriteVarsSave", e = e).into_owned())?;

    Ok(())
}

/// Generate vars/mod.rs from `variables`.
pub(crate) fn write_vars_module(
    class_path: &Path,
    variables: &[ClassVariable],
) -> Result<(), String> {
    let vars_dir = class_path.join("vars");
    engine_fs::virtual_fs::create_dir_all(&vars_dir)
        .map_err(|e| rust_i18n::t!("Blueprint.Error.CreateVarsDir", e = e).into_owned())?;

    let mut code = String::new();
    code.push_str("//! Auto-generated variables module\n");
    code.push_str("//! DO NOT EDIT MANUALLY - YOUR CHANGES WILL BE OVERWRITTEN\n\n");

    let sanitized_vars: Vec<(String, String, Option<String>)> = variables
        .iter()
        .map(|v| {
            let rust_type = sanitize_rust_type(&v.var_type).to_string();
            (v.name.clone(), rust_type, v.default_value.clone())
        })
        .collect();

    let needs_refcell = sanitized_vars.iter().any(|(_, t, _)| {
        !matches!(
            t.as_str(),
            "i32"
                | "i64"
                | "u32"
                | "u64"
                | "f32"
                | "f64"
                | "bool"
                | "char"
                | "usize"
                | "isize"
                | "i8"
                | "i16"
                | "u8"
                | "u16"
        )
    });

    code.push_str("use std::cell::Cell;\n");
    if needs_refcell {
        code.push_str("use std::cell::RefCell;\n");
    }
    code.push_str("\n");

    for (name, rust_type, default_value) in &sanitized_vars {
        let default = if let Some(d) = default_value {
            rust_literal(rust_type, d)
        } else {
            match rust_type.as_str() {
                "i32" | "i64" | "u32" | "u64" | "f32" | "f64" | "i8" | "i16" | "u8" | "u16"
                | "usize" | "isize" => "0".to_string(),
                "bool" => "false".to_string(),
                "&str" => "\"\"".to_string(),
                "String" => "String::new()".to_string(),
                _ => "Default::default()".to_string(),
            }
        };

        let use_cell = matches!(
            rust_type.as_str(),
            "i32"
                | "i64"
                | "u32"
                | "u64"
                | "f32"
                | "f64"
                | "bool"
                | "char"
                | "usize"
                | "isize"
                | "i8"
                | "i16"
                | "u8"
                | "u16"
        );

        let cell_type = if use_cell { "Cell" } else { "RefCell" };
        code.push_str(&format!(
            "thread_local! {{\n    pub static {}: {cell_type}::<{rust_type}> = {cell_type}::new({default});\n}}\n\n",
            name.to_uppercase(),
        ));
    }

    let vars_mod_file = vars_dir.join("mod.rs");
    engine_fs::virtual_fs::save_file(&vars_mod_file, code.as_bytes())
        .map_err(|e| rust_i18n::t!("Blueprint.Error.WriteVarsModule", e = e).into_owned())?;

    Ok(())
}

// ── Canvas-side variable operations (drag, node creation) ──────────────────────
impl GraphCanvasPanel {
    /// Finish dragging variable and show Get/Set context menu
    pub fn finish_dragging_variable(&mut self, drop_position: Point<f32>, cx: &mut Context<Self>) {
        if self.dragging_variable.is_some() {
            self.variable_drop_menu_position = Some(drop_position);
            cx.notify();
        }
    }

    /// Cancel dragging variable
    pub fn cancel_dragging_variable(&mut self, cx: &mut Context<Self>) {
        self.dragging_variable = None;
        self.variable_drop_menu_position = None;
        cx.notify();
    }

    /// Create a getter node for a variable at the specified position
    pub fn create_getter_node(
        &mut self,
        var_name: String,
        var_type: String,
        position: graphy_render::Vec2,
        cx: &mut Context<Self>,
    ) {
        use crate::features::macros::operations::pin_instance;
        let mut node = graphy::NodeInstance::new(
            format!("get_{}_node_{}", var_name, uuid::Uuid::new_v4()),
            format!("get_{}", var_name),
            graphy::Position::new(f64::from(position.x), f64::from(position.y)),
        );
        node.outputs.push(pin_instance(
            "value",
            &var_name,
            crate::canvas_profile::datatype_from_str(&var_type),
            graphy::PinType::Output,
        ));
        self.add_node(node, cx);
        self.cancel_dragging_variable(cx);
    }

    /// Create a setter node for a variable at the specified position
    pub fn create_setter_node(
        &mut self,
        var_name: String,
        var_type: String,
        position: graphy_render::Vec2,
        cx: &mut Context<Self>,
    ) {
        use crate::features::macros::operations::pin_instance;
        let mut node = graphy::NodeInstance::new(
            format!("set_{}_node_{}", var_name, uuid::Uuid::new_v4()),
            format!("set_{}", var_name),
            graphy::Position::new(f64::from(position.x), f64::from(position.y)),
        );
        node.inputs.push(pin_instance(
            "exec",
            "",
            graphy::DataType::Exec,
            graphy::PinType::Input,
        ));
        node.inputs.push(pin_instance(
            "value",
            &var_name,
            crate::canvas_profile::datatype_from_str(&var_type),
            graphy::PinType::Input,
        ));
        node.outputs.push(pin_instance(
            "exec_out",
            "",
            graphy::DataType::Exec,
            graphy::PinType::Output,
        ));
        self.add_node(node, cx);
        self.cancel_dragging_variable(cx);
    }

    /// Start dragging a variable
    pub fn start_dragging_variable(
        &mut self,
        var_index: usize,
        var_name: String,
        var_type: String,
        cx: &mut Context<Self>,
    ) {
        self.dragging_variable = Some(VariableDrag {
            var_index,
            var_name,
            var_type,
        });
        cx.notify();
    }
}

/// A default as typed, written as Rust: text is quoted unless it already is.
fn rust_literal(rust_type: &str, value: &str) -> String {
    let quoted = serde_json::from_str::<String>(value).unwrap_or_else(|_| value.to_owned());
    match rust_type {
        "String" => format!("String::from({quoted:?})"),
        "&str" => format!("{quoted:?}"),
        _ => value.to_owned(),
    }
}

/// Sanitize a variable type string, normalising legacy DataType serialization forms
/// to plain Rust type names.
///
/// Old editor versions stored the full `DataType` debug/serde representation in
/// `var_type`. This function extracts just the Rust-compatible type name so that
/// `write_vars_module` always emits valid code.
fn sanitize_rust_type(raw: &str) -> &str {
    let t = raw.trim();

    // Plain primitive or user type — pass through unchanged.
    match t {
        "bool" | "i8" | "i16" | "i32" | "i64" | "u8" | "u16" | "u32" | "u64" | "f32" | "f64"
        | "usize" | "isize" | "char" | "String" | "&str" => return t,
        _ => {}
    }

    // DataType::Number → f64
    if t == "Number" {
        return "f64";
    }
    // DataType::Boolean → bool
    if t == "Boolean" || t == "Bool" {
        return "bool";
    }

    // DataType::Typed(TypeInfo { ... }) or legacy serialized DataType forms.
    // These appear when old code stored the DataType enum's Display/serde output
    // directly as the var_type string.  Fall back to String for any unknown form.
    if t.contains("TypeInfo") || t.starts_with("Typed(") || t.contains("base_type") {
        return "String";
    }

    // Execution / Any → unit (these shouldn't be stored as variable types but be safe)
    if t == "Execution" || t == "Any" {
        return "()";
    }

    // Anything else is assumed to be a valid Rust type name already.
    t
}

#[cfg(test)]
mod default_literal_tests {
    #[test]
    fn a_text_default_is_quoted_once_and_numbers_are_left() {
        assert_eq!(super::rust_literal("String", "hi"), "String::from(\"hi\")");
        assert_eq!(
            super::rust_literal("String", "\"hi\""),
            "String::from(\"hi\")"
        );
        assert_eq!(super::rust_literal("&str", "hi"), "\"hi\"");
        assert_eq!(super::rust_literal("i32", "4"), "4");
    }
}
