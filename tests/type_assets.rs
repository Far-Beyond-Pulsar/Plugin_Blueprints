//! Reading and writing `.struct.json` and `.enum.json` files with the asset
//! tools.

use std::path::PathBuf;

use blueprint_editor_plugin::type_assets::{assistant, load_project_types, TypeEditor};
use gpui::{TestAppContext, VisualTestContext};
use plugin_editor_api::{AssetFile, AssetFormat, CheckedAsset, OpenAssetState, ProblemLevel};
use serde_json::{json, Value};

use core::prelude::v1::test;

/// A project folder of its own, and a file in it.
struct Project {
    folder: tempfile::TempDir,
    format: AssetFormat,
    name: &'static str,
}

impl Project {
    fn structs() -> Self {
        let [format, _] = assistant::formats("test");
        Self::of(format, "stats.struct.json")
    }

    fn enums() -> Self {
        let [_, format] = assistant::formats("test");
        Self::of(format, "door.enum.json")
    }

    fn of(format: AssetFormat, name: &'static str) -> Self {
        let folder = tempfile::tempdir().unwrap();
        std::fs::create_dir(folder.path().join(".pulsar")).unwrap();
        Self {
            folder,
            format,
            name,
        }
    }

    fn path(&self) -> PathBuf {
        self.folder.path().join(self.name)
    }

    fn example(&self) -> Value {
        let layout: Value = serde_json::from_str(&(self.format.describe)()).unwrap();
        layout["example"].clone()
    }

    fn check(&self, value: &Value) -> Result<CheckedAsset, String> {
        let file = AssetFile {
            project: self.folder.path().to_owned(),
            path: self.path(),
            relative: self.name.to_owned(),
        };
        (self.format.check)(&file, &value.to_string())
    }

    /// `value` as it is written, on disk.
    fn put(&self, value: &Value) -> String {
        let checked = self.check(value).unwrap();
        assert!(checked.works(), "{:?}", checked.problems);
        std::fs::write(self.path(), &checked.text).unwrap();
        checked.text
    }
}

fn json_of(checked: &CheckedAsset) -> Value {
    serde_json::from_str(&checked.text).unwrap()
}

#[test]
fn the_examples_work_and_are_read_as_the_same_again() {
    for project in [Project::structs(), Project::enums()] {
        let checked = project.check(&project.example()).unwrap();
        assert_eq!(checked.problems, []);
        let again = project.check(&json_of(&checked)).unwrap();
        assert_eq!(again, checked);
    }
}

#[test]
fn a_wrong_file_is_refused_with_the_reason() {
    let project = Project::structs();
    let refused = |change: fn(&mut Value)| {
        let mut value = project.example();
        change(&mut value);
        project.check(&value).unwrap_err()
    };
    for (why, part) in [
        (refused(|v| v["name"] = json!("9 lives")), "9 lives"),
        (refused(|v| v["name"] = json!("Entity")), "Entity"),
        (
            refused(|v| v["fields"][1]["name"] = json!("health")),
            "health",
        ),
        (refused(|v| v["typeKind"] = json!("enum")), "enum"),
        (refused(|v| v["schemaVersion"] = json!(9)), "9"),
        (
            refused(|v| v["fields"][0]["unit"] = json!("hp")),
            "/fields/0/unit",
        ),
        // One that says nothing is not lost in silence either.
        (
            refused(|v| v["fields"][0]["unit"] = Value::Null),
            "/fields/0/unit",
        ),
        (refused(|v| v["meta"] = json!("old")), "/meta"),
        // Saved values go by it, so it is not replaced by another.
        (
            refused(|v| v["fields"][0]["slot"] = json!(3.0)),
            "/fields/0/slot is 3.0",
        ),
        (
            refused(|v| v["fields"][0]["slot"] = json!("3")),
            "/fields/0/slot",
        ),
    ] {
        assert!(why.contains(part), "{why}");
    }
}

#[test]
fn what_may_be_left_out_may_be_null() {
    let project = Project::structs();
    let mut value = project.example();
    value["description"] = Value::Null;
    value["displayName"] = Value::Null;
    value["meta"] = Value::Null;
    for part in ["doc", "default", "slot"] {
        value["fields"][1][part] = Value::Null;
    }
    let written = json_of(&project.check(&value).unwrap());
    assert_eq!(written["displayName"], "PlayerStats");
    assert_eq!(written["fields"][1]["slot"], 1);
}

