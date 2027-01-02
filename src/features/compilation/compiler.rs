//! Compiler - Compile blueprints to engine script modules or Rust code

#![cfg_attr(test, expect(clippy::disallowed_methods))]

use crate::editor::panel::{BlueprintEditorPanel, CompilationHistoryEntry};
use crate::{CompilationState, CompilationStatus};
use gpui::*;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;

use crate::features::variables::operations::{
    save_variables_unless_saved_since, variables_revision, write_vars_module,
};
use crate::features::variables::ClassVariable;

// ── Property normalisation (shared by both compile paths) ────────────────────

/// Normalizes property literals that may be JSON-string-encoded one or more
/// times by the editor/serialization path.
///
/// Example: `"\"2\""` -> `2`
/// Every native the engine and the enabled plugins register (pulsar_std, world
/// components, reflected methods): what compiled modules link against. Made
/// again when the enabled plugins change; plugins that were enabled together
/// before get the registry made then, so each set is kept once.
pub(crate) fn script_natives() -> &'static pulsar_script_vm::NativeRegistry {
    static MADE: std::sync::Mutex<MadeNatives> = std::sync::Mutex::new(MadeNatives {
        generation: 0,
        current: None,
        all: Vec::new(),
    });
    let mut made = MADE.lock().unwrap_or_else(|poison| poison.into_inner());
    let generation = pulsar_plugins::generation();
    if let Some(natives) = made.current.filter(|_| made.generation == generation) {
        return natives;
    }
    let natives = pulsar_script_vm::NativeRegistry::with_engine_natives();
    let functions = natives.functions().map(|native| &native.name);
    let poly = natives.poly_functions().map(|native| &native.name);
    let generic = natives.generic_functions().map(|native| &native.name);
    let mut names: Vec<String> = functions.chain(poly).chain(generic).cloned().collect();
    names.sort_unstable();
    let kept = made.all.iter().find(|(before, _)| *before == names);
    let natives = match kept {
        Some((_, natives)) => *natives,
        None => {
            let natives: &'static _ = Box::leak(Box::new(natives));
            made.all.push((names, natives));
            natives
        }
    };
    made.generation = generation;
    made.current = Some(natives);
    natives
}

