//! The traits of `blueprint_inspect` and `blueprint_edit`, against an editor
//! on a class of a project of its own.

use std::path::PathBuf;
use std::time::Duration;

// Named one by one: a glob would bring in gpui's own `test` attribute.
use gpui::{AppContext as _, Entity, TestAppContext, WindowHandle};
use plugin_editor_api::HistoryView as _;
use serde_json::{json, Value};

use super::trait_steps::{ProjectTraits, Traits};
use crate::ai_tools::execute_compiled_tool;
use crate::editor::panel::BlueprintEditorPanel;
use crate::io::formats::BlueprintAsset;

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
            crate::io::save_load::serialize_blueprint_asset(&graph).unwrap(),
        )
        .unwrap();
        // The palette makes it too, a moment after the class opens.
        pulsar_traits::TraitIndex::rebuild(&root).unwrap();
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

    /// The declared trait ids and paths, as the editor holds them.
    fn declarations(&self, cx: &mut TestAppContext) -> (Vec<String>, Vec<String>) {
        self.panel.read_with(cx, |panel, _| {
            let metadata = &panel.blueprint_metadata;
            (
                metadata.implemented_trait_ids.clone(),
                metadata.implemented_traits.clone(),
            )
        })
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

const WET_PATH: &str = "types/traits/wet.trait.json";

fn add_node(graph: &mut BlueprintAsset, id: &str, node_type: &str) {
    let node = serde_json::from_value(json!({
        "id": id, "node_type": node_type,
        "position": { "x": 0.0, "y": 0.0 }, "properties": {},
    }))
    .unwrap();
    graph.main_graph.nodes.insert(id.into(), node);
}

#[gpui::test]
fn removing_a_trait_that_is_gone_takes_its_id_and_path(cx: &mut TestAppContext) {
    let project = Project::new(cx, "gone", BlueprintAsset::new());
    project
        .edit(cx, json!([{ "add_trait": { "trait": "Wet" } }]))
        .unwrap();
    let declared = project.declarations(cx);
    assert_eq!(declared.0, ["test-Wet"]);
    assert_eq!(declared.1, [WET_PATH]);

    std::fs::remove_file(project.root.join(WET_PATH)).unwrap();
    pulsar_traits::TraitIndex::rebuild(&project.root).unwrap();

    for reference in ["test-Wet", WET_PATH] {
        let removed = project
            .edit(cx, json!([{ "remove_trait": { "trait": reference } }]))
            .unwrap();
        assert_eq!(removed["steps"][0]["missing"], true, "{removed}");
        assert!(removed["steps"][0]["still_missing"].is_null(), "{removed}");
        assert_eq!(project.declarations(cx), (Vec::new(), Vec::new()));
        project.step(cx, false);
        assert_eq!(project.declarations(cx), declared);
    }
}

#[gpui::test]
fn a_path_only_class_gets_its_declaration_back_with_undo(cx: &mut TestAppContext) {
    let project = Project::new(cx, "legacy", BlueprintAsset::new());
    project.panel.update(cx, |panel, _| {
        panel.blueprint_metadata.implemented_traits = vec![WET_PATH.to_owned()];
    });
    let declared = project.declarations(cx);
    project
        .edit(cx, json!([{ "remove_trait": { "trait": "Wet" } }]))
        .unwrap();
    assert_eq!(project.declarations(cx), (Vec::new(), Vec::new()));
    project.step(cx, false);
    assert_eq!(project.declarations(cx), declared);
}

#[gpui::test]
fn saving_after_adding_a_trait_writes_its_id_and_path(cx: &mut TestAppContext) {
    let project = Project::new(cx, "saved", BlueprintAsset::new());
    project
        .edit(cx, json!([{ "add_trait": { "trait": "Wet" } }]))
        .unwrap();
    project.call(cx, "blueprint_save", json!({})).unwrap();
    let file = project.graph_file();
    assert!(file.contains("test-Wet"), "{file}");
    assert!(file.contains(WET_PATH), "{file}");
}

#[gpui::test]
fn a_method_is_handled_only_as_the_trait_asks(cx: &mut TestAppContext) {
    let mut graph = BlueprintAsset::new();
    add_node(&mut graph, "handler", "event::on::Lift.on_burn");
    let project = Project::new(cx, "spelt", graph);
    project
        .edit(cx, json!([{ "add_trait": { "trait": "Burnable" } }]))
        .unwrap();

    // A custom event spelt otherwise does not keep the node's event declared.
    let (uid, _) = project.panel.update(cx, |panel, cx| {
        panel.create_event_def("OnBurn".into(), String::new(), cx)
    });
    let removed = project
        .edit(cx, json!([{ "remove_trait": { "trait": "Burnable" } }]))
        .unwrap();
    assert_eq!(
        removed["steps"][0]["orphaned_nodes"][0]["node"], "handler",
        "{removed}"
    );
    assert_eq!(removed["steps"][0]["events"][0]["custom_event"], "OnBurn");
    project.step(cx, false);

    // Nor does one with other parameters provide the method.
    project.panel.update(cx, |panel, cx| {
        panel.add_event_field(&uid, "heat".into(), "f32".into(), cx);
    });
    let method = project.traits(cx)["items"][0]["methods"][0].clone();
    assert_eq!(method["handled"], false, "{method}");
    assert!(method["problem"].is_string(), "{method}");
}

#[gpui::test]
fn removing_a_trait_names_the_calls_on_it(cx: &mut TestAppContext) {
    let mut graph = BlueprintAsset::new();
    add_node(&mut graph, "own", "trait::call::test-Wet::on_soak");
    add_node(&mut graph, "other", "trait::call::test-Wet::on_soak");
    add_node(&mut graph, "me", "event::on::Lift.begin_play");
    graph
        .main_graph
        .connections
        .push(graphy_blueprint::Connection {
            id: "wire".into(),
            source_node: "me".into(),
            source_pin: "Self".into(),
            target_node: "other".into(),
            target_pin: "target".into(),
            connection_type: graphy_blueprint::ConnectionType::Data,
        });
    let project = Project::new(cx, "calls", graph);
    project
        .edit(cx, json!([{ "add_trait": { "trait": "Wet" } }]))
        .unwrap();
    let removed = project
        .edit(cx, json!([{ "remove_trait": { "trait": "Wet" } }]))
        .unwrap();
    assert_eq!(
        removed["steps"][0]["calls"],
        json!([
            { "method": "on_soak", "graph": "main", "node": "other", "target_wired": true },
            { "method": "on_soak", "graph": "main", "node": "own", "target_wired": false },
        ]),
        "{removed}"
    );
}

#[test]
fn a_removal_reads_the_events_as_the_steps_before_it_leave_them() {
    let root =
        std::env::temp_dir().join(format!("blueprint_traits_planned_{}", std::process::id()));
    let traits = root.join("types").join("traits");
    std::fs::create_dir_all(&traits).unwrap();
    std::fs::write(root.join("Pulsar.toml"), "").unwrap();
    std::fs::write(
        traits.join("wet.trait.json"),
        trait_file("Wet", &["on_soak"], &[]),
    )
    .unwrap();
    let index = pulsar_traits::TraitIndex::rebuild(&root).unwrap();
    // The class as captured still has the event that a step before removed.
    let asset = json!({
        "main_graph": { "nodes": { "n": { "node_type": "event::on::Lift.on_soak" } } },
        "local_events": [{ "name": "on_soak" }],
    });
    let mut traits = Traits {
        metadata: Default::default(),
        project: Some(ProjectTraits {
            index,
            class_name: "Lift".to_owned(),
            asset,
        }),
    };
    traits.metadata.implemented_trait_ids = vec!["test-Wet".to_owned()];
    let step = serde_json::from_value(json!({ "trait": "Wet" })).unwrap();
    let removed = traits.remove(step, &[]).unwrap();
    assert_eq!(removed["orphaned_nodes"][0]["node"], "n", "{removed}");
    assert_eq!(removed["events"], json!([]), "{removed}");
    let _ = std::fs::remove_dir_all(&root);
}

#[gpui::test]
fn the_handed_over_undo_takes_back_a_trait_change(cx: &mut TestAppContext) {
    use plugin_editor_api::UndoStep::{Redo, Undo};
    let project = Project::new(cx, "handed", BlueprintAsset::new());
    let service = plugin_editor_api::UndoService::new();
    project
        .panel
        .update(cx, |panel, cx| panel.set_undo_service(service.clone(), cx));
    cx.run_until_parked();
    let handed = service
        .editor(project.panel.entity_id())
        .expect("handed over");
    let saved = project.graph_file();

    project
        .edit(cx, json!([{ "add_trait": { "trait": "Wet" } }]))
        .unwrap();
    let added = cx.update(|cx| handed.state(cx)).expect("a state");
    assert!(added.undo.is_some());

    project
        .window
        .update(cx, |_, window, cx| handed.step(Undo, window, cx))
        .unwrap()
        .expect("undone");
    cx.run_until_parked();
    assert!(project.implemented(cx).is_empty());
    let undone = cx.update(|cx| handed.state(cx)).expect("a state");
    assert!(undone.revision > added.revision);

    project
        .window
        .update(cx, |_, window, cx| handed.step(Redo, window, cx))
        .unwrap()
        .expect("redone");
    cx.run_until_parked();
    assert_eq!(project.implemented(cx), ["Wet"]);
    assert_eq!(project.graph_file(), saved, "nothing is saved");
}
