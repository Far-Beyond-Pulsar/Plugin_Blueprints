//! The Viewport tab: the class's components in a 3D view that follows the
//! editor's edits.

use editor_task_queue::{TaskDescription, TaskDuration};
use engine_backend::GizmoMode;
use gpui::*;
use pulsar_class::TRANSFORM_KEY;
use pulsar_scenedb::Entity as SceneEntity;
use ui::{
    button::{Button, ButtonVariants as _},
    dock::{Panel, PanelEvent},
    ActiveTheme, Selectable as _, Sizable as _,
};
use ui_common::in_task::InTask as _;
use ui_helio_viewport::preview::{PreviewEvent, PreviewScene, PreviewView};

use crate::editor::panel::BlueprintEditorPanel;
use crate::features::viewport::scene;

pub struct ViewportPanel {
    editor: WeakEntity<BlueprintEditorPanel>,
    focus_handle: FocusHandle,
    view: Entity<PreviewView>,
    /// Whether this tab is in front in the editor's own dock.
    tab_active: bool,
    /// Whether the editor's tab is in front. The inner dock is not told when
    /// it is not, so the editor says so ([`Self::set_editor_shown`]).
    editor_shown: bool,
    /// The instance in the view's scene.
    root: Option<SceneEntity>,
    /// Fingerprint of the components the scene holds, or last failed to.
    built: Option<u64>,
    /// The class's script as last compiled here, and the editor's compile
    /// count it was taken at.
    module: Option<(usize, Option<pulsar_script_vm::Module>)>,
    task: Option<Task<()>>,
    failed: Option<SharedString>,
    observing: Option<Subscription>,
    _picking: Subscription,
    /// The component slot the view shows as selected.
    selected: Option<String>,
}

/// The snap of the view's toolbar.
const SNAP_METRES: f32 = 0.25;
const SNAP_DEGREES: f32 = 15.0;

struct Made {
    scene: Option<(PreviewScene, SceneEntity)>,
    def: pulsar_class::registry::ClassDefinition,
    module: Option<pulsar_script_vm::Module>,
    built: u64,
}

impl ViewportPanel {
    pub fn new(editor: WeakEntity<BlueprintEditorPanel>, cx: &mut Context<Self>) -> Self {
        let view = cx.new(|cx| {
            PreviewView::new(
                "blueprint_editor",
                rust_i18n::t!("Blueprint.Viewport.Renderer").to_string(),
                rust_i18n::t!("Blueprint.Panel.Viewport").to_string(),
                cx,
            )
        });
        let picking = cx.subscribe(&view, |this, _, event, cx| this.on_view(event, cx));
        Self {
            editor,
            focus_handle: cx.focus_handle(),
            view,
            tab_active: true,
            editor_shown: true,
            root: None,
            built: None,
            module: None,
            task: None,
            failed: None,
            observing: None,
            _picking: picking,
            selected: None,
        }
    }

    /// Whether the view is on screen.
    fn shown(&self) -> bool {
        self.tab_active && self.editor_shown
    }

    /// The editor's tab came to the front or left it. A view that is not on
    /// screen draws nothing, and its renderer can be freed while a game plays
    /// in the editor.
    pub(crate) fn set_editor_shown(&mut self, shown: bool, cx: &mut App) {
        self.editor_shown = shown;
        self.follow_shown(cx);
    }

    fn follow_shown(&self, cx: &mut App) {
        let shown = self.shown();
        self.view.update(cx, |view, cx| view.set_visible(shown, cx));
    }

    /// The editor's selected component, by slot.
    fn editor_selection(&self, cx: &App) -> Option<String> {
        let editor = self.editor.upgrade()?;
        let editor = editor.read(cx);
        let index = editor.selected_prefab_component?;
        let component = editor.prefab_asset.components.get(index)?;
        Some(component.slot_id.clone())
    }

    /// Shows the editor's selection in the view.
    fn show_selection(&mut self, cx: &mut Context<Self>) {
        let selected = self.editor_selection(cx);
        if selected == self.selected {
            return;
        }
        let Some(root) = self.root else {
            return;
        };
        let Some(shared) = self.view.read(cx).scene().cloned() else {
            return;
        };
        let entity = {
            let Some(scene) = shared.try_read() else {
                cx.notify();
                return;
            };
            selected
                .as_deref()
                .and_then(|slot| scene::object_of(&scene.world, root, slot))
        };
        if self.view.update(cx, |view, _| view.select(entity)) {
            self.selected = selected;
        } else {
            cx.notify();
        }
    }

