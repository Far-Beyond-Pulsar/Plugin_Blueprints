//! Engine events in the Blueprint editor (Pulsar-Native#924).
//!
//! The palette offers, for every event a class can see, an "On <Event>"
//! entry point and "Send <Event> to", "Broadcast <Event>" and "Send <Event>
//! to Class" calls, grouped under `Events/<category>`:
//!
//! - the engine's built-in events (`pulsar_events::builtin`: lifecycle,
//!   world, input, physics, gameplay);
//! - the custom events of **other** classes in the project, read from their
//!   compiled modules (the project's module store, `pulsar_class::modules`);
//! - this class's own custom events (its event definitions), declared as
//!   `<Class>.<Event>` when it compiles.
//!
//! Node shapes come from `blueprint_compiler::palette::event_nodes`, which
//! is what the compiler reads back.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use blueprint_compiler::palette::{event_nodes, EventNode, PaletteEvent};
use plugin_editor_api::pulsar_events::gamma::{EventDescriptor, FieldType};
use pulsar_script_vm::{EventField, EventSignature, Module, Type};

use crate::core::definitions::{NodeDefinition, PinDefinition};
use crate::core::types::{PinDataType, PinType};

#[cfg(test)]
thread_local! {
    /// How many descriptors this thread has converted ([`signature_of`]).
    pub(super) static CONVERSIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// A filter for the descriptors whose script name (`namespace::name`) is in
/// `used`, deciding without converting them.
pub(super) fn used_events(used: &HashSet<String>) -> impl FnMut(&EventDescriptor) -> bool + '_ {
    let mut name = String::new();
    move |descriptor| {
        name.clear();
        if let Some(namespace) = &descriptor.namespace {
            name.push_str(namespace);
            name.push_str("::");
        }
        name.push_str(&descriptor.name);
        used.contains(&name)
    }
}

/// A script's view of an engine descriptor (`u64` fields are entities).
/// `None` for events with fields scripts cannot hold (raw bytes).
pub fn signature_of(descriptor: &EventDescriptor) -> Option<EventSignature> {
    #[cfg(test)]
    CONVERSIONS.with(|count| count.set(count.get() + 1));
    let fields = descriptor
        .fields
        .iter()
        .map(|(name, ty)| {
            let ty = match ty {
                FieldType::Bool => Type::Bool,
                FieldType::I64 => Type::Int,
                FieldType::F64 => Type::Float,
                FieldType::Str => Type::Str,
                FieldType::U64 => Type::Entity,
                FieldType::Bytes => return None,
            };
            Some(EventField::new(name.clone(), ty))
        })
        .collect::<Option<Vec<_>>>()?;
    Some(EventSignature {
        id: descriptor.id,
        name: descriptor.namespace.as_ref().map_or_else(
            || descriptor.name.clone(),
            |ns| format!("{ns}::{}", descriptor.name),
        ),
        fields,
    })
}

/// The engine's built-in events. Those only a contact producer raises are
/// offered while an enabled plugin produces them.
pub fn builtin_events() -> Vec<PaletteEvent> {
    let contacts = engine_backend::scene::game_hooks::contacts_produced();
    plugin_editor_api::pulsar_events::builtin::builtin_events()
        .into_iter()
        .filter(|(descriptor, _)| {
            contacts
                || !plugin_editor_api::pulsar_events::contacts::EVENT_NAMES
                    .contains(&descriptor.name.as_str())
        })
        .filter_map(|(descriptor, category)| {
            Some(PaletteEvent {
                signature: signature_of(&descriptor)?,
                category: category.to_string(),
                declared_here: false,
            })
        })
        .collect()
}

/// Custom events declared by the compiled modules of every class in the
/// project except `current` (the class being edited).
pub fn project_events(class_path: Option<&Path>) -> Vec<PaletteEvent> {
    let Some(class_path) = class_path else {
        return Vec::new();
    };
    let current = crate::features::class_dirs::class_name_of(class_path);
    let classes: Vec<PathBuf> = crate::features::class_dirs::sibling_class_dirs(class_path);
    let mut events = Vec::new();
    for class in classes {
        let name = crate::features::class_dirs::class_name_of(&class).unwrap_or_default();
        if Some(&name) == current.as_ref() {
            continue;
        }
        let Some((entry, store)) = crate::features::class_dirs::class_and_store(&class) else {
            continue;
        };
        let module = store.module_path(&entry.id);
        let Ok(json) = engine_fs::virtual_fs::read_to_string(&module) else {
            continue;
        };
        let Ok(module) = Module::from_json(&json) else {
            tracing::debug!("unreadable script module {}", module.display());
            continue;
        };
        for signature in blueprint_compiler::declared_events(&module) {
            events.push(PaletteEvent {
                signature,
                category: format!("Custom/{name}"),
                declared_here: false,
            });
        }
    }
    events
}

