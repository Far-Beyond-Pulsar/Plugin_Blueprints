//! The traits of `blueprint_inspect` and `blueprint_edit`, against an editor
//! on a class of a project of its own.

use std::path::PathBuf;
use std::time::Duration;

// Named one by one: a glob would bring in gpui's own `test` attribute.
use gpui::{AppContext as _, Entity, TestAppContext, WindowHandle};
use plugin_editor_api::HistoryView as _;
use serde_json::{json, Value};

use crate::ai_tools::execute_compiled_tool;
use crate::editor::panel::BlueprintEditorPanel;
use crate::io::formats::{serialize_blueprint_asset, BlueprintAsset};

struct Project {
    root: PathBuf,
    class: PathBuf,
    window: WindowHandle<gpui::Empty>,
    panel: Entity<BlueprintEditorPanel>,
}

/// A trait file whose methods take and return nothing.
fn trait_file(name: &str, methods: &[&str], supertraits: &[&str]) -> String {
    let methods: Vec<Value> = methods
        .iter()
        .map(|method| json!({ "name": method, "signature": { "params": [] } }))
        .collect();
    json!({
        "schemaVersion": 1, "typeKind": "trait", "id": format!("test-{name}"),
        "name": name, "displayName": name, "methods": methods,
        "supertraits": supertraits, "meta": {},
    })
    .to_string()
}

impl Project {
    /// An editor on a class with `graph`, in a project with four traits:
    /// `Burnable`, `Campfire` which extends it, `Wet`, and `Broken` which
    /// extends one that is not there.
    fn new(cx: &mut TestAppContext, name: &str, graph: BlueprintAsset) -> Self {
        cx.executor().allow_parking();
        cx.update(ui::init);
        let root =
            std::env::temp_dir().join(format!("blueprint_traits_{name}_{}", std::process::id()));
        let traits = root.join("types").join("traits");
        let class = root.join("src").join("classes").join("Lift.class");
        std::fs::create_dir_all(&traits).unwrap();
        std::fs::create_dir_all(&class).unwrap();
        std::fs::write(root.join("Pulsar.toml"), "").unwrap();
        for (file, text) in [
            ("burnable", trait_file("Burnable", &["on_burn"], &[])),
            (
                "campfire",
                trait_file("Campfire", &["on_light"], &["test-Burnable"]),
            ),
            ("wet", trait_file("Wet", &["on_soak"], &[])),
            ("broken", trait_file("Broken", &[], &["test-Gone"])),
        ] {
            std::fs::write(traits.join(format!("{file}.trait.json")), text).unwrap();
        }
        std::fs::write(
            class.join("graph_save.json"),
            serialize_blueprint_asset(&graph).unwrap(),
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
            root,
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
        let class = self.class.clone();
        let worker = std::thread::spawn(move || {
            execute_compiled_tool(&class, tool, args).map_err(|error| error.to_string())
        });
        while !worker.is_finished() {
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(5));
        }
        worker.join().unwrap()
    }

    fn edit(&self, cx: &mut TestAppContext, steps: Value) -> Result<Value, String> {
        self.call(cx, "blueprint_edit", json!({ "steps": steps }))
    }

    fn traits(&self, cx: &mut TestAppContext) -> Value {
        self.call(cx, "blueprint_inspect", json!({})).unwrap()["traits"].clone()
    }