    fn on_view(&mut self, event: &PreviewEvent, cx: &mut Context<Self>) {
        let Some(shared) = self.view.read(cx).scene().cloned() else {
            return;
        };
        let Some(editor) = self.editor.upgrade() else {
            return;
        };
        match event {
            PreviewEvent::Picked(entity) => {
                let slot = entity.and_then(|entity| scene::slot_of(&shared.read().world, entity));
                self.selected = slot.clone();
                editor.update(cx, |editor, cx| {
                    let index = slot.and_then(|slot| {
                        let components = &editor.prefab_asset.components;
                        components.iter().position(|c| c.slot_id == slot)
                    });
                    match index {
                        Some(index) => editor.select_prefab_component(index),
                        None => editor.select_prefab_root(),
                    }
                    cx.notify();
                });
            }
            PreviewEvent::Moved(entities) => {
                let moves: Vec<_> = {
                    let scene = shared.read();
                    entities
                        .iter()
                        .filter_map(|&entity| {
                            let slot = scene::slot_of(&scene.world, entity)?;
                            Some((slot, scene::local_transform(&scene.world, entity)?))
                        })
                        .collect()
                };
                if moves.is_empty() {
                    return;
                }
                let built = editor.update(cx, |editor, cx| {
                    editor.edit_components("Blueprint.Undo.MoveComponent", None, cx, |prefab| {
                        for (slot, transform) in moves {
                            let mut components = prefab.components.iter_mut();
                            if let Some(data) = components
                                .find(|c| c.slot_id == slot)
                                .and_then(|c| c.data.as_object_mut())
                            {
                                data.insert(TRANSFORM_KEY.to_string(), transform.to_value());
                            }
                        }
                    });
                    editor.prefab_property_state.clear();
                    cx.notify();
                    scene::fingerprint(&editor.prefab_asset)
                });
                // The view already stands where the components now say.
                self.built = Some(built);
            }
        }
    }

    fn tool(
        &self,
        id: &'static str,
        label: String,
        mode: GizmoMode,
        cx: &mut Context<Self>,
    ) -> Button {
        Button::new(id)
            .ghost()
            .small()
            .label(label)
            .selected(self.view.read(cx).gizmo() == mode)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.view.update(cx, |view, cx| view.set_gizmo(mode, cx));
                cx.notify();
            }))
    }

    /// Brings the view up to the editor's components.
    fn sync(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = self.editor.upgrade() else {
            return;
        };
        if self.observing.is_none() {
            self.observing = Some(cx.observe(&editor, |_, _, cx| cx.notify()));
        }
        if self.task.is_some() {
            return;
        }
        let editor = editor.read(cx);
        let Some(dir) = editor.current_class_path.clone() else {
            return;
        };
        if editor.file_loading {
            return;
        }
        // Compiling is what brings the hook up to date, as for a game.
        let compiled = editor.compilation_history.len();
        // Taken here, compiled in the task: a compile reads files.
        let input = if self.module.as_ref().is_none_or(|(at, _)| *at != compiled) {
            self.built = None;
            Some(editor.compile_input(cx).ok())
        } else {
            None
        };
        let built = scene::fingerprint(&editor.prefab_asset);
        if self.built == Some(built) {
            return;
        }
        let cached = self.module.as_ref().and_then(|(_, module)| module.clone());
        let def = scene::definition(&dir, editor.prefab_asset.clone());
        let new_scene = self.root.is_none();
        self.task = Some(cx.in_task(
            TaskDescription::new(
                rust_i18n::t!("Blueprint.Task.Viewport").to_string(),
                "blueprint.editor",
                TaskDuration::Short,
            ),
            move |_| {
                let module = match input {
                    Some(input) => input
                        .and_then(|input| input.compile().ok())
                        .map(|(module, _)| module),
                    None => cached,
                };
                let scene = if new_scene {
                    Some(scene::build(&def, module.clone())?)
                } else {
                    // Decodes and loads off the UI thread; applied from cache.
                    pulsar_class::template(&def);
                    None
                };
                Ok::<_, String>(Made {
                    scene,
                    def,
                    module,
                    built,
                })
            },
            move |this, made, cx| {
                this.task = None;
                match made {
                    Ok(made) => {
                        this.module = Some((compiled, made.module.clone()));
                        this.apply(made, cx)
                    }
                    Err(why) => {
                        tracing::warn!("blueprint viewport: {why}");
                        this.module = Some((compiled, None));
                        this.built = Some(built);
                        this.failed = Some(why.into());
                    }
                }
                cx.notify();
            },
        ));
    }

    fn apply(&mut self, made: Made, cx: &mut Context<Self>) {
        self.failed = None;
        if let Some((preview, root)) = made.scene {
            self.selected = None;
            self.root = Some(root);
            self.view.update(cx, |view, cx| {
                view.look_at(glam::Vec3::new(0.0, 1.0, 0.0), 2.0, cx);
                view.set_scene(preview, cx);
            });
            // The tab may have been left while the scene was being made.
            self.follow_shown(cx);
            self.built = Some(made.built);
            return;
        }
        let Some(root) = self.root else {
            return;
        };
        let selected = self.editor_selection(cx);
        let written = self.view.update(cx, |view, _| {
            view.edit(|world| {
                scene::rebuild(world, root, &made.def, made.module);
                scene::object_of(world, root, selected.as_deref()?)
            })
        });
        // Not while the renderer reads the scene: the next render tries again.
        if written {
            self.built = Some(made.built);
            self.selected = selected;
        }
    }
}

