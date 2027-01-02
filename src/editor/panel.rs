//! Core panel struct and initialization
//!
//! This module contains the main `BlueprintEditorPanel` struct definition,
//! constructors, and basic accessors.

use gpui::*;

use std::collections::{HashMap, HashSet};

use ui::{
    confirm::ConfirmHost,
    input::{InputEvent, InputState},
    resizable::ResizableState,
    scroll::ScrollbarState,
    VirtualListScrollHandle,
};

use super::tabs::{GraphTab, TabDoc};
use crate::core::types::*;
use crate::editor::graph_canvas_panel::GraphCanvasPanel;
use crate::editor::viewport_panel::ViewportPanel;
use crate::editor::workspace_panels::FindPanel;

use crate::features::variables::ClassVariable;
use graphy_blueprint::{LibraryManager, SubGraph};
use pulsar_class::prefab::PrefabAsset;
use ui::dock::{DockItem, DockPlacement};
use ui::dropdown::{SearchableList, SearchableListEvent};

/// Which item is being renamed inline in a hierarchy panel.
#[derive(Clone, Debug, PartialEq)]
pub enum RenameTarget {
    Event(String),
    Macro(String),
}

/// Main Blueprint Editor Panel struct
pub struct BlueprintEditorPanel {
    pub(super) focus_handle: FocusHandle,
    /// What the graph file held when it was last read or written here.
    pub(crate) seen: ui_common::document_io::Seen,
    pub(crate) me: WeakEntity<Self>,
    /// Asset metadata is kept intact across UI edits and serialization.
    pub blueprint_metadata: graphy_blueprint::BlueprintMetadata,
    /// Project root used for VFS-backed trait discovery and index refresh.
    pub project_root: Option<std::path::PathBuf>,
    pub implemented_trait_catalog: Vec<crate::features::traits::TraitAssetSummary>,
    pub implemented_trait_catalog_error: Option<String>,
    pub implemented_trait_catalog_loaded: bool,
    pub implemented_trait_catalog_loading: bool,
    pub implemented_trait_catalog_refresh_pending: bool,
    /// The message and whether it reports a failure.
    pub implemented_trait_status: Option<(String, bool)>,
    pub implemented_trait_picker:
        Entity<SearchableList<crate::features::traits::TraitAssetSummary>>,

    // Workspace with full docking support
    pub(crate) workspace: Option<Entity<ui::workspace::Workspace>>,
    /// The window the editor last drew in: a tab can be dragged to another.
    pub(crate) rendered_in: Option<AnyWindowHandle>,
    /// The graph tabs the tool call in hand opened; `true` for a tab that is
    /// new, `false` for one the person had closed in the dock.
    pub(crate) tool_tabs: Vec<(String, bool)>,
    pub(super) find_panel: Option<Entity<FindPanel>>,
    /// Told when the editor's tab is left, which the inner dock is not.
    pub(crate) viewport_panel: Option<Entity<ViewportPanel>>,

    // File I/O
    pub current_class_path: Option<std::path::PathBuf>,
    pub tab_title: Option<String>,
    /// Initial graph data is being read on the background executor.
    pub file_loading: bool,
    /// The read of the class's files (or of the macro libraries) in flight.
    /// A newer one replaces it; closing the editor drops it.
    pub(crate) reading: Option<gpui::Task<()>>,
    /// Whether the class has been shown once: a read that fails after that
    /// keeps what is shown.
    pub(crate) shown: bool,
    /// Set when a requested file could not be loaded. Failed opens render an
    /// explicit error state instead of presenting an empty, editable document.
    pub load_error: Option<String>,

    // Variables system
    pub class_variables: Vec<ClassVariable>,
    pub selected_variable: Option<usize>,
    pub is_creating_variable: bool,
    pub variable_name_input: Entity<InputState>,
    /// The default value field of the selected variable, and whose it holds.
    pub(crate) variable_default_input: Entity<InputState>,
    pub(crate) variable_default_of: Option<String>,
    pub variable_type_dropdown:
        Entity<ui::dropdown::DropdownState<Vec<crate::features::variables::TypeItem>>>,
    pub dragging_variable: Option<crate::features::variables::VariableDrag>,
    pub variable_drop_menu_position: Option<Point<f32>>,

    // Prefab sidecar authoring
    pub prefab_asset: PrefabAsset,
    /// Readable slot ids the load replaced, recorded in `class.json` by the
    /// next save (the load itself writes nothing).
    pub prefab_slot_aliases: std::collections::BTreeMap<String, String>,
    pub prefab_component_list: Entity<SearchableList<&'static str>>,
    pub show_add_component_dialog: bool,
    pub prefab_property_state: ui_common::reflected_properties_panel::PropertyStateManager,
    pub prefab_collapsed_categories: HashSet<(usize, String)>,
    pub prefab_expanded_categories: HashSet<(usize, String)>,
    pub selected_prefab_component: Option<usize>,
    /// Slot ids of the components whose children the tree hides.
    pub collapsed_prefab_components: HashSet<String>,
    /// Slot id of the component whose parents were last opened for being
    /// selected, so that they can be closed again while it stays selected.
    pub revealed_prefab_component: Option<String>,

    // Subscriptions
    pub subscriptions: Vec<Subscription>,

