//! What the host's `asset_content_*` tools need to read and replace a
//! `.struct.json` or an `.enum.json`: a description of each format and a check
//! of new contents. The rules are the form's ([`super::check`]).

use plugin_editor_api::asset_contents::{AssetCheck, AssetChecked, AssetContentRegistration};
use serde::de::DeserializeOwned;
use serde_json::{json, Map, Value};
use ui_types_common::{EnumAsset, EnumVariant, StructAsset, StructField, Visibility};

use blueprint_compiler::user_types::UserTypes;

use super::check::{
    assign_numbers, check_enum, check_struct, next_free, NEXT_SLOT, NEXT_VALUE, SCHEMA_VERSION,
};
use super::{load_types_except, name_from_file, parse_asset, TypeAssets};

const TOP_KEYS: [&str; 7] = [
    "schemaVersion",
    "typeKind",
    "name",
    "displayName",
    "description",
    "visibility",
    "meta",
];
const FIELD_KEYS: [&str; 6] = ["name", "type", "visibility", "doc", "default", "slot"];
const TYPE_KEYS: [&str; 4] = ["kind", "name", "path", "alias"];
const VARIANT_KEYS: [&str; 4] = ["name", "value", "payload", "doc"];

/// Register both types. `origin` is the plugin's.
pub(crate) fn registrations(origin: &'static str) -> [AssetContentRegistration; 2] {
    [
        AssetContentRegistration {
            origin,
            file_type: "struct",
            describe: describe_struct,
            check: check_struct_contents,
            // Nothing holds a list of the types that a save has to refresh.
            saved: |_| {},
        },
        AssetContentRegistration {
            origin,
            file_type: "enum",
            describe: describe_enum,
            check: check_enum_contents,
            saved: |_| {},
        },
    ]
}

fn describe_struct() -> String {
    format!(
        r#"A struct (.struct.json): a value with named fields that scripts use. JSON object:
"schemaVersion": {SCHEMA_VERSION}. "typeKind": "struct".
"name": the type's name: letters, digits and _, not starting with a digit. No engine type, and no other struct or enum of the project, may have it. Classes name the type, so renaming it breaks them.
"displayName": follows "name".
"description": text, optional.
"fields": a list of {{"name":"health","type":{{"kind":"Primitive","name":"f64"}},"default":"100","doc":"","slot":0}}.
  "name": a name, used once.
  "type": {{"kind":"Primitive","name":"bool"|"i64"|"f64"|"String"|...}} or {{"kind":"Path","path":"Vec3"|"Entity"|"<a struct or enum of the project>"}}. A type must exist, and a struct cannot hold itself.
  "default": optional; text or a JSON value that fits the type. For another struct, a JSON object of its fields.
  "slot": the field's place in saved values. Keep it. Leave it out for a new field, which gets the next free number. To rename a field, give it the old field's slot. A removed field's slot is not used again.
"meta": keep it as it is.
Removing or renaming a field is allowed: classes with wires on it no longer compile until the wires are removed or made again."#
    )
}

fn describe_enum() -> String {
    format!(
        r#"An enum (.enum.json): a value that is one of a list of variants. JSON object:
"schemaVersion": {SCHEMA_VERSION}. "typeKind": "enum".
"name": the type's name: letters, digits and _, not starting with a digit. No engine type, and no other struct or enum of the project, may have it. Classes name the type, so renaming it breaks them.
"displayName": follows "name".
"description": text, optional.
"variants": a list of {{"name":"Idle","value":0}}.
  "name": a name, used once, not "Default".
  "value": the number scripts and saved values hold. Keep it. Leave it out for a new variant, which gets the next free number. To rename a variant, give it the old variant's number. A removed variant's number is not used again.
  Variants carry no data.
"meta": keep it as it is.
Removing or renaming a variant is allowed: classes that use it may no longer compile."#
    )
}

fn object(text: &str) -> Result<Map<String, Value>, String> {
    match serde_json::from_str::<Value>(text) {
        Ok(Value::Object(object)) => Ok(object),
        Ok(_) => Err("contents: must be a JSON object".to_owned()),
        Err(error) => Err(format!("contents: not valid JSON: {error}")),
    }
}

