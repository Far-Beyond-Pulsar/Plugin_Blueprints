//! Compilation feature - Compiling blueprints to Rust code
//!
//! This module handles:
//! - Compiling graphs to Rust source code
//! - Converting between BlueprintGraph and GraphDescription formats
//! - Compilation status tracking and history

pub mod compiler;
pub mod conversion;
pub(crate) mod findings;
pub(crate) mod report;
mod trait_contracts;
