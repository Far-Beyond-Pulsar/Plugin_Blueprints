//! The graph a node tool works in: the main graph of the class, or the macro or
//! collapsed node that its `graph` argument names. The editor's side of that
//! choice is here, and every node tool goes through it.

use gpui::*;
use graphy::GraphDescription;
use graphy_blueprint::{SubGraph, SubGraphKind};
use serde_json::{json, Value};
use ui::dock::DockPlacement;

use crate::editor::graph_canvas_panel::GraphCanvasPanel;
use crate::editor::panel::BlueprintEditorPanel;

const NOT_DRAWN: &str = "The Blueprint graph has not drawn yet: the editor builds its canvas on \
                         its first frame. Bring the tab to the front and move the mouse over it, \
                         then retry.";

/// A macro or collapsed node that `graph` can name.
#[derive(Clone, Debug)]
pub(crate) struct GraphRef {
    pub id: String,
    pub name: String,
    pub kind: SubGraphKind,
    /// From a macro library: read, never changed.
    pub library: bool,
}

impl GraphRef {
    fn new(definition: &SubGraph, library: bool) -> Self {
        Self {
            id: definition.id.clone(),
            name: definition.name.clone(),
            kind: definition.kind,
            library,
        }
    }

    fn kind_name(&self) -> &'static str {
        match self.kind {
            SubGraphKind::Macro => "macro",
            SubGraphKind::Collapsed => "collapsed",
        }
    }

    pub(crate) fn to_json(&self) -> Value {
        json!({
            "graph": self.id,
            "name": self.name,
            "kind": self.kind_name(),
            "read_only": self.library,
        })
    }

    fn listed(&self) -> String {
        let from = if self.library {
            ", library, read only"
        } else {
            ""
        };
        format!("`{}` ({}, {}{from})", self.id, self.name, self.kind_name())
    }
}

/// What the editor answers a read of a graph with.
pub(crate) struct CanvasRead {
    pub graph: GraphDescription,
    /// Every graph `graph` can name, the class's own first.
    pub graphs: Vec<GraphRef>,
}

fn list<'a>(graphs: impl Iterator<Item = &'a GraphRef>) -> String {
    graphs.map(GraphRef::listed).collect::<Vec<_>>().join(", ")
}

/// The one of `graphs` that `name` is: its id, or its name when only one of
/// them has it.
fn find_graph(graphs: &[GraphRef], name: &str) -> Result<GraphRef, String> {
    if let Some(found) = graphs.iter().find(|graph| graph.id == name) {
        return Ok(found.clone());
    }
    let named: Vec<&GraphRef> = graphs.iter().filter(|graph| graph.name == name).collect();
    // The class's own comes before a library's of the same name.
    let own: Vec<&&GraphRef> = named.iter().filter(|graph| !graph.library).collect();
    match (own.as_slice(), named.as_slice()) {
        ([one], _) => return Ok((**one).clone()),
        ([], [one]) => return Ok((*one).clone()),
        _ => {}
    }
    Err(if !named.is_empty() {
        format!(
            "More than one graph is named `{name}`. Nothing was read or changed. Give `graph` \
             one of these ids: {}.",
            list(named.into_iter())
        )
    } else if graphs.is_empty() {
        format!(
            "No macro or collapsed node is named `{name}`, and this Blueprint has none. Nothing \
             was read or changed. Omit `graph` for the main graph."
        )
    } else {
        format!(
            "No macro or collapsed node is named `{name}`. Nothing was read or changed. `graph` \
             takes one of: {}. Omit it for the main graph.",
            list(graphs.iter())
        )
    })
}

