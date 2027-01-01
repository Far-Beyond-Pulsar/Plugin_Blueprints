//! Every graph of the class follows a change of a macro's pins: the macro's own
//! Entry and Exit, and each call of it, also in graphs that have no tab.

use super::*;
use crate::features::undo::class::GraphStep;
use graphy::{ChangeSet, Connection};
use graphy_blueprint::{SubGraph, SubGraphKind};

/// What brings `graph` in line with the pins of `macro_def`: the calls of it,
/// and its Entry and Exit if `graph` is the macro's own.
pub(crate) fn pin_follow_commands(
    graph: &GraphDescription,
    is_own_graph: bool,
    macro_def: &SubGraph,
    subgraphs: &[SubGraph],
) -> Vec<GraphCommand> {
    let mut commands = if is_own_graph {
        boundary_sync_commands(graph, macro_def)
    } else {
        Vec::new()
    };
    commands.extend(instance_sync_commands(graph, macro_def, subgraphs));
    commands
}

/// The wires of `graph` that end at a pin `commands` take away.
pub(crate) fn wires_dropped(
    graph: &GraphDescription,
    commands: &[GraphCommand],
) -> Vec<Connection> {
    let gone = |node: &str, pin: &str, output: bool| {
        commands.iter().any(|command| match command {
            GraphCommand::SetPins {
                node: changed,
                inputs,
                outputs,
            } => {
                let pins = if output { outputs } else { inputs };
                changed == node && !pins.iter().any(|kept| kept.id == pin)
            }
            _ => false,
        })
    };
    graph
        .connections
        .iter()
        .filter(|c| {
            gone(&c.source_node, &c.source_pin, true) || gone(&c.target_node, &c.target_pin, false)
        })
        .cloned()
        .collect()
}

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

    /// Change the definitions of the graphs that have no tab. Called within the
    /// class edit that changed the pins, so that undo brings them back. Returns
    /// what was done to each, for a canvas opened on it before that undo.
    pub(crate) fn follow_pins_in_closed_graphs(&mut self, macro_id: &str) -> Vec<GraphStep> {
        let Some(macro_def) = self.subgraphs.iter().find(|s| s.id == macro_id).cloned() else {
            return Vec::new();
        };
        let subgraphs = self.subgraphs.clone();
        let mut steps = Vec::new();
        for definition in &subgraphs {
            if self.has_tab(&definition.id) {
                continue;
            }
            let mut doc = stored_doc(definition);
            let own = definition.id == macro_id;
            let commands = pin_follow_commands(&doc.graph, own, &macro_def, &subgraphs);
            if commands.is_empty() {
                continue;
            }
            let mut changes = ChangeSet::default();
            for command in &commands {
                match command.apply(&mut doc.graph) {
                    Ok(made) => changes.changes.extend(made.changes),
                    Err(why) => tracing::warn!("a closed graph could not follow: {why}"),
                }
            }
            if let Some(stored) = self.subgraphs.iter_mut().find(|s| s.id == definition.id) {
                stored.graph = crate::io::canvas_doc::to_authored(&doc.graph, &doc.sidecar);
            }
            steps.push(GraphStep {
                tab: definition.id.clone(),
                commands,
                changes,
            });
        }
        steps
    }

    /// The same for the graphs that have a tab, as part of the undo step `edit`.
    pub(crate) fn follow_pins_in_open_graphs(
        &mut self,
        macro_id: &str,
        edit: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        let Some(macro_def) = self
            .subgraphs
            .iter()
            .find(|m| m.id == macro_id && m.kind == SubGraphKind::Macro)
            .cloned()
        else {
            return;
        };
        self.sync_profile_data();
        let subgraphs = self.subgraphs.clone();

        for tab in self.open_tabs.iter_mut() {
            let own = tab.id == macro_id;
            if let Some(doc) = tab.pending.as_mut() {
                let commands = pin_follow_commands(&doc.graph, own, &macro_def, &subgraphs);
                apply_to_doc(doc, &commands);
            }
        }

        // Deferred: this can be called from within a canvas update (the "Add
        // pin" button).
        for (id, canvas) in self.graph_panels.clone() {
            let (macro_def, subgraphs) = (macro_def.clone(), subgraphs.clone());
            let own = id == macro_id;
            cx.defer(move |cx| {
                canvas.update(cx, |canvas, cx| {
                    let commands =
                        pin_follow_commands(canvas.graph(cx), own, &macro_def, &subgraphs);
                    canvas.apply_system(edit, "Sync macro pins", commands, cx);
                });
            });
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use graphy::{NodeInstance, Position};

    #[test]
    fn only_the_wires_of_a_pin_that_goes_are_dropped() {
        let pin = |id: &str, kind: PinType| pin_instance(id, id, DataType::typed("f32"), kind);
        let mut graph = GraphDescription::new("g");
        let mut call = NodeInstance::new("call", "macro:m", Position::new(0.0, 0.0));
        call.inputs = vec![pin("a", PinType::Input), pin("b", PinType::Input)];
        graph.add_node(call);
        graph.add_connection(Connection::data("x", "out", "call", "a"));
        graph.add_connection(Connection::data("y", "out", "call", "b"));
        let commands = [GraphCommand::SetPins {
            node: "call".into(),
            inputs: vec![pin("a", PinType::Input)],
            outputs: Vec::new(),
        }];
        let dropped = wires_dropped(&graph, &commands);
        assert_eq!(dropped.len(), 1);
        assert_eq!(dropped[0].source_node, "y");
    }
}
