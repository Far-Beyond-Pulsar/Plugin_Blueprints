//! Compile Blueprint graphs and run them on the script VM.

// `#[derive(Reflectable)]` names its type-info static after the type.
#![allow(non_upper_case_globals)]

use std::collections::HashMap;
use std::sync::Arc;

use blueprint_compiler::user_types::UserTypes;
use blueprint_compiler::{ClassSource, Diagnostic, VariableSource, compile, compile_with_types};
use graphy::{
    Connection, ConnectionType, DataType, GraphDescription, NodeInstance, Pin, PinInstance,
    PinType, Position,
};
use pulsar_reflection::Reflectable;
use pulsar_scenedb::{Entity, World, component_methods};
use pulsar_script_vm::{
    Budget, Host, Instance, Module, NativeFn, NativeRegistry, Program, Value, Vm, script_component,
};
use serde_json::json;
use ui_types_common::{EnumAsset, StructAsset};

// ---- a tiny graph builder -------------------------------------------------

#[derive(Default)]
struct Graph {
    nodes: Vec<NodeInstance>,
    connections: Vec<Connection>,
}

enum P {
    ExecIn,
    ExecOut(&'static str),
    In(&'static str, &'static str),
    Out(&'static str, &'static str),
}

impl Graph {
    fn node(&mut self, id: &str, node_type: &str, pins: &[P]) -> &mut Self {
        let pin = |id: &str, data_type: DataType, pin_type: PinType| PinInstance {
            id: id.into(),
            pin: Pin {
                id: id.into(),
                name: id.into(),
                data_type,
                pin_type,
            },
        };
        let mut node = NodeInstance {
            id: id.into(),
            node_type: node_type.into(),
            position: Position::new(0.0, 0.0),
            inputs: Vec::new(),
            outputs: Vec::new(),
            properties: HashMap::new(),
            typed_properties: HashMap::new(),
        };
        for p in pins {
            match p {
                P::ExecIn => node
                    .inputs
                    .push(pin("exec", DataType::Exec, PinType::Input)),
                P::ExecOut(name) => node
                    .outputs
                    .push(pin(name, DataType::Exec, PinType::Output)),
                P::In(name, ty) => {
                    node.inputs
                        .push(pin(name, DataType::typed(*ty), PinType::Input))
                }
                P::Out(name, ty) => {
                    node.outputs
                        .push(pin(name, DataType::typed(*ty), PinType::Output))
                }
            }
        }
        self.nodes.push(node);
        self
    }

    fn prop(&mut self, node: &str, pin: &str, value: serde_json::Value) -> &mut Self {
        let n = self.nodes.iter_mut().find(|n| n.id == node).unwrap();
        n.properties.insert(pin.into(), value);
        self
    }

    fn exec(&mut self, from: &str, pin: &str, to: &str) -> &mut Self {
        self.connections.push(Connection {
            id: Some(format!("c{}", self.connections.len())),
            source_node: from.into(),
            source_pin: pin.into(),
            target_node: to.into(),
            target_pin: "exec".into(),
            connection_type: ConnectionType::Execution,
        });
        self
    }

    fn data(&mut self, from: &str, from_pin: &str, to: &str, to_pin: &str) -> &mut Self {
        self.connections.push(Connection {
            id: Some(format!("c{}", self.connections.len())),
            source_node: from.into(),
            source_pin: from_pin.into(),
            target_node: to.into(),
            target_pin: to_pin.into(),
            connection_type: ConnectionType::Data,
        });
        self
    }

    fn build(&self) -> GraphDescription {
        let mut g = GraphDescription::new("test");
        for n in &self.nodes {
            g.nodes.insert(n.id.clone(), n.clone());
        }
        g.connections = self.connections.clone();
        g
    }

    // Common nodes.
    fn event(&mut self, id: &str, ty: &str) -> &mut Self {
        self.node(id, ty, &[P::ExecOut("Body")])
    }

    fn set_var(&mut self, id: &str, var: &str, ty: &'static str) -> &mut Self {
        self.node(
            id,
            &format!("set_{var}"),
            &[
                P::ExecIn,
                P::In("value", ty),
                P::ExecOut("exec_out"),
                P::Out("value", ty),
            ],
        )
    }

    fn get_var(&mut self, id: &str, var: &str, ty: &'static str) -> &mut Self {
        self.node(id, &format!("get_{var}"), &[P::Out("value", ty)])
    }

    fn add(&mut self, id: &str) -> &mut Self {
        self.node(
            id,
            "add",
            &[
                P::In("a", "i64"),
                P::In("b", "i64"),
                P::Out("result", "i64"),
            ],
        )
    }

    /// `log = append(log, text)` on the exec wire.
    fn log(&mut self, id: &str, text: &str) -> &mut Self {
        let get = format!("{id}_get");
        let append = format!("{id}_append");
        self.get_var(&get, "log", "String");
        self.node(
            &append,
            "append",
            &[
                P::In("a", "String"),
                P::In("b", "String"),
                P::Out("result", "String"),
            ],
        );
        self.prop(&append, "b", json!(text));
        self.data(&get, "value", &append, "a");
        self.set_var(id, "log", "String");
        self.data(&append, "result", id, "value")
    }
}

// ---- natives standing in for pulsar_std, and a test component ---------------

#[derive(Clone, Debug, Default, PartialEq, Reflectable)]
pub struct Health {
    pub value: f32,
}

#[component_methods]
impl Health {
    #[reflect_method]
    fn damage(&mut self, amount: f32) -> f32 {
        self.value -= amount;
        self.value
    }
}

script_component!(Health);

fn natives() -> NativeRegistry {
    let mut r = NativeRegistry::with_engine_natives();
    let mut add = |n: NativeFn| r.register(n).unwrap();
    add(NativeFn::builder("std::add")
        .pure()
        .params(["a", "b"])
        .build(|a: i64, b: i64| a + b));
    add(NativeFn::builder("std::append")
        .pure()
        .params(["a", "b"])
        .build(|a: String, b: String| a + &b));
    add(NativeFn::builder("std::less")
        .pure()
        .params(["a", "b"])
        .build(|a: i64, b: i64| a < b));
    // An impure node with a result (has an exec input in the graph).
    add(NativeFn::builder("std::roll").build(|| 4i64));
    // Several named results, pure and impure, and one named result.
    add(NativeFn::builder("std::halve")
        .attr("outputs", "half,odd")
        .pure()
        .params(["x"])
        .build(|x: i64| (x / 2, x % 2 == 1)));
    add(NativeFn::builder("std::draw")
        .attr("outputs", "name,card")
        .build(|| ("ace".to_owned(), 7i64)));
    add(NativeFn::builder("probe::ray")
        .attr("outputs", "hit,distance,surface")
        .side_effect_free()
        .params(["length"])
        .build(|length: i64| (length > 5, length * 2, "ice".to_owned())));
    add(NativeFn::builder("probe::fire")
        .attr("outputs", "hit,distance")
        .params(["length"])
        .build(|length: i64| (length > 5, length * 2)));
    add(NativeFn::builder("probe::near")
        .attr("outputs", "found")
        .side_effect_free()
        .build(|| 3i64));
    add(NativeFn::builder("probe::spend")
        .attr("outputs", "left")
        .build(|| 8i64));
    r
}

fn var(name: &str, ty: &str, default: Option<serde_json::Value>) -> VariableSource {
    VariableSource {
        id: Some(format!("var-{name}")),
        name: name.into(),
        type_name: ty.into(),
        default,
        ..VariableSource::default()
    }
}

fn log_vars() -> Vec<VariableSource> {
    vec![
        var("log", "String", None),
        var("count", "i64", Some(json!(0))),
    ]
}

struct Run {
    program: Program,
    world: World,
    entity: Entity,
    vm: Vm,
}

impl Run {
    fn new(graph: &Graph, variables: &[VariableSource]) -> Self {
        let registry = natives();
        let g = graph.build();
        let module = compile(
            &ClassSource {
                name: "Test",
                graph: &g,
                variables,
                events: &[],
                known_events: &[],
                version: 0,
            },
            &registry,
        )
        .unwrap_or_else(|d| panic!("compile failed: {d:?}"));
        let program = Program::link(Arc::new(module), &registry).expect("link");
        let mut world = World::new();
        let entity = world.spawn();
        Self {
            program,
            world,
            entity,
            vm: Vm::new(),
        }
    }

    fn call(&mut self, instance: &mut Instance, name: &str, args: &[Value]) {
        let func = self
            .program
            .entry(name)
            .unwrap_or_else(|| panic!("no entry {name}"));
        let mut host = Host::new(&mut self.world, self.entity);
        self.vm
            .call(
                &self.program,
                instance,
                func,
                args,
                &mut host,
                &mut Budget::new(100_000),
            )
            .unwrap_or_else(|e| panic!("{name} failed: {e}"));
    }

