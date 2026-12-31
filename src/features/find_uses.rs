//! Finding, in every class of a project, the nodes that use a node type, a
//! variable or an asset.
//!
//! The search reads what is saved. Edits not yet saved are not in it.

use std::path::Path;

use graphy_blueprint::{BlueprintAsset, GraphDescription, NodeInstance};
use serde::Serialize;

use crate::features::class_dirs::project_class_dirs;
use crate::BlueprintEditorPanel;

/// What to look for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FindBy {
    /// Nodes whose type holds the query.
    Node,
    /// Nodes that get or set the variable of exactly this name.
    Variable,
    /// Nodes and components with a value that names the asset.
    Asset,
}

impl FindBy {
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "node" => Some(Self::Node),
            "variable" => Some(Self::Variable),
            "asset" => Some(Self::Asset),
            _ => None,
        }
    }
}

/// One place that matches.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Use {
    /// The class folder, relative to the project.
    pub class: String,
    /// The graph the node is in, or `Components` for a prefab component.
    pub graph: String,
    /// The node's id, or the component's slot.
    pub id: String,
    /// The node's type, or the component's class.
    pub kind: String,
}

fn same_path_text(text: &str) -> String {
    text.replace('\\', "/").to_lowercase()
}

fn node_matches(node: &NodeInstance, by: FindBy, query: &str) -> bool {
    match by {
        FindBy::Node => node
            .node_type
            .to_lowercase()
            .contains(&query.to_lowercase()),
        FindBy::Variable => {
            !node.node_type.starts_with("get_component_ref::")
                && ["get_", "set_"]
                    .iter()
                    .any(|prefix| node.node_type.strip_prefix(prefix) == Some(query))
        }
        FindBy::Asset => {
            let query = same_path_text(query);
            node.properties.values().any(|value| {
                serde_json::to_value(value).is_ok_and(|value| value_names(&value, &query))
            })
        }
    }
}

fn value_names(value: &serde_json::Value, query: &str) -> bool {
    match value {
        serde_json::Value::String(text) => same_path_text(text).contains(query),
        serde_json::Value::Array(items) => items.iter().any(|item| value_names(item, query)),
        serde_json::Value::Object(fields) => fields.values().any(|item| value_names(item, query)),
        _ => false,
    }
}

fn graph_uses(
    class: &str,
    name: &str,
    graph: &GraphDescription,
    by: FindBy,
    query: &str,
    found: &mut Vec<Use>,
) {
    let mut nodes: Vec<&NodeInstance> = graph.nodes.values().collect();
    nodes.sort_by(|a, b| a.id.cmp(&b.id));
    found.extend(
        nodes
            .into_iter()
            .filter(|node| node_matches(node, by, query))
            .map(|node| Use {
                class: class.to_owned(),
                graph: name.to_owned(),
                id: node.id.clone(),
                kind: node.node_type.clone(),
            }),
    );
}

/// The uses in one class: its event graph, its subgraphs and, for an asset,
/// its prefab's components.
pub fn uses_in(
    class: &str,
    asset: &BlueprintAsset,
    prefab: Option<&pulsar_class::prefab::PrefabAsset>,
    by: FindBy,
    query: &str,
) -> Vec<Use> {
    let mut found = Vec::new();
    if query.is_empty() {
        return found;
    }
    graph_uses(
        class,
        "EventGraph",
        &asset.main_graph,
        by,
        query,
        &mut found,
    );
    for subgraph in &asset.subgraphs {
        graph_uses(
            class,
            &subgraph.name,
            &subgraph.graph,
            by,
            query,
            &mut found,
        );
    }
    if by == FindBy::Asset {
        let wanted = same_path_text(query);
        for component in prefab.iter().flat_map(|prefab| &prefab.components) {
            if value_names(&component.data, &wanted) {
                found.push(Use {
                    class: class.to_owned(),
                    graph: "Components".to_owned(),
                    id: component.slot_id.clone(),
                    kind: component.class_name.clone(),
                });
            }
        }
    }
    found
}

/// The class folder as the result names it.
pub fn class_label(root: &Path, class_dir: &Path) -> String {
    class_dir
        .strip_prefix(root)
        .unwrap_or(class_dir)
        .to_string_lossy()
        .replace('\\', "/")
}

/// A search of every class of a project.
#[derive(Debug, Default, Serialize)]
pub struct Found {
    pub uses: Vec<Use>,
    /// Classes that could not be read, with why.
    pub unreadable: Vec<(String, String)>,
}

/// The uses in every class of the project at `root`.
pub fn find_in_project(root: &Path, by: FindBy, query: &str) -> Found {
    let mut found = Found::default();
    for dir in project_class_dirs(root) {
        let class = class_label(root, &dir);
        match BlueprintEditorPanel::read_blueprint_files(&dir.join("graph_save.json")) {
            Ok(files) => {
                let prefab = files.prefab.ok().flatten().map(|load| load.prefab);
                found
                    .uses
                    .extend(uses_in(&class, &files.asset, prefab.as_ref(), by, query));
            }
            Err(error) => found.unreadable.push((class, error)),
        }
    }
    found
}
