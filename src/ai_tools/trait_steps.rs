//! The traits of a class for `blueprint_inspect` and `blueprint_edit`: what
//! it implements, which methods it handles, and the two steps that change the
//! assignments. The traits that exist are those of the project's trait index.

use std::collections::BTreeSet;
use std::path::Path;

use anyhow::{anyhow, Result};
use gpui::Context;
use graphy_blueprint::BlueprintMetadata;
use pulsar_traits::conformance::{normalize_name, signature_text};
use pulsar_traits::{Declared, TraitDb, TraitIndex};
use serde::Deserialize;
use serde_json::{json, Value};

use super::class_tools::on_editor;
use crate::editor::panel::BlueprintEditorPanel;
use crate::features::traits::{assign_trait, load_trait_index, unassign_trait};

/// `add_trait` and `remove_trait`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TraitStep {
    /// Id, path, or a name that only one trait has.
    #[serde(rename = "trait")]
    name: String,
}

/// What the trait steps are made on.
pub(super) struct Traits {
    pub metadata: BlueprintMetadata,
    /// Read only for a call that has trait steps.
    pub project: Option<ProjectTraits>,
}

pub(super) struct ProjectTraits {
    pub index: TraitIndex,
    pub class_name: String,
    /// The class as it would be saved: its graphs, macros and custom events.
    pub asset: Value,
}

/// Whether one of `steps` needs the project's traits.
pub(super) fn changes_traits(steps: &[Value]) -> bool {
    steps
        .iter()
        .any(|step| step.get("add_trait").is_some() || step.get("remove_trait").is_some())
}

/// The trait index of the project of the call's class, `None` when the class
/// is in no project. Reads files on the calling thread, never on the UI's.
pub(super) fn project_index() -> Result<Option<TraitIndex>> {
    let answer = on_editor(|panel, _| {
        let root = panel.trait_project_root();
        Ok(json!({ "root": root.map(|root| root.to_string_lossy().into_owned()) }))
    })?;
    let Some(root) = answer["root"].as_str() else {
        return Ok(None);
    };
    load_trait_index(Path::new(root))
        .map(Some)
        .map_err(|error| anyhow!(error))
}

/// What one class says a trait method with this name is handled by.
#[derive(Default)]
struct Handlers {
    /// `(graph, node id)` of the placed event nodes of the method.
    nodes: Vec<(String, String)>,
    custom_event: Option<String>,
    function_macro: Option<String>,
}

impl Handlers {
    fn any(&self) -> bool {
        !self.nodes.is_empty() || self.custom_event.is_some() || self.function_macro.is_some()
    }
}

/// How `asset`, the class `class_name`, handles `method`: by the event node
/// the Add menu places for it, or by a custom event or macro of that name.
fn handlers(asset: &Value, class_name: &str, method: &str) -> Handlers {
    let node_type = format!(
        "event::on::{}",
        blueprint_compiler::qualified_event_name(class_name, method)
    );
    let wanted = normalize_name(method);
    let named = |entry: &Value| {
        entry["name"]
            .as_str()
            .filter(|name| normalize_name(name) == wanted)
            .map(str::to_owned)
    };
    let list = |key: &str| asset[key].as_array().into_iter().flatten();
    let mut found = Handlers {
        custom_event: list("local_events").find_map(named),
        function_macro: list("subgraphs")
            .filter(|graph| graph["kind"].as_str() != Some("collapsed"))
            .find_map(named),
        ..Handlers::default()
    };
    let graphs = std::iter::once(("main", &asset["main_graph"])).chain(
        list("subgraphs").map(|sub| (sub["name"].as_str().unwrap_or_default(), &sub["graph"])),
    );
    for (graph_name, graph) in graphs {
        for (id, node) in graph["nodes"].as_object().into_iter().flatten() {
            if node["node_type"].as_str() == Some(node_type.as_str()) {
                found.nodes.push((graph_name.to_owned(), id.clone()));
            }
        }
    }
    found.nodes.sort();
    found
}

/// The declared traits of `metadata`: the ids that exist, and the references
/// that name none.
fn declared(db: &TraitDb, metadata: &BlueprintMetadata) -> (Vec<String>, Vec<String>) {
    let entry = pulsar_traits::resolve_declared(
        db,
        &Declared {
            ids: metadata.implemented_trait_ids.clone(),
            paths: metadata.implemented_traits.clone(),
        },
    );
    (entry.implemented_trait_ids, entry.unresolved)
}