// ---- input action events -----------------------------------------------------

/// The phases of an input action, each raising `input::<Action>.<phase>`.
const INPUT_PHASES: [&str; 5] = ["started", "ongoing", "triggered", "completed", "canceled"];

/// The fields every input action event carries (`entity` is the object the
/// mapping is attached to; the rest describe the value).
const INPUT_FIELDS: [&str; 7] = ["entity", "value", "x", "y", "z", "elapsed", "triggered_for"];

/// The name an action's events go by: its `identifier`, else its file name
/// made into one. Mirrors `input_plugin::model::action::to_identifier`; this
/// editor pins the engine by revision, so it reads the `.inputaction` files
/// instead of linking the plugin.
fn input_action_name(identifier: &str, file_stem: &str) -> String {
    let identifier = identifier.trim();
    if !identifier.is_empty() {
        return identifier.to_owned();
    }
    let mut out = String::new();
    let mut upper_next = true;
    for c in file_stem.trim().chars() {
        if c.is_ascii_alphanumeric() || c == '_' {
            out.push(if upper_next {
                c.to_ascii_uppercase()
            } else {
                c
            });
            upper_next = false;
        } else {
            upper_next = true;
        }
    }
    if out.is_empty() || out.starts_with(|c: char| c.is_ascii_digit()) {
        out.insert(0, '_');
    }
    out
}

/// The events of the input actions in the project at `root`, as the input
/// runtime registers them: five per action, in the `input` namespace.
fn read_input_events(root: &Path) -> Vec<EventDescriptor> {
    let mut names: Vec<String> = engine_fs::virtual_fs::find_by_extension(root, "inputaction")
        .iter()
        .filter_map(|path| {
            let text = engine_fs::virtual_fs::read_file(path).ok()?;
            let asset: serde_json::Value = serde_json::from_slice(&text).ok()?;
            let identifier = asset
                .get("identifier")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let stem = path.file_stem()?.to_str()?;
            Some(input_action_name(identifier, stem))
        })
        .collect();
    names.sort();
    names.dedup();
    names
        .iter()
        .flat_map(|name| INPUT_PHASES.map(|phase| format!("{name}.{phase}")))
        .filter_map(|event| {
            EventDescriptor::dynamic_in(
                "input",
                event,
                INPUT_FIELDS.map(|field| {
                    let ty = if field == "entity" {
                        FieldType::U64
                    } else {
                        FieldType::F64
                    };
                    (field, ty)
                }),
            )
            .ok()
        })
        .collect()
}

/// How long a read of the project's input actions is reused: the palette and
/// every compile ask, and the project is not walked each time.
const INPUT_CACHE: std::time::Duration = std::time::Duration::from_secs(3);

/// Input action events of the project the class at `class_path` belongs to,
/// one "On" node per phase of every action: a character Blueprint handles
/// `input::Move.triggered` here, with `Self` scope (the first field is
/// `entity`, so that is the node's default), and hears only its own player.
/// The mapping that raises them is the one the level's player controller
/// brings to the character at possession. "Send"/"Broadcast" nodes are not
/// offered: input events are the runtime's to raise.
pub fn input_events(class_path: Option<&Path>) -> Vec<PaletteEvent> {
    input_palette_events(&input_descriptors(class_path))
}

fn input_palette_events<'a>(
    descriptors: impl IntoIterator<Item = &'a EventDescriptor>,
) -> Vec<PaletteEvent> {
    descriptors
        .into_iter()
        .filter_map(|descriptor| {
            let action = descriptor.name.split('.').next().unwrap_or_default();
            Some(PaletteEvent {
                signature: signature_of(descriptor)?,
                category: format!("Input/{action}"),
                declared_here: false,
            })
        })
        .collect()
}

