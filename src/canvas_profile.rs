//! Blueprint's `graphy-gpui` profile: what the shared canvas needs to know
//! about Blueprint that is not generic graph editing.
//!
//! The node catalogue, pin colours (reflection-backed), type compatibility,
//! reroute type inference, subgraph navigation and node menus live here. The
//! canvas owns the document, layout, drawing, hit-testing and input; this
//! profile only answers questions about *Blueprint* meaning.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, RwLock};

use graphy::{
    Compatibility, DataType, GraphDescription, NodeInstance, Pin, PinInstance, PinType, Position,
    TypeResolver,
};
use graphy_blueprint::{LibraryManager, SubGraph};
use graphy_gpui::{
    Action, CatalogEntry, GraphProfile, MacroTarget, MenuItem, MenuTarget, PinUpdate,
};
use graphy_render::geom::{parse_hex, rgba};
use graphy_render::presenter::{
    category_accent, CommentPresentation, NodePresentation, PinShape, PinStyle, Presenter,
    WireStyle,
};
use graphy_render::WireRouting;
use graphy_render::{NodeShape, PinSide};

use crate::core::definitions::{NodeDefinition, NodeDefinitions};
use crate::core::subgraph_ref::SubGraphReference;
use crate::core::types::PinDataType;
use crate::features::variables::nodes as variable_nodes;

/// Menu item ids this profile adds.
pub const MENU_OPEN_GRAPH: &str = "blueprint.open_graph";
pub const MENU_BREAKPOINT: &str = "blueprint.breakpoint";
pub const MENU_COLLAPSE: &str = "blueprint.collapse";
/// Followed by the choice to point an orphaned event node at.
pub const MENU_RETARGET: &str = "blueprint.retarget:";
/// Catalogue entry that creates a custom event instead of a node; the editor
/// handles it when it is picked.
pub const ADD_CUSTOM_EVENT: &str = "__add_custom_event__";

/// What the profile reads from the editor that owns the asset: subgraph
/// definitions (for call-node titles), the library, custom event names and the
/// nodes currently executing. The editor writes it; the profile reads it.
#[derive(Default)]
pub struct ProfileData {
    pub subgraphs: Vec<SubGraph>,
    pub library: LibraryManager,
    /// Custom event uid -> display name.
    pub event_names: HashMap<String, String>,
    pub running: HashSet<String>,
    /// Draw wires as right-angle (circuit-style) routes.
    pub angular_wires: bool,
    /// Picker entries that depend on the open asset (local macros, custom event
    /// dispatch, engine and component events); the editor refreshes them when
    /// those change.
    pub extra_catalog: Vec<CatalogEntry>,
    /// The node definitions behind [`Self::extra_catalog`]'s event entries,
    /// by node type. The static node library has no class-specific events
    /// (a trait's methods, this class's own, other classes'), so
    /// [`BlueprintProfile::create_node`] creates them from here. Entries and
    /// definitions are published together.
    pub extra_definitions: HashMap<String, NodeDefinition>,
    /// The slow part of the catalogue (other classes' events, input actions, the
    /// components' asset events) loads in the background: whether it is still
    /// coming, which refresh it is for (a stale result is dropped), and what the
    /// last one found (kept until the next arrives, so the palette does not
    /// empty while it reloads).
    pub catalog_loading: bool,
    pub catalog_generation: u64,
    pub slow_catalog: Vec<CatalogEntry>,
    pub slow_definitions: HashMap<String, NodeDefinition>,
    /// The parametric events the open class's components offer, by family id.
    /// A family node's pins and compile snapshot follow its parameters through
    /// [`BlueprintProfile`]'s `pin_commands`.
    pub event_families: HashMap<String, engine_backend::EventFamily>,
    /// Whether [`Self::event_families`] has been read for a class: until then
    /// no family node is judged orphaned.
    pub families_loaded: bool,
    /// The class [`Self::event_families`] was read for.
    pub class_dir: Option<std::path::PathBuf>,
    /// Bumped whenever [`Self::extra_catalog`] is replaced.
    pub catalog_version: u64,
    /// The class's variables, which the picker offers get and set nodes of.
    /// `None` until the class is read: until then no variable node is judged
    /// orphaned.
    pub variables: Option<variable_nodes::PublishedVariables>,
}

