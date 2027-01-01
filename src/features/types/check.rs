//! What a struct or an enum file may hold: one check, for the form's Save and
//! for tools that replace a file's contents.
//!
//! The check takes the contents and what the file held before. A type name, a
//! field's type or a variant that the file already had is left alone, so that
//! what is already wrong does not stop an edit of something else.

use std::collections::BTreeSet;
use std::fmt;

use blueprint_compiler::user_types::{UserTypes, SWITCH_DEFAULT};
use serde_json::Value;
use ui_types_common::{
    validate_name, EnumAsset, StructAsset, StructField, TypeRef, VariantPayload,
};

use super::TypeAssets;

/// The counter in `meta` that keeps a removed variant's number unused.
pub(crate) const NEXT_VALUE: &str = "nextValue";
/// The same for the slots of removed fields.
pub(crate) const NEXT_SLOT: &str = "nextSlot";
/// The `schemaVersion` of `.struct.json` and `.enum.json` this build writes.
pub(crate) const SCHEMA_VERSION: u64 = 1;
/// How deep structs may hold structs, as the compiler allows.
const MAX_NESTING: usize = 8;

/// Why contents are refused, and which part of the file says it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Refusal {
    pub at: String,
    pub why: Why,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Why {
    BadName(String),
    EngineType(String),
    NameInUse(String),
    Twice(String),
    NumberTwice(i64),
    NoSuchType(String),
    HoldsItself(String),
    BadDefault {
        name: String,
        why: String,
    },
    ReservedVariant,
    Payload,
    /// A number the caller chose that the rules do not give.
    Number(String),
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: ", self.at)?;
        match &self.why {
            Why::BadName(name) => write!(
                f,
                "`{name}` is not a name: use letters, digits and _, not starting with a digit"
            ),
            Why::EngineType(name) => write!(f, "the engine already has a type `{name}`"),
            Why::NameInUse(name) => write!(f, "another struct or enum is called `{name}`"),
            Why::Twice(name) => write!(f, "`{name}` is given twice"),
            Why::NumberTwice(number) => write!(f, "the number {number} is given twice"),
            Why::NoSuchType(name) => write!(f, "there is no type `{name}`"),
            Why::HoldsItself(chain) => write!(
                f,
                "a struct cannot hold itself, or structs more than {MAX_NESTING} deep ({chain})"
            ),
            Why::BadDefault { name, why } => write!(f, "the default of `{name}`: {why}"),
            Why::ReservedVariant => write!(f, "a variant cannot be called `{SWITCH_DEFAULT}`"),
            Why::Payload => write!(f, "a variant that carries data is not supported"),
            Why::Number(why) => f.write_str(why),
        }
    }
}

fn refuse(at: impl Into<String>, why: Why) -> Result<(), Refusal> {
    Err(Refusal { at: at.into(), why })
}

/// A field's type as one text, as the form shows it.
pub(crate) fn type_name(type_ref: &TypeRef) -> &str {
    match type_ref {
        TypeRef::Primitive { name } => name,
        TypeRef::Path { path } => path,
        TypeRef::AliasRef { alias } => alias,
    }
}

/// A default as the compiler reads it: `None` when the field has none.
fn given_default(field: &StructField) -> Option<&Value> {
    field
        .default
        .as_ref()
        .filter(|value| !value.is_null() && value.as_str() != Some(""))
}

fn check_type_name(name: &str, before: Option<&str>, others: &TypeAssets) -> Result<(), Refusal> {
    if validate_name(name).is_err() {
        return refuse("name", Why::BadName(name.to_owned()));
    }
    if blueprint_compiler::script_type(name).is_some() {
        return refuse("name", Why::EngineType(name.to_owned()));
    }
    let taken = others.structs.iter().any(|s| s.name == name)
        || others.enums.iter().any(|e| e.name == name);
    if taken && before != Some(name) {
        return refuse("name", Why::NameInUse(name.to_owned()));
    }
    Ok(())
}

/// How a struct `root` reached from `start` through fields that hold structs:
/// the names on the way, or `None` when it is not reached and not too deep.
fn holds(root: &StructAsset, start: &str, others: &TypeAssets) -> Option<String> {
    fn walk<'a>(
        root: &'a str,
        name: &'a str,
        others: &'a TypeAssets,
        chain: &mut Vec<&'a str>,
    ) -> bool {
        if name == root {
            chain.push(name);
            return true;
        }
        if chain.contains(&name) {
            return false;
        }
        let Some(asset) = others.structs.iter().find(|s| s.name == name) else {
            return false;
        };
        chain.push(name);
        if chain.len() > MAX_NESTING {
            return true;
        }
        for field in &asset.fields {
            if walk(root, type_name(&field.type_ref), others, chain) {
                return true;
            }
        }
        chain.pop();
        false
    }
    let mut chain = vec![];
    walk(&root.name, start, others, &mut chain)
        .then(|| format!("{} > {}", root.name, chain.join(" > ")))
}

