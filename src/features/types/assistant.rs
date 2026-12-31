//! What an assistant and other tools need to read and write `.struct.json` and
//! `.enum.json` files ([`AssetFormat`]): how one is laid out, and what is wrong
//! with one.

use plugin_editor_api::{
    AssetEditor, AssetFile, AssetFormat, AssetProblem, CheckedAsset, ProblemLevel,
};
use rust_i18n::t;
use serde_json::{json, Value};
use ui_types_common::{
    validate_name, EnumAsset, StructAsset, TypeKind, TypeRef, VariantPayload, PRIMITIVES,
};

use super::editor::{kind_of, TypeEditor, BUILTIN_TYPES, NEXT_SLOT, NEXT_VALUE};
use super::{asset_of, load_other_types, ENUM_SUFFIX, STRUCT_SUFFIX};

/// The two formats, for the plugin's registrations.
pub fn formats(origin: &'static str) -> [AssetFormat; 2] {
    let editor = Some(AssetEditor::of::<TypeEditor>());
    [
        AssetFormat {
            origin,
            extension: STRUCT_SUFFIX.trim_start_matches('.'),
            title: "Struct",
            summary: "A type of the project with named fields, for variables and scripts.",
            describe: describe_struct,
            check,
            editor,
        },
        AssetFormat {
            origin,
            extension: ENUM_SUFFIX.trim_start_matches('.'),
            title: "Enum",
            summary: "A type of the project that is one of several named choices.",
            describe: describe_enum,
            check,
            editor,
        },
    ]
}

/// How a file names the type that the editor lists as `name`.
pub(super) fn type_ref_of(name: &str) -> TypeRef {
    if PRIMITIVES.contains(&name) {
        TypeRef::primitive(name)
    } else {
        TypeRef::path(name)
    }
}

pub(super) fn type_name(type_ref: &TypeRef) -> &str {
    match type_ref {
        TypeRef::Primitive { name } => name,
        TypeRef::Path { path } => path,
        TypeRef::AliasRef { alias } => alias,
    }
}

// ── What is saved ───────────────────────────────────────────────────────────

/// The names of a type and of what is in it, in their order. `Err` for one that
/// cannot be saved.
pub(super) fn check_names<'a>(
    name: &str,
    rows: impl Iterator<Item = &'a str>,
) -> Result<(), String> {
    let valid = |name: &str| {
        validate_name(name).map_err(|_| t!("Blueprint.Types.BadName", name = name).to_string())
    };
    valid(name)?;
    if blueprint_compiler::script_type(name).is_some() {
        return Err(t!("Blueprint.Types.Taken", name = name).to_string());
    }
    let mut seen = std::collections::HashSet::new();
    for row in rows {
        valid(row)?;
        if !seen.insert(row) {
            return Err(t!("Blueprint.Types.Twice", name = row).to_string());
        }
    }
    Ok(())
}

/// A struct as its file holds it.
pub(super) fn struct_text(mut asset: StructAsset) -> Result<String, String> {
    if asset.display_name.trim().is_empty() {
        asset.display_name.clone_from(&asset.name);
    }
    serde_json::to_string_pretty(&asset).map_err(|e| e.to_string())
}

/// An enum as its file holds it.
pub(super) fn enum_text(mut asset: EnumAsset) -> Result<String, String> {
    if asset.display_name.trim().is_empty() {
        asset.display_name.clone_from(&asset.name);
    }
    serde_json::to_string_pretty(&asset).map_err(|e| e.to_string())
}

// ── How it is laid out ──────────────────────────────────────────────────────

const NAME: &str = "What scripts and other types know it by: letters, digits and _, no digit \
                    first, and no type of the engine or the project. Empty: the file's name.";
const COUNTER: &str = "An object of further data, kept as it is. The editor counts the numbers it \
                       gave out here.";