    // Compilation
    pub compilation_status: CompilationStatus,
    pub compilation_history: Vec<CompilationHistoryEntry>,
    /// The compile in progress and the result of the latest one.
    pub(crate) compiles: crate::features::compilation::report::CompileRuns,
    /// The latest compile in the Problems panel.
    pub(crate) compile_findings: crate::features::compilation::findings::CompileFindings,
    /// Diagnostics from the last validation stage run (#656 preflight).
    pub validation_problems: Vec<String>,
    pub compile_mode: crate::core::types::CompileMode,
    pub compiler_output_scroll_handle: VirtualListScrollHandle,
    pub compiler_output_scrollbar_state: ScrollbarState,
    pub find_search_input: Entity<InputState>,
    pub find_search_query: String,
    pub find_output_scroll_handle: VirtualListScrollHandle,
    pub find_output_scrollbar_state: ScrollbarState,

    // Library/macro system
    pub library_manager: LibraryManager,
    pub subgraphs: Vec<SubGraph>,
    pub selected_macro: Option<usize>,
    // Event system (mirrors macro storage pattern)
    pub local_event_defs: Vec<crate::core::graph::EventDefinition>,
    /// Host-owned event signatures used by the palette and graph linker.
    pub(crate) component_event_metadata: Vec<plugin_editor_api::ComponentEventMetadata>,
    pub selected_event: Option<usize>,

    // Rename state — shared across event/macro/variable panels
    pub renaming_target: Option<RenameTarget>,
    pub rename_input: Entity<InputState>,

    // The sidebar trees' rows as persistent lists, so each keeps its scroll
    // position across renders and builds only the rows on screen.
    pub variables_list: ui::HierarchyListState<usize>,
    pub events_list: ui::HierarchyListState<usize>,
    pub macros_list: ui::HierarchyListState<usize>,
    pub prefab_components_list: ui::HierarchyListState<usize>,

    // Tab system
    /// Subgraph/library/event data the canvas profile presents nodes from.
    pub profile_data: crate::canvas_profile::SharedProfileData,
    pub open_tabs: Vec<GraphTab>,
    pub active_tab_index: usize,
    pub graph_panels: Vec<(String, Entity<GraphCanvasPanel>)>,
    /// Whether the editor's tab is in front. The inner dock is not told when it is not.
    pub(crate) editor_shown: bool,
    pub graph_workspace_tabs_dirty: bool,

    // Overlay toggles
    pub show_debug_overlay: bool,
    pub show_minimap: bool,
    pub show_graph_controls: bool,
    pub wire_active_test_mode: bool,
    pub wire_hidden_test_mode: bool,
    pub running_nodes: HashSet<String>,
    pub graph_anim_start: std::time::Instant,

    // Pin hover tooltip state
    pub hovered_pin_tooltip: Option<String>,
    pub hovered_pin_tooltip_pos: Option<Point<Pixels>>,

    // Tab drag state
    pub dragging_tab: Option<TabDragInfo>,

    pub is_dirty: bool, // Whether there are unsaved changes
    /// Asks before a reload loses unsaved changes.
    pub(crate) confirm: ConfirmHost,
    /// True while a toolbar save is running in the editor task queue.
    pub is_saving: bool,
    /// Who is told how the running save ends.
    pub(crate) save_waiters: Vec<std::sync::mpsc::Sender<crate::ai_tools::SaveOutcome>>,

    /// The host's undo histories (Pulsar-Native#931), once given them.
    pub undo_service: Option<plugin_editor_api::UndoService>,
    /// This editor's Undo and Redo as handed to the host, which holds no more
    /// than a weak hold of it.
    pub(crate) undo_hand_over: Option<std::sync::Arc<dyn plugin_editor_api::EditorUndo>>,
    /// The edits of the class beside its graphs, whichever part made them.
    pub(crate) class_history:
        plugin_editor_api::SharedHistory<crate::features::undo::class::ClassEdit>,
    /// The blueprint's identity in the host's undo histories, found by the
    /// read of its files.
    pub(crate) document_id: Option<plugin_editor_api::DocumentId>,
    /// Refuses the AI tools until the class is first read.
    pub(crate) ai_loading: Option<crate::ai_tools::PendingLoad>,

    // ── Debugger ──────────────────────────────────────────────────────────────
    pub debugger: crate::features::debug::Debugging,

    // ── Macro drag ────────────────────────────────────────────────────────────
    /// Payload from a macro drag that is in flight toward the canvas.
    pub dragging_macro: Option<crate::features::macros::MacroDrag>,

    // ── Macro pin editor state ────────────────────────────────────────────────
    /// When Some: true = adding an input, false = adding an output.
    pub macro_pin_add_mode: Option<bool>,

    // ── Properties panel inline editors ──────────────────────────────────────
    /// Name inputs for macro pins: (macro_id, pin_index, is_input) → Entity
    pub macro_pin_name_inputs: HashMap<(String, usize, bool), Entity<InputState>>,
    /// Type inputs for macro pins: (macro_id, pin_index, is_input) → Entity
    pub macro_pin_type_inputs: HashMap<(String, usize, bool), Entity<InputState>>,
    /// Name inputs for event fields: (event_uid, field_index) → Entity
    pub event_field_name_inputs: HashMap<(String, usize), Entity<InputState>>,
    /// Type inputs for event fields: (event_uid, field_index) → Entity
    pub event_field_type_inputs: HashMap<(String, usize), Entity<InputState>>,

