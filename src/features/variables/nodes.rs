//! The nodes that read and set a class variable, `get_<name>` and
//! `set_<name>`, as the compiler reads them.
//!
//! They are not in the static catalogue: the picker and `palette_node` make
//! them from the variables the editor publishes. Like an event node whose
//! action is gone, a node whose variable is gone (removed or renamed) stays as
//! it was saved, says so on the node and is listed in the Problems panel. A
//! variable that changed its type gives its nodes new pins, as an event node
//! follows its action.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use graphy::{GraphCommand, GraphDescription, NodeInstance, PinInstance};
use graphy_gpui::CatalogEntry;
use graphy_render::geom::parse_hex;
use pulsar_findings::{Action, Callback, Category, Finding, Location, Severity};

use crate::canvas_profile::{datatype_from_str, ProfileData};
use crate::core::definitions::{NodeDefinition, PinDefinition};
use crate::core::types::{PinDataType, PinType};
use crate::editor::panel::BlueprintEditorPanel;
use crate::features::events::retarget::NodeRequest;

/// The node property that marks a node as one of a variable's, with its name.
/// `get_<name>` alone does not say it: the library has such ids too.
pub const VARIABLE_PROPERTY: &str = "variable";

const GETTER_COLOR: &str = "#2ECC71";
const SETTER_COLOR: &str = "#E67E22";

/// Whether a node reads or sets its variable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    Get,
    Set,
}

impl Access {
    fn prefix(self) -> &'static str {
        match self {
            Access::Get => "get_",
            Access::Set => "set_",
        }
    }

    pub fn node_type(self, variable: &str) -> String {
        format!("{}{variable}", self.prefix())
    }

    /// `(access, variable name)` of a node type that reads like one.
    pub fn of(node_type: &str) -> Option<(Access, &str)> {
        [Access::Get, Access::Set].into_iter().find_map(|access| {
            node_type
                .strip_prefix(access.prefix())
                .map(|name| (access, name))
        })
    }

    fn title(self, variable: &str) -> String {
        match self {
            Access::Get => rust_i18n::t!("Blueprint.Variables.GetNode", name = variable),
            Access::Set => rust_i18n::t!("Blueprint.Variables.SetNode", name = variable),
        }
        .to_string()
    }
}

/// The variables of the open class, as the profile knows them: `(name, type)`.
pub type PublishedVariables = Vec<(String, String)>;

/// Whether a node can carry a value of `type_name`: a type scripts have, or a
/// struct or enum of the project (which the picker's own type nodes name).
pub fn carries(data: &ProfileData, type_name: &str) -> bool {
    use blueprint_compiler::user_types::{BREAK_PREFIX, SWITCH_PREFIX};
    blueprint_compiler::script_type(type_name).is_some()
        || [BREAK_PREFIX, SWITCH_PREFIX].iter().any(|prefix| {
            data.slow_definitions
                .contains_key(&format!("{prefix}{type_name}"))
        })
}

fn type_of<'a>(data: &'a ProfileData, variable: &str) -> Option<&'a str> {
    data.variables
        .as_ref()?
        .iter()
        .find(|(name, _)| name == variable)
        .map(|(_, type_name)| type_name.as_str())
}

fn pin(id: &str, type_name: &str, pin_type: PinType) -> PinDefinition {
    PinDefinition {
        id: id.to_owned(),
        name: if type_name == "execution" {
            "exec".to_owned()
        } else {
            id.to_owned()
        },
        data_type: PinDataType::from_type_str(type_name),
        pin_type,
    }
}

/// The node `access` of the variable `name`, of type `type_name`.
fn definition_of(access: Access, name: &str, type_name: &str) -> NodeDefinition {
    let (inputs, outputs, color, icon) = match access {
        Access::Get => (
            Vec::new(),
            vec![pin("value", type_name, PinType::Output)],
            GETTER_COLOR,
            "⬇",
        ),
        Access::Set => (
            vec![
                pin("exec", "execution", PinType::Input),
                pin("value", type_name, PinType::Input),
            ],
            vec![
                pin("exec_out", "execution", PinType::Output),
                pin("value", type_name, PinType::Output),
            ],
            SETTER_COLOR,
            "⬆",
        ),
    };
    let description = match access {
        Access::Get => format!("Reads the variable `{name}` ({type_name})."),
        Access::Set => format!("Sets the variable `{name}` ({type_name})."),
    };
    NodeDefinition {
        id: access.node_type(name),
        name: access.title(name),
        icon: icon.to_owned(),
        documentation: description.clone(),
        description,
        inputs,
        outputs,
        properties: HashMap::from([(VARIABLE_PROPERTY.to_owned(), name.to_owned())]),
        color: Some(color.to_owned()),
        is_event: false,
    }
}