struct MadeNatives {
    /// The [`pulsar_plugins::generation`] `current` is of.
    generation: u64,
    current: Option<&'static pulsar_script_vm::NativeRegistry>,
    /// One for each set of natives there has been, by their sorted names.
    all: Vec<(Vec<String>, &'static pulsar_script_vm::NativeRegistry)>,
}

pub(crate) use blueprint_compiler::authored::property_value_from_raw;

/// Which players the compiled class tells of a variable.
pub(crate) fn replicate_to(
    replicated: graphy_blueprint::VariableReplication,
) -> Option<pulsar_script_vm::ReplicateTo> {
    use graphy_blueprint::VariableReplication as Saved;
    match replicated {
        Saved::Off => None,
        Saved::Everyone => Some(pulsar_script_vm::ReplicateTo::Everyone),
        Saved::Owner => Some(pulsar_script_vm::ReplicateTo::Owner),
    }
}

/// Where the compiled class runs a custom event; `None` where it is called.
pub(crate) fn runs_on(saved: graphy_blueprint::EventRunsOn) -> Option<pulsar_script_vm::RunsOn> {
    use graphy_blueprint::EventRunsOn as Saved;
    match saved {
        Saved::Here => None,
        Saved::Server => Some(pulsar_script_vm::RunsOn::Server),
        Saved::Owner => Some(pulsar_script_vm::RunsOn::Owner),
        Saved::Everyone => Some(pulsar_script_vm::RunsOn::Everyone),
    }
}

// ── BlueprintEditorPanel helpers ──────────────────────────────────────────────

/// A class as its panel holds it, compiled away from the panel: the compile
/// reads the project's traits, assets and other classes' modules, which the UI
/// thread must not wait for.
pub(crate) struct CompileInput {
    class_path: PathBuf,
    variables: Vec<blueprint_compiler::VariableSource>,
    /// The expanded graph of the main tab, or why it cannot be built.
    graph: Result<graphy::GraphDescription, String>,
    local_event_defs: Vec<crate::core::graph::EventDefinition>,
    project_root: Option<PathBuf>,
    blueprint_metadata: graphy_blueprint::BlueprintMetadata,
    prefab_asset: pulsar_class::PrefabAsset,
    component_event_metadata: Vec<plugin_editor_api::ComponentEventMetadata>,
}

impl CompileInput {
    /// Compile the class to an engine script module: the one language-neutral
    /// result both compile targets are built from (see `blueprint_compiler`).
    /// `Err` carries every diagnostic. Also returns what the module takes from
    /// the assets the class's components name.
    pub(crate) fn compile(
        self,
    ) -> Result<
        (
            pulsar_script_vm::Module,
            crate::features::events::asset_events::ModuleInputs,
        ),
        String,
    > {
        let class_path = &self.class_path;
        let class_name = crate::features::class_dirs::class_name_of(class_path)
            .unwrap_or_else(|| "unnamed_blueprint".to_owned());
        let variables = self.variables;
        let mut graph = self.graph?;
        // Engine events (#924): this class's custom events are declared;
        // event nodes are checked against the built-in and other classes'.
        let mut events =
            crate::features::events::engine_events::event_sources(&self.local_event_defs);
        // Declared traits contribute one event per required method.
        let local_names: Vec<&str> = self
            .local_event_defs
            .iter()
            .map(|def| def.name.as_str())
            .collect();
        if let Some(root) = self
            .project_root
            .clone()
            .or_else(|| crate::features::class_dirs::project_root_of(class_path))
            .filter(|_| {
                !self.blueprint_metadata.implemented_trait_ids.is_empty()
                    || !self.blueprint_metadata.implemented_traits.is_empty()
                    || crate::features::traits::events::calls_traits(&graph)
            })
        {
            if let Some(index) = crate::features::traits::events::project_traits(&root) {
                events.extend(crate::features::traits::events::declared_event_sources(
                    &self.blueprint_metadata,
                    &index,
                    &local_names,
                ));
                let stale = crate::features::traits::events::check_trait_calls(&graph, &index);
                if !stale.is_empty() {
                    let lines: Vec<String> = stale
                        .into_iter()
                        .map(|(node, message)| format!("{node}: {message}"))
                        .collect();
                    return Err(rust_i18n::t!(
                        "Blueprint.Compile.ScriptFailed",
                        errors = lines.join("\n")
                    )
                    .to_string());
                }
            }
        }
        let asset_events = crate::features::events::asset_events::of_prefab(
            Some(class_path.as_path()),
            &self.prefab_asset,
        );
        // What is compiled follows the mapping as it is now: a family node's saved
        // snapshot (its events and how its pins are built) is brought in line with
        // the live catalog first, so a renamed or retyped action compiles as it is.
        let reconciled = crate::features::events::asset_events::reconcile_family_nodes(
            &mut graph,
            &crate::features::events::asset_events::families(&asset_events),
        );
        if reconciled > 0 {
            tracing::info!(
                reconciled,
                "input event nodes brought in line with their mapping"
            );
        }
        let stale = crate::features::events::asset_events::check_asset_calls(
            &graph,
            &asset_events,
            script_natives(),
        );
        if !stale.is_empty() {
            let lines: Vec<String> = stale
                .into_iter()
                .map(|(node, message)| format!("{node}: {message}"))
                .collect();
            return Err(
                rust_i18n::t!("Blueprint.Compile.ScriptFailed", errors = lines.join("\n"))
                    .to_string(),
            );
        }
        let known_events = crate::features::events::engine_events::known_event_signatures_with_components_and_assets(
            Some(class_path.as_path()),
            &self.component_event_metadata,
            &asset_events,
            &graph,
        );
        let source = blueprint_compiler::ClassSource {
            name: &class_name,
            graph: &graph,
            variables: &variables,
            events: &events,
            known_events: &known_events,
            version: 0,
        };
        let project_root = self
            .project_root
            .clone()
            .or_else(|| crate::features::class_dirs::project_root_of(class_path));
        let (module, used_types) = crate::features::types::compile_class(
            &source,
            script_natives(),
            project_root.as_deref(),
        )
        .map_err(|diagnostics| {
            let lines: Vec<String> = diagnostics
                .iter()
                .map(|diagnostic| {
                    let line = diagnostic.to_string();
                    match plugin_editor_api::pulsar_world_registry::explain_disabled_plugin(&line) {
                        Some(why) => format!("{line} ({why})"),
                        None => line,
                    }
                })
                .collect();
            rust_i18n::t!("Blueprint.Compile.ScriptFailed", errors = lines.join("\n")).to_string()
        })?;
        let mut inputs =
            crate::features::events::asset_events::module_inputs(&asset_events, &graph);
        inputs.declared.push_str(&used_types);
        Ok((module, inputs))
    }

