//! The class's traits as the items of one list of a class undo step
//! ([`crate::features::undo::class::Part::Traits`]).
//!
//! Each declared id and each stored path is an item of its own. Which path
//! belongs to which id is not asked: that takes the project's traits, which may
//! be gone or unreadable when the step is taken.

use graphy_blueprint::BlueprintMetadata;
use serde_json::{json, Value};

use crate::features::undo::class::Items;

/// An id can itself be `path:<path>`, so each item is marked by its list with a
/// character no id or path has.
const ID: &str = "id\0";
const PATH: &str = "path\0";

pub(crate) fn items(metadata: &BlueprintMetadata) -> Items {
    let item = |mark: &str, entry: &String| (format!("{mark}{entry}"), json!(entry));
    let ids = metadata.implemented_trait_ids.iter().map(|id| item(ID, id));
    let paths = metadata.implemented_traits.iter().map(|p| item(PATH, p));
    ids.chain(paths).collect()
}

/// Make the declarations of `metadata` those of `items`.
pub(crate) fn put(metadata: &mut BlueprintMetadata, items: Items) {
    let of = |mark: &str| -> Vec<String> {
        let mut list: Vec<String> = items
            .iter()
            .filter(|(key, _)| key.starts_with(mark))
            .filter_map(|(_, value)| value.as_str().map(str::to_owned))
            .collect::<Vec<_>>();
        list.sort();
        list.dedup();
        list
    };
    metadata.implemented_trait_ids = of(ID);
    metadata.implemented_traits = of(PATH);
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
        let listed = items(&metadata);
        assert_eq!(listed.len(), 4);
        let mut read = BlueprintMetadata::default();
        put(&mut read, listed);
        assert_eq!(read.implemented_trait_ids, metadata.implemented_trait_ids);
        assert_eq!(read.implemented_traits, metadata.implemented_traits);
    }
}
