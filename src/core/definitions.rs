//! Node definition system for loading and managing node metadata.
//!
//! This module provides the infrastructure for loading node definitions from
//! the Pulsar Standard Library (`pulsar_std`), managing macro libraries, and converting
//! metadata into UI-ready node definitions. It uses a global singleton pattern
//! for efficient access to node metadata throughout the application.

use super::types::{PinDataType, PinType};
use pulsar_class::prefab::PrefabAsset;
use pulsar_reflection::{RuntimeTypeInfo, REGISTRY};
use serde::Deserialize;
use std::collections::HashMap;

// ============================================================================
// Node Definition Types
// ============================================================================

/// Root structure containing all node definitions organized by category.
#[derive(Debug, Deserialize)]
pub struct NodeDefinitions {
    pub categories: Vec<NodeCategory>,
}

/// A category of related nodes with a name and color theme.
#[derive(Debug, Clone, Deserialize)]
pub struct NodeCategory {
    pub name: String,
    pub color: String,
    pub nodes: Vec<NodeDefinition>,
}

/// Complete definition of a node including pins, properties, and metadata.
#[derive(Debug, Clone, Deserialize)]
pub struct NodeDefinition {
    pub id: String,
    pub name: String,
    pub icon: String,
    pub description: String,   // Short one-line description for list display
    pub documentation: String, // Full markdown documentation for docs panel
    pub inputs: Vec<PinDefinition>,
    pub outputs: Vec<PinDefinition>,
    pub properties: HashMap<String, String>,
    pub color: Option<String>,
    /// True when this node's underlying Blueprint type is `NodeTypes::event`
    /// (an entry-point such as `begin_play`, `on_tick`, …).
    /// Used to classify the node as `NodeType::Event` regardless of which
    /// palette category it lives in (e.g. "Input" events).
    #[serde(default)]
    pub is_event: bool,
}

/// Definition of a single pin on a node.
#[derive(Debug, Clone, Deserialize)]
pub struct PinDefinition {
    pub id: String,
    pub name: String,
    pub data_type: PinDataType,
    pub pin_type: PinType,
}

// ============================================================================
// Global Node Definitions
// ============================================================================

/// pulsar_std nodes no longer offered (see `populate_categories_from_metadata`).
const RETIRED_NODES: [&str; 3] = ["emit_event", "on_event", "remove_event_listener"];

/// The node definitions for each set of natives the enabled plugins made.
type MadeDefinitions = Vec<(
    &'static pulsar_script_vm::NativeRegistry,
    &'static NodeDefinitions,
)>;
static NODE_DEFINITIONS: std::sync::Mutex<MadeDefinitions> = std::sync::Mutex::new(Vec::new());

pub(crate) fn extract_canonical_node_metadata(
) -> std::collections::HashMap<String, graphy::NodeMetadata> {
    let mut metadata = crate::std_nodes::extract_node_metadata();

    for node_meta in metadata.values_mut() {
        for param in node_meta.params.iter_mut() {
            param.param_type =
                graphy_blueprint::DataType::from_type_str(&param.param_type).to_string();
        }

        if let Some(return_type) = node_meta.return_type.as_mut() {
            return_type.type_string =
                graphy_blueprint::DataType::from_type_str(&return_type.type_string).to_string();
        }

        for out in node_meta.output_params.iter_mut() {
            out.param_type = graphy_blueprint::DataType::from_type_str(&out.param_type).to_string();
        }
    }

    metadata
}

impl NodeDefinitions {
    /// The node definitions of the engine and the enabled plugins, loaded the
    /// first time these plugins are enabled together.
    pub fn load() -> &'static NodeDefinitions {
        let natives = crate::features::compilation::compiler::script_natives();
        let mut all = NODE_DEFINITIONS
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if let Some((_, made)) = all.iter().find(|(of, _)| std::ptr::eq(*of, natives)) {
            return made;
        }
        let made: &'static NodeDefinitions = Box::leak(Box::new({
            // Load dynamic node definitions from the `pulsar_std` catalogue, then canonicalize type names.
            let metadata = extract_canonical_node_metadata();

            // Load sub-graph libraries
            let mut lib_manager = graphy_blueprint::LibraryManager::default();
            if let Err(e) = lib_manager.load_all_libraries(crate::io::libraries::load_directory) {
                eprintln!("Failed to load sub-graph libraries: {}", e);
            }