    /// Compile the class and store the module in the project's module store
    /// (`pulsar_class::modules`, keyed by the class id; the class folder itself
    /// is never written, so a read-only class compiles too): the
    /// language-neutral bytecode `pulsar_script_runtime` loads (see
    /// `blueprint_compiler`). Reads and writes files: run it in a task.
    fn write_script_module(self) -> Result<PathBuf, String> {
        let class_path = self.class_path.clone();
        // The host owns the one-language rule: a class that is another
        // language's (or two) is refused before anything is overwritten.
        pulsar_class::check_owned(&class_path, crate::LANGUAGE_ID)?;
        let files_before = crate::features::class_dirs::files_hash(&class_path);
        let (module, inputs) = self.compile().inspect_err(|_| {
            // Never leave a module from an older graph behind.
            crate::features::class_dirs::remove_module(&class_path);
        })?;

        let json = module
            .to_json()
            .map_err(|e| rust_i18n::t!("Blueprint.Error.SerialiseModule", e = e).into_owned())?;
        let out_path = crate::features::class_dirs::store_module_compiled_since(
            &class_path,
            json.as_bytes(),
            &inputs,
            &files_before,
        )?;
        tracing::info!("Script module written to {}", out_path.display());
        crate::features::events::asset_events::record_dependencies(&class_path, &inputs.assets);
        Ok(out_path)
    }
}

/// A Rust export of a class as its panel holds it, generated and written away
/// from the panel.
pub(crate) struct RustExport {
    input: CompileInput,
    variables: Vec<ClassVariable>,
    /// [`variables_revision`] when `variables` was copied.
    variables_revision: u64,
    /// The node types of the main graph: an export needs an event among them.
    node_types: Vec<String>,
    components: Vec<pulsar_script_codegen::actor::ComponentSpec>,
    /// The Blueprint as it would be saved, which trait conformance is checked
    /// against. `None` for a class that declares no trait.
    blueprint: Option<Result<serde_json::Value, String>>,
}

impl RustExport {
    /// Write the class's Rust files. Reads and writes files: run it in a task.
    fn write(self) -> Result<(), String> {
        // One export at a time: two would add to `classes/mod.rs` from the
        // same old text and lose one of the declarations.
        static WRITING: Mutex<()> = Mutex::new(());
        let _writing = WRITING.lock().unwrap_or_else(|poison| poison.into_inner());

        let class_path = self.input.class_path.clone();

        // Ensure variables are persisted first
        save_variables_unless_saved_since(&class_path, &self.variables, self.variables_revision)?;
        write_vars_module(&class_path, &self.variables)?;

        let events_dir = class_path.join("events");
        engine_fs::virtual_fs::create_dir_all(&events_dir).map_err(|e| {
            rust_i18n::t!("Blueprint.Compile.EventsDirFailed", error = e.to_string()).to_string()
        })?;

        let has_events = self
            .node_types
            .iter()
            .any(|node_type| BlueprintEditorPanel::node_type_is_event(node_type));
        if !has_events {
            return Err(rust_i18n::t!("Blueprint.Compile.NoEvents").to_string());
        }

        let blueprint_name = crate::features::class_dirs::class_name_of(&class_path)
            .unwrap_or_else(|| "compiled_blueprint".to_owned());
        let blueprint_name = blueprint_name.as_str();

        // The same module the VM target writes, exported as an Actor class.
        // Classes the exporter cannot represent are refused with a reason
        // rather than exported with behaviour silently missing.
        let generated = self.source(blueprint_name)?;

        // Write all events into a single file
        let events_file = events_dir.join("events.rs");
        engine_fs::virtual_fs::save_file(&events_file, generated.as_bytes()).map_err(|e| {
            rust_i18n::t!(
                "Blueprint.Compile.WriteFailed",
                file = "events.rs",
                error = e.to_string()
            )
            .to_string()
        })?;

        // Write mod.rs that re-exports everything from events.rs
        let now = chrono::Local::now();
        let version = ui::ENGINE_VERSION;
        let mod_content = format!(
            "//! Auto Generated by the Pulsar Blueprint Editor\n\
             //! DO NOT EDIT MANUALLY - YOUR CHANGES WILL BE OVERWRITTEN\n\
             //! Generated on {} - Engine version {}\n\
             //!\n\
             //! To modify events, open the class in the Pulsar Blueprint Editor.\n\n\
             pub mod events;\n\
             pub use events::*;\n",
            now.format("%Y-%m-%d %H:%M:%S"),
            version
        );
        let mod_path = events_dir.join("mod.rs");
        engine_fs::virtual_fs::save_file(&mod_path, mod_content.as_bytes()).map_err(|e| {
            rust_i18n::t!(
                "Blueprint.Compile.WriteFailed",
                file = "mod.rs",
                error = e.to_string()
            )
            .to_string()
        })?;

        // ── Update <Class>/mod.rs ─────────────────────────────────────────────
        // Overwrite the class root module so it cleanly declares vars + events
        // and re-exports the actor type. The old stub (hand-written or from an
        // earlier engine version) may contain a duplicate struct definition that
        // conflicts with the one in events/events.rs.
        let class_mod = class_path.join("mod.rs");
        let class_mod_content = format!(
            "//! {blueprint_name} — generated by Pulsar Blueprint Editor.\n\
             //! DO NOT EDIT MANUALLY - YOUR CHANGES WILL BE OVERWRITTEN\n\n\
             pub mod vars;\n\
             pub mod events;\n\
             pub use events::*;\n"
        );
        engine_fs::virtual_fs::save_file(&class_mod, class_mod_content.as_bytes()).map_err(
            |e| {
                rust_i18n::t!(
                    "Blueprint.Error.WriteClassModule",
                    blueprint_name = blueprint_name,
                    e = e
                )
                .into_owned()
            },
        )?;

        // ── Ensure src/classes/mod.rs declares this class ─────────────────────
        if let Some(classes_dir) = class_path.parent() {
            let classes_mod = classes_dir.join("mod.rs");
            let mod_decl = format!("pub mod {blueprint_name};");
            let existing = engine_fs::virtual_fs::read_to_string(&classes_mod).unwrap_or_default();
            if !existing.contains(&mod_decl) {
                // Append the declaration; preserve any existing hand-written content.
                let updated = if existing.trim().is_empty() {
                    format!("//! Generated by Pulsar Blueprint Editor.\n\n{mod_decl}\n")
                } else {
                    format!("{}\n{}\n", existing.trim_end(), mod_decl)
                };
                engine_fs::virtual_fs::save_file(&classes_mod, updated.as_bytes()).map_err(
                    |e| rust_i18n::t!("Blueprint.Error.UpdateClasses", e = e).into_owned(),
                )?;
            }
        }

        tracing::info!("Compiled blueprint events to {}", events_dir.display());
        Ok(())
    }