/// The definition of `node_type`, if it names a variable of the class whose
/// value a node can carry. Asked before the static library, as the compiler
/// takes such a node for the variable's.
pub fn definition(data: &ProfileData, node_type: &str) -> Option<NodeDefinition> {
    let (access, name) = Access::of(node_type)?;
    let type_name = type_of(data, name)?;
    carries(data, type_name).then(|| definition_of(access, name, type_name))
}

/// The picker's entries: a getter and a setter of each variable.
pub fn entries(data: &ProfileData) -> Vec<CatalogEntry> {
    let variables = data.variables.as_deref().unwrap_or_default();
    let category = rust_i18n::t!("Blueprint.Palette.Variables").into_owned();
    let mut seen = std::collections::HashSet::new();
    variables
        .iter()
        .filter(|(name, type_name)| seen.insert(name) && carries(data, type_name))
        .flat_map(|(name, type_name)| {
            [Access::Get, Access::Set].map(|access| {
                let def = definition_of(access, name, type_name);
                CatalogEntry {
                    definition: def.id,
                    title: def.name,
                    category: category.clone(),
                    description: def.description,
                    icon: def.icon,
                    color: def.color.as_deref().and_then(parse_hex),
                    inputs: Some(
                        def.inputs
                            .iter()
                            .map(|p| datatype_from_str(&p.data_type.type_name))
                            .collect(),
                    ),
                    ..Default::default()
                }
            })
        })
        .collect()
}

/// The variable `node` was made for, if it is a variable node.
fn variable_of(node: &NodeInstance) -> Option<(Access, &str)> {
    node.properties.get(VARIABLE_PROPERTY)?;
    Access::of(&node.node_type)
}

/// The name of the variable `node` lost: removed or renamed. `None` while the
/// variables are not known.
pub fn gone<'a>(data: &ProfileData, node: &'a NodeInstance) -> Option<&'a str> {
    data.variables.as_ref()?;
    let (_, name) = variable_of(node)?;
    type_of(data, name).is_none().then_some(name)
}

/// What the node is titled, if it is a variable node.
pub fn title(node: &NodeInstance) -> Option<String> {
    variable_of(node).map(|(access, name)| access.title(name))
}

/// Commands that give a variable node the pins of its variable's type, keeping
/// wires on the pins that survive. Nothing when the variable is gone or its
/// type cannot be carried (the node keeps what it had).
pub fn pin_commands(data: &ProfileData, node: &NodeInstance) -> Vec<GraphCommand> {
    let Some(def) = variable_of(node).and_then(|_| definition(data, &node.node_type)) else {
        return Vec::new();
    };
    let retyped = |pins: &[PinInstance], wanted: &[PinDefinition]| {
        let mut pins = pins.to_vec();
        for pin in &mut pins {
            if let Some(wanted) = wanted.iter().find(|w| w.id == pin.id) {
                pin.pin.data_type = datatype_from_str(&wanted.data_type.type_name);
            }
        }
        pins
    };
    let inputs = retyped(&node.inputs, &def.inputs);
    let outputs = retyped(&node.outputs, &def.outputs);
    let same = |a: &[PinInstance], b: &[PinInstance]| {
        a.iter().zip(b).all(|(x, y)| x.data_type() == y.data_type())
    };
    if same(&node.inputs, &inputs) && same(&node.outputs, &outputs) {
        return Vec::new();
    }
    vec![GraphCommand::SetPins {
        node: node.id.clone(),
        inputs,
        outputs,
    }]
}

