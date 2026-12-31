//! The form that edits a `.struct.json` (fields with their types and
//! defaults) or an `.enum.json` (variants). A field keeps its slot and a
//! variant its number through renames and reordering, so that saved values
//! stay with them.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{prelude::*, *};
use plugin_editor_api::{
    track_asset, undo::lock, DocumentId, EditsAsset, OpenAssetState, Redo, SharedHistory, Undo,
    UndoEntry, UndoService,
};
use rust_i18n::t;
use ui::{
    button::{Button, ButtonVariants},
    dock::{Panel, PanelEvent, PanelState},
    dropdown::{Dropdown, DropdownEvent, DropdownState},
    input::{InputEvent, InputState, TextInput},
    v_flex, ActiveTheme, Disableable, IconName, IndexPath, Sizable,
};
use ui_common::{chrome, document_io};
use ui_types_common::{
    EnumAsset, EnumVariant, StructAsset, StructField, TypeKind, TypeRef, VariantPayload, Visibility,
};

use super::assistant::{check_names, enum_text, struct_text, type_name, type_ref_of};
use super::{asset_of, load_project_types, ENUM_SUFFIX};

/// The types every project has; its own structs and enums follow them.
pub(super) const BUILTIN_TYPES: [&str; 6] = ["bool", "i64", "f64", "String", "Entity", "Vec3"];

/// The counter in `meta` that keeps a removed variant's number unused.
pub(super) const NEXT_VALUE: &str = "nextValue";
/// The same for the slots of removed fields.
pub(super) const NEXT_SLOT: &str = "nextSlot";

/// How long after an edit the next one of the same field still belongs to it
/// (a burst of typing), as in the other editors.
const GESTURE: Duration = Duration::from_millis(900);

type TypeDropdown = Entity<DropdownState<Vec<SharedString>>>;

/// One field of a struct, or one variant of an enum.
struct Row {
    /// Stable while the editor is open, for element ids.
    id: u64,
    name: Entity<InputState>,
    /// Structs only.
    field_type: Option<TypeDropdown>,
    default: Entity<InputState>,
    /// What the default's box held when it was made. A box of one line drops
    /// the line breaks of its text, so this is not always the file's.
    shown_default: String,
    /// The field's slot, or the variant's number.
    number: i64,
    kept: KeptRow,
}

/// What the file says of a field or a variant and the form does not show, or
/// shows as text only: saved as it was read.
#[derive(Clone, Default, PartialEq)]
struct KeptRow {
    doc: Option<String>,
    visibility: Visibility,
    type_ref: Option<TypeRef>,
    /// Gone when another default was typed.
    default: Option<serde_json::Value>,
}

/// The same of the whole type.
#[derive(Clone, Default, PartialEq)]
struct Kept {
    /// Empty while it follows the name.
    display_name: String,
    description: Option<String>,
    visibility: Visibility,
    meta: serde_json::Value,
}

/// A row as text.
#[derive(Clone, PartialEq)]
struct RowText {
    name: String,
    /// Structs only, as is the default.
    field_type: String,
    default: String,
    number: i64,
    kept: KeptRow,
}

/// What a type file holds, as the form has it.
#[derive(Clone, PartialEq)]
struct Document {
    kind: TypeKind,
    name: String,
    kept: Kept,
    rows: Vec<RowText>,
}

/// One undoable edit: the form before and after it.
struct TypeEdit {
    /// A key of the locale files, translated when shown.
    label: &'static str,
    /// The field typed in. Edits of one field in quick succession are one step.
    field: Option<EntityId>,
    at: Instant,
    before: Arc<Document>,
    after: Arc<Document>,
}

impl UndoEntry for TypeEdit {
    fn label(&self) -> String {
        t!(self.label).into_owned()
    }

