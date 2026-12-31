//! Data wires that loop back on themselves are diagnosed; loops that are
//! legal (loop nodes, variables, a node's last result) still compile and run.

use std::collections::HashMap;
use std::sync::Arc;

use blueprint_compiler::{compile, ClassSource, Diagnostic, VariableSource};
use graphy::{
    Connection, ConnectionType, DataType, GraphDescription, NodeInstance, Pin, PinInstance,
    PinType, Position,
};
use pulsar_scenedb::World;
use pulsar_script_vm::{
    Budget, GenericNative, Host, NativeFn, NativeRegistry, Param, Program, Signature, Type, Value,
    Vm,
};
use serde_json::json;

/// `(name, type)` of a data pin.
type DataPin = (&'static str, &'static str);

fn pin(name: &str, data_type: DataType, pin_type: PinType) -> PinInstance {
    PinInstance {
        id: name.into(),
        pin: Pin {
            id: name.into(),
            name: name.into(),
            data_type,
            pin_type,
        },
    }
}

fn node(
    g: &mut GraphDescription,
    id: &str,
    node_type: &str,
    exec_outs: &[&str],
    exec_in: bool,
    inputs: &[DataPin],
    outputs: &[DataPin],
) {
    let mut node = NodeInstance {
        id: id.into(),
        node_type: node_type.into(),
        position: Position::new(0.0, 0.0),
        inputs: Vec::new(),
        outputs: Vec::new(),
        properties: HashMap::new(),
        typed_properties: HashMap::new(),
    };
    if exec_in {
        node.inputs
            .push(pin("exec", DataType::Exec, PinType::Input));
    }
    for name in exec_outs {
        node.outputs
            .push(pin(name, DataType::Exec, PinType::Output));
    }
    for (name, ty) in inputs {
        node.inputs
            .push(pin(name, DataType::typed(*ty), PinType::Input));
    }
    for (name, ty) in outputs {
        node.outputs
            .push(pin(name, DataType::typed(*ty), PinType::Output));
    }
    g.nodes.insert(id.into(), node);
}

fn wire(g: &mut GraphDescription, from: (&str, &str), to: (&str, &str), kind: ConnectionType) {
    g.connections.push(Connection {
        id: Some(format!("c{}", g.connections.len())),
        source_node: from.0.into(),
        source_pin: from.1.into(),
        target_node: to.0.into(),
        target_pin: to.1.into(),
        connection_type: kind,
    });
}

fn data(g: &mut GraphDescription, from: (&str, &str), to: (&str, &str)) {
    wire(g, from, to, ConnectionType::Data);
}

fn exec(g: &mut GraphDescription, from: (&str, &str), to: &str) {
    wire(g, from, (to, "exec"), ConnectionType::Execution);
}

/// `begin_play`, then `count = <set.value>`.
fn set_count_graph() -> GraphDescription {
    let mut g = GraphDescription::new("test");
    node(&mut g, "bp", "begin_play", &["Body"], false, &[], &[]);
    node(
        &mut g,
        "set",
        "set_count",
        &["exec_out"],
        true,
        &[("value", "i64")],
        &[("value", "i64")],
    );
    exec(&mut g, ("bp", "Body"), "set");
    g
}

fn add(g: &mut GraphDescription, id: &str) {
    node(
        g,
        id,
        "add",
        &[],
        false,
        &[("a", "i64"), ("b", "i64")],
        &[("result", "i64")],
    );
}

fn reroute(g: &mut GraphDescription, id: &str) {
    node(
        g,
        id,
        "reroute",
        &[],
        false,
        &[("in", "i64")],
        &[("out", "i64")],
    );
}

/// A node of the generic native `std::same`.
fn same(g: &mut GraphDescription, id: &str, impure: bool) {
    let exec_outs: &[&str] = if impure { &["exec_out"] } else { &[] };
    node(
        g,
        id,
        "same",
        exec_outs,
        impure,
        &[("a", "i64"), ("b", "i64")],
        &[("result", "i64")],
    );
}

fn same_signature(t: &Type) -> Signature {
    Signature::new([Param::new(t.clone()), Param::new(t.clone())], t.clone())
}

fn natives() -> NativeRegistry {
    let mut r = NativeRegistry::with_engine_natives();
    r.register(
        NativeFn::builder("std::add")
            .pure()
            .params(["a", "b"])
            .build(|a: i64, b: i64| a + b),
    )
    .unwrap();
    // Has a side effect in the graph's eyes: it gets exec pins.
    r.register(
        NativeFn::builder("std::bump")
            .params(["x"])
            .build(|x: i64| x + 1),
    )
    .unwrap();
    r.register_generic(GenericNative::new(
        "std::same",
        &["a", "b"],
        same_signature,
        |_, _, args| Ok(args[0].clone()),
    ))
    .unwrap();
    r
}

fn try_compile(g: &GraphDescription) -> Result<pulsar_script_vm::Module, Vec<Diagnostic>> {
    let count = VariableSource {
        id: Some("var-count".into()),
        name: "count".into(),
        type_name: "i64".into(),
        default: Some(json!(0)),
        ..VariableSource::default()
    };
    compile(
        &ClassSource {
            name: "Test",
            graph: g,
            variables: &[count],
            events: &[],
            known_events: &[],
            version: 0,
        },
        &natives(),
    )
}