/// Keep what `old` holds that this build does not know, and refuse a new field
/// of that kind.
fn keep_unknown(
    new: &mut Map<String, Value>,
    old: Option<&Map<String, Value>>,
    known: &[&str],
    also: &str,
    at: &str,
) -> Result<(), String> {
    let unknown = |key: &str| key != also && !known.contains(&key);
    if let Some(key) = new
        .keys()
        .find(|key| unknown(key) && !old.is_some_and(|old| old.contains_key(*key)))
    {
        return Err(format!("{at}{key}: there is no such field"));
    }
    for (key, value) in old.into_iter().flatten() {
        if unknown(key) && !new.contains_key(key) {
            new.insert(key.clone(), value.clone());
        }
    }
    Ok(())
}

/// The entry of `old[list]` that `item` stands for: the one with its number
/// (`key`), so that a rename finds it, or else its name.
fn entry<'a>(
    old: Option<&'a Map<String, Value>>,
    list: &str,
    key: &str,
    item: &Map<String, Value>,
) -> Option<&'a Map<String, Value>> {
    let entries = old?.get(list)?.as_array()?;
    let by = |field: &str| {
        let wanted = item.get(field).filter(|value| !value.is_null())?;
        entries
            .iter()
            .filter_map(Value::as_object)
            .find(|entry| entry.get(field) == Some(wanted))
    };
    by(key).or_else(|| by("name"))
}

/// What both kinds hold besides their list: checked and brought to what the
/// editor writes.
fn envelope(
    new: &mut Map<String, Value>,
    old: Option<&Map<String, Value>>,
    check: &AssetCheck<'_>,
    kind: &str,
    list: &str,
    warnings: &mut Vec<String>,
) -> Result<(), String> {
    keep_unknown(new, old, &TOP_KEYS, list, "")?;
    match new.get("schemaVersion").map(Value::as_u64) {
        None => {}
        Some(Some(version)) if version <= SCHEMA_VERSION => {}
        Some(_) => return Err(format!("schemaVersion: write {SCHEMA_VERSION}")),
    }
    new.insert("schemaVersion".into(), json!(SCHEMA_VERSION));
    if new.get("typeKind").is_some_and(|given| given != kind) {
        return Err(format!("typeKind: must be \"{kind}\""));
    }
    new.insert("typeKind".into(), json!(kind));
    let name = match new.get("name").and_then(Value::as_str) {
        Some(name) if !name.is_empty() => name.to_owned(),
        _ => {
            return Err(format!(
                "name: give the type a name; the file's name gives \"{}\"",
                name_from_file(check.path)
            ))
        }
    };
    let display = new.get("displayName").and_then(Value::as_str);
    if display.is_some_and(|given| !given.is_empty() && given != name) {
        warnings.push("displayName: follows name, as the editor writes it".to_owned());
    }
    new.insert("displayName".into(), json!(name));
    if let Some(description) = new.get("description") {
        if !description.is_null() && !description.is_string() {
            return Err("description: must be text".to_owned());
        }
    }
    if let Some(visibility) = new.get("visibility") {
        serde_json::from_value::<Visibility>(visibility.clone())
            .map_err(|error| format!("visibility: {error}"))?;
    }
    Ok(())
}

/// The file's `meta` with its counter at `next`. The editors do not change
/// anything else there, so neither does a replacement.
fn meta_of(
    new: &Map<String, Value>,
    old: Option<&Map<String, Value>>,
    counter: &str,
    next: i64,
) -> Result<Value, String> {
    let others = |meta: Option<&Value>| {
        let mut meta = meta.and_then(Value::as_object).cloned().unwrap_or_default();
        meta.remove(NEXT_SLOT);
        meta.remove(NEXT_VALUE);
        meta
    };
    let kept = old.and_then(|old| old.get("meta"));
    if new
        .get("meta")
        .is_some_and(|given| !given.is_null() && others(Some(given)) != others(kept))
    {
        return Err("meta: keep it as it is".to_owned());
    }
    let mut meta = kept.and_then(Value::as_object).cloned().unwrap_or_default();
    if next > 0 {
        meta.insert(counter.to_owned(), json!(next));
    }
    Ok(Value::Object(meta))
}

