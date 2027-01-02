//! Save and load operations for blueprint files
//!
//! This module provides the main save/load functionality for blueprints,
//! including autosave, format detection, and legacy format migration.

use super::{formats, legacy};
use crate::ai_tools::{SaveWait, Saved};
use crate::core::types::CompilationState;
use crate::editor::panel::BlueprintEditorPanel;
use crate::editor::tabs::GraphTab;
use gpui::*;
use std::path::{Path, PathBuf};
use ui::confirm::Confirmation;
const GRAPH_SAVE_FILE_NAME: &str = "graph_save.json";

struct BlueprintSaveSnapshot {
    tabs: Vec<BlueprintSaveTabSnapshot>,
    subgraphs: Vec<graphy_blueprint::SubGraph>,
    local_event_defs: Vec<crate::core::graph::EventDefinition>,
    class_variables: Vec<crate::features::variables::ClassVariable>,
    active_tab_index: usize,
    blueprint_metadata: graphy_blueprint::BlueprintMetadata,
}

struct BlueprintSaveTabSnapshot {
    id: String,
    is_main: bool,
    is_library_macro: bool,
    /// The tab's graph in the authored schema, converted once for this save.
    graph: graphy_blueprint::GraphDescription,
    /// `(pan, zoom)` of the tab's view.
    view: ((f32, f32), f32),
}

struct PrefabSaveSnapshot {
    path: PathBuf,
    asset: pulsar_class::prefab::PrefabAsset,
    slot_aliases: std::collections::BTreeMap<String, String>,
    graph_tab_id: String,
}

/// A serialized prefab ready to write, with the readable slot ids its load
/// replaced (recorded in `class.json` ahead of the prefab, #933).
struct PrefabWrite {
    path: PathBuf,
    json: String,
    slot_aliases: std::collections::BTreeMap<String, String>,
}

impl PrefabSaveSnapshot {
    fn into_json(
        mut self,
        graph: &graphy_blueprint::GraphDescription,
    ) -> Result<PrefabWrite, String> {
        // `script_graph` is an open section of the shared model.
        let graph = serde_json::to_value(graph).map_err(|error| {
            rust_i18n::t!("Blueprint.Error.SerializePrefabGraph", error = error).into_owned()
        })?;
        self.asset.extra.insert("script_graph".into(), graph);
        let json = serde_json::to_string_pretty(&self.asset).map_err(|error| {
            rust_i18n::t!("Blueprint.Error.SerializePrefab", error = error).into_owned()
        })?;
        Ok(PrefabWrite {
            path: self.path,
            json,
            slot_aliases: self.slot_aliases,
        })
    }
}

impl BlueprintSaveSnapshot {
    /// Reads each tab's graph once: from its live canvas, or from the document
    /// of a tab whose canvas has not been created yet.
    fn capture(panel: &BlueprintEditorPanel, cx: &App) -> Self {
        let tabs = panel
            .open_tabs
            .iter()
            .filter_map(|tab| {
                let graph = panel.tab_authored_graph(&tab.id, cx)?;
                let view = match panel.graph_panels.iter().find(|(id, _)| id == &tab.id) {
                    Some((_, canvas)) => canvas.read(cx).view_state(cx),
                    None => tab
                        .pending
                        .as_ref()
                        .and_then(|doc| doc.view)
                        .unwrap_or(((0.0, 0.0), 1.0)),
                };
                Some(BlueprintSaveTabSnapshot {
                    id: tab.id.clone(),
                    is_main: tab.is_main,
                    is_library_macro: tab.is_library_macro,
                    graph,
                    view,
                })
            })
            .collect();
        Self {
            tabs,
            subgraphs: panel.subgraphs.clone(),
            local_event_defs: panel.local_event_defs.clone(),
            class_variables: panel.class_variables.clone(),
            active_tab_index: panel.active_tab_index,
            blueprint_metadata: panel.blueprint_metadata.clone(),
        }
    }

    fn into_asset(mut self) -> Result<formats::BlueprintAsset, String> {
        let main_graph = self
            .tabs
            .iter()
            .find(|tab| tab.is_main)
            .ok_or_else(|| rust_i18n::t!("Blueprint.Error.NoMainTab").into_owned())?
            .graph
            .clone();

        for tab in &self.tabs {
            if tab.is_main || tab.is_library_macro {
                continue;
            }
            if let Some(subgraph) = self.subgraphs.iter_mut().find(|s| s.id == tab.id) {
                subgraph.graph = tab.graph.clone();
            }
        }

        let variables = self
            .class_variables
            .iter()
            .map(|variable| graphy_blueprint::ClassVariable {
                id: variable.id.clone(),
                name: variable.name.clone(),
                data_type: graphy_blueprint::DataType::from_type_str(&variable.var_type),
                default_value: variable.default_value.clone(),
                description: variable.description.clone(),
                replicated: variable.replicated,
                on_change: variable.on_change.clone(),
                dont_save: variable.dont_save,
            })
            .collect();

        let local_events = self
            .local_event_defs
            .into_iter()
            .map(|definition| formats::EventDefDescription {
                uid: definition.uid,
                name: definition.name,
                fields: definition
                    .fields
                    .into_iter()
                    .map(|field| formats::EventFieldDescription {
                        name: field.name,
                        type_name: field.type_name,
                    })
                    .collect(),
                return_type: definition.return_type,
                runs_on: definition.runs_on,
                unreliable: definition.unreliable,
            })
            .collect();

        let graph_view_states = self
            .tabs
            .iter()
            .map(|tab| {
                (
                    tab.id.clone(),
                    graphy_blueprint::GraphViewState {
                        pan_offset_x: tab.view.0 .0,
                        pan_offset_y: tab.view.0 .1,
                        zoom: tab.view.1,
                    },
                )
            })
            .collect();

        Ok(formats::BlueprintAsset {
            format_version: formats::current_format_version(),
            main_graph,
            subgraphs: self.subgraphs,
            local_events,
            variables,
            editor_state: Some(formats::BlueprintEditorState {
                open_tab_ids: self.tabs.iter().map(|tab| tab.id.clone()).collect(),
                active_tab_index: self.active_tab_index,
                graph_view_states,
            }),
            blueprint_metadata: self.blueprint_metadata,
        })
    }
}

pub(crate) fn serialize_blueprint_asset(asset: &formats::BlueprintAsset) -> Result<String, String> {
    formats::serialize_blueprint_with_header(asset)
}

/// Refuses to write over a graph a newer engine wrote (its `format_version`,
/// after the header comments). A missing or unreadable file passes.
fn check_graph_not_newer(path: &Path) -> Result<(), String> {
    let found = engine_fs::virtual_fs::read_to_string(path)
        .ok()
        .and_then(|text| {
            let body: Vec<&str> = text
                .lines()
                .skip_while(|line| line.trim().is_empty() || line.trim().starts_with("//"))
                .collect();
            serde_json::from_str::<serde_json::Value>(&body.join("\n")).ok()
        })
        .and_then(|file| file.get("format_version")?.as_u64());
    match found {
        Some(found) if found > u64::from(formats::current_format_version()) => Err(format!(
            "the graph was not saved: a newer Pulsar wrote it (format {found})"
        )),
        _ => Ok(()),
    }
}