pub type SharedProfileData = Arc<RwLock<ProfileData>>;

/// What the family node `node` lost, once the class's families are known.
fn orphan_of(
    data: &SharedProfileData,
    node: &NodeInstance,
) -> Option<crate::features::events::retarget::Orphan> {
    let data = data.read().unwrap_or_else(|e| e.into_inner());
    if !data.families_loaded {
        return None;
    }
    crate::features::events::retarget::orphan(node, &data.event_families)
}

/// Whether `node` sends a deleted event, once the class has been read.
fn sends_lost_event(data: &SharedProfileData, node: &NodeInstance) -> bool {
    let data = data.read().unwrap_or_else(|e| e.into_inner());
    if !data.families_loaded {
        return false;
    }
    let class = data
        .class_dir
        .as_deref()
        .and_then(crate::features::class_dirs::class_name_of)
        .unwrap_or_default();
    crate::features::events::follow::sends_a_lost_event(&node.node_type, &data.event_names, &class)
}

/// The look of a node whose event is gone.
fn mark_event_gone(p: &mut NodePresentation) {
    p.accent = rgba(0xf5, 0x9e, 0x0b, 1.0);
    p.icon = Some('⚠');
    p.subtitle = Some(rust_i18n::t!("Blueprint.Event.GoneSubtitle").to_string());
    p.min_width = 240.0;
}

/// Blueprint's pin type judgement, on the canvas document's pin types.
#[derive(Clone, Copy, Debug, Default)]
pub struct BlueprintResolver;

impl TypeResolver for BlueprintResolver {
    fn compatibility(&self, from: &DataType, to: &DataType) -> Compatibility {
        match (from, to) {
            (DataType::Exec, DataType::Exec) => Compatibility::Exact,
            (DataType::Exec, _) | (_, DataType::Exec) => {
                Compatibility::Incompatible(rust_i18n::t!("Blueprint.Graph.ExecOnly").to_string())
            }
            (DataType::Data(a), DataType::Data(b)) => {
                let (a, b) = (
                    PinDataType::from_type_str(a.type_string.clone()),
                    PinDataType::from_type_str(b.type_string.clone()),
                );
                if a.is_wildcard() || b.is_wildcard() {
                    Compatibility::Wildcard
                } else if a.is_compatible_with(&b) {
                    Compatibility::Exact
                } else {
                    Compatibility::Incompatible(
                        rust_i18n::t!(
                            "Blueprint.Graph.CannotConnect",
                            from = a.type_name,
                            to = b.type_name
                        )
                        .to_string(),
                    )
                }
            }
        }
    }
}

/// Presentation of Blueprint nodes and pins.
pub struct BlueprintPresenter {
    definitions: &'static NodeDefinitions,
    data: SharedProfileData,
}