impl BlueprintEditorPanel {
    /// Every macro and collapsed node of the class, then the macros of the
    /// libraries.
    fn tool_graphs(&self) -> Vec<GraphRef> {
        let own = self.subgraphs.iter().map(|s| GraphRef::new(s, false));
        let mut library: Vec<GraphRef> = self
            .library_manager
            .get_libraries()
            .values()
            .flat_map(|library| &library.subgraphs)
            .filter(|s| !self.subgraphs.iter().any(|own| own.id == s.id))
            .map(|s| GraphRef::new(s, true))
            .collect();
        library.sort_by(|a, b| (&a.name, &a.id).cmp(&(&b.name, &b.id)));
        own.chain(library).collect()
    }

    /// The canvas to work on: the main graph's, or that of the macro or
    /// collapsed node `graph` names, opened in its tab if it has none. The tab
    /// in front and the keyboard focus stay where they are. A tab opened here
    /// is closed again if the call fails ([`Self::end_tool_call`]).
    pub(crate) fn tool_canvas(
        &mut self,
        graph: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Entity<GraphCanvasPanel>, String> {
        let main = self.main_canvas().cloned();
        let Some(name) = graph else {
            let main = main.ok_or_else(|| NOT_DRAWN.to_owned())?;
            bring_up_to_date(&main, cx);
            return Ok(main);
        };
        let found = find_graph(&self.tool_graphs(), name)?;
        if found.library {
            return Err(never_changed(&found));
        }
        let canvas = match self.canvas_of(&found.id).cloned() {
            Some(canvas) => {
                self.show_closed_tab(&found.id, &canvas, window, cx);
                canvas
            }
            None => {
                if main.is_none() {
                    return Err(NOT_DRAWN.to_owned());
                }
                self.open_graph_behind(&found.id, window, cx);
                self.canvas_of(&found.id)
                    .cloned()
                    .ok_or_else(|| format!("The tab of `{}` could not be opened.", found.name))?
            }
        };
        bring_up_to_date(&canvas, cx);
        Ok(canvas)
    }

    /// The graph a tool reads. A macro or collapsed node that is not open is
    /// read from its definition, and no tab is opened: an edit opens it when it
    /// is applied. With `edit`, a graph that cannot be changed is refused.
    pub(crate) fn tool_read(
        &mut self,
        graph: Option<&str>,
        edit: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<CanvasRead, String> {
        let graphs = self.tool_graphs();
        let graph = match graph {
            None => {
                let canvas = self.tool_canvas(None, window, cx)?;
                canvas.read(cx).graph(cx).clone()
            }
            Some(name) => {
                let named = find_graph(&graphs, name)?;
                if edit && named.library {
                    return Err(never_changed(&named));
                }
                self.graph_without_opening(&named, cx)?
            }
        };
        Ok(CanvasRead { graph, graphs })
    }

    /// The graph of `named` as its tab shows it, or would show it.
    fn graph_without_opening(
        &self,
        named: &GraphRef,
        cx: &mut Context<Self>,
    ) -> Result<GraphDescription, String> {
        if !named.library {
            if let Some(canvas) = self.canvas_of(&named.id) {
                bring_up_to_date(canvas, cx);
                return Ok(canvas.read(cx).graph(cx).clone());
            }
            let pending = self.open_tabs.iter().find(|tab| tab.id == named.id);
            if let Some(doc) = pending.and_then(|tab| tab.pending.as_ref()) {
                return Ok(doc.graph.clone());
            }
        }
        let definition = if named.library {
            self.library_manager.get_subgraph(&named.id)
        } else {
            self.subgraphs.iter().find(|s| s.id == named.id)
        };
        let definition =
            definition.ok_or_else(|| format!("The definition of `{}` is gone.", named.name))?;
        let mut graph = Self::opened_doc(definition).graph;
        // As its canvas will have it once `tool_canvas` opens it: an edit is
        // compared with that.
        if let (false, Some(main)) = (named.library, self.main_canvas()) {
            for command in main.read(cx).follow_commands(&graph) {
                let _ = command.apply(&mut graph);
            }
        }
        Ok(graph)
    }

    /// Open the tab of the macro or collapsed node `id`, as a person does.
    fn open_graph_behind(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let new = !self.open_tabs.iter().any(|tab| tab.id == id);
        self.keeping_front(window, cx, |editor, window, cx| {
            editor.open_macro_tab(id, window, cx);
        });
        if new {
            self.tool_tabs.push((id.to_owned(), true));
        }
    }

    /// Put `canvas` back in the dock if the person closed its tab there: the
    /// editor keeps the canvas, and an edit of it must have a tab to show it.
    fn show_closed_tab(
        &mut self,
        id: &str,
        canvas: &Entity<GraphCanvasPanel>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(workspace) = self.workspace.clone() else {
            return;
        };
        let dock_area = workspace.read(cx).dock_area().clone();
        let docked = dock_area.read(cx).tab_panels(cx).iter().any(|(_, tabs)| {
            let tabs = tabs.read(cx);
            tabs.index_of_panel_by_entity_id(canvas.entity_id())
                .is_some()
        });
        if docked {
            return;
        }
        self.keeping_front(window, cx, |_, window, cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.add_panel(canvas.clone(), DockPlacement::Center, window, cx);
            });
        });
        self.tool_tabs.push((id.to_owned(), false));
    }

    /// A call of a tool is over. The tabs it opened stay, unless it failed: a
    /// refused call leaves the editor as it was.
    pub(crate) fn end_tool_call(
        &mut self,
        failed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let opened = std::mem::take(&mut self.tool_tabs);
        if !failed || opened.is_empty() {
            return;
        }
        self.keeping_front(window, cx, |editor, window, cx| {
            for (id, new) in opened {
                if new {
                    editor.open_tabs.retain(|tab| tab.id != id);
                    editor.graph_workspace_tabs_dirty = true;
                    editor.refresh_graph_workspace_tabs(window, cx);
                    continue;
                }
                let canvas = editor.canvas_of(&id).cloned();
                if let (Some(canvas), Some(workspace)) = (canvas, editor.workspace.clone()) {
                    workspace.update(cx, |workspace, cx| {
                        workspace.remove_panel(canvas, DockPlacement::Center, window, cx);
                    });
                }
            }
        });
        cx.notify();
    }

    /// Change the tabs with `change`, and then put the one in front and the
    /// keyboard focus back where they were.
    fn keeping_front(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>),
    ) {
        let Some(workspace) = self.workspace.clone() else {
            return;
        };
        let shown = self
            .open_tabs
            .get(self.active_tab_index)
            .map(|tab| tab.id.clone());
        let focused = window.focused(cx);
        let dock_area = workspace.read(cx).dock_area().clone();
        let mut front = Vec::new();
        for (_, tabs) in dock_area.read(cx).tab_panels(cx) {
            if let Some(panel) = tabs.read(cx).active_panel(cx) {
                front.push((tabs, panel.panel_id(cx)));
            }
        }
        change(self, window, cx);
        let shown = shown.and_then(|id| self.open_tabs.iter().position(|tab| tab.id == id));
        if let Some(index) = shown {
            self.active_tab_index = index;
        }
        for (tabs, panel) in front {
            tabs.update(cx, |tabs, cx| {
                if let Some(index) = tabs.index_of_panel_by_entity_id(panel) {
                    tabs.set_active_tab(index, window, cx);
                }
            });
        }
        if let Some(focused) = focused {
            focused.focus(window, cx);
        }
    }
}