fn persist_blueprint_content(path: &Path, content: &str) -> Result<(), String> {
    check_graph_not_newer(path)?;
    if let Some(parent) = path.parent() {
        engine_fs::virtual_fs::create_dir_all(parent).map_err(|error| {
            rust_i18n::t!("Blueprint.Error.CreateDir", error = error).into_owned()
        })?;
    }
    engine_fs::virtual_fs::write_file_atomically(path, content.as_bytes()).map_err(|error| {
        rust_i18n::t!(
            "Blueprint.Error.WriteBlueprint",
            provider = engine_fs::virtual_fs::current_label(),
            error = error
        )
        .into_owned()
    })
}

fn persist_blueprint_asset(path: &Path, asset: &formats::BlueprintAsset) -> Result<usize, String> {
    let content = serialize_blueprint_asset(asset)?;
    persist_blueprint_content(path, &content)?;
    Ok(content.len())
}

/// The newest `prefab.json` this editor writes (`PrefabAsset::prefab_version`).
const PREFAB_FORMAT: u64 = 1;

/// Refuses to write over a `prefab.json` a newer engine wrote, for example one
/// another program put there while the class was open: a save would lose what
/// only that engine knows. A missing or unreadable file passes.
fn check_prefab_not_newer(path: &Path) -> Result<(), String> {
    let found = engine_fs::virtual_fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .and_then(|file| file.get("prefab_version")?.as_u64());
    match found {
        Some(found) if found > PREFAB_FORMAT => Err(format!(
            "prefab.json was not saved: a newer Pulsar wrote it (format {found})"
        )),
        _ => Ok(()),
    }
}

fn persist_prefab_sidecar(write: &PrefabWrite) -> Result<(), String> {
    let path = write.path.as_path();
    check_prefab_not_newer(path)?;
    if let Some(class_dir) = path.parent() {
        engine_fs::virtual_fs::create_dir_all(class_dir).map_err(|error| {
            rust_i18n::t!("Blueprint.Error.CreateClassDir", error = error).into_owned()
        })?;
        crate::features::prefabs::ensure_class_id(class_dir)?;
        if !write.slot_aliases.is_empty() {
            pulsar_class::ClassMeta::record_slot_aliases(class_dir, write.slot_aliases.clone())?;
        }
    }
    engine_fs::virtual_fs::save_file(path, write.json.as_bytes())
        .map_err(|error| rust_i18n::t!("Blueprint.Error.WriteSidecar", error = error).into_owned())
}

/// Bring the trait index up to date with the Blueprint just written at
/// `saved`. Only that file is re-read (`BlueprintTraitIndex::update_path`);
/// opening a project does the full scan.
fn refresh_blueprint_trait_index_at(project_root: Option<&Path>, saved: &Path) {
    if let Some(project_root) = project_root {
        if let Err(error) = pulsar_traits::TraitIndex::update_path(project_root, saved) {
            tracing::warn!(
                project_root = %project_root.display(),
                %error,
                "Failed to refresh Blueprint trait index after save"
            );
        }
    }
}

/// What a load reads from disk, applied on the UI thread by
/// `apply_loaded_asset`.
pub(crate) struct LoadedBlueprint {
    pub(crate) source_path: PathBuf,
    pub(crate) asset: formats::BlueprintAsset,
    /// `None`: the class has no prefab sidecar.
    pub(crate) prefab: Result<Option<pulsar_class::prefab::PrefabLoad>, String>,
}

impl BlueprintEditorPanel {
    /// The Blueprint as it would be saved right now, as JSON: what trait
    /// conformance is checked against, unsaved edits included.
    pub(crate) fn current_blueprint_json(&self, cx: &App) -> Result<serde_json::Value, String> {
        let asset = self.snapshot_blueprint_for_save(cx)?.into_asset()?;
        serde_json::to_value(&asset).map_err(|error| {
            rust_i18n::t!("Blueprint.Error.CouldNotSerialize", error = error).into_owned()
        })
    }

    fn snapshot_blueprint_for_save(&self, cx: &App) -> Result<BlueprintSaveSnapshot, String> {
        if let Some(error) = self.load_error.as_deref() {
            return Err(rust_i18n::t!("Blueprint.Error.SaveUnloaded", error = error).into_owned());
        }
        Ok(BlueprintSaveSnapshot::capture(self, cx))
    }

    fn snapshot_prefab_sidecar_for_save(&mut self) -> Result<PrefabSaveSnapshot, String> {
        if self.prefab_asset.prefab_version == 0 {
            self.prefab_asset.prefab_version = 1;
        }
        if self.prefab_asset.name.trim().is_empty() {
            self.prefab_asset.name = self
                .current_class_path
                .as_deref()
                .and_then(crate::features::class_dirs::class_name_of)
                .unwrap_or_else(|| "Prefab".to_string());
        }
        if let Some(path) = self.current_class_path.as_ref() {
            let mut defaults = std::collections::HashMap::new();
            for variable in &self.class_variables {
                if let Some(value) = &variable.default_value {
                    defaults.insert(
                        variable.name.clone(),
                        serde_json::Value::String(value.clone()),
                    );
                }
            }
            self.prefab_asset.blueprint_class = Some(pulsar_class::prefab::BlueprintClassRef {
                class_path: path.display().to_string(),
                variable_defaults: defaults,
            });
        }

        let path = self
            .prefab_file_path()
            .ok_or_else(|| rust_i18n::t!("Blueprint.Error.NoPrefabSavePath").into_owned())?;
        self.prefab_asset.fill_missing_slot_ids();
        Ok(PrefabSaveSnapshot {
            path,
            asset: self.prefab_asset.clone(),
            slot_aliases: self.prefab_slot_aliases.clone(),
            graph_tab_id: self
                .open_tabs
                .get(self.active_tab_index)
                .map(|tab| tab.id.clone())
                .unwrap_or_else(|| "main".to_string()),
        })
    }