            // Convert metadata to UI format (includes both regular nodes and sub-graphs)
            Self::from_node_metadata_and_libraries(metadata, lib_manager)
        }));
        all.push((natives, made));
        made
    }

    fn from_node_metadata_and_libraries(
        metadata: std::collections::HashMap<String, graphy::NodeMetadata>,
        lib_manager: graphy_blueprint::LibraryManager,
    ) -> NodeDefinitions {
        let mut categories_map: std::collections::HashMap<String, Vec<NodeDefinition>> =
            std::collections::HashMap::new();

        // First, add all sub-graphs from libraries
        for library in lib_manager.get_libraries().values() {
            let category_name = format!("Macros/{}", library.name);

            for subgraph in &library.subgraphs {
                if subgraph.kind != graphy_blueprint::SubGraphKind::Macro {
                    continue;
                }

                // Convert sub-graph inputs to pin definitions
                let inputs: Vec<PinDefinition> = subgraph
                    .interface
                    .inputs
                    .iter()
                    .map(|pin| {
                        let canonical =
                            graphy_blueprint::DataType::from_type_str(&pin.data_type.to_string());
                        PinDefinition {
                            id: pin.id.clone(),
                            name: pin.name.clone(),
                            data_type: PinDataType::from_type_str(canonical.to_string()),
                            pin_type: PinType::Input,
                        }
                    })
                    .collect();

                // Convert sub-graph outputs to pin definitions
                let outputs: Vec<PinDefinition> = subgraph
                    .interface
                    .outputs
                    .iter()
                    .map(|pin| {
                        let canonical =
                            graphy_blueprint::DataType::from_type_str(&pin.data_type.to_string());
                        PinDefinition {
                            id: pin.id.clone(),
                            name: pin.name.clone(),
                            data_type: PinDataType::from_type_str(canonical.to_string()),
                            pin_type: PinType::Output,
                        }
                    })
                    .collect();

                let node_def = NodeDefinition {
                    id: crate::core::subgraph_ref::SubGraphReference::new(
                        subgraph.id.clone(),
                        subgraph.kind,
                    )
                    .encode(),
                    name: subgraph.name.clone(),
                    icon: "📦".to_string(), // Macro icon
                    description: subgraph.description.clone(),
                    documentation: subgraph.description.clone(), // Use same text for docs
                    inputs,
                    outputs,
                    properties: std::collections::HashMap::new(),
                    color: Some("#9B59B6".to_string()), // Purple for macros
                    is_event: false,
                };

                categories_map
                    .entry(category_name.clone())
                    .or_insert_with(Vec::new)
                    .push(node_def);
            }
        }

        // Then add regular nodes from metadata
        Self::populate_categories_from_metadata(metadata, &mut categories_map);

        // Every other engine native (component and value-type methods and
        // properties, accessors, the script stdlib) as `native::` nodes.
        Self::populate_native_categories(&mut categories_map);
        Self::populate_conversion_category(&mut categories_map);

        // Convert to NodeDefinitions
        Self::categories_to_definitions(categories_map)
    }

    fn populate_conversion_category(
        categories: &mut std::collections::HashMap<String, Vec<NodeDefinition>>,
    ) {
        let conversions: Vec<NodeDefinition> = pulsar_reflection::CONVERSION_REGISTRY
            .iter()
            .map(|conversion| NodeDefinition {
                id: format!("conversion:{}", conversion.id),
                name: format!(
                    "{} {} → {}",
                    conversion.label, conversion.source_type_name, conversion.target_type_name
                ),
                icon: String::new(),
                description: format!(
                    "Convert {} to {}",
                    conversion.source_type_name, conversion.target_type_name
                ),
                documentation: format!("Reflection registered conversion `{}`.", conversion.id),
                inputs: vec![PinDefinition {
                    id: "from".to_string(),
                    name: String::new(),
                    data_type: PinDataType::from_type_str(conversion.source_type_name),
                    pin_type: PinType::Input,
                }],
                outputs: vec![PinDefinition {
                    id: "into".to_string(),
                    name: String::new(),
                    data_type: PinDataType::from_type_str(conversion.target_type_name),
                    pin_type: PinType::Output,
                }],
                properties: HashMap::from([(
                    "conversion_id".to_string(),
                    conversion.id.to_string(),
                )]),
                color: Some("#3D78A6".to_string()),
                is_event: false,
            })
            .collect();
        if !conversions.is_empty() {
            categories.insert("Conversions".to_string(), conversions);
        }
    }

    /// Nodes for every native in the engine's script registry that
    /// pulsar_std's own nodes don't cover. Shapes come from
    /// `blueprint_compiler::palette`, which is what the compiler expects.
    fn populate_native_categories(
        categories_map: &mut std::collections::HashMap<String, Vec<NodeDefinition>>,
    ) {
        let natives = crate::features::compilation::compiler::script_natives();
        for node in blueprint_compiler::palette::native_nodes(natives) {
            let pin = |id: &str, ty: &str, pin_type: PinType| PinDefinition {
                id: id.to_string(),
                name: id.to_string(),
                data_type: PinDataType::from_type_str(
                    graphy_blueprint::DataType::from_type_str(ty).to_string(),
                ),
                pin_type,
            };
            let mut inputs = Vec::new();
            let mut outputs = Vec::new();
            if node.exec {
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
            let description = format!("{} ({})", node.name, node.category);
            categories_map
                .entry(node.category.clone())
                .or_default()
                .push(NodeDefinition {
                    id: node.node_type.clone(),
                    name: node.name.clone(),
                    icon: "⚙️".to_string(),
                    documentation: if node.doc.is_empty() {
                        description.clone()
                    } else {
                        node.doc.clone()
                    },
                    description,
                    inputs,
                    outputs,
                    properties: HashMap::new(),
                    color: None,
                    is_event: false,
                });
        }
    }

    fn populate_categories_from_metadata(
        metadata: std::collections::HashMap<String, graphy::NodeMetadata>,
        categories_map: &mut std::collections::HashMap<String, Vec<NodeDefinition>>,
    ) {
        // Add special reroute node to Utility category
        categories_map
            .entry("Utility".to_string())
            .or_insert_with(Vec::new)
            .push(NodeDefinition {
                id: "reroute".to_string(),
                name: "Reroute".to_string(),
                icon: "•".to_string(),
                description:
                    "Organize connections with a pass-through node (typeless until connected)"
                        .to_string(),
                documentation:
                    "Organize connections with a pass-through node (typeless until connected)"
                        .to_string(),
                inputs: vec![],
                outputs: vec![],
                properties: std::collections::HashMap::new(),
                color: None,
                is_event: false,
            });

        // Group nodes by category
        for (id, node_meta) in metadata {
            // The placeholder event nodes (#872) are replaced by the engine
            // event nodes ("On <Event>", "Send <Event> to", ...), which the
            // palette builds per class.
            if RETIRED_NODES.contains(&id.as_str()) {
                continue;
            }
            let mut inputs = Vec::new();
            let mut outputs = Vec::new();

            // Add execution input for nodes that need sequencing (fn_ and control_flow)
            if matches!(
                node_meta.node_type,
                graphy::NodeTypes::fn_ | graphy::NodeTypes::control_flow
            ) {
                inputs.push(PinDefinition {
                    id: "exec".to_string(),
                    name: "exec".to_string(),
                    data_type: PinDataType::from_type_str("execution"),
                    pin_type: PinType::Input,
                });
            }

            // An event node's parameters are what the engine hands it, so they
            // are read from output pins. pulsar_std marks them unused with `_`.
            let is_event = matches!(node_meta.node_type, graphy::NodeTypes::event);
            let params = if is_event {
                &[]
            } else {
                node_meta.params.as_slice()
            };

            // Add regular inputs
            for param in params {
                let canonical =
                    graphy_blueprint::DataType::from_type_str(&param.param_type).to_string();
                inputs.push(PinDefinition {
                    id: param.name.to_string(),
                    name: param.name.to_string(),
                    data_type: PinDataType::from_type_str(canonical),
                    pin_type: PinType::Input,
                });
            }

            // Add execution outputs
            for exec_pin in node_meta.exec_outputs.iter() {
                outputs.push(PinDefinition {
                    id: exec_pin.to_string(),
                    name: exec_pin.to_string(),
                    data_type: PinDataType::from_type_str("execution"),
                    pin_type: PinType::Output,
                });
            }

            for param in node_meta.params.iter().filter(|_| is_event) {
                let canonical =
                    graphy_blueprint::DataType::from_type_str(&param.param_type).to_string();
                let name = param.name.trim_start_matches('_');
                outputs.push(PinDefinition {
                    id: name.to_string(),
                    name: name.to_string(),
                    data_type: PinDataType::from_type_str(canonical),
                    pin_type: PinType::Output,
                });
            }

            // Add multi-output params (Break nodes, etc.)
            for out in &node_meta.output_params {
                let canonical =
                    graphy_blueprint::DataType::from_type_str(&out.param_type).to_string();
                outputs.push(PinDefinition {
                    id: out.name.clone(),
                    name: out.name.clone(),
                    data_type: PinDataType::from_type_str(canonical),
                    pin_type: PinType::Output,
                });
            }

            // Add single regular output (return type, skip void) — only when
            // there are no named output_params (backward compat).
            if node_meta.output_params.is_empty() {
                if let Some(return_type) = &node_meta.return_type {
                    let canonical =
                        graphy_blueprint::DataType::from_type_str(&return_type.type_string)
                            .to_string();
                    if canonical != "()" && canonical != "execution" {
                        outputs.push(PinDefinition {
                            id: "result".to_string(),
                            name: "result".to_string(),
                            data_type: PinDataType::from_type_str(canonical),
                            pin_type: PinType::Output,
                        });
                    }
                }
            }

            let category = node_meta.category.clone();
            let description = format!("{} ({})", node_meta.name, node_meta.category);

            let static_def = NodeDefinition {
                id: id.clone(),
                name: node_meta.name.clone(),
                icon: "⚙️".to_string(), // Default icon
                description: description.clone(),
                documentation: description,
                inputs,
                outputs,
                properties: std::collections::HashMap::new(),
                color: None,
                is_event,
            };

            categories_map
                .entry(category)
                .or_insert_with(Vec::new)
                .push(static_def);
        }
    }

    fn categories_to_definitions(
        categories_map: std::collections::HashMap<String, Vec<NodeDefinition>>,
    ) -> NodeDefinitions {
        // Convert to categories
        let categories = categories_map
            .into_iter()
            .map(|(name, nodes)| NodeCategory {
                name: name.clone(),
                color: Self::get_category_color(&name),
                nodes,
            })
            .collect();

        NodeDefinitions { categories }
    }

    fn get_category_color(category: &str) -> String {
        match category {
            "Conversions" => "#3D78A6".to_string(),
            "Math" | "Math/Vector" => "#4A90E2".to_string(),
            "Logic" => "#E2A04A".to_string(),
            "String" => "#7ED321".to_string(),
            "Array" => "#BD10E0".to_string(),
            "File I/O" => "#50E3C2".to_string(),
            "Graphics" => "#F5A623".to_string(),
            "Time" => "#9013FE".to_string(),
            "Utility" => "#B8E986".to_string(),
            _ => "#9B9B9B".to_string(),
        }
    }

    pub fn get_node_definition(&self, node_id: &str) -> Option<&NodeDefinition> {
        self.categories
            .iter()
            .flat_map(|category| &category.nodes)
            .find(|node| node.id == node_id)
    }

    pub fn get_node_definition_by_name(&self, node_name: &str) -> Option<&NodeDefinition> {
        self.categories
            .iter()
            .flat_map(|category| &category.nodes)
            .find(|node| node.name == node_name)
    }

    pub fn get_category_for_node(&self, node_id: &str) -> Option<&NodeCategory> {
        self.categories
            .iter()
            .find(|category| category.nodes.iter().any(|node| node.id == node_id))
    }

    /// Generate component nodes for all components in a prefab.
    ///
    /// For each component class the prefab references, this creates:
    /// - A **Get Property** method node per property (`comp_get_prop::ClassName::PropName`)
    /// - A **Set Property** method node per property (`comp_set_prop::ClassName::PropName`)
    /// - A **Call Method** node per blueprint-callable method (`comp_call::ClassName::MethodName`)
    ///
    /// These node IDs follow the convention expected by the Rust codegen so that
    /// compiled blueprints produce correct `ComponentStore` access code.
    pub fn generate_component_nodes(prefab: &PrefabAsset) -> Vec<NodeCategory> {
        let mut categories = Vec::new();

        // Collect unique class names (each class only needs one set of nodes regardless
        // of how many instances the prefab contains).
        let mut seen_classes: std::collections::HashSet<String> = std::collections::HashSet::new();

        for component in &prefab.components {
            if !component.enabled {
                continue;
            }
            let class_name = &component.class_name;
            if seen_classes.contains(class_name) {
                continue;
            }
            seen_classes.insert(class_name.clone());

            let Some(instance) = REGISTRY.create_instance(class_name) else {
                continue;
            };

            let mut nodes: Vec<NodeDefinition> = Vec::new();

            // ── Property nodes ────────────────────────────────────────────────
            for property in instance.get_properties() {
                nodes.push(Self::make_comp_get_prop_node(
                    class_name,
                    property.name,
                    &property.display_name,
                    property.type_info,
                ));
                nodes.push(Self::make_comp_set_prop_node(
                    class_name,
                    property.name,
                    &property.display_name,
                    property.type_info,
                ));
            }

            // ── Method nodes ──────────────────────────────────────────────────
            if let Some(methods) = REGISTRY.get_methods(class_name) {
                for method in methods {
                    nodes.push(Self::make_comp_call_node(class_name, &method));
                }
            }

            if !nodes.is_empty() {
                categories.push(NodeCategory {
                    name: format!("Components/{}", class_name),
                    color: "#9B59B6".to_string(),
                    nodes,
                });
            }
        }

        categories
    }

    /// Create a `comp_get_prop::ClassName::PropName` method node definition.
    fn make_comp_get_prop_node(
        class_name: &str,
        prop_name: &str,
        display_name: &str,
        type_info: &'static RuntimeTypeInfo,
    ) -> NodeDefinition {
        NodeDefinition {
            id: format!("comp_get_prop::{}::{}", class_name, prop_name),
            name: format!("Get {}", display_name),
            icon: "⬇".to_string(),
            description: format!(
                "Get {}.{} from a component reference",
                class_name, prop_name
            ),
            documentation: format!(
                "Reads the `{}` property from a `{}` component reference.\n\n\
                 **Returns** the current value of the property.",
                prop_name, class_name
            ),
            inputs: vec![PinDefinition {
                id: "component_ref".to_string(),
                name: "component".to_string(),
                data_type: PinDataType::from_type_str(class_name),
                pin_type: PinType::Input,
            }],
            outputs: vec![PinDefinition {
                id: "value".to_string(),
                name: "value".to_string(),
                data_type: pin_data_type_for(type_info),
                pin_type: PinType::Output,
            }],
            properties: HashMap::new(),
            color: Some("#2ECC71".to_string()),
            is_event: false,
        }
    }

    /// Create a `comp_set_prop::ClassName::PropName` method node definition (exec).
    fn make_comp_set_prop_node(
        class_name: &str,
        prop_name: &str,
        display_name: &str,
        type_info: &'static RuntimeTypeInfo,
    ) -> NodeDefinition {
        NodeDefinition {
            id: format!("comp_set_prop::{}::{}", class_name, prop_name),
            name: format!("Set {}", display_name),
            icon: "⬆".to_string(),
            description: format!("Set {}.{} on a component reference", class_name, prop_name),
            documentation: format!(
                "Writes a new value to the `{}` property on a `{}` component reference.",
                prop_name, class_name
            ),
            inputs: vec![
                PinDefinition {
                    id: "exec".to_string(),
                    name: "exec".to_string(),
                    data_type: PinDataType::from_type_str("execution"),
                    pin_type: PinType::Input,
                },
                PinDefinition {
                    id: "component_ref".to_string(),
                    name: "component".to_string(),
                    data_type: PinDataType::from_type_str(class_name),
                    pin_type: PinType::Input,
                },
                PinDefinition {
                    id: "value".to_string(),
                    name: "value".to_string(),
                    data_type: pin_data_type_for(type_info),
                    pin_type: PinType::Input,
                },
            ],
            outputs: vec![PinDefinition {
                id: "exec_out".to_string(),
                name: "exec".to_string(),
                data_type: PinDataType::from_type_str("execution"),
                pin_type: PinType::Output,
            }],
            properties: HashMap::new(),
            color: Some("#E67E22".to_string()),
            is_event: false,
        }
    }

    /// Create a `comp_call::ClassName::MethodName` node definition (exec method call).
    fn make_comp_call_node(
        class_name: &str,
        method: &pulsar_reflection::MethodMetadata,
    ) -> NodeDefinition {
        let mut inputs = vec![
            PinDefinition {
                id: "exec".to_string(),
                name: "exec".to_string(),
                data_type: PinDataType::from_type_str("execution"),
                pin_type: PinType::Input,
            },
            PinDefinition {
                id: "component_ref".to_string(),
                name: "component".to_string(),
                data_type: PinDataType::from_type_str(class_name),
                pin_type: PinType::Input,
            },
        ];

        for param in &method.params {
            inputs.push(PinDefinition {
                id: param.name.to_string(),
                name: param.name.to_string(),
                data_type: pin_data_type_for(param.type_info),
                pin_type: PinType::Input,
            });
        }

        let mut outputs = vec![PinDefinition {
            id: "exec_out".to_string(),
            name: "exec".to_string(),
            data_type: PinDataType::from_type_str("execution"),
            pin_type: PinType::Output,
        }];

        if let Some(ret) = &method.return_type {
            outputs.push(PinDefinition {
                id: "return_value".to_string(),
                name: "return value".to_string(),
                data_type: pin_data_type_for(ret.type_info),
                pin_type: PinType::Output,
            });
        }

        NodeDefinition {
            id: format!("comp_call::{}::{}", class_name, method.name),
            name: method.display_name.to_string(),
            icon: "▶".to_string(),
            description: format!(
                "Call {}.{}() on a component reference",
                class_name, method.name
            ),
            documentation: format!(
                "Calls the `{}` method on a `{}` component reference.",
                method.name, class_name
            ),
            inputs,
            outputs,
            properties: HashMap::new(),
            color: Some("#3498DB".to_string()),
            is_event: false,
        }
    }
}

