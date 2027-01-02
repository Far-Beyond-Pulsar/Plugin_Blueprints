//! The custom event steps of `blueprint_edit`, on an editor with a class of its
//! own.

use gpui::TestAppContext;
use graphy::{Connection, DataType, GraphDescription, NodeInstance, Position};
use serde_json::{json, Value};

use super::class_tests::Open;
use crate::editor::panel::BlueprintEditorPanel;
use crate::editor::GraphTab;

fn events(open: &Open, cx: &mut TestAppContext) -> Value {
    open.inspect(cx)["events"]["items"].clone()
}

#[gpui::test]
fn an_event_and_its_fields_are_made_changed_and_taken_back(cx: &mut TestAppContext) {
    let open = Open::new(cx, "events");

    let made = open
        .edit(
            cx,
            json!([
                { "create_event": { "name": "Hit", "fields": [{ "name": "damage", "type": "f32" }] } },
                { "add_field": { "event": "Hit", "name": "from", "type": "Entity", "at": 0 } },
                { "set_event": { "event": "Hit", "runs_on": "server", "unreliable": true } },
            ]),
        )
        .unwrap();
    assert_eq!(made["undo_steps"], 1, "{made}");
    let listed = events(&open, cx);
    assert_eq!(listed[0]["name"], "Hit");
    assert_eq!(listed[0]["fields"][0]["name"], "from");
    assert_eq!(listed[0]["fields"][1]["type"], "f32");
    assert_eq!(listed[0]["runs_on"], "server");
    assert_eq!(listed[0]["unreliable"], true);

    let changed = open
        .edit(
            cx,
            json!([
                { "rename_event": { "event": "Hit", "name": "Damaged" } },
                { "move_field": { "event": "Damaged", "field": "damage", "to": 0 } },
                { "rename_field": { "event": "Damaged", "field": "from", "name": "source" } },
                { "set_field": { "event": "Damaged", "field": "damage", "type": "i32" } },
            ]),
        )
        .unwrap();
    assert_eq!(changed["undo_steps"], 1, "{changed}");
    let listed = events(&open, cx);
    assert_eq!(listed[0]["name"], "Damaged");
    assert_eq!(
        listed[0]["fields"][0],
        json!({ "name": "damage", "type": "i32" })
    );
    assert_eq!(listed[0]["fields"][1]["name"], "source");

    open.edit(
        cx,
        json!([{ "remove_field": { "event": "Damaged", "field": "source" } }]),
    )
    .unwrap();
    open.edit(cx, json!([{ "remove_event": { "event": "Damaged" } }]))
        .unwrap();
    assert_eq!(events(&open, cx), json!([]));

    for _ in 0..4 {
        open.step(cx, false);
    }
    assert_eq!(events(&open, cx), json!([]));
    for _ in 0..2 {
        open.step(cx, true);
    }
    assert_eq!(events(&open, cx)[0]["name"], "Damaged");
}

#[gpui::test]
fn an_event_step_that_cannot_be_done_changes_nothing(cx: &mut TestAppContext) {
    let open = Open::new(cx, "events_refused");
    open.edit(
        cx,
        json!([{ "create_event": { "name": "Hit", "fields": [{ "name": "damage", "type": "f32" }] } }]),
    )
    .unwrap();
    let before = events(&open, cx);

    for (step, why) in [
        (json!({ "create_event": { "name": "HIT" } }), "is taken"),
        (json!({ "create_event": { "name": "a b" } }), "not a valid"),
        (
            json!({ "create_event": { "name": "x", "unreliable": true } }),
            "lost on the way",
        ),
        (
            json!({ "rename_event": { "event": "Gone", "name": "x" } }),
            "no custom event",
        ),
        (
            json!({ "add_field": { "event": "Hit", "name": "Damage", "type": "f32" } }),
            "already",
        ),
        (
            json!({ "add_field": { "event": "Hit", "name": "target", "type": "f32" } }),
            "is taken",
        ),
        (
            json!({ "add_field": { "event": "Hit", "name": "x", "type": "Vec3" } }),
            "cannot be sent",
        ),
        (
            json!({ "set_field": { "event": "Hit", "field": "gone", "type": "f32" } }),
            "no field",
        ),
        (
            json!({ "move_field": { "event": "Hit", "field": "damage", "to": 1 } }),
            "no position",
        ),
        (json!({ "set_event": { "event": "Hit" } }), "nothing to set"),
    ] {
        let error = open
            .edit(cx, json!([{ "create_event": { "name": "Kept" } }, step]))
            .expect_err(why);
        assert!(
            error.contains("Step 2") && error.contains(why),
            "{why}: {error}"
        );
        assert_eq!(events(&open, cx), before, "{why}");
    }
}