fn describe_struct() -> String {
    json!({
        "file": {
            "schemaVersion": 1,
            "typeKind": TypeKind::Struct,
            "name": NAME,
            "displayName": "For people. Left out: the name.",
            "description": "For people.",
            "fields": "A list. A struct without any cannot be used.",
            "fields[].name": "As the struct's. Unique in the file.",
            "fields[].type": "One of `types`.",
            "fields[].default": "What a new struct has here, as a value or as the text of one: \
                                 1.5, true, \"Ann\", \"(0, 1, 0)\". Left out: zero, or the type's own.",
            "fields[].slot": "The number that saved values know the field by. Keep it when you \
                              rename or move the field. Left out, the field keeps the one it has \
                              under this name, and a new one gets a free one.",
            "fields[].visibility": "public, private, crate or super. Default: public.",
            "fields[].doc": "For people.",
            "visibility": "As a field's.",
            "meta": COUNTER,
        },
        "types": {
            "engine": BUILTIN_TYPES.map(type_ref_of),
            "project": type_ref_of("PlayerStats"),
            "notes": "A struct or enum of the project goes by its `name`, as PlayerStats here. \
                      Component classes work too.",
        },
        "example": {
            "schemaVersion": 1,
            "typeKind": TypeKind::Struct,
            "name": "PlayerStats",
            "displayName": "Player stats",
            "fields": [
                { "name": "health", "type": type_ref_of("f64"), "default": "100", "slot": 0 },
                { "name": "nickname", "type": type_ref_of("String"), "slot": 1 },
            ],
        },
    })
    .to_string()
}

fn describe_enum() -> String {
    json!({
        "file": {
            "schemaVersion": 1,
            "typeKind": TypeKind::Enum,
            "name": NAME,
            "displayName": "For people. Left out: the name.",
            "description": "For people.",
            "variants": "A list: the choices. The first is the default.",
            "variants[].name": "As the enum's. Unique in the file, and not `Default`.",
            "variants[].value": "The whole number that saved values know the variant by. Keep it \
                                 when you rename or move the variant. Left out, the variant keeps \
                                 the one it has under this name, and a new one gets a free one.",
            "variants[].payload": "null. Scripts and the editor cannot use a variant with data.",
            "variants[].doc": "For people.",
            "visibility": "public, private, crate or super. Default: public.",
            "meta": COUNTER,
        },
        "example": {
            "schemaVersion": 1,
            "typeKind": TypeKind::Enum,
            "name": "DoorState",
            "displayName": "Door state",
            "variants": [
                { "name": "Closed", "value": 0 },
                { "name": "Open", "value": 1 },
                { "name": "Locked", "value": 2 },
            ],
        },
    })
    .to_string()
}

// ── What is wrong with one ──────────────────────────────────────────────────

fn problem(level: ProblemLevel, at: impl Into<String>, message: impl Into<String>) -> AssetProblem {
    AssetProblem {
        level,
        at: at.into(),
        message: message.into(),
    }
}

/// The fields that a file leaves out when they are null.
const OPTIONAL: [&str; 5] = ["description", "doc", "default", "slot", "value"];

/// The first field of `given` that is not in `kept`: one this build does not
/// know.
fn unknown(given: &Value, kept: &Value, at: &str) -> Option<String> {
    match (given, kept) {
        (Value::Object(given), Value::Object(kept)) => given.iter().find_map(|(name, value)| {
            let at = format!("{at}/{name}");
            match kept.get(name) {
                Some(kept) => unknown(value, kept, &at),
                None if value.is_null() && OPTIONAL.contains(&name.as_str()) => None,
                None => Some(at),
            }
        }),
        (Value::Array(given), Value::Array(kept)) => given
            .iter()
            .zip(kept)
            .enumerate()
            .find_map(|(n, (given, kept))| unknown(given, kept, &format!("{at}/{n}"))),
        _ => None,
    }
}

