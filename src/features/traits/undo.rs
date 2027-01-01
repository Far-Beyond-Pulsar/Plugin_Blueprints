//! The class's traits as the items of one list of a class undo step
//! ([`crate::features::undo::class::Part::Traits`]).

use graphy_blueprint::BlueprintMetadata;
use serde_json::{json, Value};

use crate::features::undo::class::Items;

/// One item per declared id, with the path stored beside it, then one per path
/// that belongs to none of the ids. `path_of` is a trait's current path.
pub(crate) fn items(
    metadata: &BlueprintMetadata,
    path_of: impl Fn(&str) -> Option<String>,
) -> Items {
    let mut paired = Vec::new();
    let mut items: Items = metadata
        .implemented_trait_ids
        .iter()
        .map(|id| {
            let path = path_of(id).filter(|path| metadata.implemented_traits.contains(path));
            paired.extend(path.clone());
            (id.clone(), json!({ "path": path }))
        })
        .collect();
    items.extend(
        metadata
            .implemented_traits
            .iter()
            .filter(|path| !paired.contains(path))
            // An id can itself be `path:<path>`, so a lone path is marked by a
            // character no id has.
            .map(|path| (format!("\0{path}"), json!({ "only_path": path }))),
    );
    items
}

/// Make the declarations of `metadata` those of `items`.
pub(crate) fn put(metadata: &mut BlueprintMetadata, items: Items) {
    let mut ids = Vec::new();
    let mut paths = Vec::new();
    for (id, value) in items {
        match value.get("only_path").and_then(Value::as_str) {
            Some(path) => paths.push(path.to_owned()),
            None => {
                ids.push(id);
                paths.extend(value["path"].as_str().map(str::to_owned));
            }
        }
    }
    for list in [&mut ids, &mut paths] {
        list.sort();
        list.dedup();
    }
    metadata.implemented_trait_ids = ids;
    metadata.implemented_traits = paths;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn declarations_survive_the_round_trip_through_items() {
        let metadata = BlueprintMetadata {
            implemented_trait_ids: vec!["path:a.trait.json".into(), "pulsar.GameMode".into()],
            implemented_traits: vec!["a.trait.json".into(), "gone.trait.json".into()],
            ..Default::default()
        };
        let path_of = |id: &str| (id == "path:a.trait.json").then(|| "a.trait.json".to_owned());
        let listed = items(&metadata, path_of);
        assert_eq!(listed.len(), 3);
        let mut read = BlueprintMetadata::default();
        put(&mut read, listed);
        assert_eq!(read.implemented_trait_ids, metadata.implemented_trait_ids);
        assert_eq!(read.implemented_traits, metadata.implemented_traits);
    }
}