    fn var(&self, instance: &Instance, name: &str) -> Value {
        self.program
            .var(instance, self.program.variable(name).unwrap())
            .unwrap()
            .clone()
    }
}

fn errors(graph: &Graph, variables: &[VariableSource]) -> Vec<Diagnostic> {
    let g = graph.build();
    compile(
        &ClassSource {
            name: "Test",
            graph: &g,
            variables,
            events: &[],
            known_events: &[],
            version: 0,
        },
        &natives(),
    )
    .expect_err("compile should fail")
}

// ---- tests ------------------------------------------------------------------

#[test]
fn begin_play_sets_a_variable_from_a_pure_chain() {
    let mut g = Graph::default();
    g.event("bp", "begin_play")
        .set_var("set", "count", "i64")
        .get_var("get", "count", "i64")
        .add("add");
    g.prop("add", "b", json!(5))
        .data("get", "value", "add", "a")
        .data("add", "result", "set", "value");
    g.exec("bp", "Body", "set");
    let mut run = Run::new(&g, &log_vars());
    let mut i = run.program.instantiate();
    run.call(&mut i, "begin_play", &[]);
    run.call(&mut i, "begin_play", &[]);
    assert_eq!(run.var(&i, "count"), Value::Int(10));
}

/// Pulsar-Native#854: every instruction maps to the graph node that
/// produced it, so a runtime error names the node.
#[test]
fn instructions_map_to_their_graph_nodes() {
    let mut g = Graph::default();
    g.event("bp", "begin_play")
        .set_var("set", "count", "i64")
        .get_var("get", "count", "i64")
        .add("add");
    g.prop("add", "b", json!(5))
        .data("get", "value", "add", "a")
        .data("add", "result", "set", "value");
    g.exec("bp", "Body", "set");
    let registry = natives();
    let built = g.build();
    let vars = log_vars();
    let module = compile(
        &ClassSource {
            name: "Test",
            graph: &built,
            variables: &vars,
            events: &[],
            known_events: &[],
            version: 0,
        },
        &registry,
    )
    .unwrap();
    let (_, f) = module.function("begin_play").unwrap();
    let debug = f.debug.as_ref().expect("debug info");
    for pc in 0..f.code.len() {
        let loc = f
            .location(pc)
            .unwrap_or_else(|| panic!("pc {pc} has no location"));
        assert_eq!(loc.file, blueprint_compiler::GRAPH_FILE);
    }
    let node_at = |pred: &dyn Fn(&pulsar_script_vm::Instr) -> bool| {
        let pc = f.code.iter().position(|i| pred(i)).unwrap();
        f.location(pc).unwrap().node.clone()
    };
    assert_eq!(
        node_at(&|i| matches!(i, pulsar_script_vm::Instr::StoreVar { .. })),
        "set"
    );
    assert_eq!(
        node_at(&|i| matches!(i, pulsar_script_vm::Instr::LoadVar { .. })),
        "get"
    );
    assert_eq!(
        node_at(&|i| matches!(i, pulsar_script_vm::Instr::CallNative { .. })),
        "add"
    );
    assert_eq!(
        node_at(&|i| matches!(i, pulsar_script_vm::Instr::Return { .. })),
        "bp"
    );
    assert!(debug.ranges.len() >= 4);
    // It survives the module file and verification.
    let back = pulsar_script_vm::Module::from_json(&module.to_json().unwrap()).unwrap();
    assert_eq!(back, module);
    pulsar_script_vm::verify(&back).unwrap();
}

#[test]
fn on_return_gets_the_seconds_an_instance_was_away() {
    let mut g = Graph::default();
    g.node(
        "back",
        "on_return",
        &[P::ExecOut("Body"), P::Out("away_seconds", "f64")],
    );
    g.set_var("set", "away", "f64")
        .exec("back", "Body", "set")
        .data("back", "away_seconds", "set", "value");
    let graph = g.build();
    let source = ClassSource {
        name: "Test",
        graph: &graph,
        variables: &[var("away", "f64", None)],
        events: &[],
        known_events: &[],
        version: 0,
    };
    let module = compile(&source, &natives()).expect("it compiles");

    let project = std::env::temp_dir().join(format!("bp_on_return_{}", std::process::id()));
    let mut runtime = pulsar_script_runtime::ScriptRuntime::new(project);
    let class = module.name.clone();
    runtime.load_class(module).expect("it links");
    let mut world = World::new();
    runtime.spawn("a", &class, None, &[]).expect("new");
    assert!(runtime.dispatch_pending_begin_play(&mut world).is_empty());
    let nothing = |_| pulsar_script_runtime::EntityName::Nothing;
    let away = runtime.put_away("a", &nothing).expect("idle");
    runtime.spawn("a", &class, None, &[]).expect("new");
    runtime.come_back("a", &away, &|_| None).expect("it fits");
    runtime.on_return("a", 12.5, &mut world).expect("it runs");
    assert_eq!(runtime.variable("a", "away"), Some(&Value::Float(12.5)));
}

/// The signature is the engine's, not that of the pins a node was saved with.
#[test]
fn on_return_takes_the_seconds_without_a_pin_for_them() {
    let mut g = Graph::default();
    g.event("back", "on_return");
    let run = Run::new(&g, &[]);
    let entry = run.program.entry("on_return").expect("exported");
    let function = &run.program.module().functions[entry.0 as usize];
    assert_eq!(function.params, [pulsar_script_vm::Type::Float]);
}

#[test]
fn tick_receives_delta_time() {
    let mut g = Graph::default();
    g.event("tick", "on_tick")
        .node("dt", "get_delta_time", &[P::Out("result", "f32")]);
    g.set_var("set", "elapsed", "f64")
        .get_var("get", "elapsed", "f64");
    g.node(
        "sum",
        "fadd",
        &[
            P::In("a", "f64"),
            P::In("b", "f64"),
            P::Out("result", "f64"),
        ],
    );
    g.data("get", "value", "sum", "a")
        .data("dt", "result", "sum", "b")
        .data("sum", "result", "set", "value");
    g.exec("tick", "Body", "set");
    let vars = [var("elapsed", "f64", None)];
    let registry = {
        let mut r = natives();
        r.register(
            NativeFn::builder("std::fadd")
                .pure()
                .params(["a", "b"])
                .build(|a: f64, b: f64| a + b),
        )
        .unwrap();
        r
    };
    let built = g.build();
    let module = compile(
        &ClassSource {
            name: "Ticker",
            graph: &built,
            variables: &vars,
            events: &[],
            known_events: &[],
            version: 0,
        },
        &registry,
    )
    .unwrap();
    let program = Program::link(Arc::new(module), &registry).unwrap();
    let mut world = World::new();
    let e = world.spawn();
    let mut vm = Vm::new();
    let mut inst = program.instantiate();
    let tick = program.entry("tick").unwrap();
    for dt in [0.5, 0.25] {
        let mut host = Host::new(&mut world, e);
        vm.call(
            &program,
            &mut inst,
            tick,
            &[Value::Float(dt)],
            &mut host,
            &mut Budget::new(1000),
        )
        .unwrap();
    }
    assert_eq!(
        program.var(&inst, program.variable("elapsed").unwrap()),
        Some(&Value::Float(0.75))
    );
}

#[test]
fn branches_take_one_path() {
    let mut g = Graph::default();
    g.node(
        "bp",
        "on_check",
        &[P::ExecOut("Body"), P::Out("flag", "bool")],
    );
    g.node(
        "br",
        "branch",
        &[
            P::ExecIn,
            P::In("condition", "bool"),
            P::ExecOut("True"),
            P::ExecOut("False"),
        ],
    );
    g.data("bp", "flag", "br", "condition")
        .exec("bp", "Body", "br");
    g.log("yes", "Y").log("no", "N");
    g.exec("br", "True", "yes").exec("br", "False", "no");
    let mut run = Run::new(&g, &log_vars());
    let mut i = run.program.instantiate();
    run.call(&mut i, "on_check", &[Value::Bool(true)]);
    run.call(&mut i, "on_check", &[Value::Bool(false)]);
    run.call(&mut i, "on_check", &[Value::Bool(true)]);
    assert_eq!(run.var(&i, "log"), Value::from("YNY"));
}

#[test]
fn loops_run_their_body_every_iteration() {
    let mut g = Graph::default();
    g.event("bp", "begin_play");
    g.node(
        "for",
        "for_loop",
        &[P::ExecIn, P::In("count", "i64"), P::ExecOut("Body")],
    )
    .prop("for", "count", json!(7));
    g.log("body", "x");
    g.exec("bp", "Body", "for").exec("for", "Body", "body");
    // while count < 3 { count += 1 }
    g.event("bp2", "on_count");
    g.get_var("c1", "count", "i64").node(
        "lt",
        "less",
        &[
            P::In("a", "i64"),
            P::In("b", "i64"),
            P::Out("result", "bool"),
        ],
    );
    g.prop("lt", "b", json!(3)).data("c1", "value", "lt", "a");
    g.node(
        "wh",
        "while_loop",
        &[P::ExecIn, P::In("condition", "bool"), P::ExecOut("Body")],
    )
    .data("lt", "result", "wh", "condition");
    g.get_var("c2", "count", "i64")
        .add("inc")
        .prop("inc", "b", json!(1))
        .data("c2", "value", "inc", "a");
    g.set_var("setc", "count", "i64")
        .data("inc", "result", "setc", "value");
    g.exec("bp2", "Body", "wh").exec("wh", "Body", "setc");

    let mut run = Run::new(&g, &log_vars());
    let mut i = run.program.instantiate();
    run.call(&mut i, "begin_play", &[]);
    assert_eq!(run.var(&i, "log"), Value::from("xxxxxxx"));

    // A while loop runs one iteration per frame: each iteration ends with a
    // zero-second wait that the runtime resumes on the next tick.
    use pulsar_script_vm::Completion;
    let on_count = run.program.entry("on_count").unwrap();
    let step = |run: &mut Run, i: &mut Instance, resume: Option<pulsar_script_vm::Continuation>| {
        let mut host = Host::new(&mut run.world, run.entity);
        let mut budget = Budget::new(1000);
        match resume {
            None => run
                .vm
                .start(&run.program, i, on_count, &[], &mut host, &mut budget),
            Some(c) => run.vm.resume(&run.program, i, c, &mut host, &mut budget),
        }
        .unwrap()
    };
    let mut next = step(&mut run, &mut i, None);
    let mut frames = 1;
    while let Completion::Waiting {
        seconds,
        continuation,
    } = next
    {
        assert_eq!(seconds, 0.0);
        assert_eq!(
            run.var(&i, "count"),
            Value::Int(frames),
            "one iteration per frame"
        );
        // Triggering again while the loop runs is ignored.
        assert!(matches!(
            step(&mut run, &mut i, None),
            Completion::Returned(_)
        ));
        next = step(&mut run, &mut i, Some(continuation));
        frames += 1;
    }
    assert_eq!(run.var(&i, "count"), Value::Int(3));
    assert_eq!(
        frames, 4,
        "three iterations, then a frame that sees the condition false"
    );
    // Finished: a new trigger starts a new loop (the condition is false now).
    assert!(matches!(
        step(&mut run, &mut i, None),
        Completion::Returned(_)
    ));
}

#[test]
fn an_endless_while_loop_does_not_exhaust_the_budget() {
    use pulsar_script_vm::Completion;
    // while true { log "x" }
    let mut g = Graph::default();
    g.event("bp", "begin_play");
    g.node(
        "wh",
        "while_loop",
        &[P::ExecIn, P::In("condition", "bool"), P::ExecOut("Body")],
    )
    .prop("wh", "condition", json!(true));
    g.log("body", "x");
    g.exec("bp", "Body", "wh").exec("wh", "Body", "body");
    let mut run = Run::new(&g, &log_vars());
    let mut i = run.program.instantiate();
    let begin = run.program.entry("begin_play").unwrap();
    let mut host = Host::new(&mut run.world, run.entity);
    let mut next = run
        .vm
        .start(
            &run.program,
            &mut i,
            begin,
            &[],
            &mut host,
            &mut Budget::new(100),
        )
        .unwrap();
    for _ in 0..1000 {
        let Completion::Waiting { continuation, .. } = next else {
            panic!("the loop ended")
        };
        next = run
            .vm
            .resume(
                &run.program,
                &mut i,
                continuation,
                &mut host,
                &mut Budget::new(100),
            )
            .unwrap();
    }
    assert!(matches!(next, Completion::Waiting { .. }));
}

#[test]
fn sequence_and_merging_paths() {
    let mut g = Graph::default();
    g.event("bp", "begin_play");
    g.node(
        "seq",
        "sequence",
        &[
            P::ExecIn,
            P::ExecOut("Then0"),
            P::ExecOut("Then1"),
            P::ExecOut("Then2"),
            P::ExecOut("Then3"),
        ],
    );
    g.log("a", "A").log("b", "B").log("tail", "!");
    g.exec("bp", "Body", "seq")
        .exec("seq", "Then0", "a")
        .exec("seq", "Then1", "b");
    // Both chains continue into the same node: it runs once per path.
    g.exec("a", "exec_out", "tail")
        .exec("b", "exec_out", "tail");
    let mut run = Run::new(&g, &log_vars());
    let mut i = run.program.instantiate();
    run.call(&mut i, "begin_play", &[]);
    assert_eq!(run.var(&i, "log"), Value::from("A!B!"));
}

#[test]
fn stateful_flow_nodes_are_per_instance() {
    let mut g = Graph::default();
    g.event("ev", "on_fire");
    g.node(
        "once",
        "do_once",
        &[P::ExecIn, P::In("reset", "bool"), P::ExecOut("Then")],
    );
    g.node(
        "ff",
        "flip_flop",
        &[P::ExecIn, P::ExecOut("A"), P::ExecOut("B")],
    );
    g.log("o", "o").log("fa", "a").log("fb", "b");
    g.exec("ev", "Body", "once").exec("once", "Then", "o");
    g.exec("o", "exec_out", "ff");
    g.exec("ev", "Body", "ff");
    g.exec("ff", "A", "fa").exec("ff", "B", "fb");
    let mut run = Run::new(&g, &log_vars());
    let mut one = run.program.instantiate();
    let mut two = run.program.instantiate();
    for _ in 0..3 {
        run.call(&mut one, "on_fire", &[]);
    }
    run.call(&mut two, "on_fire", &[]);
    // Call 1: do_once logs "o" and chains into flip_flop ("b"), then the
    // event's second wire flips again ("a"). Calls 2 and 3 only flip.
    // flip_flop starts on B; do_once fires once per instance.
    assert_eq!(run.var(&one, "log"), Value::from("obaba"));
    assert_eq!(run.var(&two, "log"), Value::from("oba"));
}

#[test]
fn switches_pick_the_matching_case() {
    let mut g = Graph::default();
    g.node("ev", "on_pick", &[P::ExecOut("Body"), P::Out("n", "i64")]);
    g.node(
        "sw",
        "switch_on_int",
        &[
            P::ExecIn,
            P::In("value", "i64"),
            P::ExecOut("Case0"),
            P::ExecOut("Case1"),
            P::ExecOut("Default"),
        ],
    );
    g.data("ev", "n", "sw", "value").exec("ev", "Body", "sw");
    g.log("c0", "0").log("c1", "1").log("d", "d");
    g.exec("sw", "Case0", "c0")
        .exec("sw", "Case1", "c1")
        .exec("sw", "Default", "d");
    let mut run = Run::new(&g, &log_vars());
    let mut i = run.program.instantiate();
    for n in [1, 0, 9] {
        run.call(&mut i, "on_pick", &[Value::Int(n)]);
    }
    assert_eq!(run.var(&i, "log"), Value::from("10d"));
}

#[test]
fn impure_results_and_custom_events() {
    let mut g = Graph::default();
    // begin_play: n = roll(); dispatch on_add(n + 1)
    g.event("bp", "begin_play");
    g.node(
        "roll",
        "roll",
        &[P::ExecIn, P::ExecOut("exec_out"), P::Out("result", "i64")],
    );
    g.add("plus")
        .prop("plus", "b", json!(1))
        .data("roll", "result", "plus", "a");
    g.node(
        "emit",
        "emit_custom_event",
        &[P::ExecIn, P::In("amount", "i64"), P::ExecOut("exec_out")],
    );
    g.prop("emit", "event_uid", json!("add-it"))
        .data("plus", "result", "emit", "amount");
    g.exec("bp", "Body", "roll")
        .exec("roll", "exec_out", "emit");
    // on_add_it(amount): count = count + amount
    g.node(
        "handler",
        "on_add_it",
        &[P::ExecOut("Body"), P::Out("amount", "i64")],
    );
    g.get_var("c", "count", "i64")
        .add("sum")
        .data("c", "value", "sum", "a")
        .data("handler", "amount", "sum", "b");
    g.set_var("set", "count", "i64")
        .data("sum", "result", "set", "value");
    g.exec("handler", "Body", "set");
    let mut run = Run::new(&g, &log_vars());
    let mut i = run.program.instantiate();
    run.call(&mut i, "begin_play", &[]);
    assert_eq!(run.var(&i, "count"), Value::Int(5));
}

#[test]
fn component_nodes_default_to_this_entity() {
    let mut g = Graph::default();
    g.event("bp", "begin_play");
    g.node(
        "call",
        "comp_call::Health::damage",
        &[
            P::ExecIn,
            P::In("component_ref", "Health"),
            P::In("amount", "f32"),
            P::ExecOut("exec_out"),
            P::Out("return_value", "f32"),
        ],
    );
    g.prop("call", "amount", json!(2.5));
    g.node(
        "set",
        "comp_set_prop::Health::value",
        &[
            P::ExecIn,
            P::In("component_ref", "Health"),
            P::In("value", "f32"),
            P::ExecOut("exec_out"),
        ],
    );
    g.node(
        "get",
        "comp_get_prop::Health::value",
        &[P::In("component_ref", "Health"), P::Out("value", "f32")],
    );
    g.node(
        "double",
        "fadd2",
        &[P::In("a", "f64"), P::Out("result", "f64")],
    );
    g.data("get", "value", "double", "a")
        .data("double", "result", "set", "value");
    g.exec("bp", "Body", "call").exec("call", "exec_out", "set");
    let registry = {
        let mut r = natives();
        r.register(
            NativeFn::builder("std::fadd2")
                .pure()
                .params(["a"])
                .build(|a: f64| a * 2.0),
        )
        .unwrap();
        r
    };
    let built = g.build();
    let module = compile(
        &ClassSource {
            name: "Hurt",
            graph: &built,
            variables: &[],
            events: &[],
            known_events: &[],
            version: 0,
        },
        &registry,
    )
    .unwrap();
    let program = Program::link(Arc::new(module), &registry).unwrap();
    let mut world = World::new();
    let e = world.spawn();
    world.insert(e, Health { value: 10.0 });
    let mut inst = program.instantiate();
    let mut host = Host::new(&mut world, e);
    Vm::new()
        .call(
            &program,
            &mut inst,
            program.entry("begin_play").unwrap(),
            &[],
            &mut host,
            &mut Budget::new(1000),
        )
        .unwrap();
    assert_eq!(world.get::<Health>(e).unwrap().value, 15.0);
}

#[test]
fn diagnostics() {
    // Unknown node.
    let mut g = Graph::default();
    g.event("bp", "begin_play")
        .node("x", "no_such_node", &[P::ExecIn, P::ExecOut("exec_out")])
        .exec("bp", "Body", "x");
    let d = errors(&g, &[]);
    assert!(
        d.iter()
            .any(|d| d.node.as_deref() == Some("x") && d.message.contains("not available")),
        "{d:?}"
    );

    // Exec cycle without a loop node.
    let mut g = Graph::default();
    g.event("bp", "begin_play").log("a", "a").log("b", "b");
    g.exec("bp", "Body", "a")
        .exec("a", "exec_out", "b")
        .exec("b", "exec_out", "a");
    let d = errors(&g, &log_vars());
    assert!(d.iter().any(|d| d.message.contains("loops back")), "{d:?}");

    // Type mismatch on a wire.
    let mut g = Graph::default();
    g.event("bp", "begin_play")
        .get_var("get", "log", "String")
        .set_var("set", "count", "i64");
    g.data("get", "value", "set", "value")
        .exec("bp", "Body", "set");
    let d = errors(&g, &log_vars());
    assert!(
        d.iter()
            .any(|d| d.message.contains("expected int, got string")),
        "{d:?}"
    );

    // Unknown variable type.
    let d = errors(&Graph::default(), &[var("v", "Vec<Mystery>", None)]);
    assert!(d[0].message.contains("not available to scripts"), "{d:?}");
}

/// A wire whose other end was deleted is a diagnostic, not a crash and not a
/// wire silently dropped.
#[test]
fn wires_to_deleted_nodes_are_diagnostics() {
    let mut g = Graph::default();
    g.event("bp", "begin_play").exec("bp", "Body", "ghost");
    let d = errors(&g, &[]);
    assert!(
        d.iter().any(|d| d.message.contains("missing node")),
        "{d:?}"
    );

    let mut g = Graph::default();
    g.event("bp", "begin_play").set_var("set", "count", "i64");
    g.exec("bp", "Body", "set")
        .data("ghost", "value", "set", "value");
    let d = errors(&g, &log_vars());
    assert!(
        d.iter().any(|d| d.message.contains("missing node")),
        "{d:?}"
    );
}

// ---- native::<name> nodes ------------------------------------------------------

#[derive(Clone, Debug, Default, PartialEq, Reflectable)]
pub struct V2 {
    pub x: f32,
    pub y: f32,
}

#[pulsar_reflection::reflect_methods]
impl V2 {
    #[reflect_method(pure)]
    fn length(&self) -> f32 {
        (self.x * self.x + self.y * self.y).sqrt()
    }
}

pulsar_script_vm::script_value_type!(
    V2,
    "V2",
    decode = |text| {
        let [x, y]: [f32; 2] = serde_json::from_str(text).map_err(|e| e.to_string())?;
        Ok(V2 { x, y })
    }
);

#[test]
fn native_nodes_call_any_registered_native() {
    // begin_play:
    //   Health.damage(self, 1)          (component method, receiver defaults to self)
    //   v = V2 default; V2::set_x(v, 3); V2::set_y(v', 4)   (inout, chained through outputs)
    //   count = FloatToInt(length(v''))  via a pure native chain into set_count
    let mut g = Graph::default();
    g.event("bp", "begin_play");
    g.node(
        "dmg",
        "native::Health::damage",
        &[
            P::ExecIn,
            P::In("self", "Health"),
            P::In("amount", "f64"),
            P::ExecOut("exec_out"),
            P::Out("result", "f64"),
        ],
    );
    g.prop("dmg", "amount", json!(1.0));
    g.node(
        "sx",
        "native::V2::set_x",
        &[
            P::In("self", "V2"),
            P::In("value", "f64"),
            P::Out("self", "V2"),
        ],
    );
    g.prop("sx", "value", json!(3.0));
    g.node(
        "sy",
        "native::V2::set_y",
        &[
            P::In("self", "V2"),
            P::In("value", "f64"),
            P::Out("self", "V2"),
        ],
    );
    g.prop("sy", "value", json!(4.0))
        .data("sx", "self", "sy", "self");
    g.node(
        "len",
        "native::V2::length",
        &[P::In("self", "V2"), P::Out("result", "f64")],
    )
    .data("sy", "self", "len", "self");
    g.node(
        "round",
        "to_int",
        &[P::In("x", "f64"), P::Out("result", "i64")],
    )
    .data("len", "result", "round", "x");
    g.set_var("set", "count", "i64")
        .data("round", "result", "set", "value");
    g.exec("bp", "Body", "dmg").exec("dmg", "exec_out", "set");

    let registry = {
        let mut r = natives();
        r.register(
            NativeFn::builder("std::to_int")
                .pure()
                .params(["x"])
                .build(|x: f64| x.round() as i64),
        )
        .unwrap();
        r
    };
    let built = g.build();
    let vars = log_vars();
    let module = compile(
        &ClassSource {
            name: "Natives",
            graph: &built,
            variables: &vars,
            events: &[],
            known_events: &[],
            version: 0,
        },
        &registry,
    )
    .unwrap_or_else(|d| panic!("{d:?}"));
    let program = Program::link(Arc::new(module), &registry).unwrap();
    let mut world = World::new();
    let e = world.spawn();
    world.insert(e, Health { value: 10.0 });
    let mut inst = program.instantiate();
    let mut host = Host::new(&mut world, e);
    Vm::new()
        .call(
            &program,
            &mut inst,
            program.entry("begin_play").unwrap(),
            &[],
            &mut host,
            &mut Budget::new(1000),
        )
        .unwrap();
    assert_eq!(world.get::<Health>(e).unwrap().value, 9.0);
    assert_eq!(
        program.var(&inst, program.variable("count").unwrap()),
        Some(&Value::Int(5))
    );
}

/// `begin_play`: `node` (on the exec wire if `exec`), then `count` and `log`
/// set from its output pins `pins`.
fn read_outputs(node_type: &str, exec: bool, pins: [&'static str; 2]) -> Graph {
    let mut g = Graph::default();
    g.event("bp", "begin_play");
    let mut node = vec![
        P::In("length", "i64"),
        P::Out(pins[0], "i64"),
        P::Out(pins[1], "String"),
    ];
    if exec {
        node.extend([P::ExecIn, P::ExecOut("exec_out")]);
    }
    g.node("n", node_type, &node)
        .prop("n", "length", json!(9))
        .set_var("count", "count", "i64")
        .set_var("log", "log", "String")
        .data("n", pins[0], "count", "value")
        .data("n", pins[1], "log", "value");
    if exec {
        g.exec("bp", "Body", "n").exec("n", "exec_out", "count");
    } else {
        g.exec("bp", "Body", "count");
    }
    g.exec("count", "exec_out", "log");
    g
}

fn count_and_log(graph: &Graph) -> (Value, Value) {
    let mut run = Run::new(graph, &log_vars());
    let mut i = run.program.instantiate();
    run.call(&mut i, "begin_play", &[]);
    (run.var(&i, "count"), run.var(&i, "log"))
}

#[test]
fn a_native_with_named_outputs_has_a_pin_for_each() {
    let text = |s: &str| Value::Str(s.into());
    for (node, exec, pins, expected) in [
        ("native::probe::ray", false, ["distance", "surface"], "ice"),
        // `hit` is a bool, written into the String variable as text.
        ("native::probe::ray", false, ["distance", "hit"], "true"),
        ("native::probe::fire", true, ["distance", "hit"], "true"),
    ] {
        assert_eq!(
            count_and_log(&read_outputs(node, exec, pins)),
            (Value::Int(18), text(expected)),
            "{node} {pins:?}"
        );
    }
    // One named output, under its name and under the older `result`.
    for (node, exec, value) in [
        ("native::probe::near", false, 3),
        ("native::probe::spend", true, 8),
    ] {
        let name = if exec { "left" } else { "found" };
        for pins in [[name, "result"], ["result", name]] {
            assert_eq!(
                count_and_log(&read_outputs(node, exec, pins)),
                (Value::Int(value), text(&value.to_string())),
                "{node} {pins:?}"
            );
        }
    }
    let wrong = errors(
        &read_outputs("native::probe::ray", false, ["distance", "nothing"]),
        &log_vars(),
    );
    assert!(
        wrong
            .iter()
            .any(|d| d.message == "`probe::ray` has no output `nothing`"),
        "{wrong:?}"
    );
}

#[test]
fn an_output_read_before_its_node_runs_has_its_own_type() {
    // count = n.distance (still 0), n, log = n.distance
    for (node, pin) in [("native::probe::fire", "distance"), ("draw", "card")] {
        let mut g = read_outputs(node, true, [pin, "unused"]);
        g.connections.clear();
        g.data("n", pin, "count", "value")
            .data("n", pin, "log", "value")
            .exec("bp", "Body", "count")
            .exec("count", "exec_out", "n")
            .exec("n", "exec_out", "log");
        let after = if pin == "card" { "7" } else { "18" };
        assert_eq!(
            count_and_log(&g),
            (Value::Int(0), Value::Str(after.into())),
            "{node}"
        );
    }
}

#[test]
fn a_pure_node_with_several_outputs_is_computed_for_each_reader() {
    // count = halve(count).half, then log = halve(count).odd: the second
    // reader sees the count the first one wrote (6 is even, 3 is odd).
    let mut g = Graph::default();
    g.event("bp", "begin_play")
        .get_var("get", "count", "i64")
        .node(
            "n",
            "halve",
            &[
                P::In("x", "i64"),
                P::Out("half", "i64"),
                P::Out("odd", "bool"),
            ],
        )
        .set_var("count", "count", "i64")
        .set_var("log", "log", "String")
        .data("get", "value", "n", "x")
        .data("n", "half", "count", "value")
        .data("n", "odd", "log", "value")
        .exec("bp", "Body", "count")
        .exec("count", "exec_out", "log");
    let vars = [
        var("log", "String", None),
        var("count", "i64", Some(json!(6))),
    ];
    let mut run = Run::new(&g, &vars);
    let mut i = run.program.instantiate();
    run.call(&mut i, "begin_play", &[]);
    assert_eq!(run.var(&i, "count"), Value::Int(3));
    assert_eq!(run.var(&i, "log"), Value::Str("true".into()));
}

#[test]
fn palette_names_the_outputs_the_compiler_reads() {
    let nodes = blueprint_compiler::palette::native_nodes(&natives());
    let outputs = |node_type: &str| -> Vec<(String, String)> {
        let node = nodes.iter().find(|n| n.node_type == node_type);
        node.unwrap().outputs.clone()
    };
    let pins = |pins: &[(&str, &str)]| -> Vec<(String, String)> {
        pins.iter()
            .map(|(id, ty)| (id.to_string(), ty.to_string()))
            .collect()
    };
    assert_eq!(
        outputs("native::probe::ray"),
        pins(&[("hit", "bool"), ("distance", "i64"), ("surface", "String")])
    );
    assert_eq!(outputs("native::probe::near"), pins(&[("found", "i64")]));
}

#[test]
fn palette_lists_methods_by_reference_type_and_globally() {
    use blueprint_compiler::palette::{methods_for, native_nodes};
    let nodes = native_nodes(&natives());
    // pulsar_std functions keep their own nodes.
    assert!(
        nodes
            .iter()
            .all(|n| !n.node_type.starts_with("native::std::"))
    );

    let health: Vec<_> = methods_for(&nodes, "Health")
        .map(|n| n.node_type.as_str())
        .collect();
    assert!(health.contains(&"native::Health::damage"), "{health:?}");
    assert!(health.contains(&"native::Health::get_value"), "{health:?}");

    let damage = nodes
        .iter()
        .find(|n| n.node_type == "native::Health::damage")
        .unwrap();
    assert_eq!(damage.category, "Components/Health");
    assert_eq!(damage.name, "Damage");
    assert!(damage.exec);
    assert_eq!(
        damage.inputs,
        [
            ("self".to_string(), "Health".to_string()),
            ("amount".to_string(), "f64".to_string())
        ]
    );
    assert_eq!(damage.outputs, [("result".to_string(), "f64".to_string())]);

    let set_x = nodes
        .iter()
        .find(|n| n.node_type == "native::V2::set_x")
        .unwrap();
    assert_eq!(set_x.category, "Types/V2");
    assert!(!set_x.exec, "value-type setters are pure");
    assert_eq!(set_x.outputs, [("self".to_string(), "V2".to_string())]);

    // Associated functions and the stdlib are in the global list too.
    let of = nodes
        .iter()
        .find(|n| n.node_type == "native::Health::of")
        .unwrap();
    assert_eq!(of.category, "Components/Health");
    assert!(of.receiver.is_none());
    assert!(
        nodes
            .iter()
            .any(|n| n.node_type == "native::math::sin" && n.category == "Math")
    );
}

#[test]
fn component_refs_on_other_objects_and_scene_lookups() {
    // on_hit: find_object_by_name("target") -> get_component_ref::Health::0 -> set value
    let mut g = Graph::default();
    g.event("ev", "on_hit");
    g.node(
        "find",
        "find_object_by_name",
        &[P::In("name", "String"), P::Out("object", "Entity")],
    )
    .prop("find", "name", json!("target"));
    g.node(
        "ref",
        "get_component_ref::Health::0",
        &[P::In("object", "Entity"), P::Out("component", "Health")],
    )
    .data("find", "object", "ref", "object");
    g.node(
        "set",
        "comp_set_prop::Health::value",
        &[
            P::ExecIn,
            P::In("component_ref", "Health"),
            P::In("value", "f32"),
            P::ExecOut("exec_out"),
        ],
    );
    g.prop("set", "value", json!(42.0))
        .data("ref", "component", "set", "component_ref")
        .exec("ev", "Body", "set");
    // Stand-in for pulsar_game's world lookup: the entity at index 1.
    let registry = {
        let mut r = natives();
        r.register(
            NativeFn::builder("world::find_by_name")
                .side_effect_free()
                .params(["name"])
                .build(|host: &mut Host<'_>, name: String| {
                    assert_eq!(name, "target");
                    host.world()
                        .query::<&Health>()
                        .map(|(e, _)| e)
                        .find(|e| e.index() == 1)
                        .unwrap_or(Entity::DANGLING)
                }),
        )
        .unwrap();
        r
    };
    let built = g.build();
    let module = compile(
        &ClassSource {
            name: "Hit",
            graph: &built,
            variables: &[],
            events: &[],
            known_events: &[],
            version: 0,
        },
        &registry,
    )
    .unwrap_or_else(|d| panic!("{d:?}"));
    let program = Program::link(Arc::new(module), &registry).unwrap();
    let mut world = World::new();
    let me = world.spawn();
    let target = world.spawn();
    world.insert(me, Health { value: 1.0 });
    world.insert(target, Health { value: 1.0 });
    let mut inst = program.instantiate();
    let mut host = Host::new(&mut world, me);
    Vm::new()
        .call(
            &program,
            &mut inst,
            program.entry("on_hit").unwrap(),
            &[],
            &mut host,
            &mut Budget::new(1000),
        )
        .unwrap();
    assert_eq!(world.get::<Health>(target).unwrap().value, 42.0);
    assert_eq!(world.get::<Health>(me).unwrap().value, 1.0);
}

/// #921: a `get_component_ref` with a slot id (a prefab slot UUID) reads a
/// hidden handle variable the module declares; the engine fills it once
/// when binding the instance, so a second component of one class (on a
/// generated child) is reachable without any lookup by UUID. Nodes without
/// a slot id keep resolving by class name.
#[test]
fn component_refs_read_slot_handles() {
    const ROOT_SLOT: &str = "0b6f3c3e-2f7a-4d0e-9a55-6f1f0f4d8a01";
    const CHILD_SLOT: &str = "7d1a9b24-5c3e-4f11-8e2d-3a9c0b7e6f02";
    // on_hit: child slot -> value = 5; root slot -> value = 7;
    //         old-style node (no slot) -> damage(1)
    let mut g = Graph::default();
    g.event("ev", "on_hit");
    g.node(
        "second",
        "get_component_ref::Health::1",
        &[P::Out("component", "Health")],
    )
    .prop("second", "slot_id", json!(CHILD_SLOT));
    g.node(
        "first",
        "get_component_ref::Health::0",
        &[P::Out("component", "Health")],
    )
    .prop("first", "slot_id", json!(ROOT_SLOT));
    g.node(
        "again",
        "get_component_ref::Health::1",
        &[P::Out("component", "Health")],
    )
    .prop("again", "slot_id", json!(CHILD_SLOT));
    g.node(
        "old",
        "get_component_ref::Health::0",
        &[P::Out("component", "Health")],
    );
    g.node(
        "set2",
        "comp_set_prop::Health::value",
        &[
            P::ExecIn,
            P::In("component_ref", "Health"),
            P::In("value", "f32"),
            P::ExecOut("exec_out"),
        ],
    );
    g.node(
        "set1",
        "comp_set_prop::Health::value",
        &[
            P::ExecIn,
            P::In("component_ref", "Health"),
            P::In("value", "f32"),
            P::ExecOut("exec_out"),
        ],
    );
    g.node(
        "hit",
        "comp_call::Health::damage",
        &[
            P::ExecIn,
            P::In("component_ref", "Health"),
            P::In("amount", "f32"),
            P::ExecOut("exec_out"),
            P::Out("result", "f32"),
        ],
    );
    g.node(
        "hit2",
        "comp_call::Health::damage",
        &[
            P::ExecIn,
            P::In("component_ref", "Health"),
            P::In("amount", "f32"),
            P::ExecOut("exec_out"),
            P::Out("result", "f32"),
        ],
    );
    g.prop("set2", "value", json!(5.0))
        .prop("set1", "value", json!(7.0))
        .prop("hit", "amount", json!(1.0))
        .prop("hit2", "amount", json!(2.0));
    g.data("second", "component", "set2", "component_ref");
    g.data("first", "component", "set1", "component_ref");
    g.data("old", "component", "hit", "component_ref");
    g.data("again", "component", "hit2", "component_ref");
    g.exec("ev", "Body", "set2")
        .exec("set2", "exec_out", "set1")
        .exec("set1", "exec_out", "hit")
        .exec("hit", "exec_out", "hit2");

    let registry = natives();
    let built = g.build();
    let module = compile(
        &ClassSource {
            name: "Slots",
            graph: &built,
            variables: &[],
            events: &[],
            known_events: &[],
            version: 0,
        },
        &registry,
    )
    .unwrap_or_else(|d| panic!("{d:?}"));

    // One hidden handle per slot, typed by the slot's component class; no
    // native call by UUID.
    let mut slots = blueprint_compiler::module_slots(&module);
    slots.sort();
    assert_eq!(
        slots,
        [
            (ROOT_SLOT.to_string(), "Health".to_string()),
            (CHILD_SLOT.to_string(), "Health".to_string())
        ]
    );
    assert!(
        module.imports.iter().all(|i| !i.name.contains("slot")),
        "{:?}",
        module.imports
    );

    let program = Program::link(Arc::new(module), &registry).unwrap();
    let mut world = World::new();
    let root = world.spawn();
    let child = world.spawn();
    world.insert(root, Health { value: 1.0 });
    world.insert(child, Health { value: 1.0 });
    let mut inst = program.instantiate();
    // What the engine does at bind time: fill each handle from the placement.
    let health = pulsar_scenedb::component_id::<Health>();
    for (slot, entity) in [(ROOT_SLOT, root), (CHILD_SLOT, child)] {
        let var = program
            .variable(&blueprint_compiler::slot_variable_name(slot))
            .unwrap();
        program
            .set_var(
                &mut inst,
                var,
                Value::Component(pulsar_scenedb::ComponentRef::new(entity, health)),
            )
            .unwrap();
    }
    let mut host = Host::new(&mut world, root);
    Vm::new()
        .call(
            &program,
            &mut inst,
            program.entry("on_hit").unwrap(),
            &[],
            &mut host,
            &mut Budget::new(1000),
        )
        .unwrap();
    assert_eq!(
        world.get::<Health>(child).unwrap().value,
        3.0,
        "child slot: set 5, then damaged by 2 through the same handle"
    );
    assert_eq!(
        world.get::<Health>(root).unwrap().value,
        6.0,
        "root slot set 7, then the old by-class node damaged it by 1"
    );
}

/// An unfilled slot handle is `none`: using it fails instead of silently
/// falling back to another component.
#[test]
fn unbound_slot_handles_do_not_fall_back() {
    let mut g = Graph::default();
    g.event("ev", "on_hit");
    g.node(
        "second",
        "get_component_ref::Health::1",
        &[P::Out("component", "Health")],
    )
    .prop(
        "second",
        "slot_id",
        json!("7d1a9b24-5c3e-4f11-8e2d-3a9c0b7e6f02"),
    );
    g.node(
        "hit",
        "comp_call::Health::damage",
        &[
            P::ExecIn,
            P::In("component_ref", "Health"),
            P::In("amount", "f32"),
            P::ExecOut("exec_out"),
            P::Out("result", "f32"),
        ],
    );
    g.prop("hit", "amount", json!(1.0))
        .data("second", "component", "hit", "component_ref")
        .exec("ev", "Body", "hit");
    let registry = natives();
    let built = g.build();
    let module = compile(
        &ClassSource {
            name: "Slots",
            graph: &built,
            variables: &[],
            events: &[],
            known_events: &[],
            version: 0,
        },
        &registry,
    )
    .unwrap();
    let program = Program::link(Arc::new(module), &registry).unwrap();
    let mut world = World::new();
    let me = world.spawn();
    world.insert(me, Health { value: 1.0 });
    let mut inst = program.instantiate();
    let mut host = Host::new(&mut world, me);
    let result = Vm::new().call(
        &program,
        &mut inst,
        program.entry("on_hit").unwrap(),
        &[],
        &mut host,
        &mut Budget::new(1000),
    );
    assert!(result.is_err(), "a none handle must not resolve");
    assert_eq!(
        world.get::<Health>(me).unwrap().value,
        1.0,
        "the entity's own component was not touched"
    );
}

#[test]
fn delays_suspend_until_game_time_passes() {
    use pulsar_script_vm::Completion;
    // on_fire: log "a"; delay 500ms; log "b"
    let mut g = Graph::default();
    g.event("ev", "on_fire");
    g.log("a", "a").log("b", "b");
    g.node(
        "wait",
        "delay",
        &[
            P::ExecIn,
            P::In("milliseconds", "i64"),
            P::ExecOut("Completed"),
        ],
    )
    .prop("wait", "milliseconds", json!(500));
    g.exec("ev", "Body", "a")
        .exec("a", "exec_out", "wait")
        .exec("wait", "Completed", "b");
    let registry = natives();
    let built = g.build();
    let vars = log_vars();
    let module = compile(
        &ClassSource {
            name: "Delay",
            graph: &built,
            variables: &vars,
            events: &[],
            known_events: &[],
            version: 0,
        },
        &registry,
    )
    .unwrap();
    let program = Program::link(Arc::new(module), &registry).unwrap();
    let mut world = World::new();
    let e = world.spawn();
    let mut vm = Vm::new();
    let mut inst = program.instantiate();
    let fire = program.entry("on_fire").unwrap();
    let log = program.variable("log").unwrap();

    let start = |vm: &mut Vm, inst: &mut Instance, world: &mut World, t: f64| {
        vm.start(
            &program,
            inst,
            fire,
            &[],
            &mut Host::at_time(world, e, t),
            &mut Budget::new(1000),
        )
        .unwrap()
    };
    let Completion::Waiting {
        seconds,
        continuation,
    } = start(&mut vm, &mut inst, &mut world, 0.0)
    else {
        panic!()
    };
    assert_eq!(seconds, 0.5);
    // Firing again while the delay counts down is ignored.
    assert!(matches!(
        start(&mut vm, &mut inst, &mut world, 0.1),
        Completion::Returned(_)
    ));
    assert_eq!(program.var(&inst, log), Some(&Value::from("aa")));
    let done = vm
        .resume(
            &program,
            &mut inst,
            continuation,
            &mut Host::at_time(&mut world, e, 0.5),
            &mut Budget::new(1000),
        )
        .unwrap();
    assert!(matches!(done, Completion::Returned(_)));
    assert_eq!(program.var(&inst, log), Some(&Value::from("aab")));
    // Ready again.
    assert!(matches!(
        start(&mut vm, &mut inst, &mut world, 1.0),
        Completion::Waiting { .. }
    ));
}

#[test]
fn retriggerable_delays_restart_their_countdown() {
    use pulsar_script_vm::Completion;
    let mut g = Graph::default();
    g.event("ev", "on_fire");
    g.node(
        "wait",
        "retriggerable_delay",
        &[P::ExecIn, P::In("delay_ms", "i64"), P::ExecOut("Completed")],
    )
    .prop("wait", "delay_ms", json!(1000));
    g.log("done", "!");
    g.exec("ev", "Body", "wait")
        .exec("wait", "Completed", "done");
    let registry = natives();
    let built = g.build();
    let vars = log_vars();
    let module = compile(
        &ClassSource {
            name: "Retrigger",
            graph: &built,
            variables: &vars,
            events: &[],
            known_events: &[],
            version: 0,
        },
        &registry,
    )
    .unwrap();
    let program = Program::link(Arc::new(module), &registry).unwrap();
    let mut world = World::new();
    let e = world.spawn();
    let mut vm = Vm::new();
    let mut inst = program.instantiate();
    let fire = program.entry("on_fire").unwrap();
    let log = program.variable("log").unwrap();

    let mut host = Host::at_time(&mut world, e, 0.0);
    let Completion::Waiting {
        seconds,
        continuation,
    } = vm
        .start(
            &program,
            &mut inst,
            fire,
            &[],
            &mut host,
            &mut Budget::new(1000),
        )
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(seconds, 1.0);
    // Retrigger at t=0.8: the running countdown now ends at 1.8.
    let mut host = Host::at_time(&mut world, e, 0.8);
    assert!(matches!(
        vm.start(
            &program,
            &mut inst,
            fire,
            &[],
            &mut host,
            &mut Budget::new(1000)
        )
        .unwrap(),
        Completion::Returned(_)
    ));
    // Resumed at 1.0 it waits the remaining 0.8s instead of completing.
    let mut host = Host::at_time(&mut world, e, 1.0);
    let Completion::Waiting {
        seconds,
        continuation,
    } = vm
        .resume(
            &program,
            &mut inst,
            continuation,
            &mut host,
            &mut Budget::new(1000),
        )
        .unwrap()
    else {
        panic!("should keep waiting")
    };
    assert!((seconds - 0.8).abs() < 1e-9, "{seconds}");
    assert_eq!(program.var(&inst, log), Some(&Value::from("")));
    let mut host = Host::at_time(&mut world, e, 1.8);
    assert!(matches!(
        vm.resume(
            &program,
            &mut inst,
            continuation,
            &mut host,
            &mut Budget::new(1000)
        )
        .unwrap(),
        Completion::Returned(_)
    ));
    assert_eq!(program.var(&inst, log), Some(&Value::from("!")));
}

#[test]
fn other_flow_nodes_jump_where_their_selector_says() {
    // A selector native standing in for a pulsar_std control-flow node:
    // `pick(n)` fires output n % 3 and returns n * 10.
    let mut registry = natives();
    registry
        .register(
            NativeFn::builder("std::pick")
                .attr("exec_outputs", "X,Y,Z")
                .params(["n", "result"])
                .build_raw(
                    pulsar_script_vm::Signature::new(
                        [
                            pulsar_script_vm::Param::new(pulsar_script_vm::Type::Int),
                            pulsar_script_vm::Param::inout(pulsar_script_vm::Type::Int),
                        ],
                        pulsar_script_vm::Type::Int,
                    ),
                    Box::new(|_, args| {
                        let n = args[0].as_int().unwrap();
                        args[1] = Value::Int(n * 10);
                        Ok(Value::Int(n % 3))
                    }),
                ),
        )
        .unwrap();
    let mut g = Graph::default();
    g.node("ev", "on_pick", &[P::ExecOut("Body"), P::Out("n", "i64")]);
    g.node(
        "pick",
        "pick",
        &[
            P::ExecIn,
            P::In("n", "i64"),
            P::ExecOut("X"),
            P::ExecOut("Y"),
            P::ExecOut("Z"),
            P::Out("result", "i64"),
        ],
    );
    g.data("ev", "n", "pick", "n").exec("ev", "Body", "pick");
    g.log("x", "x").log("y", "y").log("z", "z");
    g.exec("pick", "X", "x")
        .exec("pick", "Y", "y")
        .exec("pick", "Z", "z");
    // count = result, after the chosen chain
    g.set_var("setc", "count", "i64")
        .data("pick", "result", "setc", "value")
        .exec("z", "exec_out", "setc");
    let built = g.build();
    let vars = log_vars();
    let module = compile(
        &ClassSource {
            name: "Pick",
            graph: &built,
            variables: &vars,
            events: &[],
            known_events: &[],
            version: 0,
        },
        &registry,
    )
    .unwrap_or_else(|d| panic!("{d:?}"));
    let program = Program::link(Arc::new(module), &registry).unwrap();
    let mut world = World::new();
    let e = world.spawn();
    let mut inst = program.instantiate();
    let pick = program.entry("on_pick").unwrap();
    for n in [4, 0, 5] {
        let mut host = Host::new(&mut world, e);
        Vm::new()
            .call(
                &program,
                &mut inst,
                pick,
                &[Value::Int(n)],
                &mut host,
                &mut Budget::new(1000),
            )
            .unwrap();
    }
    assert_eq!(
        program.var(&inst, program.variable("log").unwrap()),
        Some(&Value::from("yxz"))
    );
    assert_eq!(
        program.var(&inst, program.variable("count").unwrap()),
        Some(&Value::Int(50))
    );
}

// ---- engine events (#924) ----------------------------------------------------

mod engine_events {
    use super::*;
    use blueprint_compiler::EventSource;
    use blueprint_compiler::palette::{PaletteEvent, event_nodes};
    use pulsar_script_vm::{
        EventCatalog, EventField, EventRef, EventSignature, EventSink, EventTarget,
        SubscriptionScope, Type,
    };
    use std::sync::Mutex;

