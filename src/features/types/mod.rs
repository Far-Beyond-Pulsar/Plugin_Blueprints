//! The structs and enums a game maker defines: their files (`.struct.json`,
//! `.enum.json`), the editor for them, their Add-menu nodes, and reading them
//! for a compile. What a script makes of them is the compiler's
//! (`blueprint_compiler::user_types`).

mod check;
mod contents;
mod editor;
mod nodes;

use std::path::Path;

use blueprint_compiler::user_types::{
    UserTypes, BREAK_PREFIX, MAKE_PREFIX, SWITCH_PREFIX, VALUE_PREFIX,
};
use plugin_editor_api::*;
use serde::de::DeserializeOwned;
use serde_json::json;
use ui_types_common::{EnumAsset, StructAsset};

pub(crate) use contents::registrations as content_registrations;
pub use editor::TypeEditor;
pub use nodes::node_definitions;

pub const STRUCT_SUFFIX: &str = ".struct.json";
pub const ENUM_SUFFIX: &str = ".enum.json";
/// The editor of both file types.
pub const EDITOR_ID: &str = "type-editor";

/// The project's struct and enum assets, as read.
#[derive(Default)]
pub struct TypeAssets {
    pub structs: Vec<StructAsset>,
    pub enums: Vec<EnumAsset>,
    /// Files that could not be read, and why.
    pub problems: Vec<String>,
}

impl TypeAssets {
    /// The types scripts can use, and why the others are not usable.
    pub fn user_types(&self) -> (UserTypes, Vec<String>) {
        let (types, mut problems) = UserTypes::new(&self.structs, &self.enums);
        problems.extend(self.problems.iter().cloned());
        (types, problems)
    }
}

/// `player_stats.struct.json` names its type `player_stats` until the file
/// says otherwise, so that two new files never share a name.
pub(crate) fn name_from_file(path: &Path) -> String {
    let file = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    let stem = file.split('.').next().unwrap_or_default();
    let mut name: String = stem
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    if !name.starts_with(|c: char| c.is_ascii_alphabetic()) {
        name.insert(0, 'T');
    }
    name
}

/// Read one asset. Blocks.
pub(crate) fn read_asset<T: DeserializeOwned>(path: &Path) -> Result<T, String> {
    let bytes = engine_fs::virtual_fs::read_file(path).map_err(|e| e.to_string())?;
    parse_asset(&bytes, path)
}

/// The asset `bytes` hold, as the file at `path`.
pub(crate) fn parse_asset<T: DeserializeOwned>(bytes: &[u8], path: &Path) -> Result<T, String> {
    let mut value: serde_json::Value = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
    if let Some(object) = value.as_object_mut() {
        let unnamed = object
            .get("name")
            .and_then(|n| n.as_str())
            .is_none_or(str::is_empty);
        if unnamed {
            object.insert("name".into(), json!(name_from_file(path)));
        }
    }
    serde_json::from_value(value).map_err(|e| e.to_string())
}

/// Every struct and enum of the project. Walks the project: not for the UI
/// thread.
pub fn load_project_types(project_root: &Path) -> TypeAssets {
    load_types_except(project_root, None)
}

/// [`load_project_types`] without the file at `except`: the other types, for a
/// check of that file's contents.
pub(crate) fn load_types_except(project_root: &Path, except: Option<&Path>) -> TypeAssets {
    let except = except.map(comparable);
    let mut out = TypeAssets::default();
    engine_fs::virtual_fs::mount_project(project_root);
    let manifest = match engine_fs::virtual_fs::manifest(project_root) {
        Ok(manifest) => manifest,
        Err(error) => {
            out.problems
                .push(format!("could not look for structs and enums: {error}"));
            return out;
        }
    };
    let mut files: Vec<String> = manifest
        .into_iter()
        .filter(|entry| !entry.is_dir)
        .map(|entry| entry.path.replace('\\', "/"))
        .filter(|path| path.ends_with(STRUCT_SUFFIX) || path.ends_with(ENUM_SUFFIX))
        .collect();
    files.sort();
    for relative in files {
        let path = project_root.join(&relative);
        if except.as_deref() == Some(comparable(&path).as_str()) {
            continue;
        }
        let read = if relative.ends_with(STRUCT_SUFFIX) {
            read_asset(&path).map(|asset| out.structs.push(asset))
        } else {
            read_asset(&path).map(|asset| out.enums.push(asset))
        };
        if let Err(why) = read {
            out.problems.push(format!("{relative}: {why}"));
        }
    }
    out
}

