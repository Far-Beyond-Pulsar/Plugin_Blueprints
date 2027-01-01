//! The structs and enums a game maker defines (`.struct.json`,
//! `.enum.json`), as a script sees them.
//!
//! A module knows nothing about them: a struct is a tuple of its fields in
//! [`StructField::slot`] order, and an enum is the `int` number of its
//! variant ([`EnumVariant::value`]). Both keep their meaning when fields or
//! variants are renamed or reordered. The names live here and in the graph, so
//! the compiler is what keeps two types apart.

use std::collections::BTreeMap;

use pulsar_script_vm::{Constant, Type};
use serde_json::Value as Json;
use ui_types_common::{EnumAsset, StructAsset, TypeRef, VariantPayload};

/// Node type prefix of "make a struct": `struct::make::<Name>`.
pub const MAKE_PREFIX: &str = "struct::make::";
/// Node type prefix of "break a struct": `struct::break::<Name>`.
pub const BREAK_PREFIX: &str = "struct::break::";
/// Node type prefix of an enum literal: `enum::value::<Name>::<Variant>`.
pub const VALUE_PREFIX: &str = "enum::value::";
/// Node type prefix of "switch on an enum": `enum::switch::<Name>`.
pub const SWITCH_PREFIX: &str = "enum::switch::";
/// The exec output of a switch for a value that is no variant.
pub const SWITCH_DEFAULT: &str = "Default";

/// How deep structs may hold structs.
const MAX_NESTING: usize = 8;
/// Values a struct may hold, those of the structs inside it counted. Nesting
/// alone does not bound it: eight structs of twenty fields hold billions.
const MAX_PARTS: usize = 4096;

/// A field of a struct, in the order the asset declares them.
#[derive(Clone, Debug, PartialEq)]
pub struct Field {
    pub name: String,
    /// The type's name: a script type, or another struct or enum.
    pub type_name: String,
    pub default: Option<Json>,
    /// Its index in the tuple.
    pub index: u32,
}

/// The types of a project that scripts can use.
#[derive(Clone, Debug, Default)]
pub struct UserTypes {
    structs: BTreeMap<String, Vec<Field>>,
    /// Variants with their numbers, in the order the asset declares them.
    enums: BTreeMap<String, Vec<(String, i64)>>,
}

impl UserTypes {
    /// The usable types among `structs` and `enums`, and why the others are
    /// not.
    pub fn new(structs: &[StructAsset], enums: &[EnumAsset]) -> (Self, Vec<String>) {
        let mut out = Self::default();
        let mut problems = Vec::new();
        let mut names: BTreeMap<&str, usize> = BTreeMap::new();
        for name in structs
            .iter()
            .map(|s| s.name.as_str())
            .chain(enums.iter().map(|e| e.name.as_str()))
        {
            *names.entry(name).or_default() += 1;
        }
        let usable = |name: &str, problems: &mut Vec<String>| {
            let why = if crate::script_type(name).is_some() {
                "the engine already has a type of this name"
            } else if names.get(name).copied() > Some(1) {
                "more than one struct or enum has this name"
            } else {
                return true;
            };
            let line = format!("type `{name}`: {why}");
            if !problems.contains(&line) {
                problems.push(line);
            }
            false
        };
        for asset in structs {
            if !usable(&asset.name, &mut problems) {
                continue;
            }
            match fields(asset) {
                Ok(fields) => {
                    out.structs.insert(asset.name.clone(), fields);
                }
                Err(why) => problems.push(format!("struct `{}`: {why}", asset.name)),
            }
        }
        for asset in enums {
            if !usable(&asset.name, &mut problems) {
                continue;
            }
            match variants(asset) {
                Ok(variants) => {
                    out.enums.insert(asset.name.clone(), variants);
                }
                Err(why) => problems.push(format!("enum `{}`: {why}", asset.name)),
            }
        }
        out.drop_bad_defaults(&mut problems);
        (out, problems)
    }

    /// Leave out the structs whose file holds a default that does not fit its
    /// field, and say which. All are checked before any is removed, so that
    /// the order of the names does not change what is reported.
    fn drop_bad_defaults(&mut self, problems: &mut Vec<String>) {
        let mut bad = Vec::new();
        for (name, fields) in &self.structs {
            for field in fields {
                let Some(default) = &field.default else {
                    continue;
                };
                if let Err(why) = self.check_default(&field.type_name, default) {
                    problems.push(format!("struct `{name}`: field `{}`: {why}", field.name));
                    bad.push(name.clone());
                }
            }
        }
        for name in bad {
            self.structs.remove(&name);
        }
    }