fn name_of(db: &TraitDb, id: &str) -> String {
    db.get(id)
        .map_or_else(|| id.to_owned(), |record| record.name.clone())
}

/// The declared trait, other than `id` itself, that extends `id`.
fn brought_by<'a>(db: &TraitDb, declared: &'a [String], id: &str) -> Option<&'a String> {
    declared
        .iter()
        .find(|other| *other != id && db.ancestors(other).iter().any(|a| a == id))
}

fn method_names(db: &TraitDb, ids: &[String]) -> BTreeSet<String> {
    ids.iter()
        .flat_map(|id| db.required_methods(id))
        .map(|(_, method)| method.name.clone())
        .collect()
}

impl Traits {
    fn project(&self) -> Result<&ProjectTraits, String> {
        self.project.as_ref().ok_or_else(|| {
            "this class is in no project, so there are no traits to choose from.".to_owned()
        })
    }

    pub(super) fn add(&mut self, step: TraitStep) -> Result<Value, String> {
        let db = self.project()?.index.db();
        let name = step.name;
        let Some(record) = db.resolve(&name) else {
            let have: Vec<&str> = db.traits().map(|t| t.name.as_str()).collect();
            return Err(format!(
                "there is no trait `{name}` (an unknown name, a name several traits have, or \
                 the trait of a plugin that is off). Traits: [{}].",
                have.join(", ")
            ));
        };
        let (ids, _) = declared(db, &self.metadata);
        if ids.contains(&record.id) {
            return Err(format!("the class already implements `{}`.", record.name));
        }
        if let Some(by) = brought_by(db, &ids, &record.id) {
            return Err(format!(
                "the class already implements `{}` through `{}`, which extends it.",
                record.name,
                name_of(db, by)
            ));
        }
        let missing: BTreeSet<&str> = std::iter::once(record.id.clone())
            .chain(db.ancestors(&record.id))
            .flat_map(|id| db.unresolved_supertraits(&id))
            .map(String::as_str)
            .collect();
        if !missing.is_empty() {
            return Err(format!(
                "`{}` needs another trait that this project does not have: {}. Is its plugin off?",
                record.name,
                missing.into_iter().collect::<Vec<_>>().join(", ")
            ));
        }
        let methods: Vec<String> = db
            .required_methods(&record.id)
            .into_iter()
            .map(|(_, method)| signature_text(method))
            .collect();
        let (id, path, name) = (record.id.clone(), record.path.clone(), record.name.clone());
        assign_trait(&mut self.metadata, &id, &path);
        Ok(json!({ "added_trait": name, "id": id, "methods": methods }))
    }

    pub(super) fn remove(&mut self, step: TraitStep) -> Result<Value, String> {
        let project = self.project.as_ref().ok_or_else(|| {
            "this class is in no project, so its traits cannot be read.".to_owned()
        })?;
        let db = project.index.db();
        let reference = step.name;
        let (ids, unresolved) = declared(db, &self.metadata);
        let record = db.resolve(&reference);

        let Some(record) = record.filter(|record| ids.contains(&record.id)) else {
            if let Some(record) = record {
                if let Some(by) = brought_by(db, &ids, &record.id) {
                    return Err(format!(
                        "`{}` comes with `{}`, which extends it: remove that one.",
                        record.name,
                        name_of(db, by)
                    ));
                }
            }
            // A trait that is gone is still listed, and can be taken out.
            if unresolved.contains(&reference) {
                unassign_trait(&mut self.metadata, &reference, None);
                return Ok(json!({ "removed_trait": reference, "missing": true }));
            }
            let have: Vec<String> = ids
                .iter()
                .map(|id| name_of(db, id))
                .chain(unresolved)
                .collect();
            return Err(format!(
                "the class does not implement `{reference}`. Its traits: [{}].",
                have.join(", ")
            ));
        };

        let id = record.id.clone();
        unassign_trait(&mut self.metadata, &id, Some(&record.path));
        // A path saved before trait ids can spell the trait another way.
        self.metadata
            .implemented_traits
            .retain(|path| db.id_for_path(path) != Some(id.as_str()));

        let (left, _) = declared(db, &self.metadata);
        let still = method_names(db, &left);
        let mut orphaned = Vec::new();
        let mut events = Vec::new();
        for method in method_names(db, std::slice::from_ref(&id)) {
            if still.contains(&method) {
                continue;
            }
            let found = handlers(&project.asset, &project.class_name, &method);
            // A custom event of the name keeps the node's event declared.
            if found.custom_event.is_none() {
                orphaned.extend(found.nodes.into_iter().map(
                    |(graph, node)| json!({ "method": method, "graph": graph, "node": node }),
                ));
            }
            if let Some(event) = found.custom_event {
                events.push(json!({ "method": method, "custom_event": event }));
            }
            if let Some(name) = found.function_macro {
                events.push(json!({ "method": method, "macro": name }));
            }
        }
        let mut answer = json!({
            "removed_trait": record.name,
            "id": id,
            "orphaned_nodes": orphaned,
            "events": events,
        });
        if !answer["orphaned_nodes"]
            .as_array()
            .is_some_and(Vec::is_empty)
        {
            answer["message"] = json!(
                "The orphaned nodes stay in the graph, and the class does not compile until \
                 they are removed or the trait is added back."
            );
        }
        if let Some(by) = brought_by(db, &left, &id) {
            answer["still_implemented_through"] = json!(name_of(db, by));
        }
        Ok(answer)
    }
}