/// The file's entries as (name, number) and the first number it never used,
/// read from its JSON as it is: a file with a mistake elsewhere keeps the
/// numbers its saved values use. A file written by hand may leave numbers out,
/// and then the position counts.
fn old_numbers(
    check: &AssetCheck<'_>,
    old: Option<&Map<String, Value>>,
    list: &str,
    key: &str,
    counter: &str,
) -> Result<(Vec<(String, i64)>, i64), String> {
    let unknown = |what: String| {
        format!(
            "{what}, so the numbers its saved values use are not known: repair the file by hand"
        )
    };
    let Some(old) = old else {
        return if check.current.trim().is_empty() {
            Ok((Vec::new(), 0))
        } else {
            Err(unknown("the file is not a JSON object".to_owned()))
        };
    };
    let entries = match old.get(list) {
        None => &[][..],
        Some(Value::Array(entries)) => entries,
        Some(_) => return Err(unknown(format!("the file's `{list}` is not a list"))),
    };
    let mut out = Vec::with_capacity(entries.len());
    for (at, entry) in entries.iter().enumerate() {
        let number = match entry.get(key) {
            None | Some(Value::Null) => at as i64,
            Some(given) => given
                .as_i64()
                .ok_or_else(|| unknown(format!("the file's {list}[{at}].{key} is not a number")))?,
        };
        let name = entry.get("name").and_then(Value::as_str);
        out.push((name.unwrap_or_default().to_owned(), number));
    }
    let meta = old.get("meta").cloned().unwrap_or_default();
    let next = next_free(out.iter().map(|(_, n)| *n), &meta, counter);
    Ok((out, next))
}

/// The entries of `new[list]`, each kept whole and read as a `T`.
fn entries<T: DeserializeOwned>(
    new: &mut Map<String, Value>,
    old: Option<&Map<String, Value>>,
    list: &str,
    key: &str,
    known: &[&str],
) -> Result<Vec<T>, String> {
    let Some(Value::Array(items)) = new.get_mut(list) else {
        return Err(format!("{list}: must be a list"));
    };
    items
        .iter_mut()
        .enumerate()
        .map(|(index, item)| {
            let at = format!("{list}[{index}].");
            let Some(item) = item.as_object_mut() else {
                return Err(format!("{list}[{index}]: must be an object"));
            };
            let before = entry(old, list, key, item);
            keep_unknown(item, before, known, "", &at)?;
            if let Some(Value::Object(ty)) = item.get_mut("type") {
                let before = before
                    .and_then(|b| b.get("type"))
                    .and_then(Value::as_object);
                keep_unknown(ty, before, &TYPE_KEYS, "", &format!("{at}type."))?;
            }
            serde_json::from_value(Value::Object(item.clone()))
                .map_err(|error| format!("{list}[{index}]: {error}"))
        })
        .collect()
}

/// Write each entry's number into `new[list]`.
fn set_numbers(new: &mut Map<String, Value>, list: &str, key: &str, numbers: &[i64]) {
    if let Some(Value::Array(items)) = new.get_mut(list) {
        for (item, number) in items.iter_mut().zip(numbers) {
            item[key] = json!(number);
        }
    }
}

/// Why types that were usable no longer are, with `others` holding the file's
/// new contents in place of its old ones.
fn new_problems(
    others: &TypeAssets,
    before: (&[StructAsset], &[EnumAsset]),
    after: (&[StructAsset], &[EnumAsset]),
) -> Vec<String> {
    let problems = |structs: &[StructAsset], enums: &[EnumAsset]| {
        let structs: Vec<_> = others.structs.iter().chain(structs).cloned().collect();
        let enums: Vec<_> = others.enums.iter().chain(enums).cloned().collect();
        UserTypes::new(&structs, &enums).1
    };
    let old = problems(before.0, before.1);
    problems(after.0, after.1)
        .into_iter()
        .filter(|problem| !old.contains(problem))
        .collect()
}

/// What the change does to the classes that use the type.
fn effects(
    noun: &str,
    old_name: Option<&str>,
    new_name: &str,
    old: &[(String, i64)],
    new: &[(String, i64)],
) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(old_name) = old_name.filter(|old| *old != new_name) {
        out.push(format!(
            "the type `{old_name}` is now `{new_name}`: classes and structs that use `{old_name}` must be changed"
        ));
    }
    for (name, number) in old {
        match new.iter().find(|(_, n)| n == number) {
            None => out.push(format!(
                "{noun} `{name}` is removed: classes that use it may not compile until their nodes and wires for it are removed"
            )),
            Some((now, _)) if now != name => out.push(format!(
                "{noun} `{name}` is now `{now}`: saved values stay, but nodes name it, so classes that use it must be changed"
            )),
            Some(_) => {}
        }
    }
    out
}

/// The part of `check` that does not depend on the kind: refuse a file a newer
/// Pulsar wrote.
fn readable(check: &AssetCheck<'_>) -> Result<(), String> {
    for text in [check.current, check.contents] {
        engine_fs::format_version::check_json(
            check.path,
            text.as_bytes(),
            "schemaVersion",
            SCHEMA_VERSION,
        )
        .map_err(|error| error.to_string())?;
    }
    Ok(())
}

