//! Undo/redo wiring between the editor and the host's histories.

use crate::features::undo::{Command, Timeline, Which};
use gpui::*;

impl crate::editor::panel::BlueprintEditorPanel {
    /// What Undo and Redo act on: the graph in front, and the class's
    /// components, in the order the edits were made.
    pub(crate) fn timeline(&self, cx: &App) -> Timeline {
        Timeline {
            graph: self
                .active_canvas()
                .map(|canvas| canvas.read(cx).history.clone()),
            components: self.component_history.clone(),
        }
    }

    /// Undo or Redo of the keys and the menu. The keys reach the editor before
    /// a text field in it, where they act on the text: the field's own binding
    /// has its turn when the editor lets the action pass.
    pub(crate) fn step_or_leave_to_field(
        &mut self,
        forward: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if window.context_stack().iter().any(|c| c.contains("Input")) {
            cx.propagate();
        } else if forward {
            self.redo(cx);
        } else {
            self.undo(cx);
        }
    }

    /// Take the last edit back.
    pub fn undo(&mut self, cx: &mut Context<Self>) {
        match self.timeline(cx).to_undo() {
            Some(Which::Graph) => self.step_graph(false, cx),
            Some(Which::Components) => self.step_components(false, cx),
            None => {}
        }
    }

    /// Make the last edit taken back again.
    pub fn redo(&mut self, cx: &mut Context<Self>) {
        match self.timeline(cx).to_redo() {
            Some(Which::Graph) => self.step_graph(true, cx),
            Some(Which::Components) => self.step_components(true, cx),
            None => {}
        }
    }

    /// Deferred: the canvas tells this editor of the change.
    fn step_graph(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(canvas) = self.active_canvas().cloned() else {
            return;
        };
        cx.defer(move |cx| {
            canvas.update(cx, |canvas, cx| {
                if forward {
                    canvas.redo(cx)
                } else {
                    canvas.undo(cx)
                }
            });
        });
    }

    /// Use the host's undo histories (Pulsar-Native#931): each graph's
    /// history is registered there under that graph of this blueprint.
    pub fn set_undo_service(&mut self, service: plugin_editor_api::UndoService, cx: &mut App) {
        self.undo_service = Some(service);
        self.adopt_graph_histories(cx);
    }

    /// [`Self::adopt_graph_history`] for every graph there is, and the same
    /// for the components.
    pub(crate) fn adopt_graph_histories(&self, cx: &mut App) {
        self.adopt("components", &self.component_history);
        for (id, canvas) in self.graph_panels.clone() {
            canvas.update(cx, |canvas, _| {
                self.adopt_graph_history(&id, &canvas.history)
            });
        }
    }

    /// Register a graph's `history` with the host, once the editor has the
    /// host's histories and knows its blueprint. Another window's editor of
    /// the same blueprint keeps its own (`UndoService::adopt`). While the
    /// files are being read the blueprint is not known yet: the read's end
    /// registers every graph.
    pub(crate) fn adopt_graph_history(
        &self,
        graph_id: &str,
        history: &plugin_editor_api::SharedHistory<Command>,
    ) {
        self.adopt(graph_id, history);
    }

    fn adopt<E: plugin_editor_api::UndoEntry>(
        &self,
        part: &str,
        history: &plugin_editor_api::SharedHistory<E>,
    ) {
        if let (Some(service), Some(path)) = (&self.undo_service, &self.current_class_path) {
            let blueprint = match &self.document_id {
                Some(document) => document.clone(),
                None if self.file_loading => return,
                // A blueprint that was never read from disk.
                None => plugin_editor_api::DocumentId::for_path(path),
            };
            let part = plugin_editor_api::DocumentId::new(format!("{blueprint}#{part}"));
            service.adopt(&part, history);
        }
    }
}

#[cfg(test)]
mod tests {
    // Named one by one: a glob would bring in gpui's own `test` attribute.
    use crate::editor::panel::BlueprintEditorPanel;
    use gpui::AppContext as _;
    use plugin_editor_api::{undo::lock, HistoryView as _};
    use serde_json::json;