    /// The class's script module, exported as an `Actor` (see
    /// `pulsar_script_codegen`).
    fn source(self, blueprint_name: &str) -> Result<String, String> {
        let class_path = self.input.class_path.clone();
        let project_root = self.input.project_root.clone();
        let metadata = self.input.blueprint_metadata.clone();
        let (module, _) = self.input.compile()?;
        let mut source =
            pulsar_script_codegen::actor::generate_actor(blueprint_name, &module, &self.components)
                .map_err(|e| rust_i18n::t!("Blueprint.Error.Compile", e = e).into_owned())?;
        if let Some(blueprint) = self.blueprint {
            let project_root = project_root
                .or_else(|| crate::features::class_dirs::project_root_of(&class_path))
                .ok_or_else(|| rust_i18n::t!("Blueprint.Error.NoProjectRoot").into_owned())?;
            let index =
                pulsar_traits::TraitIndex::load_or_rebuild(&project_root).map_err(|error| {
                    rust_i18n::t!("Blueprint.Error.ReadTraits", error = format!("{:#}", error))
                        .into_owned()
                })?;

            // A Blueprint that declares a trait must provide its methods.
            // Declarations from before trait ids are warnings (see
            // `pulsar_traits::conformance`).
            let issues = crate::features::traits::source::check_blueprint(index.db(), &blueprint?);
            for issue in issues
                .iter()
                .filter(|issue| issue.severity == pulsar_traits::conformance::Severity::Warning)
            {
                tracing::warn!(
                    "{} Blueprint trait contract: {}",
                    blueprint_name,
                    issue.message
                );
            }
            let errors: Vec<_> = issues
                .iter()
                .filter(|issue| issue.severity == pulsar_traits::conformance::Severity::Error)
                .cloned()
                .collect();
            if !errors.is_empty() {
                return Err(rust_i18n::t!(
                    "Blueprint.Error.TraitsUnmet",
                    list = pulsar_traits::conformance::format_issues(&errors)
                )
                .into_owned());
            }

            // Emit each declared trait by its current path, whatever the
            // Blueprint remembers.
            let paths: Vec<String> = metadata
                .implemented_trait_ids
                .iter()
                .chain(&metadata.implemented_traits)
                .filter_map(|reference| index.resolve_trait(reference))
                .map(|record| record.path.clone())
                .filter(|path| path.ends_with(".trait.json"))
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect();
            let declarations = crate::features::compilation::trait_contracts::generate_module(
                &project_root,
                &paths,
            )?;
            source.push('\n');
            source.push_str(&declarations);
        }
        Ok(source)
    }
}

/// What the UI-thread half of a compile leaves to do, in a task.
enum Build {
    ScriptModule(CompileInput),
    RustExport(RustExport),
}

impl Build {
    fn class_dir(&self) -> PathBuf {
        match self {
            Self::ScriptModule(input) => input.class_path.clone(),
            Self::RustExport(export) => export.input.class_path.clone(),
        }
    }