    fn implemented(&self, cx: &mut TestAppContext) -> Vec<String> {
        self.traits(cx)["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["name"].as_str().unwrap().to_owned())
            .collect()
    }

    fn step(&self, cx: &mut TestAppContext, forward: bool) {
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

    fn graph_file(&self) -> String {
        std::fs::read_to_string(self.class.join("graph_save.json")).unwrap()
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[gpui::test]
fn adding_and_removing_a_trait_is_an_undo_step_and_saves_nothing(cx: &mut TestAppContext) {
    let project = Project::new(cx, "undo", BlueprintAsset::new());
    let saved = project.graph_file();
    let listed = project.traits(cx);
    assert_eq!(listed["count"], 0, "{listed}");
    assert!(
        listed["available"]["count"].as_u64().unwrap() >= 4,
        "{listed}"
    );

    let added = project
        .edit(cx, json!([{ "add_trait": { "trait": "Campfire" } }]))
        .unwrap();
    assert_eq!(added["undo_steps"], 1, "{added}");
    assert_eq!(added["unsaved_changes"], true);
    assert_eq!(project.graph_file(), saved, "nothing is saved");

    let listed = project.traits(cx);
    let methods = listed["items"][0]["methods"].as_array().unwrap();
    let names: Vec<_> = methods.iter().map(|m| m["name"].clone()).collect();
    assert_eq!(names, [json!("on_light"), json!("on_burn")], "{listed}");
    assert_eq!(methods[1]["from"], "Burnable");
    assert_eq!(methods[0]["handled"], false);

    project.step(cx, false);
    assert!(project.implemented(cx).is_empty());
    project.step(cx, true);
    assert_eq!(project.implemented(cx), ["Campfire"]);

    let removed = project
        .edit(
            cx,
            json!([{ "remove_trait": { "trait": "test-Campfire" } }]),
        )
        .unwrap();
    assert_eq!(removed["undo_steps"], 1, "{removed}");
    assert!(project.implemented(cx).is_empty());
    project.step(cx, false);
    assert_eq!(project.implemented(cx), ["Campfire"]);

    // A person's Add and Remove are the same kind of step.
    project
        .panel
        .update(cx, |panel, cx| panel.add_implemented_trait("test-Wet", cx));
    assert_eq!(project.implemented(cx), ["Campfire", "Wet"]);
    project.step(cx, false);
    assert_eq!(project.implemented(cx), ["Campfire"]);
    project.panel.update(cx, |panel, cx| {
        panel.remove_implemented_trait("test-Campfire", cx)
    });
    assert!(project.implemented(cx).is_empty());
    project.step(cx, false);
    assert_eq!(project.implemented(cx), ["Campfire"]);
    assert_eq!(project.graph_file(), saved);
}

#[gpui::test]
fn a_trait_step_that_cannot_be_done_changes_nothing(cx: &mut TestAppContext) {
    let project = Project::new(cx, "refused", BlueprintAsset::new());
    for (steps, why) in [
        (json!([{ "add_trait": { "trait": "Nothing" } }]), "no trait"),
        (json!([{ "add_trait": { "trait": "Broken" } }]), "test-Gone"),
        (
            json!([{ "add_trait": { "trait": "Wet" } }, { "add_trait": { "trait": "Wet" } }]),
            "already implements",
        ),
        (
            json!([{ "add_trait": { "trait": "Campfire" } }, { "add_trait": { "trait": "Burnable" } }]),
            "through `Campfire`",
        ),
        (
            json!([{ "add_trait": { "trait": "Campfire" } }, { "remove_trait": { "trait": "Burnable" } }]),
            "comes with `Campfire`",
        ),
        (
            json!([{ "remove_trait": { "trait": "Wet" } }]),
            "does not implement",
        ),
    ] {
        let error = project.edit(cx, steps).expect_err(why);
        assert!(error.contains(why), "{why}: {error}");
        assert!(error.contains("Nothing was changed"), "{error}");
        assert!(project.implemented(cx).is_empty(), "{why}");
    }
    assert!(!project
        .panel
        .read_with(cx, |panel, cx| panel.timeline(cx).can_undo()));
}

#[gpui::test]
fn removing_a_trait_names_the_nodes_and_events_that_used_it(cx: &mut TestAppContext) {
    let mut graph = BlueprintAsset::new();
    let node = serde_json::from_value(json!({
        "id": "handler", "node_type": "event::on::Lift.on_burn",
        "position": { "x": 0.0, "y": 0.0 }, "properties": {},
    }))
    .unwrap();
    graph.main_graph.nodes.insert("handler".into(), node);
    let project = Project::new(cx, "used", graph);

    project
        .edit(cx, json!([{ "add_trait": { "trait": "Burnable" } }]))
        .unwrap();
    let method = project.traits(cx)["items"][0]["methods"][0].clone();
    assert_eq!(method["handled"], true, "{method}");
    assert_eq!(method["nodes"][0]["node"], "handler");

    let removed = project
        .edit(cx, json!([{ "remove_trait": { "trait": "Burnable" } }]))
        .unwrap();
    assert_eq!(
        removed["steps"][0]["orphaned_nodes"],
        json!([{ "method": "on_burn", "graph": "main", "node": "handler" }]),
        "{removed}"
    );
    project.step(cx, false);

    // A custom event of the name also handles the method, and keeps the node.
    project.panel.update(cx, |panel, cx| {
        panel.create_event_def("on_burn".into(), String::new(), cx);
    });
    let removed = project
        .edit(cx, json!([{ "remove_trait": { "trait": "Burnable" } }]))
        .unwrap();
    assert_eq!(
        removed["steps"][0]["orphaned_nodes"],
        json!([]),
        "{removed}"
    );
    assert_eq!(removed["steps"][0]["events"][0]["custom_event"], "on_burn");
}
