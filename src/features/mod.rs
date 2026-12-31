//! Feature modules - each feature (nodes, connections, etc.) is self-contained
//!
//! Each feature module typically contains:
//! - types.rs: Feature-specific types
//! - operations.rs: Business logic and state mutations
//! - rendering.rs: GPUI rendering code
//! - panel.rs: Dockable panel (if applicable)

pub(crate) mod class_defaults;
pub mod class_dirs;
pub mod compilation;
pub mod debug;
pub mod events;
pub mod find_uses;
pub mod macros;
pub mod prefabs;
pub mod script_problems;
pub mod traits;
pub mod types;
pub mod undo;
pub mod validation;
pub mod variables;
pub mod viewport;