/// Where a file keeps its rows, their numbers, and the count of those given
/// out.
struct Rows {
    list: &'static str,
    number: &'static str,
    counter: &'static str,
}

impl Rows {
    fn of(kind: TypeKind) -> Self {
        if kind == TypeKind::Enum {
            Self {
                list: "variants",
                number: "value",
                counter: NEXT_VALUE,
            }
        } else {
            Self {
                list: "fields",
                number: "slot",
                counter: NEXT_SLOT,
            }
        }
    }

    /// Each row's name and number.
    fn read<'a>(&self, file: &'a Value) -> Vec<(&'a str, Option<i64>)> {
        let rows = file[self.list].as_array().into_iter().flatten();
        rows.map(|row| {
            let name = row["name"].as_str().unwrap_or_default();
            (name, row[self.number].as_i64())
        })
        .collect()
    }

    /// Give each row of `file` without a number its own: the one it has in
    /// `held`, what the file holds now, or one that nothing had.
    /// `Err` for a number that is none: saved values go by it, so it is not for
    /// this to choose another.
    fn give_numbers(
        &self,
        file: &mut Value,
        held: &Value,
        problems: &mut Vec<AssetProblem>,
    ) -> Result<(), String> {
        let rows = file[self.list].as_array().into_iter().flatten();
        for (at, row) in rows.enumerate() {
            let number = &row[self.number];
            if !number.is_null() && number.as_i64().is_none() {
                let (list, member) = (self.list, self.number);
                return Err(format!(
                    "/{list}/{at}/{member} is {number}, and has to be a whole number. Leave it \
                     out to get one"
                ));
            }
        }
        let held_rows = self.read(held).into_iter().enumerate();
        let held_rows: Vec<(&str, i64)> = held_rows
            .map(|(at, (name, number))| (name, number.unwrap_or(at as i64)))
            .collect();
        let given: Vec<(String, Option<i64>)> = self
            .read(file)
            .into_iter()
            .map(|(name, number)| (name.to_owned(), number))
            .collect();
        let mut used: Vec<i64> = given.iter().filter_map(|(_, number)| *number).collect();
        let before = if held_rows.is_empty() {
            self.order(file)
        } else {
            self.order(held)
        };
        // As the compiler reads a file written by hand: by place.
        let by_place = used.is_empty() && held_rows.is_empty();
        let counted = [held, &*file].map(|v| v["meta"][self.counter].as_i64().unwrap_or(0));
        let after = |number: &i64| number.saturating_add(1);
        let next = used
            .iter()
            .chain(held_rows.iter().map(|(_, number)| number));
        let mut next = next.map(after).chain(counted).max().unwrap_or(0);

        for (at, (name, number)) in given.iter().enumerate() {
            let held = held_rows.iter().find(|(held, _)| held == name);
            let held = held.map(|(_, number)| *number);
            if let Some(number) = number {
                if let Some(held) = held.filter(|held| held != number) {
                    problems.push(problem(
                        ProblemLevel::Warning,
                        format!("/{}/{at}/{}", self.list, self.number),
                        format!(
                            "`{name}` has the number {held} in the file: values saved with it \
                             would not be found."
                        ),
                    ));
                }
                continue;
            }
            let number = match held.filter(|held| !used.contains(held)) {
                Some(held) => held,
                None if by_place => at as i64,
                None => next,
            };
            next = next.max(number.saturating_add(1));
            used.push(number);
            if let Some(row) = file[self.list][at].as_object_mut() {
                row.insert(self.number.to_owned(), json!(number));
            }
        }

        // The numbers of rows that are gone stay unused.
        if next > used.iter().map(after).max().unwrap_or(0) {
            if file["meta"].is_null() {
                file["meta"] = json!({});
            }
            if let Some(meta) = file["meta"].as_object_mut() {
                meta.insert(self.counter.to_owned(), json!(next));
            }
        }

        let mut seen = std::collections::HashSet::new();
        for (at, (name, number)) in self.read(file).into_iter().enumerate() {
            if number.is_some_and(|number| !seen.insert(number)) {
                problems.push(problem(
                    ProblemLevel::Error,
                    format!("/{}/{at}/{}", self.list, self.number),
                    format!("`{name}` has the number of another one. Leave it out to get one."),
                ));
            }
        }
        if self.list == "fields" && given.iter().any(|(_, number)| number.is_none()) {
            self.tell_of_order(before, self.order(file), problems);
        }
        Ok(())
    }

    /// The names of the rows as the compiler orders them.
    fn order(&self, file: &Value) -> Order {
        let rows = self.read(file);
        let numbered = rows.iter().filter(|(_, number)| number.is_some()).count();
        let mut order: Vec<_> = rows
            .iter()
            .enumerate()
            .map(|(at, (name, number))| (number.unwrap_or(at as i64), at, *name))
            .collect();
        order.sort_unstable();
        Order {
            partly: numbered > 0 && numbered < rows.len(),
            names: order
                .into_iter()
                .map(|(_, _, name)| name.to_owned())
                .collect(),
        }
    }

    /// Saved values and scripts have a struct's fields in the order of their
    /// numbers, and those without one counted by their place.
    fn tell_of_order(&self, before: Order, after: Order, problems: &mut Vec<AssetProblem>) {
        let both = |of: &[String], other: &[String]| -> Vec<String> {
            let of = of.iter().filter(|name| other.contains(name));
            of.cloned().collect()
        };
        let was = both(&before.names, &after.names);
        if before.partly && was != both(&after.names, &before.names) {
            let message = format!(
                "Only some fields had a number. Now that all have one, they are no longer in the \
                 order {}: values saved in that order are read wrong.",
                was.join(", ")
            );
            let at = format!("/{}", self.list);
            problems.push(problem(ProblemLevel::Warning, at, message));
        }
    }
}

