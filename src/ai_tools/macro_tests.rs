//! The macro and collapsed node steps of `blueprint_edit`, against an editor
//! in a window: the steps work on its graph canvases.

use std::path::PathBuf;
use std::time::Duration;

// Named one by one: a glob would bring in gpui's own `test` attribute.
use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext};
use graphy::core::GraphComment;
use graphy::{
    Connection, DataType, GraphCommand, GraphDescription, NodeInstance, PinType, Position,
};
use graphy_blueprint::{SubGraph, SubGraphKind};
use serde_json::{json, Value};

use crate::ai_tools::execute_compiled_tool;
use crate::core::subgraph_ref::SubGraphReference;
use crate::editor::panel::BlueprintEditorPanel;
use crate::features::macros::operations::{call_node_pins, pin_instance};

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
        let class = crate::features::class_dirs::test_project(&format!("blueprint_macros_{name}"))
            .join("Lift.class");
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

    fn wire_in_main(&mut self, wires: &[(&str, &str)]) {
        let canvas = self.panel.read_with(self.cx, |panel, _| {
            panel.main_canvas().expect("the main graph").clone()
        });
        let commands = wires
            .iter()
            .map(|(from, to)| GraphCommand::Connect(wire(from, to)))
            .collect();
        canvas
            .update(self.cx, |canvas, cx| canvas.apply("Wire", commands, cx))
            .expect("the wires");
        self.cx.run_until_parked();
    }

    /// A macro or collapsed node of the class that no tab shows.
    fn add_closed(&mut self, id: &str, kind: SubGraphKind, graph: &GraphDescription) {
        let definition: SubGraph = serde_json::from_value(json!({
            "id": id,
            "kind": kind,
            "name": id,
            "description": "",
            "graph": crate::io::canvas_doc::to_authored(graph, &Default::default()),
            "interface": { "inputs": [], "outputs": [] },
            "metadata": { "created_at": "", "modified_at": "" },
            "macro_config": graphy_blueprint::MacroConfiguration::default(),
        }))
        .expect("a definition");
        self.panel
            .update(self.cx, |panel, _| panel.subgraphs.push(definition));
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

/// A node with one flow pin in and one out.
fn step_node(id: &str, x: f64) -> NodeInstance {
    let mut node = NodeInstance::new(id, "print", Position::new(x, 0.0));
    node.inputs = vec![pin_instance("in", "", DataType::Exec, PinType::Input)];
    node.outputs = vec![pin_instance("out", "", DataType::Exec, PinType::Output)];
    node
}

fn wire(from: &str, to: &str) -> Connection {
    Connection::execution(from, "out", to, "in")
}

/// Whether a chain of wires leads from `from` to `to`.
fn leads(graph: &GraphDescription, from: &str, to: &str) -> bool {
    let mut at = from.to_owned();
    for _ in 0..=graph.connections.len() {
        if at == to {
            return true;
        }
        let Some(next) = graph.connections.iter().find(|c| c.source_node == at) else {
            return false;
        };
        at = next.target_node.clone();
    }
    false
}

fn chain(ids: &[&str]) -> GraphDescription {
    let mut graph = GraphDescription::new("chain");
    for (at, id) in ids.iter().enumerate() {
        graph.add_node(step_node(id, 300.0 * at as f64));
    }
    for pair in ids.windows(2) {
        graph.add_connection(wire(pair[0], pair[1]));
    }
    graph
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

#[gpui::test]
fn the_wires_in_and_out_of_a_collapsed_node_are_kept(cx: &mut TestAppContext) {
    let mut open = Open::new(cx, "wires");
    for (at, id) in ["a", "b", "c", "d"].into_iter().enumerate() {
        open.add_to_main(step_node(id, 300.0 * at as f64));
    }
    // A new class starts with two wired nodes.
    let sample = open.graph(None).connections.len();
    open.wire_in_main(&[("a", "b"), ("b", "c"), ("c", "d")]);

    let made = open
        .edit(json!([{ "collapse_nodes": { "nodes": ["b", "c"] } }]))
        .unwrap();
    let call = made["steps"][0]["collapsed_node"]
        .as_str()
        .unwrap()
        .to_owned();
    let main = open.graph(None);
    assert_eq!(main.connections.len(), sample + 2);
    assert!(leads(&main, "a", &call) && leads(&main, &call, "d"));

    open.edit(json!([{ "expand_node": { "node": call } }]))
        .unwrap();
    let main = open.graph(None);
    assert_eq!(main.connections.len(), sample + 3);
    assert!(leads(&main, "a", "d"));

    open.undo();
    assert!(leads(&open.graph(None), &call, "d"));
    open.undo();
    let main = open.graph(None);
    assert_eq!(main.connections.len(), sample + 3);
    assert!(leads(&main, "a", "b") && leads(&main, "c", "d"));
}

#[gpui::test]
fn nodes_are_collapsed_and_expanded_in_a_macro_that_is_not_open(cx: &mut TestAppContext) {
    let mut open = Open::new(cx, "closed");
    open.add_closed("holder", SubGraphKind::Macro, &chain(&["a", "b", "c", "d"]));

    let made = open
        .edit(json!([{ "collapse_nodes": { "nodes": ["b", "c"], "graph": "holder" } }]))
        .unwrap();
    let call = made["steps"][0]["collapsed_node"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(leads(&open.graph(Some("holder")), "a", "d"));

    open.edit(json!([{ "expand_node": { "node": call, "graph": "holder" } }]))
        .unwrap();
    let holder = open.graph(Some("holder"));
    assert!(!holder.nodes.contains_key(&call) && leads(&holder, "a", "d"));

    open.undo();
    open.undo();
    let holder = open.graph(Some("holder"));
    assert!(leads(&holder, "a", "b") && leads(&holder, "c", "d"));
}

#[gpui::test]
fn one_of_two_calls_of_a_collapsed_node_is_expanded(cx: &mut TestAppContext) {
    let mut open = Open::new(cx, "twice");
    open.add_to_main(step_node("a", 0.0));
    let made = open
        .edit(json!([{ "collapse_nodes": { "nodes": ["a"] } }]))
        .unwrap();
    let call = made["steps"][0]["collapsed_node"]
        .as_str()
        .unwrap()
        .to_owned();
    let mut second = open.graph(None).nodes[&call].clone();
    second.id = "second".into();
    open.add_to_main(second);

    open.edit(json!([{ "expand_node": { "node": "second" } }]))
        .unwrap();
    assert_eq!(open.definitions().len(), 1);
    assert!(open.graph(None).nodes.contains_key(&call));
}

#[gpui::test]
fn a_wire_straight_through_a_collapsed_node_joins_its_ends(cx: &mut TestAppContext) {
    let mut open = Open::new(cx, "through");
    let mut inner = GraphDescription::new("through");
    let mut entry = step_node("collapsed_entry_t", 0.0);
    entry.node_type = "macro_entry".into();
    entry.inputs.clear();
    let mut exit = step_node("collapsed_exit_t", 300.0);
    exit.node_type = "macro_exit".into();
    exit.outputs.clear();
    inner.add_node(entry);
    inner.add_node(exit);
    inner.add_connection(wire("collapsed_entry_t", "collapsed_exit_t"));
    open.add_closed("t", SubGraphKind::Collapsed, &inner);
    let node_type = SubGraphReference::new("t", SubGraphKind::Collapsed).encode();
    let mut call = step_node("call", 300.0);
    call.node_type = node_type;
    call.inputs = vec![pin_instance("out", "", DataType::Exec, PinType::Input)];
    call.outputs = vec![pin_instance("in", "", DataType::Exec, PinType::Output)];
    open.add_to_main(step_node("a", 0.0));
    open.add_to_main(call);
    open.add_to_main(step_node("d", 600.0));
    let canvas = open.panel.read_with(open.cx, |panel, _| {
        panel.main_canvas().expect("the main graph").clone()
    });
    // A new class starts with two wired nodes.
    let sample = open.graph(None).connections.len();
    let wires = vec![
        GraphCommand::Connect(Connection::execution("a", "out", "call", "out")),
        GraphCommand::Connect(Connection::execution("call", "in", "d", "in")),
    ];
    canvas
        .update(open.cx, |canvas, cx| canvas.apply("Wire", wires, cx))
        .expect("the wires");

    open.edit(json!([{ "expand_node": { "node": "call" } }]))
        .unwrap();
    let main = open.graph(None);
    assert_eq!(main.connections.len(), sample + 1);
    assert!(leads(&main, "a", "d"));
}

#[gpui::test]
fn a_graph_that_would_refuse_the_wires_changes_nothing(cx: &mut TestAppContext) {
    let mut open = Open::new(cx, "batch");
    let mut graph = chain(&["a", "b"]);
    // A data wire between flow pins: no graph takes it again.
    graph.connections[0].connection_type = graphy::ConnectionType::Data;
    open.add_closed("holder", SubGraphKind::Macro, &graph);

    let error = open
        .edit(json!([{ "collapse_nodes": { "nodes": ["b"], "graph": "holder" } }]))
        .unwrap_err();
    assert!(error.contains("does not fit"), "{error}");

    // The editor's own function, as its button calls it.
    let panel = open.panel.clone();
    open.cx.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.open_local_macro("holder".into(), "holder".into(), window, cx)
        });
    });
    open.cx.run_until_parked();
    let canvas = open.panel.read_with(open.cx, |panel, _| {
        panel.canvas_of("holder").expect("the tab").clone()
    });
    let made = canvas.update(open.cx, |canvas, cx| {
        canvas.collapse_nodes(vec!["b".into()], "new".into(), cx)
    });
    assert_eq!(made, None);
    assert_eq!(open.definitions().len(), 1);
    assert!(open.graph(Some("holder")).nodes.contains_key("b"));
}

