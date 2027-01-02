//! The form that edits a `.struct.json` (fields with their types and
//! defaults) or an `.enum.json` (variants). A field keeps its slot and a
//! variant its number through renames and reordering, so that saved values
//! stay with them.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use blueprint_compiler::user_types::UserTypes;
use gpui::{prelude::*, *};
use plugin_editor_api::{DocumentId, OpenContents, OpenContentsState, UndoService};
use rust_i18n::t;
use ui::{
    button::{Button, ButtonVariants},
    dock::{Panel, PanelEvent, PanelState},
    dropdown::{Dropdown, DropdownEvent, DropdownState},
    input::{InputEvent, InputState, TextInput},
    v_flex, ActiveTheme, Disableable, IconName, IndexPath, Sizable,
};
use ui_common::document_io::Seen;
use ui_common::{chrome, document_io, tokens};
use ui_types_common::{
    EnumAsset, EnumVariant, StructAsset, StructField, TypeKind, TypeRef, VariantPayload, Visibility,
};

use super::check::{
    check_enum, check_struct, next_free, type_name, Refusal, Why, NEXT_SLOT, NEXT_VALUE,
    SCHEMA_VERSION,
};
use super::{load_project_types, load_types_except, parse_asset, read_asset, ENUM_SUFFIX};

/// The types every project has; its own structs and enums follow them.
const BUILTIN_TYPES: [&str; 6] = ["bool", "i64", "f64", "String", "Entity", "Vec3"];

type TypeDropdown = Entity<DropdownState<Vec<SharedString>>>;

/// One field of a struct, or one variant of an enum.
struct Row {
    /// Stable while the editor is open, for element ids.
    id: u64,
    name: Entity<InputState>,
    /// Structs only.
    field_type: Option<TypeDropdown>,
    default: Entity<InputState>,
    /// The field's slot, or the variant's number.
    number: i64,
    /// Kept as the file had them: the form does not show them.
    doc: Option<String>,
    visibility: Visibility,
}

/// A [`Row`] as text.
#[derive(Default)]
struct RowData {
    name: String,
    /// Structs only.
    field_type: String,
    default: String,
    number: i64,
    doc: Option<String>,
    visibility: Visibility,
}

/// What is saved, and the other types a field can have.
struct Document {
    kind: TypeKind,
    name: String,
    description: Option<String>,
    meta: serde_json::Value,
    visibility: Visibility,
    rows: Vec<RowData>,
    types: Vec<String>,
    /// What field defaults are checked against.
    user_types: UserTypes,
}

pub struct TypeEditor {
    file_path: PathBuf,
    focus_handle: FocusHandle,
    kind: TypeKind,
    name: Entity<InputState>,
    description: Option<String>,
    meta: serde_json::Value,
    visibility: Visibility,
    rows: Vec<Row>,
    types: Vec<String>,
    user_types: UserTypes,
    project_root: Option<PathBuf>,
    next_row: u64,
    dirty: bool,
    load_error: Option<String>,
    save_error: Option<String>,
    /// The file being read. Nothing can be typed or saved until it is.
    loading: Option<Task<()>>,
    /// What the file held when it was last read or written here.
    seen: Seen,
    me: WeakEntity<Self>,
    /// Counts changes, to tell whether any were made while a save ran.
    edits: u64,
    /// Edits the person made that are not saved. This editor has no undo, so a
    /// tool does not replace over them.
    typed: bool,
    /// The window it was last drawn in, which new inputs are made in.
    window: AnyWindowHandle,
    /// This editor as tools reach it, once handed over ([`Self::hand_over`]).
    open: Option<Arc<dyn OpenContents>>,
    /// The types being read again after a tool's replacement.
    types_read: Option<Task<()>>,
}

