//! Trait asset discovery and Blueprint implementation assignments.

pub mod events;
mod operations;
mod panel;
pub mod source;
pub(crate) mod undo;

pub(crate) use operations::{
    assign_trait, load_trait_index, unassign_missing_trait, unassign_trait,
};

pub use panel::{ImplementedTraitsRenderer, TraitAssetSummary};