    /// Live sharing of the class with others in the session.
    pub(crate) share: ui::collab::ModelShare,
}

/// Information about a tab being dragged
#[derive(Clone, Debug)]
pub struct TabDragInfo {
    pub panel_id: usize,  // Which panel the tab came from
    pub tab_index: usize, // Which tab is being dragged
    pub label: String,
    pub icon: ui::IconName,
}

/// Compilation history entry
#[derive(Clone, Debug)]
pub struct CompilationHistoryEntry {
    pub timestamp: String,
    pub state: CompilationState,
    pub stage: String,
    pub message: String,
    pub detail: Option<String>,
}

/// A reload is about to replace the canvas: an edit made now would be lost,
/// and a save is skipped while reading.
const STILL_LOADING: &str = "The Blueprint is still loading from disk. Nothing was read, changed \
                             or saved; retry the call in a moment.";

/// The editor as the AI tools' requests reach it.
struct EditorCanvas {
    editor: WeakEntity<BlueprintEditorPanel>,
    cx: AsyncApp,
    window: AnyWindowHandle,
    session_key: std::path::PathBuf,
    /// The class the bridge was registered for.
    registered: Option<std::path::PathBuf>,
}

impl EditorCanvas {
    fn with_editor<R>(
        &mut self,
        work: impl FnOnce(
            &mut BlueprintEditorPanel,
            &mut Window,
            &mut Context<BlueprintEditorPanel>,
        ) -> Result<R, String>,
    ) -> Result<R, String> {
        let editor = self.editor.clone();
        let drawn = editor.read_with(&self.cx, |editor, _| editor.rendered_in);
        if let Some(drawn) = drawn.ok().flatten() {
            if self.cx.update_window(drawn, |_, _, _| ()).is_ok() {
                self.window = drawn;
            }
        }
        let window = self.window;
        self.cx
            .update_window(window, |_, window, cx| {
                editor.update(cx, |editor, cx| {
                    if editor.file_loading {
                        return Err(STILL_LOADING.to_string());
                    }
                    work(editor, window, cx)
                })
            })
            .and_then(|inner| inner)
            .map_err(|error| error.to_string())
            .and_then(|result| result)
    }
}

impl crate::ai_tools::LiveCanvas for EditorCanvas {
    fn on_editor(&mut self, work: crate::ai_tools::EditorWork) -> crate::ai_tools::EditorAnswer {
        let registered = self.registered.clone();
        self.with_editor(|editor, window, cx| {
            if editor.current_class_path != registered {
                return Err(rust_i18n::t!("Blueprint.Error.NotLoaded").into_owned());
            }
            work(editor, window, cx)
        })
    }

    fn read(
        &mut self,
        graph: Option<&str>,
        edit: bool,
    ) -> Result<crate::ai_tools::CanvasRead, String> {
        self.with_editor(|editor, window, cx| editor.tool_read(graph, edit, window, cx))
    }

    fn apply(
        &mut self,
        graph: Option<&str>,
        before: &graphy::GraphDescription,
        after: &graphy::GraphDescription,
    ) -> Result<crate::ai_tools::AiGraphUpdateAck, String> {
        let (session_key, registered) = (self.session_key.clone(), self.registered.clone());
        self.with_editor(|editor, window, cx| {
            let registered = registered.as_deref();
            editor.check_registered(&session_key, registered)?;
            let canvas = editor.tool_canvas(graph, window, cx)?;
            let ack = editor.apply_ai_graph_update(&canvas, before, after, cx)?;
            if !ack.applied {
                // The call fails with "retry": it leaves no tab either.
                editor.end_tool_call(true, window, cx);
            }
            Ok(ack)
        })
    }

    fn save(&mut self) -> Result<crate::ai_tools::SaveWait, String> {
        self.with_editor(|editor, window, cx| editor.save_and_report(window, cx))
    }

    fn compile(
        &mut self,
        start: bool,
    ) -> Result<crate::features::compilation::compiler::CompileAsk, String> {
        self.with_editor(|editor, _, cx| editor.compile_for_tool(start, cx))
    }

    fn with_panel(&mut self, work: crate::ai_tools::PanelWork) -> Result<(), String> {
        let registered = self.registered.clone();
        self.with_editor(|editor, window, cx| {
            if editor.current_class_path != registered {
                return Err(rust_i18n::t!("Blueprint.Error.NotLoaded").into_owned());
            }
            work(editor, window, cx);
            Ok(())
        })
    }

    fn on_canvas(
        &mut self,
        graph: Option<&str>,
        work: crate::ai_tools::NodeWork,
    ) -> Result<serde_json::Value, String> {
        let registered = self.registered.clone();
        let canvas = self.with_editor(|editor, window, cx| {
            if editor.current_class_path != registered {
                return Err(rust_i18n::t!("Blueprint.Error.NotLoaded").into_owned());
            }
            editor.tool_canvas(graph, window, cx)
        })?;
        // Not inside the editor's update: the canvas reads the editor.
        self.cx
            .update_window(self.window, |_, _, cx| {
                canvas.update(cx, |canvas, cx| work.run(canvas, cx))
            })
            .map_err(|error| error.to_string())
            .and_then(|result| result)
    }

    fn call_ended(&mut self, failed: bool) {
        // With no editor or window left there is no tab to close.
        let _ = self.with_editor(|editor, window, cx| {
            editor.end_tool_call(failed, window, cx);
            Ok(())
        });
    }
}