impl TypeEditor {
    pub fn open(
        file_path: PathBuf,
        project_root: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let kind = kind_of(&file_path);
        let mut editor = Self {
            file_path: file_path.clone(),
            focus_handle: cx.focus_handle(),
            kind,
            name: input("", "Blueprint.Types.Name", window, cx),
            description: None,
            meta: serde_json::Value::Null,
            visibility: Visibility::Public,
            rows: Vec::new(),
            types: Vec::new(),
            user_types: UserTypes::default(),
            project_root: project_root.clone(),
            next_row: 0,
            dirty: false,
            load_error: None,
            save_error: None,
            loading: None,
            seen: Seen::default(),
            me: cx.weak_entity(),
            edits: 0,
            typed: false,
            window: window.window_handle(),
            open: None,
            types_read: None,
        };
        let seen = editor.seen.clone();
        editor.loading = Some(document_io::read_in(
            window,
            cx,
            &file_path,
            move |path| {
                seen.note_file(path);
                read_document(path, project_root.as_deref())
            },
            |editor, read, window, cx| editor.loaded(read, window, cx),
        ));
        editor
    }

    fn loaded(
        &mut self,
        read: Result<Document, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.loading = None;
        match read {
            Ok(document) => self.show(document, window, cx),
            Err(error) => self.load_error = Some(error),
        }
        cx.notify();
    }

    /// Put `document` in the form.
    fn show(&mut self, document: Document, window: &mut Window, cx: &mut Context<Self>) {
        let focused = self.focus_handle.contains_focused(window, cx);
        self.name = input(&document.name, "Blueprint.Types.Name", window, cx);
        self.description = document.description;
        self.meta = document.meta;
        self.visibility = document.visibility;
        self.types = document.types;
        self.user_types = document.user_types;
        self.rows.clear();
        for row in document.rows {
            self.push_row(row, window, cx);
        }
        // The input that had the keys may be gone.
        if focused {
            self.focus_handle.focus(window, cx);
        }
    }

    fn push_row(&mut self, data: RowData, window: &mut Window, cx: &mut Context<Self>) {
        let field_type = data.field_type.as_str();
        let field_type = (self.kind == TypeKind::Struct).then(|| {
            let mut items: Vec<SharedString> =
                self.types.iter().map(|t| t.clone().into()).collect();
            // A type written by hand, or one that is gone, is kept as it is.
            let selected = items
                .iter()
                .position(|t| t.as_ref() == field_type)
                .unwrap_or_else(|| {
                    items.push(field_type.to_owned().into());
                    items.len() - 1
                });
            let dropdown = cx.new(|cx| {
                DropdownState::new(items, Some(IndexPath::default().row(selected)), window, cx)
            });
            cx.subscribe(
                &dropdown,
                |this, _, _: &DropdownEvent<Vec<SharedString>>, cx| this.changed(cx),
            )
            .detach();
            dropdown
        });
        let id = self.next_row;
        self.next_row += 1;
        self.rows.push(Row {
            id,
            name: input(&data.name, "Blueprint.Types.Name", window, cx),
            field_type,
            default: input(&data.default, "Blueprint.Types.Default", window, cx),
            number: data.number,
            doc: data.doc,
            visibility: data.visibility,
        });
    }

