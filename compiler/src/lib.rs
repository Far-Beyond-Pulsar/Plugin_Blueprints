//! Blueprint graphs → Pulsar engine script modules.
//!
//! Input is the macro-expanded [`GraphDescription`] the editor already
//! builds for a class (see the plugin's `build_graphy_description`), plus
//! the class variables. Output is a [`pulsar_script_vm::Module`] that the
//! engine verifies, links against its native registry and runs. Everything
//! Blueprint-specific (exec pins, node kinds, pin naming) is resolved here;
//! the module knows nothing about graphs.
//!
//! ## Mapping
//!
//! - **Events** become exported functions: `begin_play`, `on_tick` →
//!   `tick(delta_time)`, `on_end_play` → `end_play`,
//!   `on_return(away_seconds)`, `main`, input events, and custom events
//!   (`on_<uid>`, parameters from their data outputs).
//!   Several nodes of one event run in turn.
//! - **Exec chains** compile to straight-line code. A chain ends where its
//!   exec wire ends, returning to the enclosing construct (a loop body
//!   returns to the loop). Where two paths reach one node, its code is
//!   emitted on each path; an exec path that revisits a node on itself is
//!   an error (use a loop node).
//! - **Flow nodes** (`branch`, switches, `for_loop`, `while_loop`,
//!   `sequence`, `gate`, `multi_gate`, `flip_flop`, `do_once`, `do_n`,
//!   `delay`, `retriggerable_delay`) are intrinsics with real jumps.
//!   Stateful ones keep their state in hidden per-instance variables, so
//!   instances never share it. Delays suspend the call (the VM's `Wait`);
//!   the script runtime resumes it after that much game time.
//! - **Other flow nodes** run their own pulsar_std body through a selector
//!   native (`std::<node>` with an `exec_outputs` attribute) that reports
//!   which exec output fired; the compiler jumps there.
//! - **Other nodes** call the native `std::<node_type>` (pulsar_std's
//!   functions). Pure nodes are evaluated where their value is used;
//!   impure nodes' outputs keep the value from their last execution.
//! - **Variables**: `get_<name>` / `set_<name>` load and store instance
//!   variables.
//! - **Structs and enums** of the project ([`user_types`]):
//!   `struct::make::<Name>` and `struct::break::<Name>` pack and unpack a
//!   struct's fields, `enum::value::<Name>::<Variant>` is a variant and
//!   `enum::switch::<Name>` runs the exec output of the variant it is given.
//! - **`native::<name>`** calls any registered native (component and
//!   value-type methods, accessors, the VM stdlib): inputs are pins named
//!   after its parameters, `inout` parameters come back out on the output
//!   pin of the same name, the return value is `result` or the pins the
//!   native's `outputs` attribute names ([`palette::return_pins`]), and an
//!   unconnected method receiver means this entity's component.
//! - **Component nodes**: `comp_get_prop::C::p`, `comp_set_prop::C::p`,
//!   `comp_call::C::m` and `get_component_ref::C[::index]` call the natives
//!   `C::get_p`, `C::set_p`, `C::m` and `C::of`. An unconnected component
//!   input means this entity's component; a `get_component_ref` whose
//!   entity input is wired takes that object's component. A
//!   `get_component_ref` with a `slot_id` property (a prefab slot UUID)
//!   reads a hidden `__slot:<uuid>` handle variable instead, which the
//!   engine fills once when the instance is bound to its placed class.
//! - **Asset calls**: `asset_call::C::m::<key>` is a call of `C::m` that a
//!   component's asset offers. It lowers like `comp_call::C::m`; the
//!   arguments the node was made with are its properties. Without an exec
//!   input it is pure and called where its value is used. Whether the asset
//!   still offers it is the host's check.
//! - **Scene lookups**: `find_object_by_stable_id`, `find_object_by_name` and
//!   `object_ref_literal` produce an entity through `world::find_by_*`.
//! - **Engine events** (#924): the class's custom events are declared as
//!   engine events named `<Class>.<Event>` ([`qualified_event_name`]), and
//!   each one's `on_<uid>` handler also subscribes to it on the object's own
//!   channel, so other objects can send it. `event::on::<Event>` nodes
//!   ("On <Event>") compile to handler functions plus a module
//!   subscription (scope from the node's `scope` property: `self`,
//!   `global` or `class`; see [`default_scope`]); their data outputs are
//!   the event's fields. `event::send::<Event>` ("Send <Event> to"),
//!   `event::broadcast::<Event>` ("Broadcast <Event>") and
//!   `event::to_class::<Event>` ("Send <Event> to Class") call the
//!   `event::send` / `event::emit` / `event::emit_to_class` natives with the
//!   event's fields. Events are looked up in [`ClassSource::events`] and
//!   [`ClassSource::known_events`]. The old placeholder nodes `emit_event`,
//!   `on_event` and `remove_event_listener` are rejected with a pointer to
//!   these.

pub mod authored;
pub mod palette;
pub mod user_types;

use std::collections::{HashMap, HashSet};

use graphy::{ConnectionType, DataType, GraphDescription, NodeInstance};
use pulsar_script_vm::{
    verify, BinOp, CollOp, Constant, DebugInfo, EventDecl, EventField, EventRef, EventSignature,
    Function, Import, Instr, Module, NativeRegistry, Param, Reg, RegisterSource, Remote,
    ReplicateTo, Replicated, RunsOn, Signature, SourceLoc, Subscription, SubscriptionScope, Type,
    TypeRegistry, UnOp, Variable, Watched, REMOTE_NATIVE,
};
use serde_json::Value as Json;
use user_types::{
    UserTypes, BREAK_PREFIX, MAKE_PREFIX, SWITCH_DEFAULT, SWITCH_PREFIX, VALUE_PREFIX,
};

/// Prefix of the hidden per-slot handle variables a module declares (one per
/// component slot its graph uses): `__slot:<slot uuid>`. The engine fills
/// them when it binds a script instance to a placed class
/// (`pulsar_class::SLOT_VARIABLE_PREFIX` is the same spelling).
pub const SLOT_VARIABLE_PREFIX: &str = "__slot:";

/// Prefix for a hidden handle to this script instance's component of a
/// given class. Unlike `__slot:` variables, these resolve directly on the
/// instance root entity and do not depend on prefab placement metadata.
pub const SELF_COMPONENT_VARIABLE_PREFIX: &str = "__component:";

/// The hidden handle variable for this instance's component of `class`.
pub fn self_component_variable_name(class: &str) -> String {
    format!("{SELF_COMPONENT_VARIABLE_PREFIX}{class}")
}

/// The hidden handle variable for component slot `slot_id`.
pub fn slot_variable_name(slot_id: &str) -> String {
    format!("{SLOT_VARIABLE_PREFIX}{slot_id}")
}

/// The component slots a compiled module refers to: `(slot id, component
/// class)` for every hidden slot variable.
pub fn module_slots(module: &Module) -> Vec<(String, String)> {
    module
        .variables
        .iter()
        .filter_map(|v| {
            let slot = v.name.strip_prefix(SLOT_VARIABLE_PREFIX)?;
            match &v.ty {
                Type::Component(class) => Some((slot.to_owned(), class.clone())),
                _ => None,
            }
        })
        .collect()
}

/// A class variable as the editor declares it.
#[derive(Clone, Debug, Default)]
pub struct VariableSource {
    /// The editor's stable id for the variable, kept across renames. State
    /// carries over a reload by it; `None` falls back to the name.
    pub id: Option<String>,
    pub name: String,
    /// Rust-style type name, e.g. `"f32"`, `"String"`, `"Health"`.
    pub type_name: String,
    pub default: Option<Json>,
    /// Which players of a multiplayer game are told its value.
    pub replicate: Option<ReplicateTo>,
    /// The custom event ([`EventSource::uid`]) that runs when it changed.
    pub on_change: Option<String>,
    /// A saved game leaves it out.
    pub dont_save: bool,
}

/// A custom event the class declares (the editor's event definitions).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EventSource {
    /// The editor's id: its handler node is `on_<uid>`.
    pub uid: String,
    /// Display name; the engine event is `<Class>.<name>`.
    pub name: String,
    /// `(field name, Blueprint type name)`.
    pub fields: Vec<(String, String)>,
    /// Where a call of it runs in a multiplayer game; `None` is where it is
    /// called.
    pub runs_on: Option<RunsOn>,
    /// A call to another machine is not sent again when it got lost.
    pub unreliable: bool,
}

/// Everything needed to compile one Blueprint class.
pub struct ClassSource<'a> {
    /// Module (class) name.
    pub name: &'a str,
    /// The class graph with macros already expanded.
    pub graph: &'a GraphDescription,
    pub variables: &'a [VariableSource],
    /// Custom events this class declares.
    pub events: &'a [EventSource],
    /// Every other engine event the graph may handle or send: the built-in
    /// events and other classes' and plugins' declared events.
    pub known_events: &'a [EventSignature],
    /// The class's schema version (see `Module::class_version`).
    pub version: u32,
}

/// The error for a family node (of family `family`) whose event `event` nothing
/// offers any more: it names what the event belonged to (`input::IA_Jump.started`
/// is `IA_Jump`), so the Problems list says which action or source is gone.
fn missing_family_event(family: &str, event: &str) -> String {
    // A palette node's type also names its choice: `input.action:<action id>`.
    let family = family.split(':').next().unwrap_or(family);
    let local = event.rsplit_once("::").map_or(event, |(_, local)| local);
    let subject = local.rsplit_once('.').map_or(local, |(subject, _)| subject);
    format!(
        "`{subject}` is gone: this `{family}` node listens to `{event}`, which nothing offers \
         now (renamed or removed); point the node at another `{family}` or restore `{subject}`"
    )
}

/// The function that handles the custom event with this uid.
fn handler_name(uid: &str) -> String {
    format!("on_{}", uid.replace('-', "_"))
}

/// The engine name of event `event` declared by class `class`.
pub fn qualified_event_name(class: &str, event: &str) -> String {
    format!("{class}.{event}")
}

/// The events a compiled module declares, as signatures (for other
/// classes' palettes and compiles).
pub fn declared_events(module: &Module) -> Vec<EventSignature> {
    module.events.iter().map(EventSignature::from).collect()
}

/// The scope an "On <Event>" node listens on when its `scope` property is
/// not set: the object's own channel for events about one object (whose
/// first field is an entity called `entity` or `target`, like `Hit` and
/// `Damage`), for `TimerFired`, and for the class's own events; the global
/// channel otherwise.
pub fn default_scope(event: &EventSignature, declared_here: bool) -> SubscriptionScope {
    let about_one_object = event
        .fields
        .first()
        .is_some_and(|f| f.ty == Type::Entity && (f.name == "entity" || f.name == "target"));
    if declared_here || about_one_object || event.name == "TimerFired" {
        SubscriptionScope::Self_
    } else {
        SubscriptionScope::Global
    }
}

/// Parse a node's `scope` property.
pub fn parse_scope(value: &str) -> Option<SubscriptionScope> {
    Some(match value.trim().to_ascii_lowercase().as_str() {
        "self" => SubscriptionScope::Self_,
        "global" => SubscriptionScope::Global,
        "class" => SubscriptionScope::Class,
        _ => return None,
    })
}

/// Nodes that are gone, with what to use instead. A saved graph still opens
/// with them, and says this when it compiles.
const RETIRED_NODES: [(&str, &str); 14] = [
    ("emit_event", RETIRED_EVENT),
    ("on_event", RETIRED_EVENT),
    ("remove_event_listener", RETIRED_EVENT),
    ("http_get", RETIRED_HTTP),
    ("http_post", RETIRED_HTTP),
    ("http_response_status", RETIRED_HTTP),
    (
        "run_command",
        "it never ran the command: use `shell_execute`",
    ),
    (
        "command_success",
        "it never ran the command: use `shell_execute`",
    ),
    (
        "bytes_to_string",
        "it always gave an empty text: use `hex_decode` for bytes written as text",
    ),
    ("benchmark_function", "it measured nothing"),
    (
        "breakpoint",
        "it stopped the whole game: set a breakpoint on a node in the editor",
    ),
    ("sleep_ms", RETIRED_WAIT),
    ("set_timeout", RETIRED_WAIT),
    ("set_interval", RETIRED_WAIT),
];
const RETIRED_EVENT: &str = "it was a placeholder: use the \"On <Event>\", \"Send <Event> to\" and \"Broadcast <Event>\" event nodes";
const RETIRED_HTTP: &str = "it never sent a request, and no node does that yet";
const RETIRED_WAIT: &str = "it stopped the whole game while it waited: use `delay`";

/// Why a node is gone and what to use instead, if it is.
fn retired(node_type: &str) -> Option<String> {
    let (name, why) = RETIRED_NODES.iter().find(|(name, _)| *name == node_type)?;
    Some(format!(
        "`{name}` is gone. {}{}",
        why[..1].to_uppercase(),
        &why[1..]
    ))
}

/// A compile error, attached to a node where there is one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    pub node: Option<String>,
    pub message: String,
}

impl std::fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.node {
            Some(node) => write!(f, "node `{node}`: {}", self.message),
            None => f.write_str(&self.message),
        }
    }
}

/// Upper bound on one function's instructions (inlined exec merges can
/// grow code; this catches pathological graphs).
const MAX_CODE: usize = 200_000;
/// The most values computed one through another.
const MAX_VALUE_CHAIN: usize = 10_000;

/// Runs one step of a walk over the graph, on a new piece of stack when little
/// is left.
fn deeper<T>(step: impl FnOnce() -> T) -> T {
    stacker::maybe_grow(256 << 10, 4 << 20, step)
}

/// Compile a class. `natives` is the registry the module will be linked
/// against: every native call is emitted with the signature found there.
pub fn compile(
    source: &ClassSource<'_>,
    natives: &NativeRegistry,
) -> Result<Module, Vec<Diagnostic>> {
    compile_with_types(source, natives, &UserTypes::default())
}

/// [`compile`] a class that may use the project's structs and enums.
pub fn compile_with_types(
    source: &ClassSource<'_>,
    natives: &NativeRegistry,
    types: &UserTypes,
) -> Result<Module, Vec<Diagnostic>> {
    let mut c = Compiler::new(source, natives, types);
    c.declare_variables();
    c.declare_engine_events();
    c.declare_events();
    c.declare_replication();
    c.compile_events();
    if !c.diagnostics.is_empty() {
        return Err(c.diagnostics);
    }
    if let Err(err) = verify(&c.module) {
        return Err(vec![Diagnostic {
            node: None,
            message: format!("internal compiler error: {err}"),
        }]);
    }
    Ok(c.module)
}

/// The script type of a custom event's field of type `type_name`, when a value
/// of it can be sent with an event: a bool, an integer, a float, a String or an
/// Entity.
pub fn event_field_type(type_name: &str) -> Option<Type> {
    script_type(type_name).filter(|t| {
        matches!(
            t,
            Type::Bool | Type::Int | Type::Float | Type::Str | Type::Entity
        )
    })
}

