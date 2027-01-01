//! The errors and warnings of the latest compile in the Problems panel
//! (`pulsar_findings`): one source per open editor, one entry per node.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use pulsar_findings::{Action, Callback, Category, Finding, Location, Severity};

use super::report::{CompileProblem, CompileReport, NodeAt};
use crate::editor::panel::BlueprintEditorPanel;

/// An editor's compile entries, gone when the editor is.
pub(crate) struct CompileFindings {
    source: String,
    /// What their buttons send to the editor.
    send: Arc<dyn Fn(NodeAt) + Send + Sync>,
}

impl Drop for CompileFindings {
    fn drop(&mut self) {
        pulsar_findings::publish(&self.source, Vec::new());
    }
}

impl CompileFindings {
    /// The entries of the editor being made in `cx`.
    pub(crate) fn new(
        window: &mut gpui::Window,
        cx: &mut gpui::Context<BlueprintEditorPanel>,
    ) -> Self {
        let (requests, incoming) = smol::channel::unbounded::<NodeAt>();
        cx.spawn_in(window, async move |this, cx| {
            while let Ok(at) = incoming.recv().await {
                if this
                    .update_in(cx, |this, window, cx| {
                        this.show_compiled_node(&at, window, cx)
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        Self {
            source: format!("Blueprint compile#{}", cx.entity_id().as_u64()),
            send: Arc::new(move |at| {
                let _ = requests.try_send(at);
            }),
        }
    }

    /// Replaces the entries with those of `report`: none for a clean compile.
    pub(crate) fn publish(&self, report: &CompileReport, class_dir: Option<&Path>) {
        pulsar_findings::publish(&self.source, of(report, class_dir, &self.send));
    }
}

fn of(
    report: &CompileReport,
    class_dir: Option<&Path>,
    send: &Arc<dyn Fn(NodeAt) + Send + Sync>,
) -> Vec<Finding> {
    let class = class_dir
        .and_then(crate::features::class_dirs::class_name_of)
        .unwrap_or_default();
    let dir = class_dir
        .map(|dir| dir.display().to_string())
        .unwrap_or_default();
    let mut found = Vec::new();
    for (kind, severity, problems) in [
        ("error", Severity::Error, &report.errors),
        ("warning", Severity::Warning, &report.warnings),
    ] {
        // One entry for a node, however much is wrong with it. Problems that
        // name no node share one.
        let mut by_node: BTreeMap<String, Vec<&CompileProblem>> = BTreeMap::new();
        for problem in problems {
            let node = problem.at.as_ref().map_or_else(String::new, |at| {
                // The calls too: one macro's node is wrong in each place.
                let graph = at.graph.as_ref().map_or("main", |(id, _)| id.as_str());
                format!("{graph}|{}|{}", at.calls.join("/"), at.node)
            });
            by_node.entry(node).or_default().push(problem);
        }
        for (node, problems) in by_node {
            let key = format!("{dir}|{kind}|{node}");
            let title = problems[0].message.lines().next().unwrap_or_default();
            let mut detail: Vec<String> = problems
                .iter()
                .map(|problem| problem.message.clone())
                .collect();
            detail.push(rust_i18n::t!("Blueprint.Compile.FindingHint").to_string());
            let mut finding = Finding::new(key.clone(), Category::Code, severity, title.to_owned())
                .detail(detail.join("\n"))
                .subject(class.clone());
            if let Some(class_dir) = class_dir {
                finding = finding.location(Location::File {
                    path: class_dir.join(blueprint_compiler::GRAPH_FILE),
                    line: 0,
                    column: 0,
                });
            }
            if let Some(at) = problems[0].at.clone() {
                let send = send.clone();
                finding = finding.action(
                    rust_i18n::t!("Blueprint.Orphan.ShowNode").to_string(),
                    Action::Run(Callback::new(format!("{key}|show"), move || {
                        send(at.clone())
                    })),
                );
            }
            found.push(finding);
        }
    }
    found
}

impl BlueprintEditorPanel {
    /// A Problems panel button of a compile entry was pressed.
    fn show_compiled_node(
        &mut self,
        at: &NodeAt,
        window: &mut gpui::Window,
        cx: &mut gpui::Context<Self>,
    ) {
        let tab = match &at.graph {
            None => self
                .open_tabs
                .iter()
                .find(|tab| tab.is_main)
                .map(|tab| tab.id.clone()),
            Some((id, _)) => {
                // A library's macro opens in the library's editor.
                self.open_macro_from_instance(id, window, cx);
                Some(id.clone())
            }
        };
        let Some(tab) = tab else {
            return;
        };
        if let Some(index) = self.open_tabs.iter().position(|open| open.id == tab) {
            self.switch_to_tab(index, window, cx);
            // The Viewport may be in front of a graph that is already the
            // active one.
            self.activate_graph_workspace_tab(index, window, cx);
        }
        let canvas = self
            .graph_panels
            .iter()
            .find(|(id, _)| *id == tab)
            .map(|(_, canvas)| canvas.clone());
        if let Some(canvas) = canvas {
            let node = at.node.clone();
            canvas.update(cx, |canvas, cx| {
                canvas.run_node_request(
                    crate::features::events::retarget::NodeRequest::Show { node },
                    cx,
                )
            });
        }
    }
}