    /// Whether `json` can be the default of a field of type `type_name`, and
    /// why not. Blank text is no default, except for a `String`. Stricter than
    /// a literal typed into a node: nothing is rounded, cut off or ignored.
    pub fn check_default(&self, type_name: &str, json: &Json) -> Result<(), String> {
        self.check_at(type_name, json, 0)
    }

    fn check_at(&self, name: &str, json: &Json, depth: usize) -> Result<(), String> {
        let ty = self.script_type(name)?;
        if json.is_null() || (ty != Type::Str && is_blank(json)) {
            return Ok(());
        }
        if let Some(variants) = self.enums.get(name) {
            return variant_number(variants, json)
                .map(|_| ())
                .ok_or_else(|| format!("`{}` is not a variant of {name}", shown(json)));
        }
        if let Some(fields) = self.structs.get(name) {
            if depth >= MAX_NESTING {
                return Err(format!("struct `{name}` holds itself, or nests too deeply"));
            }
            let parsed = match json {
                Json::String(text) => serde_json::from_str::<Json>(text).ok(),
                other => Some(other.clone()),
            };
            let Some(Json::Object(given)) = parsed else {
                return Err(format!(
                    "`{}` is not a {name}: write its fields as a JSON object",
                    shown(json)
                ));
            };
            for (key, value) in &given {
                let Some(field) = fields.iter().find(|f| f.name == *key) else {
                    return Err(format!("{name} has no field `{key}`"));
                };
                self.check_at(&field.type_name, value, depth + 1)
                    .map_err(|why| format!("field `{key}`: {why}"))?;
            }
            return Ok(());
        }
        let bad = || format!("`{}` is not a valid {name}", shown(json));
        let text = json.as_str().map(str::trim);
        match ty {
            Type::Bool => match (json, text) {
                (Json::Bool(_), _) | (_, Some("true" | "false")) => Ok(()),
                _ => Err(format!("{}: write true or false", bad())),
            },
            Type::Int => {
                let number = match json {
                    Json::Number(n) => n
                        .as_i64()
                        .map(i128::from)
                        .or_else(|| n.as_u64().map(i128::from)),
                    _ => text.and_then(|t| t.parse::<i128>().ok()),
                };
                let number = number.ok_or_else(|| format!("{}: write a whole number", bad()))?;
                let (min, max) = int_range(name);
                if (i128::from(min)..=i128::from(max)).contains(&number) {
                    Ok(())
                } else {
                    Err(format!("{}: it must be from {min} to {max}", bad()))
                }
            }
            Type::Float => {
                let number = match json {
                    Json::Number(n) => n.as_f64(),
                    _ => text.and_then(|t| t.parse::<f64>().ok()),
                };
                let fits = number.is_some_and(|n| {
                    n.is_finite() && (name.trim() != "f32" || n.abs() <= f64::from(f32::MAX))
                });
                fits.then_some(())
                    .ok_or_else(|| format!("{}: write a number", bad()))
            }
            Type::Str => match json {
                Json::Array(_) | Json::Object(_) => Err(bad()),
                _ => Ok(()),
            },
            Type::Object(_) => crate::constant(json, &ty).map(|_| ()),
            _ => Err(format!("a {name} cannot have a default: leave it empty")),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.structs.is_empty() && self.enums.is_empty()
    }

    /// Whether `name` is one of these types.
    pub fn contains(&self, name: &str) -> bool {
        self.structs.contains_key(name) || self.enums.contains_key(name)
    }

    pub fn struct_fields(&self, name: &str) -> Option<&[Field]> {
        self.structs.get(name).map(Vec::as_slice)
    }

    pub fn enum_variants(&self, name: &str) -> Option<&[(String, i64)]> {
        self.enums.get(name).map(Vec::as_slice)
    }

    /// Every struct, by name.
    pub fn structs(&self) -> impl Iterator<Item = (&str, &[Field])> {
        self.structs
            .iter()
            .map(|(name, fields)| (name.as_str(), fields.as_slice()))
    }

    /// Every enum, by name.
    pub fn enums(&self) -> impl Iterator<Item = (&str, &[(String, i64)])> {
        self.enums
            .iter()
            .map(|(name, variants)| (name.as_str(), variants.as_slice()))
    }

    /// The script type of `type_name`: a builtin one, or one of these.
    pub fn script_type(&self, type_name: &str) -> Result<Type, String> {
        self.fits(type_name)?;
        self.type_at(type_name, 0)
    }

    /// Refuses a type of more than [`MAX_PARTS`] values, before it is built.
    fn fits(&self, name: &str) -> Result<(), String> {
        let mut left = MAX_PARTS;
        match self.count(name, 0, &mut left) {
            true => Ok(()),
            false => Err(format!("struct `{name}` holds too many values")),
        }
    }

    fn count(&self, name: &str, depth: usize, left: &mut usize) -> bool {
        let Some(rest) = left.checked_sub(1) else {
            return false;
        };
        *left = rest;
        // Too deep is another error, said where the type is built.
        match self.structs.get(name) {
            Some(fields) if depth < MAX_NESTING => fields
                .iter()
                .all(|field| self.count(&field.type_name, depth + 1, left)),
            _ => true,
        }
    }

    fn type_at(&self, name: &str, depth: usize) -> Result<Type, String> {
        if let Some(ty) = crate::script_type(name) {
            return Ok(ty);
        }
        if self.enums.contains_key(name) {
            return Ok(Type::Int);
        }
        let Some(fields) = self.structs.get(name) else {
            return Err(format!("type `{name}` is not available to scripts"));
        };
        if depth >= MAX_NESTING {
            return Err(format!("struct `{name}` holds itself, or nests too deeply"));
        }
        let mut items = vec![Type::Unit; fields.len()];
        for field in fields {
            items[field.index as usize] = self.type_at(&field.type_name, depth + 1)?;
        }
        Ok(Type::Tuple(items))
    }

    /// The default of `type_name` where it differs from the zero of its script
    /// type: what field defaults and an enum's first variant say.
    pub fn default_constant(&self, type_name: &str) -> Result<Option<Constant>, String> {
        self.variable_default(type_name, None)
    }

    /// What a variable of `type_name`, a struct field or a `make` pin starts
    /// as: `json` when given, or the type's default. `None` means the zero of
    /// its script type.
    pub fn variable_default(
        &self,
        type_name: &str,
        json: Option<&Json>,
    ) -> Result<Option<Constant>, String> {
        if !self.contains(type_name) {
            return match json {
                Some(json) => crate::constant(json, &self.script_type(type_name)?),
                None => Ok(None),
            };
        }
        self.fits(type_name)?;
        let constant = self.constant_at(type_name, json, 0)?;
        Ok(constant.filter(|c| !is_zero(c)))
    }

    /// `json` (or, without one, the type's default) as a constant of
    /// `type_name`. `None` when the type has no literal, e.g. a component.
    fn constant_at(
        &self,
        name: &str,
        json: Option<&Json>,
        depth: usize,
    ) -> Result<Option<Constant>, String> {
        if let Some(variants) = self.enums.get(name) {
            let number = match json {
                Some(json) if !json.is_null() && !is_blank(json) => variant_number(variants, json)
                    .ok_or_else(|| format!("`{json}` is not a variant of {name}"))?,
                _ => variants.first().map_or(0, |(_, n)| *n),
            };
            return Ok(Some(Constant::Int(number)));
        }
        if let Some(fields) = self.structs.get(name) {
            if depth >= MAX_NESTING {
                return Err(format!("struct `{name}` holds itself, or nests too deeply"));
            }
            // A field's default for a struct is the JSON text of it.
            let parsed = match json {
                Some(Json::String(text)) if !text.trim().is_empty() => Some(
                    serde_json::from_str::<Json>(text)
                        .map_err(|_| format!("`{text}` is not a {name}"))?,
                ),
                other => other.cloned(),
            };
            let given = parsed.as_ref().and_then(Json::as_object);
            let mut items = vec![None; fields.len()];
            for field in fields {
                let value = given
                    .and_then(|object| object.get(&field.name))
                    .or(field.default.as_ref());
                items[field.index as usize] =
                    self.constant_at(&field.type_name, value, depth + 1)?;
            }
            // A part without a literal (a component, a `Vec3` with no
            // default) leaves the whole to the type's zero, which would
            // drop the other fields' defaults.
            if items.iter().any(Option::is_none) {
                let lost = fields.iter().find(|f| items[f.index as usize].is_none());
                let others = items.iter().flatten().any(|c| !is_zero(c));
                if let Some(lost) = lost.filter(|_| others) {
                    return Err(format!(
                        "struct `{name}`: give field `{}` a default, so that the other fields keep theirs",
                        lost.name
                    ));
                }
            }
            return Ok(items
                .into_iter()
                .collect::<Option<Vec<_>>>()
                .map(Constant::Tuple));
        }
        let ty = self.script_type(name)?;
        let literal = match json.filter(|json| ty == Type::Str || !is_blank(json)) {
            Some(json) => crate::constant(json, &ty)?,
            None => None,
        };
        Ok(literal.or_else(|| match ty {
            Type::Bool => Some(Constant::Bool(false)),
            Type::Int => Some(Constant::Int(0)),
            Type::Float => Some(Constant::Float(0.0)),
            Type::Str => Some(Constant::Str(String::new())),
            _ => None,
        }))
    }
}

fn is_blank(json: &Json) -> bool {
    json.as_str().is_some_and(|text| text.trim().is_empty())
}

/// A value as a message shows it: text without its quotes.
fn shown(json: &Json) -> String {
    json.as_str()
        .map_or_else(|| json.to_string(), str::to_owned)
}

/// The number of the variant `json` names, by name or by number. The number may
/// be text: the type editor shows and saves every default as text.
fn variant_number(variants: &[(String, i64)], json: &Json) -> Option<i64> {
    let text = json.as_str().map(str::trim);
    let number = json.as_i64().or_else(|| text?.parse().ok());
    variants
        .iter()
        .find(|(variant, n)| text == Some(variant.as_str()) || number == Some(*n))
        .map(|(_, n)| *n)
}

/// What an integer type holds. A script holds every integer as an `i64`.
fn int_range(name: &str) -> (i64, i64) {
    match name.trim().trim_start_matches('&') {
        "i8" => (i8::MIN.into(), i8::MAX.into()),
        "i16" => (i16::MIN.into(), i16::MAX.into()),
        "i32" => (i32::MIN.into(), i32::MAX.into()),
        "u8" => (0, u8::MAX.into()),
        "u16" => (0, u16::MAX.into()),
        "u32" => (0, u32::MAX.into()),
        "u64" | "usize" => (0, i64::MAX),
        _ => (i64::MIN, i64::MAX),
    }
}

fn is_zero(constant: &Constant) -> bool {
    match constant {
        Constant::Bool(b) => !b,
        Constant::Int(i) => *i == 0,
        Constant::Float(f) => *f == 0.0,
        Constant::Str(s) => s.is_empty(),
        Constant::Value { .. } => false,
        Constant::Tuple(items) => items.iter().all(is_zero),
        // A list or map starts empty.
        Constant::List { items, .. } => items.is_empty(),
        Constant::Map { entries, .. } => entries.is_empty(),
    }
}

fn fields(asset: &StructAsset) -> Result<Vec<Field>, String> {
    if asset.fields.is_empty() {
        return Err("it has no fields".into());
    }
    // Tuple places are the fields ordered by slot; a field without one (a file
    // written by hand) counts as its position.
    let mut order: Vec<(u32, usize)> = asset
        .fields
        .iter()
        .enumerate()
        .map(|(at, field)| (field.slot.unwrap_or(at as u32), at))
        .collect();
    order.sort_unstable();
    let mut index = vec![0u32; asset.fields.len()];
    for (place, (_, at)) in order.into_iter().enumerate() {
        index[at] = place as u32;
    }
    let mut out: Vec<Field> = Vec::with_capacity(asset.fields.len());
    for (field, index) in asset.fields.iter().zip(index) {
        if out.iter().any(|other| other.name == field.name) {
            return Err(format!("two fields are called `{}`", field.name));
        }
        let type_name = match &field.type_ref {
            TypeRef::Primitive { name } => name.clone(),
            TypeRef::Path { path } => path.clone(),
            TypeRef::AliasRef { .. } => {
                return Err(format!(
                    "field `{}`: scripts cannot use a type alias yet",
                    field.name
                ))
            }
        };
        out.push(Field {
            name: field.name.clone(),
            type_name,
            default: field.default.clone(),
            index,
        });
    }
    Ok(out)
}

fn variants(asset: &EnumAsset) -> Result<Vec<(String, i64)>, String> {
    if asset.variants.is_empty() {
        return Err("it has no variants".into());
    }
    let mut out: Vec<(String, i64)> = Vec::with_capacity(asset.variants.len());
    for (at, variant) in asset.variants.iter().enumerate() {
        if !matches!(variant.payload, VariantPayload::Unit) {
            return Err(format!(
                "variant `{}` carries data, which scripts cannot use yet",
                variant.name
            ));
        }
        let number = variant.value.unwrap_or(at as i64);
        if variant.name == SWITCH_DEFAULT {
            return Err(format!("a variant cannot be called `{SWITCH_DEFAULT}`"));
        }
        if out
            .iter()
            .any(|(name, n)| *name == variant.name || *n == number)
        {
            return Err(format!(
                "variant `{}` repeats another's name or number",
                variant.name
            ));
        }
        out.push((variant.name.clone(), number));
    }
    Ok(out)
}