    fn hit() -> EventSignature {
        EventSignature {
            id: 7,
            name: "Hit".into(),
            fields: vec![
                EventField::new("entity", Type::Entity),
                EventField::new("other", Type::Entity),
                EventField::new("impulse", Type::Float),
            ],
        }
    }

    fn level_loaded() -> EventSignature {
        EventSignature {
            id: 8,
            name: "LevelLoaded".into(),
            fields: vec![EventField::new("level", Type::Str)],
        }
    }

    struct Catalog(Vec<EventSignature>);
    impl EventCatalog for Catalog {
        fn event_by_name(&self, name: &str) -> Option<EventSignature> {
            self.0.iter().find(|e| e.name == name).cloned()
        }
        fn event_by_id(&self, id: u64) -> Option<EventSignature> {
            self.0.iter().find(|e| e.id == id).cloned()
        }
    }

    #[derive(Default)]
    struct Sink(Mutex<Vec<(EventTarget, String, Vec<Value>)>>);
    impl EventSink for Sink {
        fn emit(&self, target: EventTarget, name: &str, fields: &[Value]) -> Result<(), String> {
            self.0
                .lock()
                .unwrap()
                .push((target, name.into(), fields.to_vec()));
            Ok(())
        }
    }

    /// "On Hit" counts hits and remembers `other`; the class declares
    /// `Door.Opened(by: Entity, code: i64)` with a handler; `begin_play`
    /// sends Opened to the last hitter, broadcasts LevelLoaded and sends
    /// Opened to the Door class.
    fn door_graph() -> Graph {
        let mut g = Graph::default();
        g.node(
            "on_hit",
            "event::on::Hit",
            &[
                P::ExecOut("Body"),
                P::Out("entity", "Entity"),
                P::Out("other", "Entity"),
                P::Out("impulse", "f64"),
            ],
        );
        g.get_var("hits_get", "hits", "i64");
        g.node(
            "one",
            "add",
            &[
                P::In("a", "i64"),
                P::In("b", "i64"),
                P::Out("result", "i64"),
            ],
        );
        g.prop("one", "b", json!(1));
        g.data("hits_get", "value", "one", "a");
        g.set_var("hits_set", "hits", "i64");
        g.data("one", "result", "hits_set", "value");
        g.exec("on_hit", "Body", "hits_set");
        g.set_var("other_set", "last", "Entity");
        g.data("on_hit", "other", "other_set", "value");
        g.exec("hits_set", "exec_out", "other_set");

        // The class's own custom event handler (`on_<uid>`).
        g.node(
            "on_opened",
            "on_opened_uid",
            &[
                P::ExecOut("Body"),
                P::Out("by", "Entity"),
                P::Out("code", "i64"),
            ],
        );
        g.set_var("code_set", "code", "i64");
        g.data("on_opened", "code", "code_set", "value");
        g.exec("on_opened", "Body", "code_set");

        g.event("bp", "begin_play");
        g.get_var("last_get", "last", "Entity");
        g.node(
            "send",
            "event::send::Door.Opened",
            &[
                P::ExecIn,
                P::In("target", "Entity"),
                P::In("by", "Entity"),
                P::In("code", "i64"),
                P::ExecOut("exec_out"),
            ],
        );
        g.data("last_get", "value", "send", "target");
        g.prop("send", "code", json!(42));
        g.exec("bp", "Body", "send");
        g.node(
            "bcast",
            "event::broadcast::LevelLoaded",
            &[P::ExecIn, P::In("level", "String"), P::ExecOut("exec_out")],
        );
        g.prop("bcast", "level", json!("x.level"));
        g.exec("send", "exec_out", "bcast");
        g.node(
            "toclass",
            "event::to_class::Door.Opened",
            &[
                P::ExecIn,
                P::In("class", "String"),
                P::In("by", "Entity"),
                P::In("code", "i64"),
                P::ExecOut("exec_out"),
            ],
        );
        g.prop("toclass", "class", json!("Door"));
        g.prop("toclass", "code", json!(7));
        g.exec("bcast", "exec_out", "toclass");
        g
    }