    fn counter(&self) -> &'static str {
        if self.kind == TypeKind::Struct {
            NEXT_SLOT
        } else {
            NEXT_VALUE
        }
    }

    /// Note in `meta` that no number below `next` is free.
    fn use_numbers_below(&mut self, next: i64) {
        let counter = self.counter();
        if !self.meta.is_object() {
            self.meta = serde_json::Value::Object(Default::default());
        }
        self.meta[counter] = serde_json::json!(next);
    }

    /// The next slot or number: never one a removed row had.
    fn next_number(&mut self) -> i64 {
        let used = self.rows.iter().map(|r| r.number);
        let next = next_free(used, &self.meta, self.counter());
        self.use_numbers_below(next + 1);
        next
    }

    fn add_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let number = self.next_number();
        let field_type = self.types.get(1).cloned().unwrap_or_default();
        let row = RowData {
            field_type,
            number,
            ..Default::default()
        };
        self.push_row(row, window, cx);
        self.changed(cx);
    }

    fn remove_row(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        // Its number stays used, also when it was the last one.
        let used = self.rows.iter().map(|r| r.number);
        let next = next_free(used, &self.meta, self.counter());
        self.use_numbers_below(next);
        self.rows.retain(|row| row.id != id);
        self.focus_handle.focus(window, cx);
        self.changed(cx);
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        self.edits += 1;
        self.dirty = true;
        self.typed = true;
        self.save_error = None;
        cx.notify();
    }

    fn document(&self, cx: &App) -> Document {
        let text = |input: &Entity<InputState>| input.read(cx).value().trim().to_string();
        Document {
            kind: self.kind,
            name: text(&self.name),
            description: self.description.clone(),
            meta: self.meta.clone(),
            visibility: self.visibility,
            rows: self
                .rows
                .iter()
                .map(|row| {
                    let field_type = row
                        .field_type
                        .as_ref()
                        .and_then(|d| d.read(cx).selected_value())
                        .map(|t| t.to_string())
                        .unwrap_or_default();
                    RowData {
                        name: text(&row.name),
                        field_type,
                        default: text(&row.default),
                        number: row.number,
                        doc: row.doc.clone(),
                        visibility: row.visibility,
                    }
                })
                .collect(),
            types: Vec::new(),
            user_types: UserTypes::default(),
        }
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        // How it went is in the banner.
        drop(self.save_then(false, cx));
    }

    /// With `keep_theirs`, a file someone else wrote since it was read is not
    /// replaced.
    fn save_then(&mut self, keep_theirs: bool, cx: &mut Context<Self>) -> Task<Result<(), String>> {
        if self.loading.is_some() || self.load_error.is_some() {
            let why = self.load_error.clone();
            return Task::ready(Err(why.unwrap_or_else(|| "nothing can be saved".to_owned())));
        }
        let document = self.document(cx);
        let project_root = self.project_root.clone();
        let seen = self.seen.clone();
        let edits = self.edits;
        document_io::write_then(
            cx,
            self.file_path.clone(),
            move |path| {
                if keep_theirs {
                    // Nothing is being written that the file could hold.
                    seen.check(path, &[])?;
                }
                write_document(path, document, project_root.as_deref())?;
                seen.note_file(path);
                Ok(())
            },
            move |editor, result, cx| {
                match result {
                    // What was typed meanwhile is not in the file.
                    Ok(()) => {
                        editor.dirty = editor.edits != edits;
                        editor.typed &= editor.dirty;
                    }
                    Err(error) => editor.save_error = Some(error.clone()),
                }
                cx.notify();
            },
        )
    }

    /// Hand this editor to tools ([`UndoService::register_contents`]). It has
    /// no undo, so it adopts no history.
    pub(crate) fn hand_over(&mut self, service: &UndoService, cx: &mut Context<Self>) {
        let open = self.open.get_or_insert_with(|| {
            Arc::new(Handle {
                editor: cx.weak_entity(),
            })
        });
        service.register_contents(&DocumentId::for_path(&self.file_path), open);
    }

    /// The text a save would write.
    fn contents(&self, cx: &App) -> Result<String, String> {
        if self.loading.is_some() {
            return Err("the editor is still reading the file; try again".to_owned());
        }
        if let Some(error) = &self.load_error {
            return Err(format!("the editor could not read the file: {error}"));
        }
        let document = self.document(cx);
        match document.kind {
            TypeKind::Enum => serde_json::to_string_pretty(&enum_asset(document)),
            _ => serde_json::to_string_pretty(&struct_asset(document)),
        }
        .map_err(|error| error.to_string())
    }

    /// Put `contents` in place of the form's, unsaved, if it still holds
    /// `expected` and nothing of the person's would be lost.
    fn replace_contents(
        &mut self,
        expected: &str,
        contents: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if self.contents(cx)? != expected {
            return Err("the file has changed in its editor since it was read".to_owned());
        }
        if self.typed {
            return Err(
                "the file has unsaved changes in its editor, which has no undo: ask the person to save it or close it, then read it again"
                    .to_owned(),
            );
        }
        let bytes = contents.as_bytes();
        let types = self.types.clone();
        let user_types = self.user_types.clone();
        let document = match self.kind {
            TypeKind::Enum => shown_enum(parse_asset(bytes, &self.file_path)?, types, user_types)?,
            _ => shown_struct(parse_asset(bytes, &self.file_path)?, types, user_types),
        };
        self.show(document, window, cx);
        self.dirty = true;
        // A save that is still writing holds the contents from before.
        self.edits += 1;
        self.save_error = None;
        self.read_types_again(window, cx);
        cx.notify();
        Ok(())
    }

    /// The new contents may name a type made since the tab opened, which the
    /// form's check of the defaults has to know.
    fn read_types_again(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let project_root = self.project_root.clone();
        self.types_read = Some(document_io::read_in(
            window,
            cx,
            &self.file_path,
            move |_| project_types(project_root.as_deref()),
            |editor, (mut types, user_types), _, cx| {
                let own = editor.name.read(cx).value().to_string();
                types.retain(|name| *name != own);
                editor.types = types;
                editor.user_types = user_types;
                cx.notify();
            },
        ));
    }
}