#[test]
fn a_type_without_a_display_name_is_read_with_its_name() {
    let project = Project::structs();
    let mut value = project.example();
    value.as_object_mut().unwrap().remove("displayName");
    std::fs::write(project.path(), value.to_string()).unwrap();
    let read = load_project_types(project.folder.path());
    assert!(read.problems.is_empty(), "{:?}", read.problems);
    assert_eq!(read.structs[0].display_name, "PlayerStats");
}

#[test]
fn a_struct_that_no_variable_can_have_is_told_of() {
    let project = Project::structs();
    let mut value = project.example();
    // `Vec3` has no zero of its own that could stand beside the 100.
    value["fields"][1]["type"] = json!({ "kind": "Path", "path": "Vec3" });
    let checked = project.check(&value).unwrap();
    assert!(checked.works());
    assert_eq!(checked.problems.len(), 1, "{:?}", checked.problems);
    assert!(checked.problems[0].message.contains("nickname"));
}

#[test]
fn numbers_that_move_the_fields_are_told_of() {
    let project = Project::structs();
    let mut value = project.example();
    // By place, `b` and `c` count as 1 and 2; `a` is 1 too, and comes first.
    let field =
        |name: &str| json!({ "name": name, "type": { "kind": "Primitive", "name": "f64" } });
    value["fields"] = json!([field("a"), field("b"), field("c")]);
    let unnumbered = project.check(&value).unwrap();
    assert_eq!(unnumbered.problems, []);

    value["fields"][0]["slot"] = json!(1);
    std::fs::write(project.path(), value.to_string()).unwrap();
    let checked = project.check(&value).unwrap();
    let told = &checked.problems[0];
    assert_eq!((told.level, &*told.at), (ProblemLevel::Warning, "/fields"));
    assert!(told.message.contains("a, b, c"), "{}", told.message);
}

#[test]
fn a_file_is_not_its_own_double_however_it_is_spelled() {
    let project = Project::structs();
    project.put(&project.example());
    let relative = if cfg!(windows) {
        "Stats.Struct.json"
    } else {
        "./stats.struct.json"
    };
    let file = AssetFile {
        project: project.folder.path().to_owned(),
        path: project.folder.path().join(relative),
        relative: relative.to_owned(),
    };
    let checked = (project.format.check)(&file, &project.example().to_string()).unwrap();
    assert_eq!(checked.problems, []);
}

#[test]
fn rows_keep_their_numbers_and_new_ones_get_unused_ones() {
    let project = Project::enums();
    project.put(&project.example());
    // `Locked` (2) goes, `Ajar` comes first, and nothing says a number.
    let mut value = project.example();
    value["variants"] = json!([{ "name": "Ajar" }, { "name": "Open" }, { "name": "Closed" }]);
    let written = json_of(&project.check(&value).unwrap());
    let numbers: Vec<_> = (0..3)
        .map(|n| written["variants"][n]["value"].clone())
        .collect();
    assert_eq!(numbers, [json!(3), json!(1), json!(0)]);

    // Another number for a name that has one is told of, and one for two is wrong.
    value["variants"] = json!([{ "name": "Closed", "value": 1 }, { "name": "Open" }]);
    let checked = project.check(&value).unwrap();
    assert_eq!(checked.problems[0].at, "/variants/0/value");
    assert_eq!(checked.problems[0].level, ProblemLevel::Warning);
    value["variants"] = json!([{ "name": "A", "value": 1 }, { "name": "B", "value": 1 }]);
    assert!(!project.check(&value).unwrap().works());
}

#[test]
fn no_enum_becomes_one_that_its_editor_cannot_open() {
    let project = Project::enums();
    let mut value = project.example();
    let data = json!({ "kind": "Primitive", "name": "f64" });
    value["variants"][1]["payload"] = data.clone();
    // No file yet, and one without data.
    for _ in 0..2 {
        let checked = project.check(&value).unwrap();
        assert!(!checked.works());
        assert_eq!(checked.problems[0].at, "/variants/1/payload");
        project.put(&project.example());
    }

    // One that has some, written by hand, can still be changed.
    std::fs::write(project.path(), value.to_string()).unwrap();
    value["description"] = json!("Of one door.");
    let checked = project.check(&value).unwrap();
    assert!(checked.works(), "{:?}", checked.problems);
    assert_eq!(json_of(&checked)["variants"][1]["payload"], data);
}

