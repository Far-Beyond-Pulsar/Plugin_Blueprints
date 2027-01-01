//! The form that edits a `.struct.json` (fields with their types and
//! defaults) or an `.enum.json` (variants). A field keeps its slot and a
//! variant its number through renames and reordering, so that saved values
//! stay with them.

use std::path::{Path, PathBuf};

use blueprint_compiler::user_types::UserTypes;
use gpui::{prelude::*, *};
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
    validate_name, EnumAsset, EnumVariant, StructAsset, StructField, TypeKind, TypeRef,
    VariantPayload, Visibility,
};

use super::{load_project_types, read_asset, ENUM_SUFFIX};

/// The types every project has; its own structs and enums follow them.
const BUILTIN_TYPES: [&str; 6] = ["bool", "i64", "f64", "String", "Entity", "Vec3"];

/// The counter in `meta` that keeps a removed variant's number unused.
const NEXT_VALUE: &str = "nextValue";
/// The same for the slots of removed fields.
const NEXT_SLOT: &str = "nextSlot";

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
}

/// What is saved, and the other types a field can have.
struct Document {
    kind: TypeKind,
    name: String,
    description: Option<String>,
    meta: serde_json::Value,
    /// (name, type, default, slot) or (name, "", "", number).
    rows: Vec<(String, String, String, i64)>,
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
            Ok(document) => {
                self.name = input(&document.name, "Blueprint.Types.Name", window, cx);
                self.description = document.description;
                self.meta = document.meta;
                self.types = document.types;
                self.user_types = document.user_types;
                for (name, field_type, default, number) in document.rows {
                    self.push_row(&name, &field_type, &default, number, window, cx);
                }
            }
            Err(error) => self.load_error = Some(error),
        }
        cx.notify();
    }

    fn push_row(
        &mut self,
        name: &str,
        field_type: &str,
        default: &str,
        number: i64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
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
            name: input(name, "Blueprint.Types.Name", window, cx),
            field_type,
            default: input(default, "Blueprint.Types.Default", window, cx),
            number,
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
        let next = used.max(self.meta.get(key).and_then(|v| v.as_i64()).unwrap_or(0));
        if !self.meta.is_object() {
            self.meta = serde_json::Value::Object(Default::default());
        }
        self.meta[key] = serde_json::json!(next + 1);
        next
    }

    fn add_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let number = self.next_number();
        let field_type = self.types.get(1).cloned().unwrap_or_default();
        self.push_row("", &field_type, "", number, window, cx);
        self.changed(cx);
    }

    fn remove_row(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        self.rows.retain(|row| row.id != id);
        self.focus_handle.focus(window, cx);
        self.changed(cx);
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        self.edits += 1;
        self.dirty = true;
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
                    (text(&row.name), field_type, text(&row.default), row.number)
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
                    Ok(()) => editor.dirty = editor.edits != edits,
                    Err(error) => editor.save_error = Some(error.clone()),
                }
                cx.notify();
            },
        )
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

/// Blocks.
fn read_document(path: &Path, project_root: Option<&Path>) -> Result<Document, String> {
    let mut types: Vec<String> = BUILTIN_TYPES.map(str::to_owned).to_vec();
    let mut user_types = UserTypes::default();
    if let Some(root) = project_root {
        let assets = load_project_types(root);
        types.extend(assets.structs.iter().map(|s| s.name.clone()));
        types.extend(assets.enums.iter().map(|e| e.name.clone()));
        user_types = assets.user_types().0;
    }
    let kind = kind_of(path);
    if kind == TypeKind::Enum {
        let asset: EnumAsset = read_asset(path)?;
        if asset
            .variants
            .iter()
            .any(|v| !matches!(v.payload, VariantPayload::Unit))
        {
            return Err(t!("Blueprint.Types.Payloads").to_string());
        }
        return Ok(Document {
            kind,
            rows: asset
                .variants
                .iter()
                .enumerate()
                .map(|(at, v)| {
                    let number = v.value.unwrap_or(at as i64);
                    (v.name.clone(), String::new(), String::new(), number)
                })
                .collect(),
            name: asset.name,
            description: asset.description,
            meta: asset.meta,
            types,
            user_types,
        });
    }
    let asset: StructAsset = read_asset(path)?;
    types.retain(|name| *name != asset.name);
    Ok(Document {
        kind,
        rows: asset
            .fields
            .iter()
            .enumerate()
            .map(|(at, f)| {
                let field_type = match &f.type_ref {
                    TypeRef::Primitive { name } => name.clone(),
                    TypeRef::Path { path } => path.clone(),
                    TypeRef::AliasRef { alias } => alias.clone(),
                };
                let default = match &f.default {
                    None => String::new(),
                    Some(serde_json::Value::String(s)) => s.clone(),
                    Some(other) => other.to_string(),
                };
                let slot = f.slot.map_or(at as i64, i64::from);
                (f.name.clone(), field_type, default, slot)
            })
            .collect(),
        name: asset.name,
        description: asset.description,
        meta: asset.meta,
        types,
        user_types,
    })
}