/// See [`Rows::order`].
struct Order {
    /// Whether only some of the rows have a number.
    partly: bool,
    names: Vec<String>,
}

/// The variants of the enum in `file` that carry data, by their place. None when
/// it cannot be read.
fn with_data(path: &std::path::Path, file: &Value) -> Vec<usize> {
    let Ok(asset) = asset_of::<EnumAsset>(path, file.clone()) else {
        return Vec::new();
    };
    let variants = asset.variants.iter().enumerate();
    variants
        .filter(|(_, variant)| !matches!(variant.payload, VariantPayload::Unit))
        .map(|(at, _)| at)
        .collect()
}

/// The editor opens no enum with data, so no file is to become one. A file that
/// has such a variant already can be changed still.
fn data_is_new(file: &AssetFile, given: &Value, held: &Value, problems: &mut Vec<AssetProblem>) {
    if !with_data(&file.path, held).is_empty() {
        return;
    }
    for at in with_data(&file.path, given) {
        problems.push(problem(
            ProblemLevel::Error,
            format!("/variants/{at}/payload"),
            "It has to be null: scripts cannot use a variant with data, and the editor could not \
             open the file.",
        ));
    }
}

/// What the compiler finds wrong with the type, among those of the project.
fn problems_in_scripts(file: &AssetFile, asset: &Checked, problems: &mut Vec<AssetProblem>) {
    let mut assets = load_other_types(&file.project, Some(&file.path));
    let name = asset.name();
    let others = assets.structs.iter().map(|s| s.name.as_str());
    let mut others = others.chain(assets.enums.iter().map(|e| e.name.as_str()));
    if others.any(|other| other == name) {
        let why = format!("Another struct or enum of the project is called `{name}`.");
        problems.push(problem(ProblemLevel::Error, "/name", why));
        return;
    }
    match asset {
        Checked::Struct(asset) => assets.structs.push(asset.clone()),
        Checked::Enum(asset) => assets.enums.push(asset.clone()),
    }
    let (types, unusable) = assets.user_types();
    let own = [format!("struct `{name}`: "), format!("enum `{name}`: ")];
    let own = unusable
        .iter()
        .find_map(|line| own.iter().find_map(|own| line.strip_prefix(own.as_str())));
    if let Some(why) = own {
        let why = format!("Scripts cannot use it: {why}.");
        problems.push(problem(ProblemLevel::Warning, "", why));
        return;
    }
    let Checked::Struct(asset) = asset else {
        return;
    };
    let told = problems.len();
    for (n, field) in asset.fields.iter().enumerate() {
        let field_type = type_name(&field.type_ref);
        let wrong = match types.script_type(field_type) {
            Err(why) => Some(("type", why)),
            Ok(_) => types
                .variable_default(field_type, field.default.as_ref())
                .err()
                .map(|why| ("default", why)),
        };
        if let Some((part, why)) = wrong {
            let why = format!("Scripts cannot use it: {why}.");
            let at = format!("/fields/{n}/{part}");
            problems.push(problem(ProblemLevel::Warning, at, why));
        }
    }
    // Fields that are right one by one and not together.
    if problems.len() == told {
        if let Err(why) = types.default_constant(name) {
            let why = format!("No variable can have this type: {why}.");
            problems.push(problem(ProblemLevel::Warning, "", why));
        }
    }
}