impl BlueprintEditorPanel {
    /// Bridge synchronous AI tool calls to the GPUI-owned live canvas. Tool
    /// calls run on worker threads; this task applies each graph snapshot on
    /// the UI thread and acknowledges it before the tool reports success.
    pub(crate) fn attach_ai_graph_updates(
        &mut self,
        session_key: std::path::PathBuf,
        window_handle: AnyWindowHandle,
        cx: &mut Context<Self>,
    ) {
        let initial = self
            .main_canvas()
            .map(|canvas| canvas.read(cx).graph(cx).clone())
            .unwrap_or_else(|| graphy::GraphDescription::new("EventGraph"));
        // What the bridge is registered for: an edit that arrives once the panel
        // shows another class is refused. Compared as held, without the disk.
        let registered = self.current_class_path.clone();
        let receiver = crate::ai_tools::register_live_editor(
            session_key.clone(),
            initial,
            self.profile_data.clone(),
        );
        cx.spawn(async move |this, cx| {
            let mut canvas: Box<dyn crate::ai_tools::LiveCanvas> = Box::new(EditorCanvas {
                editor: this,
                cx: cx.clone(),
                window: window_handle,
                session_key,
                registered,
            });
            // A job whose caller gave up does nothing.
            while let Ok(job) = receiver.recv().await {
                job(&mut canvas);
            }
        })
        .detach();
    }

    /// The canvas of the main event graph.
    pub fn main_canvas(&self) -> Option<&Entity<GraphCanvasPanel>> {
        let tab = self.open_tabs.iter().find(|tab| tab.is_main)?;
        self.graph_panels
            .iter()
            .find(|(id, _)| id == &tab.id)
            .map(|(_, canvas)| canvas)
    }

    /// Refuses an edit that arrives once this editor shows another class than
    /// the one the tools were given.
    fn check_registered(
        &self,
        file_path: &std::path::Path,
        registered: Option<&std::path::Path>,
    ) -> Result<(), String> {
        let Some(open_path) = self.current_class_path.as_deref() else {
            return Err(rust_i18n::t!("Blueprint.Error.NotLoaded").into_owned());
        };
        if Some(open_path) != registered {
            return Err(rust_i18n::t!(
                "Blueprint.Error.WrongEditor",
                requested = file_path.display(),
                open = open_path.display()
            )
            .into_owned());
        }
        Ok(())
    }

    fn apply_ai_graph_update(
        &mut self,
        canvas: &Entity<GraphCanvasPanel>,
        before: &graphy::GraphDescription,
        after: &graphy::GraphDescription,
        cx: &mut Context<Self>,
    ) -> Result<crate::ai_tools::AiGraphUpdateAck, String> {
        let current_graph = canvas.read(cx).graph(cx).clone();
        if !crate::ai_tools::graphs_match(&current_graph, before) {
            return Ok(crate::ai_tools::AiGraphUpdateAck {
                graph: current_graph,
                applied: false,
            });
        }

        canvas
            .update(cx, |canvas, cx| canvas.replace_graph("AI edit", after, cx))
            .map_err(|error| error.to_string())?;
        let graph = canvas.read(cx).graph(cx).clone();
        Ok(crate::ai_tools::AiGraphUpdateAck {
            graph,
            applied: true,
        })
    }

    /// Create a new blueprint editor panel
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        use ui_common::in_task::InTask as _;

