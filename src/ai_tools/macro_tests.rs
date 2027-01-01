//! The macro and collapsed node steps of `blueprint_edit`, against an editor
//! in a window: the steps work on its graph canvases.

use std::path::PathBuf;
use std::time::Duration;

// Named one by one: a glob would bring in gpui's own `test` attribute.
use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext};
use graphy::{Connection, GraphDescription, NodeInstance, Position};
use graphy_blueprint::{SubGraph, SubGraphKind};
use serde_json::{json, Value};

use crate::ai_tools::execute_compiled_tool;
use crate::core::subgraph_ref::SubGraphReference;
use crate::editor::panel::BlueprintEditorPanel;
use crate::features::macros::operations::call_node_pins;

struct Open<'a> {
    class: PathBuf,
    panel: Entity<BlueprintEditorPanel>,
    cx: &'a mut VisualTestContext,
}

impl<'a> Open<'a> {
    /// An editor with its graphs drawn, answering the tools, on an empty class.
    fn new(cx: &'a mut TestAppContext, name: &str) -> Self {
        cx.executor().allow_parking();
        cx.update(|cx| {
            ui::init(cx);
            ui::themes::init(cx);
        });
        let mut made = None;
        let (_, cx) = cx.add_window_view(|window, cx| {
            let panel = cx.new(|cx| BlueprintEditorPanel::new(window, cx));
            panel.update(cx, |panel, cx| panel.initialize_workspace(window, cx));
            made = Some(panel.clone());
            ui::Root::new(panel.into(), window, cx)
        });
        let panel = made.unwrap();
        cx.run_until_parked();
        let class = std::env::temp_dir().join(format!(
            "blueprint_macros_{name}_{}.class",
            std::process::id()
        ));
        cx.update(|window, cx| {
            let handle = window.window_handle();
            panel.update(cx, |panel, cx| {
                // No read of the libraries on disk during the test.
                panel.reading = None;
                panel.current_class_path = Some(class.clone());
                panel.attach_ai_graph_updates(class.clone(), handle, cx);
            });
        });
        cx.run_until_parked();
        Self { class, panel, cx }
    }

    fn edit(&mut self, steps: Value) -> Result<Value, String> {
        let class = self.class.clone();
        let worker = std::thread::spawn(move || {
            execute_compiled_tool(&class, "blueprint_edit", json!({ "steps": steps }))
                .map_err(|error| error.to_string())
        });
        while !worker.is_finished() {
            self.cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(5));
        }
        self.cx.run_until_parked();
        worker.join().expect("the call")
    }

    fn undo(&mut self) {
        let panel = self.panel.clone();
        self.cx.update(|window, cx| {
            panel.update(cx, |panel, cx| panel.undo(window, cx));
        });
        self.cx.run_until_parked();
    }

    /// Every graph of the class, by the id of its macro or collapsed node.
    fn graph(&mut self, id: Option<&str>) -> GraphDescription {
        let graphs = self
            .panel
            .read_with(self.cx, |panel, cx| panel.class_graphs(cx));
        graphs
            .into_iter()
            .find(|(graph, _)| graph.as_deref() == id)
            .map(|(_, graph)| graph)
            .expect("the graph")
    }

    fn definitions(&mut self) -> Vec<SubGraph> {
        self.panel
            .read_with(self.cx, |panel, _| panel.subgraphs.clone())
    }

    fn add_to_main(&mut self, node: NodeInstance) {
        let canvas = self.panel.read_with(self.cx, |panel, _| {
            panel.main_canvas().expect("the main graph").clone()
        });
        canvas.update(self.cx, |canvas, cx| canvas.add_node(node, cx));
        self.cx.run_until_parked();
    }

    /// A closed macro `holder` with two calls of `of`, its `done` wired to
    /// `go`.
    fn add_holder(&mut self, of: &SubGraph, done: &str, go: &str) {
        let (inputs, outputs) = call_node_pins(of);
        let mut graph = GraphDescription::new("Holder");
        for id in ["first", "second"] {
            let node_type = SubGraphReference::new(&of.id, SubGraphKind::Macro).encode();
            let mut node = NodeInstance::new(id, node_type, Position::new(0.0, 0.0));
            node.inputs = inputs.clone();
            node.outputs = outputs.clone();
            graph.add_node(node);
        }
        graph.add_connection(Connection::execution("first", done, "second", go));
        let mut holder = of.clone();
        holder.id = "holder".into();
        holder.name = "Holder".into();
        holder.interface.inputs.clear();
        holder.interface.outputs.clear();
        holder.graph = crate::io::canvas_doc::to_authored(&graph, &Default::default());
        self.panel
            .update(self.cx, |panel, _| panel.subgraphs.push(holder));
    }
}