/// A type editor handed to tools.
struct Handle {
    editor: WeakEntity<TypeEditor>,
}

impl OpenContents for Handle {
    fn state(&self, cx: &mut App) -> Result<OpenContentsState, String> {
        let editor = self.editor.upgrade().ok_or("the editor has closed")?;
        let editor = editor.read(cx);
        Ok(OpenContentsState {
            text: editor.contents(cx)?,
            unsaved: editor.dirty,
            cannot_undo: true,
        })
    }

    fn replace(&self, expected: &str, contents: &str, cx: &mut App) -> Result<(), String> {
        let editor = self.editor.upgrade().ok_or("the editor has closed")?;
        let window = editor.read(cx).window;
        window
            .update(cx, |_, window, cx| {
                editor.update(cx, |editor, cx| {
                    editor.replace_contents(expected, contents, window, cx)
                })
            })
            .map_err(|_| "show the editor's tab, then try again".to_owned())?
    }
}

fn kind_of(path: &Path) -> TypeKind {
    if path.to_string_lossy().ends_with(ENUM_SUFFIX) {
        TypeKind::Enum
    } else {
        TypeKind::Struct
    }
}

fn input(
    value: &str,
    placeholder: &str,
    window: &mut Window,
    cx: &mut Context<TypeEditor>,
) -> Entity<InputState> {
    let placeholder = t!(placeholder).to_string();
    let value = value.to_owned();
    let input = cx.new(|cx| {
        InputState::new(window, cx)
            .default_value(value)
            .placeholder(placeholder)
    });
    cx.subscribe(&input, |this, _, event: &InputEvent, cx| {
        if matches!(event, InputEvent::Change) {
            this.changed(cx);
        }
    })
    .detach();
    input
}

/// The types a field can have here, and what the defaults are checked against.
/// Blocks.
fn project_types(project_root: Option<&Path>) -> (Vec<String>, UserTypes) {
    let mut types: Vec<String> = BUILTIN_TYPES.map(str::to_owned).to_vec();
    let mut user_types = UserTypes::default();
    if let Some(root) = project_root {
        let assets = load_project_types(root);
        types.extend(assets.structs.iter().map(|s| s.name.clone()));
        types.extend(assets.enums.iter().map(|e| e.name.clone()));
        user_types = assets.user_types().0;
    }
    (types, user_types)
}

/// Blocks.
fn read_document(path: &Path, project_root: Option<&Path>) -> Result<Document, String> {
    let (types, user_types) = project_types(project_root);
    if kind_of(path) == TypeKind::Enum {
        shown_enum(read_asset(path)?, types, user_types)
    } else {
        Ok(shown_struct(read_asset(path)?, types, user_types))
    }
}