/// What the file holds now, when it reads as a `T`.
fn current_asset<T: DeserializeOwned>(check: &AssetCheck<'_>) -> Option<T> {
    parse_asset(check.current.as_bytes(), check.path).ok()
}

fn pretty(new: Map<String, Value>) -> Result<String, String> {
    serde_json::to_string_pretty(&Value::Object(new)).map_err(|error| error.to_string())
}

fn check_struct_contents(check: &AssetCheck<'_>) -> Result<AssetChecked, String> {
    readable(check)?;
    let mut new = object(check.contents)?;
    let old = object(check.current).ok();
    let before: Option<StructAsset> = current_asset(check);
    let mut warnings = Vec::new();
    envelope(
        &mut new,
        old.as_ref(),
        check,
        "struct",
        "fields",
        &mut warnings,
    )?;
    let fields: Vec<StructField> = entries(&mut new, old.as_ref(), "fields", "slot", &FIELD_KEYS)?;

    let (old_fields, next) = old_numbers(check, old.as_ref(), "fields", "slot", NEXT_SLOT)?;
    let given: Vec<_> = fields
        .iter()
        .map(|f| (f.name.clone(), f.slot.map(i64::from)))
        .collect();
    let (numbers, next) = assign_numbers(&old_fields, &given, next, "fields", "slot")
        .map_err(|refusal| refusal.to_string())?;
    set_numbers(&mut new, "fields", "slot", &numbers);
    let meta = meta_of(&new, old.as_ref(), NEXT_SLOT, next)?;
    new.insert("meta".into(), meta);

    let asset: StructAsset = serde_json::from_value(Value::Object(new.clone()))
        .map_err(|error| format!("contents: {error}"))?;
    let others = load_types_except(check.project_root, Some(check.path));
    check_struct(&asset, before.as_ref(), &others).map_err(|refusal| refusal.to_string())?;

    let now: Vec<_> = asset
        .fields
        .iter()
        .zip(&numbers)
        .map(|(f, n)| (f.name.clone(), *n))
        .collect();
    warnings.extend(effects(
        "field",
        before.as_ref().map(|b| b.name.as_str()),
        &asset.name,
        &old_fields,
        &now,
    ));
    let was: &[StructAsset] = before.as_slice();
    warnings.extend(new_problems(
        &others,
        (was, &[]),
        (std::slice::from_ref(&asset), &[]),
    ));
    Ok(AssetChecked {
        text: pretty(new)?,
        warnings,
    })
}

fn check_enum_contents(check: &AssetCheck<'_>) -> Result<AssetChecked, String> {
    readable(check)?;
    let mut new = object(check.contents)?;
    let old = object(check.current).ok();
    let before: Option<EnumAsset> = current_asset(check);
    let mut warnings = Vec::new();
    envelope(
        &mut new,
        old.as_ref(),
        check,
        "enum",
        "variants",
        &mut warnings,
    )?;
    let variants: Vec<EnumVariant> =
        entries(&mut new, old.as_ref(), "variants", "value", &VARIANT_KEYS)?;

    let (old_variants, next) = old_numbers(check, old.as_ref(), "variants", "value", NEXT_VALUE)?;
    let given: Vec<_> = variants.iter().map(|v| (v.name.clone(), v.value)).collect();
    let (numbers, next) = assign_numbers(&old_variants, &given, next, "variants", "value")
        .map_err(|refusal| refusal.to_string())?;
    set_numbers(&mut new, "variants", "value", &numbers);
    let meta = meta_of(&new, old.as_ref(), NEXT_VALUE, next)?;
    new.insert("meta".into(), meta);

    let asset: EnumAsset = serde_json::from_value(Value::Object(new.clone()))
        .map_err(|error| format!("contents: {error}"))?;
    let others = load_types_except(check.project_root, Some(check.path));
    check_enum(&asset, before.as_ref(), &others).map_err(|refusal| refusal.to_string())?;

    let now: Vec<_> = asset
        .variants
        .iter()
        .zip(&numbers)
        .map(|(v, n)| (v.name.clone(), *n))
        .collect();
    warnings.extend(effects(
        "variant",
        before.as_ref().map(|b| b.name.as_str()),
        &asset.name,
        &old_variants,
        &now,
    ));
    let was: &[EnumAsset] = before.as_slice();
    warnings.extend(new_problems(
        &others,
        (&[], was),
        (&[], std::slice::from_ref(&asset)),
    ));
    Ok(AssetChecked {
        text: pretty(new)?,
        warnings,
    })
}

#[cfg(test)]
#[path = "contents_tests.rs"]
mod tests;
