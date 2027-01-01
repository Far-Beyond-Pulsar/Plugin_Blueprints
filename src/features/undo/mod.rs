//! Undo/redo entries for a graph, and how they line up with the edits of the
//! class beside its graphs ([`class`]).
//!
//! Every edit is a batch of Graphy commands applied by the canvas, which hands
//! back the exact `ChangeSet` it made. An entry keeps both: the change set to
//! revert and the commands to replay.

pub(crate) mod class;
mod edits;

use std::sync::atomic::{AtomicU64, Ordering};

use graphy::{ChangeSet, GraphCommand};
use plugin_editor_api::{undo::lock, HistoryView, SharedHistory};

use class::ClassEdit;

/// One undoable edit of a graph.
#[derive(Debug, Clone)]
pub struct Command {
    pub label: String,
    pub commands: Vec<GraphCommand>,
    pub changes: ChangeSet,
    /// Its place among the editor's edits ([`next_order`]).
    order: u64,
    /// When it was last taken back, in the same count; 0 before that.
    pub(crate) undone: u64,
}

impl Command {
    pub fn new(label: impl Into<String>, commands: Vec<GraphCommand>, changes: ChangeSet) -> Self {
        Self {
            label: label.into(),
            commands,
            changes,
            order: next_order(),
            undone: 0,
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

/// Where an edit made now stands among all others: later is higher.
pub(crate) fn next_order() -> u64 {
    static LAST: AtomicU64 = AtomicU64::new(0);
    LAST.fetch_add(1, Ordering::Relaxed) + 1
}

/// Which history an edit is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Which {
    Graph,
    Class,
}

/// The history of the graph in front and that of the class beside its graphs
/// as the one the user sees: Undo takes back the later edit of the two, and Redo
/// makes the earlier one again.
pub(crate) struct Timeline {
    pub(crate) graph: Option<SharedHistory<Command>>,
    pub(crate) class: SharedHistory<ClassEdit>,
}

impl Timeline {
    /// The history the next Undo acts on.
    pub(crate) fn to_undo(&self) -> Option<Which> {
        let graph = self
            .graph
            .as_ref()
            .and_then(|graph| lock(graph).undo_entries().next_back().map(|e| e.order));
        let class = lock(&self.class)
            .undo_entries()
            .next_back()
            .map(|e| e.order);
        match (graph, class) {
            (Some(graph), Some(class)) if graph > class => Some(Which::Graph),
            (_, Some(_)) => Some(Which::Class),
            (Some(_), None) => Some(Which::Graph),
            (None, None) => None,
        }
    }

    /// The history the next Redo acts on.
    pub(crate) fn to_redo(&self) -> Option<Which> {
        let graph = self
            .graph
            .as_ref()
            .and_then(|graph| lock(graph).redo_entries().next().map(|e| e.order));
        let class = lock(&self.class).redo_entries().next().map(|e| e.order);
        match (graph, class) {
            (Some(graph), Some(class)) if graph < class => Some(Which::Graph),
            (_, Some(_)) => Some(Which::Class),
            (Some(_), None) => Some(Which::Graph),
            (None, None) => None,
        }
    }

    fn view(&self, which: Which) -> Option<&dyn HistoryView> {
        match which {
            Which::Graph => self.graph.as_deref().map(|graph| graph as _),
            Which::Class => Some(&*self.class),
        }
    }
}

impl HistoryView for Timeline {
    fn can_undo(&self) -> bool {
        self.to_undo().is_some()
    }

    fn can_redo(&self) -> bool {
        self.to_redo().is_some()
    }

    fn undo_label(&self) -> Option<String> {
        self.view(self.to_undo()?)?.undo_label()
    }

    fn redo_label(&self) -> Option<String> {
        self.view(self.to_redo()?)?.redo_label()
    }

    fn is_dirty(&self) -> bool {
        [Which::Graph, Which::Class]
            .into_iter()
            .filter_map(|which| self.view(which))
            .any(HistoryView::is_dirty)
    }

    fn revision(&self) -> u64 {
        [Which::Graph, Which::Class]
            .into_iter()
            .filter_map(|which| self.view(which))
            .map(HistoryView::revision)
            .sum()
    }
}

/// Every history of a class: its open graphs and the rest of it. Where
/// [`Timeline`] follows the graph in front, this one takes the last edit of the
/// class wherever it was made, which is what a tool steps through.
pub(crate) struct ClassHistories {
    /// By the id of the graph's tab.
    pub(crate) graphs: Vec<(String, SharedHistory<Command>)>,
    pub(crate) class: SharedHistory<ClassEdit>,
}

/// The history a step of [`ClassHistories`] acts on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Target {
    Graph(String),
    Class,
}

/// The next entry of one history: where it stands, when it was taken back, and
/// what it is called.
struct Next {
    target: Target,
    order: u64,
    undone: u64,
    label: String,
}

impl ClassHistories {
    /// The entry each history would give next, to Redo when `forward`.
    fn next(&self, forward: bool) -> Vec<Next> {
        use plugin_editor_api::UndoEntry as _;
        let graphs = self.graphs.iter().filter_map(|(id, history)| {
            let history = lock(history);
            let entry = if forward {
                history.redo_entries().next()
            } else {
                history.undo_entries().next_back()
            };
            entry.map(|entry| Next {
                target: Target::Graph(id.clone()),
                order: entry.order,
                undone: entry.undone,
                label: entry.label(),
            })
        });
        let history = lock(&self.class);
        let entry = if forward {
            history.redo_entries().next()
        } else {
            history.undo_entries().next_back()
        };
        let class = entry.map(|entry| Next {
            target: Target::Class,
            order: entry.order,
            undone: entry.undone,
            label: entry.label(),
        });
        graphs.chain(class).collect()
    }

    /// The last edit of the class: what Undo takes back, and its label.
    pub(crate) fn last_edit(&self) -> Option<(Target, String)> {
        let last = self.next(false).into_iter().max_by_key(|next| next.order)?;
        Some((last.target, last.label))
    }

    /// What was taken back last, unless an edit was made since: a history
    /// other than the one of that edit still holds it, but it is past.
    pub(crate) fn last_undone(&self) -> Option<(Target, String)> {
        let last = self.next(true).into_iter().max_by_key(|next| next.undone)?;
        let edited = self.next(false).iter().any(|next| next.order > last.undone);
        (!edited).then_some((last.target, last.label))
    }

    /// Which histories there are and where each stands: another value after
    /// every edit.
    pub(crate) fn stamp(&self) -> Vec<(String, usize, u64)> {
        let graphs = self.graphs.iter().map(|(id, history)| {
            let address = std::sync::Arc::as_ptr(history) as usize;
            (id.clone(), address, lock(history).revision())
        });
        let address = std::sync::Arc::as_ptr(&self.class) as usize;
        let class = (String::new(), address, lock(&self.class).revision());
        graphs.chain([class]).collect()
    }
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