    fn door_vars() -> Vec<VariableSource> {
        vec![
            var("hits", "i64", None),
            var("last", "Entity", None),
            var("code", "i64", None),
        ]
    }

    fn door_events() -> Vec<EventSource> {
        vec![EventSource {
            uid: "opened-uid".into(),
            name: "Opened".into(),
            fields: vec![
                ("by".into(), "Entity".into()),
                ("code".into(), "i64".into()),
            ],
            ..Default::default()
        }]
    }

    #[test]
    fn event_nodes_compile_to_subscriptions_and_sends() {
        let registry = natives();
        let graph = door_graph().build();
        let vars = door_vars();
        let events = door_events();
        let known = [hit(), level_loaded()];
        let source = ClassSource {
            name: "Door",
            graph: &graph,
            variables: &vars,
            events: &events,
            known_events: &known,
            version: 0,
        };
        let module = compile(&source, &registry).unwrap_or_else(|d| panic!("{d:?}"));

        assert_eq!(module.events.len(), 1);
        assert_eq!(module.events[0].name, "Door.Opened");
        let subs: Vec<(String, SubscriptionScope, String)> = module
            .subscriptions
            .iter()
            .map(|s| {
                let EventRef::Name(name) = &s.event else {
                    panic!()
                };
                (
                    name.clone(),
                    s.scope,
                    module.functions[s.handler as usize].name.clone(),
                )
            })
            .collect();
        assert!(
            subs.contains(&(
                "Hit".into(),
                SubscriptionScope::Self_,
                "on_event__Hit__self".into()
            )),
            "{subs:?}"
        );
        assert!(
            subs.contains(&(
                "Door.Opened".into(),
                SubscriptionScope::Self_,
                "on_opened_uid".into()
            )),
            "{subs:?}"
        );

        // Links against the engine's catalog (the class's own events are
        // declared by the engine first; here the catalog knows them).
        let mut catalog = known.to_vec();
        catalog.push(EventSignature::from(&module.events[0]));
        let program = pulsar_script_vm::Program::link_with_events(
            Arc::new(module),
            &registry,
            Some(&Catalog(catalog)),
        )
        .unwrap_or_else(|e| panic!("{e}"));

        // Run the Hit handler, then begin_play.
        let mut world = World::new();
        let me = world.spawn();
        let hitter = world.spawn();
        let mut instance = program.instantiate();
        let sink = Sink::default();
        let mut vm = Vm::new();
        let on_hit = program.subscriptions()[0].handler;
        let mut host = Host::new(&mut world, me).with_events(Some(&sink));
        vm.call(
            &program,
            &mut instance,
            on_hit,
            &[Value::Entity(me), Value::Entity(hitter), Value::Float(1.0)],
            &mut host,
            &mut Budget::new(10_000),
        )
        .unwrap();
        assert_eq!(
            program.var(&instance, program.variable("hits").unwrap()),
            Some(&Value::Int(1))
        );
        let begin = program.entry("begin_play").unwrap();
        vm.call(
            &program,
            &mut instance,
            begin,
            &[],
            &mut host,
            &mut Budget::new(10_000),
        )
        .unwrap();
        let sent = sink.0.lock().unwrap().clone();
        assert_eq!(sent.len(), 3);
        assert_eq!(
            sent[0].0,
            EventTarget::Entity(hitter),
            "sent to the last hitter"
        );
        assert_eq!(sent[0].1, "Door.Opened");
        assert_eq!(sent[0].2[1], Value::Int(42));
        assert_eq!(
            (sent[1].0.clone(), sent[1].1.as_str()),
            (EventTarget::Global, "LevelLoaded")
        );
        assert_eq!(sent[1].2, vec![Value::Str("x.level".into())]);
        assert_eq!(sent[2].0, EventTarget::Class("Door".into()));
    }