/// An enum as the form shows it.
fn shown_enum(
    asset: EnumAsset,
    types: Vec<String>,
    user_types: UserTypes,
) -> Result<Document, String> {
    if asset
        .variants
        .iter()
        .any(|v| !matches!(v.payload, VariantPayload::Unit))
    {
        return Err(t!("Blueprint.Types.Payloads").to_string());
    }
    Ok(Document {
        kind: TypeKind::Enum,
        rows: asset
            .variants
            .into_iter()
            .enumerate()
            .map(|(at, v)| RowData {
                name: v.name,
                number: v.value.unwrap_or(at as i64),
                doc: v.doc,
                ..Default::default()
            })
            .collect(),
        name: asset.name,
        description: asset.description,
        meta: asset.meta,
        visibility: asset.visibility,
        types,
        user_types,
    })
}

/// A struct as the form shows it. It is not offered as its own fields' type.
fn shown_struct(asset: StructAsset, mut types: Vec<String>, user_types: UserTypes) -> Document {
    types.retain(|name| *name != asset.name);
    Document {
        kind: TypeKind::Struct,
        rows: asset
            .fields
            .into_iter()
            .enumerate()
            .map(|(at, f)| RowData {
                field_type: type_name(&f.type_ref).to_owned(),
                default: match f.default {
                    None => String::new(),
                    Some(serde_json::Value::String(s)) => s,
                    Some(other) => other.to_string(),
                },
                number: f.slot.map_or(at as i64, i64::from),
                name: f.name,
                doc: f.doc,
                visibility: f.visibility,
            })
            .collect(),
        name: asset.name,
        description: asset.description,
        meta: asset.meta,
        visibility: asset.visibility,
        types,
        user_types,
    }
}

/// The enum a save writes.
fn enum_asset(document: Document) -> EnumAsset {
    EnumAsset {
        schema_version: SCHEMA_VERSION as u32,
        type_kind: TypeKind::Enum,
        display_name: document.name.clone(),
        name: document.name,
        description: document.description,
        variants: document
            .rows
            .into_iter()
            .map(|row| EnumVariant {
                name: row.name,
                value: Some(row.number),
                payload: VariantPayload::Unit,
                doc: row.doc,
            })
            .collect(),
        visibility: document.visibility,
        meta: document.meta,
    }
}

/// The struct a save writes.
fn struct_asset(document: Document) -> StructAsset {
    StructAsset {
        schema_version: SCHEMA_VERSION as u32,
        type_kind: TypeKind::Struct,
        display_name: document.name.clone(),
        name: document.name,
        description: document.description,
        fields: document
            .rows
            .into_iter()
            .map(|row| StructField {
                name: row.name,
                type_ref: if ui_types_common::PRIMITIVES.contains(&row.field_type.as_str()) {
                    TypeRef::primitive(row.field_type)
                } else {
                    TypeRef::path(row.field_type)
                },
                visibility: row.visibility,
                doc: row.doc,
                default: (!row.default.is_empty()).then(|| serde_json::Value::String(row.default)),
                slot: u32::try_from(row.number).ok(),
            })
            .collect(),
        visibility: document.visibility,
        meta: document.meta,
    }
}

/// Why a field's default does not fit its type, as the form shows it.
fn default_problem(types: &UserTypes, field_type: &str, default: &str) -> Option<String> {
    if default.is_empty() {
        return None;
    }
    let default = serde_json::Value::String(default.to_owned());
    types.check_default(field_type, &default).err()
}

