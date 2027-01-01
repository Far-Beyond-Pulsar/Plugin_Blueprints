use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use super::*;

const ITEM: &str = r#"{
    "schemaVersion": 1, "typeKind": "struct", "name": "Item", "displayName": "Item",
    "fields": [
        {"name": "count", "type": {"kind": "Primitive", "name": "i64"}, "slot": 0},
        {"name": "label", "type": {"kind": "Primitive", "name": "String"}, "slot": 1, "note": "kept"}
    ],
    "meta": {}
}"#;

const BAG: &str = r#"{
    "schemaVersion": 1, "typeKind": "struct", "name": "Bag", "displayName": "Bag",
    "fields": [{"name": "item", "type": {"kind": "Path", "path": "Item"}, "slot": 0}],
    "meta": {}
}"#;

const MOOD: &str = r#"{
    "schemaVersion": 1, "typeKind": "enum", "name": "Mood", "displayName": "Mood",
    "variants": [{"name": "Calm", "value": 0}, {"name": "Angry", "value": 1}],
    "meta": {}
}"#;

fn project() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("a folder");
    for (name, text) in [
        ("item.struct.json", ITEM),
        ("bag.struct.json", BAG),
        ("mood.enum.json", MOOD),
    ] {
        engine_fs::virtual_fs::save_file(&dir.path().join(name), text.as_bytes()).expect("written");
    }
    dir
}

fn run(
    root: &Path,
    file: &str,
    current: &str,
    new: &Value,
    check: fn(&AssetCheck<'_>) -> Result<AssetChecked, String>,
) -> Result<AssetChecked, String> {
    let path: PathBuf = root.join(file);
    check(&AssetCheck {
        project_root: root,
        path: &path,
        current,
        contents: &new.to_string(),
    })
}

fn item(change: impl FnOnce(&mut Value)) -> Result<AssetChecked, String> {
    let dir = project();
    let mut new: Value = serde_json::from_str(ITEM).expect("JSON");
    change(&mut new);
    run(
        dir.path(),
        "item.struct.json",
        ITEM,
        &new,
        check_struct_contents,
    )
}

fn mood(change: impl FnOnce(&mut Value)) -> Result<AssetChecked, String> {
    let dir = project();
    let mut new: Value = serde_json::from_str(MOOD).expect("JSON");
    change(&mut new);
    run(
        dir.path(),
        "mood.enum.json",
        MOOD,
        &new,
        check_enum_contents,
    )
}

fn refused(result: Result<AssetChecked, String>, field: &str) {
    let why = result.expect_err("refused");
    assert!(why.starts_with(field), "{why}");
}

fn written(result: Result<AssetChecked, String>) -> (Value, Vec<String>) {
    let checked = result.expect("accepted");
    let value = serde_json::from_str(&checked.text).expect("JSON");
    (value, checked.warnings)
}

#[test]
fn fields_keep_their_numbers_and_a_new_one_gets_the_next() {
    let (value, warnings) = written(item(|new| {
        let fields = new["fields"].as_array_mut().expect("fields");
        // `count` goes, `label` moves up, without its number, and one is new.
        fields.remove(0);
        let label = fields[0].as_object_mut().expect("a field");
        label.remove("slot");
        label.remove("note");
        fields.insert(
            0,
            json!({"name": "weight", "type": {"kind": "Primitive", "name": "f64"}}),
        );
    }));
    assert_eq!(value["fields"][0]["slot"], 2);
    assert_eq!(value["fields"][1]["slot"], 1);
    assert_eq!(value["meta"]["nextSlot"], 3);
    // What this build does not know stays.
    assert_eq!(value["fields"][1]["note"], "kept");
    assert!(warnings.iter().any(|w| w.contains("`count` is removed")));
}

#[test]
fn what_is_wrong_is_refused_and_named() {
    refused(
        item(|new| new["fields"][0]["name"] = json!("two words")),
        "fields[0].name",
    );
    refused(
        item(|new| new["fields"][1]["name"] = json!("count")),
        "fields[1].name",
    );
    refused(
        item(|new| new["fields"][0]["type"] = json!({"kind": "Path", "path": "Nothing"})),
        "fields[0].type",
    );
    // `Bag` holds an `Item`.
    refused(
        item(|new| new["fields"][0]["type"] = json!({"kind": "Path", "path": "Bag"})),
        "fields[0].type",
    );
    refused(
        item(|new| new["fields"][0]["type"] = json!({"kind": "Path", "path": "Item"})),
        "fields[0].type",
    );
    refused(
        item(|new| new["fields"][0]["default"] = json!("many")),
        "fields[0].default",
    );
    refused(
        item(|new| new["fields"][0]["slot"] = json!(9)),
        "fields[0].slot",
    );
    refused(item(|new| new["name"] = json!("Mood")), "name");
    refused(item(|new| new["name"] = json!("String")), "name");
    refused(item(|new| new["colour"] = json!("red")), "colour");
    refused(item(|new| new["meta"] = json!({"other": 1})), "meta");
}

#[test]
fn a_newer_file_is_not_replaced() {
    let dir = project();
    let newer = ITEM.replace("\"schemaVersion\": 1", "\"schemaVersion\": 9");
    let new: Value = serde_json::from_str(ITEM).expect("JSON");
    let why = run(
        dir.path(),
        "item.struct.json",
        &newer,
        &new,
        check_struct_contents,
    )
    .expect_err("refused");
    assert!(why.contains("newer"), "{why}");
}

#[test]
fn variants_keep_their_numbers() {
    let (value, warnings) = written(mood(|new| {
        new["variants"] = json!([{"name": "Happy"}, {"name": "Furious", "value": 1}]);
    }));
    assert_eq!(value["variants"][0]["value"], 2);
    assert_eq!(value["variants"][1]["value"], 1);
    assert!(warnings.iter().any(|w| w.contains("`Calm` is removed")));
    assert!(warnings
        .iter()
        .any(|w| w.contains("`Angry` is now `Furious`")));

    refused(
        mood(|new| new["variants"][1]["name"] = json!("Calm")),
        "variants[1].name",
    );
    refused(
        mood(|new| new["variants"][1]["name"] = json!("Default")),
        "variants[1].name",
    );
    refused(
        mood(|new| new["variants"][1]["value"] = json!(0)),
        "variants[1].value",
    );
}

#[test]
fn a_broken_file_is_repaired_without_renumbering() {
    let dir = project();
    let broken = ITEM.replace(r#""name": "i64""#, r#""name": 64"#);
    assert_ne!(broken, ITEM);
    let mut new: Value = serde_json::from_str(ITEM).expect("JSON");
    new["fields"]
        .as_array_mut()
        .expect("fields")
        .push(json!({"name": "weight", "type": {"kind": "Primitive", "name": "f64"}}));
    let checked = run(
        dir.path(),
        "item.struct.json",
        &broken,
        &new,
        check_struct_contents,
    )
    .expect("repaired");
    let written: Value = serde_json::from_str(&checked.text).expect("JSON");
    assert_eq!(written["fields"][1]["slot"], 1);
    assert_eq!(written["fields"][2]["slot"], 2);

    let unreadable = run(
        dir.path(),
        "item.struct.json",
        "{ not json",
        &new,
        check_struct_contents,
    );
    assert!(unreadable.is_err());
}