#[gpui::test]
fn two_undos_after_a_deletion_bring_the_wires_of_a_pin_back(cx: &mut TestAppContext) {
    let mut open = Open::new(cx, "undone");
    let made = open.edit(json!([blink()])).unwrap();
    let step = made["steps"][0].clone();
    let id = step["graph"].as_str().unwrap().to_owned();
    let entry = step["entry"].as_str().unwrap().to_owned();
    let exit = step["exit"].as_str().unwrap().to_owned();
    let go = step["inputs"][0]["id"].as_str().unwrap().to_owned();
    let done = step["outputs"][0]["id"].as_str().unwrap().to_owned();
    let canvas = open.panel.read_with(open.cx, |panel, _| {
        panel.canvas_of(&id).expect("the macro's tab").clone()
    });
    let through = GraphCommand::Connect(Connection::execution(entry, go, exit, done));
    canvas
        .update(open.cx, |canvas, cx| {
            canvas.apply("Wire", vec![through], cx)
        })
        .expect("the wire");
    let comment = GraphComment::new("kept", Position::new(0.0, 0.0), (100.0, 60.0));
    canvas
        .update(open.cx, |canvas, cx| {
            let command = GraphCommand::AddComment { index: 0, comment };
            canvas.apply("Comment", vec![command], cx)
        })
        .expect("the comment");

    open.edit(json!([{ "remove_macro_pin": { "graph": "Blink", "side": "input", "pin": "go" } }]))
        .unwrap();
    open.edit(json!([{ "delete_macro": { "graph": "Blink" } }]))
        .unwrap();
    open.undo();
    assert_eq!(open.graph(Some(&id)).comments.len(), 1);
    open.undo();
    assert_eq!(open.graph(Some(&id)).connections.len(), 1);
}

#[gpui::test]
fn a_new_type_of_a_pin_takes_the_wires_that_no_longer_fit(cx: &mut TestAppContext) {
    let mut open = Open::new(cx, "retyped");
    let made = open.edit(json!([blink()])).unwrap();
    let created = made["steps"][0].clone();
    let go = created["inputs"][0]["id"].as_str().unwrap().to_owned();
    let done = created["outputs"][0]["id"].as_str().unwrap().to_owned();
    let definition = open.definitions()[0].clone();
    open.add_holder(&definition, &done, &go);

    let changed = open
        .edit(json!([{ "set_macro_pin": { "graph": "Blink", "side": "input", "pin": "go", "type": "f32" } }]))
        .unwrap();
    assert_eq!(
        changed["steps"][0]["removed_wires"]
            .as_array()
            .unwrap()
            .len(),
        1,
        "{changed}"
    );
    assert!(open.graph(Some("holder")).connections.is_empty());
    open.undo();
    assert_eq!(open.graph(Some("holder")).connections.len(), 1);
}