        let mut panel = Self::new_internal(None, window, cx);
        panel.reading = Some(cx.in_task(
            Self::read_task(),
            |_| crate::io::libraries::load_all(),
            |panel, libraries, cx| {
                panel.library_manager = libraries;
                panel.refresh_canvases(cx);
            },
        ));
        panel
    }

    /// Create a new blueprint editor panel with a file path (for plugin)
    pub fn new_with_path(
        file_path: std::path::PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        tracing::info!(
            ">>> new_with_path: file_path={:?}, graph_file={:?}",
            file_path,
            file_path.join("graph_save.json"),
        );

        let mut panel = Self::new_internal(Some(file_path.clone()), window, cx);
        panel.set_path(file_path.clone());
        panel.read_document(
            file_path.join("graph_save.json"),
            window.window_handle(),
            cx,
        );

        Ok(panel)
    }

    /// Build a non-editable panel that explains why a requested blueprint
    /// could not be opened. Keeping this as the same panel type lets both
    /// provider paths report the failure without fabricating a blank document.
    pub fn new_with_load_error(
        file_path: std::path::PathBuf,
        error: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut panel = Self::new_internal(Some(file_path), window, cx);
        panel.load_error = Some(error);
        panel
    }

    /// Internal constructor with sample graph
    fn new_internal(
        project_path: Option<std::path::PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let _resizable_state = ResizableState::new(cx);
        let _left_sidebar_resizable_state = ResizableState::new(cx);

        // A sample graph unless a file is about to be loaded.
        let main_doc = if project_path.is_some() {
            TabDoc::empty("EventGraph")
        } else {
            Self::create_sample_graph()
        };

        let mut engine_classes = pulsar_reflection::REGISTRY.get_class_names();
        // A placed class's own marker component is not a prefab component.
        engine_classes.retain(|name| !crate::features::prefabs::is_internal_component(name));
        engine_classes.sort();
        let prefab_component_list = cx.new(|cx| {
            SearchableList::new(window, cx, engine_classes, |name| name.to_string())
                .with_empty_text(rust_i18n::t!("Blueprint.Panel.NoComponentsFound").to_string())
                .with_max_width(px(260.0))
                .with_max_height(px(320.0))
                .with_icon_getter(|_| ui::IconName::Component)
        });
        cx.subscribe(
            &prefab_component_list,
            |this, _, event: &SearchableListEvent<&'static str>, cx| {
                if let SearchableListEvent::Select(class_name) = event {
                    this.add_prefab_component(class_name.to_string(), cx);
                    this.refresh_catalog(cx);
                    this.show_add_component_dialog = false;
                    cx.notify();
                }
            },
        )
        .detach();

        let implemented_trait_picker = cx.new(|cx| {
            SearchableList::new(
                window,
                cx,
                Vec::<crate::features::traits::TraitAssetSummary>::new(),
                |asset| format!("{} · {} · {}", asset.display_name, asset.name, asset.path),
            )
            .with_empty_text(rust_i18n::t!("Blueprint.Panel.NoAdditionalTraits").to_string())
            .with_max_width(px(380.0))
            .with_max_height(px(360.0))
            .with_icon_getter(|_| ui::IconName::Code)
        });
        cx.subscribe_in(
            &implemented_trait_picker,
            window,
            |editor,
             _picker,
             event: &SearchableListEvent<crate::features::traits::TraitAssetSummary>,
             _window,
             cx| {
                if let SearchableListEvent::Select(asset) = event {
                    editor.add_implemented_trait(&asset.id, cx);
                }
            },
        )
        .detach();

        let mut trait_events = engine_fs::subscribe();
        cx.spawn(async move |this, cx| loop {
            // The bus outlives everyone, so an error means events were missed.
            let event = trait_events.recv().await.ok();
            let alive = this.update(cx, |editor, cx| match &event {
                Some(event) => editor.refresh_for_trait_asset_event(&event.path, cx),
                None => editor.rescan_implemented_trait_catalog(cx),
            });
            if alive.is_err() {
                break;
            }
        })
        .detach();

        let variable_default_input: Entity<InputState> = cx.new(|cx| InputState::new(window, cx));
        cx.subscribe_in(
            &variable_default_input,
            window,
            |this, input, event: &InputEvent, _window, cx| {
                if matches!(event, InputEvent::Change | InputEvent::Blur) {
                    // On leaving too: undoing in the field changes it silently.
                    let text = input.read(cx).text().to_string();
                    this.set_variable_default(&text, cx);
                }
            },
        )
        .detach();

        let rename_input: Entity<InputState> = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(rust_i18n::t!("Blueprint.Panel.RenamePlaceholder").to_string())
        });
        // Commit rename on blur or Enter
        cx.subscribe_in(
            &rename_input,
            window,
            move |this, input, event: &InputEvent, _window, cx| {
                if matches!(event, InputEvent::Blur | InputEvent::PressEnter { .. }) {
                    if let Some(target) = this.renaming_target.take() {
                        let new_name = input.read(cx).text().to_string().trim().to_string();
                        if !new_name.is_empty() {
                            match target {
                                RenameTarget::Event(uid) => {
                                    let edit = this.rename_event_def(&uid, new_name, cx);
                                    this.sync_all_events(edit, cx);
                                }
                                RenameTarget::Macro(id) => {
                                    this.rename_local_macro(&id, new_name, cx);
                                }
                            }
                        }
                        cx.notify();
                    }
                }
            },
        )
        .detach();

        // ── Find panel search input ────────────────────────────────────────────
        let find_search_input: Entity<InputState> = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(rust_i18n::t!("Blueprint.Panel.SearchNodesPlaceholder").to_string())
        });
        cx.subscribe_in(
            &find_search_input,
            window,
            move |this, input, _event: &InputEvent, _window, cx| {
                this.find_search_query = input.read(cx).text().to_string();
                cx.notify();
            },
        )
        .detach();

        super::keys::bind_default_keys(cx);
        let share = ui::collab::share_model(super::sharing::SHARED_FIELDS, window, cx);

        // Script errors from Play-in-Editor select the failing node.
        Self::watch_script_problems(cx);
        Self::watch_class_defaults(cx);
        Self::watch_debugger(cx);

        let focus_handle = cx.focus_handle();
        let focus_kept = Self::keep_focus(&focus_handle, window, cx);

        Self {
            focus_handle,
            blueprint_metadata: graphy_blueprint::BlueprintMetadata::default(),
            project_root: None,
            implemented_trait_catalog: Vec::new(),
            implemented_trait_catalog_error: None,
            implemented_trait_catalog_loaded: false,
            implemented_trait_catalog_loading: false,
            implemented_trait_catalog_refresh_pending: false,
            implemented_trait_status: None,
            implemented_trait_picker,
            workspace: None, // Will be initialized in render
            rendered_in: None,
            tool_tabs: Vec::new(),
            find_panel: None,
            viewport_panel: None,
            current_class_path: None,
            tab_title: None,
            file_loading: false,
            reading: None,
            shown: false,
            load_error: None,
            class_variables: Vec::new(),
            selected_variable: None,
            is_creating_variable: false,
            variable_default_input,
            variable_default_of: None,
            variable_name_input: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(rust_i18n::t!("Blueprint.Variables.NamePlaceholder").to_string())
            }),
            variable_type_dropdown: cx
                .new(|cx| ui::dropdown::DropdownState::new(Vec::new(), None, window, cx)),
            dragging_variable: None,
            variable_drop_menu_position: None,
            prefab_slot_aliases: Default::default(),
            prefab_asset: PrefabAsset {
                prefab_version: 1,
                name: "Prefab".into(),
                ..Default::default()
            },
            prefab_component_list,
            show_add_component_dialog: false,
            prefab_property_state: ui_common::reflected_properties_panel::PropertyStateManager::new(
            ),
            prefab_collapsed_categories: HashSet::new(),
            prefab_expanded_categories: HashSet::new(),
            selected_prefab_component: None,
            collapsed_prefab_components: HashSet::new(),
            revealed_prefab_component: None,
            subscriptions: vec![focus_kept],
            compilation_status: CompilationStatus::default(),
            compilation_history: Vec::new(),
            compiles: Default::default(),
            compile_findings: crate::features::compilation::findings::CompileFindings::new(
                window, cx,
            ),
            validation_problems: Vec::new(),
            compile_mode: crate::settings::compile_mode(),
            compiler_output_scroll_handle: VirtualListScrollHandle::new(),
            compiler_output_scrollbar_state: ScrollbarState::default(),
            find_search_input,
            find_search_query: String::new(),
            find_output_scroll_handle: VirtualListScrollHandle::new(),
            find_output_scrollbar_state: ScrollbarState::default(),
            // Read with the class, off this thread.
            library_manager: LibraryManager::default(),
            subgraphs: Vec::new(),
            selected_macro: None,
            local_event_defs: Vec::new(),
            component_event_metadata: cx
                .try_global::<plugin_editor_api::ComponentEventCatalog>()
                .map(|catalog| catalog.events.clone())
                .unwrap_or_default(),
            selected_event: None,
            renaming_target: None,
            rename_input,
            variables_list: Default::default(),
            events_list: Default::default(),
            macros_list: Default::default(),
            prefab_components_list: Default::default(),
            profile_data: Default::default(),
            open_tabs: vec![GraphTab::new_main(main_doc)],
            active_tab_index: 0,
            graph_panels: Vec::new(),
            editor_shown: true,
            graph_workspace_tabs_dirty: true,
            show_debug_overlay: true,
            show_minimap: true,
            show_graph_controls: true,
            wire_active_test_mode: false,
            wire_hidden_test_mode: false,
            running_nodes: HashSet::new(),
            graph_anim_start: std::time::Instant::now(),
            hovered_pin_tooltip: None,
            hovered_pin_tooltip_pos: None,
            dragging_tab: None,
            is_dirty: false,
            confirm: ConfirmHost::new(cx),
            is_saving: false,
            save_waiters: Vec::new(),
            seen: Default::default(),
            me: cx.weak_entity(),
            undo_service: None,
            undo_hand_over: None,
            class_history: Default::default(),
            document_id: None,
            ai_loading: None,
            debugger: Default::default(),
            dragging_macro: None,
            macro_pin_add_mode: None,
            macro_pin_name_inputs: HashMap::new(),
            macro_pin_type_inputs: HashMap::new(),
            event_field_name_inputs: HashMap::new(),
            event_field_type_inputs: HashMap::new(),
            share,
        }
    }

    /// A small demonstration graph: an event wired to a print node.
    fn create_sample_graph() -> TabDoc {
        use graphy_gpui::GraphProfile as _;
        let profile = crate::canvas_profile::BlueprintProfile::blueprint(Default::default());
        let mut graph = graphy::GraphDescription::new("EventGraph");
        let begin = profile.create_node("begin_play", "begin", graphy::Position::new(100.0, 200.0));
        let print =
            profile.create_node("print_string", "print", graphy::Position::new(420.0, 200.0));
        if let (Some(begin), Some(print)) = (begin, print) {
            let from = begin
                .outputs
                .iter()
                .find(|p| p.data_type().is_execution())
                .map(|p| p.id.clone());
            let to = print
                .inputs
                .iter()
                .find(|p| p.data_type().is_execution())
                .map(|p| p.id.clone());
            graph.add_node(begin);
            graph.add_node(print);
            if let (Some(from), Some(to)) = (from, to) {
                graph.add_connection(graphy::Connection::execution("begin", from, "print", to));
            }
        }
        TabDoc::new(graph, Default::default())
    }

    /// Replace the current runtime execution set used by node highlighting.
    pub fn set_running_nodes<I, S>(&mut self, node_ids: I, cx: &mut Context<Self>)
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let ids: Vec<String> = node_ids
            .into_iter()
            .map(|id| id.as_ref().to_string())
            .collect();
        for (_, canvas) in self.graph_panels.clone() {
            canvas.update(cx, |canvas, cx| canvas.set_running_nodes(ids.iter(), cx));
        }
        cx.notify();
    }

    /// Mark/unmark a single node as executing.
    pub fn set_node_running(
        &mut self,
        node_id: impl AsRef<str>,
        running: bool,
        cx: &mut Context<Self>,
    ) {
        let node_id = node_id.as_ref().to_string();
        for (_, canvas) in self.graph_panels.clone() {
            canvas.update(cx, |canvas, cx| {
                let mut ids: std::collections::HashSet<String> = canvas
                    .profile_data
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .running
                    .clone();
                if running {
                    ids.insert(node_id.clone());
                } else {
                    ids.remove(&node_id);
                }
                canvas.set_running_nodes(ids, cx);
            });
        }
        cx.notify();
    }

    /// Clear all runtime execution highlights.
    pub fn clear_running_nodes(&mut self, cx: &mut Context<Self>) {
        self.set_running_nodes(std::iter::empty::<&str>(), cx);
    }

    /// Take the keyboard focus when what had it in this editor is gone, such as
    /// a menu that closed or a field that is no longer shown. The focus would
    /// be nowhere, and the editor's keys would do nothing until the next click.
    fn keep_focus(
        editor: &FocusHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Subscription {
        cx.on_focus_out(editor, window, |this, event, window, cx| {
            // Still said to be focused, so it was not moved elsewhere. An
            // inactive window reports the same, and keeps its focus.
            let gone = window
                .focused(cx)
                .is_none_or(|focused| event.blurred == focused);
            if gone && window.is_window_active() {
                this.focus_handle.focus(window, cx);
            }
        })
    }

    /// Get focus handle
    pub fn focus_handle(&self) -> &FocusHandle {
        &self.focus_handle
    }

    pub fn active_canvas(
        &self,
    ) -> Option<&Entity<crate::editor::graph_canvas_panel::GraphCanvasPanel>> {
        let tab_id = self.open_tabs.get(self.active_tab_index)?.id.as_str();
        self.graph_panels
            .iter()
            .find(|(id, _)| id == tab_id)
            .map(|(_, entity)| entity)
    }

    /// Clear all sidebar selections so the Properties panel can switch modes.
    /// Keeps `selected_*` fields that match `keep` (bitmask).
    pub fn clear_sidebar_selections(
        &mut self,
        keep_variable: bool,
        keep_macro: bool,
        keep_event: bool,
        keep_prefab: bool,
    ) {
        if !keep_variable {
            self.selected_variable = None;
        }
        if !keep_macro {
            self.selected_macro = None;
        }
        if !keep_event {
            self.selected_event = None;
        }
        if !keep_prefab {
            self.selected_prefab_component = None;
        }
    }

    /// Clear graph-node / comment selections on the active canvas.
    pub fn clear_graph_selections(&mut self, cx: &mut Context<Self>) {
        if let Some(canvas) = self.active_canvas().cloned() {
            canvas.update(cx, |canvas, cx| {
                canvas.canvas.update(cx, |c, cx| {
                    c.controller_mut().selection.clear();
                    cx.notify();
                });
            });
        }
    }

    // ============================================================================
    // Tab Operations
    // ============================================================================

    /// Takes every tab's canvas panel out of the dock (a new document is loading).
    pub(crate) fn remove_graph_panels(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let previous: Vec<_> = std::mem::take(&mut self.graph_panels);
        if let Some(workspace) = self.workspace.clone() {
            for (_, panel) in previous {
                workspace.update(cx, |workspace, cx| {
                    workspace.remove_panel(panel, DockPlacement::Center, window, cx);
                });
            }
        }
    }

    pub(crate) fn refresh_graph_workspace_tabs(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.graph_workspace_tabs_dirty {
            return;
        }

        let Some(workspace_entity) = self.workspace.clone() else {
            tracing::info!(
                ">>> refresh_graph_workspace_tabs: workspace is None (initial load before render) — deferring panel creation to render()",
            );
            return;
        };

        tracing::info!(
            ">>> refresh_graph_workspace_tabs: desired tabs={}, current graph_panels={}",
            self.open_tabs.len(),
            self.graph_panels.len(),
        );

        let desired_ids: Vec<String> = self.open_tabs.iter().map(|tab| tab.id.clone()).collect();

        let stale_panels: Vec<Entity<GraphCanvasPanel>> = self
            .graph_panels
            .iter()
            .filter(|(tab_id, _)| !desired_ids.contains(tab_id))
            .map(|(_, panel)| panel.clone())
            .collect();

        for panel in stale_panels {
            workspace_entity.update(cx, |workspace, cx| {
                workspace.remove_panel(panel.clone(), DockPlacement::Center, window, cx);
            });
        }

        self.graph_panels
            .retain(|(tab_id, _)| desired_ids.contains(tab_id));

        let editor_weak = cx.entity().downgrade();
        self.sync_profile_data();
        self.refresh_catalog(cx);
        let pending: Vec<(String, String, bool, bool, Option<String>, TabDoc)> = self
            .open_tabs
            .iter_mut()
            .filter(|tab| !self.graph_panels.iter().any(|(id, _)| id == &tab.id))
            .filter_map(|tab| {
                tab.pending.take().map(|doc| {
                    (
                        tab.id.clone(),
                        tab.name.clone(),
                        tab.is_main,
                        tab.is_library_macro,
                        tab.library_id.clone(),
                        doc,
                    )
                })
            })
            .collect();
        for (tab_id, tab_name, tab_is_main, is_library_macro, library_id, doc) in pending {
            let ew = editor_weak.clone();
            let profile_data = self.profile_data.clone();
            let id = tab_id.clone();
            let panel = cx.new(|cx| {
                let mut canvas = GraphCanvasPanel::new(
                    ew,
                    tab_id.clone(),
                    tab_name,
                    tab_is_main,
                    doc,
                    profile_data,
                    window,
                    cx,
                );
                canvas.is_library_macro = is_library_macro;
                canvas.library_id = library_id;
                self.adopt_graph_history(&tab_id, &canvas.history);
                canvas
            });

            workspace_entity.update(cx, |workspace, cx| {
                workspace.add_panel(panel.clone(), DockPlacement::Center, window, cx);
            });

            self.graph_panels.push((id, panel));
        }

        self.activate_graph_workspace_tab(self.active_tab_index, window, cx);
        self.graph_workspace_tabs_dirty = false;
    }

    pub(crate) fn activate_graph_workspace_tab(
        &mut self,
        tab_index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(workspace_entity) = self.workspace.clone() else {
            return;
        };

        // `tab_index` is a position in `self.open_tabs` / `self.graph_panels` (matched by
        // tab id). The dock's `TabPanel` keeps its own internal panel order, which can
        // diverge from that (e.g. panels are appended to the dock in creation order, not
        // necessarily `open_tabs` order). Resolve the entity for this tab id first, then
        // ask the `TabPanel` for ITS index of that entity — otherwise `set_active_tab`
        // activates whatever panel happens to sit at the same position, leaving the user
        // looking at (and clicking into) a different canvas than `active_canvas()` returns.
        let Some(tab_id) = self.open_tabs.get(tab_index).map(|t| t.id.clone()) else {
            return;
        };
        let Some(panel_entity_id) = self
            .graph_panels
            .iter()
            .find(|(id, _)| id == &tab_id)
            .map(|(_, panel)| panel.entity_id())
        else {
            return;
        };

        workspace_entity.update(cx, |workspace, cx| {
            workspace.dock_area().update(cx, |dock_area, cx| {
                fn activate_tab_item(
                    item: &mut DockItem,
                    panel_entity_id: EntityId,
                    window: &mut Window,
                    cx: &mut App,
                ) -> bool {
                    match item {
                        DockItem::Tabs { view, .. } => view.update(cx, |tab_panel, cx| {
                            if let Some(ix) = tab_panel.index_of_panel_by_entity_id(panel_entity_id)
                            {
                                tab_panel.set_active_tab(ix, window, cx);
                                true
                            } else {
                                false
                            }
                        }),
                        DockItem::Split { items, .. } => {
                            for child in items.iter_mut() {
                                if activate_tab_item(child, panel_entity_id, window, cx) {
                                    return true;
                                }
                            }
                            false
                        }
                        _ => false,
                    }
                }

                let _ = activate_tab_item(dock_area.items_mut(), panel_entity_id, window, cx);
            });
        });
    }

    /// Activate the Find dock tab and put keyboard focus in its search field.
    pub(crate) fn focus_find_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(workspace), Some(find_panel)) = (self.workspace.clone(), self.find_panel.clone())
        else {
            return;
        };
        let panel_id = find_panel.entity_id();

        let dock_area = workspace.read(cx).dock_area().clone();
        for (_, tabs) in dock_area.read(cx).tab_panels(cx) {
            tabs.update(cx, |tabs, cx| {
                if let Some(index) = tabs.index_of_panel_by_entity_id(panel_id) {
                    tabs.set_active_tab(index, window, cx);
                }
            });
        }

        self.find_search_input
            .read(cx)
            .focus_handle(cx)
            .focus(window, cx);
    }

    /// Switch to a different tab.
    pub fn switch_to_tab(&mut self, tab_index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if tab_index < self.open_tabs.len() && tab_index != self.active_tab_index {
            self.active_tab_index = tab_index;
            self.activate_graph_workspace_tab(tab_index, window, cx);
            cx.notify();
        }
    }

    /// Open a macro tab by macro ID, or switch to it if already open
    pub fn open_macro_tab(&mut self, macro_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(macro_name) = self
            .subgraphs
            .iter()
            .find(|subgraph| subgraph.id == macro_id)
            .map(|subgraph| subgraph.name.clone())
        else {
            return;
        };
        self.open_local_macro(macro_id.to_string(), macro_name, window, cx);
    }

    /// Publishes subgraph, library and event data to the canvas profile.
    pub fn sync_profile_data(&self) {
        self.publish_variable_nodes();
        let mut data = self.profile_data.write().unwrap_or_else(|e| e.into_inner());
        data.subgraphs = self.subgraphs.clone();
        data.library = self.library_manager.clone();
        data.event_names = self
            .local_event_defs
            .iter()
            .map(|def| (def.uid.clone(), def.name.clone()))
            .collect();
    }

    /// Re-presents every canvas after subgraph or event definitions changed.
    pub fn refresh_canvases(&mut self, cx: &mut Context<Self>) {
        self.sync_profile_data();
        self.refresh_catalog(cx);
        for (_, canvas) in self.graph_panels.clone() {
            canvas.update(cx, |canvas, cx| canvas.refresh_presentation(cx));
        }
    }

    /// An edit happened on the canvas of tab `tab_id`.
    pub(crate) fn on_graph_edited(&mut self, tab_id: &str, cx: &mut Context<Self>) {
        if let Some(tab) = self.open_tabs.iter_mut().find(|tab| tab.id == tab_id) {
            tab.is_dirty = true;
        }
        self.is_dirty = true;
        cx.notify();
    }

    // ============================================================================
    // Menu Operations
    // ============================================================================
}
