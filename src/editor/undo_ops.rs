//! Undo/redo wiring between the editor and the host's histories.

use crate::features::undo::{Command, Timeline, Which};
use gpui::*;

impl crate::editor::panel::BlueprintEditorPanel {
    /// What Undo and Redo act on: the graph in front, and the rest of
    /// the class, in the order the edits were made.
    pub(crate) fn timeline(&self, cx: &App) -> Timeline {
        Timeline {
            graph: self
                .active_canvas()
                .map(|canvas| canvas.read(cx).history.clone()),
            class: self.class_history.clone(),
        }
    }

    /// Undo or Redo of the keys and the menu. The keys reach the editor before
    /// a text field in it, where they act on the text: the field's own binding
    /// has its turn when the editor lets the action pass.
    pub(crate) fn step_or_leave_to_field(
        &mut self,
        forward: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if window.context_stack().iter().any(|c| c.contains("Input")) {
            cx.propagate();
        } else if forward {
            self.redo(window, cx);
        } else {
            self.undo(window, cx);
        }
    }

    /// Take the last edit back.
    pub fn undo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.timeline(cx).to_undo() {
            Some(Which::Graph) => self.step_graph(false, cx),
            Some(Which::Class) => self.step_class(false, window, cx),
            None => {}
        }
    }

    /// Make the last edit taken back again.
    pub fn redo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.timeline(cx).to_redo() {
            Some(Which::Graph) => self.step_graph(true, cx),
            Some(Which::Class) => self.step_class(true, window, cx),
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
    /// for the rest of the class.
    pub(crate) fn adopt_graph_histories(&self, cx: &mut App) {
        self.adopt("class", &self.class_history);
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
        let (panel, cx) = open(cx, |_, _| {});
        let intensity = |panel: &gpui::Entity<BlueprintEditorPanel>,
                         cx: &gpui::VisualTestContext| {
            panel.read_with(cx, |panel, _| {
                let components = &panel.prefab_asset.components;
                components.first().map(|c| c.data["intensity"].clone())
            })
        };
        let comments = |panel: &gpui::Entity<BlueprintEditorPanel>,
                        cx: &gpui::VisualTestContext| {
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

        step(&panel, cx, false);
        cx.run_until_parked();
        assert_eq!(
            (comments(&panel, cx), intensity(&panel, cx)),
            (0, Some(json!(2.0)))
        );
        panel.update_in(cx, |panel, window, cx| {
            let edit = rust_i18n::t!("Blueprint.Undo.EditComponent").to_string();
            assert_eq!(panel.timeline(cx).undo_label(), Some(edit));
            panel.is_dirty = false;
            panel.undo(window, cx);
            assert!(panel.is_dirty, "taking an edit back is a change to save");
            assert_eq!(panel.selected_prefab_component, Some(0));
        });
        assert_eq!(intensity(&panel, cx), Some(json!(1.0)));
        step(&panel, cx, false);
        assert_eq!(intensity(&panel, cx), None);
        panel.read_with(cx, |panel, cx| {
            assert_eq!(panel.selected_prefab_component, None);
            assert!(!panel.timeline(cx).can_undo());
        });

        // And forward again, in the order they were made.
        step(&panel, cx, true);
        assert_eq!(intensity(&panel, cx), Some(json!(1.0)));
        step(&panel, cx, true);
        assert_eq!(
            (comments(&panel, cx), intensity(&panel, cx)),
            (0, Some(json!(2.0)))
        );
        step(&panel, cx, true);
        cx.run_until_parked();
        assert_eq!(comments(&panel, cx), 1);

        // Another class has none of this.
        panel.update_in(cx, |panel, window, cx| {
            let loaded = crate::io::save_load::LoadedBlueprint {
                // Not a relative path: its project would be this crate's folder.
                source_path: std::env::temp_dir().join("other/graph_save.json"),
                asset: crate::io::formats::BlueprintAsset::new(),
                prefab: Ok(None),
            };
            panel.apply_loaded_asset(loaded, window, cx).unwrap();
            assert!(!lock(&panel.class_history).can_undo());
        });
    }

    /// An editor in a window with the keys the host binds.
    fn open(
        cx: &mut gpui::TestAppContext,
        fill: impl FnOnce(&mut BlueprintEditorPanel, &mut gpui::Context<BlueprintEditorPanel>),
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
                fill(panel, cx);
            });
            panel = Some(editor.clone());
            ui::Root::new(editor.into(), window, cx)
        });
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        (panel.unwrap(), cx)
    }

    fn add_lamp(panel: &mut BlueprintEditorPanel, cx: &mut gpui::Context<BlueprintEditorPanel>) {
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
        let (panel, cx) = open(cx, add_lamp);
        cx.update(|window, cx| panel.read(cx).focus_handle().clone().focus(window, cx));
        cx.run_until_parked();
        cx.simulate_keystrokes("secondary-f");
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
        let (panel, cx) = open(cx, add_lamp);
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
        let (panel, cx) = open(cx, add_lamp);
        let can_redo = |cx: &mut gpui::VisualTestContext| {
            cx.run_until_parked();
            panel.read_with(cx, |panel, cx| panel.timeline(cx).can_redo())
        };
        step(&panel, cx, false);
        assert!(can_redo(cx));
        panel.update(cx, |panel, cx| add_comment(panel, cx));
        assert!(!can_redo(cx), "a component, after an edit of the graph");
        step(&panel, cx, false);
        assert!(can_redo(cx));
        panel.update(cx, |panel, cx| add_lamp(panel, cx));
        assert!(!can_redo(cx), "the graph, after an edit of a component");
        step(&panel, cx, false);
        step(&panel, cx, true);
        assert_eq!(lamps(&panel, cx), 1);
        assert!(!can_redo(cx));
    }

    fn step(
        panel: &gpui::Entity<BlueprintEditorPanel>,
        cx: &mut gpui::VisualTestContext,
        forward: bool,
    ) {
        panel.update_in(cx, |panel, window, cx| {
            if forward {
                panel.redo(window, cx)
            } else {
                panel.undo(window, cx)
            }
        });
        cx.run_until_parked();
    }

    /// The graph in front.
    fn graph(
        panel: &gpui::Entity<BlueprintEditorPanel>,
        cx: &gpui::VisualTestContext,
    ) -> graphy::GraphDescription {
        panel.read_with(cx, |panel, cx| {
            let canvas = panel.active_canvas().expect("a graph").read(cx);
            canvas.graph(cx).clone()
        })
    }

    fn wires(graph: &graphy::GraphDescription) -> Vec<String> {
        let wires = graph.connections.iter();
        let mut wires: Vec<String> = wires.map(|wire| format!("{wire:?}")).collect();
        wires.sort();
        wires
    }

    #[gpui::test]
    fn a_removed_event_comes_back_with_its_node_and_wires(cx: &mut gpui::TestAppContext) {
        let (panel, cx) = open(cx, |_, _| {});
        let uid = panel.update(cx, |panel, cx| {
            let (uid, edit) = panel.create_event_def("Hit".into(), String::new(), cx);
            panel.sync_event_to_active_graph(&uid, edit, cx);
            uid
        });
        cx.run_until_parked();
        let node = format!("custom_event:{uid}");
        let id = graph(&panel, cx)
            .nodes
            .values()
            .find(|n| n.node_type == node)
            .expect("its node")
            .id
            .clone();
        // Wired to a node that the graph starts with or that is added here.
        panel.update(cx, |panel, cx| {
            let canvas = panel.active_canvas().unwrap().clone();
            canvas.update(cx, |canvas, cx| {
                use crate::features::macros::operations::pin_instance;
                let mut print =
                    graphy::NodeInstance::new("p", "print", graphy::Position::new(9.0, 9.0));
                let exec = graphy::DataType::Exec;
                let pin = pin_instance("exec", "", exec, graphy::PinType::Input);
                print.inputs.push(pin);
                let wire = graphy::Connection::execution(&id, "Body", "p", "exec");
                let commands = vec![
                    graphy::GraphCommand::AddNode(print),
                    graphy::GraphCommand::Connect(wire),
                ];
                canvas.apply("Paste", commands, cx).unwrap();
            });
        });
        cx.run_until_parked();
        let wired = graph(&panel, cx);
        panel.update(cx, |panel, cx| {
            let mut watcher = BlueprintEditorPanel::new_variable("health".into(), "f32".into());
            watcher.on_change = Some(uid.clone());
            panel.add_variable(watcher, cx);
            let edit = panel.delete_event_def(&uid, cx);
            panel.sync_all_events(edit, cx);
        });
        cx.run_until_parked();
        let removed = graph(&panel, cx);
        assert!(!removed.nodes.contains_key(&id));
        let watched = |cx: &gpui::VisualTestContext| {
            panel.read_with(cx, |panel, _| panel.class_variables[0].on_change.clone())
        };
        assert_eq!(watched(cx), None);

        step(&panel, cx, false);
        assert_eq!(watched(cx), Some(uid));
        let back = graph(&panel, cx);
        assert_eq!(back.nodes.len(), wired.nodes.len());
        assert_eq!(wires(&back), wires(&wired));
        step(&panel, cx, true);
        assert_eq!(wires(&graph(&panel, cx)), wires(&removed));

        // All the way back, and all the way forward.
        for forward in [false, true] {
            for _ in 0..4 {
                step(&panel, cx, forward);
            }
            let events = panel.read_with(cx, |panel, _| panel.local_event_defs.len());
            assert_eq!(events, 0);
            assert!(!graph(&panel, cx).nodes.contains_key(&id));
        }
        step(&panel, cx, false);
        assert_eq!(wires(&graph(&panel, cx)), wires(&wired));
    }

    #[gpui::test]
    fn a_removed_macro_comes_back_as_it_was_drawn(cx: &mut gpui::TestAppContext) {
        let (panel, cx) = open(cx, |_, _| {});
        panel.update_in(cx, |panel, window, cx| {
            panel.create_new_local_macro(window, cx)
        });
        cx.run_until_parked();
        let id = panel.read_with(cx, |panel, _| panel.subgraphs[0].id.clone());
        panel.update(cx, |panel, cx| {
            panel.add_macro_pin(&id, "speed".into(), "f32".into(), true, cx);
        });
        cx.run_until_parked();
        let entry = |cx: &gpui::VisualTestContext| {
            let graph = graph(&panel, cx);
            let mut nodes = graph.nodes.into_values();
            nodes
                .find(|n| n.node_type == "macro_entry")
                .unwrap()
                .outputs
                .len()
        };
        assert_eq!(entry(cx), 1);
        step(&panel, cx, false);
        assert_eq!(entry(cx), 0, "the pin goes from the graph too");
        step(&panel, cx, true);
        assert_eq!(entry(cx), 1);
        panel.update(cx, |panel, cx| add_comment(panel, cx));
        cx.run_until_parked();

        panel.update_in(cx, |panel, window, cx| {
            panel.delete_local_macro(&id, window, cx)
        });
        cx.run_until_parked();
        let tabs = |cx: &gpui::VisualTestContext| panel.read_with(cx, |p, _| p.graph_panels.len());
        assert_eq!(tabs(cx), 1, "its tab is closed");
        step(&panel, cx, false);
        panel.update_in(cx, |panel, window, cx| {
            panel.open_macro_tab(&id, window, cx)
        });
        cx.run_until_parked();
        assert_eq!((entry(cx), graph(&panel, cx).comments.len()), (1, 1));
    }

    #[gpui::test]
    fn a_collapsed_graph_goes_and_comes_with_its_node(cx: &mut gpui::TestAppContext) {
        let (panel, cx) = open(cx, |_, _| {});
        let start = graph(&panel, cx);
        assert!(!start.nodes.is_empty());
        let canvas = panel.read_with(cx, |panel, _| panel.active_canvas().unwrap().clone());
        let definitions =
            |cx: &gpui::VisualTestContext| panel.read_with(cx, |panel, _| panel.subgraphs.len());
        canvas.update(cx, |canvas, cx| {
            let ids: Vec<String> = start.nodes.keys().cloned().collect();
            canvas
                .canvas
                .update(cx, |canvas, cx| canvas.select_nodes(ids, cx));
            canvas.collapse_selected_nodes(cx);
        });
        cx.run_until_parked();
        assert_eq!((graph(&panel, cx).nodes.len(), definitions(cx)), (1, 1));
        let call = graph(&panel, cx).nodes.into_keys().next().unwrap();
        step(&panel, cx, false);
        assert_eq!(definitions(cx), 0);
        assert_eq!(wires(&graph(&panel, cx)), wires(&start));
        assert_eq!(graph(&panel, cx).nodes.len(), start.nodes.len());
        step(&panel, cx, true);
        assert_eq!((graph(&panel, cx).nodes.len(), definitions(cx)), (1, 1));

        canvas.update_in(cx, |canvas, window, cx| {
            canvas.expand_collapsed_node(call, window, cx)
        });
        cx.run_until_parked();
        assert_eq!(definitions(cx), 0);
        assert_eq!(graph(&panel, cx).nodes.len(), start.nodes.len());
        step(&panel, cx, false);
        assert_eq!((graph(&panel, cx).nodes.len(), definitions(cx)), (1, 1));
    }

    #[gpui::test]
    fn a_value_set_back_in_its_field_is_no_new_step(cx: &mut gpui::TestAppContext) {
        let (panel, cx) = open(cx, add_lamp);
        let set = |value: f64, cx: &mut gpui::VisualTestContext| {
            panel.update(cx, |panel, cx| {
                panel.update_prefab_component_property(0, "intensity", json!(value), cx)
            });
            cx.run_until_parked();
        };
        let steps = |cx: &gpui::VisualTestContext| {
            panel.read_with(cx, |panel, _| lock(&panel.class_history).len())
        };
        set(5.0, cx);
        assert_eq!(steps(cx), 2);
        set(1.0, cx);
        assert_eq!(steps(cx), 1, "taken back");
        step(&panel, cx, true);
        let now = panel.read_with(cx, |p, _| {
            p.prefab_asset.components[0].data["intensity"].clone()
        });
        assert_eq!(now, json!(5.0));

        // Not when the graph was edited in between: that is the last step.
        panel.update(cx, |panel, cx| add_comment(panel, cx));
        cx.run_until_parked();
        set(1.0, cx);
        assert_eq!(steps(cx), 3);
    }

    /// Right-clicks down the lists of variables, macros and events, and takes
    /// the last entry of each menu, until `gone`.
    fn remove_from_the_sidebar(
        panel: &gpui::Entity<BlueprintEditorPanel>,
        cx: &mut gpui::VisualTestContext,
        gone: impl Fn(&BlueprintEditorPanel) -> bool,
    ) {
        for tab in 0..3 {
            panel.update_in(cx, |panel, window, cx| {
                let workspace = panel.workspace.clone().expect("a workspace");
                let dock_area = workspace.read(cx).dock_area().clone();
                for (_, tabs) in dock_area.read(cx).tab_panels(cx) {
                    tabs.update(cx, |tabs, cx| tabs.set_active_tab(tab, window, cx));
                }
            });
            cx.run_until_parked();
            let height = f32::from(cx.update(|window, _| window.viewport_size().height));
            // The lists are in the lower half, below the menu of their tabs.
            for y in (height as i32 / 2 + 60..height as i32).step_by(12) {
                let at = gpui::point(gpui::px(140.0), gpui::px(y as f32));
                let editor = panel.read_with(cx, |panel, _| panel.focus_handle().clone());
                cx.update(|window, cx| editor.focus(window, cx));
                cx.simulate_mouse_down(at, gpui::MouseButton::Right, Default::default());
                cx.simulate_mouse_up(at, gpui::MouseButton::Right, Default::default());
                cx.run_until_parked();
                if cx.update(|window, _| editor.is_focused(window)) {
                    continue; // no menu here
                }
                cx.simulate_keystrokes("up enter");
                cx.run_until_parked();
                if panel.read_with(cx, |panel, _| gone(panel)) {
                    return;
                }
            }
        }
        panic!("no menu in the sidebar removed it");
    }

    #[gpui::test]
    fn the_keys_work_right_after_a_menu_of_the_sidebar(cx: &mut gpui::TestAppContext) {
        let (panel, cx) = open(cx, |panel, cx| {
            let variable = BlueprintEditorPanel::new_variable("health".into(), "f32".into());
            panel.add_variable(variable, cx);
        });
        remove_from_the_sidebar(&panel, cx, |panel| panel.class_variables.is_empty());
        cx.simulate_keystrokes("secondary-z");
        cx.run_until_parked();
        let variables = panel.read_with(cx, |panel, _| panel.class_variables.len());
        assert_eq!(variables, 1, "the variable comes back");

        panel.update(cx, |panel, cx| {
            panel.create_event_def("Hit".into(), String::new(), cx);
        });
        remove_from_the_sidebar(&panel, cx, |panel| panel.local_event_defs.is_empty());
        cx.simulate_keystrokes("secondary-z");
        cx.run_until_parked();
        let events = panel.read_with(cx, |panel, _| panel.local_event_defs.len());
        assert_eq!(events, 1, "the event comes back");
    }
}