/// The descriptors of [`input_events`], not yet converted.
fn input_descriptors(class_path: Option<&Path>) -> Vec<EventDescriptor> {
    use std::sync::Mutex;
    use std::time::Instant;
    static CACHE: Mutex<Option<(PathBuf, Instant, Vec<EventDescriptor>)>> = Mutex::new(None);

    let Some(root) = class_path.and_then(crate::features::class_dirs::project_root_of) else {
        return Vec::new();
    };
    let mut cache = CACHE.lock().unwrap_or_else(|p| p.into_inner());
    match cache.as_ref() {
        Some((cached, at, found)) if *cached == root && at.elapsed() < INPUT_CACHE => found.clone(),
        _ => {
            let found = read_input_events(&root);
            *cache = Some((root, Instant::now(), found.clone()));
            found
        }
    }
}

/// This class's own custom events, as the compiler will declare them.
pub fn local_events(
    class_name: &str,
    defs: &[crate::core::graph::EventDefinition],
) -> Vec<PaletteEvent> {
    defs.iter()
        .filter(|d| !d.name.trim().is_empty())
        .filter_map(|d| {
            let fields = d
                .fields
                .iter()
                .map(|f| {
                    Some(EventField::new(
                        f.name.clone(),
                        blueprint_compiler::script_type(&f.type_name)?,
                    ))
                })
                .collect::<Option<Vec<_>>>()?;
            Some(PaletteEvent {
                signature: EventSignature {
                    id: 0,
                    name: blueprint_compiler::qualified_event_name(class_name, &d.name),
                    fields,
                },
                category: format!("Custom/{class_name}"),
                declared_here: true,
            })
        })
        .collect()
}

/// The editor's event definitions as compiler input.
pub fn event_sources(
    defs: &[crate::core::graph::EventDefinition],
) -> Vec<blueprint_compiler::EventSource> {
    defs.iter()
        .map(|d| blueprint_compiler::EventSource {
            uid: d.uid.clone(),
            name: d.name.clone(),
            fields: d
                .fields
                .iter()
                .map(|f| (f.name.clone(), f.type_name.clone()))
                .collect(),
            runs_on: crate::features::compilation::compiler::runs_on(d.runs_on),
            unreliable: d.unreliable,
        })
        .collect()
}

pub(super) fn pin(id: &str, ty: &str, pin_type: PinType) -> PinDefinition {
    PinDefinition {
        id: id.to_string(),
        name: id.to_string(),
        data_type: PinDataType::from_type_str(
            graphy_blueprint::DataType::from_type_str(ty).to_string(),
        ),
        pin_type,
    }
}

/// A palette definition for one event node.
pub fn node_definition(node: &EventNode) -> NodeDefinition {
    let mut inputs = Vec::new();
    let mut outputs = Vec::new();
    if node.is_event {
        outputs.push(pin("Body", "execution", PinType::Output));
    } else {
        inputs.push(pin("exec", "execution", PinType::Input));
        outputs.push(pin("exec_out", "execution", PinType::Output));
    }
    inputs.extend(
        node.inputs
            .iter()
            .map(|(id, ty)| pin(id, ty, PinType::Input)),
    );
    outputs.extend(
        node.outputs
            .iter()
            .map(|(id, ty)| pin(id, ty, PinType::Output)),
    );
    NodeDefinition {
        id: node.node_type.clone(),
        name: node.name.clone(),
        icon: if node.is_event { "📡" } else { "📨" }.to_string(),
        description: format!("{} ({})", node.name, node.category),
        documentation: node.doc.clone(),
        inputs,
        outputs,
        properties: node.properties.iter().cloned().collect(),
        color: Some(if node.is_event { "#C0392B" } else { "#00A8E8" }.to_string()),
        is_event: node.is_event,
    }
}

/// The event nodes known without reading anything: the engine's built-in
/// events and this class's own. The palette lists these at once.
pub fn event_node_definitions_fast(
    class_name: &str,
    defs: &[crate::core::graph::EventDefinition],
) -> Vec<(String, NodeDefinition)> {
    let mut events = builtin_events();
    events.extend(local_events(class_name, defs));
    event_nodes(&events)
        .iter()
        .map(|node| (node.category.clone(), node_definition(node)))
        .collect()
}