    #[gpui::test]
    fn undo_goes_back_through_component_and_graph_edits_in_order(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();
        cx.update(ui::init);
        let window = cx.add_window(|_, _| gpui::Empty);
        let panel = window
            .update(cx, |_, window, cx| {
                let panel = cx.new(|cx| BlueprintEditorPanel::new(window, cx));
                panel.update(cx, |panel, cx| panel.initialize_workspace(window, cx));
                panel
            })
            .unwrap();
        let intensity = |panel: &gpui::Entity<BlueprintEditorPanel>, cx: &gpui::TestAppContext| {
            panel.read_with(cx, |panel, _| {
                let components = &panel.prefab_asset.components;
                components.first().map(|c| c.data["intensity"].clone())
            })
        };
        let comments = |panel: &gpui::Entity<BlueprintEditorPanel>, cx: &gpui::TestAppContext| {
            panel.read_with(cx, |panel, cx| {
                let canvas = panel.active_canvas().expect("a graph").read(cx);
                canvas.canvas.read(cx).graph().comments.len()
            })
        };
        panel.update(cx, |panel, cx| {
            panel.edit_components("Blueprint.Undo.AddComponent", None, cx, |prefab| {
                prefab.components.push(pulsar_class::PrefabComponent {
                    slot_id: "lamp".into(),
                    class_name: "Lamp".into(),
                    enabled: true,
                    data: json!({ "intensity": 1.0 }),
                });
            });
            panel.select_prefab_component(0);
            panel.update_prefab_component_property(0, "intensity", json!(2.0), cx);
            let canvas = panel.active_canvas().expect("a graph").clone();
            canvas.update(cx, |canvas, cx| {
                canvas.add_comment(graphy_render::Vec2::new(0.0, 0.0), cx)
            });
        });
        cx.run_until_parked();
        assert_eq!(comments(&panel, cx), 1);

        panel.update(cx, |panel, cx| panel.undo(cx));
        cx.run_until_parked();
        assert_eq!(
            (comments(&panel, cx), intensity(&panel, cx)),
            (0, Some(json!(2.0)))
        );
        panel.update(cx, |panel, cx| {
            let edit = rust_i18n::t!("Blueprint.Undo.EditComponent").to_string();
            assert_eq!(panel.timeline(cx).undo_label(), Some(edit));
            panel.is_dirty = false;
            panel.undo(cx);
            assert!(panel.is_dirty, "taking an edit back is a change to save");
            assert_eq!(panel.selected_prefab_component, Some(0));
        });
        assert_eq!(intensity(&panel, cx), Some(json!(1.0)));
        panel.update(cx, |panel, cx| panel.undo(cx));
        assert_eq!(intensity(&panel, cx), None);
        panel.read_with(cx, |panel, cx| {
            assert_eq!(panel.selected_prefab_component, None);
            assert!(!panel.timeline(cx).can_undo());
        });

        // And forward again, in the order they were made.
        panel.update(cx, |panel, cx| panel.redo(cx));
        assert_eq!(intensity(&panel, cx), Some(json!(1.0)));
        panel.update(cx, |panel, cx| panel.redo(cx));
        assert_eq!(
            (comments(&panel, cx), intensity(&panel, cx)),
            (0, Some(json!(2.0)))
        );
        panel.update(cx, |panel, cx| panel.redo(cx));
        cx.run_until_parked();
        assert_eq!(comments(&panel, cx), 1);

        // Another class's components have none of this.
        panel.update(cx, |panel, cx| {
            panel.apply_prefab_sidecar(pulsar_class::prefab::PrefabLoad {
                prefab: Default::default(),
                aliases: Default::default(),
                migrated: Vec::new(),
                slots_changed: false,
            });
            assert!(!lock(&panel.component_history).can_undo());
            assert!(panel.timeline(cx).can_undo(), "the graph's own remain");
        });
    }

    /// An editor in a window with the keys the host binds.
    fn open(
        cx: &mut gpui::TestAppContext,
    ) -> (
        gpui::Entity<BlueprintEditorPanel>,
        &mut gpui::VisualTestContext,
    ) {
        cx.executor().allow_parking();
        cx.update(|cx| {
            ui::init(cx);
            ui::themes::init(cx);
            plugin_editor_api::bind_undo_keys(cx);
        });
        let mut panel = None;
        let (_, cx) = cx.add_window_view(|window, cx| {
            let editor = cx.new(|cx| BlueprintEditorPanel::new(window, cx));
            editor.update(cx, |panel, cx| {
                panel.initialize_workspace(window, cx);
                add_lamp(panel, cx);
            });
            panel = Some(editor.clone());
            ui::Root::new(editor.into(), window, cx)
        });
        cx.run_until_parked();
        (panel.unwrap(), cx)
    }