/// The title of a node the catalogue does not list (a component node of a class
/// the open prefab does not hold, a native whose library is absent). A title
/// says what the node does: the thing it acts on is on its reference pin, so
/// the node type's `::` path is never shown.
pub fn uncatalogued_title(node_type: &str) -> String {
    let property_title = |class: &str, property: &str| {
        REGISTRY
            .create_instance(class)
            .and_then(|instance| {
                instance
                    .get_properties()
                    .into_iter()
                    .find(|p| p.name == property)
                    .map(|p| p.display_name.to_string())
            })
            .unwrap_or_else(|| words(property))
    };
    let parts: Vec<&str> = node_type.split("::").collect();
    match parts.as_slice() {
        ["comp_get_prop", class, property] => format!("Get {}", property_title(class, property)),
        ["comp_set_prop", class, property] => format!("Set {}", property_title(class, property)),
        // The key after the method is the asset source's own.
        ["asset_call", _, method, ..] => words(method),
        ["comp_call", class, method] => REGISTRY
            .get_methods(class)
            .and_then(|methods| {
                methods
                    .iter()
                    .find(|m| m.name == *method)
                    .map(|m| m.display_name.to_string())
            })
            .unwrap_or_else(|| words(method)),
        // The getter has no reference pin to say which component it gets.
        ["get_component_ref", class, _slot] => format!("Get {class}"),
        [.., last] if parts.len() > 1 => words(last),
        _ => node_type.replace('_', " "),
    }
}

