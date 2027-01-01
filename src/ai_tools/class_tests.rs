//! `blueprint_inspect` and `blueprint_edit` against an editor on a class of
//! its own.

use std::path::{Path, PathBuf};
use std::time::Duration;

// Named one by one: a glob would bring in gpui's own `test` attribute.
use gpui::{AppContext as _, Entity, TestAppContext, WindowHandle};
use plugin_editor_api::HistoryView as _;
use serde_json::{json, Value};

use crate::ai_tools::execute_compiled_tool;
use crate::core::graph::EventDefinition;
use crate::editor::panel::BlueprintEditorPanel;
use crate::io::formats::{serialize_blueprint_asset, BlueprintAsset};

pub(super) struct Open {
    class: PathBuf,
    window: WindowHandle<gpui::Empty>,
    panel: Entity<BlueprintEditorPanel>,
}

impl Open {
    /// An editor that has read an empty class.
    pub(super) fn new(cx: &mut TestAppContext, name: &str) -> Self {
        cx.executor().allow_parking();
        cx.update(ui::init);
        let class = std::env::temp_dir()
            .join(format!("blueprint_class_{name}_{}", std::process::id()))
            .join("Lift.class");
        std::fs::create_dir_all(&class).unwrap();
        std::fs::write(
            class.join("graph_save.json"),
            serialize_blueprint_asset(&BlueprintAsset::new()).unwrap(),
        )
        .unwrap();
        let window = cx.add_window(|_, _| gpui::Empty);
        let panel = window
            .update(cx, |_, window, cx| {
                cx.new(|cx| BlueprintEditorPanel::new_with_path(class.clone(), window, cx).unwrap())
            })
            .unwrap();
        for _ in 0..1000 {
            cx.run_until_parked();
            if !panel.read_with(cx, |panel, _| panel.file_loading) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(panel.read_with(cx, |panel, _| panel.load_error.is_none()));
        Self {
            class,
            window,
            panel,
        }
    }

    fn call(
        &self,
        cx: &mut TestAppContext,
        tool: &'static str,
        args: Value,
    ) -> Result<Value, String> {
        call(cx, &self.class, tool, args)
    }

    pub(super) fn edit(&self, cx: &mut TestAppContext, steps: Value) -> Result<Value, String> {
        self.call(cx, "blueprint_edit", json!({ "steps": steps }))
    }

    pub(super) fn inspect(&self, cx: &mut TestAppContext) -> Value {
        self.call(cx, "blueprint_inspect", json!({})).unwrap()
    }

    /// Read or change the editor itself, past the tools.
    pub(super) fn with_panel<R>(
        &self,
        cx: &mut TestAppContext,
        f: impl FnOnce(&mut BlueprintEditorPanel) -> R,
    ) -> R {
        self.panel.update(cx, |panel, _| f(panel))
    }

    /// A graph of the class as it is now; `None` for the main graph.
    pub(super) fn graph(
        &self,
        cx: &mut TestAppContext,
        id: Option<&str>,
    ) -> graphy::GraphDescription {
        self.panel.read_with(cx, |panel, cx| {
            let graphs = panel.class_graphs(cx).into_iter();
            let found = graphs.into_iter().find(|(i, _)| i.as_deref() == id);
            found.expect("the class has the graph").1
        })
    }

    pub(super) fn step(&self, cx: &mut TestAppContext, forward: bool) {
        self.window
            .update(cx, |_, window, cx| {
                self.panel.update(cx, |panel, cx| {
                    if forward {
                        panel.redo(window, cx);
                    } else {
                        panel.undo(window, cx);
                    }
                })
            })
            .unwrap();
        cx.run_until_parked();
    }

    fn vars_file(&self) -> String {
        std::fs::read_to_string(self.class.join("vars_save.json")).unwrap_or_default()
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(self.class.parent().unwrap());
    }
}

fn call(
    cx: &mut TestAppContext,
    class: &Path,
    tool: &'static str,
    args: Value,
) -> Result<Value, String> {
    let class = class.to_path_buf();
    let worker = std::thread::spawn(move || {
        execute_compiled_tool(&class, tool, args).map_err(|error| error.to_string())
    });
    while !worker.is_finished() {
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    worker.join().unwrap()
}

/// What is in the class: its variables and components, without the rest.
fn contents(inspected: &Value) -> (Value, Value) {
    (
        inspected["variables"]["items"].clone(),
        inspected["components"]["items"].clone(),
    )
}

/// A component class that every build of this crate has.
fn component() -> &'static str {
    let name = "SaveGameComponent";
    // Naming the type keeps its registration linked in.
    let _ = std::any::type_name::<pulsar_class::SaveGameComponent>();
    assert!(pulsar_reflection::REGISTRY.has_class(name));
    name
}

#[gpui::test]
fn every_kind_of_step_changes_the_class_in_one_undo_step(cx: &mut TestAppContext) {
    let open = Open::new(cx, "steps");
    let empty = contents(&open.inspect(cx));

    let added = open
        .edit(
            cx,
            json!([
                { "add_variable": { "name": "speed", "type": "f32", "default": 2.5 } },
                { "add_variable": { "name": "open", "type": "bool", "replicated": "everyone", "saved": false } },
                { "add_component": { "class": component() } },
                { "add_component": { "class": component(), "properties": { "saved": false }, "enabled": false } },
            ]),
        )
        .unwrap();
    assert_eq!(added["undo_steps"], 1, "{added}");
    assert_eq!(added["variables_written"], true);
    let first = added["steps"][2]["added_component"].clone();
    let second = added["steps"][3]["added_component"].clone();

    let listed = open.inspect(cx);
    assert_eq!(listed["variables"]["count"], 2);
    assert_eq!(listed["variables"]["items"][0]["default"], "2.5");
    assert_eq!(listed["variables"]["items"][1]["replicated"], "everyone");
    assert_eq!(listed["variables"]["items"][1]["saved"], false);
    assert_eq!(listed["components"]["items"][1]["enabled"], false);
    let one = open
        .call(cx, "blueprint_inspect", json!({ "component": second }))
        .unwrap();
    assert_eq!(one["component"]["properties"][0]["value"], false, "{one}");
    assert!(open.vars_file().contains("speed"));

    let changed = open
        .edit(
            cx,
            json!([
                { "set_variable": { "name": "speed", "default": null, "replicated": "owner" } },
                { "remove_variable": { "name": "open" } },
                { "set_component": { "component": second, "parent": first, "enabled": true, "properties": { "saved": true } } },
            ]),
        )
        .unwrap();
    assert_eq!(changed["undo_steps"], 1, "{changed}");
    let listed = open.inspect(cx);
    assert_eq!(listed["variables"]["count"], 1);
    assert_eq!(listed["variables"]["items"][0]["default"], Value::Null);
    assert_eq!(listed["components"]["items"][1]["parent"], first);
    let one = open
        .call(cx, "blueprint_inspect", json!({ "component": second }))
        .unwrap();
    assert_eq!(one["component"]["properties"][0]["name"], "saved", "{one}");

    // Removing the parent leaves the child under none.
    open.edit(cx, json!([{ "remove_component": { "component": first } }]))
        .unwrap();
    let last = contents(&open.inspect(cx));
    assert_eq!(last.1[0]["parent"], Value::Null);

    // Each call is one step, and takes both lists back together.
    open.step(cx, false);
    open.step(cx, false);
    let after_first = contents(&open.inspect(cx));
    assert_eq!(after_first.0.as_array().unwrap().len(), 2);
    assert_eq!(after_first.1.as_array().unwrap().len(), 2);
    open.step(cx, false);
    assert_eq!(contents(&open.inspect(cx)), empty);
    assert!(!open.vars_file().contains("speed"));
    for _ in 0..3 {
        open.step(cx, true);
    }
    assert_eq!(contents(&open.inspect(cx)), last);
    assert!(open.vars_file().contains("speed"));
}

#[gpui::test]
fn a_step_that_cannot_be_done_is_named_and_nothing_changes(cx: &mut TestAppContext) {
    let open = Open::new(cx, "refused");
    let component = component();
    open.edit(
        cx,
        json!([
            { "add_variable": { "name": "speed", "type": "f32" } },
            { "add_component": { "class": component } },
            { "add_component": { "class": component } },
        ]),
    )
    .unwrap();
    let before = contents(&open.inspect(cx));
    let file = open.vars_file();
    let id = before.1[0]["id"].clone();

    for (step, why) in [
        (
            json!({ "add_variable": { "name": "SPEED", "type": "f32" } }),
            "is taken",
        ),
        (
            json!({ "add_variable": { "name": "2nd", "type": "f32" } }),
            "not a valid",
        ),
        (
            json!({ "add_variable": { "name": "a b", "type": "f32" } }),
            "not a valid",
        ),
        (
            json!({ "add_variable": { "name": "x", "type": "Nothing" } }),
            "no variable type",
        ),
        (
            json!({ "add_variable": { "name": "x", "type": "i32", "default": "much" } }),
            "not a valid i32",
        ),
        (
            json!({ "add_variable": { "name": "x", "type": "i32", "on_change": "gone" } }),
            "no custom event",
        ),
        (
            json!({ "add_variable": { "name": "x", "type": "i32", "colour": 1 } }),
            "unknown field",
        ),
        (
            json!({ "rename_variable": { "name": "speed" } }),
            "unknown variant",
        ),
        (
            json!({ "set_variable": { "name": "gone", "saved": true } }),
            "no variable",
        ),
        (
            json!({ "set_variable": { "name": "speed" } }),
            "nothing to set",
        ),
        (
            json!({ "remove_variable": { "name": "gone" } }),
            "no variable",
        ),
        (
            json!({ "add_component": { "class": "Nothing" } }),
            "no component class",
        ),
        (
            json!({ "add_component": { "class": "ClassInstance" } }),
            "no component class",
        ),
        (
            json!({ "add_component": { "class": component, "properties": { "gone": 1 } } }),
            "no property",
        ),
        (
            json!({ "add_component": { "class": component, "properties": { "saved": "yes" } } }),
            "is no value",
        ),
        (
            json!({ "set_component": { "component": component, "enabled": false } }),
            "several",
        ),
        (
            json!({ "set_component": { "component": id, "parent": id } }),
            "under itself",
        ),
        (
            json!({ "remove_component": { "component": "inherited" } }),
            "not a component of this class",
        ),
    ] {
        // After a step that could be done, which must not stay.
        let error = open
            .edit(
                cx,
                json!([{ "add_variable": { "name": "kept", "type": "bool" } }, step]),
            )
            .expect_err(why);
        assert!(
            error.contains("Step 2") && error.contains(why),
            "{why}: {error}"
        );
        assert_eq!(contents(&open.inspect(cx)), before, "{why}");
        assert_eq!(open.vars_file(), file, "{why}");
    }
    assert!(open.edit(cx, json!([])).is_err());

    // Nothing of the above is a step to undo.
    open.step(cx, false);
    assert_eq!(open.inspect(cx)["variables"]["count"], 0);
    assert!(!open
        .panel
        .read_with(cx, |panel, cx| panel.timeline(cx).can_undo()));
}

#[gpui::test]
fn a_write_that_fails_leaves_the_class_as_it_was(cx: &mut TestAppContext) {
    let open = Open::new(cx, "unwritable");
    let component = component();
    // A folder where the file belongs: the file cannot be written.
    std::fs::create_dir(open.class.join("vars_save.json")).unwrap();
    let error = open
        .edit(
            cx,
            json!([
                { "add_component": { "class": component } },
                { "add_variable": { "name": "speed", "type": "f32" } },
            ]),
        )
        .expect_err("the variables could not be written");
    assert!(error.contains("Nothing was changed"), "{error}");
    let listed = open.inspect(cx);
    assert_eq!(listed["variables"]["count"], 0);
    assert_eq!(listed["components"]["count"], 0);
    assert!(!open
        .panel
        .read_with(cx, |panel, cx| panel.timeline(cx).can_undo()));
}

fn property(open: &Open, cx: &mut TestAppContext, id: &Value, name: &str) -> Value {
    let one = open
        .call(cx, "blueprint_inspect", json!({ "component": id }))
        .unwrap();
    let properties = one["component"]["properties"].as_array().unwrap();
    properties
        .iter()
        .find(|property| property["name"] == name)
        .unwrap()["value"]
        .clone()
}

#[gpui::test]
fn a_value_read_can_be_written_back_and_is_saved(cx: &mut TestAppContext) {
    let open = Open::new(cx, "values");
    let _ = std::any::type_name::<pulsar_class::ReplicationComponent>();
    let added = open
        .edit(
            cx,
            json!([
                { "add_component": { "class": "ReplicationComponent" } },
                { "add_component": { "class": component() } },
            ]),
        )
        .unwrap();
    let first = added["steps"][0]["added_component"].clone();
    let second = added["steps"][1]["added_component"].clone();

    // An enum: as read by default, and as a class file stores it, by name.
    let default = property(&open, cx, &first, "seen_by");
    open.edit(
        cx,
        json!([{ "set_component": { "component": first, "properties": { "seen_by": default } } }]),
    )
    .unwrap();
    open.panel.update(cx, |panel, cx| {
        panel.edit_components("Blueprint.Undo.EditComponent", None, cx, |prefab| {
            prefab.components[0].data["seen_by"] = json!("Everyone");
        });
    });
    let everyone = property(&open, cx, &first, "seen_by");
    open.edit(
        cx,
        json!([{ "set_component": { "component": first, "properties": { "seen_by": everyone } } }]),
    )
    .unwrap();
    assert_eq!(property(&open, cx, &first, "seen_by"), everyone);

    open.edit(
        cx,
        json!([{ "set_component": { "component": second, "parent": first } }]),
    )
    .unwrap();
    let error = open
        .edit(
            cx,
            json!([
                { "set_component": { "component": second, "parent": null } },
                { "set_component": { "component": first, "parent": second } },
            ]),
        )
        .expect_err("a later parent");
    assert!(error.contains("listed before"), "{error}");

    open.call(cx, "blueprint_save", json!({})).unwrap();
    let saved = std::fs::read_to_string(open.class.join("prefab.json")).unwrap();
    assert!(saved.contains(pulsar_class::PARENT_INDEX_KEY), "{saved}");
    assert!(saved.contains(second.as_str().unwrap()), "{saved}");
}

#[gpui::test]
fn variables_of_one_name_events_and_shared_objects(cx: &mut TestAppContext) {
    let open = Open::new(cx, "told_apart");
    open.edit(
        cx,
        json!([
            { "add_variable": { "name": "speed", "type": "f32" } },
            { "add_component": { "class": component() } },
            { "add_component": { "class": component() } },
            { "add_component": { "class": component() } },
        ]),
    )
    .unwrap();
    // Nothing to change is no undo step.
    let same = open
        .edit(
            cx,
            json!([{ "set_variable": { "name": "speed", "saved": true } }]),
        )
        .unwrap();
    assert_eq!(same["undo_steps"], 0, "{same}");

    // What the panel allows and the steps must cope with.
    open.panel.update(cx, |panel, _| {
        let mut twin = panel.class_variables[0].clone();
        twin.id = "twin".into();
        panel.class_variables.push(twin);
        panel.local_event_defs.push(EventDefinition {
            uid: "far".into(),
            name: "Far".into(),
            fields: Vec::new(),
            return_type: Default::default(),
            runs_on: graphy_blueprint::EventRunsOn::Server,
            unreliable: false,
        });
        panel.prefab_asset.components[2].data[pulsar_class::SAME_OBJECT_KEY] =
            json!(panel.prefab_asset.components[1].slot_id);
    });
    let listed = open.inspect(cx);
    let other = listed["components"]["items"][0]["id"].clone();
    let host = listed["components"]["items"][1]["id"].clone();
    let shared = listed["components"]["items"][2]["id"].clone();
    for (step, why) in [
        (json!({ "remove_variable": { "name": "speed" } }), "several"),
        (
            json!({ "set_variable": { "name": "twin", "on_change": "Far" } }),
            "another machine",
        ),
        (
            json!({ "set_component": { "component": shared, "parent": other } }),
            "shares the object",
        ),
    ] {
        let error = open.edit(cx, json!([step])).expect_err(why);
        assert!(error.contains(why), "{why}: {error}");
    }
    open.edit(cx, json!([{ "remove_variable": { "name": "twin" } }]))
        .unwrap();
    assert_eq!(open.inspect(cx)["variables"]["count"], 1);

    // With its host removed the sharer is the object, and takes a parent.
    open.edit(
        cx,
        json!([
            { "remove_component": { "component": host } },
            { "set_component": { "component": shared, "parent": other } },
        ]),
    )
    .unwrap();
    assert_eq!(open.inspect(cx)["components"]["items"][1]["parent"], other);
}

#[gpui::test]
fn an_edit_takes_no_other_file_for_the_class(cx: &mut TestAppContext) {
    let open = Open::new(cx, "target");
    let level = open.class.with_file_name("Arena.level");
    let error = call(
        cx,
        &level,
        "blueprint_edit",
        json!({ "steps": [{ "add_variable": { "name": "x", "type": "f32" } }] }),
    )
    .expect_err("a level is no class");
    assert!(error.contains("Name the Blueprint"), "{error}");
    assert_eq!(open.inspect(cx)["variables"]["count"], 0);
}

#[gpui::test]
fn a_class_that_is_not_open_is_refused(cx: &mut TestAppContext) {
    let open = Open::new(cx, "closed");
    let other = open.class.with_file_name("Other.class");
    for (tool, args) in [
        ("blueprint_inspect", json!({})),
        (
            "blueprint_edit",
            json!({ "steps": [{ "add_variable": { "name": "x", "type": "f32" } }] }),
        ),
    ] {
        assert!(call(cx, &other, tool, args).is_err(), "{tool}");
    }
    assert_eq!(open.inspect(cx)["variables"]["count"], 0);
}