/// Why a field's default does not fit its type, as the form shows it.
fn default_problem(types: &UserTypes, field_type: &str, default: &str) -> Option<String> {
    if default.is_empty() {
        return None;
    }
    let default = serde_json::Value::String(default.to_owned());
    types.check_default(field_type, &default).err()
}

/// Check the form and write the file. Blocks.
fn write_document(
    path: &Path,
    document: Document,
    project_root: Option<&Path>,
) -> Result<(), String> {
    let invalid = |name: &str| t!("Blueprint.Types.BadName", name = name).to_string();
    validate_name(&document.name).map_err(|_| invalid(&document.name))?;
    if blueprint_compiler::script_type(&document.name).is_some() {
        return Err(t!("Blueprint.Types.Taken", name = document.name).to_string());
    }
    for (at, (name, ..)) in document.rows.iter().enumerate() {
        validate_name(name).map_err(|_| invalid(name))?;
        if document.rows[..at].iter().any(|(other, ..)| other == name) {
            return Err(t!("Blueprint.Types.Twice", name = name).to_string());
        }
    }
    if document.kind == TypeKind::Struct {
        // Read again: another type may have changed since this one was opened.
        let types = project_root
            .map(|root| load_project_types(root).user_types().0)
            .unwrap_or_default();
        for (name, field_type, default, _) in &document.rows {
            if let Some(why) = default_problem(&types, field_type, default) {
                return Err(t!("Blueprint.Types.BadDefault", name = name, why = why).to_string());
            }
        }
    }
    let bytes = match document.kind {
        TypeKind::Enum => serde_json::to_vec_pretty(&EnumAsset {
            schema_version: 1,
            type_kind: TypeKind::Enum,
            display_name: document.name.clone(),
            name: document.name,
            description: document.description,
            variants: document
                .rows
                .into_iter()
                .map(|(name, _, _, number)| EnumVariant {
                    name,
                    value: Some(number),
                    payload: VariantPayload::Unit,
                    doc: None,
                })
                .collect(),
            visibility: Visibility::Public,
            meta: document.meta,
        }),
        _ => serde_json::to_vec_pretty(&StructAsset {
            schema_version: 1,
            type_kind: TypeKind::Struct,
            display_name: document.name.clone(),
            name: document.name,
            description: document.description,
            fields: document
                .rows
                .into_iter()
                .map(|(name, field_type, default, slot)| StructField {
                    name,
                    type_ref: if ui_types_common::PRIMITIVES.contains(&field_type.as_str()) {
                        TypeRef::primitive(field_type)
                    } else {
                        TypeRef::path(field_type)
                    },
                    visibility: Visibility::Public,
                    doc: None,
                    default: (!default.is_empty()).then(|| serde_json::Value::String(default)),
                    slot: u32::try_from(slot).ok(),
                })
                .collect(),
            visibility: Visibility::Public,
            meta: document.meta,
        }),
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
            rows: vec![("damage".to_owned(), "i64".to_owned(), "abc".to_owned(), 0)],
            types: Vec::new(),
            user_types: UserTypes::default(),
        };
        // Refused before anything is written.
        let why =
            write_document(Path::new("Item.struct.json"), document, None).expect_err("refused");
        assert!(why.contains("damage"), "{why}");
    }
}