/// Why contents are refused, as the form says it.
fn shown_refusal(refusal: Refusal, document_rows: &[String]) -> String {
    // The row the refusal names: `fields[2].default` is the third.
    let row = refusal
        .at
        .split_once('[')
        .and_then(|(_, rest)| rest.split_once(']'))
        .and_then(|(index, _)| index.parse::<usize>().ok())
        .and_then(|index| document_rows.get(index))
        .map_or("", String::as_str);
    match refusal.why {
        Why::BadName(name) => t!("Blueprint.Types.BadName", name = name),
        Why::EngineType(name) => t!("Blueprint.Types.Taken", name = name),
        Why::NameInUse(name) => t!("Blueprint.Types.NameInUse", name = name),
        Why::Twice(name) => t!("Blueprint.Types.Twice", name = name),
        Why::NumberTwice(number) => t!("Blueprint.Types.NumberTwice", number = number),
        Why::NoSuchType(name) => t!("Blueprint.Types.NoSuchType", name = name),
        Why::HoldsItself(chain) => t!("Blueprint.Types.HoldsItself", chain = chain),
        Why::BadDefault { name, why } => {
            t!("Blueprint.Types.BadDefault", name = name, why = why)
        }
        Why::ReservedVariant => t!("Blueprint.Types.ReservedVariant"),
        Why::Payload => t!("Blueprint.Types.Payloads"),
        // Only a caller that chooses numbers gets this; the form does not.
        Why::Number(why) => return format!("{row}: {why}"),
    }
    .to_string()
}

/// Check the form and write the file. Blocks.
fn write_document(
    path: &Path,
    document: Document,
    project_root: Option<&Path>,
) -> Result<(), String> {
    engine_fs::format_version::check_replaced_json(path, "schemaVersion", SCHEMA_VERSION)
        .map_err(|error| error.to_string())?;
    // Read again: another type may have changed since this one was opened.
    let others = project_root
        .map(|root| load_types_except(root, Some(path)))
        .unwrap_or_default();
    let rows: Vec<String> = document.rows.iter().map(|row| row.name.clone()).collect();
    let refused = |refusal| shown_refusal(refusal, &rows);
    let bytes = match document.kind {
        TypeKind::Enum => {
            let asset = enum_asset(document);
            let before = read_asset(path).ok();
            check_enum(&asset, before.as_ref(), &others).map_err(refused)?;
            serde_json::to_vec_pretty(&asset)
        }
        _ => {
            let asset = struct_asset(document);
            let before = read_asset(path).ok();
            check_struct(&asset, before.as_ref(), &others).map_err(refused)?;
            serde_json::to_vec_pretty(&asset)
        }
    }
    .map_err(|e| e.to_string())?;
    engine_fs::virtual_fs::save_file(path, &bytes).map_err(|e| e.to_string())
}

impl EventEmitter<PanelEvent> for TypeEditor {}

impl Focusable for TypeEditor {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Panel for TypeEditor {
    fn panel_name(&self) -> &'static str {
        "type-editor"
    }

    fn panel_file_path(&self, _cx: &App) -> Option<PathBuf> {
        Some(self.file_path.clone())
    }

    fn tab_unsaved(&self, _cx: &App) -> bool {
        self.dirty
    }

    fn can_save_tab(&self, _cx: &App) -> bool {
        self.loading.is_none() && self.load_error.is_none()
    }

    fn save_tab(&mut self, _: &mut Window, cx: &mut App) -> ui::dock::SaveTab {
        document_io::save_later(self.me.clone(), cx, |editor, cx| editor.save_then(true, cx))
    }

    fn title(&self, _window: &Window, _cx: &App) -> AnyElement {
        self.file_path
            .file_name()
            .and_then(|name| name.to_str())
            .map(str::to_owned)
            .unwrap_or_else(|| t!("Blueprint.Types.EditorTitle").to_string())
            .into_any_element()
    }

    fn dump(&self, _cx: &App) -> PanelState {
        PanelState {
            panel_name: self.panel_name().to_owned(),
            ..Default::default()
        }
    }
}