/// The script type for a Blueprint pin or variable type name.
pub fn script_type(type_name: &str) -> Option<Type> {
    let compact: String = type_name.chars().filter(|c| !c.is_whitespace()).collect();
    let name = compact.trim_start_matches('&');
    Some(match name {
        "()" => Type::Unit,
        "bool" => Type::Bool,
        "i8" | "i16" | "i32" | "i64" | "isize" | "u8" | "u16" | "u32" | "u64" | "usize" => {
            Type::Int
        }
        "f32" | "f64" => Type::Float,
        "String" | "str" => Type::Str,
        "Entity" | "pulsar_scenedb::Entity" => Type::Entity,
        other => {
            let types = TypeRegistry::global();
            if types.component(other).is_some() {
                Type::Component(other.to_owned())
            } else if types.is_known(&Type::Object(other.to_owned())) {
                Type::Object(other.to_owned())
            } else {
                return None;
            }
        }
    })
}

/// Node type prefix of a call a component's asset offers:
/// `asset_call::<Component>::<method>::<key>`.
pub const ASSET_CALL_PREFIX: &str = "asset_call::";

/// `(component class, method, key)` of an asset call's node type. The key is
/// the source's own and may hold `::`.
pub fn asset_call_parts(node_type: &str) -> Option<(&str, &str, &str)> {
    let mut parts = node_type.strip_prefix(ASSET_CALL_PREFIX)?.splitn(3, "::");
    Some((parts.next()?, parts.next()?, parts.next()?))
}

/// Node type prefix of a trait method call: `trait::call::<trait id>::<method>`.
pub const TRAIT_CALL_PREFIX: &str = "trait::call::";

/// Event nodes with fixed names and signatures.
fn builtin_event(node_type: &str) -> Option<(&'static str, Vec<(&'static str, Type)>)> {
    Some(match node_type {
        "on_construct" => ("construct", vec![]),
        "begin_play" => ("begin_play", vec![]),
        "on_tick" => ("tick", vec![("delta_time", Type::Float)]),
        "on_end_play" => ("end_play", vec![]),
        "on_return" => ("on_return", vec![("away_seconds", Type::Float)]),
        "main" => ("main", vec![]),
        _ => return None,
    })
}

const DELTA_TIME: &str = "__bp_delta_time";

type PinKey = (String, String);

/// The graph file debug info names (relative to the class directory).
pub const GRAPH_FILE: &str = "graph_save.json";

/// One function being compiled.
struct Func {
    registers: Vec<Type>,
    code: Vec<Instr>,
    /// pc -> graph node (Pulsar-Native#854): each instruction is recorded
    /// with the innermost node being lowered when it was emitted.
    debug: DebugInfo,
    /// Nodes being lowered, innermost last.
    lowering: Vec<String>,
    /// Registers holding node outputs that persist across the function:
    /// impure node results, event parameters, loop state.
    outputs: HashMap<PinKey, Reg>,
    /// Every data output ever lowered, including pure values that are moved
    /// into the per-node memo and later cleared.
    register_sources: HashMap<PinKey, Reg>,
    /// Pure values computed for the node currently being emitted.
    memo: HashMap<PinKey, Reg>,
    /// Exec path from the event to the node being emitted.
    path: Vec<String>,
    /// Nodes run so far. Paths can multiply without making any instruction.
    visits: usize,
    /// The values being computed, outermost first: an output (node, pin),
    /// or a node whose native is being called (node, ""). Meeting one again
    /// means data wires form a loop.
    resolving: Vec<PinKey>,
    /// A data-wire loop was reported for the node being compiled: its
    /// other values are not followed.
    cyclic: bool,
}

impl Func {
    fn new(params: &[Type]) -> Self {
        Self {
            registers: params.to_vec(),
            code: Vec::new(),
            debug: DebugInfo::default(),
            lowering: Vec::new(),
            outputs: HashMap::new(),
            register_sources: HashMap::new(),
            memo: HashMap::new(),
            path: Vec::new(),
            visits: 0,
            resolving: Vec::new(),
            cyclic: false,
        }
    }

    fn reg(&mut self, ty: Type) -> Reg {
        self.registers.push(ty);
        (self.registers.len() - 1) as Reg
    }

    /// Move the outputs of pure `node` from the function-wide map into the
    /// memo of the node being compiled: a pure node is computed again for
    /// each node that reads it.
    fn outputs_to_memo(&mut self, node: &str) {
        let pins: Vec<PinKey> = self
            .outputs
            .keys()
            .filter(|(n, _)| n == node)
            .cloned()
            .collect();
        for pin in pins {
            if let Some(reg) = self.outputs.remove(&pin) {
                self.memo.insert(pin, reg);
            }
        }
    }

    fn ty(&self, reg: Reg) -> &Type {
        &self.registers[usize::from(reg)]
    }

    fn emit(&mut self, instr: Instr) -> usize {
        if let Some(node) = self.lowering.last() {
            self.debug.record(
                self.code.len() as u32,
                &SourceLoc::node(GRAPH_FILE, node.as_str()),
            );
        }
        self.code.push(instr);
        self.code.len() - 1
    }

    fn here(&self) -> u32 {
        self.code.len() as u32
    }

    /// Point the jump or branch at `at` to `target` (`then` side for
    /// branches unless `otherwise`).
    fn patch(&mut self, at: usize, target: u32, otherwise: bool) {
        match &mut self.code[at] {
            Instr::Jump { target: t } => *t = target,
            Instr::Branch {
                then, otherwise: o, ..
            } => {
                if otherwise {
                    *o = target;
                } else {
                    *then = target;
                }
            }
            other => unreachable!("patching {other:?}"),
        }
    }
}

struct EventFn {
    name: String,
    params: Vec<Type>,
    /// Event nodes whose chains make up the body, with their parameter pins.
    nodes: Vec<String>,
    /// For each parameter: the pin ids that read it.
    param_pins: Vec<Vec<String>>,
    /// Engine event subscriptions this function handles.
    subscriptions: Vec<(String, SubscriptionScope)>,
    /// For a node with several exec outputs (`event::on_each`): the one
    /// exec pin this function runs, by node id. A node absent here runs every
    /// exec output, as an ordinary event node does.
    only_exec: HashMap<String, String>,
    /// The payload field names, in parameter order (for lowering a family's
    /// data outputs from them).
    fields: Vec<String>,
}

/// One event node's handler, as `register_handler` adds it to the
/// function of its name (or starts that function).
struct Handler {
    name: String,
    params: Vec<Type>,
    param_pins: Vec<Vec<String>>,
    /// The engine event (and scope) this node handles, if any.
    subscription: Option<(String, SubscriptionScope)>,
    /// The one exec output this node runs (a family node); `None` runs all.
    only_exec: Option<String>,
    fields: Vec<String>,
}

struct Compiler<'a> {
    source: &'a ClassSource<'a>,
    natives: &'a NativeRegistry,
    types: &'a UserTypes,
    module: Module,
    imports: HashMap<String, u32>,
    vars: HashMap<String, (u32, Type)>,
    /// Data input (node, pin) → source (node, pin).
    data_in: HashMap<PinKey, PinKey>,
    /// Exec output (node, pin) → target nodes, in connection order.
    exec_out: HashMap<PinKey, Vec<String>>,
    events: Vec<EventFn>,
    /// Engine events by name: this class's (qualified) and the known ones.
    event_sigs: HashMap<String, EventSignature>,
    /// uid → qualified name of this class's declared events.
    declared_by_uid: HashMap<String, String>,
    diagnostics: Vec<Diagnostic>,
}

impl<'a> Compiler<'a> {
    fn new(source: &'a ClassSource<'a>, natives: &'a NativeRegistry, types: &'a UserTypes) -> Self {
        let mut data_in = HashMap::new();
        let mut exec_out: HashMap<PinKey, Vec<String>> = HashMap::new();
        for c in &source.graph.connections {
            match c.connection_type {
                ConnectionType::Data => {
                    data_in.insert(
                        (c.target_node.clone(), c.target_pin.clone()),
                        (c.source_node.clone(), c.source_pin.clone()),
                    );
                }
                ConnectionType::Execution => {
                    exec_out
                        .entry((c.source_node.clone(), c.source_pin.clone()))
                        .or_default()
                        .push(c.target_node.clone());
                }
            }
        }
        Self {
            source,
            natives,
            types,
            module: {
                let mut module = Module::new(source.name);
                module.class_version = source.version;
                module
            },
            imports: HashMap::new(),
            vars: HashMap::new(),
            data_in,
            exec_out,
            events: Vec::new(),
            event_sigs: HashMap::new(),
            declared_by_uid: HashMap::new(),
            diagnostics: Vec::new(),
        }
    }

    fn error(&mut self, node: Option<&str>, message: impl Into<String>) {
        self.diagnostics.push(Diagnostic {
            node: node.map(str::to_owned),
            message: message.into(),
        });
    }

    /// No native runs this node. For one that is gone, `declare_events` has
    /// said why.
    fn no_native(&mut self, id: &str, node_type: &str) {
        if retired(node_type).is_none() {
            let message = format!("`{node_type}` is not available to scripts");
            self.error(Some(id), message);
        }
    }