/// The traits `blueprint_inspect` answers with.
fn describe(traits: &Traits) -> Value {
    let Some(project) = &traits.project else {
        return json!({
            "unavailable": "this class is in no project",
            "declared": traits.metadata.implemented_trait_ids,
        });
    };
    let db = project.index.db();
    let (ids, missing) = declared(db, &traits.metadata);
    let implemented: Vec<Value> = ids
        .iter()
        .filter_map(|id| db.get(id))
        .map(|record| {
            let methods: Vec<Value> = db
                .required_methods(&record.id)
                .into_iter()
                .map(|(owner, method)| {
                    let found = handlers(&project.asset, &project.class_name, &method.name);
                    let mut entry = json!({
                        "name": method.name,
                        "signature": signature_text(method),
                        "required": !method.has_default,
                        "handled": found.any(),
                    });
                    if owner.id != record.id {
                        entry["from"] = json!(owner.name);
                    }
                    if !found.nodes.is_empty() {
                        entry["nodes"] = found
                            .nodes
                            .iter()
                            .map(|(graph, node)| json!({ "graph": graph, "node": node }))
                            .collect();
                    }
                    if let Some(event) = found.custom_event {
                        entry["custom_event"] = json!(event);
                    }
                    if let Some(name) = found.function_macro {
                        entry["macro"] = json!(name);
                    }
                    entry
                })
                .collect();
            json!({
                "id": record.id,
                "name": record.name,
                "path": record.path,
                "methods": methods,
            })
        })
        .collect();
    let available: Vec<Value> = db
        .traits()
        .map(|record| json!({ "id": record.id, "name": record.name }))
        .collect();
    json!({
        "count": implemented.len(),
        "items": implemented,
        "missing": missing,
        "available": { "count": available.len(), "items": available },
    })
}

impl BlueprintEditorPanel {
    /// The class's traits as the steps change them. With an `index` the class
    /// is captured too, as a save would (no file is read or written).
    pub(super) fn trait_copy(
        &self,
        index: Option<TraitIndex>,
        cx: &Context<Self>,
    ) -> Result<Traits, String> {
        let project = match index {
            Some(index) => {
                let asset = self.to_blueprint_asset(cx)?;
                Some(ProjectTraits {
                    index,
                    class_name: self.trait_event_class_name(),
                    asset: serde_json::to_value(&asset).map_err(|error| error.to_string())?,
                })
            }
            None => None,
        };
        Ok(Traits {
            metadata: self.blueprint_metadata.clone(),
            project,
        })
    }

    /// The `traits` of `blueprint_inspect`. A trait index that could not be
    /// read is said there, and the rest of the class is still answered.
    pub(super) fn inspect_traits(
        &self,
        index: Result<Option<TraitIndex>, String>,
        cx: &Context<Self>,
    ) -> Value {
        match index.and_then(|index| self.trait_copy(index, cx)) {
            Ok(traits) => describe(&traits),
            Err(error) => json!({
                "unavailable": error,
                "declared": self.blueprint_metadata.implemented_trait_ids,
            }),
        }
    }
}