    /// [`Self::plugin_save`] for a caller that wants to know how it ends. A
    /// save that is already running is the one reported. `Err` when no save
    /// could start.
    pub(crate) fn save_and_report(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<SaveWait, String> {
        let (report, outcome) = std::sync::mpsc::channel();
        self.save_waiters.push(report);
        self.plugin_save(window, cx);
        if !self.is_saving {
            self.save_waiters.pop();
            return Err(self.compilation_status.message.clone());
        }
        Ok(outcome)
    }

    /// Save the current blueprint to its file path
    pub fn plugin_save(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        // How it went is in the compiler's status line.
        drop(self.save_then(false, cx));
    }

    /// [`Self::plugin_save`], for a caller that waits to hear how it went.
    /// With `keep_theirs`, a graph file someone else wrote since it was read
    /// is not replaced.
    pub(crate) fn save_then(
        &mut self,
        keep_theirs: bool,
        cx: &mut Context<Self>,
    ) -> Task<Result<(), String>> {
        if let Some(error) = self.load_error.as_deref() {
            self.compilation_status.state = CompilationState::Error;
            self.compilation_status.message =
                rust_i18n::t!("Blueprint.Save.Blocked", error = error).to_string();
            cx.notify();
            return Task::ready(Err(self.compilation_status.message.clone()));
        }

        // Until the class's files arrive the editor holds no document to
        // write: saving now would replace the file with an empty graph.
        if self.is_saving || self.file_loading {
            return Task::ready(Err("the Blueprint is being read or saved".to_owned()));
        }

        let file_path = self.get_graph_file_path();

        let Some(path) = file_path else {
            tracing::warn!(">>> plugin_save: No save path set - cannot save blueprint");
            self.compilation_status.state = CompilationState::Error;
            self.compilation_status.message = rust_i18n::t!("Blueprint.Save.NoPath").to_string();
            cx.notify();
            return Task::ready(Err(self.compilation_status.message.clone()));
        };

        let target_path = Self::resolve_blueprint_path(&path);
        let project_root = self.project_root.clone().or_else(|| {
            self.current_class_path
                .as_deref()
                .and_then(crate::features::class_dirs::project_root_of)
        });
        let class_dir = self.current_class_path.clone();
        let mut publish_after_save = false;
        self.is_saving = true;
        cx.notify();

        let (snapshot_tx, snapshot_rx) = smol::channel::bounded::<
            Result<(BlueprintSaveSnapshot, Option<PrefabSaveSnapshot>), String>,
        >(1);
        let (completion_tx, completion_rx) =
            smol::channel::bounded::<Result<Option<String>, String>>(1);
        let task_path = target_path.clone();
        let seen = self.seen.clone();
        let task_queue = editor_task_queue::global().clone();
        let task_id = task_queue.submit(
            editor_task_queue::TaskDescription::new(
                rust_i18n::t!(
                    "Blueprint.Task.SaveBlueprint",
                    file = target_path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or("graph")
                )
                .to_string(),
                "Blueprints",
                editor_task_queue::TaskDuration::Long,
            ),
            move |task| {
                let result = (|| -> Result<Option<String>, String> {
                    task.report_progress(
                        0.02,
                        rust_i18n::t!("Blueprint.Task.WaitingSnapshot").to_string(),
                    );
                    if task.is_cancelled() {
                        return Err(rust_i18n::t!("Blueprint.Save.Cancelled").to_string());
                    }

                    let (snapshot, prefab_snapshot) = smol::block_on(snapshot_rx.recv())
                        .map_err(|_| rust_i18n::t!("Blueprint.Save.NoSnapshot").to_string())??;
                    task.report_progress(
                        0.05,
                        rust_i18n::t!("Blueprint.Task.PreparingGraph").to_string(),
                    );
                    if task.is_cancelled() {
                        return Err(rust_i18n::t!("Blueprint.Save.Cancelled").to_string());
                    }

                    let prefab_json = prefab_snapshot.map(|prefab_snapshot| {
                        let graph = snapshot
                            .tabs
                            .iter()
                            .find(|tab| tab.id == prefab_snapshot.graph_tab_id)
                            .map(|tab| &tab.graph)
                            .ok_or_else(|| {
                                rust_i18n::t!(
                                    "Blueprint.Error.PrefabTabMissing",
                                    id = prefab_snapshot.graph_tab_id
                                )
                                .into_owned()
                            })?;
                        prefab_snapshot.into_json(graph)
                    });

                    let asset = snapshot.into_asset()?;
                    let content = serialize_blueprint_asset(&asset)?;
                    if task.is_cancelled() {
                        return Err(rust_i18n::t!("Blueprint.Save.Cancelled").to_string());
                    }
                    task.report_progress(
                        0.45,
                        rust_i18n::t!("Blueprint.Task.WritingGraph").to_string(),
                    );
                    if keep_theirs {
                        seen.check(&task_path, content.as_bytes())?;
                    }
                    persist_blueprint_content(&task_path, &content)?;
                    seen.note(content.as_bytes());

                    if task.is_cancelled() {
                        return Err(rust_i18n::t!("Blueprint.Save.Cancelled").to_string());
                    }
                    task.report_progress(
                        0.7,
                        rust_i18n::t!("Blueprint.Task.WritingPrefab").to_string(),
                    );
                    let prefab_error = prefab_json.and_then(|result| {
                        result
                            .and_then(|write| persist_prefab_sidecar(&write))
                            .err()
                    });
                    if let Some(error) = &prefab_error {
                        tracing::warn!("Failed to save prefab sidecar: {error}");
                    }

                    task.report_progress(
                        0.9,
                        rust_i18n::t!("Blueprint.Task.RefreshingIndex").to_string(),
                    );
                    refresh_blueprint_trait_index_at(project_root.as_deref(), &task_path);

                    tracing::info!(">>> plugin_save: SUCCESS wrote to {:?}", task_path);
                    task.report_progress(1.0, rust_i18n::t!("Blueprint.Task.Saved").to_string());
                    Ok(prefab_error)
                })();
                match result {
                    Ok(prefab_warning) => {
                        let _ = completion_tx.try_send(Ok(prefab_warning));
                        Ok(())
                    }
                    Err(error) => {
                        let _ = completion_tx.try_send(Err(error.clone()));
                        Err(error)
                    }
                }
            },
        );

        // GPUI-owned graph entities must be read on the UI thread. The save
        // task is already registered; hand it detached data for all heavy work.
        let snapshot = match self.snapshot_blueprint_for_save(cx) {
            Ok(snapshot) => Some(snapshot),
            Err(error) => {
                let _ = snapshot_tx.try_send(Err(error.clone()));
                self.report_save_preparation_error(error, cx);
                None
            }
        };
        let mut prefab_unprepared = None;
        let prefab_snapshot = match self.snapshot_prefab_sidecar_for_save() {
            Ok(snapshot) => Some(snapshot),
            Err(error) => {
                tracing::warn!("Failed to prepare prefab sidecar save: {error}");
                prefab_unprepared = Some(error);
                None
            }
        };

        if let Some(snapshot) = snapshot {
            // Reset dirty flags only after a complete snapshot has been captured.
            // Edits made while the background task runs will set them again.
            self.is_dirty = false;
            for tab in &mut self.open_tabs {
                tab.is_dirty = false;
            }
            let canvases: Vec<_> = self
                .graph_panels
                .iter()
                .map(|(_, canvas)| canvas.clone())
                .collect();
            for canvas in canvases {
                canvas.update(cx, |canvas, cx| {
                    canvas.is_dirty = false;
                    cx.notify();
                });
            }

            publish_after_save = prefab_snapshot.is_some();
            let _ = snapshot_tx.try_send(Ok((snapshot, prefab_snapshot)));
        }

        let (answer, answered) = smol::channel::bounded(1);
        cx.spawn(async move |this, cx| {
            let save_result = loop {
                match completion_rx.try_recv() {
                    Ok(result) => break result,
                    Err(smol::channel::TryRecvError::Closed) => {
                        break Err(rust_i18n::t!("Blueprint.Save.NoResult").to_string());
                    }
                    Err(smol::channel::TryRecvError::Empty) => {}
                }

                let task_state = task_queue
                    .snapshots()
                    .into_iter()
                    .find(|task| task.id == task_id);
                match task_state.map(|task| (task.status, task.error)) {
                    Some((editor_task_queue::TaskStatus::Cancelled, _)) => {
                        break Err(rust_i18n::t!("Blueprint.Save.Cancelled").to_string());
                    }
                    Some((editor_task_queue::TaskStatus::Failed, error)) => {
                        break Err(error.unwrap_or_else(|| {
                            rust_i18n::t!("Blueprint.Save.NoReason").to_string()
                        }));
                    }
                    Some((editor_task_queue::TaskStatus::Succeeded, _)) => {
                        break Err(rust_i18n::t!("Blueprint.Save.NoResult").to_string());
                    }
                    Some((editor_task_queue::TaskStatus::Queued, _))
                    | Some((editor_task_queue::TaskStatus::Running, _))
                    | None => {}
                }

                smol::Timer::after(std::time::Duration::from_millis(100)).await;
            };
            // A class whose sidecar was not written is not saved.
            let outcome = match &save_result {
                Ok(None) => Ok(()),
                Ok(Some(error)) | Err(error) => Err(error.clone()),
            };
            let _ = this.update(cx, |panel, cx| {
                panel.is_saving = false;
                // The graph without its prefab is not a saved Blueprint.
                let failure =
                    match &save_result {
                        Ok(prefab_error) => prefab_error
                            .as_ref()
                            .or(prefab_unprepared.as_ref())
                            .map(|error| {
                                format!(
                                    "graph_save.json was written, but prefab.json was not: {error}"
                                )
                            }),
                        Err(error) => Some(error.clone()),
                    };
                match save_result {
                    Ok(prefab_error) => {
                        let prefab_saved = publish_after_save && prefab_error.is_none();
                        if let Some(error) = prefab_error {
                            tracing::warn!("Prefab sidecar save warning: {error}");
                        }
                        if prefab_saved {
                            if let Some(class_dir) = class_dir {
                                crate::features::prefabs::publish_class_updated(&class_dir);
                            }
                        }

                        let graph_edits_pending = panel
                            .graph_panels
                            .iter()
                            .any(|(_, canvas)| canvas.read(cx).is_dirty);
                        let tabs_edits_pending = panel.open_tabs.iter().any(|tab| tab.is_dirty);
                        panel.is_dirty =
                            panel.is_dirty || graph_edits_pending || tabs_edits_pending;
                        if !panel.is_dirty {
                            for tab in &mut panel.open_tabs {
                                tab.is_dirty = false;
                            }
                        }
                        tracing::info!(">>> plugin_save: async save completed");
                    }
                    Err(error) => {
                        tracing::error!(">>> plugin_save: FAILED to save blueprint: {error}");
                        panel.is_dirty = true;
                        panel.compilation_status.state = CompilationState::Error;
                        panel.compilation_status.message =
                            rust_i18n::t!("Blueprint.Save.Failed", error = error).to_string();
                    }
                }
                if !panel.save_waiters.is_empty() {
                    let outcome = match failure {
                        Some(error) => Err(error),
                        None => Ok(Saved {
                            unsaved_changes: panel.has_unsaved_changes(cx),
                        }),
                    };
                    for waiter in panel.save_waiters.drain(..) {
                        // One who stopped waiting is not an error.
                        let _ = waiter.send(outcome.clone());
                    }
                }
                cx.notify();
            });
            let _ = answer.try_send(outcome);
        })
        .detach();
        cx.foreground_executor().spawn(async move {
            answered
                .recv()
                .await
                .unwrap_or_else(|_| Err("the save did not finish".to_owned()))
        })
    }

    fn report_save_preparation_error(&mut self, error: String, cx: &mut Context<Self>) {
        tracing::error!(">>> plugin_save: FAILED to prepare blueprint save: {error}");
        self.compilation_status.state = CompilationState::Error;
        self.compilation_status.message =
            rust_i18n::t!("Blueprint.Save.Failed", error = error).to_string();
        cx.notify();
    }

    /// Whether anything here is not yet on disk.
    pub fn has_unsaved_changes(&self, cx: &App) -> bool {
        self.is_dirty
            || self.open_tabs.iter().any(|tab| tab.is_dirty)
            || self
                .graph_panels
                .iter()
                .any(|(_, canvas)| canvas.read(cx).is_dirty)
    }

    /// [`Self::plugin_reload`], asking first when there are unsaved changes
    /// to lose.
    pub fn request_reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let path = self.get_graph_file_path();
        let Some(path) = path.filter(|_| self.has_unsaved_changes(cx)) else {
            self.plugin_reload(window, cx);
            return;
        };
        let class = self.current_class_path.as_deref().unwrap_or(&path);
        let name = class.file_name().unwrap_or(class.as_os_str());
        let what = Confirmation::discard_unsaved(&[name.to_string_lossy().into_owned().into()]);
        self.confirm.ask(what, window, cx, |panel, window, cx| {
            panel.plugin_reload(window, cx)
        });
        cx.notify();
    }