fn title_case(s: &str) -> String {
    s.replace('-', " ")
        .split_whitespace()
        .map(|w| {
            let mut c = w.chars();
            match c.next() {
                None => String::new(),
                Some(f) => f.to_uppercase().to_string() + c.as_str(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

impl BlueprintPresenter {
    fn definition(&self, node_type: &str) -> Option<&'static NodeDefinition> {
        self.definitions.get_node_definition(node_type)
    }

    /// Title of a macro/collapsed call node.
    fn subgraph_title(&self, node_type: &str) -> Option<String> {
        let data = self.data.read().unwrap_or_else(|e| e.into_inner());
        let reference = SubGraphReference::decode(node_type, &data.subgraphs)?;
        let name = data
            .subgraphs
            .iter()
            .find(|m| m.id == reference.id && m.kind == reference.kind)
            .or_else(|| {
                data.library
                    .get_subgraph(&reference.id)
                    .filter(|s| s.kind == reference.kind)
            })
            .map(|m| m.name.clone())
            .unwrap_or_else(|| title_case(&reference.id));
        Some(name)
    }

    fn event_title(&self, uid: &str) -> String {
        let data = self.data.read().unwrap_or_else(|e| e.into_inner());
        data.event_names
            .get(uid)
            .cloned()
            .unwrap_or_else(|| title_case(uid))
    }
}

impl Presenter for BlueprintPresenter {
    fn pin_widget(
        &self,
        node: &NodeInstance,
        pin: &PinInstance,
        side: PinSide,
    ) -> Option<graphy_render::PinWidget> {
        if side != PinSide::Input {
            return None;
        }
        let editor_type = {
            let graphy::DataType::Data(info) = pin.data_type() else {
                return None;
            };
            let ty = PinDataType::from_type_str(info.type_string.clone());
            crate::ui_components::properties::pin_editor_type(&node.node_type, &pin.id, &ty)?
        };
        Some(graphy_render::PinWidget {
            text: ui_common::inspector::pin_value_label(node.properties.get(&pin.id), editor_type),
            width: 88.0,
        })
    }

    fn node(&self, node: &NodeInstance) -> NodePresentation {
        let ty = node.node_type.as_str();
        let mut p = if node.is_reroute() {
            let mut p = NodePresentation::card("", rgba(0x8b, 0x8b, 0x8b, 1.0));
            p.shape = NodeShape::Reroute;
            p
        } else if let Some(conversion) = ty
            .strip_prefix("conversion:")
            .and_then(|id| pulsar_reflection::CONVERSION_REGISTRY.get(id))
        {
            let mut p = NodePresentation::card(conversion.label, rgba(0x60, 0xa5, 0xfa, 1.0));
            p.shape = NodeShape::Pill;
            p
        } else if ty.starts_with("conversion:") {
            let mut p = NodePresentation::card("Conversion", rgba(0x60, 0xa5, 0xfa, 1.0));
            p.shape = NodeShape::Pill;
            p
        } else if ty == "macro_entry" || ty == "macro_exit" {
            let title = if ty == "macro_entry" {
                "Subgraph Entry"
            } else {
                "Subgraph Exit"
            };
            let mut p = NodePresentation::card(title, rgba(0x7c, 0x3a, 0xed, 1.0));
            p.icon = Some(if ty == "macro_entry" { '▶' } else { '◀' });
            p
        } else if let Some(title) = variable_nodes::title(node) {
            let accent = if ty.starts_with("set_") {
                rgba(0xe6, 0x7e, 0x22, 1.0)
            } else {
                rgba(0x2e, 0xcc, 0x71, 1.0)
            };
            let mut p = NodePresentation::card(title, accent);
            let data = self.data.read().unwrap_or_else(|e| e.into_inner());
            if variable_nodes::gone(&data, node).is_some() {
                p.accent = rgba(0xf5, 0x9e, 0x0b, 1.0);
                p.icon = Some('⚠');
                p.subtitle = Some(rust_i18n::t!("Blueprint.Orphan.VariableSubtitle").to_string());
                p.min_width = 240.0;
            }
            p
        } else if let Some(uid) = ty.strip_prefix("custom_event_dispatch:") {
            let mut p = NodePresentation::card(
                format!("Dispatch {}", self.event_title(uid)),
                rgba(0x00, 0xa8, 0xe8, 1.0),
            );
            p.icon = Some('📡');
            if sends_lost_event(&self.data, node) {
                // The uid says nothing, so the title names no event.
                p.title = "Dispatch".into();
                mark_event_gone(&mut p);
            }
            p
        } else if let Some(uid) = ty.strip_prefix("custom_event:") {
            let mut p = NodePresentation::card(
                format!("On {}", self.event_title(uid)),
                rgba(0xc0, 0x39, 0x2b, 1.0),
            );
            p.icon = Some('📡');
            p
        } else if crate::features::events::asset_events::family_of_node_type(ty).is_some() {
            // A parametric event (an input action): titled by what it is bound to
            // (`On Move`), which the node carries.
            let title = crate::features::events::asset_events::family_node_title(&node.properties);
            let mut p = NodePresentation::card(title, rgba(0xc0, 0x39, 0x2b, 1.0));
            p.icon = Some('📡');
            if let Some(orphan) = orphan_of(&self.data, node) {
                use crate::features::events::retarget::Gone;
                p.accent = rgba(0xf5, 0x9e, 0x0b, 1.0);
                p.icon = Some('⚠');
                p.subtitle = Some(match orphan.gone {
                    Gone::Action => rust_i18n::t!("Blueprint.Orphan.ActionSubtitle").to_string(),
                    Gone::Component => {
                        rust_i18n::t!("Blueprint.Orphan.ComponentSubtitle").to_string()
                    }
                });
                p.min_width = 240.0;
            }
            p
        } else if let Some(title) = self.subgraph_title(ty) {
            let mut p = NodePresentation::card(title, rgba(0x9b, 0x59, 0xb6, 1.0));
            p.icon = Some('📦');
            p
        } else if let Some((title, is_event)) =
            crate::features::events::engine_events::describe_node_type(ty)
        {
            let accent = if is_event {
                rgba(0xc0, 0x39, 0x2b, 1.0)
            } else {
                rgba(0x00, 0xa8, 0xe8, 1.0)
            };
            let mut p = NodePresentation::card(title, accent);
            p.icon = Some(if is_event { '📡' } else { '📨' });
            if sends_lost_event(&self.data, node) {
                mark_event_gone(&mut p);
            }
            p
        } else if ty.starts_with(blueprint_compiler::ASSET_CALL_PREFIX) {
            // Titled as the asset names it now; while that is not read, or is
            // no longer offered, as it was saved.
            let title = self
                .data
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .extra_definitions
                .get(ty)
                .map(|def| def.name.clone())
                .or_else(|| {
                    let saved = node.properties.get("title")?.as_str()?;
                    Some(saved.to_owned())
                })
                .unwrap_or_else(|| crate::core::definitions::uncatalogued_title(ty));
            let mut p = NodePresentation::card(title, rgba(0x34, 0x98, 0xdb, 1.0));
            p.icon = Some('▶');
            p
        } else if let Some(def) = self.definition(ty) {
            let accent = def
                .color
                .as_deref()
                .and_then(parse_hex)
                .or_else(|| {
                    self.definitions
                        .get_category_for_node(&def.id)
                        .and_then(|c| parse_hex(&c.color))
                })
                .unwrap_or_else(|| category_accent(&def.id));
            let mut p = NodePresentation::card(def.name.clone(), accent);
            p.icon = def.icon.chars().next();
            p
        } else {
            NodePresentation::card(
                crate::core::definitions::uncatalogued_title(ty),
                category_accent(ty),
            )
        };
        // A `__return__` output is drawn in the header instead of a body row.
        p.header_output = node.outputs.iter().position(|o| o.id == "__return__");
        p.active = self
            .data
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .running
            .contains(&node.id);
        p
    }

    fn wire(&self, conn: &graphy::Connection, from: &PinStyle) -> WireStyle {
        let angular = self
            .data
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .angular_wires;
        WireStyle {
            color: from.color,
            routing: if angular {
                WireRouting::Angular
            } else {
                WireRouting::Bezier
            },
            exec: conn.connection_type == graphy::ConnectionType::Execution,
        }
    }

    fn comment(&self, _index: usize, comment: &graphy::core::GraphComment) -> CommentPresentation {
        CommentPresentation {
            accent: comment.color,
        }
    }

    fn pin(&self, _node: &NodeInstance, pin: &PinInstance, _side: PinSide) -> PinStyle {
        match pin.data_type() {
            DataType::Exec => PinStyle {
                shape: PinShape::Arrow,
                ringed: false,
                color: rgba(0xe4, 0xe4, 0xe7, 1.0),
            },
            DataType::Data(info) => {
                let ty = PinDataType::from_type_str(info.type_string.clone());
                PinStyle {
                    shape: if ty.is_wildcard() {
                        PinShape::Diamond
                    } else {
                        PinShape::Circle
                    },
                    ringed: info.type_string.starts_with("Vec<")
                        || info.type_string.starts_with('['),
                    color: ty.display_color(),
                }
            }
        }
    }

    fn pin_label(&self, _node: &NodeInstance, pin: &PinInstance, _side: PinSide) -> String {
        pin.pin.name.clone()
    }
}

/// Blueprint's graph profile. Create one per open asset: the subgraph list and
/// the running-node set are shared with the editor that owns the asset.
pub struct BlueprintProfile {
    id: String,
    presenter: BlueprintPresenter,
    resolver: BlueprintResolver,
    /// The macro graph this profile serves; a macro cannot contain itself, so
    /// its own call node is left out of the picker.
    editing_macro: Option<String>,
}

impl BlueprintProfile {
    pub fn new(definitions: &'static NodeDefinitions, data: SharedProfileData) -> Self {
        Self {
            id: "blueprint".to_string(),
            presenter: BlueprintPresenter { definitions, data },
            resolver: BlueprintResolver,
            editing_macro: None,
        }
    }

    /// Version of the picker entries the editor published (see [`ProfileData`]).
    pub fn data_version(&self) -> u64 {
        self.presenter
            .data
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .catalog_version
    }

    /// Marks the macro graph this profile belongs to.
    pub fn editing_macro(mut self, id: Option<String>) -> Self {
        self.editing_macro = id;
        self
    }

    fn is_collapsed_node(&self, node: &NodeInstance) -> bool {
        let data = self
            .presenter
            .data
            .read()
            .unwrap_or_else(|e| e.into_inner());
        SubGraphReference::decode(&node.node_type, &data.subgraphs)
            .is_some_and(|r| r.kind == graphy_blueprint::SubGraphKind::Collapsed)
    }

    /// The profile for a Blueprint asset, over the Blueprint node catalogue.
    pub fn blueprint(data: SharedProfileData) -> Self {
        Self::new(NodeDefinitions::load(), data)
    }

    fn instantiate(&self, def: &NodeDefinition, id: &str, pos: Position) -> NodeInstance {
        let mut node = NodeInstance::new(id, def.id.as_str(), pos);
        let pin = |p: &crate::core::definitions::PinDefinition, kind: PinType| PinInstance {
            id: p.id.clone(),
            pin: Pin {
                id: p.id.clone(),
                name: p.name.clone(),
                data_type: if p.data_type.is_execution() {
                    DataType::Exec
                } else {
                    DataType::typed(p.data_type.type_name.clone())
                },
                pin_type: kind,
            },
        };
        node.inputs = def.inputs.iter().map(|p| pin(p, PinType::Input)).collect();
        node.outputs = def
            .outputs
            .iter()
            .map(|p| pin(p, PinType::Output))
            .collect();
        for (k, v) in &def.properties {
            node.set_property(
                k.clone(),
                blueprint_compiler::authored::property_value_from_raw(v),
            );
        }
        node
    }

    /// The type a reroute should have, from what it is connected to.
    fn inferred_reroute_type(graph: &GraphDescription, node: &str) -> Option<DataType> {
        for c in &graph.connections {
            if c.source_node == node {
                let pin = graph
                    .nodes
                    .get(&c.target_node)?
                    .inputs
                    .iter()
                    .find(|p| p.id == c.target_pin)?;
                return Some(pin.data_type().clone());
            }
            if c.target_node == node {
                let pin = graph
                    .nodes
                    .get(&c.source_node)?
                    .outputs
                    .iter()
                    .find(|p| p.id == c.source_pin)?;
                return Some(pin.data_type().clone());
            }
        }
        None
    }
}

impl GraphProfile for BlueprintProfile {
    fn id(&self) -> &str {
        &self.id
    }

    fn presenter(&self) -> &dyn Presenter {
        &self.presenter
    }

    fn type_resolver(&self) -> &dyn TypeResolver {
        &self.resolver
    }

    fn catalog_loading(&self) -> bool {
        self.presenter
            .data
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .catalog_loading
    }

    fn catalog_version(&self) -> u64 {
        self.presenter
            .data
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .catalog_version
    }

    fn catalog(&self) -> Vec<CatalogEntry> {
        let mut entries = Vec::new();
        for category in &self.presenter.definitions.categories {
            let color = parse_hex(&category.color);
            for n in &category.nodes {
                entries.push(CatalogEntry {
                    definition: n.id.clone(),
                    title: n.name.clone(),
                    category: category.name.clone(),
                    description: n.description.clone(),
                    icon: n.icon.clone(),
                    color,
                    inputs: Some(
                        n.inputs
                            .iter()
                            .map(|p| datatype_from_str(&p.data_type.to_string()))
                            .collect(),
                    ),
                    ..Default::default()
                });
            }
            if category.name == "Events" {
                entries.push(CatalogEntry {
                    definition: ADD_CUSTOM_EVENT.into(),
                    title: rust_i18n::t!("Blueprint.Menu.AddCustomEvent").to_string(),
                    category: category.name.clone(),
                    description: rust_i18n::t!("Blueprint.Menu.AddCustomEventDescription")
                        .to_string(),
                    icon: "📡".into(),
                    color,
                    inputs: Some(Vec::new()),
                    ..Default::default()
                });
            }
        }
        let data = self
            .presenter
            .data
            .read()
            .unwrap_or_else(|e| e.into_inner());
        let own = self.editing_macro.as_ref().map(|id| {
            SubGraphReference::new(id.clone(), graphy_blueprint::SubGraphKind::Macro).encode()
        });
        entries.extend(
            data.extra_catalog
                .iter()
                .filter(|e| own.as_deref() != Some(e.definition.as_str()))
                .cloned(),
        );
        // A variable's nodes stand in for library nodes of the same id, as the
        // compiler takes them.
        let variables = variable_nodes::entries(&data);
        entries.retain(|e| !variables.iter().any(|v| v.definition == e.definition));
        entries.extend(variables);
        show_categories(&mut entries);
        entries
    }

    fn create_node(&self, definition: &str, id: &str, pos: Position) -> Option<NodeInstance> {
        if let Some(conversion) = definition
            .strip_prefix("conversion:")
            .and_then(|c| pulsar_reflection::CONVERSION_REGISTRY.get(c))
        {
            let mut node = NodeInstance::new(id, definition, pos);
            node.inputs.push(PinInstance {
                id: "from".into(),
                pin: Pin {
                    id: "from".into(),
                    name: String::new(),
                    data_type: DataType::typed(conversion.source_type_name),
                    pin_type: PinType::Input,
                },
            });
            node.outputs.push(PinInstance {
                id: "into".into(),
                pin: Pin {
                    id: "into".into(),
                    name: String::new(),
                    data_type: DataType::typed(conversion.target_type_name),
                    pin_type: PinType::Output,
                },
            });
            node.set_property("conversion_id", conversion.id);
            return Some(node);
        }
        let variable = {
            let data = self
                .presenter
                .data
                .read()
                .unwrap_or_else(|e| e.into_inner());
            variable_nodes::definition(&data, definition)
        };
        if let Some(def) = variable {
            return Some(self.instantiate(&def, id, pos));
        }
        if let Some(def) = self.presenter.definitions.get_node_definition(definition) {
            return Some(self.instantiate(def, id, pos));
        }
        // Not in the static library: an event node the editor published with
        // its menu entry (a trait method, a class's custom event, ...).
        let def = self
            .presenter
            .data
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .extra_definitions
            .get(definition)
            .cloned()?;
        Some(self.instantiate(&def, id, pos))
    }

    fn create_reroute(&self, id: &str, pos: Position, data_type: &DataType) -> NodeInstance {
        let mut n = NodeInstance::new(id, "reroute", pos);
        for (pin, kind) in [("input", PinType::Input), ("output", PinType::Output)] {
            let instance = PinInstance {
                id: pin.into(),
                pin: Pin {
                    id: pin.into(),
                    name: String::new(),
                    data_type: data_type.clone(),
                    pin_type: kind,
                },
            };
            match kind {
                PinType::Input => n.inputs.push(instance),
                PinType::Output => n.outputs.push(instance),
            }
        }
        n
    }

    fn refresh_pins(&self, graph: &GraphDescription, node: &str) -> Option<PinUpdate> {
        let n = graph.nodes.get(node)?;
        if !n.is_reroute() {
            return None;
        }
        let ty = Self::inferred_reroute_type(graph, node)?;
        let retype = |pins: &[PinInstance]| {
            pins.iter()
                .map(|p| {
                    let mut p = p.clone();
                    p.pin.data_type = ty.clone();
                    p
                })
                .collect()
        };
        Some(PinUpdate {
            inputs: retype(&n.inputs),
            outputs: retype(&n.outputs),
        })
    }

    fn pin_commands(&self, graph: &GraphDescription, node: &str) -> Vec<graphy::GraphCommand> {
        let Some(instance) = graph.nodes.get(node) else {
            return Vec::new();
        };
        let Some(family_id) =
            crate::features::events::asset_events::family_of_node_type(&instance.node_type)
        else {
            if instance
                .properties
                .contains_key(variable_nodes::VARIABLE_PROPERTY)
            {
                let data = self
                    .presenter
                    .data
                    .read()
                    .unwrap_or_else(|e| e.into_inner());
                return variable_nodes::pin_commands(&data, instance);
            }
            return set_pins(self.refresh_pins(graph, node), graph, node);
        };
        let family = self
            .presenter
            .data
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .event_families
            .get(family_id)
            .cloned();
        let Some(family) = family else {
            // The component that offered the family is gone from the class:
            // the node keeps the pins and the snapshot it was saved with.
            return Vec::new();
        };
        family_commands(&family, instance)
    }

    fn is_deletable(&self, node: &NodeInstance) -> bool {
        !matches!(node.node_type.as_str(), "macro_entry" | "macro_exit")
    }

    fn macro_target(&self, node: &NodeInstance) -> Option<MacroTarget> {
        let data = self
            .presenter
            .data
            .read()
            .unwrap_or_else(|e| e.into_inner());
        SubGraphReference::decode(&node.node_type, &data.subgraphs)
            .map(|r| MacroTarget { graph_id: r.id })
    }

    fn menu_items(&self, graph: &GraphDescription, target: &MenuTarget) -> Vec<MenuItem> {
        let MenuTarget::Node(id) = target else {
            return Vec::new();
        };
        let Some(node) = graph.nodes.get(id) else {
            return Vec::new();
        };
        let collapsed = self.is_collapsed_node(node);
        let mut items = vec![
            MenuItem::new(
                MENU_BREAKPOINT,
                rust_i18n::t!("Blueprint.Menu.ToggleBreakpoint").to_string(),
            )
            .separated(),
            MenuItem::new(
                MENU_COLLAPSE,
                if collapsed {
                    rust_i18n::t!("Blueprint.Menu.Uncollapse").to_string()
                } else {
                    rust_i18n::t!("Blueprint.Menu.Collapse").to_string()
                },
            ),
        ];
        if self.macro_target(node).is_some() {
            items.push(MenuItem::new(
                MENU_OPEN_GRAPH,
                rust_i18n::t!("Blueprint.Menu.OpenGraph").to_string(),
            ));
        }
        if let Some(orphan) = orphan_of(&self.presenter.data, node) {
            if !orphan.targets.is_empty() {
                let mut header = MenuItem::new(
                    "blueprint.retarget",
                    rust_i18n::t!("Blueprint.Orphan.RetargetMenu", name = orphan.name).to_string(),
                )
                .disabled()
                .separated();
                header.children = orphan
                    .targets
                    .iter()
                    .map(|(choice, label)| {
                        MenuItem::new(format!("{MENU_RETARGET}{choice}"), label.clone())
                    })
                    .collect();
                items.push(header);
            }
        }
        items
    }

    fn run_menu_item(
        &self,
        graph: &GraphDescription,
        target: &MenuTarget,
        item: &str,
    ) -> Vec<Action> {
        match (target, item) {
            (MenuTarget::Node(id), MENU_OPEN_GRAPH) => graph
                .nodes
                .get(id)
                .and_then(|n| self.macro_target(n))
                .map(|t| vec![Action::OpenGraph(t)])
                .unwrap_or_default(),
            (MenuTarget::Node(_), MENU_BREAKPOINT | MENU_COLLAPSE) => vec![Action::Custom {
                id: item.to_string(),
                target: target.clone(),
            }],
            (MenuTarget::Node(_), _) if item.starts_with(MENU_RETARGET) => vec![Action::Custom {
                id: item.to_string(),
                target: target.clone(),
            }],
            _ => Vec::new(),
        }
    }
}

impl graphy_gpui::canvas::GpuiProfile for BlueprintProfile {}

/// Translates the Add-menu category headings, each part of a `A/B` path on
/// its own: this crate's text first, then what another plugin registered. The
/// node definitions keep the English names, which code matches on.
fn show_categories(entries: &mut [CatalogEntry]) {
    let locale = rust_i18n::locale();
    let mut shown = std::collections::HashMap::<String, String>::new();
    for entry in entries {
        entry.category = shown
            .entry(std::mem::take(&mut entry.category))
            .or_insert_with_key(|path| {
                path.split('/')
                    .map(|part| {
                        crate::_rust_i18n_try_translate(&locale, part).map_or_else(
                            || pulsar_plugins::translated(part),
                            |text| text.into_owned(),
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("/")
            })
            .clone();
    }
}

/// A pin type from a document type string (`execution` or a Rust type).
pub fn datatype_from_str(s: &str) -> DataType {
    match graphy_blueprint::DataType::from_type_str(s) {
        graphy_blueprint::DataType::Execution => DataType::Exec,
        graphy_blueprint::DataType::Data(info) => DataType::typed(info.to_string()),
    }
}

/// The parameter values a family node carries, defaulted where it has none.
pub fn family_values(
    family: &engine_backend::EventFamily,
    node: &NodeInstance,
) -> engine_backend::ParamValues {
    family
        .params
        .iter()
        .map(|param| {
            let current = node
                .properties
                .get(&param.name)
                .map(|value| match value {
                    serde_json::Value::String(text) => text.clone(),
                    other => other.to_string(),
                })
                .unwrap_or_else(|| param.default.clone());
            (param.name.clone(), current)
        })
        .collect()
}

/// Commands that bring a family node's snapshot and pins in line with its
/// parameters: the properties the compiler reads (`events`, `lowering`), and
/// its pins, keeping wires on pins that survive. Nothing when the parameters
/// do not resolve (the node keeps what it had) or nothing changed.
pub fn family_commands(
    family: &engine_backend::EventFamily,
    node: &NodeInstance,
) -> Vec<graphy::GraphCommand> {
    use crate::features::events::asset_events::{family_output_pins, family_properties};
    let values = family_values(family, node);
    let Ok(resolved) = (family.resolve)(family, &values) else {
        return Vec::new();
    };
    let class = node
        .properties
        .get("component_type")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    let mut commands = Vec::new();
    for (key, text) in family_properties(family, &values, &resolved, class) {
        // `self` is only where a new node starts: who a node listens to is not
        // part of what its parameters resolve to.
        if key == "scope" && node.properties.contains_key("scope") {
            continue;
        }
        let same = node
            .properties
            .get(&key)
            .is_some_and(|old| old.as_str() == Some(text.as_str()));
        if !same {
            commands.push(graphy::GraphCommand::SetProperty {
                node: node.id.clone(),
                key,
                value: Some(serde_json::Value::String(text)),
            });
        }
    }
    let outputs: Vec<PinInstance> = family_output_pins(&resolved)
        .into_iter()
        .map(|(id, ty)| PinInstance {
            id: id.clone(),
            pin: Pin {
                id,
                name: String::new(),
                data_type: datatype_from_str(&ty),
                pin_type: PinType::Output,
            },
        })
        .collect();
    let same_pins = node.outputs.len() == outputs.len()
        && node
            .outputs
            .iter()
            .zip(&outputs)
            .all(|(a, b)| a.id == b.id && a.data_type() == b.data_type());
    if !same_pins {
        commands.push(graphy::GraphCommand::SetPins {
            node: node.id.clone(),
            inputs: node.inputs.clone(),
            outputs,
        });
    }
    commands
}

/// A pin update as the canvas applies it (the default `pin_commands`).
fn set_pins(
    update: Option<PinUpdate>,
    graph: &GraphDescription,
    node: &str,
) -> Vec<graphy::GraphCommand> {
    let (Some(update), Some(current)) = (update, graph.nodes.get(node)) else {
        return Vec::new();
    };
    let same = |a: &[PinInstance], b: &[PinInstance]| {
        a.len() == b.len()
            && a.iter()
                .zip(b)
                .all(|(x, y)| x.id == y.id && x.data_type() == y.data_type())
    };
    if same(&current.inputs, &update.inputs) && same(&current.outputs, &update.outputs) {
        return Vec::new();
    }
    vec![graphy::GraphCommand::SetPins {
        node: node.to_string(),
        inputs: update.inputs,
        outputs: update.outputs,
    }]
}

impl BlueprintProfile {
    /// The parametric event family `id` of the open class, if its components
    /// offer it. The properties panel draws a family node's parameters from it.
    pub fn event_family(&self, id: &str) -> Option<engine_backend::EventFamily> {
        self.presenter
            .data
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .event_families
            .get(id)
            .cloned()
    }
}