    #[test]
    fn a_send_node_with_a_pin_of_a_gone_field_does_not_compile() {
        let mut g = door_graph();
        g.node(
            "stale",
            "event::send::Door.Opened",
            &[
                P::ExecIn,
                P::In("target", "Entity"),
                P::In("renamed_away", "i64"),
                P::ExecOut("exec_out"),
            ],
        );
        g.exec("toclass", "exec_out", "stale");
        let events = door_events();
        let known = [hit(), level_loaded()];
        let graph = g.build();
        let vars = door_vars();
        let source = ClassSource {
            name: "Door",
            graph: &graph,
            variables: &vars,
            events: &events,
            known_events: &known,
            version: 0,
        };
        let errors = compile(&source, &natives()).unwrap_err();
        assert!(
            errors
                .iter()
                .any(|e| format!("{e:?}").contains("renamed_away")),
            "{errors:?}"
        );
    }

    #[test]
    fn scope_property_and_unknown_events() {
        let registry = natives();
        let vars = door_vars();
        let known = [hit(), level_loaded()];
        let mut g = Graph::default();
        g.node(
            "on_ll",
            "event::on::LevelLoaded",
            &[P::ExecOut("Body"), P::Out("level", "String")],
        );
        g.node("on_hit_class", "event::on::Hit", &[P::ExecOut("Body")]);
        g.prop("on_hit_class", "scope", json!("class"));
        let graph = g.build();
        let module = compile(
            &ClassSource {
                name: "S",
                graph: &graph,
                variables: &vars,
                events: &[],
                known_events: &known,
                version: 0,
            },
            &registry,
        )
        .unwrap_or_else(|d| panic!("{d:?}"));
        let scopes: Vec<SubscriptionScope> = module.subscriptions.iter().map(|s| s.scope).collect();
        assert!(
            scopes.contains(&SubscriptionScope::Global),
            "LevelLoaded defaults to global"
        );
        assert!(
            scopes.contains(&SubscriptionScope::Class),
            "the scope property wins"
        );

        let mut g = Graph::default();
        g.node("on_nope", "event::on::Nope", &[P::ExecOut("Body")]);
        g.node("old", "emit_event", &[P::ExecIn]);
        let graph = g.build();
        let errors = compile(
            &ClassSource {
                name: "S",
                graph: &graph,
                variables: &vars,
                events: &[],
                known_events: &known,
                version: 0,
            },
            &registry,
        )
        .unwrap_err();
        let text: Vec<String> = errors.iter().map(ToString::to_string).collect();
        assert!(
            text.iter().any(|e| e.contains("no event `Nope`")),
            "{text:?}"
        );
        assert!(text.iter().any(|e| e.contains("placeholder")), "{text:?}");
    }

    /// A saved graph may hold a node that is gone: it says what to use instead,
    /// once.
    #[test]
    fn a_node_that_is_gone_says_what_to_use() {
        let registry = natives();
        for (gone, says) in [
            ("sleep_ms", "use `delay`"),
            ("run_command", "use `shell_execute`"),
            ("http_get", "never sent a request"),
        ] {
            let mut g = Graph::default();
            g.node("begin", "begin_play", &[P::ExecOut("Body")]);
            g.node("old", gone, &[P::ExecIn]);
            g.exec("begin", "Body", "old");
            let graph = g.build();
            let errors = compile(
                &ClassSource {
                    name: "S",
                    graph: &graph,
                    variables: &[],
                    events: &[],
                    known_events: &[],
                    version: 0,
                },
                &registry,
            )
            .unwrap_err();
            assert_eq!(errors.len(), 1, "{errors:?}");
            assert_eq!(errors[0].node.as_deref(), Some("old"));
            let text = errors[0].to_string();
            assert!(text.contains(&format!("`{gone}` is gone")), "{text}");
            assert!(text.contains(says), "{text}");
        }
    }

    #[test]
    fn animation_notify_entry_point_requires_component_scope() {
        let signature = EventSignature {
            id: 91,
            name: "animseq::6f3f5b1e-9e4c-4f7f-b97d-7e37f21f8d44.footstep".into(),
            fields: vec![
                EventField::new("entity", Type::Entity),
                EventField::new("source", Type::Entity),
                EventField::new("clip_time", Type::Float),
                EventField::new("surface", Type::Str),
            ],
        };
        let mut graph = Graph::default();
        graph
            .node(
                "on_footstep",
                "event::on_component::SkeletalMeshComponent.animseq::6f3f5b1e-9e4c-4f7f-b97d-7e37f21f8d44.footstep",
                &[
                    P::In("component_ref", "SkeletalMeshComponent"),
                    P::ExecOut("Body"),
                    P::Out("entity", "Entity"),
                    P::Out("source", "Entity"),
                    P::Out("clip_time", "f64"),
                    P::Out("surface", "String"),
                ],
            )
            .prop("on_footstep", "component_type", json!("SkeletalMeshComponent"));
        let graph = graph.build();
        let module = compile(
            &ClassSource {
                name: "NotifyReceiver",
                graph: &graph,
                variables: &[],
                events: &[],
                known_events: &[signature],
                version: 0,
            },
            &natives(),
        )
        .unwrap_or_else(|diagnostics| panic!("{diagnostics:?}"));

        assert_eq!(module.subscriptions.len(), 1);
        assert!(matches!(
            module.subscriptions[0].scope,
            SubscriptionScope::Component(_)
        ));
        assert_eq!(
            module.subscriptions[0].event,
            EventRef::Name("animseq::6f3f5b1e-9e4c-4f7f-b97d-7e37f21f8d44.footstep".into())
        );
    }

    #[test]
    fn montage_events_are_component_scoped_entry_points_with_their_asset_identity() {
        for (item, fields) in [
            (
                "lifecycle_ended",
                vec![
                    EventField::new("result", Type::Str),
                    EventField::new("instance", Type::Int),
                ],
            ),
            ("hit", vec![EventField::new("notify_phase", Type::Str)]),
        ] {
            let name = format!("montage::6f3f5b1e-9e4c-4f7f-b97d-7e37f21f8d44.{item}");
            let mut event_fields = vec![
                EventField::new("entity", Type::Entity),
                EventField::new("source", Type::Entity),
            ];
            event_fields.extend(fields);
            let signature = EventSignature {
                id: 92,
                name: name.clone(),
                fields: event_fields.clone(),
            };
            let mut pins = vec![
                P::In("component_ref", "AnimationComponent"),
                P::ExecOut("Body"),
            ];
            pins.push(P::Out("entity", "Entity"));
            pins.push(P::Out("source", "Entity"));
            for field in event_fields.iter().skip(2) {
                pins.push(P::Out(
                    Box::leak(field.name.clone().into_boxed_str()),
                    if field.ty == Type::Int {
                        "i64"
                    } else {
                        "String"
                    },
                ));
            }
            let mut graph = Graph::default();
            graph
                .node(
                    "on_event",
                    &format!("event::on_component::AnimationComponent.{name}"),
                    &pins,
                )
                .prop("on_event", "component_type", json!("AnimationComponent"));
            let graph = graph.build();
            let module = compile(
                &ClassSource {
                    name: "MontageReceiver",
                    graph: &graph,
                    variables: &[],
                    events: &[],
                    known_events: &[signature],
                    version: 0,
                },
                &natives(),
            )
            .unwrap_or_else(|diagnostics| panic!("{item}: {diagnostics:?}"));
            assert_eq!(module.subscriptions.len(), 1, "{item}");
            assert!(
                matches!(
                    module.subscriptions[0].scope,
                    SubscriptionScope::Component(_)
                ),
                "{item}"
            );
            assert_eq!(
                module.subscriptions[0].event,
                EventRef::Name(name),
                "the event keeps the Montage's canonical name"
            );
        }
    }

    #[test]
    fn animation_state_events_are_component_scoped_entry_points_filtered_to_their_graph() {
        for kind in [
            "state_entered",
            "state_exited",
            "state_transition_started",
            "state_transition_completed",
        ] {
            let name = format!("animgraph::6f3f5b1e-9e4c-4f7f-b97d-7e37f21f8d44.{kind}");
            let mut event_fields = vec![
                EventField::new("entity", Type::Entity),
                EventField::new("source", Type::Entity),
            ];
            event_fields.push(EventField::new("machine", Type::Str));
            event_fields.push(EventField::new("state", Type::Str));
            let signature = EventSignature {
                id: 93,
                name: name.clone(),
                fields: event_fields.clone(),
            };
            let mut pins = vec![
                P::In("component_ref", "AnimationComponent"),
                P::ExecOut("Body"),
            ];
            pins.push(P::Out("entity", "Entity"));
            pins.push(P::Out("source", "Entity"));
            pins.push(P::Out("machine", "String"));
            pins.push(P::Out("state", "String"));
            let mut graph = Graph::default();
            graph
                .node(
                    "on_event",
                    &format!("event::on_component::AnimationComponent.{name}"),
                    &pins,
                )
                .prop("on_event", "component_type", json!("AnimationComponent"));
            let graph = graph.build();
            let module = compile(
                &ClassSource {
                    name: "StateReceiver",
                    graph: &graph,
                    variables: &[],
                    events: &[],
                    known_events: &[signature],
                    version: 0,
                },
                &natives(),
            )
            .unwrap_or_else(|diagnostics| panic!("{kind}: {diagnostics:?}"));
            assert_eq!(module.subscriptions.len(), 1, "{kind}");
            assert!(
                matches!(
                    module.subscriptions[0].scope,
                    SubscriptionScope::Component(_)
                ),
                "{kind}"
            );
            assert_eq!(
                module.subscriptions[0].event,
                EventRef::Name(name),
                "the event keeps the graph's canonical name"
            );
        }
    }

    /// A character Blueprint handles the player's `input::Move.triggered`: the
    /// node is offered as an entry point that listens on the object's own
    /// channel by default (the event's first field is `entity`), so it hears
    /// only its own player's input.
    #[test]
    fn an_input_action_event_is_a_self_scoped_entry_point() {
        let mut fields = vec![EventField::new("entity", Type::Entity)];
        fields.extend(
            ["value", "x", "y", "z", "elapsed", "triggered_for"]
                .map(|f| EventField::new(f, Type::Float)),
        );
        let signature = EventSignature {
            id: 7_001,
            name: "input::Move.triggered".into(),
            fields,
        };

        let nodes = event_nodes(&[PaletteEvent {
            signature: signature.clone(),
            category: "Input/Move".into(),
            declared_here: false,
        }]);
        let on = nodes
            .iter()
            .find(|n| n.node_type == "event::on::input::Move.triggered")
            .unwrap();
        assert!(on.is_event);
        assert_eq!(on.category, "Events/Input/Move");
        assert_eq!(on.properties, vec![("scope".to_owned(), "self".to_owned())]);
        assert_eq!(on.outputs[0], ("entity".to_owned(), "Entity".to_owned()));
        assert_eq!(on.outputs[2], ("x".to_owned(), "f64".to_owned()));

        let mut pins = vec![P::ExecOut("Body"), P::Out("entity", "Entity")];
        pins.extend(["value", "x", "y", "z", "elapsed", "triggered_for"].map(|f| P::Out(f, "f64")));
        let mut graph = Graph::default();
        graph.node("on_move", "event::on::input::Move.triggered", &pins);
        let graph = graph.build();
        let module = compile(
            &ClassSource {
                name: "Hero",
                graph: &graph,
                variables: &[],
                events: &[],
                known_events: &[signature],
                version: 0,
            },
            &natives(),
        )
        .unwrap_or_else(|diagnostics| panic!("{diagnostics:?}"));
        assert_eq!(module.subscriptions.len(), 1);
        assert_eq!(module.subscriptions[0].scope, SubscriptionScope::Self_);
        assert_eq!(
            module.subscriptions[0].event,
            EventRef::Name("input::Move.triggered".into())
        );
    }