impl EventEmitter<PanelEvent> for ViewportPanel {}

impl Focusable for ViewportPanel {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Panel for ViewportPanel {
    fn panel_name(&self) -> &'static str {
        "blueprint-viewport"
    }

    fn title(&self, _window: &Window, _cx: &App) -> AnyElement {
        rust_i18n::t!("Blueprint.Panel.Viewport")
            .to_string()
            .into_any_element()
    }

    fn closable(&self, _cx: &App) -> bool {
        false
    }

    fn inner_padding(&self, _cx: &App) -> bool {
        false
    }

    fn set_active(&mut self, active: bool, _window: &mut Window, cx: &mut App) {
        // A view with no scene yet keeps the flag and uses it when one comes.
        self.tab_active = active;
        self.follow_shown(cx);
    }
}

impl Render for ViewportPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync(cx);
        self.show_selection(cx);
        let tools = div()
            .flex()
            .gap_1()
            .p_1()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(self.tool(
                "bp-view-move",
                rust_i18n::t!("Blueprint.Viewport.Move").to_string(),
                GizmoMode::Translate,
                cx,
            ))
            .child(self.tool(
                "bp-view-rotate",
                rust_i18n::t!("Blueprint.Viewport.Rotate").to_string(),
                GizmoMode::Rotate,
                cx,
            ))
            .child(self.tool(
                "bp-view-scale",
                rust_i18n::t!("Blueprint.Viewport.Scale").to_string(),
                GizmoMode::Scale,
                cx,
            ))
            .child(
                Button::new("bp-view-snap")
                    .ghost()
                    .small()
                    .label(rust_i18n::t!("Blueprint.Viewport.Snap").to_string())
                    .selected(self.view.read(cx).snapping())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.view.update(cx, |view, cx| {
                            let (metres, degrees) = if view.snapping() {
                                (0.0, 0.0)
                            } else {
                                (SNAP_METRES, SNAP_DEGREES)
                            };
                            view.set_snap(metres, degrees, cx);
                        });
                        cx.notify();
                    })),
            )
            .child(
                Button::new("bp-view-frame")
                    .ghost()
                    .small()
                    .label(rust_i18n::t!("Blueprint.Viewport.Frame").to_string())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.view.update(cx, |view, cx| view.frame(cx));
                    })),
            );
        let note = self.failed.clone().or_else(|| {
            self.root.is_none().then(|| {
                rust_i18n::t!("Blueprint.Viewport.Opening")
                    .to_string()
                    .into()
            })
        });
        let picture = div()
            .flex_1()
            .min_h_0()
            .relative()
            .child(self.view.clone())
            .children(note.map(|note| {
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(note)
            }));
        div()
            .size_full()
            .flex()
            .flex_col()
            .track_focus(&self.focus_handle)
            .bg(cx.theme().background)
            .child(tools)
            .child(picture)
    }
}