    fn node(&self, id: &str) -> Option<&'a NodeInstance> {
        self.source.graph.nodes.get(id)
    }

    // ---- declarations --------------------------------------------------

    fn declare_variables(&mut self) {
        for var in self.source.variables {
            let ty = match self.types.script_type(&var.type_name) {
                Ok(ty) => ty,
                Err(why) => {
                    self.error(None, format!("variable `{}`: {why}", var.name));
                    continue;
                }
            };
            let default = if self.types.contains(&var.type_name) {
                self.types
                    .variable_default(&var.type_name, var.default.as_ref())
            } else {
                var.default
                    .as_ref()
                    .map_or(Ok(None), |json| constant(json, &ty))
            };
            let default = match default {
                Ok(c) => c,
                Err(message) => {
                    self.error(None, format!("variable `{}` default: {message}", var.name));
                    None
                }
            };
            self.add_var(&var.name, var.id.clone(), ty, default);
        }
    }

    fn add_var(
        &mut self,
        name: &str,
        id: Option<String>,
        ty: Type,
        default: Option<Constant>,
    ) -> u32 {
        if let Some((index, _)) = self.vars.get(name) {
            return *index;
        }
        let index = self.module.variables.len() as u32;
        self.module.variables.push(Variable {
            name: name.to_owned(),
            ty: ty.clone(),
            default,
            id,
        });
        self.vars.insert(name.to_owned(), (index, ty));
        index
    }

    /// Which variables a multiplayer server tells its players, and which run
    /// a custom event when they changed.
    fn declare_replication(&mut self) {
        let source = self.source;
        for var in source.variables {
            let Some((index, ty)) = self.vars.get(&var.name).cloned() else {
                continue;
            };
            if var.dont_save {
                self.module.unsaved.push(index);
            }
            if let Some(to) = var.replicate {
                if ty.can_travel() {
                    let variable = index;
                    self.module.replicated.push(Replicated { variable, to });
                } else {
                    self.error(
                        None,
                        format!(
                            "variable `{}`: a `{}` cannot be sent to players",
                            var.name, var.type_name
                        ),
                    );
                }
            }
            let Some(uid) = &var.on_change else {
                continue;
            };
            let Some(event) = source.events.iter().find(|event| event.uid == *uid) else {
                self.error(
                    None,
                    format!(
                        "variable `{}` runs an event when it changes that is gone: choose another in its details",
                        var.name
                    ),
                );
                continue;
            };
            if event.runs_on.is_some() {
                self.error(
                    None,
                    format!(
                        "variable `{}` runs `{}` when it changes: that event may not run on another machine, because everyone who is told of the change runs it",
                        var.name, event.name
                    ),
                );
                continue;
            }
            let name = handler_name(uid);
            match self.events.iter().position(|handler| handler.name == name) {
                Some(handler) if event.fields.is_empty() => self.module.watched.push(Watched {
                    variable: index,
                    handler: handler as u32,
                }),
                Some(_) => self.error(
                    None,
                    format!(
                        "variable `{}` runs `{}` when it changes: that event may not have fields",
                        var.name, event.name
                    ),
                ),
                None => self.error(
                    None,
                    format!(
                        "variable `{}` runs `{}` when it changes, which is not in the graph",
                        var.name, event.name
                    ),
                ),
            }
        }
    }

    /// Handler `index` of an event that runs on another machine begins by
    /// asking whether this call runs here ([`REMOTE_NATIVE`]).
    fn open_remote(&mut self, f: &mut Func, index: usize) {
        let handler = &self.events[index];
        let mut declared = self.source.events.iter();
        let Some(event) = declared.find(|event| handler_name(&event.uid) == handler.name) else {
            return;
        };
        let Some(runs_on) = event.runs_on else {
            return;
        };
        let remote = Remote {
            function: index as u32,
            runs_on,
            reliable: !event.unreliable,
        };
        let (name, params) = (handler.name.clone(), handler.params.clone());
        let name = self.konst(f, Constant::Str(name));
        let how = self.konst(f, Constant::Int(remote.how()));
        let args = (0..params.len()).map(|index| index as Reg);
        let args = [name, how].into_iter().chain(args).collect();
        let types = [Type::Str, Type::Int].into_iter().chain(params);
        let sig = Signature::new(types.map(Param::new), Type::Bool);
        let here = f.reg(Type::Bool);
        // One signature for each function: a tag tells them apart.
        let native = format!("{REMOTE_NATIVE}@{index}");
        self.call_with_sig(f, &native, sig, args, Some(here));
        self.module.remote.push(remote);
        self.if_else(
            f,
            here,
            |_, _| {},
            |_, f| {
                f.emit(Instr::Return { value: None });
            },
        );
    }

    /// A per-instance variable backing one node's hidden state.
    fn hidden_var(&mut self, node: &str, purpose: &str, ty: Type) -> u32 {
        // Hidden state is identified by its purpose and the node that owns it;
        // expanded macro nodes carry their expansion path in the node id, so
        // two instances of one macro never share state.
        self.add_var(
            &format!("__bp_{purpose}_{node}"),
            Some(format!("bp-state:{purpose}:{node}")),
            ty,
            None,
        )
    }

    /// The class's custom events become engine events; index every event
    /// the graph can use by name.
    fn declare_engine_events(&mut self) {
        for known in self.source.known_events {
            self.event_sigs.insert(known.name.clone(), known.clone());
        }
        for event in self.source.events {
            if event.name.trim().is_empty() {
                self.error(None, format!("custom event {} has no name", event.uid));
                continue;
            }
            let name = qualified_event_name(self.source.name, &event.name);
            let mut fields = Vec::new();
            for (field, type_name) in &event.fields {
                match event_field_type(type_name) {
                    Some(ty) => fields.push(EventField::new(field.clone(), ty)),
                    None => self.error(None, format!("event `{name}` field `{field}`: type `{type_name}` cannot be an event field (bool, integers, floats, String, Entity)")),
                }
            }
            if self.module.events.iter().any(|e| e.name == name) {
                self.error(None, format!("event `{name}` declared twice"));
                continue;
            }
            let decl = EventDecl {
                name: name.clone(),
                fields,
            };
            self.event_sigs
                .insert(name.clone(), EventSignature::from(&decl));
            self.declared_by_uid
                .insert(event.uid.replace('-', "_"), name);
            self.module.events.push(decl);
        }
    }

    fn event_sig(&mut self, node: &str, name: &str) -> Option<EventSignature> {
        match self.event_sigs.get(name) {
            Some(sig) => Some(sig.clone()),
            None => {
                // The host leaves the contact events out when nothing raises them.
                let message = if matches!(name, "Hit" | "BeginOverlap" | "EndOverlap") {
                    format!("the event `{name}` is raised by a physics plugin, and none is installed and enabled in this project (enable Physics or Physics 2D under Plugins)")
                } else {
                    format!("no event `{name}` is declared in this project or by the engine")
                };
                self.error(Some(node), message);
                None
            }
        }
    }

    fn declare_events(&mut self) {
        let mut nodes: Vec<&NodeInstance> = self.source.graph.nodes.values().collect();
        nodes.sort_by(|a, b| a.id.cmp(&b.id));
        let mut by_name: HashMap<String, usize> = HashMap::new();
        for node in nodes {
            if let Some(why) = retired(&node.node_type) {
                self.error(Some(&node.id), why);
                continue;
            }
            if node.node_type == "event::on_each" || node.node_type.starts_with("event::family::") {
                self.declare_each_event(node, &mut by_name);
                continue;
            }
            let mut subscription = None;
            let (name, params, param_pins) = if let Some(event) =
                component_event_name(&node.node_type)
            {
                let Some(sig) = self.event_sig(&node.id, &event) else {
                    continue;
                };
                let component_type = match node.properties.get("component_type") {
                    Some(Json::String(name)) if !name.trim().is_empty() => name.as_str(),
                    _ => {
                        self.error(Some(&node.id), "component event node has no component_type");
                        continue;
                    }
                };
                let Some(variable) = self.component_subscription_variable(node, component_type)
                else {
                    continue;
                };
                subscription = Some((event.to_owned(), SubscriptionScope::Component(variable)));
                let fn_name = format!("on_component_event__{}", sanitize(&event));
                // The canonical port id is the event field name. Saved nodes
                // can retain pin ids from an older palette definition (and
                // some versions serialized extra non-payload outputs), so
                // bind legacy ids by their declared pin name first, then by
                // position. A single-field event can safely alias every data
                // output: it has only one payload register to expose.
                let old_output_pins: Vec<_> = node
                    .outputs
                    .iter()
                    .filter(|pin| !matches!(pin.pin.data_type, DataType::Exec))
                    .collect();
                let mut old_output_ids: Vec<String> =
                    old_output_pins.iter().map(|pin| pin.id.clone()).collect();
                // Legacy graph files can keep a data connection after the
                // node's serialized output-pin list has gone stale or empty.
                // The source pin on that connection is still the stable id
                // the compiler will later be asked to resolve.
                for connection in self.source.graph.connections.iter().filter(|connection| {
                    connection.source_node == node.id
                        && connection.connection_type == ConnectionType::Data
                }) {
                    if !old_output_ids.contains(&connection.source_pin) {
                        old_output_ids.push(connection.source_pin.clone());
                    }
                }
                let pins = sig
                    .fields
                    .iter()
                    .enumerate()
                    .map(|(index, field)| {
                        let mut ids = vec![field.name.clone()];
                        for (old_index, old_id) in old_output_ids.iter().enumerate() {
                            let is_named_match = old_id == &field.name
                                || old_output_pins
                                    .iter()
                                    .find(|pin| pin.id == *old_id)
                                    .is_some_and(|pin| pin.pin.name == field.name);
                            let is_positional_match = old_index == index;
                            let is_single_payload_alias = sig.fields.len() == 1;
                            if (is_named_match || is_positional_match || is_single_payload_alias)
                                && !ids.contains(old_id)
                            {
                                ids.push(old_id.clone());
                            }
                        }
                        ids
                    })
                    .collect();
                (fn_name, sig.field_types(), pins)
            } else if let Some(event) = node.node_type.strip_prefix("event::on::") {
                let Some(sig) = self.event_sig(&node.id, event) else {
                    continue;
                };
                let declared_here = self.module.events.iter().any(|e| e.name == event);
                let scope = match node.properties.get("scope") {
                    Some(Json::String(s)) if !s.trim().is_empty() => match parse_scope(s) {
                        Some(scope) => scope,
                        None => {
                            self.error(
                                Some(&node.id),
                                format!("scope `{s}` is not self, global or class"),
                            );
                            continue;
                        }
                    },
                    _ => default_scope(&sig, declared_here),
                };
                subscription = Some((event.to_owned(), scope));
                let scope_tag = match scope {
                    SubscriptionScope::Self_ => "self",
                    SubscriptionScope::Global => "global",
                    SubscriptionScope::Class => "class",
                    SubscriptionScope::Component(_) => "component",
                };
                let fn_name = format!("on_event__{}__{scope_tag}", sanitize(event));
                let pins = sig.fields.iter().map(|f| vec![f.name.clone()]).collect();
                (fn_name, sig.field_types(), pins)
            } else if let Some((name, params)) = builtin_event(&node.node_type) {
                // Parameter pins: the declared name, with or without a
                // leading underscore (pulsar_std spells them `_delta_time`).
                let pins = params
                    .iter()
                    .map(|(p, _)| vec![(*p).to_owned(), format!("_{p}")])
                    .collect();
                (
                    name.to_owned(),
                    params.into_iter().map(|(_, t)| t).collect::<Vec<_>>(),
                    pins,
                )
            } else if self.is_custom_event(node) {
                let mut params = Vec::new();
                let mut pins = Vec::new();
                for pin in &node.outputs {
                    if let DataType::Data(info) = &pin.pin.data_type {
                        match script_type(&info.type_string) {
                            Some(ty) => {
                                params.push(ty);
                                pins.push(vec![pin.id.clone()]);
                            }
                            None => self.error(
                                Some(&node.id),
                                format!(
                                    "event parameter type `{}` is not available to scripts",
                                    info.type_string
                                ),
                            ),
                        }
                    }
                }
                (node.node_type.clone(), params, pins)
            } else {
                continue;
            };
            // A custom event's handler also handles the engine event the
            // class declares for it, sent to this object.
            if subscription.is_none() {
                if let Some(qualified) = node
                    .node_type
                    .strip_prefix("on_")
                    .and_then(|uid| self.declared_by_uid.get(uid))
                {
                    let declared = self.event_sigs[qualified].field_types();
                    if declared == params {
                        subscription = Some((qualified.clone(), SubscriptionScope::Self_));
                    }
                }
            }
            self.register_handler(
                &mut by_name,
                &node.id,
                Handler {
                    name,
                    params,
                    param_pins,
                    subscription,
                    only_exec: None,
                    fields: Vec::new(),
                },
            );
        }
        // Function indices follow `events` order.
        for (index, event) in self.events.iter().enumerate() {
            for (name, scope) in &event.subscriptions {
                self.module.subscriptions.push(Subscription {
                    event: EventRef::Name(name.clone()),
                    handler: index as u32,
                    scope: *scope,
                });
            }
            self.module.functions.push(Function {
                name: event.name.clone(),
                exported: true,
                params: event.params.clone(),
                ret: Type::Unit,
                registers: event.params.clone(),
                code: Vec::new(),
                debug: None,
            });
        }
        if self.events.iter().any(|e| e.name == "tick")
            || self
                .source
                .graph
                .nodes
                .values()
                .any(|n| n.node_type == "get_delta_time")
        {
            self.add_var(
                DELTA_TIME,
                Some("bp-state:delta_time".into()),
                Type::Float,
                None,
            );
        }
    }

    /// An `event::on_each` node: one node, several exec outputs, each its own
    /// engine event. Its `events` property maps `pin=event` pairs, comma
    /// separated (`Started=input::Move.started,Triggered=input::Move.triggered`).
    /// Every event must carry the same payload; the data pins are shared, and
    /// each exec output compiles to its own handler with its own subscription.
    /// Add `node` to the handler function named `handler.name`, or start it.
    /// Two nodes of one name must agree on the parameters.
    fn register_handler(
        &mut self,
        by_name: &mut HashMap<String, usize>,
        node: &str,
        handler: Handler,
    ) {
        let Handler {
            name,
            params,
            param_pins,
            subscription,
            only_exec,
            fields,
        } = handler;
        match by_name.get(&name) {
            Some(&index) => {
                if self.events[index].params != params {
                    self.error(
                        Some(node),
                        format!("event `{name}` declared twice with different parameters"),
                    );
                    return;
                }
                let function = &mut self.events[index];
                function.nodes.push(node.to_owned());
                if let Some(pin) = only_exec {
                    function.only_exec.insert(node.to_owned(), pin);
                }
                function.subscriptions.extend(subscription);
            }
            None => {
                by_name.insert(name.clone(), self.events.len());
                self.events.push(EventFn {
                    name,
                    params,
                    nodes: vec![node.to_owned()],
                    param_pins,
                    subscriptions: subscription.into_iter().collect(),
                    only_exec: only_exec
                        .map(|pin| HashMap::from([(node.to_owned(), pin)]))
                        .unwrap_or_default(),
                    fields,
                });
            }
        }
    }

    fn declare_each_event(&mut self, node: &NodeInstance, by_name: &mut HashMap<String, usize>) {
        let Some(Json::String(spec)) = node.properties.get("events") else {
            self.error(Some(&node.id), "event node has no `events` property");
            return;
        };
        let scope = match node.properties.get("scope") {
            Some(Json::String(s)) if !s.trim().is_empty() => match parse_scope(s) {
                Some(scope) => Some(scope),
                None => {
                    self.error(
                        Some(&node.id),
                        format!("scope `{s}` is not self, global or class"),
                    );
                    return;
                }
            },
            _ => None,
        };
        // A wired `component_ref` names the component whose owner is listened
        // to (dragged off a component, as an asset-owned event is): that
        // overrides the `scope` property.
        let wired = self
            .data_in
            .contains_key(&(node.id.clone(), "component_ref".to_owned()));
        let scope = if wired {
            let component_type = match node.properties.get("component_type") {
                Some(Json::String(name)) if !name.trim().is_empty() => name.clone(),
                _ => {
                    self.error(Some(&node.id), "event node has no component_type");
                    return;
                }
            };
            let Some(variable) = self.component_subscription_variable(node, &component_type) else {
                return;
            };
            Some(SubscriptionScope::Component(variable))
        } else {
            scope
        };
        let mut shared: Option<Vec<Type>> = None;
        for pair in spec.split(',').map(str::trim).filter(|p| !p.is_empty()) {
            let Some((pin, event)) = pair.split_once('=') else {
                self.error(Some(&node.id), format!("`{pair}` is not `pin=event`"));
                continue;
            };
            let (pin, event) = (pin.trim(), event.trim());
            let sig = match self.event_sigs.get(event) {
                Some(sig) => Some(sig.clone()),
                // A family node outlives what it listened to (an action renamed or
                // removed): say which, not only that the event is unknown (#2016).
                None => match node.node_type.strip_prefix("event::family::") {
                    Some(family) => {
                        self.error(Some(&node.id), missing_family_event(family, event));
                        None
                    }
                    None => self.event_sig(&node.id, event),
                },
            };
            let Some(sig) = sig else {
                continue;
            };
            let types = sig.field_types();
            match &shared {
                Some(first) if *first != types => {
                    self.error(
                        Some(&node.id),
                        format!(
                            "`{event}` carries a different payload from the node's other events"
                        ),
                    );
                    continue;
                }
                None => shared = Some(types.clone()),
                _ => {}
            }
            // An exec output nothing is wired to listens to nothing: a node may offer
            // every phase of an action, and only the ones used are subscribed (an
            // unheard event costs the runtime nothing).
            if self
                .exec_out
                .get(&(node.id.clone(), pin.to_owned()))
                .is_none_or(|targets| targets.is_empty())
            {
                continue;
            }
            let declared_here = self.module.events.iter().any(|e| e.name == event);
            let scope = scope.unwrap_or_else(|| default_scope(&sig, declared_here));
            let scope_tag = match scope {
                SubscriptionScope::Self_ => "self",
                SubscriptionScope::Global => "global",
                SubscriptionScope::Class => "class",
                SubscriptionScope::Component(_) => "component",
            };
            let name = format!("on_event__{}__{scope_tag}", sanitize(event));
            let param_pins: Vec<Vec<String>> =
                sig.fields.iter().map(|f| vec![f.name.clone()]).collect();
            self.register_handler(
                by_name,
                &node.id,
                Handler {
                    name,
                    params: types,
                    param_pins,
                    subscription: Some((event.to_owned(), scope)),
                    only_exec: Some(pin.to_owned()),
                    fields: sig.fields.iter().map(|f| f.name.clone()).collect(),
                },
            );
        }
    }

    /// Build the typed data outputs of a family node from its `lowering`
    /// property: `pin=kind:field[,field]` entries separated by `;`, where kind
    /// is `f64` or `entity` (the field as it is), `bool` (the field is above
    /// one half) or `vec2` / `vec3` (a value of that type from its fields).
    /// `f` already holds the event's fields as its first registers.
    fn lower_family_outputs(&mut self, f: &mut Func, node_id: &str, fields: &[String]) {
        let Some(node) = self.node(node_id) else {
            return;
        };
        let Some(Json::String(spec)) = node.properties.get("lowering") else {
            return;
        };
        for entry in spec.split(';').map(str::trim).filter(|e| !e.is_empty()) {
            let parsed = entry
                .split_once('=')
                .and_then(|(pin, rest)| Some((pin.trim(), rest.split_once(':')?)));
            let Some((pin, (kind, used))) = parsed else {
                self.error(Some(node_id), format!("`{entry}` is not `pin=kind:fields`"));
                continue;
            };
            let mut regs = Vec::new();
            for name in used.split(',').map(str::trim) {
                match fields.iter().position(|field| field == name) {
                    Some(index) => regs.push(index as Reg),
                    None => {
                        self.error(
                            Some(node_id),
                            format!("the event has no field `{name}` for `{pin}`"),
                        );
                        regs.clear();
                        break;
                    }
                }
            }
            let expected = match kind.trim() {
                "f64" | "entity" | "bool" => 1,
                "vec2" => 2,
                "vec3" => 3,
                other => {
                    self.error(
                        Some(node_id),
                        format!("unknown lowering `{other}` for `{pin}`"),
                    );
                    continue;
                }
            };
            if regs.len() != expected {
                if !regs.is_empty() {
                    self.error(
                        Some(node_id),
                        format!("`{pin}` needs {expected} field(s), found {}", regs.len()),
                    );
                }
                continue;
            }
            let reg = match kind.trim() {
                "bool" => {
                    let half = self.konst(f, Constant::Float(0.5));
                    let cond = f.reg(Type::Bool);
                    f.emit(Instr::Binary {
                        op: BinOp::Lt,
                        dst: cond,
                        a: half,
                        b: regs[0],
                    });
                    cond
                }
                "vec2" | "vec3" => {
                    let (native, ty) = if kind.trim() == "vec2" {
                        ("Vec2::new", "Vec2")
                    } else {
                        ("Vec3::new", "Vec3")
                    };
                    if self.natives.get(native).is_none() {
                        self.error(
                            Some(node_id),
                            format!("`{native}` is not available to scripts"),
                        );
                        continue;
                    }
                    let dst = f.reg(Type::object(ty));
                    self.call(f, native, regs, Some(dst));
                    dst
                }
                _ => regs[0],
            };
            f.outputs.insert((node_id.to_owned(), pin.to_owned()), reg);
        }
    }

    fn is_custom_event(&self, node: &NodeInstance) -> bool {
        node.node_type.starts_with("on_")
            && builtin_event(&node.node_type).is_none()
            && self
                .natives
                .get(&format!("std::{}", node.node_type))
                .is_none()
    }

    // ---- bodies --------------------------------------------------------

    fn compile_events(&mut self) {
        for index in 0..self.events.len() {
            let event = &self.events[index];
            let (nodes, params, param_pins, name, only_exec, fields) = (
                event.nodes.clone(),
                event.params.clone(),
                event.param_pins.clone(),
                event.name.clone(),
                event.only_exec.clone(),
                event.fields.clone(),
            );
            let mut f = Func::new(&params);
            for (param, pins) in param_pins.iter().enumerate() {
                for node in &nodes {
                    for pin in pins {
                        f.outputs.insert((node.clone(), pin.clone()), param as Reg);
                        f.register_sources
                            .insert((node.clone(), pin.clone()), param as Reg);
                    }
                }
            }
            self.open_remote(&mut f, index);
            // A family node's data outputs are typed values built from the raw
            // event's fields (a `Vec2` from `x`, `y`), once, before its chain.
            for node in &nodes {
                self.lower_family_outputs(&mut f, node, &fields);
            }
            // The prologue and the final return belong to the event node.
            f.lowering.push(nodes.first().cloned().unwrap_or_default());
            if name == "tick" {
                let (var, _) = self.vars[DELTA_TIME].clone();
                f.emit(Instr::StoreVar { var, src: 0 });
            }
            for node in &nodes {
                f.lowering.push(node.clone());
                match only_exec.get(node) {
                    Some(pin) => self.follow(&mut f, node, pin),
                    None => self.follow_all_exec(&mut f, node),
                }
                f.lowering.pop();
            }
            f.emit(Instr::Return { value: None });
            let function = &mut self.module.functions[index];
            let mut register_sources: Vec<_> = f
                .register_sources
                .iter()
                .map(|((node, pin), register)| RegisterSource {
                    register: *register,
                    node: node.clone(),
                    pin: pin.clone(),
                })
                .collect();
            register_sources
                .sort_by(|a, b| (a.register, &a.node, &a.pin).cmp(&(b.register, &b.node, &b.pin)));
            let mut debug = f.debug;
            debug.register_sources = register_sources;
            function.registers = f.registers;
            function.code = f.code;
            function.debug =
                (!debug.ranges.is_empty() || !debug.register_sources.is_empty()).then_some(debug);
        }
    }

    /// Run every exec output of `node`, in pin order.
    fn follow_all_exec(&mut self, f: &mut Func, node: &str) {
        let Some(n) = self.node(node) else { return };
        let pins: Vec<String> = n
            .outputs
            .iter()
            .filter(|p| matches!(p.pin.data_type, DataType::Exec))
            .map(|p| p.id.clone())
            .collect();
        for pin in pins {
            self.follow(f, node, &pin);
        }
    }

    /// Run the chain wired to exec output `pin` of `node`. Pure values
    /// computed inside the chain only exist on its path, so the caller's
    /// memo is restored afterwards.
    fn follow(&mut self, f: &mut Func, node: &str, pin: &str) {
        let targets = self
            .exec_out
            .get(&(node.to_owned(), pin.to_owned()))
            .cloned()
            .unwrap_or_default();
        let saved = std::mem::take(&mut f.memo);
        for target in targets {
            self.exec(f, &target);
        }
        f.memo = saved;
    }

    fn exec(&mut self, f: &mut Func, id: &str) {
        if f.path.iter().any(|n| n == id) {
            self.error(
                Some(id),
                "execution loops back to this node; use a loop node instead",
            );
            return;
        }
        if f.visits == usize::MAX {
            return;
        }
        f.visits += 1;
        if f.code.len() > MAX_CODE || f.visits > MAX_CODE {
            // Said once: every path left would say it again.
            self.error(Some(id), "graph too large (exec paths merge too often)");
            f.visits = usize::MAX;
            return;
        }
        let Some(node) = self.node(id) else {
            self.error(Some(id), "exec wire to a missing node");
            return;
        };
        f.path.push(id.to_owned());
        f.memo.clear();
        f.cyclic = false;
        f.lowering.push(id.to_owned());
        deeper(|| self.exec_node(f, node));
        f.lowering.pop();
        f.path.pop();
    }

    fn exec_node(&mut self, f: &mut Func, node: &'a NodeInstance) {
        let id = node.id.as_str();
        let ty = node.node_type.as_str();

        if ty == "reroute" {
            return self.follow_all_exec(f, id);
        }
        if let Some(var) = ty
            .strip_prefix("set_")
            .filter(|v| self.vars.contains_key(*v))
        {
            let (index, var_ty) = self.vars[var].clone();
            if let Some(value) = self.input(f, node, "value", &var_ty) {
                f.emit(Instr::StoreVar {
                    var: index,
                    src: value,
                });
                for pin in data_outputs(node) {
                    f.outputs.insert((id.to_owned(), pin), value);
                }
            }
            return self.follow_all_exec(f, id);
        }
        if self.flow(f, node) {
            return;
        }
        if self.selector(f, node) {
            return;
        }
        if ty == "emit_custom_event" {
            self.emit_custom_event(f, node);
            return self.follow_all_exec(f, id);
        }
        if let Some((kind, event)) = ty
            .strip_prefix("event::")
            .and_then(|rest| rest.split_once("::"))
        {
            if kind != "on" {
                self.send_event(f, node, kind, event);
                return self.follow_all_exec(f, id);
            }
        }
        if let Some(name) = ty.strip_prefix("native::") {
            self.native_call(f, node, name);
            return self.follow_all_exec(f, id);
        }
        if let Some(method) = ty.strip_prefix(TRAIT_CALL_PREFIX) {
            self.trait_call(f, node, method);
            return self.follow_all_exec(f, id);
        }
        if let Some(rest) = ty.strip_prefix("comp_set_prop::") {
            if rest.split_once("::").is_none() {
                self.error(Some(id), "malformed property node");
            }
            if let Some((class, prop)) = rest.split_once("::") {
                let component = self.component_input(f, node, class);
                let native = format!("{class}::set_{prop}");
                if let (Some(component), Some(sig)) = (component, self.native_sig(id, &native)) {
                    let value_ty = sig.params[1].ty.clone();
                    if let Some(value) = self.input(f, node, "value", &value_ty) {
                        self.call(f, &native, vec![component, value], None);
                    }
                }
            }
            return self.follow_all_exec(f, id);
        }
        if let Some(rest) = ty.strip_prefix("comp_call::") {
            match rest.split_once("::") {
                Some((class, method)) => {
                    self.component_call(f, node, class, method);
                }
                None => self.error(Some(id), "malformed method node"),
            }
            return self.follow_all_exec(f, id);
        }
        if let Some((class, method, _)) = asset_call_parts(ty) {
            self.component_call(f, node, class, method);
            return self.follow_all_exec(f, id);
        }
        let is_value_node = ty.starts_with("comp_get_prop::")
            || ty.starts_with("get_component_ref::")
            || matches!(
                ty,
                "find_object_by_stable_id" | "find_object_by_name" | "object_ref_literal"
            )
            || ty == "get_delta_time"
            || ty
                .strip_prefix("get_")
                .is_some_and(|v| self.vars.contains_key(v));
        if is_value_node {
            // Value nodes placed on an exec wire: evaluate for their
            // outputs, then continue.
            for pin in data_outputs(node) {
                self.value(f, id, &pin);
            }
            return self.follow_all_exec(f, id);
        }
        self.std_call(f, node);
        self.follow_all_exec(f, id);
    }

    /// A `std::<node_type>` call: arguments from the pins named after the
    /// native's parameters, the result into the node's `result` pin.
    fn std_call(&mut self, f: &mut Func, node: &'a NodeInstance) -> Option<Reg> {
        self.std_call_expected(f, node, None, None)
    }

    /// Resolve the typed component-ref pin on an `event::on_component` node
    /// to the per-instance module variable that already stores that live
    /// reference. Prefab slot references use the same hidden `__slot:<uuid>`
    /// variables populated by the class binder; component-typed Blueprint
    /// variables can also be used directly.
    fn component_subscription_variable(
        &mut self,
        node: &NodeInstance,
        expected: &str,
    ) -> Option<u32> {
        let node_id = node.id.as_str();
        let key = (node.id.clone(), "component_ref".to_owned());
        let Some((mut source_id, mut source_pin)) = self.data_in.get(&key).cloned() else {
            return Some(self.add_var(
                &self_component_variable_name(expected),
                Some(format!("bp-component:{expected}")),
                Type::Component(expected.to_owned()),
                None,
            ));
        };
        let mut visited = HashSet::new();
        loop {
            if !visited.insert((source_id.clone(), source_pin.clone())) {
                self.error(
                    Some(node_id),
                    "component_ref input contains a data-wire cycle",
                );
                return None;
            }
            let Some(source) = self.node(&source_id) else {
                self.error(
                    Some(node_id),
                    "component_ref input comes from a missing node",
                );
                return None;
            };
            if source.node_type == "reroute" {
                let upstream = data_inputs(source)
                    .into_iter()
                    .find_map(|pin| self.data_in.get(&(source_id.clone(), pin)).cloned());
                let Some((next_id, next_pin)) = upstream else {
                    self.error(Some(node_id), "component_ref reroute has no input");
                    return None;
                };
                source_id = next_id;
                source_pin = next_pin;
                continue;
            }
            if let Some(rest) = source.node_type.strip_prefix("get_component_ref::") {
                let source_type = rest.split("::").next().unwrap_or(rest);
                if source_type != expected {
                    self.error(
                        Some(node_id),
                        format!("component_ref is `{source_type}`, expected `{expected}`"),
                    );
                    return None;
                }
                let slot = source
                    .properties
                    .get("slot_id")
                    .and_then(Json::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let has_entity_input = data_inputs(source)
                    .into_iter()
                    .any(|pin| self.data_in.contains_key(&(source_id.clone(), pin)));
                if slot.is_none() && has_entity_input {
                    self.error(Some(node_id), "component event subscription cannot use a component reference resolved from a runtime entity input; use a root component or a prefab slot");
                    return None;
                }
                if slot.is_none() {
                    return Some(self.add_var(
                        &self_component_variable_name(expected),
                        Some(format!("bp-component:{expected}")),
                        Type::Component(expected.to_owned()),
                        None,
                    ));
                }
                let slot = slot.unwrap_or_default();
                let ty = Type::Component(expected.to_owned());
                let variable = self.add_var(
                    &slot_variable_name(slot),
                    Some(format!("bp-slot:{slot}")),
                    ty,
                    None,
                );
                return Some(variable);
            }
            if let Some(name) = source.node_type.strip_prefix("get_") {
                if let Some((variable, Type::Component(source_type))) = self.vars.get(name).cloned()
                {
                    if source_type == expected {
                        return Some(variable);
                    }
                    self.error(
                        Some(node_id),
                        format!("component_ref is `{source_type}`, expected `{expected}`"),
                    );
                    return None;
                }
            }
            self.error(
                Some(node_id),
                "component_ref must come from a component reference or component variable",
            );
            return None;
        }
    }

    fn std_call_expected(
        &mut self,
        f: &mut Func,
        node: &'a NodeInstance,
        expected_output: Option<&Type>,
        requested_pin: Option<&str>,
    ) -> Option<Reg> {
        self.resolve(f, (node.id.clone(), String::new()), |c, f| {
            c.std_call_unchecked(f, node, expected_output, requested_pin)
        })
    }

    /// Run `compute` for `key`, reporting data wires that lead back to it
    /// instead of following them forever.
    fn resolve(
        &mut self,
        f: &mut Func,
        key: PinKey,
        compute: impl FnOnce(&mut Self, &mut Func) -> Option<Reg>,
    ) -> Option<Reg> {
        if f.cyclic {
            return None;
        }
        if f.resolving.contains(&key) {
            self.error(
                Some(&key.0),
                "data wires loop back to this node, so its value depends on itself; \
                 keep the previous value in a variable",
            );
            f.cyclic = true;
            return None;
        }
        if f.resolving.len() >= MAX_VALUE_CHAIN {
            self.error(
                Some(&key.0),
                "this value is computed through too many nodes; keep parts of it in variables",
            );
            f.cyclic = true;
            return None;
        }
        f.resolving.push(key);
        let reg = deeper(|| compute(self, f));
        f.resolving.pop();
        reg
    }

    fn std_call_unchecked(
        &mut self,
        f: &mut Func,
        node: &'a NodeInstance,
        expected_output: Option<&Type>,
        requested_pin: Option<&str>,
    ) -> Option<Reg> {
        let id = node.id.as_str();
        let native_name = format!("std::{}", node.node_type);
        let native = self.natives.get(&native_name).cloned().or_else(|| {
            let generic = self.natives.generic(&native_name)?.clone();
            // A generic node's connected input values are concrete script
            // types. Try those types (and their nested list/map/tuple types)
            // against the template; the VM linker will independently check
            // the resulting import signature.
            let mut candidates = Vec::new();
            if let Some(expected) = expected_output {
                collect_script_types(expected, &mut candidates);
            }
            for pin in data_inputs(node) {
                let Some((source_node, source_pin)) =
                    self.data_in.get(&(id.to_owned(), pin.clone())).cloned()
                else {
                    continue;
                };
                let Some(reg) = self.value(f, &source_node, &source_pin) else {
                    continue;
                };
                collect_script_types(f.ty(reg), &mut candidates);
            }
            candidates.sort_by_key(ToString::to_string);
            candidates.dedup();
            candidates.into_iter().find_map(|element| {
                let sig = generic.signature(&element);
                if expected_output.is_some_and(|expected| expected != &sig.ret) {
                    return None;
                }
                let matches = generic
                    .param_names
                    .iter()
                    .zip(&sig.params)
                    .all(|(name, param)| {
                        let pin = node
                            .inputs
                            .iter()
                            .find(|p| p.id == *name || p.id.trim_start_matches('_') == name);
                        let source = pin.and_then(|pin| {
                            self.data_in.get(&(id.to_owned(), pin.id.clone())).cloned()
                        });
                        match source {
                            Some((source_node, source_pin)) => {
                                let upstream_generic =
                                    self.node(&source_node).is_some_and(|source| {
                                        self.natives
                                            .generic(&format!("std::{}", source.node_type))
                                            .is_some()
                                    });
                                upstream_generic
                                    || self
                                        .value(f, &source_node, &source_pin)
                                        .is_some_and(|reg| f.ty(reg) == &param.ty)
                            }
                            None => true,
                        }
                    });
                if !matches {
                    return None;
                }
                generic.instantiate(&sig).ok().map(|mut native| {
                    // Imports are keyed by name in a Module, so distinguish
                    // concrete instantiations even when one graph uses more
                    // than one element type for this node.
                    native.name = format!("{native_name}@{element}");
                    std::sync::Arc::new(native)
                })
            })
        });
        let Some(native) = native else {
            // The inputs that would name the type are the loop just reported.
            if f.cyclic {
                return None;
            }
            if self.natives.generic(&native_name).is_some() {
                self.error(
                    Some(id),
                    format!("cannot infer the type parameter for generic node `{}` from its connected inputs", node.node_type),
                );
            } else {
                self.no_native(id, &node.node_type);
            }
            return None;
        };
        let mut args = Vec::with_capacity(native.sig.params.len());
        for (name, param) in native.param_names.iter().zip(&native.sig.params) {
            let pin = node
                .inputs
                .iter()
                .find(|p| p.id == *name || p.id.trim_start_matches('_') == name)
                .map(|p| p.id.clone())
                .unwrap_or_else(|| name.clone());
            args.push(self.input(f, node, &pin, &param.ty)?);
        }
        if let Some(pins) = palette::split_outputs(&native) {
            let tuple = f.reg(native.sig.ret.clone());
            self.call_with_signature(f, &native.name, args, Some(tuple), native.sig.clone());
            self.split_tuple(f, id, tuple, &pins);
            let pin = requested_pin.or(pins.first().map(|(label, _)| *label))?;
            f.outputs.get(&(id.to_owned(), pin.to_owned())).copied()
        } else {
            let dst = (native.sig.ret != Type::Unit)
                .then(|| self.output_reg(f, id, "result", native.sig.ret.clone()));
            self.call_with_signature(f, &native.name, args, dst, native.sig.clone());
            dst
        }
    }

    /// Copy each element of `tuple` to the output pin `pins` names for it.
    fn split_tuple(&mut self, f: &mut Func, node: &str, tuple: Reg, pins: &[(&str, &Type)]) {
        for (index, (label, ty)) in pins.iter().enumerate() {
            let output = self.output_reg(f, node, label, (*ty).clone());
            f.emit(Instr::Collection {
                op: CollOp::TupleGet(index as u32),
                dst: output,
                args: vec![tuple],
            });
        }
    }

    fn component_call(
        &mut self,
        f: &mut Func,
        node: &'a NodeInstance,
        class: &str,
        method: &str,
    ) -> Option<Reg> {
        let id = node.id.as_str();
        let native_name = format!("{class}::{method}");
        let native = self.natives.get(&native_name).cloned();
        let Some(native) = native else {
            self.error(
                Some(id),
                format!("`{native_name}` is not available to scripts"),
            );
            return None;
        };
        let component = self.component_input(f, node, class)?;
        let mut args = vec![component];
        for (name, param) in native.param_names.iter().zip(&native.sig.params).skip(1) {
            args.push(self.input(f, node, name, &param.ty)?);
        }
        let dst = (native.sig.ret != Type::Unit)
            .then(|| self.output_reg(f, id, "return_value", native.sig.ret.clone()));
        self.call(f, &native_name, args, dst);
        dst
    }

    /// A `native::<name>` node: any registered native, pins named after its
    /// parameters. A method's unconnected receiver (`self`) is this entity's
    /// component, or the type's default value. `inout` parameters are
    /// passed as copies and come back out on the output pin of the same
    /// name; the return value is `result`, and a tuple with named elements
    /// is also on a pin for each.
    fn native_call(&mut self, f: &mut Func, node: &'a NodeInstance, name: &str) -> Option<()> {
        let id = node.id.as_str();
        let Some(native) = self.natives.get(name).cloned() else {
            self.error(Some(id), format!("`{name}` is not available to scripts"));
            return None;
        };
        let mut args = Vec::with_capacity(native.sig.params.len());
        for (index, (pin, param)) in native
            .param_names
            .iter()
            .zip(&native.sig.params)
            .enumerate()
        {
            let wired = self.data_in.contains_key(&(id.to_owned(), pin.clone()));
            let reg = match (&param.ty, index == 0 && native.receiver.is_some() && !wired) {
                (Type::Component(class), true) => self.self_component(f, id, class)?,
                _ => self.input(f, node, pin, &param.ty)?,
            };
            let reg = if param.inout {
                // The callee writes the argument back: never into the
                // register some other node produced.
                let copy = f.reg(param.ty.clone());
                f.emit(Instr::Move {
                    dst: copy,
                    src: reg,
                });
                f.outputs.insert((id.to_owned(), pin.clone()), copy);
                copy
            } else {
                reg
            };
            args.push(reg);
        }
        let dst = (native.sig.ret != Type::Unit)
            .then(|| self.output_reg(f, id, "result", native.sig.ret.clone()));
        self.call(f, name, args, dst);
        if let (Some(tuple), Some(pins)) = (dst, palette::split_outputs(&native)) {
            self.split_tuple(f, id, tuple, &pins);
        }
        Some(())
    }

    /// "Send <Event> to" (`send`), "Broadcast <Event>" (`broadcast`) and
    /// "Send <Event> to Class" (`to_class`): the event's fields from the
    /// pins named after them.
    fn send_event(&mut self, f: &mut Func, node: &'a NodeInstance, kind: &str, event: &str) {
        let id = node.id.as_str();
        let (native, leading): (&str, Vec<(&str, Type)>) = match kind {
            "send" => ("event::send", vec![("target", Type::Entity)]),
            "broadcast" => ("event::emit", vec![]),
            "to_class" => ("event::emit_to_class", vec![("class", Type::Str)]),
            _ => return self.error(Some(id), format!("unknown event node kind `{kind}`")),
        };
        let Some(sig) = self.event_sig(id, event) else {
            return;
        };
        // A pin of a field the event no longer has: sending would leave out
        // what is wired or typed there.
        let stale = node.inputs.iter().find(|pin| {
            matches!(pin.pin.data_type, DataType::Data(_))
                && !leading.iter().any(|(own, _)| pin.id == *own)
                && !sig.fields.iter().any(|field| pin.id == field.name)
        });
        if let Some(pin) = stale {
            return self.error(
                Some(id),
                format!(
                    "the event `{event}` has no field `{}`, which this node has a pin for; \
                     place the node again",
                    pin.id
                ),
            );
        }
        let mut args = Vec::new();
        let mut params = Vec::new();
        for (pin, ty) in &leading {
            let Some(reg) = self.input(f, node, pin, ty) else {
                return;
            };
            args.push(reg);
            params.push(Param::new(ty.clone()));
        }
        args.push(self.konst(f, Constant::Str(event.to_owned())));
        params.push(Param::new(Type::Str));
        for field in &sig.fields {
            let Some(reg) = self.input(f, node, &field.name, &field.ty) else {
                return;
            };
            args.push(reg);
            params.push(Param::new(field.ty.clone()));
        }
        let import = format!("{native}@{event}");
        self.call_with_sig(f, &import, Signature::new(params, Type::Unit), args, None);
    }

    /// "Call <Method>" of a trait on an object: `target` (this object when
    /// unwired), then the method's parameters from the node's other data
    /// pins, in order.
    fn trait_call(&mut self, f: &mut Func, node: &'a NodeInstance, method: &str) {
        let id = node.id.as_str();
        let Some((trait_id, method)) = method.rsplit_once("::") else {
            return self.error(Some(id), "malformed trait call node");
        };
        let target = if self
            .data_in
            .contains_key(&(id.to_owned(), "target".to_owned()))
        {
            self.input(f, node, "target", &Type::Entity)
        } else {
            let entity = f.reg(Type::Entity);
            f.emit(Instr::SelfEntity { dst: entity });
            Some(entity)
        };
        let Some(target) = target else {
            return;
        };
        let mut args = vec![target];
        let mut params = vec![Param::new(Type::Entity)];
        for text in [trait_id, method] {
            args.push(self.konst(f, Constant::Str(text.to_owned())));
            params.push(Param::new(Type::Str));
        }
        for pin in &node.inputs {
            let DataType::Data(info) = &pin.pin.data_type else {
                continue;
            };
            if pin.id == "target" {
                continue;
            }
            let ty = script_type(&info.type_string)
                .filter(pulsar_script_vm::events::is_event_field_type);
            let Some(ty) = ty else {
                return self.error(
                    Some(id),
                    format!(
                        "trait method parameter type `{}` cannot be passed by a script",
                        info.type_string
                    ),
                );
            };
            let Some(reg) = self.input(f, node, &pin.id, &ty) else {
                return;
            };
            args.push(reg);
            params.push(Param::new(ty));
        }
        let import = format!("trait::call@{trait_id}.{method}");
        let sig = Signature::new(params, Type::Unit);
        if self
            .imports
            .get(&import)
            .is_some_and(|&index| self.module.imports[index as usize].sig != sig)
        {
            return self.error(
                Some(id),
                format!("calls of `{method}` pass different parameters; place the node again"),
            );
        }
        self.call_with_sig(f, &import, sig, args, None);
    }

    fn emit_custom_event(&mut self, f: &mut Func, node: &'a NodeInstance) {
        let id = node.id.as_str();
        let uid = match node.properties.get("event_uid") {
            Some(Json::String(uid)) => uid.clone(),
            _ => return self.error(Some(id), "custom event call without an event"),
        };
        let target = handler_name(&uid);
        let Some(index) = self.events.iter().position(|e| e.name == target) else {
            return self.error(Some(id), "custom event has no handler in this graph");
        };
        let params = self.events[index].params.clone();
        let pins: Vec<String> = data_inputs(node);
        if pins.len() != params.len() {
            return self.error(
                Some(id),
                format!(
                    "custom event takes {} values, the call passes {}",
                    params.len(),
                    pins.len()
                ),
            );
        }
        let mut args = Vec::new();
        for (pin, ty) in pins.iter().zip(&params) {
            match self.input(f, node, pin, ty) {
                Some(reg) => args.push(reg),
                None => return,
            }
        }
        f.emit(Instr::Call {
            func: index as u32,
            args,
            dst: None,
        });
    }

    // ---- flow intrinsics -----------------------------------------------

    /// Emit a flow node; `false` if `node` is not one.
    fn flow(&mut self, f: &mut Func, node: &'a NodeInstance) -> bool {
        let id = node.id.as_str();
        match node.node_type.as_str() {
            "branch" | "switch_on_bool" => {
                let pin = if node.node_type == "branch" {
                    "condition"
                } else {
                    "value"
                };
                if let Some(cond) = self.input(f, node, pin, &Type::Bool) {
                    self.if_else(
                        f,
                        cond,
                        |c, f| c.follow(f, id, "True"),
                        |c, f| c.follow(f, id, "False"),
                    );
                }
            }
            "multi_branch" => {
                let mut cases = Vec::new();
                for (i, pin) in ["condition1", "condition2", "condition3"]
                    .iter()
                    .enumerate()
                {
                    cases.push((Case::Pin(pin), format!("Branch{}", i + 1)));
                }
                self.cases(f, node, cases, Some("Else"));
            }
            t if t.starts_with(SWITCH_PREFIX) => self.enum_switch(f, node),
            "switch_on_int" => {
                if let Some(v) = self.input(f, node, "value", &Type::Int) {
                    let cases = (0..4)
                        .map(|k| (Case::Eq(v, Constant::Int(k)), format!("Case{k}")))
                        .collect();
                    self.cases(f, node, cases, Some("Default"));
                }
            }
            "switch_on_string" => {
                if let Some(v) = self.input(f, node, "value", &Type::Str) {
                    let cases = (1..=3)
                        .map(|k| {
                            (
                                Case::Eq(v, Constant::Str(format!("option{k}"))),
                                format!("Option{k}"),
                            )
                        })
                        .collect();
                    self.cases(f, node, cases, Some("Default"));
                }
            }
            "range_switch" => {
                if let Some(v) = self.input(f, node, "value", &Type::Float) {
                    let cases = [
                        (0.0, "Negative"),
                        (10.0, "Low"),
                        (50.0, "Medium"),
                        (100.0, "High"),
                    ]
                    .into_iter()
                    .map(|(limit, pin)| (Case::Lt(v, Constant::Float(limit)), pin.to_owned()))
                    .collect();
                    self.cases(f, node, cases, Some("Extreme"));
                }
            }
            "string_contains_switch" => {
                if let Some(text) = self.input(f, node, "text", &Type::Str) {
                    let mut cases = Vec::new();
                    for k in 1..=3 {
                        if let Some(pattern) =
                            self.input(f, node, &format!("pattern{k}"), &Type::Str)
                        {
                            cases.push((Case::Contains(text, pattern), format!("Contains{k}")));
                        }
                    }
                    self.cases(f, node, cases, Some("None"));
                }
            }
            "sequence" => {
                for k in 0..4 {
                    self.follow(f, id, &format!("Then{k}"));
                }
            }
            "for_loop" => {
                let Some(count) = self.input(f, node, "count", &Type::Int) else {
                    return true;
                };
                let i = self.konst(f, Constant::Int(0));
                let one = self.konst(f, Constant::Int(1));
                let head = f.here();
                let cond = f.reg(Type::Bool);
                f.emit(Instr::Binary {
                    op: BinOp::Lt,
                    dst: cond,
                    a: i,
                    b: count,
                });
                let at = f.emit(Instr::Branch {
                    cond,
                    then: 0,
                    otherwise: 0,
                });
                let body = f.here();
                f.patch(at, body, false);
                self.follow(f, id, "Body");
                f.emit(Instr::Binary {
                    op: BinOp::Add,
                    dst: i,
                    a: i,
                    b: one,
                });
                f.emit(Instr::Jump { target: head });
                let exit = f.here();
                f.patch(at, exit, true);
            }
            // Latent: one iteration per frame. Each iteration ends with a
            // zero-second wait, so the runtime resumes the loop on the next
            // tick; a loop that never ends costs one iteration per frame
            // instead of freezing the game. While a loop is running, new
            // triggers are ignored (like `delay`), so an event that fires
            // every frame doesn't pile up loops.
            "while_loop" => {
                let active = self.hidden_var(id, "while_active", Type::Bool);
                let busy = self.load(f, active, Type::Bool);
                let idle = f.reg(Type::Bool);
                f.emit(Instr::Unary {
                    op: UnOp::Not,
                    dst: idle,
                    src: busy,
                });
                self.if_then(f, idle, |c, f| {
                    let yes = c.konst(f, Constant::Bool(true));
                    f.emit(Instr::StoreVar {
                        var: active,
                        src: yes,
                    });
                    let head = f.here();
                    // Re-evaluate the condition every iteration.
                    f.memo.clear();
                    let Some(cond) = c.input(f, node, "condition", &Type::Bool) else {
                        return;
                    };
                    let at = f.emit(Instr::Branch {
                        cond,
                        then: 0,
                        otherwise: 0,
                    });
                    let body = f.here();
                    f.patch(at, body, false);
                    c.follow(f, id, "Body");
                    let next_frame = c.konst(f, Constant::Float(0.0));
                    f.emit(Instr::Wait {
                        seconds: next_frame,
                    });
                    f.emit(Instr::Jump { target: head });
                    let exit = f.here();
                    f.patch(at, exit, true);
                    let no = c.konst(f, Constant::Bool(false));
                    f.emit(Instr::StoreVar {
                        var: active,
                        src: no,
                    });
                });
            }
            "gate" => {
                let state = self.hidden_var(id, "gate_open", Type::Bool);
                if let Some(open) = self.input(f, node, "open", &Type::Bool) {
                    let t = self.konst(f, Constant::Bool(true));
                    self.if_then(f, open, |_, f| {
                        f.emit(Instr::StoreVar { var: state, src: t });
                    });
                }
                if let Some(close) = self.input(f, node, "close", &Type::Bool) {
                    let no = self.konst(f, Constant::Bool(false));
                    self.if_then(f, close, |_, f| {
                        f.emit(Instr::StoreVar {
                            var: state,
                            src: no,
                        });
                    });
                }
                let is_open = self.load(f, state, Type::Bool);
                self.if_then(f, is_open, |c, f| c.follow(f, id, "Then"));
            }
            "multi_gate" => {
                let index = self.hidden_var(id, "multi_gate_index", Type::Int);
                let Some(reset) = self.input(f, node, "reset", &Type::Bool) else {
                    return true;
                };
                self.if_else(
                    f,
                    reset,
                    |c, f| {
                        let zero = c.konst(f, Constant::Int(0));
                        f.emit(Instr::StoreVar {
                            var: index,
                            src: zero,
                        });
                    },
                    |c, f| {
                        let current = c.load(f, index, Type::Int);
                        let four = c.konst(f, Constant::Int(4));
                        let one = c.konst(f, Constant::Int(1));
                        let slot = f.reg(Type::Int);
                        f.emit(Instr::Binary {
                            op: BinOp::Rem,
                            dst: slot,
                            a: current,
                            b: four,
                        });
                        let next = f.reg(Type::Int);
                        f.emit(Instr::Binary {
                            op: BinOp::Add,
                            dst: next,
                            a: current,
                            b: one,
                        });
                        f.emit(Instr::StoreVar {
                            var: index,
                            src: next,
                        });
                        let cases = (0..4)
                            .map(|k| (Case::Eq(slot, Constant::Int(k)), format!("Output{k}")))
                            .collect();
                        c.cases(f, node, cases, None);
                    },
                );
            }
            "flip_flop" => {
                let state = self.hidden_var(id, "flip_flop", Type::Bool);
                let current = self.load(f, state, Type::Bool);
                let flipped = f.reg(Type::Bool);
                f.emit(Instr::Unary {
                    op: UnOp::Not,
                    dst: flipped,
                    src: current,
                });
                f.emit(Instr::StoreVar {
                    var: state,
                    src: flipped,
                });
                self.if_else(
                    f,
                    current,
                    |c, f| c.follow(f, id, "A"),
                    |c, f| c.follow(f, id, "B"),
                );
            }
            "do_once" => {
                let done = self.hidden_var(id, "do_once", Type::Bool);
                let Some(reset) = self.input(f, node, "reset", &Type::Bool) else {
                    return true;
                };
                self.if_else(
                    f,
                    reset,
                    |c, f| {
                        let no = c.konst(f, Constant::Bool(false));
                        f.emit(Instr::StoreVar { var: done, src: no });
                    },
                    |c, f| {
                        let was_done = c.load(f, done, Type::Bool);
                        let first = f.reg(Type::Bool);
                        f.emit(Instr::Unary {
                            op: UnOp::Not,
                            dst: first,
                            src: was_done,
                        });
                        c.if_then(f, first, |c, f| {
                            let yes = c.konst(f, Constant::Bool(true));
                            f.emit(Instr::StoreVar {
                                var: done,
                                src: yes,
                            });
                            c.follow(f, id, "Then");
                        });
                    },
                );
            }
            // Latent: the call waits (the runtime resumes it after the
            // delay). While a delay is counting down, `delay` ignores new
            // triggers and `retriggerable_delay` restarts the countdown.
            "delay" => {
                let active = self.hidden_var(id, "delay_active", Type::Bool);
                let Some(seconds) = self.seconds_input(f, node, "milliseconds") else {
                    return true;
                };
                let busy = self.load(f, active, Type::Bool);
                let idle = f.reg(Type::Bool);
                f.emit(Instr::Unary {
                    op: UnOp::Not,
                    dst: idle,
                    src: busy,
                });
                self.if_then(f, idle, |c, f| {
                    let yes = c.konst(f, Constant::Bool(true));
                    f.emit(Instr::StoreVar {
                        var: active,
                        src: yes,
                    });
                    f.emit(Instr::Wait { seconds });
                    let no = c.konst(f, Constant::Bool(false));
                    f.emit(Instr::StoreVar {
                        var: active,
                        src: no,
                    });
                    c.follow_all_exec(f, id);
                });
            }
            "retriggerable_delay" => {
                let active = self.hidden_var(id, "retrigger_active", Type::Bool);
                let deadline = self.hidden_var(id, "retrigger_deadline", Type::Float);
                let Some(seconds) = self.seconds_input(f, node, "delay_ms") else {
                    return true;
                };
                let now = f.reg(Type::Float);
                f.emit(Instr::Now { dst: now });
                let until = f.reg(Type::Float);
                f.emit(Instr::Binary {
                    op: BinOp::Add,
                    dst: until,
                    a: now,
                    b: seconds,
                });
                f.emit(Instr::StoreVar {
                    var: deadline,
                    src: until,
                });
                let busy = self.load(f, active, Type::Bool);
                let idle = f.reg(Type::Bool);
                f.emit(Instr::Unary {
                    op: UnOp::Not,
                    dst: idle,
                    src: busy,
                });
                self.if_then(f, idle, |c, f| {
                    let yes = c.konst(f, Constant::Bool(true));
                    f.emit(Instr::StoreVar {
                        var: active,
                        src: yes,
                    });
                    // Wait until the (possibly extended) deadline passes.
                    let zero = c.konst(f, Constant::Float(0.0));
                    let head = f.here();
                    let now = f.reg(Type::Float);
                    f.emit(Instr::Now { dst: now });
                    let target = c.load(f, deadline, Type::Float);
                    let remaining = f.reg(Type::Float);
                    f.emit(Instr::Binary {
                        op: BinOp::Sub,
                        dst: remaining,
                        a: target,
                        b: now,
                    });
                    let pending = f.reg(Type::Bool);
                    f.emit(Instr::Binary {
                        op: BinOp::Gt,
                        dst: pending,
                        a: remaining,
                        b: zero,
                    });
                    let at = f.emit(Instr::Branch {
                        cond: pending,
                        then: 0,
                        otherwise: 0,
                    });
                    let wait = f.here();
                    f.patch(at, wait, false);
                    f.emit(Instr::Wait { seconds: remaining });
                    f.emit(Instr::Jump { target: head });
                    let done = f.here();
                    f.patch(at, done, true);
                    let no = c.konst(f, Constant::Bool(false));
                    f.emit(Instr::StoreVar {
                        var: active,
                        src: no,
                    });
                    c.follow_all_exec(f, id);
                });
            }
            "do_n" => {
                let counter = self.hidden_var(id, "do_n", Type::Int);
                let (Some(n), Some(reset)) = (
                    self.input(f, node, "n", &Type::Int),
                    self.input(f, node, "reset", &Type::Bool),
                ) else {
                    return true;
                };
                self.if_else(
                    f,
                    reset,
                    |c, f| {
                        let zero = c.konst(f, Constant::Int(0));
                        f.emit(Instr::StoreVar {
                            var: counter,
                            src: zero,
                        });
                    },
                    |c, f| {
                        let count = c.load(f, counter, Type::Int);
                        let below = f.reg(Type::Bool);
                        f.emit(Instr::Binary {
                            op: BinOp::Lt,
                            dst: below,
                            a: count,
                            b: n,
                        });
                        c.if_then(f, below, |c, f| {
                            let one = c.konst(f, Constant::Int(1));
                            let next = f.reg(Type::Int);
                            f.emit(Instr::Binary {
                                op: BinOp::Add,
                                dst: next,
                                a: count,
                                b: one,
                            });
                            f.emit(Instr::StoreVar {
                                var: counter,
                                src: next,
                            });
                            c.follow(f, id, "Then");
                        });
                    },
                );
            }
            _ => return false,
        }
        true
    }

    /// A milliseconds input as seconds (`float`).
    fn seconds_input(&mut self, f: &mut Func, node: &'a NodeInstance, pin: &str) -> Option<Reg> {
        let ms = self.input(f, node, pin, &Type::Int)?;
        let ms = self.coerce(f, &node.id, ms, &Type::Float)?;
        let thousand = self.konst(f, Constant::Float(1000.0));
        let seconds = f.reg(Type::Float);
        f.emit(Instr::Binary {
            op: BinOp::Div,
            dst: seconds,
            a: ms,
            b: thousand,
        });
        Some(seconds)
    }

    /// Any other control-flow node: its selector native (`std::<node>`
    /// with an `exec_outputs` attribute) runs the node's own body and
    /// reports which exec output fired; jump there. A value the node
    /// returns comes back on `result`. `false` if the node has none.
    fn selector(&mut self, f: &mut Func, node: &'a NodeInstance) -> bool {
        let id = node.id.as_str();
        let name = format!("std::{}", node.node_type);
        let Some(native) = self.natives.get(&name).cloned() else {
            return false;
        };
        let Some(labels) = native.attr("exec_outputs") else {
            return false;
        };
        let labels: Vec<String> = labels.split(',').map(str::to_owned).collect();
        let mut args = Vec::with_capacity(native.sig.params.len());
        for (pin, param) in native.param_names.iter().zip(&native.sig.params) {
            let reg = if param.inout && pin == "result" {
                self.output_reg(f, id, "result", param.ty.clone())
            } else {
                let input = node
                    .inputs
                    .iter()
                    .find(|p| p.id == *pin || p.id.trim_start_matches('_') == pin)
                    .map(|p| p.id.clone())
                    .unwrap_or_else(|| pin.clone());
                match self.input(f, node, &input, &param.ty) {
                    Some(reg) => reg,
                    None => return true,
                }
            };
            args.push(reg);
        }
        let fired = f.reg(Type::Int);
        self.call(f, &name, args, Some(fired));
        let cases = labels
            .into_iter()
            .enumerate()
            .map(|(index, label)| (Case::Eq(fired, Constant::Int(index as i64)), label))
            .collect();
        self.cases(f, node, cases, None);
        true
    }

    fn if_then(&mut self, f: &mut Func, cond: Reg, then: impl FnOnce(&mut Self, &mut Func)) {
        self.if_else(f, cond, then, |_, _| {});
    }

    fn if_else(
        &mut self,
        f: &mut Func,
        cond: Reg,
        then: impl FnOnce(&mut Self, &mut Func),
        otherwise: impl FnOnce(&mut Self, &mut Func),
    ) {
        let at = f.emit(Instr::Branch {
            cond,
            then: 0,
            otherwise: 0,
        });
        let then_pc = f.here();
        f.patch(at, then_pc, false);
        then(self, f);
        let skip = f.emit(Instr::Jump { target: 0 });
        let else_pc = f.here();
        f.patch(at, else_pc, true);
        otherwise(self, f);
        let end = f.here();
        f.patch(skip, end, false);
    }

    /// `if case1 {pin1} else if case2 {pin2} .. else {default}`.
    fn cases(
        &mut self,
        f: &mut Func,
        node: &'a NodeInstance,
        cases: Vec<(Case<'_>, String)>,
        default: Option<&str>,
    ) {
        let id = node.id.as_str();
        let mut ends = Vec::new();
        for (case, pin) in cases {
            let cond = match case {
                Case::Pin(pin) => match self.input(f, node, pin, &Type::Bool) {
                    Some(reg) => reg,
                    None => continue,
                },
                Case::Eq(value, constant) => {
                    let k = self.konst(f, constant);
                    let cond = f.reg(Type::Bool);
                    f.emit(Instr::Binary {
                        op: BinOp::Eq,
                        dst: cond,
                        a: value,
                        b: k,
                    });
                    cond
                }
                Case::Lt(value, constant) => {
                    let k = self.konst(f, constant);
                    let cond = f.reg(Type::Bool);
                    f.emit(Instr::Binary {
                        op: BinOp::Lt,
                        dst: cond,
                        a: value,
                        b: k,
                    });
                    cond
                }
                Case::Contains(text, pattern) => {
                    let cond = f.reg(Type::Bool);
                    self.call(f, "string::contains", vec![text, pattern], Some(cond));
                    cond
                }
            };
            let at = f.emit(Instr::Branch {
                cond,
                then: 0,
                otherwise: 0,
            });
            let then_pc = f.here();
            f.patch(at, then_pc, false);
            self.follow(f, id, &pin);
            ends.push(f.emit(Instr::Jump { target: 0 }));
            let next = f.here();
            f.patch(at, next, true);
        }
        if let Some(default) = default {
            self.follow(f, id, default);
        }
        let end = f.here();
        for at in ends {
            f.patch(at, end, false);
        }
    }

    // ---- values --------------------------------------------------------

    /// The register holding output `pin` of `node` across the function.
    fn output_reg(&mut self, f: &mut Func, node: &str, pin: &str, ty: Type) -> Reg {
        let key = (node.to_owned(), pin.to_owned());
        if let Some(&reg) = f.outputs.get(&key) {
            return reg;
        }
        let reg = f.reg(ty);
        f.outputs.insert(key.clone(), reg);
        f.register_sources.insert(key, reg);
        reg
    }

    /// Input `pin` of `node` as a value of type `ty`: its wire, its
    /// literal, or the type's default.
    fn input(&mut self, f: &mut Func, node: &'a NodeInstance, pin: &str, ty: &Type) -> Option<Reg> {
        let key = (node.id.clone(), pin.to_owned());
        let declared = declared_type(&node.inputs, pin);
        if let Some((src_node, src_pin)) = self.data_in.get(&key).cloned() {
            if !self.same_user_type(declared.as_deref(), &src_node, &src_pin) {
                self.error(
                    Some(&node.id),
                    format!("pin `{pin}` is wired from another struct or enum type"),
                );
                return None;
            }
            let generic_output = self.node(&src_node).is_some_and(|source| {
                self.natives
                    .generic(&format!("std::{}", source.node_type))
                    .is_some()
            });
            let reg = if generic_output {
                let source = self.node(&src_node)?;
                self.std_call_expected(f, source, Some(ty), Some(&src_pin))?
            } else {
                self.value(f, &src_node, &src_pin)?
            };
            return self.coerce(f, &node.id, reg, ty);
        }
        if let Some(json) = node.properties.get(pin) {
            let literal = match declared.as_deref() {
                // A variant's name, or a struct's JSON text.
                Some(name) if self.types.contains(name) => {
                    self.types.variable_default(name, Some(json))
                }
                _ => constant(json, ty),
            };
            return match literal {
                Ok(Some(c)) => Some(self.konst(f, c)),
                Ok(None) => Some(f.reg(ty.clone())),
                Err(message) => {
                    self.error(Some(&node.id), format!("pin `{pin}`: {message}"));
                    None
                }
            };
        }
        // An enum's zero may be no variant of it, and a struct's fields
        // have defaults of their own.
        if let Some(name) = declared.filter(|name| self.types.contains(name)) {
            match self.types.default_constant(&name) {
                Ok(Some(c)) => return Some(self.konst(f, c)),
                Ok(None) => {}
                Err(message) => self.error(Some(&node.id), message),
            }
        }
        Some(f.reg(ty.clone()))
    }

    /// Whether the wire from `(source, pin)` into a pin declared as
    /// `target` keeps struct and enum types apart. Their script types
    /// (tuples and ints) do not.
    fn same_user_type(&self, target: Option<&str>, source: &str, pin: &str) -> bool {
        let mut key = (source.to_owned(), pin.to_owned());
        // Follow reroutes to the pin that has a type. A loop of them ends
        // the walk; lowering reports it.
        for _ in 0..self.source.graph.nodes.len() {
            let Some(node) = self.node(&key.0) else {
                return true;
            };
            if node.node_type != "reroute" {
                let source = declared_type(&node.outputs, &key.1);
                return match (target, source.as_deref()) {
                    (Some(a), Some(b)) => {
                        a == b || !(self.types.contains(a) || self.types.contains(b))
                    }
                    _ => true,
                };
            }
            let next = data_inputs(node)
                .into_iter()
                .next()
                .and_then(|input| self.data_in.get(&(node.id.clone(), input)));
            let Some(next) = next else {
                return true;
            };
            key = next.clone();
        }
        true
    }

    // ---- structs and enums ----------------------------------------------

    fn make_struct(&mut self, f: &mut Func, node: &'a NodeInstance, name: &str) -> Option<Reg> {
        let types = self.types;
        let Some(fields) = types.struct_fields(name) else {
            self.error(Some(&node.id), format!("there is no struct `{name}`"));
            return None;
        };
        for pin in data_inputs(node) {
            let wired = self.data_in.contains_key(&(node.id.clone(), pin.clone()));
            if wired && !fields.iter().any(|field| field.name == pin) {
                self.error(
                    Some(&node.id),
                    format!("struct `{name}` has no field `{pin}`"),
                );
            }
        }
        let ty = match types.script_type(name) {
            Ok(ty) => ty,
            Err(why) => {
                self.error(Some(&node.id), why);
                return None;
            }
        };
        let mut args = vec![None; fields.len()];
        for field in fields {
            let field_ty = match types.script_type(&field.type_name) {
                Ok(ty) => ty,
                Err(why) => {
                    self.error(Some(&node.id), why);
                    return None;
                }
            };
            let key = (node.id.clone(), field.name.clone());
            let reg = if self.data_in.contains_key(&key) {
                self.input(f, node, &field.name, &field_ty)?
            } else {
                // The literal typed into the node, or the field's default.
                let literal = node.properties.get(&field.name).or(field.default.as_ref());
                match types.variable_default(&field.type_name, literal) {
                    Ok(Some(c)) => self.konst(f, c),
                    Ok(None) => f.reg(field_ty),
                    Err(message) => {
                        self.error(Some(&node.id), format!("pin `{}`: {message}", field.name));
                        return None;
                    }
                }
            };
            args[field.index as usize] = Some(reg);
        }
        let dst = f.reg(ty);
        f.emit(Instr::Collection {
            op: CollOp::MakeTuple,
            dst,
            args: args.into_iter().collect::<Option<_>>()?,
        });
        Some(dst)
    }

    fn break_struct(
        &mut self,
        f: &mut Func,
        node: &'a NodeInstance,
        name: &str,
        pin: &str,
    ) -> Option<Reg> {
        let types = self.types;
        let field = types
            .struct_fields(name)
            .and_then(|fields| fields.iter().find(|field| field.name == pin));
        let Some(field) = field else {
            self.error(
                Some(&node.id),
                format!("there is no struct `{name}` with a field `{pin}`"),
            );
            return None;
        };
        let (ty, field_ty) = match (types.script_type(name), types.script_type(&field.type_name)) {
            (Ok(ty), Ok(field_ty)) => (ty, field_ty),
            (Err(why), _) | (_, Err(why)) => {
                self.error(Some(&node.id), why);
                return None;
            }
        };
        let value = self.input(f, node, "value", &ty)?;
        let dst = f.reg(field_ty);
        f.emit(Instr::Collection {
            op: CollOp::TupleGet(field.index),
            dst,
            args: vec![value],
        });
        Some(dst)
    }

    /// `rest` is `<Enum>::<Variant>`.
    fn enum_value(&mut self, f: &mut Func, node: &str, rest: &str) -> Option<Reg> {
        let number = rest.split_once("::").and_then(|(name, variant)| {
            let variants = self.types.enum_variants(name)?;
            variants.iter().find(|(v, _)| v == variant).map(|(_, n)| *n)
        });
        let Some(number) = number else {
            self.error(Some(node), format!("there is no enum variant `{rest}`"));
            return None;
        };
        Some(self.konst(f, Constant::Int(number)))
    }

    fn enum_switch(&mut self, f: &mut Func, node: &'a NodeInstance) {
        let types = self.types;
        let name = node
            .node_type
            .strip_prefix(SWITCH_PREFIX)
            .unwrap_or_default();
        let Some(variants) = types.enum_variants(name) else {
            return self.error(Some(&node.id), format!("there is no enum `{name}`"));
        };
        // A wire left on a variant that is gone would silently do nothing.
        let mut stale: Vec<&str> = self
            .exec_out
            .keys()
            .filter(|(id, pin)| {
                *id == node.id && pin != SWITCH_DEFAULT && !variants.iter().any(|(v, _)| v == pin)
            })
            .map(|(_, pin)| pin.as_str())
            .collect();
        stale.sort_unstable();
        if let Some(pin) = stale.first() {
            let message = format!("enum `{name}` has no variant `{pin}`");
            return self.error(Some(&node.id), message);
        }
        if let Some(value) = self.input(f, node, "value", &Type::Int) {
            let cases = variants
                .iter()
                .map(|(variant, n)| (Case::Eq(value, Constant::Int(*n)), variant.clone()))
                .collect();
            self.cases(f, node, cases, Some(SWITCH_DEFAULT));
        }
    }

    fn coerce(&mut self, f: &mut Func, node: &str, reg: Reg, ty: &Type) -> Option<Reg> {
        let have = f.ty(reg).clone();
        if &have == ty {
            return Some(reg);
        }
        match (&have, ty) {
            (Type::Int, Type::Float) => {
                let dst = f.reg(Type::Float);
                f.emit(Instr::Unary {
                    op: UnOp::IntToFloat,
                    dst,
                    src: reg,
                });
                Some(dst)
            }
            (_, Type::Str) if !matches!(have, Type::Object(_)) => {
                let dst = f.reg(Type::Str);
                f.emit(Instr::Unary {
                    op: UnOp::ToStr,
                    dst,
                    src: reg,
                });
                Some(dst)
            }
            _ => {
                self.error(Some(node), format!("expected {ty}, got {have}"));
                None
            }
        }
    }

    /// The value of output `pin` of `node`.
    fn value(&mut self, f: &mut Func, id: &str, pin: &str) -> Option<Reg> {
        self.resolve(f, (id.to_owned(), pin.to_owned()), |c, f| {
            f.lowering.push(id.to_owned());
            let reg = c.value_of(f, id, pin);
            f.lowering.pop();
            reg
        })
    }

    fn value_of(&mut self, f: &mut Func, id: &str, pin: &str) -> Option<Reg> {
        let key = (id.to_owned(), pin.to_owned());
        if let Some(&reg) = f.outputs.get(&key).or_else(|| f.memo.get(&key)) {
            return Some(reg);
        }
        let Some(node) = self.node(id) else {
            self.error(Some(id), "data wire from a missing node");
            return None;
        };
        let ty = node.node_type.as_str();
        let reg = if let Some(name) = ty.strip_prefix(MAKE_PREFIX) {
            self.make_struct(f, node, name)?
        } else if let Some(name) = ty.strip_prefix(BREAK_PREFIX) {
            self.break_struct(f, node, name, pin)?
        } else if let Some(rest) = ty.strip_prefix(VALUE_PREFIX) {
            self.enum_value(f, id, rest)?
        } else if let Some(conversion_id) = ty.strip_prefix("conversion:") {
            let Some(native) = self.natives.get(conversion_id).cloned() else {
                self.error(
                    Some(id),
                    format!("conversion function `{conversion_id}` is not available to scripts"),
                );
                return None;
            };
            if native.sig.params.len() != 1 || native.sig.ret == Type::Unit {
                self.error(Some(id), format!("conversion function `{conversion_id}` must have one input and a value output"));
                return None;
            }
            let source = data_inputs(node)
                .into_iter()
                .find(|input| self.data_in.contains_key(&(id.to_owned(), input.clone())));
            let Some(source) = source else {
                self.error(Some(id), "conversion node has no connected input");
                return None;
            };
            let source_value = self.input(f, node, &source, &native.sig.params[0].ty)?;
            let dst = f.reg(native.sig.ret.clone());
            self.call_with_signature(
                f,
                &native.name,
                vec![source_value],
                Some(dst),
                native.sig.clone(),
            );
            dst
        } else if ty == "reroute" {
            let source = data_inputs(node)
                .into_iter()
                .next()
                .and_then(|input| self.data_in.get(&(id.to_owned(), input)).cloned());
            let Some((src_node, src_pin)) = source else {
                self.error(Some(id), "reroute has no input");
                return None;
            };
            self.value(f, &src_node, &src_pin)?
        } else if let Some(var) = ty
            .strip_prefix("get_")
            .filter(|v| self.vars.contains_key(*v))
        {
            let (index, var_ty) = self.vars[var].clone();
            self.load(f, index, var_ty)
        } else if ty == "get_delta_time" {
            let (index, _) = self.vars[DELTA_TIME].clone();
            self.load(f, index, Type::Float)
        } else if let Some(rest) = ty.strip_prefix("comp_get_prop::") {
            let Some((class, prop)) = rest.split_once("::") else {
                self.error(Some(id), "malformed property node");
                return None;
            };
            let native = format!("{class}::get_{prop}");
            let sig = self.native_sig(id, &native)?;
            let component = self.component_input(f, node, class)?;
            let dst = f.reg(sig.ret.clone());
            self.call(f, &native, vec![component], Some(dst));
            dst
        } else if let Some(rest) = ty.strip_prefix("get_component_ref::") {
            // `Class` or `Class::index`. A node with a `slot_id` property
            // names one component slot of this class (a UUID from the
            // class's prefab). The module declares a hidden variable of the
            // slot's component type (`__slot:<uuid>`, see
            // [`slot_variable_name`]); the runtime fills it once, when the
            // script instance is bound to a placed class, with a handle to
            // that instance's real component. The node then just reads the
            // handle. Older nodes have no slot id and resolve by class name
            // on this entity (the index cannot apply: SceneDB holds one
            // component per type per entity). A wired entity input means
            // another object: slot ids are this class's own, so that object's
            // component is found by class name.
            let class = rest.split("::").next().unwrap_or(rest);
            let slot = node
                .properties
                .get("slot_id")
                .and_then(Json::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let wired = data_inputs(node)
                .into_iter()
                .find(|p| self.data_in.contains_key(&(id.to_owned(), p.clone())));
            match (wired, slot) {
                (Some(pin), _) => {
                    let entity = self.input(f, node, &pin, &Type::Entity)?;
                    self.component_of(f, id, class, entity)?
                }
                (None, None) => self.self_component(f, id, class)?,
                (None, Some(slot)) => {
                    // The class must be a script-visible component type.
                    self.native_sig(id, &format!("{class}::of"))?;
                    let ty = Type::Component(class.to_owned());
                    let var = self.add_var(
                        &slot_variable_name(&slot),
                        Some(format!("bp-slot:{slot}")),
                        ty.clone(),
                        None,
                    );
                    self.load(f, var, ty)
                }
            }
        } else if matches!(
            ty,
            "find_object_by_stable_id" | "find_object_by_name" | "object_ref_literal"
        ) {
            let native = if ty == "find_object_by_name" {
                "world::find_by_name"
            } else {
                "world::find_by_stable_id"
            };
            self.native_sig(id, native)?;
            let needle = if ty == "object_ref_literal" {
                // `stable_id` property: a string, or the saved
                // `{stable_id, class_name, component_index}` object.
                let stable_id = match node
                    .properties
                    .get("stable_id")
                    .or_else(|| node.properties.get("object"))
                {
                    Some(Json::String(s)) => s.clone(),
                    Some(Json::Object(o)) => o
                        .get("stable_id")
                        .and_then(Json::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                    _ => {
                        self.error(Some(id), "object reference without a stable id");
                        return None;
                    }
                };
                self.konst(f, Constant::Str(stable_id))
            } else {
                let Some(pin) = data_inputs(node).into_iter().next() else {
                    self.error(Some(id), "lookup node without an input");
                    return None;
                };
                self.input(f, node, &pin, &Type::Str)?
            };
            let entity = f.reg(Type::Entity);
            self.call(f, native, vec![needle], Some(entity));
            entity
        } else if let Some(rest) = ty.strip_prefix("comp_call::") {
            // A call's return value read before (or without) the call runs
            // on this path: its last value.
            let Some((class, method)) = rest.split_once("::") else {
                self.error(Some(id), "malformed method node");
                return None;
            };
            let sig = self.native_sig(id, &format!("{class}::{method}"))?;
            self.output_reg(f, id, pin, sig.ret)
        } else if let Some((class, method, _)) = asset_call_parts(ty) {
            let sig = self.native_sig(id, &format!("{class}::{method}"))?;
            if pin != "return_value" || sig.ret == Type::Unit {
                self.error(
                    Some(id),
                    format!("`{class}::{method}` has no output `{pin}`"),
                );
                return None;
            }
            if node_has_exec_input(node) {
                // Impure: the value from its last execution.
                self.output_reg(f, id, pin, sig.ret)
            } else {
                // Pure: called again for each node that reads it.
                let reg = self.component_call(f, node, class, method)?;
                f.outputs.remove(&key);
                reg
            }
        } else if let Some(name) = ty.strip_prefix("native::") {
            let Some(native) = self.natives.get(name).cloned() else {
                self.error(Some(id), format!("`{name}` is not available to scripts"));
                return None;
            };
            let returned = palette::return_pins(&native);
            // One named return value is the same value as `result`, the
            // name graphs saved before the pin had its own still use.
            let pin = match returned.as_slice() {
                [(label, ty)] if *label == pin && **ty == native.sig.ret => "result",
                _ => pin,
            };
            let pin_ty = if pin == "result" && native.sig.ret != Type::Unit {
                Some(&native.sig.ret)
            } else {
                returned
                    .iter()
                    .find(|(label, _)| *label == pin)
                    .map(|(_, ty)| *ty)
                    .or_else(|| {
                        native
                            .param_names
                            .iter()
                            .zip(&native.sig.params)
                            .find(|(n, p)| *n == pin && p.inout)
                            .map(|(_, param)| &param.ty)
                    })
            };
            let Some(pin_ty) = pin_ty.cloned() else {
                self.error(Some(id), format!("`{name}` has no output `{pin}`"));
                return None;
            };
            if node_has_exec_input(node) {
                // Impure: the value from its last execution.
                self.output_reg(f, id, pin, pin_ty)
            } else {
                self.native_call(f, node, name)?;
                f.outputs_to_memo(id);
                *f.memo
                    .get(&(id.to_owned(), pin.to_owned()))
                    .expect("native_call defines every output")
            }
        } else if builtin_event(ty).is_some() || self.is_custom_event(node) {
            self.error(
                Some(id),
                "event parameters can only be read inside that event",
            );
            return None;
        } else {
            let native_name = format!("std::{ty}");
            let native = self.natives.get(&native_name).cloned();
            match native {
                Some(native) if node_has_exec_input(node) => {
                    // Impure: the value from its last execution.
                    let ty = palette::split_outputs(&native)
                        .and_then(|pins| pins.into_iter().find(|(label, _)| *label == pin))
                        .map_or(&native.sig.ret, |(_, ty)| ty);
                    self.output_reg(f, id, pin, ty.clone())
                }
                Some(_) => {
                    let reg = self.std_call_expected(f, node, None, Some(pin))?;
                    // Pure results are recomputed per consuming node.
                    f.outputs_to_memo(id);
                    reg
                }
                None if self.natives.generic(&native_name).is_some()
                    && node_has_exec_input(node) =>
                {
                    self.std_call(f, node)?;
                    *f.outputs.get(&(id.to_owned(), pin.to_owned()))?
                }
                None if self.natives.generic(&native_name).is_some() => {
                    let reg = self.std_call_expected(f, node, None, Some(pin))?;
                    f.outputs_to_memo(id);
                    reg
                }
                None => {
                    self.no_native(id, ty);
                    return None;
                }
            }
        };
        f.register_sources.insert(key.clone(), reg);
        f.memo.insert(key, reg);
        Some(reg)
    }

    /// The component reference a component node acts on: its
    /// `component_ref` input, or this entity's `class` component.
    fn component_input(
        &mut self,
        f: &mut Func,
        node: &'a NodeInstance,
        class: &str,
    ) -> Option<Reg> {
        let ty = Type::Component(class.to_owned());
        if self
            .data_in
            .contains_key(&(node.id.clone(), "component_ref".to_owned()))
        {
            return self.input(f, node, "component_ref", &ty);
        }
        self.self_component(f, &node.id, class)
    }

    /// `Class::of(entity)`.
    fn component_of(&mut self, f: &mut Func, node: &str, class: &str, entity: Reg) -> Option<Reg> {
        let native = format!("{class}::of");
        self.native_sig(node, &native)?;
        let component = f.reg(Type::Component(class.to_owned()));
        self.call(f, &native, vec![entity], Some(component));
        Some(component)
    }

    fn self_component(&mut self, f: &mut Func, node: &str, class: &str) -> Option<Reg> {
        let native = format!("{class}::of");
        self.native_sig(node, &native)?;
        let entity = f.reg(Type::Entity);
        f.emit(Instr::SelfEntity { dst: entity });
        let component = f.reg(Type::Component(class.to_owned()));
        self.call(f, &native, vec![entity], Some(component));
        Some(component)
    }

    fn native_sig(&mut self, node: &str, name: &str) -> Option<Signature> {
        match self.natives.get(name) {
            Some(native) => Some(native.sig.clone()),
            None => {
                self.error(Some(node), format!("`{name}` is not available to scripts"));
                None
            }
        }
    }

    /// Call an import with an explicit signature (a polymorphic native
    /// under a tagged name).
    fn call_with_sig(
        &mut self,
        f: &mut Func,
        name: &str,
        sig: Signature,
        args: Vec<Reg>,
        dst: Option<Reg>,
    ) {
        let import = match self.imports.get(name) {
            Some(&index) => index,
            None => {
                self.module.imports.push(Import {
                    name: name.to_owned(),
                    sig,
                });
                let index = (self.module.imports.len() - 1) as u32;
                self.imports.insert(name.to_owned(), index);
                index
            }
        };
        f.emit(Instr::CallNative { import, args, dst });
    }

    fn call(&mut self, f: &mut Func, name: &str, args: Vec<Reg>, dst: Option<Reg>) {
        let sig = self
            .natives
            .get(name)
            .map(|n| n.sig.clone())
            .expect("checked by callers");
        self.call_with_signature(f, name, args, dst, sig);
    }

    fn call_with_signature(
        &mut self,
        f: &mut Func,
        name: &str,
        args: Vec<Reg>,
        dst: Option<Reg>,
        sig: Signature,
    ) {
        let import = match self.imports.get(name) {
            Some(&index) => index,
            None => {
                self.module.imports.push(Import {
                    name: name.to_owned(),
                    sig,
                });
                let index = (self.module.imports.len() - 1) as u32;
                self.imports.insert(name.to_owned(), index);
                index
            }
        };
        f.emit(Instr::CallNative { import, args, dst });
    }

    fn konst(&mut self, f: &mut Func, constant: Constant) -> Reg {
        let index = match self.module.constants.iter().position(|c| *c == constant) {
            Some(index) => index,
            None => {
                self.module.constants.push(constant.clone());
                self.module.constants.len() - 1
            }
        } as u32;
        let dst = f.reg(constant.ty());
        f.emit(Instr::Const { dst, index });
        dst
    }

    fn load(&mut self, f: &mut Func, var: u32, ty: Type) -> Reg {
        let dst = f.reg(ty);
        f.emit(Instr::LoadVar { dst, var });
        dst
    }
}

/// Whether an event name (the part of a component event after the class) is
/// owned by an asset, not by the component: asset events are namespaced
/// (`montage::<id>.hit`), a component's own are `Class.event`.
pub fn is_asset_owned_event(event_name: &str) -> bool {
    event_name.contains("::")
}

/// Every engine event name a node of `graph` looks up: what
/// [`ClassSource::known_events`] has to hold for the graph to compile. A name
/// left out of it that is not listed here is never asked for, so a host need
/// only resolve these.
pub fn referenced_events(graph: &GraphDescription) -> HashSet<String> {
    let mut names = HashSet::new();
    for node in graph.nodes.values() {
        let node_type = node.node_type.as_str();
        if node_type == "event::on_each" || node_type.starts_with("event::family::") {
            if let Some(Json::String(spec)) = node.properties.get("events") {
                names.extend(
                    spec.split(',')
                        .filter_map(|pair| pair.split_once('='))
                        .map(|(_, event)| event.trim().to_owned()),
                );
            }
        } else if let Some(event) = component_event_name(node_type) {
            names.insert(event);
        } else if let Some((_, event)) = node_type
            .strip_prefix("event::")
            .and_then(|rest| rest.split_once("::"))
        {
            // `on`, `send`, `broadcast` and `to_class`.
            names.insert(event.to_owned());
        }
    }
    names
}

/// Return the canonical `ComponentType.event_name` for a component event node.
/// Older saved graphs used `event:on_component:` with either `:` or `.` before
/// the event name; current graphs use `event::on_component::Component.event`.
fn component_event_name(node_type: &str) -> Option<String> {
    if let Some(event) = node_type.strip_prefix("event::on_component::") {
        // An asset-owned event keeps its asset-qualified identity
        // (`animseq::<sequence-id>.<notify-id>`, `montage::<id>.<item>`, an input
        // action's `inputaction::...`) while using the established
        // component-reference subscription path. The component prefix names
        // the SceneDB source reference; it is not part of the event name. What
        // makes an event asset-owned is its namespace, not the class or the
        // asset kind, so any plugin's asset events work and graphs saved
        // under a component's former class (`SkeletalMeshComponent`) still do.
        if let Some((_, event_name)) = event.split_once('.') {
            if is_asset_owned_event(event_name) {
                return Some(event_name.to_owned());
            }
        }
        return Some(event.to_owned());
    }
    // Saved graphs exist with several historical spellings, including
    // `event:on_component:Class:event`, `event:on_component::Class.event`,
    // and `event:on_component::Class::event`. Normalize at the compiler
    // boundary so these nodes enter the same typed event-registration path
    // as current `event::on_component::Class.event` nodes.
    let legacy = node_type.strip_prefix("event:on_component")?;
    let legacy = legacy.trim_start_matches([':', '.']);
    let (component, event) = legacy
        .rsplit_once("::")
        .or_else(|| legacy.rsplit_once(':'))
        .or_else(|| legacy.rsplit_once('.'))?;
    let component = component.trim_matches([':', '.']);
    let event = event.trim_matches([':', '.']);
    (!component.is_empty() && !event.is_empty()).then(|| format!("{component}.{event}"))
}

/// Collect a concrete type and any type nested inside it. Generic templates
/// such as `array_push<T>(list<T>, T)` can be inferred from either pin.
fn collect_script_types(ty: &Type, out: &mut Vec<Type>) {
    out.push(ty.clone());
    match ty {
        Type::List(element) => collect_script_types(element, out),
        Type::Map(key, value) => {
            collect_script_types(key, out);
            collect_script_types(value, out);
        }
        Type::Tuple(items) => items
            .iter()
            .for_each(|item| collect_script_types(item, out)),
        _ => {}
    }
}

enum Case<'p> {
    /// A boolean input pin.
    Pin(&'p str),
    Eq(Reg, Constant),
    Lt(Reg, Constant),
    Contains(Reg, Reg),
}

/// An identifier-safe version of an event name.
fn sanitize(name: &str) -> String {
    name.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect()
}

/// The type a pin is declared with, unless it takes any (`?`, or a generic's
/// single letter).
fn declared_type(pins: &[graphy::PinInstance], id: &str) -> Option<String> {
    let pin = pins.iter().find(|p| p.id == id)?;
    let DataType::Data(info) = &pin.pin.data_type else {
        return None;
    };
    let name = info.type_string.trim();
    let wildcard =
        matches!(name, "?" | "_") || (name.len() == 1 && name.starts_with(char::is_uppercase));
    (!wildcard).then(|| name.to_owned())
}

fn data_inputs(node: &NodeInstance) -> Vec<String> {
    node.inputs
        .iter()
        .filter(|p| !matches!(p.pin.data_type, DataType::Exec))
        .map(|p| p.id.clone())
        .collect()
}

fn data_outputs(node: &NodeInstance) -> Vec<String> {
    node.outputs
        .iter()
        .filter(|p| !matches!(p.pin.data_type, DataType::Exec))
        .map(|p| p.id.clone())
        .collect()
}

fn node_has_exec_input(node: &NodeInstance) -> bool {
    node.inputs
        .iter()
        .any(|p| matches!(p.pin.data_type, DataType::Exec))
}

/// A literal for type `ty` from an editor property. `Ok(None)`: use the
/// type's default.
fn constant(json: &Json, ty: &Type) -> Result<Option<Constant>, String> {
    let bad = || format!("`{json}` is not a valid {ty}");
    Ok(Some(match ty {
        Type::Bool => match json {
            Json::Bool(b) => Constant::Bool(*b),
            Json::String(s) => Constant::Bool(s.trim().parse().map_err(|_| bad())?),
            _ => return Err(bad()),
        },
        Type::Int => match json {
            Json::Number(n) => Constant::Int(
                n.as_i64()
                    .or_else(|| n.as_f64().map(|f| f as i64))
                    .ok_or_else(bad)?,
            ),
            Json::String(s) if s.trim().is_empty() => return Ok(None),
            Json::String(s) => Constant::Int(s.trim().parse().map_err(|_| bad())?),
            _ => return Err(bad()),
        },
        Type::Float => match json {
            Json::Number(n) => Constant::Float(n.as_f64().ok_or_else(bad)?),
            Json::String(s) if s.trim().is_empty() => return Ok(None),
            Json::String(s) => Constant::Float(s.trim().parse().map_err(|_| bad())?),
            _ => return Err(bad()),
        },
        Type::Str => match json {
            Json::String(s) => Constant::Str(s.clone()),
            other => Constant::Str(other.to_string()),
        },
        // A value type's literal, e.g. a Vec3 default typed into the node.
        // The editor may store it as an array, an object keyed by component
        // name, or text like `(0, 1, 0)`; all become the array form the type
        // registers a decoder for, checked now so a bad value points at the
        // node instead of failing at link time.
        Type::Object(name) => {
            let Some(components) = object_components(json).map_err(|_| bad())? else {
                return Ok(None);
            };
            let text = Json::Array(components.into_iter().map(Json::from).collect()).to_string();
            TypeRegistry::global()
                .decode_value(name, &text)
                .map_err(|e| format!("`{json}` is not a valid {ty}: {e}"))?;
            Constant::Value {
                ty: name.clone(),
                json: text,
            }
        }
        // References have no literals; they start at their default and are
        // set through wires.
        _ => return Ok(None),
    }))
}

/// The numeric components of a value-type literal typed into the editor:
/// `[x, y, z]`, `{"x": .., "y": .., "z": ..}`, or text such as `(0, 1, 0)`.
/// `Ok(None)` for empty text (use the default); `Err` for anything else.
fn object_components(json: &Json) -> Result<Option<Vec<f64>>, ()> {
    let number = |v: &Json| match v {
        Json::Number(n) => n.as_f64(),
        Json::String(s) => s.trim().parse().ok(),
        _ => None,
    };
    let components = match json {
        Json::Array(items) => items.iter().map(number).collect::<Option<Vec<_>>>(),
        Json::Object(map) => ["x", "y", "z", "w"]
            .into_iter()
            .map_while(|k| map.get(k))
            .map(number)
            .collect::<Option<Vec<_>>>()
            .filter(|c| c.len() == map.len()),
        Json::String(s) if s.trim().is_empty() => return Ok(None),
        Json::String(s) => s
            .trim()
            .trim_matches(|c| matches!(c, '(' | ')' | '[' | ']'))
            .split(',')
            .map(|part| part.trim().parse().ok())
            .collect::<Option<Vec<_>>>(),
        _ => None,
    };
    components
        .filter(|c| c.iter().all(|v| v.is_finite()))
        .map(Some)
        .ok_or(())
}