fn blink() -> Value {
    json!({ "create_macro": {
        "name": "Blink",
        "inputs": [{ "name": "go", "type": "execution" }, { "name": "speed", "type": "f32" }],
        "outputs": [{ "name": "done", "type": "execution" }],
    }})
}

#[gpui::test]
fn a_change_of_the_pins_reaches_graphs_that_are_not_open(cx: &mut TestAppContext) {
    let mut open = Open::new(cx, "pins");
    let made = open.edit(json!([blink()])).unwrap();
    assert_eq!(made["undo_steps"], 1, "{made}");
    let created = made["steps"][0].clone();
    let id = created["graph"].as_str().unwrap().to_owned();
    let go = created["inputs"][0]["id"].as_str().unwrap().to_owned();
    let done = created["outputs"][0]["id"].as_str().unwrap().to_owned();
    let own = open.graph(Some(&id));
    assert!(own.nodes.contains_key(created["entry"].as_str().unwrap()));
    assert!(own.nodes.contains_key(created["exit"].as_str().unwrap()));

    let definition = open.definitions()[0].clone();
    open.add_holder(&definition, &done, &go);

    let removed = open
        .edit(json!([{ "remove_macro_pin": { "graph": "Blink", "side": "input", "pin": "go" } }]))
        .unwrap();
    let wires = &removed["steps"][0]["removed_wires"];
    assert_eq!(wires.as_array().unwrap().len(), 1, "{removed}");
    assert_eq!(wires[0]["graph"], "holder");
    let holder = open.graph(Some("holder"));
    assert!(holder.connections.is_empty());
    assert_eq!(holder.nodes["second"].inputs.len(), 1);

    open.undo();
    let holder = open.graph(Some("holder"));
    assert_eq!(holder.connections.len(), 1);
    assert_eq!(holder.nodes["second"].inputs.len(), 2);
    assert_eq!(open.definitions()[0].interface.inputs.len(), 2);
}

#[gpui::test]
fn a_deleted_macro_names_its_calls_and_undo_brings_it_back(cx: &mut TestAppContext) {
    let mut open = Open::new(cx, "delete");
    let made = open.edit(json!([blink()])).unwrap();
    let id = made["steps"][0]["graph"].as_str().unwrap().to_owned();
    let node_type = SubGraphReference::new(&id, SubGraphKind::Macro).encode();
    open.add_to_main(NodeInstance::new(
        "call",
        node_type,
        Position::new(0.0, 0.0),
    ));

    let deleted = open
        .edit(json!([{ "delete_macro": { "graph": "Blink" } }]))
        .unwrap();
    assert_eq!(
        deleted["steps"][0]["calls"],
        json!([{ "graph": null, "node": "call" }]),
        "{deleted}"
    );
    assert!(open.definitions().is_empty());
    assert!(open.graph(None).nodes.contains_key("call"));

    open.undo();
    assert_eq!(open.definitions()[0].id, id);
    assert!(open.graph(Some(&id)).nodes.len() >= 2);
}

#[gpui::test]
fn nodes_are_collapsed_and_opened_up_again(cx: &mut TestAppContext) {
    let mut open = Open::new(cx, "collapse");
    for (id, x) in [("one", 0.0), ("two", 400.0)] {
        open.add_to_main(NodeInstance::new(id, "print", Position::new(x, 0.0)));
    }

    let made = open
        .edit(json!([{ "collapse_nodes": { "nodes": ["one", "two"] } }]))
        .unwrap();
    let step = made["steps"][0].clone();
    let call = step["collapsed_node"].as_str().unwrap().to_owned();
    let main = open.graph(None);
    assert!(main.nodes.contains_key(&call) && !main.nodes.contains_key("one"));
    assert_eq!(open.definitions()[0].kind, SubGraphKind::Collapsed);

    let opened = open
        .edit(json!([{ "expand_node": { "node": call } }]))
        .unwrap();
    let restored = opened["steps"][0]["nodes"].as_array().unwrap().len();
    assert_eq!(restored, 2, "{opened}");
    assert!(open.definitions().is_empty());

    open.undo();
    assert!(open.graph(None).nodes.contains_key(&call));
    open.undo();
    let main = open.graph(None);
    assert!(main.nodes.contains_key("one") && main.nodes.contains_key("two"));
    assert!(open.definitions().is_empty());
}

#[gpui::test]
fn a_call_that_is_refused_changes_nothing(cx: &mut TestAppContext) {
    let mut open = Open::new(cx, "refused");
    let error = open
        .edit(json!([blink(), { "create_macro": { "name": "blink" } }]))
        .unwrap_err();
    assert!(
        error.contains("Step 2") && error.contains("taken"),
        "{error}"
    );
    assert!(error.contains("Nothing was changed"), "{error}");
    assert!(open.definitions().is_empty());
}