/// The event nodes that need files read or assets scanned: other classes'
/// events (their compiled modules), the project's input actions, and what the
/// class's components get from the assets they name. The palette loads these
/// in the background (`palette_catalog::BlueprintEditorPanel::refresh_catalog`)
/// and adds them when they are ready.
pub fn event_node_definitions_slow(
    class_path: Option<&Path>,
    asset_events: &[engine_backend::AssetEvents],
) -> Vec<(String, NodeDefinition)> {
    let mut definitions = event_nodes(&project_events(class_path))
        .iter()
        .map(|node| (node.category.clone(), node_definition(node)))
        .collect::<Vec<_>>();
    // Input actions: entry points only, and not those a family node of the
    // class already offers (its player input component's actions). They stay
    // in `known_event_signatures_with_components_and_assets`, so graphs that use them still compile.
    let in_families = super::asset_events::family_event_names(asset_events);
    let flat_inputs: Vec<_> = input_events(class_path)
        .into_iter()
        .filter(|event| !in_families.contains(&event.signature.name))
        .collect();
    definitions.extend(
        event_nodes(&flat_inputs)
            .iter()
            .filter(|node| node.is_event)
            .map(|node| (node.category.clone(), node_definition(node))),
    );
    definitions.extend(super::asset_events::node_definitions(asset_events));
    definitions.extend(super::asset_events::family_node_definitions(asset_events));
    definitions.extend(super::asset_events::call_node_definitions(
        asset_events,
        crate::features::compilation::compiler::script_natives(),
    ));
    definitions
}

/// What the compiler checks event nodes against: the built-in and the other
/// classes' events, the host's typed component events (`component_events`; the
/// host's snapshot is authoritative across editor DLL boundaries) and the
/// events the class's components get from the assets they name
/// (`asset_events`: of the in-memory prefab while its inspector has unsaved
/// edits, of the saved one in a project compile).
///
/// Of the input actions' and the assets' events (five per action) only those
/// the nodes of `graph` name are resolved.
pub fn known_event_signatures_with_components_and_assets(
    class_path: Option<&Path>,
    component_events: &[plugin_editor_api::ComponentEventMetadata],
    asset_events: &[engine_backend::AssetEvents],
    graph: &graphy::GraphDescription,
) -> Vec<EventSignature> {
    let used = blueprint_compiler::referenced_events(graph);
    let inputs = input_descriptors(class_path);
    let mut is_used = used_events(&used);
    let mut signatures = builtin_events()
        .into_iter()
        .chain(project_events(class_path))
        .chain(input_palette_events(
            inputs.iter().filter(|descriptor| is_used(*descriptor)),
        ))
        .chain(super::asset_events::palette_events_where(
            asset_events,
            used_events(&used),
        ))
        .map(|event| event.signature)
        .collect::<Vec<_>>();
    signatures.extend(component_event_signatures(component_events));
    signatures
}

/// Build typed Blueprint entry points for host-owned component events. The
/// entry point subscribes to the component on the script instance's root
/// entity and exposes the declaration's original typed fields as outputs.
pub fn component_event_node_definitions(
    events: &[plugin_editor_api::ComponentEventMetadata],
) -> Vec<(String, NodeDefinition)> {
    let mut nodes = Vec::with_capacity(events.len());
    let mut plain = Vec::new();
    for event in events {
        // A plain name is a plugin's event of no one component instance: it
        // is subscribed and sent like a built-in one.
        let Some((owner, member)) = event.event.name.split_once('.') else {
            plain.push(PaletteEvent {
                signature: EventSignature::from(&event.event),
                category: "Gameplay".to_owned(),
                declared_here: false,
            });
            continue;
        };
        if owner != event.component_class {
            tracing::warn!(
                event = %event.event.name,
                registered_component = %event.component_class,
                event_component = owner,
                "component event owner does not match its stable name"
            );
            continue;
        }

        let title = component_event_title(&event.component_class, member);
        let mut outputs = vec![pin("Body", "execution", PinType::Output)];
        outputs.extend(event.event.fields.iter().map(|field| {
            pin(
                &field.name,
                &blueprint_compiler::palette::pin_type_name(&field.ty),
                PinType::Output,
            )
        }));

        nodes.push((
            format!("Events/Components/{}", event.component_class),
            NodeDefinition {
                id: format!("event::on_component::{}", event.event.name),
                name: title.clone(),
                icon: "📡".to_string(),
                description: format!("{title} — subscribe to `{}` on this entity's component", event.event.name),
                documentation: format!(
                    "Runs when `{}` is emitted by this entity's `{}` component. The component reference is resolved from the owning entity at runtime.",
                    event.event.name, event.component_class
                ),
                inputs: Vec::new(),
                outputs,
                properties: std::collections::HashMap::from([(
                    "component_type".to_owned(),
                    event.component_class.clone(),
                )]),
                color: Some("#C0392B".to_string()),
                is_event: true,
            },
        ));
    }
    nodes.extend(
        event_nodes(&plain)
            .iter()
            .map(|node| (node.category.clone(), node_definition(node))),
    );
    nodes.sort_by(|a, b| (&a.0, &a.1.name).cmp(&(&b.0, &b.1.name)));
    nodes
}