/// A class with the event `Hit(damage)` and a macro with no tab, in which a
/// value is wired to the field of a Send node, beside a Dispatch node.
fn with_senders(cx: &mut TestAppContext, name: &str) -> Open {
    let open = Open::new(cx, name);
    open.edit(
        cx,
        json!([{ "create_event": { "name": "Hit", "fields": [{ "name": "damage", "type": "f32" }] } }]),
    )
    .unwrap();
    let uid = events(&open, cx)[0]["id"].as_str().unwrap().to_owned();

    let mut graph = GraphDescription::new("Senders");
    let mut value = NodeInstance::new("value", "value", Position::new(0.0, 0.0));
    value.add_output_pin("out", DataType::typed("f32"));
    let mut send = NodeInstance::new("send", "event::send::Lift.Hit", Position::new(300.0, 0.0));
    send.add_input_pin("exec", DataType::Exec);
    send.add_input_pin("target", DataType::typed("Entity"));
    send.add_input_pin("damage", DataType::typed("f32"));
    let mut dispatch = NodeInstance::new(
        "dispatch",
        format!("custom_event_dispatch:{uid}"),
        Position::new(300.0, 300.0),
    );
    dispatch.add_input_pin("exec", DataType::Exec);
    dispatch.add_input_pin("damage", DataType::typed("f32"));
    graph.add_node(value);
    graph.add_node(send);
    graph.add_node(dispatch);
    graph.add_connection(Connection::data("value", "out", "send", "damage"));
    open.with_panel(cx, |panel| {
        panel.subgraphs.push(graphy_blueprint::SubGraph {
            id: "m".into(),
            kind: graphy_blueprint::SubGraphKind::Macro,
            name: "Senders".into(),
            description: String::new(),
            graph: crate::io::canvas_doc::to_authored(&graph, &Default::default()),
            interface: graphy_blueprint::SubGraphInterface {
                inputs: Vec::new(),
                outputs: Vec::new(),
            },
            metadata: graphy_blueprint::SubGraphMetadata {
                created_at: String::new(),
                modified_at: String::new(),
                author: None,
                tags: Vec::new(),
            },
            macro_config: Default::default(),
        });
    });
    open
}

/// The ids of the input pins of a node, and how many wires its graph has.
fn pins(graph: &GraphDescription, node: &str) -> (Vec<String>, usize) {
    let inputs = graph.nodes[node]
        .inputs
        .iter()
        .map(|p| p.id.clone())
        .collect();
    (inputs, graph.connections.len())
}

/// Give the macro a tab without a canvas, as opening it does before the editor
/// has been drawn.
fn open_tab(open: &Open, cx: &mut TestAppContext) {
    open.with_panel(cx, |panel| {
        let graph = panel.subgraphs[0].graph.clone();
        let doc = BlueprintEditorPanel::tab_doc_from_authored(&graph);
        panel
            .open_tabs
            .push(GraphTab::new("m".into(), "Senders".into(), doc));
    });
}

fn rename_damage(open: &Open, cx: &mut TestAppContext) -> Value {
    open.edit(
        cx,
        json!([{ "rename_field": { "event": "Hit", "field": "damage", "name": "amount" } }]),
    )
    .unwrap()
}