    fn merge(&mut self, next: &Self) -> bool {
        let one_gesture = self.field.is_some()
            && self.field == next.field
            && next.at.saturating_duration_since(self.at) < GESTURE;
        if one_gesture {
            self.at = next.at;
            self.after = next.after.clone();
        }
        one_gesture
    }
}

pub struct TypeEditor {
    file_path: PathBuf,
    focus_handle: FocusHandle,
    kind: TypeKind,
    name: Entity<InputState>,
    kept: Kept,
    rows: Vec<Row>,
    types: Vec<String>,
    next_row: u64,
    /// The edits made here, offered to the host's undo.
    history: SharedHistory<TypeEdit>,
    /// The form as it was after the last edit in `history`.
    recorded: Arc<Document>,
    dirty: bool,
    load_error: Option<String>,
    save_error: Option<String>,
    /// The file being read. Nothing can be typed or saved until it is.
    loading: Option<Task<()>>,
    /// What the asset tools gave the form to hold, until its window takes it:
    /// the fields cannot be made without one.
    replacing: Option<Document>,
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
            kept: Kept::default(),
            rows: Vec::new(),
            types: Vec::new(),
            next_row: 0,
            history: Default::default(),
            recorded: Arc::new(Document {
                kind,
                name: String::new(),
                kept: Kept::default(),
                rows: Vec::new(),
            }),
            dirty: false,
            load_error: None,
            save_error: None,
            loading: None,
            replacing: None,
        };
        track_asset(cx);
        cx.observe_in(&cx.entity(), window, |editor, _, window, cx| {
            if let Some(document) = editor.replacing.take() {
                editor.show(document, window, cx);
                editor.changed("Blueprint.Undo.ReplaceType", None, cx);
                editor.save(cx);
            }
        })
        .detach();
        editor.loading = Some(document_io::read_in(
            window,
            cx,
            &file_path,
            move |path| read_document(path, project_root.as_deref()),
            |editor, read, window, cx| editor.loaded(read, window, cx),
        ));
        editor
    }

    fn loaded(
        &mut self,
        read: Result<(Document, Vec<String>), String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.loading = None;
        match read {
            Ok((document, types)) => {
                self.types = types;
                self.show(document, window, cx);
                self.recorded = Arc::new(self.document(cx));
            }
            Err(error) => self.load_error = Some(error),
        }
        cx.notify();
    }

    /// Fill the form with `document`.
    fn show(&mut self, document: Document, window: &mut Window, cx: &mut Context<Self>) {
        self.name = input(&document.name, "Blueprint.Types.Name", window, cx);
        self.kept = document.kept;
        self.rows.clear();
        for row in document.rows {
            self.push_row(row, window, cx);
        }
    }

    fn push_row(&mut self, row: RowText, window: &mut Window, cx: &mut Context<Self>) {
        let RowText {
            name,
            field_type,
            default,
            number,
            kept,
        } = row;
        let field_type = (self.kind == TypeKind::Struct).then(|| {
            let mut items: Vec<SharedString> =
                self.types.iter().map(|t| t.clone().into()).collect();
            // A type written by hand, or one that is gone, is kept as it is.
            let selected = items
                .iter()
                .position(|t| t.as_ref() == field_type.as_str())
                .unwrap_or_else(|| {
                    items.push(field_type.clone().into());
                    items.len() - 1
                });
            let dropdown = cx.new(|cx| {
                DropdownState::new(items, Some(IndexPath::default().row(selected)), window, cx)
            });
            cx.subscribe(
                &dropdown,
                |this, _, _: &DropdownEvent<Vec<SharedString>>, cx| {
                    this.changed("Blueprint.Undo.EditType", None, cx)
                },
            )
            .detach();
            dropdown
        });
        let id = self.next_row;
        self.next_row += 1;
        let default = input(&default, "Blueprint.Types.Default", window, cx);
        self.rows.push(Row {
            id,
            name: input(&name, "Blueprint.Types.Name", window, cx),
            field_type,
            shown_default: input_text(&default, cx),
            default,
            number,
            kept,
        });
    }

    /// The next slot or number: never one a removed row had.
    fn next_number(&mut self) -> i64 {
        let key = if self.kind == TypeKind::Struct {
            NEXT_SLOT
        } else {
            NEXT_VALUE
        };
        let used = self.rows.iter().map(|r| r.number + 1).max().unwrap_or(0);
        let meta = &mut self.kept.meta;
        let next = used.max(meta.get(key).and_then(|v| v.as_i64()).unwrap_or(0));
        if !meta.is_object() {
            *meta = serde_json::Value::Object(Default::default());
        }
        meta[key] = serde_json::json!(next + 1);
        next
    }

    pub fn add_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let number = self.next_number();
        let field_type = self.types.get(1).cloned().unwrap_or_default();
        let row = RowText {
            name: String::new(),
            field_type,
            default: String::new(),
            number,
            kept: KeptRow::default(),
        };
        self.push_row(row, window, cx);
        let label = if self.kind == TypeKind::Struct {
            "Blueprint.Types.AddField"
        } else {
            "Blueprint.Types.AddVariant"
        };
        self.changed(label, None, cx);
        // Undo is to act on the row, not on a text field that had the keys.
        self.focus_handle.focus(window, cx);
    }

    fn remove_row(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        self.rows.retain(|row| row.id != id);
        self.focus_handle.focus(window, cx);
        self.changed("Blueprint.Common.Remove", None, cx);
    }

    /// Note an edit that was just made, as one step of undo.
    fn changed(&mut self, label: &'static str, field: Option<EntityId>, cx: &mut Context<Self>) {
        let after = self.document(cx);
        if after != *self.recorded {
            let after = Arc::new(after);
            let before = std::mem::replace(&mut self.recorded, after.clone());
            lock(&self.history).push(TypeEdit {
                label,
                field,
                at: Instant::now(),
                before,
                after,
            });
        }
        self.dirty = true;
        self.save_error = None;
        cx.notify();
    }

    /// Use the host's undo histories: this type's is registered there.
    pub fn set_undo_service(&self, service: &UndoService) {
        service.adopt(&DocumentId::for_path(&self.file_path), &self.history);
    }

    /// Undo or Redo of the keys. They reach the editor before a text field in
    /// it, where they act on the text: the field's own binding has its turn
    /// when the editor lets the action pass.
    fn step_or_leave_to_field(
        &mut self,
        forward: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if window.context_stack().iter().any(|c| c.contains("Input")) {
            cx.propagate();
        } else {
            self.step(forward, window, cx);
        }
    }

    /// Take the last edit back, or make the last one taken back again.
    pub fn step(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.loading.is_some() || self.replacing.is_some() {
            return;
        }
        let mut to = None;
        let take = |edit: &mut TypeEdit| {
            let document = if forward { &edit.after } else { &edit.before };
            to = Some(document.clone());
            true
        };
        if forward {
            lock(&self.history).redo(take);
        } else {
            lock(&self.history).undo(take);
        }
        if let Some(document) = to {
            self.show(Document::clone(&document), window, cx);
            self.recorded = Arc::new(self.document(cx));
            self.dirty = true;
            self.save_error = None;
        }
        cx.notify();
    }

    fn document(&self, cx: &App) -> Document {
        Document {
            kind: self.kind,
            name: input_text(&self.name, cx),
            kept: self.kept.clone(),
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
                    let default = input_text(&row.default, cx);
                    let mut kept = row.kept.clone();
                    if default != row.shown_default {
                        kept.default = None;
                    }
                    RowText {
                        name: input_text(&row.name, cx),
                        field_type,
                        default,
                        number: row.number,
                        kept,
                    }
                })
                .collect(),
        }
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        if self.loading.is_some() || self.load_error.is_some() {
            return;
        }
        let document = self.document(cx);
        let names = check_names(&document.name, document.rows.iter().map(|r| &*r.name));
        let text = match names.and_then(|()| text_of(document)) {
            Ok(text) => text,
            Err(error) => {
                self.save_error = Some(error);
                cx.notify();
                return;
            }
        };
        let written = text.clone();
        document_io::write(
            cx,
            self.file_path.clone(),
            move |path| {
                engine_fs::virtual_fs::save_file(path, written.as_bytes())
                    .map_err(|e| e.to_string())
            },
            move |editor, result, cx| {
                match result {
                    // What was typed meanwhile is not in the file.
                    Ok(()) => {
                        editor.dirty = text_of(editor.document(cx)) != Ok(text);
                        if !editor.dirty {
                            lock(&editor.history).mark_saved();
                        }
                    }
                    Err(error) => editor.save_error = Some(error),
                }
                cx.notify();
            },
        );
    }
}