/// Preserve local field types, including structured `Type::Object` values;
/// Gamma's `Bytes` descriptor does not contain enough information to rebuild
/// those Blueprint pins.
pub fn component_event_signatures(
    events: &[plugin_editor_api::ComponentEventMetadata],
) -> Vec<EventSignature> {
    events
        .iter()
        .map(|event| EventSignature::from(&event.event))
        .collect()
}

/// Title and whether it is an entry point, for an `event::<kind>::<name>`
/// node loaded from a file.
pub fn describe_node_type(node_type: &str) -> Option<(String, bool)> {
    if let Some(event_name) = node_type.strip_prefix("event::on_component::") {
        let (component, member) = event_name.split_once('.')?;
        // An asset-owned event is namespaced (`montage::<id>.hit`): the source
        // that owns the namespace may title it, whichever component class a
        // graph saved it under.
        if blueprint_compiler::is_asset_owned_event(member) {
            if let Some(title) = engine_backend::node_title(member) {
                return Some((title, true));
            }
        }
        return Some((component_event_title(component, member), true));
    }
    // Keep legacy serialized component event node IDs readable. Versions in
    // the wild used either a colon or a dot between component and event names.
    if let Some(legacy) = node_type.strip_prefix("event:on_component:") {
        let legacy = legacy.trim_start_matches(':');
        let (component, member) = legacy.split_once(':').or_else(|| legacy.split_once('.'))?;
        if component.is_empty() || member.is_empty() {
            return None;
        }
        return Some((component_event_title(component, member), true));
    }
    let rest = node_type.strip_prefix("event::")?;
    let (kind, name) = rest.split_once("::")?;
    // `CoinGameMode.collect`: the event, and the class that declares it. Only a
    // send to a class shows the class: it has no reference pin that does.
    let (owner, event) = name.rsplit_once('.').unwrap_or(("", name));
    Some(match kind {
        "on" => (format!("On {event}"), true),
        "send" => (format!("Send {event} to"), false),
        "broadcast" => (format!("Broadcast {event}"), false),
        "to_class" if owner.is_empty() => (format!("Send {event} to Class"), false),
        "to_class" => (format!("Send {event} to {}", short_name(owner)), false),
        _ => return None,
    })
}

/// A component event's title: the event, and the component's name without its
/// namespace (an entry point has no reference pin to say which component).
fn component_event_title(component: &str, member: &str) -> String {
    format!("On {} ({})", title_case(member), short_name(component))
}

/// `physics::ColliderComponent` as `ColliderComponent`.
fn short_name(path: &str) -> &str {
    path.rsplit("::").next().unwrap_or(path)
}

fn title_case(snake: &str) -> String {
    snake
        .split('_')
        .filter(|word| !word.is_empty())
        .map(|word| {
            let mut chars = word.chars();
            chars.next().map_or_else(String::new, |first| {
                first.to_uppercase().chain(chars).collect()
            })
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod plugin_event_tests {
    use super::*;

    #[test]
    fn a_components_plain_event_is_offered_like_a_built_in_one() {
        let nodes =
            component_event_node_definitions(&[plugin_editor_api::ComponentEventMetadata {
                component_class: "HealthComponent".into(),
                event: pulsar_script_vm::EventDecl {
                    name: "Died".into(),
                    fields: vec![EventField::new("entity", Type::Entity)],
                },
            }]);
        let on = nodes
            .iter()
            .find(|(_, node)| node.id == "event::on::Died")
            .expect("an On node");
        assert_eq!(on.0, "Events/Gameplay");
        assert_eq!(
            on.1.properties.get("scope").map(String::as_str),
            Some("self")
        );
        assert!(nodes.iter().any(|(_, n)| n.id == "event::broadcast::Died"));
    }
}