impl Render for TypeEditor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The tab may have moved to another window.
        self.window = window.window_handle();
        if self.loading.is_some() {
            return document_io::loading_view(cx);
        }
        let is_struct = self.kind == TypeKind::Struct;
        let (title, add, empty, next) = if is_struct {
            (
                t!("Blueprint.Types.Struct"),
                t!("Blueprint.Types.AddField"),
                t!("Blueprint.Types.NoFields"),
                t!("Blueprint.Types.NoFieldsNext"),
            )
        } else {
            (
                t!("Blueprint.Types.Enum"),
                t!("Blueprint.Types.AddVariant"),
                t!("Blueprint.Types.NoVariants"),
                t!("Blueprint.Types.NoVariantsNext"),
            )
        };
        // Why each row's default does not fit its field. Save is off while any
        // does not.
        let wrong: Vec<Option<String>> = self
            .rows
            .iter()
            .map(|row| {
                let field_type = row.field_type.as_ref()?.read(cx).selected_value()?;
                default_problem(
                    &self.user_types,
                    field_type,
                    row.default.read(cx).value().trim(),
                )
            })
            .collect();
        let bad_default = wrong.iter().any(Option::is_some);
        let theme = cx.theme();
        let danger = theme.danger;
        let toolbar = chrome::toolbar(cx)
            .child(
                div()
                    .text_base()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(title.to_string()),
            )
            .child(TextInput::new(&self.name).small().flex_1())
            .child(chrome::divider(cx))
            .child(
                Button::new("add-row")
                    .ghost()
                    .small()
                    .icon(IconName::Plus)
                    .label(add.to_string())
                    .disabled(self.load_error.is_some())
                    .on_click(cx.listener(|this, _, window, cx| this.add_row(window, cx))),
            )
            .child(
                Button::new("save-type")
                    .primary()
                    .small()
                    .label(t!("Blueprint.Types.Save").to_string())
                    .disabled(self.load_error.is_some() || !self.dirty || bad_default)
                    .on_click(cx.listener(|this, _, _, cx| this.save(cx))),
            );
        let problem = self.load_error.clone().or_else(|| self.save_error.clone());
        let rows: Vec<AnyElement> = self
            .rows
            .iter()
            .zip(wrong)
            .map(|(row, wrong)| {
                let id = row.id;
                let line = ui::h_flex()
                    .gap_2()
                    .items_center()
                    .child(TextInput::new(&row.name).small().flex_1())
                    .children(
                        row.field_type
                            .as_ref()
                            .map(|d| div().w_40().child(Dropdown::new(d).small())),
                    )
                    .children(
                        row.field_type
                            .is_some()
                            .then(|| TextInput::new(&row.default).small().flex_1()),
                    )
                    .child(
                        Button::new(("remove-row", id))
                            .ghost()
                            .small()
                            .icon(IconName::Trash)
                            .tooltip(t!("Blueprint.Common.Remove").to_string())
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.remove_row(id, window, cx)
                            })),
                    );
                v_flex()
                    .gap_1()
                    .child(line)
                    .children(wrong.map(|why| {
                        ui::h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                ui::Icon::new(IconName::TriangleAlert)
                                    .size(tokens::ICON_ROW)
                                    .text_color(danger),
                            )
                            .child(div().text_xs().child(why))
                    }))
                    .into_any_element()
            })
            .collect();
        v_flex()
            .size_full()
            .track_focus(&self.focus_handle)
            .child(toolbar)
            .children(problem.map(|message| {
                chrome::banner(danger)
                    .child(ui::Icon::new(IconName::TriangleAlert).text_color(danger))
                    .child(div().text_sm().child(message))
            }))
            .child(if rows.is_empty() {
                chrome::empty_state(IconName::Plus, empty.to_string(), next.to_string(), cx)
                    .into_any_element()
            } else {
                v_flex()
                    .id("type-rows")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px_3()
                    .py_2()
                    .gap_2()
                    .children(rows)
                    .into_any_element()
            })
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // `gpui::*` above has a `test` attribute of its own.
    use core::prelude::v1::test;

    #[test]
    fn a_default_that_does_not_fit_is_not_saved() {
        let document = Document {
            kind: TypeKind::Struct,
            name: "Item".to_owned(),
            description: None,
            meta: serde_json::Value::Null,
            visibility: Visibility::Public,
            rows: vec![RowData {
                name: "damage".to_owned(),
                field_type: "i64".to_owned(),
                default: "abc".to_owned(),
                ..Default::default()
            }],
            types: Vec::new(),
            user_types: UserTypes::default(),
        };
        // Refused before anything is written.
        let why =
            write_document(Path::new("Item.struct.json"), document, None).expect_err("refused");
        assert!(why.contains("damage"), "{why}");
    }

    const ITEM: &str = r#"{
        "schemaVersion": 1, "typeKind": "struct", "name": "Item", "displayName": "Item",
        "fields": [{"name": "count", "type": {"kind": "Primitive", "name": "i64"}, "slot": 0}],
        "meta": {}
    }"#;

    /// A project with `item.struct.json` open and handed to `undo`.
    fn open_item<'a>(
        undo: &UndoService,
        cx: &'a mut gpui::TestAppContext,
    ) -> (
        tempfile::TempDir,
        Entity<TypeEditor>,
        &'a mut gpui::VisualTestContext,
    ) {
        cx.update(|cx| {
            ui::init(cx);
            ui::themes::init(cx);
        });
        let dir = tempfile::tempdir().expect("a folder");
        let path = dir.path().join("item.struct.json");
        std::fs::write(&path, ITEM).expect("written");
        let root = dir.path().to_path_buf();
        let mut editor = None;
        let (_, cx) = cx.add_window_view(|window, cx| {
            let entity =
                cx.new(|cx| TypeEditor::open(path.clone(), Some(root.clone()), window, cx));
            editor = Some(entity.clone());
            ui::Root::new(entity.into(), window, cx)
        });
        let editor = editor.expect("opened");
        cx.run_until_parked();
        editor.update(cx, |editor, cx| editor.hand_over(undo, cx));
        (dir, editor, cx)
    }

    /// Replace the open copy as a tool does, with the field renamed to `name`.
    fn replace(
        undo: &UndoService,
        path: &Path,
        name: &str,
        cx: &mut gpui::VisualTestContext,
    ) -> Result<(), String> {
        let open = undo.contents(&DocumentId::for_path(path));
        let [open] = open.as_slice() else {
            panic!("the editor is handed over once, not {} times", open.len());
        };
        gpui::TestAppContext::update(cx, |cx| {
            let state = open.state(cx)?;
            assert!(state.cannot_undo);
            let mut asset: serde_json::Value =
                serde_json::from_str(&state.text).expect("the form's JSON");
            asset["fields"][0]["name"] = name.into();
            open.replace(&state.text, &asset.to_string(), cx)
        })
    }

    fn first_name(editor: &Entity<TypeEditor>, cx: &mut gpui::VisualTestContext) -> String {
        editor.read_with(cx, |editor, cx| {
            editor.rows[0].name.read(cx).value().to_string()
        })
    }

    #[gpui::test]
    fn a_replacement_during_a_save_stays_unsaved(cx: &mut gpui::TestAppContext) {
        let undo = UndoService::default();
        let (dir, editor, cx) = open_item(&undo, cx);
        let path = dir.path().join("item.struct.json");
        replace(&undo, &path, "first", cx).expect("replaced");
        editor.update(cx, |editor, cx| editor.save(cx));
        replace(&undo, &path, "second", cx).expect("replaced during the save");
        cx.run_until_parked();
        ui_common::document_io::wait_for_writes();
        cx.run_until_parked();

        assert!(editor.read_with(cx, |editor, _| editor.dirty));
        assert_eq!(first_name(&editor, cx), "second");
    }

    #[gpui::test]
    fn a_replacement_does_not_take_the_persons_unsaved_edits(cx: &mut gpui::TestAppContext) {
        let undo = UndoService::default();
        let (dir, editor, cx) = open_item(&undo, cx);
        let path = dir.path().join("item.struct.json");
        editor.update(cx, |editor, cx| editor.changed(cx));

        let why = replace(&undo, &path, "lost", cx).expect_err("refused");
        assert!(why.contains("unsaved"), "{why}");
        assert_eq!(first_name(&editor, cx), "count");
    }
}