#[gpui::test]
fn the_nodes_of_a_closed_graph_follow_a_field_and_go_back(cx: &mut TestAppContext) {
    let open = with_senders(cx, "events_closed");
    let old = pins(&open.graph(cx, Some("m")), "send");

    let answer = rename_damage(&open, cx);
    assert_eq!(answer["wires_removed"], 1, "{answer}");
    let graph = open.graph(cx, Some("m"));
    assert_eq!(pins(&graph, "send").0, ["exec", "target", "amount"]);
    assert_eq!(pins(&graph, "dispatch").0, ["exec", "amount"]);
    assert!(graph.connections.is_empty());

    open.step(cx, false);
    assert_eq!(pins(&open.graph(cx, Some("m")), "send"), old);
}

#[gpui::test]
fn a_graph_opened_after_the_edit_is_taken_back_too(cx: &mut TestAppContext) {
    let open = with_senders(cx, "events_opened");
    let old = pins(&open.graph(cx, Some("m")), "send");
    rename_damage(&open, cx);
    open.edit(
        cx,
        json!([{ "rename_event": { "event": "Hit", "name": "Hurt" } }]),
    )
    .unwrap();
    open_tab(&open, cx);

    open.step(cx, false);
    let graph = open.graph(cx, Some("m"));
    assert_eq!(graph.nodes["send"].node_type, "event::send::Lift.Hit");
    open.step(cx, false);
    assert_eq!(pins(&open.graph(cx, Some("m")), "send"), old);
    open.step(cx, true);
    let graph = open.graph(cx, Some("m"));
    assert_eq!(pins(&graph, "send").0, ["exec", "target", "amount"]);
}

#[gpui::test]
fn a_tab_without_a_canvas_is_taken_back_too(cx: &mut TestAppContext) {
    let open = with_senders(cx, "events_pending");
    open_tab(&open, cx);
    let old = pins(&open.graph(cx, Some("m")), "send");

    rename_damage(&open, cx);
    assert!(open.graph(cx, Some("m")).connections.is_empty());
    open.step(cx, false);
    assert_eq!(pins(&open.graph(cx, Some("m")), "send"), old);
}

#[gpui::test]
fn a_deleted_event_names_its_senders_and_its_on_node_comes_back(cx: &mut TestAppContext) {
    let open = with_senders(cx, "events_deleted");
    let main = open.graph(cx, None);
    assert_eq!(main.nodes.len(), 1, "a new event gets its On node");

    let answer = open
        .edit(cx, json!([{ "remove_event": { "event": "Hit" } }]))
        .unwrap();
    let broken: Vec<&str> = answer["broken_nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|n| n["graph_id"] == "m")
        .map(|n| n["node"].as_str().unwrap())
        .collect();
    assert_eq!(broken, ["dispatch", "send"], "{answer}");
    assert!(open.graph(cx, None).nodes.is_empty());

    open.step(cx, false);
    assert_eq!(open.graph(cx, None).nodes.len(), 1);
}

#[gpui::test]
fn two_new_events_do_not_hide_each_other(cx: &mut TestAppContext) {
    let open = Open::new(cx, "events_places");
    open.edit(
        cx,
        json!([{ "create_event": { "name": "a" } }, { "create_event": { "name": "b" } }]),
    )
    .unwrap();
    let graph = open.graph(cx, None);
    let places: std::collections::HashSet<i64> =
        graph.nodes.values().map(|n| n.position.y as i64).collect();
    assert_eq!((graph.nodes.len(), places.len()), (2, 2));
}

#[gpui::test]
fn a_name_taken_again_breaks_nothing(cx: &mut TestAppContext) {
    let open = with_senders(cx, "events_taken");
    let answer = open
        .edit(
            cx,
            json!([
                { "remove_event": { "event": "Hit" } },
                { "create_event": { "name": "Hit" } },
            ]),
        )
        .unwrap();
    let broken = answer["broken_nodes"].as_array().unwrap();
    assert!(broken.iter().all(|n| n["node"] != "send"), "{answer}");
    let graph = open.graph(cx, Some("m"));
    assert_eq!(pins(&graph, "send").0, ["exec", "target"]);
}
