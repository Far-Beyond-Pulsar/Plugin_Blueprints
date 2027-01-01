//! Main editor state container and lifecycle management.
//!
//! This module contains the BlueprintEditorPanel - the central state container
//! for the blueprint editor, along with workspace, tabs, and toolbar.

pub mod canvas_render;
pub mod canvas_view;
pub mod graph_canvas_panel;
mod keys;
pub mod panel;
pub mod panel_render;
pub(crate) mod placing;
mod sharing;
pub mod tabs;
pub mod toolbar;
pub mod undo_ops;
pub mod viewport_panel;
pub mod workspace;
pub mod workspace_panels;

pub use tabs::GraphTab;