/// Check `new`, which replaces `before`. `others` are the project's other
/// structs and enums, without this file.
pub(crate) fn check_struct(
    new: &StructAsset,
    before: Option<&StructAsset>,
    others: &TypeAssets,
) -> Result<(), Refusal> {
    check_type_name(&new.name, before.map(|b| b.name.as_str()), others)?;
    let mut structs = others.structs.clone();
    structs.push(new.clone());
    let (types, _) = UserTypes::new(&structs, &others.enums);
    let mut names = BTreeSet::new();
    let mut slots = BTreeSet::new();
    for (index, field) in new.fields.iter().enumerate() {
        let at = |part: &str| format!("fields[{index}].{part}");
        if validate_name(&field.name).is_err() {
            return refuse(at("name"), Why::BadName(field.name.clone()));
        }
        if !names.insert(field.name.as_str()) {
            return refuse(at("name"), Why::Twice(field.name.clone()));
        }
        if let Some(slot) = field.slot {
            let had = before
                .is_some_and(|b| b.fields.iter().filter(|f| f.slot == Some(slot)).count() > 1);
            if !slots.insert(slot) && !had {
                return refuse(at("slot"), Why::NumberTwice(slot.into()));
            }
        }
        let ty = type_name(&field.type_ref);
        // The same field, by name or by slot, had this type already.
        let kept = before.is_some_and(|before| {
            before.fields.iter().any(|old| {
                type_name(&old.type_ref) == ty
                    && (old.name == field.name || (old.slot.is_some() && old.slot == field.slot))
            })
        });
        if !kept {
            let exists = !matches!(field.type_ref, TypeRef::AliasRef { .. })
                && (blueprint_compiler::script_type(ty).is_some()
                    || ty == new.name
                    || others.structs.iter().any(|s| s.name == ty)
                    || others.enums.iter().any(|e| e.name == ty));
            if !exists {
                return refuse(at("type"), Why::NoSuchType(ty.to_owned()));
            }
            if let Some(chain) = holds(new, ty, others) {
                return refuse(at("type"), Why::HoldsItself(chain));
            }
        }
        if let Some(default) = given_default(field) {
            if let Err(why) = types.check_default(ty, default) {
                let name = field.name.clone();
                return refuse(at("default"), Why::BadDefault { name, why });
            }
        }
    }
    Ok(())
}

/// [`check_struct`] for an enum.
pub(crate) fn check_enum(
    new: &EnumAsset,
    before: Option<&EnumAsset>,
    others: &TypeAssets,
) -> Result<(), Refusal> {
    check_type_name(&new.name, before.map(|b| b.name.as_str()), others)?;
    let mut names = BTreeSet::new();
    let mut numbers = BTreeSet::new();
    for (index, variant) in new.variants.iter().enumerate() {
        let at = |part: &str| format!("variants[{index}].{part}");
        if validate_name(&variant.name).is_err() {
            return refuse(at("name"), Why::BadName(variant.name.clone()));
        }
        let had = before.is_some_and(|b| b.variants.iter().any(|v| v.name == variant.name));
        if variant.name == SWITCH_DEFAULT && !had {
            return refuse(at("name"), Why::ReservedVariant);
        }
        if !names.insert(variant.name.as_str()) {
            return refuse(at("name"), Why::Twice(variant.name.clone()));
        }
        let number = variant.value.unwrap_or(index as i64);
        if !numbers.insert(number) {
            return refuse(at("value"), Why::NumberTwice(number));
        }
        if !matches!(variant.payload, VariantPayload::Unit) {
            return refuse(at("payload"), Why::Payload);
        }
    }
    Ok(())
}

// ── Numbers ─────────────────────────────────────────────────────────────────

/// A struct's fields, or an enum's variants, as (name, number): a file written
/// by hand may leave numbers out, and then the position counts.
pub(crate) fn numbered<'a>(
    rows: impl Iterator<Item = (&'a str, Option<i64>)>,
) -> Vec<(String, i64)> {
    rows.enumerate()
        .map(|(at, (name, number))| (name.to_owned(), number.unwrap_or(at as i64)))
        .collect()
}