fn never_changed(found: &GraphRef) -> String {
    format!(
        "`{}` is a macro from a library: it can be read and is never changed. Nothing was changed.",
        found.name
    )
}

/// A canvas that has not drawn since the class changed still has the old pins:
/// bring its nodes up to date before a tool looks at them. Not waiting for the
/// catalogue, which opening a tab reloads: a node it does not know yet stays.
fn bring_up_to_date(canvas: &Entity<GraphCanvasPanel>, cx: &mut App) {
    canvas.update(cx, |canvas, cx| canvas.reconcile_family_nodes(cx));
}

#[cfg(test)]
mod tests {
    // Named one by one: a glob would bring in gpui's own `test` attribute.
    use super::{find_graph, GraphRef};
    use crate::editor::panel::BlueprintEditorPanel;
    use gpui::AppContext as _;
    use graphy_blueprint::SubGraphKind;
    use serde_json::{json, Value};
    use std::path::PathBuf;

    fn graph_ref(id: &str, name: &str, library: bool) -> GraphRef {
        GraphRef {
            id: id.into(),
            name: name.into(),
            kind: SubGraphKind::Macro,
            library,
        }
    }

    #[test]
    fn a_graph_is_named_by_id_or_by_a_name_only_one_has() {
        let graphs = [
            graph_ref("a", "Open", false),
            graph_ref("b", "Shut", false),
            graph_ref("c", "Shut", false),
            graph_ref("d", "Open", true),
        ];
        assert_eq!(find_graph(&graphs, "c").unwrap().id, "c");
        assert_eq!(find_graph(&graphs, "Open").unwrap().id, "a");
        let error = find_graph(&graphs, "Shut").unwrap_err();
        assert!(error.contains("`b`") && error.contains("`c`"), "{error}");
        let error = find_graph(&graphs, "Lock").unwrap_err();
        assert!(
            error.contains("Nothing was read or changed") && error.contains("`d`"),
            "{error}"
        );
        assert!(find_graph(&[], "Lock").unwrap_err().contains("has none"));
    }