/// `set_move` as `Set Move`.
fn words(snake: &str) -> String {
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
mod title_tests {
    use super::uncatalogued_title;

    #[test]
    fn a_title_never_shows_the_node_types_path() {
        for (node_type, title) in [
            ("comp_call::NoSuchComponent::set_move", "Set Move"),
            ("asset_call::Gadget::set_level::dial::a1.set", "Set Level"),
            (
                "comp_get_prop::NoSuchComponent::walk_speed",
                "Get Walk Speed",
            ),
            (
                "comp_set_prop::NoSuchComponent::walk_speed",
                "Set Walk Speed",
            ),
            (
                "get_component_ref::SoundEffectComponent::0",
                "Get SoundEffectComponent",
            ),
            ("native::Transform::rotation_degrees", "Rotation Degrees"),
            ("print_string", "print string"),
        ] {
            assert_eq!(uncatalogued_title(node_type), title, "{node_type}");
        }
    }
}

/// Build a pin's canonical data type directly from its registered reflection
/// type info — `type_name` is already the registry-stable identity, so no
/// string-parsing/conversion layer is needed (the registry resolves it back
/// to this exact `RuntimeTypeInfo` on demand).
fn pin_data_type_for(type_info: &RuntimeTypeInfo) -> PinDataType {
    PinDataType::from_type_str(type_info.type_name)
}