    /// One node, several exec outputs: `event::on_each` compiles to one handler
    /// and one subscription per exec output, each running only its own chain,
    /// all reading the node's shared data pins. This is the shape an
    /// "On Input Action" node with one exec output per phase needs.
    #[test]
    fn one_event_node_with_an_exec_output_per_event_compiles_one_handler_each() {
        let sig = |name: &str, id: u64| EventSignature {
            id,
            name: name.into(),
            fields: vec![
                EventField::new("entity", Type::Entity),
                EventField::new("x", Type::Float),
            ],
        };
        let known = [
            sig("input::Move.started", 1),
            sig("input::Move.triggered", 2),
            sig("input::Move.completed", 3),
        ];
        let vars = vec![
            var("started_by", "Entity", None),
            var("triggered_by", "Entity", None),
        ];
        let mut g = Graph::default();
        g.node(
            "on_move",
            "event::on_each",
            &[
                P::ExecOut("Started"),
                P::ExecOut("Triggered"),
                P::Out("entity", "Entity"),
                P::Out("x", "f64"),
            ],
        );
        g.prop(
            "on_move",
            "events",
            json!("Started=input::Move.started, Triggered=input::Move.triggered"),
        );
        g.set_var("s_set", "started_by", "Entity");
        g.set_var("t_set", "triggered_by", "Entity");
        g.data("on_move", "entity", "s_set", "value");
        g.data("on_move", "entity", "t_set", "value");
        g.exec("on_move", "Started", "s_set");
        g.exec("on_move", "Triggered", "t_set");
        let graph = g.build();
        let module = compile(
            &ClassSource {
                name: "Hero",
                graph: &graph,
                variables: &vars,
                events: &[],
                known_events: &known,
                version: 0,
            },
            &natives(),
        )
        .unwrap_or_else(|d| panic!("{d:?}"));

        let names: Vec<_> = module
            .subscriptions
            .iter()
            .map(|s| s.event.clone())
            .collect();
        assert_eq!(
            names,
            [
                EventRef::Name("input::Move.started".into()),
                EventRef::Name("input::Move.triggered".into())
            ],
            "one subscription per exec output; Completed has no pin and is not heard"
        );
        assert!(
            module
                .subscriptions
                .iter()
                .all(|s| s.scope == SubscriptionScope::Self_)
        );
        assert_ne!(
            module.subscriptions[0].handler, module.subscriptions[1].handler,
            "each phase is its own handler"
        );
        let stores = |handler: u32| -> Vec<u32> {
            module.functions[handler as usize]
                .code
                .iter()
                .filter_map(|i| match i {
                    pulsar_script_vm::Instr::StoreVar { var, .. } => Some(*var),
                    _ => None,
                })
                .collect()
        };
        let started = stores(module.subscriptions[0].handler);
        let triggered = stores(module.subscriptions[1].handler);
        assert_eq!(started.len(), 1, "Started runs only its own chain");
        assert_eq!(triggered.len(), 1, "Triggered runs only its own chain");
        assert_ne!(started, triggered);
    }

    #[test]
    fn an_each_event_node_with_mismatched_payloads_is_an_error() {
        let a = EventSignature {
            id: 1,
            name: "a.one".into(),
            fields: vec![EventField::new("x", Type::Float)],
        };
        let b = EventSignature {
            id: 2,
            name: "a.two".into(),
            fields: vec![EventField::new("x", Type::Int)],
        };
        let mut g = Graph::default();
        g.node(
            "n",
            "event::on_each",
            &[P::ExecOut("One"), P::ExecOut("Two"), P::Out("x", "f64")],
        );
        g.prop("n", "events", json!("One=a.one,Two=a.two"));
        let graph = g.build();
        let errs = compile(
            &ClassSource {
                name: "E",
                graph: &graph,
                variables: &[],
                events: &[],
                known_events: &[a, b],
                version: 0,
            },
            &natives(),
        )
        .unwrap_err();
        assert!(
            errs.iter()
                .any(|d| d.to_string().contains("different payload")),
            "{errs:?}"
        );
    }

    #[test]
    fn palette_lists_event_nodes_by_category() {
        let events = [
            PaletteEvent {
                signature: hit(),
                category: "Physics".into(),
                declared_here: false,
            },
            PaletteEvent {
                signature: level_loaded(),
                category: "Lifecycle".into(),
                declared_here: false,
            },
        ];
        let nodes = event_nodes(&events);
        assert_eq!(nodes.len(), 8);
        let on_hit = nodes
            .iter()
            .find(|n| n.node_type == "event::on::Hit")
            .unwrap();
        assert_eq!(on_hit.category, "Events/Physics");
        assert!(on_hit.is_event);
        assert_eq!(
            on_hit.properties,
            vec![("scope".to_owned(), "self".to_owned())]
        );
        assert_eq!(on_hit.outputs[1], ("other".to_owned(), "Entity".to_owned()));
        let send = nodes
            .iter()
            .find(|n| n.node_type == "event::send::Hit")
            .unwrap();
        assert_eq!(send.name, "Send Hit to");
        assert_eq!(send.inputs[0], ("target".to_owned(), "Entity".to_owned()));
        let ll = nodes
            .iter()
            .find(|n| n.node_type == "event::on::LevelLoaded")
            .unwrap();
        assert_eq!(ll.properties[0].1, "global");
    }
}

// ---- value-type literals on unconnected pins ------------------------------------

/// `count = round(V2::length(<literal>))` for each way the editor may store
/// a value-type default.
#[test]
fn unconnected_value_type_pins_use_their_literal() {
    for literal in [json!([3, 4]), json!({"x": 3, "y": 4}), json!("(3, 4)")] {
        let mut g = Graph::default();
        g.event("bp", "begin_play");
        g.node(
            "len",
            "native::V2::length",
            &[P::In("self", "V2"), P::Out("result", "f64")],
        );
        g.prop("len", "self", literal.clone());
        g.node(
            "round",
            "to_int",
            &[P::In("x", "f64"), P::Out("result", "i64")],
        )
        .data("len", "result", "round", "x");
        g.set_var("set", "count", "i64")
            .data("round", "result", "set", "value");
        g.exec("bp", "Body", "set");

        let registry = {
            let mut r = natives();
            r.register(
                NativeFn::builder("std::to_int")
                    .pure()
                    .params(["x"])
                    .build(|x: f64| x.round() as i64),
            )
            .unwrap();
            r
        };
        let built = g.build();
        let vars = log_vars();
        let module = compile(
            &ClassSource {
                name: "Literal",
                graph: &built,
                variables: &vars,
                events: &[],
                known_events: &[],
                version: 0,
            },
            &registry,
        )
        .unwrap_or_else(|d| panic!("{literal}: {d:?}"));
        assert!(
            module
                .constants
                .iter()
                .any(|c| matches!(c, pulsar_script_vm::Constant::Value { ty, .. } if ty == "V2")),
            "{literal}: literal must be a pooled constant"
        );
        let program = Program::link(Arc::new(module), &registry).unwrap();
        let mut world = World::new();
        let e = world.spawn();
        let mut inst = program.instantiate();
        let mut host = Host::new(&mut world, e);
        Vm::new()
            .call(
                &program,
                &mut inst,
                program.entry("begin_play").unwrap(),
                &[],
                &mut host,
                &mut Budget::new(1000),
            )
            .unwrap();
        assert_eq!(
            program.var(&inst, program.variable("count").unwrap()),
            Some(&Value::Int(5)),
            "{literal}"
        );
    }
}

#[test]
fn malformed_value_type_literals_are_reported_on_their_node() {
    for literal in [
        json!([1]),
        json!([1, "x"]),
        json!({"x": 1}),
        json!("not numbers"),
        json!(true),
    ] {
        let mut g = Graph::default();
        g.event("bp", "begin_play");
        g.node(
            "len",
            "native::V2::length",
            &[P::In("self", "V2"), P::Out("result", "f64")],
        );
        g.prop("len", "self", literal.clone());
        g.node(
            "round",
            "to_int",
            &[P::In("x", "f64"), P::Out("result", "i64")],
        )
        .data("len", "result", "round", "x");
        g.set_var("set", "count", "i64")
            .data("round", "result", "set", "value");
        g.exec("bp", "Body", "set");
        let registry = {
            let mut r = natives();
            r.register(
                NativeFn::builder("std::to_int")
                    .pure()
                    .params(["x"])
                    .build(|x: f64| x.round() as i64),
            )
            .unwrap();
            r
        };
        let built = g.build();
        let vars = log_vars();
        let diagnostics = compile(
            &ClassSource {
                name: "Literal",
                graph: &built,
                variables: &vars,
                events: &[],
                known_events: &[],
                version: 0,
            },
            &registry,
        )
        .expect_err(&literal.to_string());
        assert!(
            diagnostics
                .iter()
                .any(|d| d.node.as_deref() == Some("len") && d.message.contains("is not a valid")),
            "{literal}: {diagnostics:?}"
        );
    }
}

// ---- conformance fixtures --------------------------------------------------------
//
// Blueprint graphs compiled to modules for `pulsar_script_conformance`, which
// runs each interpreted and as generated Rust and compares them. They cover the
// stateful flow nodes (per-instance hidden state), delays, loops that wait, and
// selector natives. The checked-in JSON must match what the compiler emits now;
// regenerate it with
// `cargo test -p blueprint_compiler regenerate_conformance_fixtures -- --ignored`.

mod conformance_fixtures {
    use super::*;

    fn compiled(name: &str, g: &Graph) -> pulsar_script_vm::Module {
        let built = g.build();
        let vars = log_vars();
        compile(
            &ClassSource {
                name,
                graph: &built,
                variables: &vars,
                events: &[],
                known_events: &[],
                version: 0,
            },
            &conformance_natives(),
        )
        .unwrap_or_else(|d| panic!("{name}: {d:?}"))
    }

    /// The natives the graphs import. `pulsar_script_conformance` registers
    /// the same ones.
    fn conformance_natives() -> NativeRegistry {
        let mut r = natives();
        r.register(
            NativeFn::builder("std::to_int")
                .pure()
                .params(["x"])
                .build(|x: f64| x.round() as i64),
        )
        .unwrap();
        r.register(
            NativeFn::builder("std::pick")
                .attr("exec_outputs", "X,Y,Z")
                .params(["n", "result"])
                .build_raw(
                    pulsar_script_vm::Signature::new(
                        [
                            pulsar_script_vm::Param::new(pulsar_script_vm::Type::Int),
                            pulsar_script_vm::Param::inout(pulsar_script_vm::Type::Int),
                        ],
                        pulsar_script_vm::Type::Int,
                    ),
                    Box::new(|_, args| {
                        let n = args[0].as_int().unwrap();
                        args[1] = Value::Int(n * 10);
                        Ok(Value::Int(n % 3))
                    }),
                ),
        )
        .unwrap();
        r
    }

    pub fn modules() -> Vec<pulsar_script_vm::Module> {
        let mut out = Vec::new();

        // Stateful flow nodes: each owns hidden per-instance state.
        let mut g = Graph::default();
        g.event("ev", "on_fire");
        g.node(
            "once",
            "do_once",
            &[P::ExecIn, P::In("reset", "bool"), P::ExecOut("Then")],
        )
        .prop("once", "reset", json!(false));
        g.node(
            "ff",
            "flip_flop",
            &[P::ExecIn, P::ExecOut("A"), P::ExecOut("B")],
        );
        g.node(
            "dn",
            "do_n",
            &[
                P::ExecIn,
                P::In("n", "i64"),
                P::In("reset", "bool"),
                P::ExecOut("Then"),
            ],
        )
        .prop("dn", "n", json!(2))
        .prop("dn", "reset", json!(false));
        g.node(
            "mg",
            "multi_gate",
            &[
                P::ExecIn,
                P::In("reset", "bool"),
                P::ExecOut("Output0"),
                P::ExecOut("Output1"),
                P::ExecOut("Output2"),
                P::ExecOut("Output3"),
            ],
        )
        .prop("mg", "reset", json!(false));
        g.log("lo", "o")
            .log("la", "a")
            .log("lb", "b")
            .log("ln", "n");
        g.log("m0", "0")
            .log("m1", "1")
            .log("m2", "2")
            .log("m3", "3");
        g.exec("ev", "Body", "once").exec("once", "Then", "lo");
        g.exec("ev", "Body", "ff")
            .exec("ff", "A", "la")
            .exec("ff", "B", "lb");
        g.exec("ev", "Body", "dn").exec("dn", "Then", "ln");
        g.exec("ev", "Body", "mg");
        g.exec("mg", "Output0", "m0")
            .exec("mg", "Output1", "m1")
            .exec("mg", "Output2", "m2")
            .exec("mg", "Output3", "m3");
        // A gate driven by event parameters, and a do_once with a wired reset.
        g.node(
            "ctl",
            "on_ctl",
            &[
                P::ExecOut("Body"),
                P::Out("open", "bool"),
                P::Out("close", "bool"),
            ],
        );
        g.node(
            "gt",
            "gate",
            &[
                P::ExecIn,
                P::In("open", "bool"),
                P::In("close", "bool"),
                P::ExecOut("Then"),
            ],
        );
        g.data("ctl", "open", "gt", "open")
            .data("ctl", "close", "gt", "close")
            .exec("ctl", "Body", "gt");
        g.log("lg", "g").exec("gt", "Then", "lg");
        g.node(
            "rst",
            "on_reset",
            &[P::ExecOut("Body"), P::Out("reset", "bool")],
        );
        g.node(
            "once2",
            "do_once",
            &[P::ExecIn, P::In("reset", "bool"), P::ExecOut("Then")],
        );
        g.data("rst", "reset", "once2", "reset")
            .exec("rst", "Body", "once2");
        g.log("lr", "r").exec("once2", "Then", "lr");
        out.push(compiled("bp_state", &g));

        // Delays: one, a retriggerable one, and two in a row (separate state).
        let mut g = Graph::default();
        g.event("ev", "on_fire");
        g.log("a", "a").log("b", "b");
        g.node(
            "wait",
            "delay",
            &[
                P::ExecIn,
                P::In("milliseconds", "i64"),
                P::ExecOut("Completed"),
            ],
        )
        .prop("wait", "milliseconds", json!(500));
        g.exec("ev", "Body", "a")
            .exec("a", "exec_out", "wait")
            .exec("wait", "Completed", "b");
        g.event("rt", "on_retrigger");
        g.node(
            "rwait",
            "retriggerable_delay",
            &[P::ExecIn, P::In("delay_ms", "i64"), P::ExecOut("Completed")],
        )
        .prop("rwait", "delay_ms", json!(1000));
        g.log("rdone", "!")
            .exec("rt", "Body", "rwait")
            .exec("rwait", "Completed", "rdone");
        g.event("two", "on_two");
        g.node(
            "d1",
            "delay",
            &[
                P::ExecIn,
                P::In("milliseconds", "i64"),
                P::ExecOut("Completed"),
            ],
        )
        .prop("d1", "milliseconds", json!(200));
        g.node(
            "d2",
            "delay",
            &[
                P::ExecIn,
                P::In("milliseconds", "i64"),
                P::ExecOut("Completed"),
            ],
        )
        .prop("d2", "milliseconds", json!(300));
        g.log("lx", "x").log("ly", "y");
        g.exec("two", "Body", "d1")
            .exec("d1", "Completed", "lx")
            .exec("lx", "exec_out", "d2")
            .exec("d2", "Completed", "ly");
        out.push(compiled("bp_delays", &g));

        // Loops (a while loop waits one frame per iteration), branches, sequences.
        let mut g = Graph::default();
        g.event("bp", "begin_play");
        g.node(
            "for",
            "for_loop",
            &[P::ExecIn, P::In("count", "i64"), P::ExecOut("Body")],
        )
        .prop("for", "count", json!(4));
        g.log("body", "x")
            .exec("bp", "Body", "for")
            .exec("for", "Body", "body");
        g.event("bp2", "on_count");
        g.get_var("c1", "count", "i64").node(
            "lt",
            "less",
            &[
                P::In("a", "i64"),
                P::In("b", "i64"),
                P::Out("result", "bool"),
            ],
        );
        g.prop("lt", "b", json!(3)).data("c1", "value", "lt", "a");
        g.node(
            "wh",
            "while_loop",
            &[P::ExecIn, P::In("condition", "bool"), P::ExecOut("Body")],
        )
        .data("lt", "result", "wh", "condition");
        g.get_var("c2", "count", "i64")
            .add("inc")
            .prop("inc", "b", json!(1))
            .data("c2", "value", "inc", "a");
        g.set_var("setc", "count", "i64")
            .data("inc", "result", "setc", "value");
        g.exec("bp2", "Body", "wh").exec("wh", "Body", "setc");
        g.node(
            "chk",
            "on_check",
            &[P::ExecOut("Body"), P::Out("flag", "bool")],
        );
        g.node(
            "br",
            "branch",
            &[
                P::ExecIn,
                P::In("condition", "bool"),
                P::ExecOut("True"),
                P::ExecOut("False"),
            ],
        );
        g.data("chk", "flag", "br", "condition")
            .exec("chk", "Body", "br");
        g.log("yes", "Y")
            .log("no", "N")
            .exec("br", "True", "yes")
            .exec("br", "False", "no");
        g.event("sq", "on_seq");
        g.node(
            "seq",
            "sequence",
            &[P::ExecIn, P::ExecOut("Then0"), P::ExecOut("Then1")],
        );
        g.log("sa", "A").log("sb", "B").log("st", "!");
        g.exec("sq", "Body", "seq")
            .exec("seq", "Then0", "sa")
            .exec("seq", "Then1", "sb");
        g.exec("sa", "exec_out", "st").exec("sb", "exec_out", "st");
        out.push(compiled("bp_loops", &g));

        // A selector native choosing among exec outputs, with an inout result.
        let mut g = Graph::default();
        g.node("ev", "on_pick", &[P::ExecOut("Body"), P::Out("n", "i64")]);
        g.node(
            "pick",
            "pick",
            &[
                P::ExecIn,
                P::In("n", "i64"),
                P::ExecOut("X"),
                P::ExecOut("Y"),
                P::ExecOut("Z"),
                P::Out("result", "i64"),
            ],
        );
        g.data("ev", "n", "pick", "n").exec("ev", "Body", "pick");
        g.log("x", "x").log("y", "y").log("z", "z");
        g.exec("pick", "X", "x")
            .exec("pick", "Y", "y")
            .exec("pick", "Z", "z");
        g.set_var("setc", "count", "i64")
            .data("pick", "result", "setc", "value")
            .exec("z", "exec_out", "setc");
        out.push(compiled("bp_pick", &g));

        // The same behaviour as the TypeScript `Beacon` class of `pulsar_script_ts`'s
        // parity test: do-once, flip-flop, do-n and a delay that ignores re-triggers
        // while it counts down, each logging a letter.
        let mut g = Graph::default();
        g.event("ev", "on_fire");
        g.node(
            "once",
            "do_once",
            &[P::ExecIn, P::In("reset", "bool"), P::ExecOut("Then")],
        )
        .prop("once", "reset", json!(false));
        g.node(
            "ff",
            "flip_flop",
            &[P::ExecIn, P::ExecOut("A"), P::ExecOut("B")],
        );
        g.node(
            "dn",
            "do_n",
            &[
                P::ExecIn,
                P::In("n", "i64"),
                P::In("reset", "bool"),
                P::ExecOut("Then"),
            ],
        )
        .prop("dn", "n", json!(2))
        .prop("dn", "reset", json!(false));
        g.node(
            "wait",
            "delay",
            &[
                P::ExecIn,
                P::In("milliseconds", "i64"),
                P::ExecOut("Completed"),
            ],
        )
        .prop("wait", "milliseconds", json!(500));
        g.log("lo", "o")
            .log("la", "a")
            .log("lb", "b")
            .log("ln", "n")
            .log("ld", "d");
        g.exec("ev", "Body", "once").exec("once", "Then", "lo");
        g.exec("ev", "Body", "ff")
            .exec("ff", "A", "la")
            .exec("ff", "B", "lb");
        g.exec("ev", "Body", "dn").exec("dn", "Then", "ln");
        g.exec("ev", "Body", "wait").exec("wait", "Completed", "ld");
        out.push(compiled("bp_beacon", &g));
        out
    }