    /// Reload the blueprint from its file path
    pub fn plugin_reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        tracing::info!(
            ">>> plugin_reload called: current_class_path={:?}",
            self.current_class_path
        );
        if let Some(path) = self.get_graph_file_path() {
            self.read_document(path, window.window_handle(), cx);
        } else {
            tracing::warn!(">>> plugin_reload: No file path set");
        }
    }

    pub(crate) fn read_task() -> editor_task_queue::TaskDescription {
        editor_task_queue::TaskDescription::new(
            rust_i18n::t!("Blueprint.Load.Loading").to_string(),
            "Blueprints",
            editor_task_queue::TaskDuration::Short,
        )
    }

    /// Read the graph at `path`, its prefab sidecar and the macro libraries
    /// in a task, and show them when they arrive. A newer read replaces an
    /// older one, and closing the editor drops it.
    pub(crate) fn read_document(
        &mut self,
        path: PathBuf,
        window: AnyWindowHandle,
        cx: &mut Context<Self>,
    ) {
        use ui_common::in_task::InTask as _;

        self.file_loading = true;
        let class = self.current_class_path.clone();
        let seen = self.seen.clone();
        // A first read has no canvas the tools can reach yet; a reload's bridge
        // refuses by `file_loading`.
        if !self.shown {
            self.ai_loading = class.clone().map(crate::ai_tools::PendingLoad::begin);
        }
        self.reading = Some(cx.try_in_task(
            Self::read_task(),
            move |_| {
                // The first canvas asks for the node definitions, which read
                // the libraries too.
                crate::core::definitions::NodeDefinitions::load();
                // The session key asks the file system for the canonical path.
                let identity = class.map(|class| {
                    (
                        plugin_editor_api::DocumentId::for_path(&class),
                        crate::ai_tools::normalize_file_key(&class),
                    )
                });
                seen.note_file(&Self::resolve_blueprint_path(&path));
                (
                    Self::read_blueprint_files(&path),
                    crate::io::libraries::load_all(),
                    identity,
                )
            },
            move |_, read, cx| {
                // A read that panicked or was cancelled is a failed load.
                let (loaded, libraries, identity) = match read {
                    Ok((loaded, libraries, identity)) => (loaded, Some(libraries), identity),
                    Err(failed) => (Err(failed.to_string()), None, None),
                };
                // Showing it needs the window, which this update does not hold.
                let editor = cx.entity().downgrade();
                cx.defer(move |cx| {
                    let _ = window.update(cx, |_, window, cx| {
                        let _ = editor.update(cx, |editor, cx| {
                            editor.show_document(loaded, libraries, identity, window, cx)
                        });
                    });
                });
            },
        ));
        cx.notify();
    }

    fn show_document(
        &mut self,
        loaded: Result<LoadedBlueprint, String>,
        libraries: Option<graphy_blueprint::LibraryManager>,
        identity: Option<(plugin_editor_api::DocumentId, PathBuf)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.file_loading = false;
        if let Some(libraries) = libraries {
            self.library_manager = libraries;
        }
        let session_key = identity.map(|(document, key)| {
            self.document_id = Some(document);
            key
        });
        match loaded.and_then(|loaded| self.apply_loaded_asset(loaded, window, cx)) {
            Ok(()) => {
                self.load_error = None;
                if self.shown {
                    // A reload: what was edited is gone.
                    self.is_dirty = false;
                    for tab in &mut self.open_tabs {
                        tab.is_dirty = false;
                    }
                    for (_, canvas) in &self.graph_panels {
                        canvas.update(cx, |canvas, _| canvas.is_dirty = false);
                    }
                } else {
                    self.shown = true;
                    if let Some(key) = session_key {
                        self.attach_ai_graph_updates(key, window.window_handle(), cx);
                    }
                    // Only now can a call reach the canvas.
                    self.ai_loading = None;
                }
            }
            Err(error) if self.shown => {
                tracing::error!("Failed to reload blueprint: {error}");
                self.compilation_status.state = CompilationState::Error;
                self.compilation_status.message =
                    rust_i18n::t!("Blueprint.Save.ReloadFailed", error = error).to_string();
            }
            Err(error) => {
                tracing::error!("Failed to load blueprint: {error}");
                if let Some(loading) = &self.ai_loading {
                    loading.failed(&error);
                }
                self.load_error = Some(error);
            }
        }
        // Graphs that were there before the blueprint was known.
        self.adopt_graph_histories(cx);
        cx.notify();
    }

    /// Save blueprint to a specific path
    pub fn save_to_path(
        &mut self,
        path: &Path,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let target_path = Self::resolve_blueprint_path(path);
        // Toolbar and synchronous saves share this snapshot path.
        let asset = self.snapshot_blueprint_for_save(cx)?.into_asset()?;

        let bytes_written = persist_blueprint_asset(&target_path, &asset)?;

        // The project index is derived from authored Blueprint metadata. Keep
        // it current for toolbar saves, assignment-panel saves and autosaves.
        let project_root = self.project_root.clone().or_else(|| {
            self.current_class_path
                .as_deref()
                .and_then(crate::features::class_dirs::project_root_of)
        });
        refresh_blueprint_trait_index_at(project_root.as_deref(), &target_path);

        tracing::info!(
            ">>> save_to_path: wrote {} bytes to {:?}",
            bytes_written,
            target_path
        );
        Ok(())
    }

    /// Load blueprint from a specific path
    pub fn load_from_path(
        &mut self,
        path: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let loaded = Self::read_blueprint_files(path)?;
        self.apply_loaded_asset(loaded, window, cx)
    }

    /// Read a blueprint and its class's prefab sidecar without touching UI
    /// state.
    pub(crate) fn read_blueprint_files(path: &Path) -> Result<LoadedBlueprint, String> {
        let (source_path, asset) = Self::parse_asset_from_path(path)?;
        let prefab = Self::read_prefab_sidecar(&Self::class_dir_of(&source_path));
        Ok(LoadedBlueprint {
            source_path,
            asset,
            prefab,
        })
    }

    /// Read and deserialize a blueprint without touching UI state. Saved-tab
    /// restoration runs this on the background executor before applying the
    /// graph to its editor entity.
    pub(crate) fn parse_asset_from_path(
        path: &Path,
    ) -> Result<(PathBuf, formats::BlueprintAsset), String> {
        let source_path = Self::resolve_blueprint_path(path);
        tracing::info!(
            ">>> parse_asset_from_path: path={:?} resolved={:?}",
            path,
            source_path,
        );

        if Self::never_had_a_graph(&source_path) {
            return Ok((source_path, formats::BlueprintAsset::new()));
        }

        let bytes = engine_fs::virtual_fs::read_file(&source_path)
            .map_err(|e| rust_i18n::t!("Blueprint.Error.ReadFile", e = e).into_owned())?;
        let content = String::from_utf8(bytes)
            .map_err(|e| rust_i18n::t!("Blueprint.Error.Utf8", e = e).into_owned())?;
        tracing::info!(
            ">>> parse_asset_from_path: read {} bytes from {:?}",
            content.len(),
            source_path
        );

        let asset = match formats::deserialize_blueprint(&content) {
            Ok(asset) => asset,
            Err(_) => {
                let legacy_graph = legacy::try_parse_legacy_format(&content)?;
                formats::BlueprintAsset {
                    format_version: formats::current_format_version(),
                    main_graph: legacy_graph,
                    subgraphs: Vec::new(),
                    local_events: Vec::new(),
                    variables: Vec::new(),
                    editor_state: None,
                    blueprint_metadata: Default::default(),
                }
            }
        };
        Ok((source_path, asset))
    }

    /// Whether `graph_file` is missing from a class of components alone, as the
    /// import of a model with lamps writes: it opens with an empty graph, which
    /// is written when it is saved. A prefab this editor saved holds its graph
    /// too (`script_graph`), so there a missing file is a lost one.
    fn never_had_a_graph(graph_file: &Path) -> bool {
        use engine_fs::virtual_fs::is_file;
        let class_dir = Self::class_dir_of(graph_file);
        graph_file
            .file_name()
            .is_some_and(|name| name == GRAPH_SAVE_FILE_NAME)
            && !is_file(graph_file)
            && is_file(&class_dir.join("prefab.json"))
            && pulsar_class::PrefabAsset::load_from_dir(&class_dir)
                .is_ok_and(|prefab| !prefab.extra.contains_key("script_graph"))
    }

    /// Apply an already-parsed blueprint to the live editor. Must run on the
    /// UI thread because loading creates graph-canvas entities.
    pub(crate) fn apply_loaded_asset(
        &mut self,
        loaded: LoadedBlueprint,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let LoadedBlueprint {
            source_path,
            asset,
            prefab,
        } = loaded;
        self.load_blueprint_asset(asset, window, cx)?;
        self.set_path(source_path);
        if let Some(prefab) = prefab? {
            self.apply_prefab_sidecar(prefab);
        }
        // The palette offers nodes for the assets that the components name, so it
        // is read again now that they are known.
        self.refresh_catalog(cx);

        Ok(())
    }

    /// Convert current editor state to BlueprintAsset
    pub(crate) fn to_blueprint_asset(&self, cx: &App) -> Result<formats::BlueprintAsset, String> {
        BlueprintSaveSnapshot::capture(self, cx).into_asset()
    }

    /// Load BlueprintAsset into the editor
    fn load_blueprint_asset(
        &mut self,
        asset: formats::BlueprintAsset,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        // Check format version compatibility
        if !formats::is_version_supported(asset.format_version) {
            return Err(
                rust_i18n::t!("Blueprint.Error.Version", version = asset.format_version)
                    .into_owned(),
            );
        }

        tracing::info!(
            ">>> load_blueprint_asset: format_version={}, main_graph has {} nodes, {} subgraphs, {} variables",
            asset.format_version,
            asset.main_graph.nodes.len(),
            asset.subgraphs.len(),
            asset.variables.len(),
        );

        let formats::BlueprintAsset {
            main_graph: graph_desc,
            subgraphs,
            local_events,
            variables,
            editor_state,
            format_version: _,
            blueprint_metadata,
        } = asset;

        self.blueprint_metadata = blueprint_metadata;

        self.subgraphs = subgraphs;
        plugin_editor_api::undo::lock(&self.class_history).clear();

        // Convert event defs from serializable format
        self.local_event_defs = local_events
            .into_iter()
            .map(|ed| crate::core::graph::EventDefinition {
                uid: ed.uid,
                name: ed.name,
                fields: ed
                    .fields
                    .into_iter()
                    .map(|f| crate::core::graph::CustomEventField {
                        name: f.name,
                        type_name: f.type_name,
                    })
                    .collect(),
                return_type: ed.return_type,
                runs_on: ed.runs_on,
                unreliable: ed.unreliable,
            })
            .collect();

        // Convert ui::ClassVariable to local ClassVariable
        self.class_variables = variables
            .iter()
            .map(|v| crate::features::variables::ClassVariable {
                id: v.id.clone(),
                description: v.description.clone(),
                name: v.name.clone(),
                var_type: v.data_type.to_string(),
                default_value: v.default_value.clone(),
                replicated: v.replicated,
                on_change: v.on_change.clone(),
                dont_save: v.dont_save,
            })
            .collect();

        self.sync_profile_data();

        let mut main_doc = Self::tab_doc_from_authored(&graph_desc);
        let mut open_tabs = Vec::new();
        let mut active_tab_index = 0;
        if let Some(editor_state) = &editor_state {
            if let Some(view) = editor_state.graph_view_states.get("main") {
                main_doc.view = Some(((view.pan_offset_x, view.pan_offset_y), view.zoom));
            }
        }
        open_tabs.push(GraphTab::new_main(main_doc));

        if let Some(editor_state) = editor_state {
            for tab_id in &editor_state.open_tab_ids {
                if tab_id == "main" {
                    continue;
                }
                let Some(subgraph) = self.subgraphs.iter().find(|m| &m.id == tab_id) else {
                    continue;
                };
                let mut doc = Self::tab_doc_from_authored(&subgraph.graph);
                for boundary in ["macro_entry", "macro_exit"] {
                    crate::features::macros::operations::normalize_subgraph_boundary(
                        &mut doc.graph,
                        boundary,
                    );
                }
                if let Some(view) = editor_state.graph_view_states.get(tab_id) {
                    doc.view = Some(((view.pan_offset_x, view.pan_offset_y), view.zoom));
                }
                open_tabs.push(GraphTab::new_local_macro(
                    subgraph.id.clone(),
                    subgraph.name.clone(),
                    doc,
                ));
            }
            active_tab_index = editor_state
                .active_tab_index
                .min(open_tabs.len().saturating_sub(1));
        }
        self.open_tabs = open_tabs;
        self.active_tab_index = active_tab_index;

        // Rebuild workspace canvas panels from the freshly-loaded tabs.
        // For initial load the workspace doesn't exist yet — render() will call
        // initialize_workspace() which reads open_tabs directly.
        // For reload (workspace already exists) we rebuild panels in-place.
        self.remove_graph_panels(window, cx);
        self.graph_workspace_tabs_dirty = true;
        self.refresh_graph_workspace_tabs(window, cx);

        cx.notify();
        Ok(())
    }

    /// An authored graph as a tab document, with the Blueprint load-time
    /// normalisations applied.
    pub(crate) fn tab_doc_from_authored(
        graph: &graphy_blueprint::GraphDescription,
    ) -> crate::editor::tabs::TabDoc {
        let (mut doc, sidecar) = crate::io::canvas_doc::from_authored(graph);
        // A custom event's On node always has its `__return__` header pin.
        for node in doc.nodes.values_mut() {
            if node.node_type.starts_with("custom_event:")
                && !node.inputs.iter().any(|p| p.id == "__return__")
            {
                node.inputs.insert(
                    0,
                    graphy::PinInstance {
                        id: "__return__".to_string(),
                        pin: graphy::Pin {
                            id: "__return__".to_string(),
                            name: String::new(),
                            data_type: graphy::DataType::typed("?"),
                            pin_type: graphy::PinType::Input,
                        },
                    },
                );
            }
        }
        crate::editor::tabs::TabDoc::new(doc, sidecar)
    }

    /// Autosave - called periodically to save work in progress
    pub fn autosave(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_dirty {
            return; // No changes to save
        }

        if self.load_error.is_some() {
            tracing::warn!("Skipping Blueprint autosave because the source failed to load");
            return;
        }

        if let Some(path) = self.get_graph_file_path() {
            // Create autosave path (same location with .autosave extension)
            let autosave_path = path.with_extension("blueprint.autosave");

            match self.save_to_path(&autosave_path, window, cx) {
                Ok(()) => {
                    tracing::info!(">>> autosave: SUCCESS saved to {:?}", autosave_path);
                }
                Err(e) => {
                    tracing::error!(">>> autosave: FAILED: {}", e);
                }
            }
        } else {
            tracing::warn!(">>> autosave: no file path set");
        }
    }

    /// Check if an autosave file exists for the current path
    pub fn has_autosave(&self) -> bool {
        if let Some(path) = self.get_graph_file_path() {
            let autosave_path = path.with_extension("blueprint.autosave");
            engine_fs::virtual_fs::exists(&autosave_path).unwrap_or(false)
        } else {
            false
        }
    }

    /// Load from autosave file (recovery)
    pub fn load_autosave(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if let Some(path) = self.get_graph_file_path() {
            let autosave_path = path.with_extension("blueprint.autosave");
            self.load_from_path(&autosave_path, window, cx)?;

            // Delete autosave after successful recovery
            engine_fs::virtual_fs::delete_path(&autosave_path)
                .map_err(|e| rust_i18n::t!("Blueprint.Error.DeleteAutosave", e = e).into_owned())?;

            Ok(())
        } else {
            Err(rust_i18n::t!("Blueprint.Error.NoAutosavePath").into_owned())
        }
    }

    /// Mark the blueprint as dirty (has unsaved changes)
    pub fn mark_dirty(&mut self, cx: &mut Context<Self>) {
        // Mark current tab as dirty
        if let Some(tab) = self.open_tabs.get_mut(self.active_tab_index) {
            tab.is_dirty = true;
        }

        // Update panel dirty flag
        if !self.is_dirty {
            self.is_dirty = true;
            cx.notify();
        }
    }

    /// Sync panel dirty flag with tab dirty flags
    /// Call this to update panel.is_dirty based on whether any tabs are dirty
    pub fn sync_dirty_flag(&mut self, cx: &mut Context<Self>) {
        let any_tab_dirty = self.open_tabs.iter().any(|tab| tab.is_dirty);

        if self.is_dirty != any_tab_dirty {
            self.is_dirty = any_tab_dirty;
            cx.notify();
        }
    }

    /// Export blueprint to a different format or location
    pub fn export_blueprint(
        &mut self,
        export_path: &Path,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let asset = self.to_blueprint_asset(cx)?;
        let content = formats::serialize_blueprint_with_header(&asset)?;

        engine_fs::virtual_fs::save_file(export_path, content.as_bytes())
            .map_err(|e| rust_i18n::t!("Blueprint.Error.Export", e = e).into_owned())?;

        tracing::info!(
            ">>> export_blueprint: wrote {} bytes to {:?}",
            content.len(),
            export_path
        );
        Ok(())
    }
}
/// Utility functions for file path handling
impl BlueprintEditorPanel {
    /// The class folder of the file or folder `path`.
    fn class_dir_of(path: &Path) -> PathBuf {
        if path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.eq_ignore_ascii_case(GRAPH_SAVE_FILE_NAME))
        {
            path.parent().unwrap_or(path).to_path_buf()
        } else {
            path.to_path_buf()
        }
    }

    fn resolve_blueprint_path(path: &Path) -> PathBuf {
        if path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.eq_ignore_ascii_case(GRAPH_SAVE_FILE_NAME))
        {
            return path.to_path_buf();
        }

        if path.extension().is_none() {
            return path.join(GRAPH_SAVE_FILE_NAME);
        }

        path.to_path_buf()
    }

    pub(crate) fn get_graph_file_path(&self) -> Option<PathBuf> {
        self.current_class_path
            .as_ref()
            .map(|class_path| class_path.join(GRAPH_SAVE_FILE_NAME))
    }

    /// Get the display name for the current blueprint
    pub fn get_display_name(&self) -> String {
        if let Some(title) = &self.tab_title {
            return title.clone();
        }

        if let Some(path) = &self.current_class_path {
            path.file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("Untitled")
                .to_string()
        } else {
            rust_i18n::t!("Blueprint.Untitled").into_owned()
        }
    }

    /// Get the full path as a string
    pub fn get_path_string(&self) -> Option<String> {
        self.get_graph_file_path()
            .as_deref()
            .and_then(|p| p.to_str())
            .map(|s| s.to_string())
    }

    /// Set the current file path
    pub fn set_path(&mut self, path: PathBuf) {
        let class_path = Self::class_dir_of(&path);

        self.tab_title = class_path
            .file_name()
            .and_then(|name| name.to_str())
            .map(|name| name.to_string());
        self.current_class_path = Some(class_path);
    }
}