/// Why `node_type`, which reads like a variable node and is no node, cannot be
/// placed. `parent_class` is the class the open one names as its parent.
pub fn refusal(data: &ProfileData, node_type: &str, parent_class: Option<&str>) -> Option<String> {
    let (_, name) = Access::of(node_type)?;
    if let Some(type_name) = type_of(data, name) {
        return Some(if data.catalog_loading {
            format!(
                "The project's structs and enums are still being read, so it is not known yet \
                 whether a node can carry `{type_name}`. Retry the call in a moment."
            )
        } else {
            format!(
                "The variable `{name}` is a `{type_name}`, a type that a get or set node cannot \
                 carry."
            )
        });
    }
    let have: Vec<&str> = data
        .variables
        .iter()
        .flatten()
        .map(|(name, _)| name.as_str())
        .collect();
    let parent = parent_class.map_or_else(String::new, |parent| {
        format!(" Variables of the parent class `{parent}` have no nodes in this class.")
    });
    Some(format!(
        "This class has no variable `{name}`. Its variables: [{}].{parent}",
        have.join(", ")
    ))
}

/// The Problems entries for the variable nodes of `graph` whose variable is
/// gone, the tab `canvas` of the class at `class_dir`.
pub fn findings(
    data: &ProfileData,
    graph: &GraphDescription,
    class_dir: &Path,
    canvas: &str,
    send: &Arc<dyn Fn(NodeRequest) + Send + Sync>,
) -> Vec<Finding> {
    let class = crate::features::class_dirs::class_name_of(class_dir).unwrap_or_default();
    let mut nodes: Vec<&NodeInstance> = graph.nodes.values().collect();
    nodes.sort_by(|a, b| a.id.cmp(&b.id));
    nodes
        .into_iter()
        .filter_map(|node| Some((node, gone(data, node)?)))
        .map(|(node, name)| {
            let key = format!("{}|{canvas}|{}", class_dir.display(), node.id);
            let (send, id) = (send.clone(), node.id.clone());
            let show = Action::Run(Callback::new(format!("{key}|show"), move || {
                send(NodeRequest::Show { node: id.clone() })
            }));
            Finding::new(
                key.clone(),
                Category::Project,
                Severity::Error,
                rust_i18n::t!("Blueprint.Orphan.VariableGone", name = name).to_string(),
            )
            .detail(rust_i18n::t!("Blueprint.Orphan.VariableDetail", name = name).to_string())
            .subject(class.clone())
            .location(Location::File {
                path: class_dir.join(blueprint_compiler::GRAPH_FILE),
                line: 0,
                column: 0,
            })
            .action(rust_i18n::t!("Blueprint.Orphan.ShowNode").to_string(), show)
        })
        .collect()
}