    fn dir() -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../../crates/core/pulsar_script_conformance/fixtures")
    }

    #[test]
    fn conformance_fixtures_are_current() {
        let dir = dir();
        if !dir.is_dir() {
            return; // built outside the Pulsar-Native monorepo
        }
        for module in modules() {
            let path = dir.join(format!("{}.module.json", module.name));
            let committed = std::fs::read_to_string(&path)
                .unwrap_or_else(|_| panic!("{} is missing", path.display()));
            assert_eq!(
                pulsar_script_vm::Module::from_json(&committed).unwrap(),
                module,
                "{}: run the ignored `regenerate_conformance_fixtures` test",
                module.name
            );
        }
    }

    #[test]
    #[ignore = "writes the checked-in conformance fixtures"]
    fn regenerate_conformance_fixtures() {
        let dir = dir();
        std::fs::create_dir_all(&dir).unwrap();
        for module in modules() {
            std::fs::write(
                dir.join(format!("{}.module.json", module.name)),
                module.to_json().unwrap() + "\n",
            )
            .unwrap();
        }
    }
}

/// A family node (`event::family::<id>`): the same one-handler-per-exec-output
/// compile as `event::on_each`, plus typed data outputs built from the raw
/// event's fields by its `lowering` property.
mod family_nodes {
    use super::*;
    use blueprint_compiler::{ClassSource, Diagnostic, compile};
    use pulsar_script_math as _;
    use pulsar_script_vm::{EventField, EventSignature, Type};

    fn input_event(name: &str, id: u64) -> EventSignature {
        let mut fields = vec![EventField::new("entity", Type::Entity)];
        fields.extend(
            ["value", "x", "y", "z", "elapsed", "triggered_for"]
                .map(|f| EventField::new(f, Type::Float)),
        );
        EventSignature {
            id,
            name: name.into(),
            fields,
        }
    }

    fn compile_family(lowering: &str) -> Result<pulsar_script_vm::Module, Vec<Diagnostic>> {
        let known = [
            input_event("input::Move.started", 1),
            input_event("input::Move.triggered", 2),
        ];
        let vars = vec![var("seen", "Vec2", None)];
        let mut g = Graph::default();
        g.node(
            "on_move",
            "event::family::input.action",
            &[
                P::ExecOut("Started"),
                P::ExecOut("Triggered"),
                P::Out("Value", "Vec2"),
                P::Out("Pressed", "bool"),
                P::Out("Elapsed", "f64"),
                P::Out("Entity", "Entity"),
            ],
        );
        g.prop(
            "on_move",
            "events",
            json!("Started=input::Move.started,Triggered=input::Move.triggered"),
        );
        g.prop("on_move", "lowering", json!(lowering));
        g.set_var("set_seen", "seen", "Vec2");
        g.data("on_move", "Value", "set_seen", "value");
        g.exec("on_move", "Triggered", "set_seen");
        g.exec("on_move", "Started", "set_seen");
        let graph = g.build();
        compile(
            &ClassSource {
                name: "Hero",
                graph: &graph,
                variables: &vars,
                events: &[],
                known_events: &known,
                version: 0,
            },
            &natives(),
        )
    }

    const LOWERING: &str =
        "Value=vec2:x,y;Pressed=bool:value;Elapsed=f64:elapsed;Entity=entity:entity";

    #[test]
    fn a_2d_action_value_is_a_vec2_built_from_x_and_y() {
        let module = compile_family(LOWERING).unwrap_or_else(|d| panic!("{d:?}"));
        assert_eq!(module.subscriptions.len(), 2, "one per exec output");
        let triggered = &module.functions[module.subscriptions[1].handler as usize];
        assert!(
            triggered
                .code
                .iter()
                .any(|i| matches!(i, pulsar_script_vm::Instr::CallNative { .. })),
            "Vec2::new is called"
        );
        assert!(
            triggered
                .code
                .iter()
                .any(|i| matches!(i, pulsar_script_vm::Instr::StoreVar { .. }))
        );
        assert!(
            module.imports.iter().any(|i| i.name == "Vec2::new"),
            "the native is imported"
        );
    }

    #[test]
    fn a_family_node_whose_action_is_gone_names_the_action() {
        let vars = vec![var("seen", "Vec2", None)];
        let mut g = Graph::default();
        g.node(
            "on_move",
            // As the palette makes it: bound to one action by its id.
            "event::family::input.action:5f0c",
            &[P::ExecOut("Triggered"), P::Out("Value", "Vec2")],
        );
        g.prop(
            "on_move",
            "events",
            json!("Triggered=input::IA_Move.triggered"),
        );
        g.prop("on_move", "lowering", json!("Value=vec2:x,y"));
        g.set_var("set_seen", "seen", "Vec2");
        g.data("on_move", "Value", "set_seen", "value");
        g.exec("on_move", "Triggered", "set_seen");
        let graph = g.build();
        // The mapping no longer has IA_Move: no signature for its events.
        let errors = compile(
            &ClassSource {
                name: "Hero",
                graph: &graph,
                variables: &vars,
                events: &[],
                known_events: &[],
                version: 0,
            },
            &natives(),
        )
        .unwrap_err();
        let text: Vec<String> = errors.iter().map(ToString::to_string).collect();
        assert!(
            text.iter().any(|e| e.contains("`IA_Move` is gone")
                && e.contains("this `input.action` node")
                && e.contains("`input::IA_Move.triggered`, which nothing offers now")),
            "{text:?}"
        );
    }

    #[test]
    fn a_bad_lowering_is_an_error_on_the_node() {
        let errors = compile_family("Value=vec2:x,nope").unwrap_err();
        assert!(
            errors
                .iter()
                .any(|d| d.to_string().contains("no field `nope`")),
            "{errors:?}"
        );
        let errors = compile_family("Value=quaternion:x,y").unwrap_err();
        assert!(
            errors
                .iter()
                .any(|d| d.to_string().contains("unknown lowering")),
            "{errors:?}"
        );
        let errors = compile_family("Value=vec3:x,y").unwrap_err();
        assert!(
            errors
                .iter()
                .any(|d| d.to_string().contains("needs 3 field")),
            "{errors:?}"
        );
    }
}

mod family_component_scope {
    use super::*;
    use blueprint_compiler::{ClassSource, compile};
    use pulsar_script_vm::{EventField, EventSignature, SubscriptionScope, Type};

    /// A family node has a `component_ref` pin; wired it listens to that component's
    /// owner; unwired it keeps its `scope` property.
    #[test]
    fn an_unwired_component_ref_leaves_the_family_nodes_scope_property_alone() {
        let sig = EventSignature {
            id: 1,
            name: "input::Move.triggered".into(),
            fields: vec![EventField::new("entity", Type::Entity)],
        };
        let vars = vec![var("seen", "Entity", None)];
        let mut g = Graph::default();
        g.node(
            "on_move",
            "event::family::input.action",
            &[
                P::In("component_ref", "PlayerInputComponent"),
                P::ExecOut("Triggered"),
                P::Out("Entity", "Entity"),
            ],
        );
        g.prop(
            "on_move",
            "events",
            json!("Triggered=input::Move.triggered"),
        );
        g.prop("on_move", "lowering", json!("Entity=entity:entity"));
        g.prop("on_move", "component_type", json!("PlayerInputComponent"));
        g.prop("on_move", "scope", json!("self"));
        g.set_var("set_seen", "seen", "Entity");
        g.exec("on_move", "Triggered", "set_seen");
        let graph = g.build();
        let module = compile(
            &ClassSource {
                name: "Hero",
                graph: &graph,
                variables: &vars,
                events: &[],
                known_events: std::slice::from_ref(&sig),
                version: 0,
            },
            &natives(),
        );
        // The node has no wire into `component_ref` here: the subscription is
        // the property's (the wired case is the test below).
        let module = module.unwrap_or_else(|d| panic!("{d:?}"));
        assert_eq!(module.subscriptions[0].scope, SubscriptionScope::Self_);
    }

    /// Wired from a prefab slot's component reference, the node listens to that
    /// component (the slot's handle variable), whatever its `scope` property says.
    #[test]
    fn a_wired_component_ref_scopes_the_family_node_to_that_component() {
        const SLOT: &str = "6d1f2c3a-0b4e-4f5a-9c8d-7e6f5a4b3c2d";
        let sig = EventSignature {
            id: 1,
            name: "input::Move.triggered".into(),
            fields: vec![EventField::new("entity", Type::Entity)],
        };
        let vars = vec![var("seen", "Entity", None)];
        let mut g = Graph::default();
        g.node(
            "input",
            "get_component_ref::PlayerInputComponent::0",
            &[P::Out("component", "PlayerInputComponent")],
        )
        .prop("input", "slot_id", json!(SLOT));
        g.node(
            "on_move",
            "event::family::input.action",
            &[
                P::In("component_ref", "PlayerInputComponent"),
                P::ExecOut("Triggered"),
                P::Out("Entity", "Entity"),
            ],
        );
        g.prop(
            "on_move",
            "events",
            json!("Triggered=input::Move.triggered"),
        );
        g.prop("on_move", "lowering", json!("Entity=entity:entity"));
        g.prop("on_move", "component_type", json!("PlayerInputComponent"));
        g.prop("on_move", "scope", json!("self"));
        g.data("input", "component", "on_move", "component_ref");
        g.set_var("set_seen", "seen", "Entity");
        g.exec("on_move", "Triggered", "set_seen");
        let graph = g.build();
        let module = compile(
            &ClassSource {
                name: "Hero",
                graph: &graph,
                variables: &vars,
                events: &[],
                known_events: std::slice::from_ref(&sig),
                version: 0,
            },
            &natives(),
        )
        .unwrap_or_else(|d| panic!("{d:?}"));
        assert_eq!(module.subscriptions.len(), 1);
        let SubscriptionScope::Component(variable) = module.subscriptions[0].scope else {
            panic!("{:?}", module.subscriptions[0].scope);
        };
        assert_eq!(
            module.variables[variable as usize].name,
            blueprint_compiler::slot_variable_name(SLOT)
        );
    }
}

mod unwired_arms {
    use super::*;
    use blueprint_compiler::{ClassSource, compile};
    use pulsar_script_vm::{EventField, EventSignature, Type};

    /// A node offers every phase of an action; only the exec outputs something
    /// is wired to are subscribed.
    #[test]
    fn an_exec_output_nothing_is_wired_to_is_not_subscribed() {
        let sig = |name: &str, id: u64| EventSignature {
            id,
            name: name.into(),
            fields: vec![EventField::new("entity", Type::Entity)],
        };
        let known = [
            sig("a.started", 1),
            sig("a.triggered", 2),
            sig("a.completed", 3),
        ];
        let vars = vec![var("seen", "Entity", None)];
        let mut g = Graph::default();
        g.node(
            "n",
            "event::on_each",
            &[
                P::ExecOut("Started"),
                P::ExecOut("Triggered"),
                P::ExecOut("Completed"),
                P::Out("entity", "Entity"),
            ],
        );
        g.prop(
            "n",
            "events",
            json!("Started=a.started,Triggered=a.triggered,Completed=a.completed"),
        );
        g.set_var("set", "seen", "Entity");
        g.data("n", "entity", "set", "value");
        g.exec("n", "Triggered", "set");
        let graph = g.build();
        let module = compile(
            &ClassSource {
                name: "Hero",
                graph: &graph,
                variables: &vars,
                events: &[],
                known_events: &known,
                version: 0,
            },
            &natives(),
        )
        .unwrap_or_else(|d| panic!("{d:?}"));
        assert_eq!(
            module.subscriptions.len(),
            1,
            "only Triggered has a chain: {:?}",
            module.subscriptions
        );
    }
}

mod replication {
    //! Variables a server tells its players, and what runs when one changed.

    use super::*;
    use blueprint_compiler::EventSource;
    use pulsar_script_vm::{Instr, REMOTE_NATIVE, ReplicateTo, Replicated, RunsOn};