pub(super) fn kind_of(path: &Path) -> TypeKind {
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
    cx.subscribe(&input, |this, input, event: &InputEvent, cx| {
        if matches!(event, InputEvent::Change) {
            this.changed("Blueprint.Undo.EditType", Some(input.entity_id()), cx);
        }
    })
    .detach();
    input
}

/// What `input` says, without the space around it.
fn input_text(input: &Entity<InputState>, cx: &App) -> String {
    input.read(cx).value().trim().to_owned()
}

/// The file, and the types a field of it can have. Blocks.
fn read_document(
    path: &Path,
    project_root: Option<&Path>,
) -> Result<(Document, Vec<String>), String> {
    let mut types: Vec<String> = BUILTIN_TYPES.map(str::to_owned).to_vec();
    if let Some(root) = project_root {
        let assets = load_project_types(root);
        types.extend(assets.structs.iter().map(|s| s.name.clone()));
        types.extend(assets.enums.iter().map(|e| e.name.clone()));
    }
    let bytes = engine_fs::virtual_fs::read_file(path).map_err(|e| e.to_string())?;
    let document = document_of(path, &bytes)?;
    if document.kind == TypeKind::Struct {
        types.retain(|name| *name != document.name);
    }
    Ok((document, types))
}

fn document_of(path: &Path, bytes: &[u8]) -> Result<Document, String> {
    let value = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
    let kind = kind_of(path);
    if kind == TypeKind::Enum {
        let asset: EnumAsset = asset_of(path, value)?;
        if asset
            .variants
            .iter()
            .any(|v| !matches!(v.payload, VariantPayload::Unit))
        {
            return Err(t!("Blueprint.Types.Payloads").to_string());
        }
        let rows = asset.variants.into_iter().enumerate();
        return Ok(Document {
            kind,
            rows: rows
                .map(|(at, v)| RowText {
                    name: v.name,
                    field_type: String::new(),
                    default: String::new(),
                    number: v.value.unwrap_or(at as i64),
                    kept: KeptRow {
                        doc: v.doc,
                        ..Default::default()
                    },
                })
                .collect(),
            kept: Kept {
                display_name: own_display_name(asset.display_name, &asset.name),
                description: asset.description,
                visibility: asset.visibility,
                meta: asset.meta,
            },
            name: asset.name,
        });
    }
    let asset: StructAsset = asset_of(path, value)?;
    let rows = asset.fields.into_iter().enumerate();
    Ok(Document {
        kind,
        rows: rows
            .map(|(at, f)| RowText {
                name: f.name,
                field_type: type_name(&f.type_ref).to_owned(),
                default: f.default.as_ref().map(default_text).unwrap_or_default(),
                number: f.slot.map_or(at as i64, i64::from),
                kept: KeptRow {
                    doc: f.doc,
                    visibility: f.visibility,
                    type_ref: Some(f.type_ref),
                    default: f.default,
                },
            })
            .collect(),
        kept: Kept {
            display_name: own_display_name(asset.display_name, &asset.name),
            description: asset.description,
            visibility: asset.visibility,
            meta: asset.meta,
        },
        name: asset.name,
    })
}