/// One spelling of a path of this project, to tell whether two name one file.
fn comparable(path: &Path) -> String {
    let path = engine_fs::project_path::strip_verbatim(path.to_path_buf());
    let text = path.to_string_lossy().replace('\\', "/");
    if cfg!(windows) {
        text.to_ascii_lowercase()
    } else {
        text
    }
}

/// Whether compiling `graph` with `variables` needs the project's types read.
pub fn needs_user_types<'a>(
    graph: &graphy::GraphDescription,
    mut variable_types: impl Iterator<Item = &'a str>,
) -> bool {
    variable_types.any(|name| blueprint_compiler::script_type(name).is_none())
        || graph.nodes.values().any(|node| {
            [MAKE_PREFIX, BREAK_PREFIX, VALUE_PREFIX, SWITCH_PREFIX]
                .iter()
                .any(|prefix| node.node_type.starts_with(prefix))
        })
}

/// [`blueprint_compiler::compile`] with the project's structs and enums, read
/// when the class uses any. Also returns what the module took from them, for
/// its source hash: a changed type makes the module stale. Blocks.
pub fn compile_class(
    source: &blueprint_compiler::ClassSource<'_>,
    natives: &plugin_editor_api::NativeRegistry,
    project_root: Option<&Path>,
) -> Result<(pulsar_script_vm::Module, String), Vec<blueprint_compiler::Diagnostic>> {
    let variables = source.variables.iter().map(|v| v.type_name.as_str());
    let (types, problems) = match project_root {
        Some(root) if needs_user_types(source.graph, variables) => {
            load_project_types(root).user_types()
        }
        _ => Default::default(),
    };
    let used = if types.is_empty() {
        String::new()
    } else {
        format!("{types:?}")
    };
    match blueprint_compiler::compile_with_types(source, natives, &types) {
        Ok(module) => Ok((module, used)),
        Err(mut diagnostics) => {
            // Why a type is not usable is the likely reason for the rest.
            diagnostics.extend(problems.into_iter().map(|message| {
                blueprint_compiler::Diagnostic {
                    node: None,
                    message,
                }
            }));
            Err(diagnostics)
        }
    }
}

fn file_type(
    id: &str,
    suffix: &str,
    title: String,
    icon: ui::IconName,
    default_content: serde_json::Value,
    directory: &str,
) -> FileTypeDefinition {
    FileTypeDefinition {
        id: FileTypeId::new(id),
        extension: suffix.trim_start_matches('.').to_owned(),
        display_name: title,
        icon,
        color: gpui::rgb(0x00BCD4).into(),
        structure: FileStructure::Standalone,
        default_content,
        categories: vec!["Types".to_owned()],
        creation_directory: Some(directory.to_owned()),
        cook: plugin_editor_api::file_types::copy_file_for_cook,
    }
}

pub(crate) fn file_types() -> Vec<FileTypeDefinition> {
    vec![
        file_type(
            "struct",
            STRUCT_SUFFIX,
            rust_i18n::t!("Blueprint.Types.StructFile").to_string(),
            ui::IconName::Box,
            json!({
                "schemaVersion": 1,
                "typeKind": "struct",
                "name": "",
                "displayName": "",
                "fields": []
            }),
            "types/structs",
        ),
        file_type(
            "enum",
            ENUM_SUFFIX,
            rust_i18n::t!("Blueprint.Types.EnumFile").to_string(),
            ui::IconName::List,
            json!({
                "schemaVersion": 1,
                "typeKind": "enum",
                "name": "",
                "displayName": "",
                "variants": []
            }),
            "types/enums",
        ),
    ]
}

/// The editor of a type file. Without a project root, the project is the
/// folder above the file that has a `.pulsar` or `Pulsar` folder.
pub(crate) fn open_editor(
    file_path: std::path::PathBuf,
    project_root: Option<std::path::PathBuf>,
    undo: Option<&UndoService>,
    window: &mut gpui::Window,
    cx: &mut gpui::App,
) -> std::sync::Arc<dyn ui::dock::PanelView> {
    use gpui::AppContext as _;
    let project_root =
        project_root.or_else(|| crate::features::class_dirs::project_root_of(&file_path));
    std::sync::Arc::new(cx.new(|cx| {
        let mut editor = TypeEditor::open(file_path, project_root, window, cx);
        if let Some(undo) = undo {
            editor.hand_over(undo, cx);
        }
        editor
    }))
}

pub(crate) fn editor_metadata() -> EditorMetadata {
    EditorMetadata {
        id: EditorId::new(EDITOR_ID),
        display_name: rust_i18n::t!("Blueprint.Types.EditorTitle").to_string(),
        supported_file_types: vec![FileTypeId::new("struct"), FileTypeId::new("enum")],
    }
}