#[test]
fn what_scripts_cannot_use_is_told_of() {
    let project = Project::structs();
    let mut value = project.example();
    value["fields"][0]["default"] = json!("many");
    value["fields"][1]["type"] = json!({ "kind": "Path", "path": "Nowhere" });
    let checked = project.check(&value).unwrap();
    let at: Vec<_> = checked.problems.iter().map(|p| p.at.as_str()).collect();
    assert_eq!(at, ["/fields/0/default", "/fields/1/type"]);
    assert!(checked.works());

    let other = project.folder.path().join("other.struct.json");
    std::fs::write(other, project.example().to_string()).unwrap();
    let checked = project.check(&project.example()).unwrap();
    assert!(!checked.works());
    assert_eq!(checked.problems[0].at, "/name");
}

#[gpui::test]
fn an_open_type_is_replaced_whole_and_saved(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    cx.update(ui::init);
    let project = Project::structs();
    let path = project.path();
    let mut value = project.example();
    // What the form does not show.
    value["description"] = json!("Of one player.");
    value["displayName"] = json!("Stats");
    value["fields"][0]["doc"] = json!("In points.");
    value["fields"][0]["default"] = json!(100);
    // The box of a default has one line.
    value["fields"][1]["default"] = json!("Ann\nLee");
    let first = project.put(&value);
    let (opened, root) = (path.clone(), project.folder.path().to_owned());
    let (editor, cx) =
        cx.add_window_view(move |window, cx| TypeEditor::open(opened, Some(root), window, cx));

    let tools = project.format.editor.unwrap();
    let look = |cx: &mut VisualTestContext| {
        cx.run_until_parked();
        match cx.update(|_, cx| (tools.look)(&path, cx)) {
            Some(OpenAssetState::Ready { text, saved, .. }) => (text, saved),
            other => panic!("{other:?}"),
        }
    };
    assert_eq!(look(cx), (first.clone(), true));

    value["fields"][0]["doc"] = json!("In hearts.");
    value["fields"][1]["visibility"] = json!("private");
    value["fields"].as_array_mut().unwrap().reverse();
    let next = project.check(&value).unwrap().text;
    cx.update(|_, cx| (tools.replace)(&path, &next, cx))
        .unwrap();
    cx.run_until_parked();
    ui_common::document_io::wait_for_writes();
    assert_eq!(look(cx), (next.clone(), true));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), next);

    // One step of undo, with what the form does not show.
    editor.update_in(cx, |editor, window, cx| editor.step(false, window, cx));
    assert_eq!(look(cx), (first.clone(), false));
    editor.update_in(cx, |editor, window, cx| editor.step(false, window, cx));
    assert_eq!(look(cx), (first, false), "there was one step");
    editor.update_in(cx, |editor, window, cx| editor.step(true, window, cx));
    assert_eq!(look(cx), (next, false));
}

#[gpui::test]
fn a_half_typed_type_is_unsaved_and_not_unreadable(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    cx.update(|cx| {
        ui::init(cx);
        plugin_editor_api::bind_undo_keys(cx);
    });
    let project = Project::structs();
    let path = project.path();
    let first = project.put(&project.example());
    let (opened, root) = (path.clone(), project.folder.path().to_owned());
    let (editor, cx) =
        cx.add_window_view(move |window, cx| TypeEditor::open(opened, Some(root), window, cx));
    cx.run_until_parked();

    // A field without a name cannot be saved yet.
    editor.update_in(cx, |editor, window, cx| editor.add_row(window, cx));
    cx.run_until_parked();
    let tools = project.format.editor.unwrap();
    let look = |cx: &mut VisualTestContext| match cx.update(|_, cx| (tools.look)(&path, cx)) {
        Some(OpenAssetState::Ready { text, saved, .. }) => (text, saved),
        other => panic!("{other:?}"),
    };
    let (text, saved) = look(cx);
    assert!(!saved);
    let text: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(text["fields"][2]["name"], "");

    cx.simulate_keystrokes("secondary-z");
    cx.run_until_parked();
    assert_eq!(look(cx).0, first);
}