/// The first number the file never used: after every one of `used`, and not
/// below the counter it keeps in `meta`.
pub(crate) fn next_free(used: impl Iterator<Item = i64>, meta: &Value, counter: &str) -> i64 {
    let after = used.map(|n| n.saturating_add(1)).max().unwrap_or(0);
    after.max(meta.get(counter).and_then(Value::as_i64).unwrap_or(0))
}

/// The number of each row of `new` that replaces `old`, and the counter after.
///
/// A row keeps the number of the old row of its name. One that gives the number
/// of an old row takes it: that is a rename. A row that is new takes the next
/// free number and gives none itself. `list` and `key` name the place in the
/// file.
pub(crate) fn assign_numbers(
    old: &[(String, i64)],
    new: &[(String, Option<i64>)],
    mut next: i64,
    list: &str,
    key: &str,
) -> Result<(Vec<i64>, i64), Refusal> {
    let refusal = |index: usize, why: Why| Refusal {
        at: format!("{list}[{index}].{key}"),
        why,
    };
    let mut claimed = BTreeSet::new();
    for (index, (name, number)) in new.iter().enumerate() {
        let Some(number) = *number else {
            continue;
        };
        if !old.iter().any(|(_, n)| *n == number) {
            let why = format!(
                "no {list} entry has the number {number}: leave `{key}` out for a new one, which gets the next free number"
            );
            return Err(refusal(index, Why::Number(why)));
        }
        if !claimed.insert(number) {
            return Err(refusal(index, Why::NumberTwice(number)));
        }
    }
    // Giving a number other than the name's own is a rename only when some
    // other row takes the name's own.
    for (index, (name, number)) in new.iter().enumerate() {
        let own = old.iter().find(|(other, _)| other == name).map(|(_, n)| *n);
        if let (Some(number), Some(own)) = (*number, own) {
            if number != own && !claimed.contains(&own) {
                let why = format!("`{name}` keeps the number {own}");
                return Err(refusal(index, Why::Number(why)));
            }
        }
    }
    let numbers = new
        .iter()
        .map(|(name, number)| {
            if let Some(number) = number {
                return *number;
            }
            let own = old
                .iter()
                .find(|(other, _)| other == name)
                .map(|(_, n)| *n)
                .filter(|n| claimed.insert(*n));
            own.unwrap_or_else(|| {
                let number = next;
                next = next.saturating_add(1);
                number
            })
        })
        .collect();
    Ok((numbers, next))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(rows: &[(&str, Option<i64>)]) -> Vec<(String, Option<i64>)> {
        rows.iter().map(|(n, v)| (n.to_string(), *v)).collect()
    }

    fn old() -> Vec<(String, i64)> {
        vec![("a".into(), 0), ("b".into(), 1)]
    }

    fn assign(new: &[(&str, Option<i64>)], next: i64) -> Result<(Vec<i64>, i64), Refusal> {
        assign_numbers(&old(), &rows(new), next, "fields", "slot")
    }

    #[test]
    fn numbers_stay_with_their_rows_and_new_ones_are_free() {
        // Reordered, one removed, one added: `a`'s number is not used again.
        assert_eq!(assign(&[("c", None), ("b", None)], 2), Ok((vec![2, 1], 3)));
        // Renamed by giving the number.
        assert_eq!(
            assign(&[("z", Some(0)), ("b", None)], 2),
            Ok((vec![0, 1], 2))
        );
        // Two renames that swap the names.
        assert_eq!(
            assign(&[("b", Some(0)), ("a", Some(1))], 2),
            Ok((vec![0, 1], 2))
        );
    }

    #[test]
    fn a_number_that_is_not_the_rows_is_refused() {
        let invented = assign(&[("a", None), ("c", Some(7))], 2).unwrap_err();
        assert_eq!(invented.at, "fields[1].slot");
        let moved = assign(&[("a", Some(1))], 2).unwrap_err();
        assert_eq!(moved.at, "fields[0].slot");
        let twice = assign(&[("a", Some(0)), ("c", Some(0))], 2).unwrap_err();
        assert_eq!(twice.why, Why::NumberTwice(0));
    }

    #[test]
    fn the_counter_outlives_a_removed_row() {
        let meta = serde_json::json!({"nextSlot": 5});
        assert_eq!(next_free([0, 1].into_iter(), &meta, NEXT_SLOT), 5);
        assert_eq!(next_free([0, 6].into_iter(), &meta, NEXT_SLOT), 7);
        assert_eq!(next_free([].into_iter(), &Value::Null, NEXT_SLOT), 0);
    }
}