    fn compile_with(
        open: VariableSource,
        fields: Vec<(String, String)>,
        runs_on: Option<RunsOn>,
    ) -> Result<pulsar_script_vm::Module, Vec<Diagnostic>> {
        let mut graph = Graph::default();
        graph.node("changed", "on_door_moved", &[P::ExecOut("Body")]);
        graph.set_var("set", "log", "String");
        graph.exec("changed", "Body", "set");
        let events = [EventSource {
            uid: "door-moved".into(),
            name: "Door Moved".into(),
            fields,
            runs_on,
            unreliable: false,
        }];
        let variables = [var("log", "String", None), open];
        compile(
            &ClassSource {
                name: "Door",
                graph: &graph.build(),
                variables: &variables,
                events: &events,
                known_events: &[],
                version: 0,
            },
            &natives(),
        )
    }

    fn open(type_name: &str, event: &str) -> VariableSource {
        VariableSource {
            replicate: Some(ReplicateTo::Everyone),
            on_change: Some(event.into()),
            ..var("open", type_name, None)
        }
    }

    #[test]
    fn a_variable_says_who_is_told_and_what_runs() {
        let module = compile_with(open("bool", "door-moved"), vec![], None).expect("it compiles");
        let told = Replicated {
            variable: 1,
            to: ReplicateTo::Everyone,
        };
        assert_eq!(module.replicated, [told]);
        let watched = module.watched.first().expect("one");
        assert_eq!(watched.variable, 1);
        let handler = &module.functions[watched.handler as usize];
        assert_eq!(handler.name, "on_door_moved");
    }

    #[test]
    fn an_event_says_where_it_runs() {
        let quiet = var("open", "bool", None);
        let field = ("by".to_owned(), "i64".to_owned());
        let module = compile_with(quiet, vec![field], Some(RunsOn::Server)).expect("it compiles");
        let [remote] = module.remote[..] else {
            panic!("{:?}", module.remote);
        };
        assert_eq!((remote.runs_on, remote.reliable), (RunsOn::Server, true));
        let handler = &module.functions[remote.function as usize];
        assert_eq!(handler.name, "on_door_moved");
        // Before anything else of it, the call asks whether it runs here.
        let mut code = handler.code.iter();
        let asks = code.find_map(|instr| match instr {
            Instr::CallNative { import, .. } => Some(*import),
            _ => None,
        });
        let asked = &module.imports[asks.expect("it asks") as usize];
        assert!(asked.name.starts_with(REMOTE_NATIVE), "{}", asked.name);
    }

    #[test]
    fn what_cannot_be_sent_or_run_is_said() {
        let wrong = |variable, fields, runs_on| {
            let problems = compile_with(variable, fields, runs_on).expect_err("it is wrong");
            assert_eq!(problems.len(), 1, "{problems:?}");
            problems[0].message.clone()
        };
        let gone = wrong(open("bool", "deleted"), vec![], None);
        assert!(gone.contains("gone"), "{gone}");
        let field = ("by".to_owned(), "i64".to_owned());
        let fields = wrong(open("bool", "door-moved"), vec![field], None);
        assert!(fields.contains("fields"), "{fields}");
        let server = Some(RunsOn::Server);
        let away = wrong(open("bool", "door-moved"), vec![], server);
        assert!(away.contains("another machine"), "{away}");
    }
}

// ---- structs and enums ----------------------------------------------------

fn item_types() -> UserTypes {
    let item: StructAsset = serde_json::from_value(json!({
        "schemaVersion": 1, "typeKind": "struct", "name": "Item", "displayName": "Item",
        "fields": [
            // Declared out of slot order: the tuple follows the slots.
            { "name": "label", "type": { "kind": "Primitive", "name": "String" }, "slot": 1 },
            { "name": "damage", "type": { "kind": "Primitive", "name": "i64" }, "slot": 0, "default": 10 },
            { "name": "rarity", "type": { "kind": "Path", "path": "Rarity" }, "slot": 2 },
        ],
    }))
    .expect("struct");
    let rarity: EnumAsset = serde_json::from_value(json!({
        "schemaVersion": 1, "typeKind": "enum", "name": "Rarity", "displayName": "Rarity",
        "variants": [ { "name": "Common", "value": 3 }, { "name": "Rare", "value": 5 } ],
    }))
    .expect("enum");
    let (types, problems) = UserTypes::new(&[item], &[rarity]);
    assert_eq!(problems, Vec::<String>::new());
    types
}

fn compile_typed(graph: &Graph, variables: &[VariableSource]) -> Result<Run, Vec<Diagnostic>> {
    let registry = natives();
    let g = graph.build();
    let module = compile_with_types(
        &ClassSource {
            name: "Test",
            graph: &g,
            variables,
            events: &[],
            known_events: &[],
            version: 0,
        },
        &registry,
        &item_types(),
    )?;
    // The module is what a packaged game reads.
    let module = Module::decode(&module.to_binary()).expect("decode");
    let program = Program::link(Arc::new(module), &registry).expect("link");
    let mut world = World::new();
    let entity = world.spawn();
    Ok(Run {
        program,
        world,
        entity,
        vm: Vm::new(),
    })
}

#[test]
fn a_struct_variable_starts_with_the_field_defaults_in_slot_order() {
    let mut g = Graph::default();
    g.event("bp", "begin_play");
    let run = compile_typed(&g, &[var("item", "Item", None)]).unwrap_or_else(|d| panic!("{d:?}"));
    let i = run.program.instantiate();
    assert_eq!(
        run.var(&i, "item"),
        Value::tuple(vec![Value::Int(10), Value::from(""), Value::Int(3)])
    );
}

#[test]
fn make_break_and_switch_run() {
    let mut g = Graph::default();
    g.event("bp", "begin_play")
        .node(
            "make",
            "struct::make::Item",
            &[
                P::In("label", "String"),
                P::In("damage", "i64"),
                P::In("rarity", "Rarity"),
                P::Out("result", "Item"),
            ],
        )
        .node(
            "rare",
            "enum::value::Rarity::Rare",
            &[P::Out("result", "Rarity")],
        )
        .set_var("set_item", "item", "Item")
        .node(
            "break",
            "struct::break::Item",
            &[
                P::In("value", "Item"),
                P::Out("label", "String"),
                P::Out("damage", "i64"),
                P::Out("rarity", "Rarity"),
            ],
        )
        .get_var("get_item", "item", "Item")
        .set_var("set_count", "count", "i64")
        .node(
            "switch",
            "enum::switch::Rarity",
            &[
                P::ExecIn,
                P::In("value", "Rarity"),
                P::ExecOut("Common"),
                P::ExecOut("Rare"),
                P::ExecOut("Default"),
            ],
        )
        .log("common", "common")
        .log("rare_log", "rare");
    g.prop("make", "label", json!("sword"))
        .data("rare", "result", "make", "rarity")
        .data("make", "result", "set_item", "value")
        .data("get_item", "value", "break", "value")
        .data("break", "damage", "set_count", "value")
        .data("break", "rarity", "switch", "value")
        .exec("bp", "Body", "set_item")
        .exec("set_item", "exec_out", "set_count")
        .exec("set_count", "exec_out", "switch")
        .exec("switch", "Common", "common")
        .exec("switch", "Rare", "rare_log");
    let mut vars = log_vars();
    vars.push(var("item", "Item", None));
    let mut run = compile_typed(&g, &vars).unwrap_or_else(|d| panic!("{d:?}"));
    let mut i = run.program.instantiate();
    run.call(&mut i, "begin_play", &[]);
    // The unwired `damage` took the field's default.
    assert_eq!(run.var(&i, "count"), Value::Int(10));
    assert_eq!(run.var(&i, "log"), Value::from("rare"));
}

#[test]
fn another_type_cannot_be_wired_in_and_a_gone_variant_is_reported() {
    let mut g = Graph::default();
    g.event("bp", "begin_play")
        .set_var("set", "count", "i64")
        .node(
            "rare",
            "enum::value::Rarity::Rare",
            &[P::Out("result", "Rarity")],
        )
        .node(
            "switch",
            "enum::switch::Rarity",
            &[P::ExecIn, P::In("value", "Rarity"), P::ExecOut("Epic")],
        )
        .log("epic", "epic");
    g.data("rare", "result", "set", "value")
        .exec("bp", "Body", "set")
        .exec("set", "exec_out", "switch")
        .exec("switch", "Epic", "epic");
    let messages: Vec<String> = compile_typed(&g, &log_vars())
        .err()
        .expect("compile should fail")
        .into_iter()
        .map(|d| d.message)
        .collect();
    assert!(
        messages
            .iter()
            .any(|m| m.contains("another struct or enum")),
        "{messages:?}"
    );
    assert!(
        messages.iter().any(|m| m.contains("no variant `Epic`")),
        "{messages:?}"
    );
}

/// A struct of one field, `value`, as its file would say it.
fn one_field(name: &str, type_name: &str, default: serde_json::Value) -> StructAsset {
    serde_json::from_value(json!({
        "schemaVersion": 1, "typeKind": "struct", "name": name, "displayName": name,
        "fields": [
            { "name": "value", "type": { "kind": "Path", "path": type_name }, "default": default },
        ],
    }))
    .expect("struct")
}

#[test]
fn a_default_must_fit_the_type_of_its_field() {
    let types = item_types();
    let fits = [
        ("bool", json!(true)),
        ("bool", json!("false")),
        ("i64", json!(" -4 ")),
        ("i64", json!("")),
        ("u8", json!(255)),
        ("f64", json!("2.5")),
        ("String", json!("abc")),
        ("Rarity", json!("Rare")),
        // A number, as a file written by hand and saved again has it.
        ("Rarity", json!("5")),
        ("Item", json!(r#"{"damage": 3, "rarity": "Rare"}"#)),
        ("Entity", json!("")),
    ];
    for (type_name, default) in fits {
        assert_eq!(
            types.check_default(type_name, &default),
            Ok(()),
            "{type_name} {default}"
        );
    }
    let does_not = [
        ("bool", json!("yes")),
        ("bool", json!(1)),
        ("i64", json!("abc")),
        ("i64", json!("1.5")),
        ("i64", json!(1.5)),
        ("i64", json!("99999999999999999999")),
        ("u8", json!("256")),
        ("u32", json!(-1)),
        ("f64", json!("abc")),
        ("f64", json!("inf")),
        ("f32", json!("1e39")),
        ("String", json!([1])),
        ("Rarity", json!("Epic")),
        ("Rarity", json!(4)),
        ("Item", json!("abc")),
        ("Item", json!("5")),
        ("Item", json!(r#"{"weight": 1}"#)),
        ("Item", json!(r#"{"damage": "abc"}"#)),
        ("Entity", json!("abc")),
        ("Gone", json!("1")),
    ];
    for (type_name, default) in does_not {
        assert!(
            types.check_default(type_name, &default).is_err(),
            "{type_name} {default} was accepted"
        );
    }
}

#[test]
fn a_file_with_a_default_that_does_not_fit_is_reported_and_not_used() {
    let structs = [
        one_field("Bad", "i64", json!("abc")),
        one_field("Good", "i64", json!("7")),
    ];
    let (types, problems) = UserTypes::new(&structs, &[]);
    assert_eq!(
        problems,
        vec!["struct `Bad`: field `value`: `abc` is not a valid i64: write a whole number"]
    );
    assert!(!types.contains("Bad"));
    assert!(types.contains("Good"));
}

#[test]
fn a_struct_of_billions_of_values_is_refused_not_built() {
    let structs: Vec<StructAsset> = (0..8)
        .map(|n| {
            let ty = match n {
                7 => json!({ "kind": "Primitive", "name": "i64" }),
                _ => json!({ "kind": "Path", "path": format!("S{}", n + 1) }),
            };
            let fields: Vec<_> = (0..20)
                .map(|slot| json!({ "name": format!("f{slot}"), "type": ty, "slot": slot }))
                .collect();
            let name = format!("S{n}");
            serde_json::from_value(json!({
                "schemaVersion": 1, "typeKind": "struct", "name": name,
                "displayName": name, "fields": fields,
            }))
            .expect("struct")
        })
        .collect();
    let (types, problems) = UserTypes::new(&structs, &[]);
    assert_eq!(problems, Vec::<String>::new());
    let why = types.script_type("S0").unwrap_err();
    assert!(why.contains("too many values"), "{why}");
    assert!(types.variable_default("S0", None).is_err());
    assert!(types.script_type("S6").is_ok(), "420 values are fine");
}

/// Each `sequence` runs the next one twice, so the paths double at every node
/// while no instruction is made.
#[test]
fn sequences_that_double_the_paths_are_refused_not_walked() {
    let mut g = Graph::default();
    g.event("bp", "begin_play");
    let pins = [P::ExecIn, P::ExecOut("Then0"), P::ExecOut("Then1")];
    for n in 0..60 {
        g.node(&format!("s{n}"), "sequence", &pins);
    }
    g.exec("bp", "Body", "s0");
    for n in 0..59 {
        let (from, to) = (format!("s{n}"), format!("s{}", n + 1));
        g.exec(&from, "Then0", &to).exec(&from, "Then1", &to);
    }
    let d = errors(&g, &[]);
    assert!(d.iter().any(|d| d.message.contains("too large")), "{d:?}");
}

#[test]
fn a_chain_of_values_of_any_length_does_not_use_up_the_stack() {
    let mut g = Graph::default();
    g.event("bp", "begin_play").set_var("set", "count", "i64");
    for n in 0..30_000 {
        g.add(&format!("n{n}"));
        g.prop(&format!("n{n}"), "b", json!(1));
        if n > 0 {
            g.data(&format!("n{}", n - 1), "result", &format!("n{n}"), "a");
        }
    }
    g.prop("n0", "a", json!(0));
    g.data("n29999", "result", "set", "value");
    g.exec("bp", "Body", "set");
    let built = g.build();
    let source = ClassSource {
        name: "Test",
        graph: &built,
        variables: &log_vars(),
        events: &[],
        known_events: &[],
        version: 0,
    };
    // What the default thread of a compile has.
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(2 << 20)
            .spawn_scoped(scope, || {
                let _ = compile(&source, &natives());
            })
            .expect("a thread")
            .join()
            .expect("no overflow");
    });
}

/// A graph of hundreds of nodes compiles and runs. Run with `--nocapture` to
/// read how long each takes.
#[test]
fn a_large_graph_compiles_and_runs() {
    use std::time::Instant;

    for steps in [100usize, 300, 1000] {
        // `count = count + 1`, `steps` times in a row: three nodes each.
        let mut g = Graph::default();
        g.event("tick", "on_tick");
        let mut last = ("tick".to_string(), "Body");
        for i in 0..steps {
            let (get, add, set) = (format!("get{i}"), format!("add{i}"), format!("set{i}"));
            g.get_var(&get, "count", "i64")
                .add(&add)
                .set_var(&set, "count", "i64");
            g.prop(&add, "b", json!(1))
                .data(&get, "value", &add, "a")
                .data(&add, "result", &set, "value");
            g.exec(&last.0, last.1, &set);
            last = (set, "exec_out");
        }

        let started = Instant::now();
        let mut run = Run::new(&g, &log_vars());
        let compiled = started.elapsed();

        let mut instance = run.program.instantiate();
        let mut ticks = Vec::new();
        for _ in 0..101 {
            let started = Instant::now();
            run.call(&mut instance, "tick", &[Value::Float(0.016)]);
            ticks.push(started.elapsed());
        }
        ticks.sort();
        assert_eq!(run.var(&instance, "count"), Value::Int(101 * steps as i64));
        println!(
            "{} nodes: compile and link {compiled:?}, tick {:?}",
            steps * 3 + 1,
            ticks[50]
        );
    }
}