impl BlueprintEditorPanel {
    /// Tell the canvas profile the class's variables, which the picker offers
    /// nodes of. Memory only. Nothing is published until the class is read:
    /// its nodes would all look orphaned.
    pub(crate) fn publish_variable_nodes(&self) {
        if self.current_class_path.is_none() || self.file_loading || self.load_error.is_some() {
            return;
        }
        let variables: PublishedVariables = self
            .class_variables
            .iter()
            .map(|v| (v.name.clone(), v.var_type.clone()))
            .collect();
        let mut data = self.profile_data.write().unwrap_or_else(|e| e.into_inner());
        if data.variables.as_ref() != Some(&variables) {
            data.variables = Some(variables);
            data.catalog_version += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::canvas_profile::{BlueprintProfile, SharedProfileData};
    use graphy::{Connection, DataType, Position};
    use graphy_gpui::GraphProfile;

    fn data(variables: &[(&str, &str)]) -> SharedProfileData {
        let data = SharedProfileData::default();
        data.write().unwrap().variables = Some(
            variables
                .iter()
                .map(|(n, t)| ((*n).to_owned(), (*t).to_owned()))
                .collect(),
        );
        data
    }

    fn place(data: &SharedProfileData, node_type: &str) -> Option<NodeInstance> {
        BlueprintProfile::blueprint(data.clone()).create_node(node_type, "n", Position::zero())
    }

    fn ids(pins: &[PinInstance]) -> Vec<&str> {
        pins.iter().map(|p| p.id.as_str()).collect()
    }

    #[test]
    fn the_menu_offers_a_getter_and_a_setter_with_the_variables_type() {
        let data = data(&[("count", "i64")]);
        let profile = BlueprintProfile::blueprint(data.clone());
        let offered: Vec<String> = profile
            .catalog()
            .into_iter()
            .filter(|e| e.definition == "get_count" || e.definition == "set_count")
            .map(|e| e.definition)
            .collect();
        assert_eq!(offered, ["get_count", "set_count"]);

        let get = place(&data, "get_count").unwrap();
        assert!(get.inputs.is_empty());
        assert_eq!(ids(&get.outputs), ["value"]);
        assert_eq!(get.outputs[0].data_type().type_string(), Some("i64"));
        assert_eq!(get.properties[VARIABLE_PROPERTY], "count");

        let set = place(&data, "set_count").unwrap();
        assert_eq!(ids(&set.inputs), ["exec", "value"]);
        assert_eq!(ids(&set.outputs), ["exec_out", "value"]);
        assert!(set.inputs[0].data_type().is_execution());
    }

    #[test]
    fn a_variable_that_is_not_there_or_cannot_be_carried_has_no_node() {
        let data = data(&[("odd", "NoSuchType")]);
        assert!(place(&data, "get_odd").is_none());
        assert!(place(&data, "set_missing").is_none());
        let data = data.read().unwrap();
        assert!(entries(&data).is_empty());
        let odd = refusal(&data, "get_odd", None).unwrap();
        assert!(odd.contains("cannot carry"), "{odd}");
        let missing = refusal(&data, "set_missing", Some("Base")).unwrap();
        assert!(missing.contains("no variable `missing`"), "{missing}");
        assert!(missing.contains("parent class `Base`"), "{missing}");
        assert!(refusal(&data, "print_string", None).is_none());
    }

    /// The compiler takes `get_<name>` for the variable of that name, so the
    /// menu does too, over a library node with the same id.
    #[test]
    fn a_variable_wins_over_a_library_node_of_the_same_id() {
        let data = data(&[("delta_time", "String")]);
        let node = place(&data, "get_delta_time").unwrap();
        assert_eq!(node.outputs[0].data_type().type_string(), Some("String"));
        let offered = BlueprintProfile::blueprint(data)
            .catalog()
            .into_iter()
            .filter(|e| e.definition == "get_delta_time")
            .count();
        assert_eq!(offered, 1);
    }

    fn wired() -> (SharedProfileData, GraphDescription) {
        let data = data(&[("count", "i64")]);
        let mut graph = GraphDescription::new("g");
        let mut get = place(&data, "get_count").unwrap();
        get.id = "get".into();
        graph.add_node(get);
        let mut sink = NodeInstance::new("sink", "sink", Position::zero());
        sink.add_input_pin("a", DataType::typed("i64"));
        graph.add_node(sink);
        graph.add_connection(Connection::data("get", "value", "sink", "a"));
        (data, graph)
    }

    #[test]
    fn a_retyped_variable_gives_its_nodes_the_new_type_and_keeps_wires() {
        let (data, mut graph) = wired();
        assert!(pin_commands(&data.read().unwrap(), &graph.nodes["get"]).is_empty());
        data.write().unwrap().variables = Some(vec![("count".into(), "String".into())]);
        let commands = pin_commands(&data.read().unwrap(), &graph.nodes["get"]);
        assert_eq!(commands.len(), 1);
        commands[0].apply(&mut graph).unwrap();
        let pin = &graph.nodes["get"].outputs[0];
        assert_eq!(pin.data_type().type_string(), Some("String"));
        assert_eq!(graph.connections.len(), 1);
    }

    #[test]
    fn a_node_of_a_gone_variable_stays_as_saved_and_is_named() {
        let (data, graph) = wired();
        data.write().unwrap().variables = Some(vec![("renamed".into(), "i64".into())]);
        let data = data.read().unwrap();
        let node = &graph.nodes["get"];
        assert_eq!(gone(&data, node), Some("count"));
        assert!(pin_commands(&data, node).is_empty());

        let send: Arc<dyn Fn(NodeRequest) + Send + Sync> = Arc::new(|_| {});
        let found = findings(&data, &graph, Path::new("/p/Hero.class"), "main", &send);
        assert_eq!(found.len(), 1);
        assert!(found[0].title.contains("count"), "{}", found[0].title);
    }

    #[test]
    fn nothing_is_judged_gone_before_the_variables_are_read() {
        let (_, graph) = wired();
        assert_eq!(gone(&ProfileData::default(), &graph.nodes["get"]), None);
    }
}