    /// Compile and write the result; the path of the script module, if that is
    /// what was built. Reads and writes files: run it in a task.
    fn write(self) -> Result<Option<PathBuf>, String> {
        match self {
            Self::ScriptModule(input) => input.write_script_module().map(Some),
            Self::RustExport(export) => export.write().map(|()| None),
        }
    }
}

/// [`Build::write`] in a task, waited for.
async fn write_in_task(build: Build) -> Result<Option<PathBuf>, String> {
    let (done, result) = smol::channel::bounded(1);
    editor_task_queue::global().submit(
        editor_task_queue::TaskDescription::new(
            rust_i18n::t!("Blueprint.Status.Compiling").to_string(),
            "Blueprint",
            editor_task_queue::TaskDuration::Short,
        ),
        move |_| {
            let _ = done.send_blocking(build.write());
            Ok::<(), String>(())
        },
    );
    // A closed channel means the task panicked; its log says why.
    result.recv().await.map_err(|error| error.to_string())?
}

impl BlueprintEditorPanel {
    fn push_compilation_history(
        &mut self,
        state: CompilationState,
        stage: impl Into<String>,
        message: impl Into<String>,
        detail: Option<String>,
    ) {
        const MAX_HISTORY_ENTRIES: usize = 2000;

        let now = chrono::Local::now();
        self.compilation_history.push(CompilationHistoryEntry {
            timestamp: now.format("%H:%M:%S").to_string(),
            state,
            stage: stage.into(),
            message: message.into(),
            detail,
        });

        if self.compilation_history.len() > MAX_HISTORY_ENTRIES {
            let overflow = self.compilation_history.len() - MAX_HISTORY_ENTRIES;
            self.compilation_history.drain(0..overflow);
        }
    }

    /// Whether a node type is an event entry point (a catalogue event or an
    /// engine/component event).
    pub(crate) fn node_type_is_event(node_type: &str) -> bool {
        crate::core::definitions::NodeDefinitions::load()
            .get_node_definition(node_type)
            .is_some_and(|def| def.is_event)
            || crate::features::events::engine_events::describe_node_type(node_type)
                .is_some_and(|(_, is_event)| is_event)
    }

    /// Build a `graphy::GraphDescription` for the whole blueprint file: the main
    /// event graph with every subgraph call node (typed in new saves and
    /// accepted from legacy `macro:<id>` saves) inlined via graphy's
    /// `SubGraphExpander`, using a library assembled from this file's local
    /// macros plus any shared library macros they reference.
    ///
    /// This is the single source-of-truth conversion; both compile functions
    /// use it. Compiling only the directly-authored event-graph nodes (the
    /// previous behaviour) silently dropped macro bodies — the `pulsar_std` metadata
    /// provider doesn't recognise `"macro:<id>"` as a node type, so those
    /// instances would compile to nothing.
    ///
    /// `pub(crate)` since #656 — the validation stage runs the SAME expanded
    /// graph codegen consumes.
    pub(crate) fn build_graphy_description(
        &self,
        cx: &App,
    ) -> Result<graphy::GraphDescription, String> {
        let authored = self.main_authored_graph(cx)?;
        let graph =
            blueprint_compiler::authored::expand_graph(&authored, self.collect_macro_library(cx)?)?;

        Ok(graph)
    }

    /// Run the #656 preflight validation stage against the live graph:
    /// structural checks on the UI-level graph (dangling connections, empty
    /// node types), then Graphy's data-flow analysis over the converted and
    /// macro-expanded graph — exactly what codegen is about to consume.
    pub(crate) fn run_validation_stage(
        &mut self,
        target: crate::features::validation::ValidationTarget,
        cx: &App,
    ) -> crate::features::validation::ValidationReport {
        use crate::features::validation::{check_ui_graph_diagnostics, ValidationReport};

        let mut report = ValidationReport {
            target: Some(target),
            diagnostics: Vec::new(),
        };

        // Structural pass on the UI-level description of the main tab.
        match self.main_authored_graph(cx) {
            Ok(description) => {
                report.merge(check_ui_graph_diagnostics(&description));
            }
            Err(e) => {
                report.push(format!("live graph conversion failed: {e}"));
                return report;
            }
        }

        // Conversion + macro expansion + data-flow analysis on the exact
        // pipeline codegen uses.
        match self.build_graphy_description(cx) {
            Ok(graph) => {
                let metadata_provider = crate::std_nodes::StdNodeProvider::new();
                if let Err(e) = graphy::DataResolver::build(&graph, &metadata_provider) {
                    report.push(format!("data flow analysis failed: {e}"));
                }
                let _ = graphy::ExecutionRouting::build_from_graph(&graph);
            }
            Err(e) => report.push(format!("graph build failed: {e}")),
        }

        report
    }

    /// Assemble a `GraphLibrary` (keyed by macro id) covering every sub-graph
    /// this blueprint file can reference: local macros — overlaid with any
    /// open-tab edits not yet flushed back to `subgraphs` (mirroring
    /// `to_blueprint_asset`'s save snapshot) — plus shared library macros.
    fn collect_macro_library(
        &self,
        cx: &App,
    ) -> Result<HashMap<String, graphy_blueprint::GraphDescription>, String> {
        let mut macros = self.subgraphs.clone();
        for tab in self
            .open_tabs
            .iter()
            .filter(|tab| !tab.is_main && !tab.is_library_macro)
        {
            if let Some(macro_def) = macros.iter_mut().find(|m| m.id == tab.id) {
                macro_def.graph = self.tab_authored_graph(&tab.id, cx).ok_or_else(|| {
                    rust_i18n::t!("Blueprint.Error.SubgraphTab", id = tab.id).into_owned()
                })?;
            }
        }

        let mut library = HashMap::new();
        for macro_def in &macros {
            library.insert(macro_def.id.clone(), macro_def.graph.clone());
        }
        for subgraph in self.library_manager.get_all_subgraphs() {
            library
                .entry(subgraph.id.clone())
                .or_insert_with(|| subgraph.graph.clone());
        }

        Ok(library)
    }