#[cfg(test)]
mod tests {
    // Named one by one: a glob would bring in gpui's own `test` attribute.
    use super::BlueprintEditorPanel;
    use gpui::AppContext as _;
    use pulsar_scene_model::SceneWorldExt as _;
    use ui::dock::Panel as _;

    #[gpui::test]
    fn the_view_is_hidden_with_its_tab_and_with_the_editors(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();
        cx.update(ui::init);
        let window = cx.add_window(|_, _| gpui::Empty);
        window
            .update(cx, |_, window, cx| {
                let editor = cx.new(|cx| BlueprintEditorPanel::new(window, cx));
                editor.update(cx, |editor, cx| editor.initialize_workspace(window, cx));
                let viewport = editor
                    .read(cx)
                    .viewport_panel
                    .clone()
                    .expect("the workspace has a viewport tab");

                // The editor's tab is left (Play opens the Game tab).
                editor.update(cx, |editor, cx| editor.set_active(false, window, cx));
                assert!(!viewport.read(cx).shown());
                editor.update(cx, |editor, cx| editor.set_active(true, window, cx));
                assert!(viewport.read(cx).shown());

                // A graph is opened over the viewport tab: coming back to the
                // editor must not show the view behind it.
                viewport.update(cx, |viewport, cx| viewport.set_active(false, window, cx));
                editor.update(cx, |editor, cx| editor.set_active(false, window, cx));
                editor.update(cx, |editor, cx| editor.set_active(true, window, cx));
                assert!(!viewport.read(cx).shown());
            })
            .unwrap();
    }

    #[gpui::test]
    fn a_component_stays_selected_while_the_view_is_rebuilt(cx: &mut gpui::TestAppContext) {
        use super::{scene, Made};
        cx.executor().allow_parking();
        cx.update(ui::init);
        let window = cx.add_window(|_, _| gpui::Empty);
        window
            .update(cx, |_, window, cx| {
                let editor = cx.new(|cx| BlueprintEditorPanel::new(window, cx));
                editor.update(cx, |editor, cx| {
                    editor.initialize_workspace(window, cx);
                    editor.edit_components("Blueprint.Undo.AddComponent", None, cx, |prefab| {
                        prefab.components.push(pulsar_class::PrefabComponent {
                            slot_id: "lamp".into(),
                            class_name: "Lamp".into(),
                            enabled: true,
                            data: serde_json::json!({}),
                        });
                    });
                    editor.select_prefab_component(0);
                });
                let (view, prefab) = editor.read_with(cx, |editor, _| {
                    let view = editor.viewport_panel.clone().expect("a viewport tab");
                    (view, editor.prefab_asset.clone())
                });
                let def = scene::definition(std::path::Path::new("lamp.class"), prefab);
                let made = |scene, built| Made {
                    scene,
                    def: def.clone(),
                    module: None,
                    built,
                };
                view.update(cx, |view, cx| {
                    let scene = scene::build(&def, None).expect("a scene");
                    view.apply(made(Some(scene), 1), cx);
                    view.show_selection(cx);
                    let (root, shared) = (
                        view.root.unwrap(),
                        view.view.read(cx).scene().unwrap().clone(),
                    );
                    let lamp = || {
                        let scene = shared.read();
                        let lamp = scene::object_of(&scene.world, root, "lamp");
                        assert!(lamp.is_some());
                        assert_eq!(scene.world.selected_entity(), lamp);
                        lamp
                    };
                    let first = lamp();
                    view.apply(made(None, 2), cx);
                    assert_ne!(lamp(), first, "the rebuild replaces the object");
                    assert_eq!(view.built, Some(2));

                    // The renderer reads the scene: nothing changes until later.
                    let reading = shared.read();
                    view.apply(made(None, 3), cx);
                    assert_eq!(view.built, Some(2));
                    drop(reading);
                    lamp();
                });
            })
            .unwrap();
    }
}