#[cfg(test)]
mod tests {
    // Named one by one: a glob would bring in gpui's own `test` attribute.
    use super::{check_graph_not_newer, check_prefab_not_newer};
    use super::{formats, serialize_blueprint_asset, BlueprintEditorPanel, CompilationState};
    use gpui::AppContext as _;

    #[test]
    #[allow(clippy::disallowed_methods)]
    fn files_from_a_newer_engine_are_not_written_over() {
        let dir = std::env::temp_dir().join(format!("{}-newer-class", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let prefab = dir.join("prefab.json");
        let graph = dir.join("graph_save.json");
        assert!(check_prefab_not_newer(&prefab).is_ok());
        assert!(check_graph_not_newer(&graph).is_ok());
        std::fs::write(&prefab, r#"{"prefab_version":2}"#).unwrap();
        std::fs::write(&graph, "// header\n{\"format_version\":99}").unwrap();
        assert!(check_prefab_not_newer(&prefab).is_err());
        assert!(check_graph_not_newer(&graph).is_err());
        std::fs::write(&prefab, r#"{"prefab_version":1}"#).unwrap();
        assert!(check_prefab_not_newer(&prefab).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn until_read(panel: &gpui::Entity<BlueprintEditorPanel>, cx: &mut gpui::TestAppContext) {
        for _ in 0..1000 {
            cx.run_until_parked();
            if !panel.read_with(cx, |panel, _| panel.file_loading) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let held: Vec<_> = editor_task_queue::global()
            .snapshots()
            .into_iter()
            .filter(|task| {
                matches!(
                    task.status,
                    editor_task_queue::TaskStatus::Queued | editor_task_queue::TaskStatus::Running
                )
            })
            .collect();
        panic!("the class was never read; the tasks left: {held:#?}");
    }

    #[test]
    fn a_class_of_components_alone_opens_with_an_empty_graph() {
        let class =
            crate::features::class_dirs::test_project("blueprint_components").join("Room.class");
        std::fs::create_dir_all(&class).unwrap();
        let read = || BlueprintEditorPanel::read_blueprint_files(&class.join("graph_save.json"));
        assert!(read().is_err(), "an empty folder is no class");

        let mut prefab = serde_json::json!({
            "prefab_version": 1,
            "name": "Room",
            "components": [{ "slot_id": "a", "class_name": "Lamp", "enabled": true, "data": {} }],
        });
        std::fs::write(class.join("prefab.json"), prefab.to_string()).unwrap();
        let loaded = read().expect("it opens");
        assert!(loaded.asset.main_graph.nodes.is_empty());
        assert_eq!(loaded.prefab.unwrap().unwrap().prefab.components.len(), 1);

        // This one was saved with a graph, whose file is gone.
        prefab["script_graph"] = serde_json::json!({});
        std::fs::write(class.join("prefab.json"), prefab.to_string()).unwrap();
        assert!(read().is_err());
        std::fs::remove_dir_all(class.parent().unwrap()).unwrap();
    }

    /// What the components' assets offer depends on the class's folder and its
    /// prefab, so the palette must be read after both are known.
    #[gpui::test]
    fn the_palette_is_read_for_the_class_that_was_opened(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();
        cx.update(ui::init);
        let class =
            crate::features::class_dirs::test_project("blueprint_palette").join("Menu.class");
        std::fs::create_dir_all(&class).unwrap();
        std::fs::write(
            class.join("prefab.json"),
            r#"{ "prefab_version": 1, "name": "Menu", "components": [] }"#,
        )
        .unwrap();
        let window = cx.add_window(|_, _| gpui::Empty);
        let panel = window
            .update(cx, |_, window, cx| {
                cx.new(|cx| {
                    let mut panel = BlueprintEditorPanel::new(window, cx);
                    panel
                        .load_from_path(&class.join("graph_save.json"), window, cx)
                        .unwrap();
                    panel
                })
            })
            .unwrap();
        // No palette is loading until the class is read.
        until_read(&panel, cx);
        let data = panel.read_with(cx, |panel, _| panel.profile_data.clone());
        for _ in 0..1000 {
            cx.run_until_parked();
            if !data.read().unwrap().catalog_loading {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(data.read().unwrap().class_dir.as_deref(), Some(&*class));
        let _ = std::fs::remove_dir_all(class.parent().unwrap());
    }

    #[gpui::test]
    fn a_class_is_read_in_a_task_when_opened_and_reloaded(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();
        cx.update(ui::init);
        let class = crate::features::class_dirs::test_project("blueprint_open").join("Door.class");
        std::fs::create_dir_all(&class).unwrap();
        let graph_file = class.join("graph_save.json");
        let asset = formats::BlueprintAsset {
            format_version: formats::current_format_version(),
            main_graph: graphy_blueprint::GraphDescription::new("EventGraph"),
            subgraphs: Vec::new(),
            local_events: Vec::new(),
            variables: Vec::new(),
            editor_state: None,
            blueprint_metadata: Default::default(),
        };
        std::fs::write(&graph_file, serialize_blueprint_asset(&asset).unwrap()).unwrap();

        let window = cx.add_window(|_, _| gpui::Empty);
        let panel = window
            .update(cx, |_, window, cx| {
                cx.new(|cx| BlueprintEditorPanel::new_with_path(class.clone(), window, cx).unwrap())
            })
            .unwrap();
        assert!(panel.read_with(cx, |panel, _| panel.file_loading));
        // Nothing has run the read yet.
        let error = crate::ai_tools::execute_compiled_tool(
            &class,
            "blueprint_add_comment",
            serde_json::json!({ "text": "early", "x": 0.0, "y": 0.0 }),
        )
        .expect_err("edited before the class was read")
        .to_string();
        assert!(error.contains("still loading"), "{error}");
        until_read(&panel, cx);
        assert!(panel.read_with(cx, |panel, _| panel.load_error.is_none() && panel.shown));

        // An edit or a save that reaches the editor while it reloads is
        // refused, not applied and then replaced.
        panel.update(cx, |panel, _| panel.file_loading = true);
        for (tool, args) in [
            (
                "blueprint_add_comment",
                serde_json::json!({ "text": "lost", "x": 0.0, "y": 0.0 }),
            ),
            ("blueprint_save", serde_json::json!({})),
        ] {
            let file = class.clone();
            let worker = std::thread::spawn(move || {
                crate::ai_tools::execute_compiled_tool(&file, tool, args)
                    .map_err(|error| error.to_string())
            });
            while !worker.is_finished() {
                cx.run_until_parked();
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            let error = worker
                .join()
                .unwrap()
                .expect_err("answered during a reload");
            assert!(error.contains("still loading"), "{error}");
        }
        panel.update(cx, |panel, _| panel.file_loading = false);

        // While a call waits for the editor to apply its edit, the UI thread
        // can still take the tools' lock, as an editor opening there does.
        let (route, requests) = smol::channel::unbounded();
        let fake = std::env::temp_dir().join(format!("bp_lock_{}.class", std::process::id()));
        let receiver = crate::ai_tools::register_live_editor(
            fake.clone(),
            graphy::GraphDescription::new("EventGraph"),
            Default::default(),
        );
        let file = fake.clone();
        let worker = std::thread::spawn(move || {
            crate::ai_tools::execute_compiled_tool(
                &file,
                "blueprint_add_comment",
                serde_json::json!({ "text": "held", "x": 0.0, "y": 0.0 }),
            )
            .map_err(|error| error.to_string())
        });
        let mut canvas = crate::ai_tools::fake::FakeCanvas::boxed(None);
        let read = receiver.recv_blocking().unwrap();
        read(&mut canvas);
        let edit = receiver.recv_blocking().unwrap();
        let other = fake.clone();
        let opening = std::thread::spawn(move || {
            let _requests = crate::ai_tools::register_live_editor(
                other,
                graphy::GraphDescription::new("EventGraph"),
                Default::default(),
            );
            let _ = route.send_blocking(());
        });
        let mut registered = false;
        for _ in 0..1000 {
            if requests.try_recv().is_ok() {
                registered = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(
            registered,
            "the tools' lock is held while the editor answers"
        );
        edit(&mut canvas);
        worker.join().unwrap().unwrap();
        opening.join().unwrap();

        std::fs::remove_file(&graph_file).unwrap();
        window
            .update(cx, |_, window, cx| {
                panel.update(cx, |panel, cx| panel.plugin_reload(window, cx))
            })
            .unwrap();
        assert!(panel.read_with(cx, |panel, _| panel.file_loading));
        until_read(&panel, cx);
        // The graph shown stays, and the failure is reported.
        panel.read_with(cx, |panel, _| {
            assert!(panel.load_error.is_none());
            assert!(matches!(
                panel.compilation_status.state,
                CompilationState::Error
            ));
        });
        let _ = std::fs::remove_dir_all(class.parent().unwrap());
    }

    /// The outcome of a save, once the editor has heard of it.
    fn until_saved(
        saving: &crate::ai_tools::SaveWait,
        cx: &mut gpui::TestAppContext,
    ) -> crate::ai_tools::SaveOutcome {
        for _ in 0..1000 {
            cx.run_until_parked();
            if let Ok(outcome) = saving.try_recv() {
                return outcome;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("the save never ended");
    }

    #[gpui::test]
    fn a_save_reports_how_it_ended(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();
        cx.update(ui::init);
        let class =
            crate::features::class_dirs::test_project("blueprint_save_report").join("Lift.class");
        std::fs::create_dir_all(&class).unwrap();
        let graph_file = class.join("graph_save.json");
        std::fs::write(
            &graph_file,
            serialize_blueprint_asset(&formats::BlueprintAsset::new()).unwrap(),
        )
        .unwrap();
        let window = cx.add_window(|_, _| gpui::Empty);
        let panel = window
            .update(cx, |_, window, cx| {
                cx.new(|cx| BlueprintEditorPanel::new_with_path(class.clone(), window, cx).unwrap())
            })
            .unwrap();
        until_read(&panel, cx);
        let save = |cx: &mut gpui::TestAppContext| {
            window
                .update(cx, |_, window, cx| {
                    panel.update(cx, |panel, cx| panel.save_and_report(window, cx))
                })
                .unwrap()
                .expect("the save started")
        };

        panel.update(cx, |panel, cx| panel.mark_dirty(cx));
        let saving = save(cx);
        let saved = until_saved(&saving, cx).expect("saved");
        assert!(!saved.unsaved_changes);
        assert!(!panel.read_with(cx, |panel, cx| panel.has_unsaved_changes(cx)));

        // A change made while the save runs is not in the file.
        let saving = save(cx);
        panel.update(cx, |panel, cx| panel.mark_dirty(cx));
        assert!(until_saved(&saving, cx).expect("saved").unsaved_changes);

        // A file of a newer engine is not written over.
        std::fs::write(&graph_file, "{\"format_version\":99}").unwrap();
        let saving = save(cx);
        let error = until_saved(&saving, cx).expect_err("wrote over a newer file");
        assert!(error.contains("newer"), "{error}");
        assert!(panel.read_with(cx, |panel, cx| panel.has_unsaved_changes(cx)));
        let _ = std::fs::remove_dir_all(class.parent().unwrap());
    }
}