    /// What a compile reads of the panel. It touches no file, so it is taken
    /// on the UI thread and compiled elsewhere ([`CompileInput`]).
    pub(crate) fn compile_input(&self, cx: &App) -> Result<CompileInput, String> {
        let class_path = self
            .current_class_path
            .clone()
            .ok_or(rust_i18n::t!("Blueprint.Compile.NoClass").to_string())?;
        let variables: Vec<blueprint_compiler::VariableSource> = self
            .class_variables
            .iter()
            .map(|v| blueprint_compiler::VariableSource {
                id: Some(v.id.clone()),
                name: v.name.clone(),
                type_name: v.var_type.clone(),
                default: v.default_value.as_deref().map(property_value_from_raw),
                replicate: replicate_to(v.replicated),
                on_change: v.on_change.clone(),
                dont_save: v.dont_save,
            })
            .collect();
        Ok(CompileInput {
            class_path,
            variables,
            graph: self.build_graphy_description(cx),
            local_event_defs: self.local_event_defs.clone(),
            project_root: self.project_root.clone(),
            blueprint_metadata: self.blueprint_metadata.clone(),
            prefab_asset: self.prefab_asset.clone(),
            component_event_metadata: self.component_event_metadata.clone(),
        })
    }

    /// The prefab components the exported actor hydrates at `begin_play`.
    fn export_components(&self) -> Vec<pulsar_script_codegen::actor::ComponentSpec> {
        self.prefab_asset
            .components
            .iter()
            .map(|c| pulsar_script_codegen::actor::ComponentSpec {
                class_name: c.class_name.clone(),
                property_defaults_json: c.data.to_string(),
                enabled: c.enabled,
            })
            .collect()
    }

    /// What a Rust export reads of the panel. Like [`Self::compile_input`], it
    /// touches no file.
    fn rust_export(&self, cx: &App) -> Result<RustExport, String> {
        let input = self.compile_input(cx)?;
        let declares_traits = !self.blueprint_metadata.implemented_traits.is_empty()
            || !self.blueprint_metadata.implemented_trait_ids.is_empty();
        Ok(RustExport {
            variables: self.class_variables.clone(),
            variables_revision: variables_revision(&input.class_path),
            node_types: self
                .main_canvas()
                .map(|canvas| {
                    let graph = canvas.read(cx).graph(cx);
                    graph
                        .nodes
                        .values()
                        .map(|node| node.node_type.to_string())
                        .collect()
                })
                .unwrap_or_default(),
            components: self.export_components(),
            blueprint: declares_traits.then(|| self.current_blueprint_json(cx)),
            input,
        })
    }

    /// Start compilation (called from toolbar)
    pub fn start_compilation(&mut self, cx: &mut Context<Self>) {
        // Two builds of one class would write its module in either order.
        if self.compilation_status.is_compiling {
            return;
        }
        let panel_entity = cx.weak_entity();
        cx.spawn(async move |_entity, cx| {
            Self::compile_async(panel_entity, cx).await;
        })
        .detach();
    }