/// The one diagnostic of a graph with a data-wire loop, on one of `nodes`.
fn assert_data_loop(g: &GraphDescription, nodes: &[&str]) {
    let d = try_compile(g).expect_err("compile should fail");
    assert_eq!(d.len(), 1, "{d:?}");
    assert!(d[0].message.contains("data wires loop back"), "{d:?}");
    assert!(
        d[0].node.as_deref().is_some_and(|n| nodes.contains(&n)),
        "{d:?}"
    );
}

/// `count` after `begin_play`.
fn run(g: &GraphDescription) -> Value {
    let registry = natives();
    let module = try_compile(g).unwrap_or_else(|d| panic!("compile failed: {d:?}"));
    let program = Program::link(Arc::new(module), &registry).expect("link");
    let mut world = World::new();
    let entity = world.spawn();
    let mut instance = program.instantiate();
    let mut host = Host::new(&mut world, entity);
    Vm::new()
        .call(
            &program,
            &mut instance,
            program.entry("begin_play").unwrap(),
            &[],
            &mut host,
            &mut Budget::new(10_000),
        )
        .unwrap();
    program
        .var(&instance, program.variable("count").unwrap())
        .unwrap()
        .clone()
}

#[test]
fn pure_nodes_feeding_each_other_are_diagnosed() {
    let mut g = set_count_graph();
    add(&mut g, "x");
    add(&mut g, "y");
    data(&mut g, ("x", "result"), ("y", "a"));
    data(&mut g, ("y", "result"), ("x", "a"));
    data(&mut g, ("x", "result"), ("set", "value"));
    assert_data_loop(&g, &["x", "y"]);
}

#[test]
fn a_pure_node_feeding_itself_is_diagnosed() {
    let mut g = set_count_graph();
    add(&mut g, "x");
    data(&mut g, ("x", "result"), ("x", "b"));
    data(&mut g, ("x", "result"), ("set", "value"));
    assert_data_loop(&g, &["x"]);
}

#[test]
fn reroutes_wired_in_a_ring_are_diagnosed() {
    let mut g = set_count_graph();
    reroute(&mut g, "r1");
    reroute(&mut g, "r2");
    data(&mut g, ("r1", "out"), ("r2", "in"));
    data(&mut g, ("r2", "out"), ("r1", "in"));
    data(&mut g, ("r1", "out"), ("set", "value"));
    assert_data_loop(&g, &["r1", "r2"]);
}

#[test]
fn generic_nodes_feeding_each_other_are_diagnosed() {
    let mut g = set_count_graph();
    same(&mut g, "x", false);
    same(&mut g, "y", false);
    for pin in ["a", "b"] {
        data(&mut g, ("x", "result"), ("y", pin));
        data(&mut g, ("y", "result"), ("x", pin));
    }
    data(&mut g, ("x", "result"), ("set", "value"));
    assert_data_loop(&g, &["x", "y"]);
}

#[test]
fn a_generic_node_on_the_exec_wire_feeding_itself_is_diagnosed() {
    let mut g = GraphDescription::new("test");
    node(&mut g, "bp", "begin_play", &["Body"], false, &[], &[]);
    same(&mut g, "x", true);
    exec(&mut g, ("bp", "Body"), "x");
    data(&mut g, ("x", "result"), ("x", "a"));
    assert_data_loop(&g, &["x"]);
}

#[test]
fn a_value_read_along_two_paths_is_not_a_loop() {
    // x = 1 + 2; count = (x + x) + x
    let mut g = set_count_graph();
    add(&mut g, "x");
    add(&mut g, "twice");
    add(&mut g, "thrice");
    g.nodes
        .get_mut("x")
        .unwrap()
        .properties
        .extend([("a".to_owned(), json!(1)), ("b".to_owned(), json!(2))]);
    data(&mut g, ("x", "result"), ("twice", "a"));
    data(&mut g, ("x", "result"), ("twice", "b"));
    data(&mut g, ("twice", "result"), ("thrice", "a"));
    data(&mut g, ("x", "result"), ("thrice", "b"));
    data(&mut g, ("thrice", "result"), ("set", "value"));
    assert_eq!(run(&g), Value::Int(9));
}

#[test]
fn a_node_on_the_exec_wire_may_read_its_own_last_result() {
    // for 3 times { r = bump(r) }; count = r
    let mut g = set_count_graph();
    g.connections.clear();
    node(
        &mut g,
        "for",
        "for_loop",
        &["Body", "Completed"],
        true,
        &[("count", "i64")],
        &[],
    );
    g.nodes
        .get_mut("for")
        .unwrap()
        .properties
        .insert("count".into(), json!(3));
    node(
        &mut g,
        "bump",
        "bump",
        &["exec_out"],
        true,
        &[("x", "i64")],
        &[("result", "i64")],
    );
    node(
        &mut g,
        "seq",
        "sequence",
        &["Then0", "Then1"],
        true,
        &[],
        &[],
    );
    exec(&mut g, ("bp", "Body"), "seq");
    exec(&mut g, ("seq", "Then0"), "for");
    exec(&mut g, ("seq", "Then1"), "set");
    exec(&mut g, ("for", "Body"), "bump");
    data(&mut g, ("bump", "result"), ("bump", "x"));
    data(&mut g, ("bump", "result"), ("set", "value"));
    assert_eq!(run(&g), Value::Int(3));
}