enum Checked {
    Struct(StructAsset),
    Enum(EnumAsset),
}

impl Checked {
    fn name(&self) -> &str {
        match self {
            Self::Struct(asset) => &asset.name,
            Self::Enum(asset) => &asset.name,
        }
    }
}

fn check(file: &AssetFile, text: &str) -> Result<CheckedAsset, String> {
    let mut given: Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
    if !given.is_object() {
        return Err("it is no JSON object".to_owned());
    }
    let meta = &given["meta"];
    if !(meta.is_null() || meta.is_object()) {
        return Err("/meta is no JSON object".to_owned());
    }
    let kind = kind_of(&file.path);
    let held = engine_fs::virtual_fs::read_file(&file.path).ok();
    let held: Option<Value> = held.and_then(|bytes| serde_json::from_slice(&bytes).ok());
    let held = held.unwrap_or_default();
    let mut problems = Vec::new();
    Rows::of(kind).give_numbers(&mut given, &held, &mut problems)?;
    if kind == TypeKind::Enum {
        data_is_new(file, &given, &held, &mut problems);
    }

    let (asset, says, version, text) = if kind == TypeKind::Enum {
        let asset: EnumAsset = asset_of(&file.path, given.clone())?;
        check_names(&asset.name, asset.variants.iter().map(|v| v.name.as_str()))?;
        let text = enum_text(asset.clone())?;
        (
            Checked::Enum(asset.clone()),
            asset.type_kind,
            asset.schema_version,
            text,
        )
    } else {
        let asset: StructAsset = asset_of(&file.path, given.clone())?;
        check_names(&asset.name, asset.fields.iter().map(|f| f.name.as_str()))?;
        let text = struct_text(asset.clone())?;
        (
            Checked::Struct(asset.clone()),
            asset.type_kind,
            asset.schema_version,
            text,
        )
    };
    if says != kind {
        let (says, kind) = (says.as_str(), kind.as_str());
        return Err(format!(
            "`typeKind` says {says}, and the file is of a {kind}"
        ));
    }
    if version != 1 {
        return Err(format!(
            "its `schemaVersion` is {version}, and this version knows 1"
        ));
    }
    let kept: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    if let Some(at) = unknown(&given, &kept, "") {
        return Err(format!(
            "this version knows no field {at}, and would lose it"
        ));
    }

    problems_in_scripts(file, &asset, &mut problems);
    problems.sort_by_key(|problem| problem.level);
    Ok(CheckedAsset { text, problems })
}
