//! Undo/redo entries for a graph.
//!
//! Every edit is a batch of Graphy commands applied by the canvas, which hands
//! back the exact `ChangeSet` it made. An entry keeps both: the change set to
//! revert and the commands to replay.

use graphy::{ChangeSet, GraphCommand};

/// One undoable edit of a graph.
#[derive(Debug, Clone)]
pub struct Command {
    pub label: String,
    pub commands: Vec<GraphCommand>,
    pub changes: ChangeSet,
}

impl Command {
    pub fn new(label: impl Into<String>, commands: Vec<GraphCommand>, changes: ChangeSet) -> Self {
        Self {
            label: label.into(),
            commands,
            changes,
        }
    }
}

/// A graph's undo history entry. The history itself is the host's
/// (`plugin_editor_api::undo`, Pulsar-Native#931): one per graph of a
/// blueprint, shared by every view of it.
impl plugin_editor_api::UndoEntry for Command {
    fn label(&self) -> String {
        shown_label(&self.label)
    }
}

/// What an entry is called now: the Blueprint editor's own edits are named by
/// a key of its locale files, the canvas's and the shared graph edits by
/// their fixed English name. Translated when shown, so a language switch
/// applies to what is already in the history.
fn shown_label(name: &str) -> String {
    if name.starts_with("Blueprint.") {
        rust_i18n::t!(name).into_owned()
    } else {
        ui_common::canvas_edits::canvas_edit_label(name)
    }
}

/// A new graph history, kept until the editor learns its document.
pub fn new_history() -> plugin_editor_api::SharedHistory<Command> {
    std::sync::Arc::new(std::sync::Mutex::new(
        plugin_editor_api::History::with_capacity(100),
    ))
}

#[cfg(test)]
mod label_tests {
    use super::*;

    #[test]
    fn undo_names_are_translated_when_shown() {
        assert_eq!(
            shown_label("Blueprint.Undo.CollapseToNode"),
            rust_i18n::t!("Blueprint.Undo.CollapseToNode")
        );
        assert_ne!(
            shown_label("Blueprint.Undo.CollapseToNode"),
            "Blueprint.Undo.CollapseToNode"
        );
        assert_eq!(
            shown_label("Move"),
            ui_common::canvas_edits::canvas_edit_label("Move")
        );
    }
}