    /// Compile in background with status updates
    pub async fn compile_async(panel_entity: gpui::WeakEntity<Self>, cx: &mut gpui::AsyncApp) {
        let started_at = std::time::Instant::now();

        // Capture compile mode before entering async context.
        let compile_mode = match panel_entity.update(cx, |panel, _cx| panel.compile_mode.clone()) {
            Ok(m) => m,
            Err(_) => return,
        };

        // Set compiling state
        let result = panel_entity.update(cx, |panel, cx| {
            panel.compilation_status = CompilationStatus {
                state: CompilationState::Compiling,
                message: rust_i18n::t!("Blueprint.Status.Compiling").to_string(),
                progress: 0.0,
                is_compiling: true,
            };

            let class_path_display = panel
                .current_class_path
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| rust_i18n::t!("Blueprint.History.NoClass").to_string());

            panel.push_compilation_history(
                CompilationState::Compiling,
                rust_i18n::t!("Blueprint.History.StagePrepare").to_string(),
                rust_i18n::t!("Blueprint.History.Started").to_string(),
                Some(
                    rust_i18n::t!("Blueprint.History.ClassPath", path = class_path_display)
                        .to_string(),
                ),
            );

            // ── Validation stage (#656): bad graphs never reach codegen ────
            use crate::features::validation::ValidationTarget;
            let validation_target = match &compile_mode {
                CompileMode::DirectRust => ValidationTarget::DirectRust,
                CompileMode::BytecodeVm => ValidationTarget::BytecodeVm,
            };
            let report = panel.run_validation_stage(validation_target, cx);
            panel.validation_problems = report.diagnostics.clone();
            panel.push_compilation_history(
                if report.has_errors() {
                    CompilationState::Error
                } else {
                    CompilationState::Compiling
                },
                rust_i18n::t!("Blueprint.History.StageValidate").to_string(),
                rust_i18n::t!(
                    "Blueprint.History.GraphValidation",
                    summary = report.summary()
                )
                .to_string(),
                None,
            );
            if report.has_errors() {
                panel.compilation_status = CompilationStatus {
                    state: CompilationState::Error,
                    message: rust_i18n::t!(
                        "Blueprint.Status.ValidationFailed",
                        summary = report.summary()
                    )
                    .to_string(),
                    progress: 0.0,
                    is_compiling: false,
                };
                cx.notify();
                return Err(rust_i18n::t!(
                    "Blueprint.History.FixErrors",
                    summary = report.summary()
                )
                .to_string());
            }

            use crate::core::types::CompileMode;
            match &compile_mode {
                CompileMode::DirectRust => {
                    panel.push_compilation_history(
                        CompilationState::Compiling,
                        rust_i18n::t!("Blueprint.History.StageBuild").to_string(),
                        rust_i18n::t!("Blueprint.History.GeneratingRust").to_string(),
                        Some(rust_i18n::t!("Blueprint.History.GeneratingRustSteps").to_string()),
                    );
                    cx.notify();

                    panel.rust_export(cx).map(Build::RustExport)
                }
                CompileMode::BytecodeVm => {
                    panel.push_compilation_history(
                        CompilationState::Compiling,
                        rust_i18n::t!("Blueprint.History.StageBuild").to_string(),
                        rust_i18n::t!("Blueprint.History.CompilingScript").to_string(),
                        Some(rust_i18n::t!("Blueprint.History.CompilingScriptSteps").to_string()),
                    );
                    cx.notify();

                    // The engine script module is what the game runtime runs.
                    panel.compile_input(cx).map(Build::ScriptModule)
                }
            }
        });

        if let Ok(build) = result {
            let compile_result = match build {
                Ok(build) => {
                    let class_dir = build.class_dir();
                    write_in_task(build).await.inspect(|_| {
                        // Published here: the panel may have closed while it
                        // compiled. Placed instances and a running game reload
                        // the class.
                        crate::features::prefabs::publish_class_updated(&class_dir);
                    })
                }
                Err(error) => Err(error),
            };
            match compile_result {
                Ok(maybe_path) => {
                    // Success
                    smol::Timer::after(std::time::Duration::from_millis(500)).await;
                    let _ = panel_entity.update(cx, |panel, cx| {
                        let elapsed_ms = started_at.elapsed().as_millis();

                        use crate::core::types::CompileMode;
                        let detail = match compile_mode {
                            CompileMode::DirectRust => {
                                let output_events = panel
                                    .current_class_path
                                    .as_ref()
                                    .map(|p| {
                                        p.join("events").join("events.rs").display().to_string()
                                    })
                                    .unwrap_or_else(|| "events/events.rs".to_string());
                                let output_mod = panel
                                    .current_class_path
                                    .as_ref()
                                    .map(|p| p.join("events").join("mod.rs").display().to_string())
                                    .unwrap_or_else(|| "events/mod.rs".to_string());
                                rust_i18n::t!(
                                    "Blueprint.History.DurationRust",
                                    ms = elapsed_ms,
                                    events = output_events,
                                    module = output_mod
                                )
                                .to_string()
                            }
                            CompileMode::BytecodeVm => {
                                let out = maybe_path
                                    .map(|p| p.display().to_string())
                                    .unwrap_or_else(|| {
                                        rust_i18n::t!("Blueprint.History.ModuleStore").to_string()
                                    });
                                rust_i18n::t!(
                                    "Blueprint.History.DurationScript",
                                    ms = elapsed_ms,
                                    output = out
                                )
                                .to_string()
                            }
                        };

                        panel.compilation_status = CompilationStatus {
                            state: CompilationState::Success,
                            message: rust_i18n::t!("Blueprint.Status.Success").to_string(),
                            progress: 1.0,
                            is_compiling: false,
                        };
                        panel.push_compilation_history(
                            CompilationState::Success,
                            rust_i18n::t!("Blueprint.History.StageComplete").to_string(),
                            rust_i18n::t!("Blueprint.History.Successful").to_string(),
                            Some(detail),
                        );

                        cx.notify();
                    });
                }
                Err(e) => {
                    // Compilation error
                    let _ = panel_entity.update(cx, |panel, cx| {
                        let elapsed_ms = started_at.elapsed().as_millis();
                        let error_text = e;

                        panel.compilation_status = CompilationStatus {
                            state: CompilationState::Error,
                            message: rust_i18n::t!("Blueprint.Status.Failed", error = error_text)
                                .to_string(),
                            progress: 0.0,
                            is_compiling: false,
                        };

                        panel.push_compilation_history(
                            CompilationState::Error,
                            rust_i18n::t!("Blueprint.History.StageError").to_string(),
                            rust_i18n::t!("Blueprint.History.FailedTitle").to_string(),
                            Some(
                                rust_i18n::t!(
                                    "Blueprint.History.FailedDetail",
                                    ms = elapsed_ms,
                                    error = error_text
                                )
                                .to_string(),
                            ),
                        );

                        cx.notify();
                    });
                }
            }
        } else {
            // Panel entity no longer exists - try to update anyway
            let _ = panel_entity.update(cx, |panel, cx| {
                panel.compilation_status = CompilationStatus {
                    state: CompilationState::Error,
                    message: rust_i18n::t!("Blueprint.Status.PanelClosed").to_string(),
                    progress: 0.0,
                    is_compiling: false,
                };
                panel.push_compilation_history(
                    CompilationState::Error,
                    rust_i18n::t!("Blueprint.History.StageError").to_string(),
                    rust_i18n::t!("Blueprint.History.Aborted").to_string(),
                    Some(rust_i18n::t!("Blueprint.History.AbortedDetail").to_string()),
                );
                cx.notify();
            });
        }

