//! Searching every class of a project for a node type, a variable or an asset.

use blueprint_editor_plugin::{find_in_project, FindBy};
use graphy_blueprint::{BlueprintAsset, NodeInstance, Position};

fn node(id: &str, kind: &str) -> NodeInstance {
    NodeInstance::new(id, kind, Position { x: 0.0, y: 0.0 })
}

/// A project with a class `name` that has these nodes.
#[expect(clippy::disallowed_methods)]
fn class(root: &std::path::Path, name: &str, nodes: Vec<NodeInstance>) {
    let mut asset = BlueprintAsset::new();
    for node in nodes {
        asset.main_graph.add_node(node).unwrap();
    }
    let dir = root.join("src").join("classes").join(name);
    // Real machine: a scratch project of the test.
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("graph_save.json"),
        serde_json::to_string(&asset).unwrap(),
    )
    .unwrap();
}

#[test]
fn finds_variables_nodes_and_assets_across_classes() {
    let project = tempfile::tempdir().unwrap();
    let mut load = node("load", "load_mesh");
    load.properties.insert(
        "path".into(),
        serde_json::from_value(serde_json::json!("Content\\Door.mesh")).unwrap(),
    );
    class(
        project.path(),
        "Hero",
        vec![node("a", "get_health"), node("b", "get_healthy"), load],
    );
    class(
        project.path(),
        "Door",
        vec![
            node("c", "set_health"),
            node("d", "get_component_ref::Mesh::0"),
        ],
    );

    let find = |by, query: &str| -> Vec<(String, String)> {
        let found = find_in_project(project.path(), by, query);
        assert!(found.unreadable.is_empty(), "{:?}", found.unreadable);
        found
            .uses
            .into_iter()
            .map(|found| (found.class, found.id))
            .collect()
    };
    let at = |class: &str, id: &str| (format!("src/classes/{class}"), id.to_string());
    assert_eq!(
        find(FindBy::Variable, "health"),
        [at("Door", "c"), at("Hero", "a")]
    );
    assert!(find(FindBy::Variable, "component_ref::Mesh::0").is_empty());
    assert_eq!(find(FindBy::Node, "Load_"), [at("Hero", "load")]);
    assert_eq!(
        find(FindBy::Asset, "content/door.mesh"),
        [at("Hero", "load")]
    );
    assert!(find(FindBy::Node, "").is_empty());
}