    /// An editor in a window, answering the tools, with one macro and one
    /// library macro that are not open.
    struct Editor<'a> {
        class: PathBuf,
        panel: gpui::Entity<BlueprintEditorPanel>,
        cx: &'a mut gpui::VisualTestContext,
    }

    fn definition(id: &str, name: &str, kind: &str) -> graphy_blueprint::SubGraph {
        serde_json::from_value(json!({
            "id": id,
            "kind": kind,
            "name": name,
            "description": "",
            "graph": graphy_blueprint::GraphDescription::new(name),
            "interface": { "inputs": [], "outputs": [] },
            "metadata": { "created_at": "", "modified_at": "" },
            "macro_config": graphy_blueprint::MacroConfiguration::default(),
        }))
        .expect("a definition")
    }

    fn editor<'a>(cx: &'a mut gpui::TestAppContext, name: &str) -> Editor<'a> {
        cx.executor().allow_parking();
        cx.update(|cx| {
            ui::init(cx);
            ui::themes::init(cx);
        });
        let mut panel = None;
        let (_, cx) = cx.add_window_view(|window, cx| {
            let editor = cx.new(|cx| BlueprintEditorPanel::new(window, cx));
            editor.update(cx, |panel, cx| panel.initialize_workspace(window, cx));
            panel = Some(editor.clone());
            ui::Root::new(editor.into(), window, cx)
        });
        let panel = panel.unwrap();
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        let class = crate::features::class_dirs::test_project(name).join("Lift.class");
        cx.update(|window, cx| {
            let handle = window.window_handle();
            panel.update(cx, |panel, cx| {
                // A read of the libraries on disk would replace the test's.
                panel.reading = None;
                panel.subgraphs.push(definition("mine", "Blink", "macro"));
                panel
                    .subgraphs
                    .push(definition("folded", "Fold", "collapsed"));
                let mut library =
                    graphy_blueprint::SubGraphLibrary::new("std", "Standard", "General");
                library
                    .subgraphs
                    .push(definition("theirs", "Wait", "macro"));
                panel.library_manager.register_library(library);
                panel.refresh_canvases(cx);
                panel.current_class_path = Some(class.clone());
                panel.attach_ai_graph_updates(class.clone(), handle, cx);
            });
            panel.read(cx).focus_handle().clone().focus(window, cx);
        });
        cx.run_until_parked();
        Editor { class, panel, cx }
    }

    impl Editor<'_> {
        fn call(&mut self, tool: &'static str, args: Value) -> Result<Value, String> {
            let file = self.class.clone();
            let worker = std::thread::spawn(move || {
                crate::ai_tools::execute_compiled_tool(&file, tool, args)
                    .map_err(|error| error.to_string())
            });
            while !worker.is_finished() {
                self.cx.run_until_parked();
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            self.cx.run_until_parked();
            worker.join().expect("the call")
        }

        fn comment(&mut self, graph: Option<&str>) -> Result<Value, String> {
            let mut args = json!({ "text": "note", "x": 0.0, "y": 0.0 });
            if let Some(graph) = graph {
                args["graph"] = json!(graph);
            }
            self.call("blueprint_add_comment", args)
        }

        /// Comments in the main graph and, if it is open, in the macro's.
        fn comments(&mut self) -> (usize, Option<usize>) {
            self.panel.read_with(self.cx, |panel, cx| {
                let count = |id: &str| {
                    let canvas = panel.graph_panels.iter().find(|(tab, _)| tab == id);
                    canvas.map(|(_, canvas)| canvas.read(cx).graph(cx).comments.len())
                };
                (count("main").expect("the main graph"), count("mine"))
            })
        }

        /// The ids of the graph tabs the editor has, and of those in the dock.
        fn tabs(&mut self) -> (Vec<String>, Vec<String>) {
            self.panel.read_with(self.cx, |panel, cx| {
                let open = panel.open_tabs.iter().map(|tab| tab.id.clone()).collect();
                let workspace = panel.workspace.clone().expect("a workspace");
                let dock = workspace.read(cx).dock_area().clone();
                let groups = dock.read(cx).tab_panels(cx);
                let docked = panel.graph_panels.iter().filter(|(_, canvas)| {
                    groups.iter().any(|(_, tabs)| {
                        let tabs = tabs.read(cx);
                        tabs.index_of_panel_by_entity_id(canvas.entity_id())
                            .is_some()
                    })
                });
                (open, docked.map(|(id, _)| id.clone()).collect())
            })
        }

        /// The id of the graph tab in front, and whether the editor has the
        /// focus it had.
        fn front(&mut self) -> (String, bool) {
            let panel = self.panel.clone();
            self.cx.update(|window, cx| {
                let panel = panel.read(cx);
                let front = panel.active_canvas().expect("a graph").read(cx);
                let focused = panel.focus_handle().is_focused(window);
                assert!(front.tab_shown, "its tab is the one shown");
                (front.id.clone(), focused)
            })
        }
    }

    #[gpui::test]
    fn an_unknown_graph_is_refused_and_the_ones_there_are_listed(cx: &mut gpui::TestAppContext) {
        let mut editor = editor(cx, "bp_graph_unknown");
        for error in [
            editor.comment(Some("Nothing")),
            editor.call("blueprint_list_nodes", json!({ "graph": "Nothing" })),
        ] {
            let error = error.expect_err("no such graph");
            assert!(
                error.contains("`mine`") && error.contains("`theirs`"),
                "{error}"
            );
        }
        assert_eq!(editor.comments(), (0, None));
    }

    #[gpui::test]
    fn an_edit_in_a_macro_opens_it_behind_and_is_one_undo_step(cx: &mut gpui::TestAppContext) {
        let mut editor = editor(cx, "bp_graph_edit");
        let front = editor.front();

        editor.comment(Some("Blink")).expect("added");
        assert_eq!(editor.comments(), (0, Some(1)));
        assert_eq!(editor.front(), front, "the person's tab and focus stay");
        let listed = editor
            .call("blueprint_list_comments", json!({ "graph": "mine" }))
            .unwrap();
        assert_eq!(listed["total"], 1);
        let main = editor.call("blueprint_list_comments", json!({})).unwrap();
        assert_eq!(main["total"], 0, "the main graph is as it was");

        // Ctrl+Z reaches it once its tab is in front.
        editor
            .panel
            .clone()
            .update_in(editor.cx, |panel, window, cx| {
                panel.open_macro_tab("mine", window, cx);
                panel.undo(window, cx);
            });
        editor.cx.run_until_parked();
        assert_eq!(editor.comments(), (0, Some(0)));
    }

    #[gpui::test]
    fn reading_a_macro_opens_nothing_and_a_library_macro_is_only_read(
        cx: &mut gpui::TestAppContext,
    ) {
        let mut editor = editor(cx, "bp_graph_read");
        for graph in ["mine", "theirs"] {
            let answer = editor
                .call("blueprint_list_nodes", json!({ "graph": graph }))
                .expect("read");
            // Its entry and exit.
            assert_eq!(answer["total_matches"], 2, "{graph}");
        }
        assert_eq!(editor.comments(), (0, None));
        let error = editor
            .comment(Some("theirs"))
            .expect_err("changed a library");
        assert!(error.contains("never changed"), "{error}");

        let listed = editor.call("blueprint_query_graph", json!({})).unwrap();
        let graphs = listed["graphs"].as_array().unwrap();
        assert_eq!(graphs[0]["graph"], "mine");
        let theirs = graphs.iter().find(|graph| graph["graph"] == "theirs");
        assert_eq!(theirs.expect("the library's")["read_only"], true);
    }

    #[gpui::test]
    fn a_refused_call_opens_no_tab(cx: &mut gpui::TestAppContext) {
        let mut editor = editor(cx, "bp_graph_refused");
        let (front, tabs) = (editor.front(), editor.tabs());
        let nodes = editor
            .call("blueprint_list_nodes", json!({ "graph": "mine" }))
            .expect("read");
        for node in nodes["items"].as_array().expect("its entry and exit") {
            let refused = editor
                .call(
                    "blueprint_remove_node",
                    json!({ "id": node["id"], "graph": "mine" }),
                )
                .expect("an answer");
            assert_eq!(refused["ok"], false, "{refused}");
        }
        let error = editor
            .call(
                "blueprint_breakpoints",
                json!({ "set": ["nothing"], "graph": "mine" }),
            )
            .expect_err("a breakpoint on nothing");
        assert!(error.contains("nothing"), "{error}");
        editor
            .call(
                "blueprint_add_node",
                json!({ "definition_id": "nothing", "x": 0.0, "y": 0.0, "graph": "folded" }),
            )
            .expect_err("added nothing");
        let removed = editor
            .call(
                "blueprint_remove_comment",
                json!({ "comment_id": "nothing", "graph": "mine" }),
            )
            .expect("a call that changes nothing");
        assert_eq!(removed["removed"], false);
        assert_eq!(editor.tabs(), tabs);
        assert_eq!(editor.front(), front);
    }

    /// What a call does that opens a tab and is then refused, as `on_canvas`
    /// is when the graph it opened cannot take the node.
    #[gpui::test]
    fn a_tab_opened_for_a_call_that_fails_is_closed(cx: &mut gpui::TestAppContext) {
        let mut editor = editor(cx, "bp_graph_failed");
        let open_and_fail = |editor: &mut Editor| {
            editor
                .panel
                .clone()
                .update_in(editor.cx, |panel, window, cx| {
                    panel.tool_canvas(Some("mine"), window, cx).expect("opened");
                    panel.end_tool_call(true, window, cx);
                });
            editor.cx.run_until_parked();
        };
        let (front, tabs) = (editor.front(), editor.tabs());
        open_and_fail(&mut editor);
        assert_eq!(editor.tabs(), tabs);
        assert_eq!(editor.front(), front);

        // A tab the person closed in the dock is closed there again.
        editor.comment(Some("mine")).expect("added");
        editor
            .panel
            .clone()
            .update_in(editor.cx, |panel, window, cx| {
                let canvas = panel.canvas_of("mine").expect("its canvas").clone();
                let workspace = panel.workspace.clone().expect("a workspace");
                workspace.update(cx, |workspace, cx| {
                    workspace.remove_panel(canvas, ui::dock::DockPlacement::Center, window, cx);
                });
            });
        editor.cx.run_until_parked();
        let closed = editor.tabs();
        open_and_fail(&mut editor);
        assert_eq!(editor.tabs(), closed);
    }

    #[gpui::test]
    fn a_node_is_added_to_a_macro_that_is_not_open(cx: &mut gpui::TestAppContext) {
        let mut editor = editor(cx, "bp_graph_add");
        let front = editor.front();
        editor
            .call(
                "blueprint_add_node",
                json!({ "definition_id": "print_string", "x": 0.0, "y": 0.0, "graph": "mine" }),
            )
            .expect("added");
        assert_eq!(editor.front(), front);
        let nodes = editor
            .call("blueprint_list_nodes", json!({ "graph": "mine" }))
            .unwrap();
        // Its entry, its exit and the new one.
        assert_eq!(nodes["total_matches"], 3);
    }

    #[gpui::test]
    fn a_collapsed_node_is_edited_and_the_host_undoes_it(cx: &mut gpui::TestAppContext) {
        let mut editor = editor(cx, "bp_graph_collapsed");
        let service = plugin_editor_api::UndoService::new();
        let id = editor.panel.entity_id();
        editor.panel.clone().update(editor.cx, |panel, cx| {
            panel.set_undo_service(service.clone(), cx)
        });
        editor.cx.run_until_parked();
        let front = editor.front();
        editor.comment(Some("Fold")).expect("added");
        assert_eq!(editor.front(), front);
        let count = |editor: &mut Editor| {
            editor
                .call("blueprint_list_comments", json!({ "graph": "folded" }))
                .unwrap()["total"]
                .clone()
        };
        assert_eq!(count(&mut editor), 1);
        // The main graph is in front: the host's undo reaches the macro's edit.
        editor.cx.update(|window, cx| {
            let handed = service.editor(id).expect("handed over");
            handed
                .step(plugin_editor_api::UndoStep::Undo, window, cx)
                .expect("a step");
        });
        editor.cx.run_until_parked();
        assert_eq!(count(&mut editor), 0);
        assert_eq!(editor.front(), front);
    }

    #[gpui::test]
    fn a_tab_the_person_closed_comes_back_for_an_edit(cx: &mut gpui::TestAppContext) {
        let mut editor = editor(cx, "bp_graph_closed");
        editor.comment(Some("mine")).expect("added");
        let tabs = editor.tabs();
        editor
            .panel
            .clone()
            .update_in(editor.cx, |panel, window, cx| {
                let canvas = panel.canvas_of("mine").expect("its canvas").clone();
                let workspace = panel.workspace.clone().expect("a workspace");
                workspace.update(cx, |workspace, cx| {
                    workspace.remove_panel(canvas, ui::dock::DockPlacement::Center, window, cx);
                });
            });
        editor.cx.run_until_parked();
        assert!(!editor.tabs().1.contains(&"mine".to_owned()));
        editor.comment(Some("mine")).expect("added again");
        assert_eq!(editor.tabs(), tabs);
    }

    #[gpui::test]
    fn a_call_node_names_the_graph_it_calls(cx: &mut gpui::TestAppContext) {
        let mut editor = editor(cx, "bp_graph_named");
        let canvas = editor.panel.read_with(editor.cx, |panel, _| {
            panel.main_canvas().expect("the main graph").clone()
        });
        // Not within an update of the editor: the canvas reads it.
        canvas.update(editor.cx, |canvas, cx| {
            let at = graphy_render::Vec2::new(0.0, 0.0);
            canvas.create_macro_instance_node("mine".into(), at, cx)
        });
        editor.cx.run_until_parked();
        let answer = editor.call("blueprint_list_nodes", json!({})).unwrap();
        let items = answer["items"].as_array().unwrap();
        let call = items.iter().find(|node| node["graph"] == "mine");
        assert!(call.is_some(), "{answer}");
    }
}