        // Clear status after 3 seconds
        smol::Timer::after(std::time::Duration::from_secs(3)).await;
        let _ = panel_entity.update(cx, |panel, cx| {
            if panel.compilation_status.state != CompilationState::Compiling {
                panel.compilation_status = CompilationStatus::default();
                cx.notify();
            }
        });
    }
}

#[cfg(test)]
mod compile_input_tests {
    use super::{variables_revision, Build, CompileInput, RustExport};

    #[test]
    fn a_rust_export_is_written_on_another_thread_and_keeps_newer_variables() {
        let project = std::env::temp_dir().join(format!("bp_rust_export_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&project);
        std::fs::create_dir_all(project.join("Pulsar")).unwrap();
        let class_path = project.join("Door.class");
        std::fs::create_dir_all(&class_path).unwrap();
        let vars_file = class_path.join("vars_save.json");
        let export = || RustExport {
            input: CompileInput {
                class_path: class_path.clone(),
                variables: Vec::new(),
                graph: Ok(graphy::GraphDescription::new("EventGraph")),
                local_event_defs: Vec::new(),
                project_root: Some(project.clone()),
                blueprint_metadata: Default::default(),
                prefab_asset: Default::default(),
                component_event_metadata: Vec::new(),
            },
            variables: Vec::new(),
            variables_revision: variables_revision(&class_path),
            node_types: vec!["event::on::Ping".to_owned()],
            components: Vec::new(),
            blueprint: None,
        };
        let run = |export: RustExport| {
            std::thread::spawn(move || Build::RustExport(export).write())
                .join()
                .unwrap()
        };

        assert_eq!(run(export()), Ok(None));
        for file in ["events/events.rs", "events/mod.rs", "vars/mod.rs", "mod.rs"] {
            assert!(class_path.join(file).is_file(), "{file}");
        }
        assert_eq!(std::fs::read_to_string(&vars_file).unwrap(), "[]");
        let classes = std::fs::read_to_string(project.join("mod.rs")).unwrap();
        assert!(classes.contains("pub mod Door;"), "{classes}");

        // The variables are saved again between the copy and the write.
        let older = export();
        *crate::features::variables::operations::vars_writes()
            .entry(class_path.clone())
            .or_default() += 1;
        std::fs::write(&vars_file, "newer").unwrap();
        assert_eq!(run(older), Ok(None));
        assert_eq!(std::fs::read_to_string(&vars_file).unwrap(), "newer");
        let _ = std::fs::remove_dir_all(&project);
    }

    #[test]
    fn a_class_compiles_from_what_the_panel_held_on_another_thread() {
        let project = std::env::temp_dir().join(format!("bp_compile_input_{}", std::process::id()));
        std::fs::create_dir_all(project.join("Pulsar")).unwrap();
        let class_path = project.join("Door.class");
        std::fs::create_dir_all(&class_path).unwrap();
        let input = |graph| CompileInput {
            class_path: class_path.clone(),
            variables: Vec::new(),
            graph,
            local_event_defs: Vec::new(),
            project_root: Some(project.clone()),
            blueprint_metadata: Default::default(),
            prefab_asset: Default::default(),
            component_event_metadata: Vec::new(),
        };

        let empty = input(Ok(graphy::GraphDescription::new("EventGraph")));
        let compiled = std::thread::spawn(move || empty.compile()).join().unwrap();
        assert!(compiled.is_ok(), "{:?}", compiled.err());

        let broken = input(Err("no graph".to_owned()));
        assert_eq!(broken.compile().err().as_deref(), Some("no graph"));
        let _ = std::fs::remove_dir_all(&project);
    }
}
