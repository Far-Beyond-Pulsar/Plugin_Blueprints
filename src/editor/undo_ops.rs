//! Undo/redo wiring between the editor and the host's histories.

use crate::editor::panel::BlueprintEditorPanel;
use crate::features::undo::{next_order, ClassHistories, Command, Target, Timeline, Which};
use gpui::*;
use plugin_editor_api::{EditorUndo, EditorUndoState, UndoStep};
use ui::collab::SharedModel as _;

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
            Some(Which::Class) => {
                // A failed write is logged there.
                let _ = self.step_class(false, window, cx);
            }
            None => {}
        }
    }

    /// Make the last edit taken back again.
    pub fn redo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.timeline(cx).to_redo() {
            Some(Which::Graph) => self.step_graph(true, cx),
            Some(Which::Class) => {
                let _ = self.step_class(true, window, cx);
            }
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
                    canvas.redo(cx);
                } else {
                    canvas.undo(cx);
                }
            });
        });
    }

    /// Use the host's undo histories (Pulsar-Native#931): each graph's
    /// history is registered there under that graph of this blueprint. The
    /// editor's own Undo and Redo go there too, for the `editor_undo` and
    /// `editor_redo` tools.
    pub fn set_undo_service(
        &mut self,
        service: plugin_editor_api::UndoService,
        cx: &mut Context<Self>,
    ) {
        let undo: std::sync::Arc<dyn EditorUndo> = std::sync::Arc::new(HandOver {
            editor: cx.weak_entity(),
            seen: Default::default(),
        });
        service.register_editor(cx.entity_id(), &undo);
        self.undo_hand_over = Some(undo);
        self.undo_service = Some(service);
        self.adopt_graph_histories(cx);
    }

    /// The histories of every graph of the class that is open, and of the rest
    /// of it. A library's macro is no part of the class.
    fn class_histories(&self, cx: &App) -> ClassHistories {
        let graphs = self.graph_panels.iter().filter_map(|(id, canvas)| {
            let canvas = canvas.read(cx);
            (!canvas.is_library_macro).then(|| (id.clone(), canvas.history.clone()))
        });
        ClassHistories {
            graphs: graphs.collect(),
            class: self.class_history.clone(),
        }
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

/// Where the histories stand, and the class itself: what others change in a
/// shared session reaches no history.
type Seen = (Vec<(String, usize, u64)>, Option<serde_json::Value>);

/// What this editor hands to the host: its Undo and Redo of the whole class.
struct HandOver {
    editor: WeakEntity<BlueprintEditorPanel>,
    /// The class as last seen, and the revision it was given then. A class
    /// has several histories and no number for all of them, so one is made.
    seen: std::sync::Mutex<(Seen, u64)>,
}

impl HandOver {
    fn editor(&self, cx: &App) -> Result<Entity<BlueprintEditorPanel>, String> {
        let editor = self
            .editor
            .upgrade()
            .ok_or_else(|| "the editor was closed; nothing was changed".to_owned())?;
        let panel = editor.read(cx);
        if panel.file_loading {
            return Err(
                "the Blueprint is still loading from disk; nothing was changed, retry \
                        in a moment"
                    .to_owned(),
            );
        }
        if let Some(error) = &panel.load_error {
            return Err(format!(
                "the Blueprint could not be loaded, so nothing was changed: {error}"
            ));
        }
        Ok(editor)
    }
}

impl EditorUndo for HandOver {
    fn state(&self, cx: &mut App) -> Result<EditorUndoState, String> {
        let editor = self.editor(cx)?;
        let editor = editor.read(cx);
        let histories = editor.class_histories(cx);
        let stamp = (histories.stamp(), editor.shared_snapshot(cx));
        let mut seen = self.seen.lock().unwrap_or_else(|p| p.into_inner());
        if seen.0 != stamp {
            *seen = (stamp, next_order());
        }
        Ok(EditorUndoState {
            revision: seen.1,
            undo: histories.last_edit().map(|(_, label)| label),
            redo: histories.last_undone().map(|(_, label)| label),
        })
    }

    fn step(&self, step: UndoStep, window: &mut Window, cx: &mut App) -> Result<(), String> {
        let editor = self.editor(cx)?;
        let histories = editor.read(cx).class_histories(cx);
        let forward = step == UndoStep::Redo;
        let next = if forward {
            histories.last_undone()
        } else {
            histories.last_edit()
        };
        let Some((target, label)) = next else {
            return Err("there is nothing to step; nothing was changed".to_owned());
        };
        let done = match target {
            Target::Class => editor
                .update(cx, |editor, cx| editor.step_class(forward, window, cx))
                .map_err(|error| {
                    format!(
                        "\"{label}\" was stepped in the editor, but the variables could not be \
                         written to disk, which still has the old ones: {error}"
                    )
                }),
            // Updated from outside the editor, so the canvas can tell it at once.
            Target::Graph(tab) => {
                let canvas = editor
                    .read(cx)
                    .graph_panels
                    .iter()
                    .find(|(id, _)| *id == tab)
                    .map(|(_, canvas)| canvas.clone());
                Ok(canvas.is_some_and(|canvas| {
                    canvas.update(cx, |canvas, cx| {
                        if forward {
                            canvas.redo(cx)
                        } else {
                            canvas.undo(cx)
                        }
                    })
                }))
            }
        };
        if done? {
            Ok(())
        } else {
            Err(format!(
                "\"{label}\" changed nothing: what it changed was changed around it since. The \
                 Blueprint's content is as it was, but the history has moved past that step; \
                 read its revision again before the next one."
            ))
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
                source_path: crate::features::class_dirs::test_project("blueprint_undo_other")
                    .join("Other.class/graph_save.json"),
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

    /// What the editor hands to the host, as the tools reach it.
    fn hand_over(
        panel: &gpui::Entity<BlueprintEditorPanel>,
        cx: &mut gpui::VisualTestContext,
    ) -> std::sync::Arc<dyn plugin_editor_api::EditorUndo> {
        let service = plugin_editor_api::UndoService::new();
        panel.update(cx, |panel, cx| panel.set_undo_service(service.clone(), cx));
        cx.run_until_parked();
        service.editor(panel.entity_id()).expect("handed over")
    }

    fn state(
        handed: &std::sync::Arc<dyn plugin_editor_api::EditorUndo>,
        cx: &mut gpui::VisualTestContext,
    ) -> plugin_editor_api::EditorUndoState {
        cx.update(|_, cx| handed.state(cx)).expect("a state")
    }

    fn tool_step(
        handed: &std::sync::Arc<dyn plugin_editor_api::EditorUndo>,
        cx: &mut gpui::VisualTestContext,
        step: plugin_editor_api::UndoStep,
    ) {
        cx.update(|window, cx| handed.step(step, window, cx))
            .expect("a step");
        cx.run_until_parked();
    }

    #[gpui::test]
    fn a_loading_class_is_not_stepped(cx: &mut gpui::TestAppContext) {
        use plugin_editor_api::UndoStep::Undo;
        let (panel, cx) = open(cx, |_, _| {});
        let handed = hand_over(&panel, cx);
        panel.update(cx, add_lamp);
        cx.run_until_parked();
        panel.update(cx, |panel, _| panel.file_loading = true);

        let read = cx.update(|_, cx| handed.state(cx));
        assert!(read.expect_err("still loading").contains("loading"));
        let stepped = cx.update(|window, cx| handed.step(Undo, window, cx));
        assert!(stepped.expect_err("still loading").contains("loading"));
        assert_eq!(lamps(&panel, cx), 1);
    }

    #[gpui::test]
    fn a_step_whose_variables_cannot_be_written_says_so(cx: &mut gpui::TestAppContext) {
        use plugin_editor_api::UndoStep::Undo;
        let (panel, cx) = open(cx, |_, _| {});
        // A file where the class folder should be: nothing can be written in it.
        let file = crate::features::class_dirs::test_project("blueprint_undo_unwritten")
            .join("Lamp.class");
        std::fs::write(&file, "").expect("a file");
        panel.update(cx, |panel, _| {
            panel.current_class_path = Some(file.clone());
        });
        let handed = hand_over(&panel, cx);
        panel.update(cx, |panel, cx| {
            let variable = BlueprintEditorPanel::new_variable("health".into(), "f32".into());
            panel.add_variable(variable, cx);
        });
        cx.run_until_parked();

        let stepped = cx.update(|window, cx| handed.step(Undo, window, cx));
        std::fs::remove_file(&file).ok();
        assert!(stepped.expect_err("not written").contains("disk"));
        panel.read_with(cx, |panel, _| assert!(panel.class_variables.is_empty()));
    }

    #[gpui::test]
    fn a_restored_macro_has_lost_its_own_history(cx: &mut gpui::TestAppContext) {
        use plugin_editor_api::UndoStep::{Redo, Undo};
        let (panel, id, cx) = open_with_macro(cx);
        // The class is read whole once it has a folder.
        panel.update(cx, |panel, _| {
            panel.current_class_path = Some(
                crate::features::class_dirs::test_project("blueprint_undo_restored")
                    .join("Lamp.class"),
            );
        });
        let handed = hand_over(&panel, cx);
        add_comment_to(&panel, &id, cx);
        panel.update_in(cx, |panel, window, cx| {
            panel.delete_local_macro(&id, window, cx)
        });
        cx.run_until_parked();
        let macros =
            |cx: &gpui::VisualTestContext| panel.read_with(cx, |panel, _| panel.subgraphs.len());
        tool_step(&handed, cx, Undo);
        assert_eq!(macros(cx), 1);

        // It has no tab, and is read from its definition: the same every time.
        let restored = state(&handed, cx);
        assert_eq!(state(&handed, cx), restored);

        // The comment's entry went with the tab, so the next step is the older
        // one that made the macro.
        let add = rust_i18n::t!("Blueprint.Undo.AddMacro").to_string();
        assert_eq!(restored.undo, Some(add));
        tool_step(&handed, cx, Undo);
        assert_eq!(macros(cx), 0);
        tool_step(&handed, cx, Redo);
        assert_eq!(macros(cx), 1);
    }

    /// A class with a macro, whose graph is open but not in front.
    fn open_with_macro(
        cx: &mut gpui::TestAppContext,
    ) -> (
        gpui::Entity<BlueprintEditorPanel>,
        String,
        &mut gpui::VisualTestContext,
    ) {
        let (panel, cx) = open(cx, |_, _| {});
        panel.update_in(cx, |panel, window, cx| {
            panel.create_new_local_macro(window, cx)
        });
        cx.run_until_parked();
        let id = panel.update_in(cx, |panel, window, cx| {
            panel.switch_to_tab(0, window, cx);
            panel.subgraphs[0].id.clone()
        });
        cx.run_until_parked();
        (panel, id, cx)
    }

    /// Comments in the main graph and in the graph of the macro `id`.
    fn comments_in(
        panel: &gpui::Entity<BlueprintEditorPanel>,
        id: &str,
        cx: &gpui::VisualTestContext,
    ) -> (usize, usize) {
        panel.read_with(cx, |panel, cx| {
            let count = |main: bool| {
                let (_, canvas) = panel
                    .graph_panels
                    .iter()
                    .find(|(tab, _)| (tab == id) != main)
                    .expect("its graph");
                canvas.read(cx).graph(cx).comments.len()
            };
            (count(true), count(false))
        })
    }

    fn add_comment_to(
        panel: &gpui::Entity<BlueprintEditorPanel>,
        id: &str,
        cx: &mut gpui::VisualTestContext,
    ) {
        panel.update(cx, |panel, cx| {
            let canvas = panel.graph_panels.iter().find(|(tab, _)| tab == id);
            let canvas = canvas.expect("its graph").1.clone();
            canvas.update(cx, |canvas, cx| {
                canvas.add_comment(graphy_render::Vec2::new(0.0, 0.0), cx)
            });
        });
        cx.run_until_parked();
    }

    #[gpui::test]
    fn a_tool_takes_back_the_last_edit_wherever_it_was_made(cx: &mut gpui::TestAppContext) {
        use plugin_editor_api::UndoStep::{Redo, Undo};
        let (panel, id, cx) = open_with_macro(cx);
        let handed = hand_over(&panel, cx);
        let root = crate::features::class_dirs::test_project("blueprint_undo_everywhere");
        let class = root.join("Lamp.class");
        std::fs::create_dir_all(&class).unwrap();
        panel.update(cx, |panel, cx| {
            // Where the variables are written.
            panel.current_class_path = Some(class);
            add_lamp(panel, cx);
            let variable = BlueprintEditorPanel::new_variable("health".into(), "f32".into());
            panel.add_variable(variable, cx);
            add_comment(panel, cx);
        });
        cx.run_until_parked();
        add_comment_to(&panel, &id, cx);
        assert_eq!(comments_in(&panel, &id, cx), (1, 1));
        let variables = |cx: &gpui::VisualTestContext| {
            panel.read_with(cx, |panel, _| panel.class_variables.len())
        };

        // The graph that is not in front was edited last.
        tool_step(&handed, cx, Undo);
        assert_eq!(comments_in(&panel, &id, cx), (1, 0));
        tool_step(&handed, cx, Undo);
        assert_eq!(comments_in(&panel, &id, cx), (0, 0));
        tool_step(&handed, cx, Undo);
        assert_eq!((variables(cx), lamps(&panel, cx)), (0, 1));
        tool_step(&handed, cx, Undo);
        assert_eq!(lamps(&panel, cx), 0);

        // Forward again, what was taken back last first.
        tool_step(&handed, cx, Redo);
        assert_eq!((lamps(&panel, cx), variables(cx)), (1, 0));
        tool_step(&handed, cx, Redo);
        assert_eq!(variables(cx), 1);
        tool_step(&handed, cx, Redo);
        assert_eq!(comments_in(&panel, &id, cx), (1, 0));
        tool_step(&handed, cx, Redo);
        assert_eq!(comments_in(&panel, &id, cx), (1, 1));
        assert_eq!(state(&handed, cx).redo, None);
        let _ = std::fs::remove_dir_all(root);
    }

    #[gpui::test]
    fn the_revision_moves_with_every_edit_and_a_new_edit_ends_redo(cx: &mut gpui::TestAppContext) {
        use plugin_editor_api::UndoStep::Undo;
        let (panel, id, cx) = open_with_macro(cx);
        let handed = hand_over(&panel, cx);
        let before = state(&handed, cx);
        assert_eq!(state(&handed, cx), before, "reading it changes nothing");

        add_comment_to(&panel, &id, cx);
        let edited = state(&handed, cx);
        assert!(edited.revision > before.revision, "a graph not in front");
        panel.update(cx, add_lamp);
        cx.run_until_parked();
        let component = state(&handed, cx);
        assert!(component.revision > edited.revision, "a component");
        tool_step(&handed, cx, Undo);
        tool_step(&handed, cx, Undo);
        let undone = state(&handed, cx);
        assert!(undone.revision > component.revision && undone.redo.is_some());

        // The class is read whole once it has a folder.
        panel.update(cx, |panel, _| {
            panel.current_class_path = Some(
                crate::features::class_dirs::test_project("blueprint_undo_revision")
                    .join("Lamp.class"),
            );
        });
        let before_metadata = state(&handed, cx);
        assert_eq!(state(&handed, cx), before_metadata);
        panel.update(cx, |panel, _| {
            panel.blueprint_metadata.description = "a lamp".into();
        });
        assert!(
            state(&handed, cx).revision > before_metadata.revision,
            "a change no history holds"
        );

        // The macro's history still holds its comment, but the edit of the
        // main graph came after it was taken back.
        panel.update(cx, |panel, cx| add_comment(panel, cx));
        cx.run_until_parked();
        assert_eq!(state(&handed, cx).redo, None);
    }
}
