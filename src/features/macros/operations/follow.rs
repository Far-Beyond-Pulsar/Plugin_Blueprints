//! The graphs of the class beyond the open ones.

use super::*;
use graphy_blueprint::SubGraph;

/// The graph of a definition as a canvas would hold it, without bringing its
/// pins up to date.
fn stored_doc(definition: &SubGraph) -> TabDoc {
    let mut doc = BlueprintEditorPanel::tab_doc_from_authored(&definition.graph);
    normalize_subgraph_boundary(&mut doc.graph, "macro_entry");
    normalize_subgraph_boundary(&mut doc.graph, "macro_exit");
    doc
}

impl BlueprintEditorPanel {
    /// Whether the macro or collapsed node `id` has an open tab.
    pub(crate) fn has_tab(&self, id: &str) -> bool {
        self.open_tabs
            .iter()
            .any(|tab| tab.id == id && !tab.is_library_macro)
    }

    /// Every graph of the class as it is now, by the id of its macro or
    /// collapsed node; the main graph, first, has none.
    pub(crate) fn class_graphs(&self, cx: &App) -> Vec<(Option<String>, GraphDescription)> {
        let shown = |tab_id: &str| {
            if let Some((_, canvas)) = self.graph_panels.iter().find(|(id, _)| id == tab_id) {
                return Some(canvas.read(cx).graph(cx).clone());
            }
            let tab = self.open_tabs.iter().find(|tab| tab.id == tab_id)?;
            tab.pending.as_ref().map(|doc| doc.graph.clone())
        };
        let main = self.open_tabs.iter().find(|tab| tab.is_main);
        let main = main
            .and_then(|tab| shown(&tab.id))
            .map(|graph| (None, graph));
        let others = self.subgraphs.iter().map(|definition| {
            let graph = self
                .has_tab(&definition.id)
                .then(|| shown(&definition.id))
                .flatten()
                .unwrap_or_else(|| stored_doc(definition).graph);
            (Some(definition.id.clone()), graph)
        });
        main.into_iter().chain(others).collect()
    }
}