/// `display_name`, or nothing when it only says the name.
fn own_display_name(display_name: String, name: &str) -> String {
    if display_name == name {
        String::new()
    } else {
        display_name
    }
}

/// A default as the form shows it.
fn default_text(default: &serde_json::Value) -> String {
    match default {
        serde_json::Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// `document` as its file holds it, also when its names are not ones that can be
/// saved yet.
fn text_of(document: Document) -> Result<String, String> {
    let Document {
        kind,
        name,
        kept,
        rows,
    } = document;
    if kind == TypeKind::Enum {
        return enum_text(EnumAsset {
            schema_version: 1,
            type_kind: TypeKind::Enum,
            name,
            display_name: kept.display_name,
            description: kept.description,
            variants: rows
                .into_iter()
                .map(|row| EnumVariant {
                    name: row.name,
                    value: Some(row.number),
                    payload: VariantPayload::Unit,
                    doc: row.kept.doc,
                })
                .collect(),
            visibility: kept.visibility,
            meta: kept.meta,
        });
    }
    let field = |row: RowText| {
        // What the form still shows as it was read is saved as it was.
        let type_ref = row.kept.type_ref;
        let type_ref = type_ref.filter(|held| type_name(held) == row.field_type);
        let default = row.kept.default;
        StructField {
            name: row.name,
            type_ref: type_ref.unwrap_or_else(|| type_ref_of(&row.field_type)),
            visibility: row.kept.visibility,
            doc: row.kept.doc,
            default: default.or_else(|| {
                (!row.default.is_empty()).then(|| serde_json::Value::String(row.default))
            }),
            slot: u32::try_from(row.number).ok(),
        }
    };
    struct_text(StructAsset {
        schema_version: 1,
        type_kind: TypeKind::Struct,
        name,
        display_name: kept.display_name,
        description: kept.description,
        fields: rows.into_iter().map(field).collect(),
        visibility: kept.visibility,
        meta: kept.meta,
    })
}

/// How the asset tools read and replace an open type.
impl EditsAsset for TypeEditor {
    fn asset_path(&self) -> Option<&Path> {
        Some(&self.file_path)
    }

    fn asset_state(&self, cx: &App) -> OpenAssetState {
        if self.loading.is_some() {
            return OpenAssetState::Reading;
        }
        if let Some(why) = &self.load_error {
            return OpenAssetState::Unreadable(why.clone());
        }
        match text_of(self.document(cx)) {
            Ok(text) => OpenAssetState::Ready {
                text,
                saved: !self.dirty && self.replacing.is_none(),
                save_failed: self.save_error.clone(),
            },
            Err(why) => OpenAssetState::Unreadable(why),
        }
    }

    fn replace_asset(&mut self, text: &str, cx: &mut Context<Self>) -> Result<(), String> {
        if self.loading.is_some() || self.load_error.is_some() {
            return Err("its editor has not read it".to_owned());
        }
        self.replacing = Some(document_of(&self.file_path, text.as_bytes())?);
        cx.notify();
        Ok(())
    }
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
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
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
                    .disabled(self.load_error.is_some() || !self.dirty)
                    .on_click(cx.listener(|this, _, _, cx| this.save(cx))),
            );
        let problem = self.load_error.clone().or_else(|| self.save_error.clone());
        let rows: Vec<AnyElement> = self
            .rows
            .iter()
            .map(|row| {
                let id = row.id;
                ui::h_flex()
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
                    )
                    .into_any_element()
            })
            .collect();
        v_flex()
            .size_full()
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &Undo, window, cx| {
                this.step_or_leave_to_field(false, window, cx)
            }))
            .on_action(cx.listener(|this, _: &Redo, window, cx| {
                this.step_or_leave_to_field(true, window, cx)
            }))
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