    fn add_lamp(panel: &mut BlueprintEditorPanel, cx: &gpui::App) {
        panel.edit_components("Blueprint.Undo.AddComponent", None, cx, |prefab| {
            prefab.components.push(pulsar_class::PrefabComponent {
                slot_id: "lamp".into(),
                class_name: "Lamp".into(),
                enabled: true,
                data: json!({ "intensity": 1.0 }),
            });
        });
    }

    fn add_comment(panel: &mut BlueprintEditorPanel, cx: &mut gpui::App) {
        let canvas = panel.active_canvas().expect("a graph").clone();
        canvas.update(cx, |canvas, cx| {
            canvas.add_comment(graphy_render::Vec2::new(0.0, 0.0), cx)
        });
    }

    fn lamps(panel: &gpui::Entity<BlueprintEditorPanel>, cx: &gpui::VisualTestContext) -> usize {
        panel.read_with(cx, |panel, _| panel.prefab_asset.components.len())
    }

    #[gpui::test]
    fn the_keys_act_on_the_text_of_a_field_and_else_on_the_class(cx: &mut gpui::TestAppContext) {
        let (panel, cx) = open(cx);
        panel.update_in(cx, |panel, window, cx| panel.focus_find_panel(window, cx));
        cx.run_until_parked();
        let text = |cx: &gpui::VisualTestContext| {
            panel.read_with(cx, |panel, cx| {
                panel.find_search_input.read(cx).text().to_string()
            })
        };
        cx.simulate_input("lamp");
        assert_eq!(text(cx), "lamp");
        cx.simulate_keystrokes("secondary-z");
        assert_ne!(text(cx), "lamp", "the text goes back");
        assert_eq!(lamps(&panel, cx), 1, "the class stays");
        cx.simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-shift-z"
        } else {
            "ctrl-y"
        });
        assert_eq!((text(cx).as_str(), lamps(&panel, cx)), ("lamp", 1));

        panel.update_in(cx, |panel, window, cx| {
            panel.focus_handle().focus(window, cx)
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("secondary-z");
        assert_eq!((lamps(&panel, cx), text(cx).as_str()), (0, "lamp"));
        cx.simulate_keystrokes("secondary-shift-z");
        assert_eq!(lamps(&panel, cx), 1);
    }

    #[gpui::test]
    fn the_edit_menu_gives_the_graph_its_keys_back(cx: &mut gpui::TestAppContext) {
        use gpui::Focusable as _;
        let (panel, cx) = open(cx);
        let graph = panel.read_with(cx, |panel, cx| {
            let canvas = panel.active_canvas().expect("a graph").read(cx);
            canvas.canvas.focus_handle(cx)
        });
        let menu = format!("editor-menu-{}", rust_i18n::t!("Blueprint.Common.Edit"));
        for (keys, left) in [("escape", 1), ("down enter", 0)] {
            cx.update(|window, cx| graph.focus(window, cx));
            cx.run_until_parked();
            let button = cx.debug_bounds(menu.clone().leak()).expect("the Edit menu");
            cx.simulate_click(button.center(), gpui::Modifiers::none());
            cx.run_until_parked();
            assert!(!cx.update(|window, _| graph.is_focused(window)));
            cx.simulate_keystrokes(keys);
            cx.run_until_parked();
            assert!(cx.update(|window, _| graph.is_focused(window)), "{keys}");
            assert_eq!(lamps(&panel, cx), left, "{keys}");
        }
    }

    #[gpui::test]
    fn a_new_edit_ends_what_was_undone_before_it(cx: &mut gpui::TestAppContext) {
        let (panel, cx) = open(cx);
        let can_redo = |cx: &mut gpui::VisualTestContext| {
            cx.run_until_parked();
            panel.read_with(cx, |panel, cx| panel.timeline(cx).can_redo())
        };
        panel.update(cx, |panel, cx| panel.undo(cx));
        assert!(can_redo(cx));
        panel.update(cx, |panel, cx| add_comment(panel, cx));
        assert!(!can_redo(cx), "a component, after an edit of the graph");
        panel.update(cx, |panel, cx| panel.undo(cx));
        assert!(can_redo(cx));
        panel.update(cx, |panel, cx| add_lamp(panel, cx));
        assert!(!can_redo(cx), "the graph, after an edit of a component");
        panel.update(cx, |panel, cx| panel.undo(cx));
        panel.update(cx, |panel, cx| panel.redo(cx));
        assert_eq!(lamps(&panel, cx), 1);
        assert!(!can_redo(cx));
    }
}
