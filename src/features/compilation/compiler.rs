//! Compiler - Compile blueprints to engine script modules or Rust code

use crate::editor::panel::{BlueprintEditorPanel, CompilationHistoryEntry};
use crate::features::compilation::report::{
    CompileFailure, CompileProblem, CompileReport, GraphNames,
};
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

/// What [`BlueprintEditorPanel::compile_for_tool`] answers.
pub(crate) enum CompileAsk {
    Running {
        run: u64,
        result: std::sync::mpsc::Receiver<std::sync::Arc<CompileReport>>,
        /// The run began before this call asked for one: it read the class as
        /// it was then.
        joined: bool,
    },
    Ended(std::sync::Arc<CompileReport>),
    Never,
}

/// A class as its panel holds it, compiled away from the panel: the compile
/// reads the project's traits, assets and other classes' modules, which the UI
/// thread must not wait for.
pub(crate) struct CompileInput {
    class_path: PathBuf,
    variables: Vec<blueprint_compiler::VariableSource>,
    /// The expanded graph of the main tab, or why it cannot be built.
    graph: Result<graphy::GraphDescription, String>,
    /// What turns the ids of `graph` back into the nodes a person knows.
    names: GraphNames,
    local_event_defs: Vec<crate::core::graph::EventDefinition>,
    project_root: Option<PathBuf>,
    blueprint_metadata: graphy_blueprint::BlueprintMetadata,
    prefab_asset: pulsar_class::PrefabAsset,
    component_event_metadata: Vec<plugin_editor_api::ComponentEventMetadata>,
}

impl CompileInput {
    /// Compile the class to an engine script module: the one language-neutral
    /// result both compile targets are built from (see `blueprint_compiler`).
    /// `Err` carries every diagnostic, with its node. Also returns what the module takes from
    /// the assets the class's components name.
    pub(crate) fn compile(
        self,
    ) -> Result<
        (
            pulsar_script_vm::Module,
            crate::features::events::asset_events::ModuleInputs,
        ),
        CompileFailure,
    > {
        let class_path = &self.class_path;
        let class_name = crate::features::class_dirs::class_name_of(class_path)
            .unwrap_or_else(|| "unnamed_blueprint".to_owned());
        let variables = self.variables;
        let mut graph = self.graph?;
        let names = self.names;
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
                    return Err(node_failure(&names, stale));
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
            return Err(node_failure(&names, stale));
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
            let mut lines = Vec::new();
            let mut errors = Vec::new();
            for diagnostic in &diagnostics {
                let mut line = diagnostic.to_string();
                let mut message = diagnostic.message.clone();
                if let Some(why) =
                    plugin_editor_api::pulsar_world_registry::explain_disabled_plugin(&line)
                {
                    line = format!("{line} ({why})");
                    message = format!("{message} ({why})");
                }
                lines.push(names.turn_back(&line));
                errors.push(names.problem(diagnostic.node.as_deref(), &message));
            }
            script_failure(lines, errors)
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
    fn write_script_module(self, done: &mut Written) -> Result<(), CompileFailure> {
        let class_path = self.class_path.clone();
        // The host owns the one-language rule: a class that is another
        // language's (or two) is refused before anything is overwritten.
        pulsar_class::check_owned(&class_path, crate::LANGUAGE_ID)?;
        let files_before = crate::features::class_dirs::files_hash(&class_path);
        let (module, inputs) = self
            .compile()
            .inspect_err(|_| done.module_removed = remove_stale_module(&class_path))?;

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
        done.files = ["language", "source.json"]
            .into_iter()
            .map(|name| out_path.with_file_name(name))
            .filter(|path| engine_fs::virtual_fs::is_file(path))
            .collect();
        done.files.insert(0, out_path);
        Ok(())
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
    fn write(self, done: &mut Written) -> Result<(), CompileFailure> {
        // One export at a time: two would add to `classes/mod.rs` from the
        // same old text and lose one of the declarations.
        static WRITING: Mutex<()> = Mutex::new(());
        let _writing = WRITING.lock().unwrap_or_else(|poison| poison.into_inner());

        let class_path = self.input.class_path.clone();

        // Ensure variables are persisted first
        let saves_variables = variables_revision(&class_path) == self.variables_revision;
        save_variables_unless_saved_since(&class_path, &self.variables, self.variables_revision)?;
        if saves_variables {
            done.files.push(class_path.join("vars_save.json"));
        }
        write_vars_module(&class_path, &self.variables)?;
        done.files.push(class_path.join("vars").join("mod.rs"));

        let events_dir = class_path.join("events");
        engine_fs::virtual_fs::create_dir_all(&events_dir).map_err(|e| {
            rust_i18n::t!("Blueprint.Compile.EventsDirFailed", error = e.to_string()).to_string()
        })?;

        let has_events = self
            .node_types
            .iter()
            .any(|node_type| BlueprintEditorPanel::node_type_is_event(node_type));
        if !has_events {
            return Err(rust_i18n::t!("Blueprint.Compile.NoEvents")
                .to_string()
                .into());
        }

        let blueprint_name = crate::features::class_dirs::class_name_of(&class_path)
            .unwrap_or_else(|| "compiled_blueprint".to_owned());
        let blueprint_name = blueprint_name.as_str();

        // The same module the VM target writes, exported as an Actor class.
        // Classes the exporter cannot represent are refused with a reason
        // rather than exported with behaviour silently missing.
        let generated = self.source(blueprint_name, &mut done.warnings)?;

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
        done.files.push(events_file);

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
        done.files.push(mod_path);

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
        done.files.push(class_mod);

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
                done.files.push(classes_mod);
            }
        }

        tracing::info!("Compiled blueprint events to {}", events_dir.display());
        Ok(())
    }

    /// The class's script module, exported as an `Actor` (see
    /// `pulsar_script_codegen`).
    fn source(
        self,
        blueprint_name: &str,
        warnings: &mut Vec<CompileProblem>,
    ) -> Result<String, CompileFailure> {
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
                warnings.push(CompileProblem {
                    message: format!("trait {}: {}", issue.trait_name, issue.message),
                    at: None,
                });
            }
            let errors: Vec<_> = issues
                .iter()
                .filter(|issue| issue.severity == pulsar_traits::conformance::Severity::Error)
                .cloned()
                .collect();
            if !errors.is_empty() {
                return Err(CompileFailure {
                    message: rust_i18n::t!(
                        "Blueprint.Error.TraitsUnmet",
                        list = pulsar_traits::conformance::format_issues(&errors)
                    )
                    .into_owned(),
                    errors: errors
                        .iter()
                        .map(|issue| CompileProblem {
                            message: format!("trait {}: {}", issue.trait_name, issue.message),
                            at: None,
                        })
                        .collect(),
                });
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
    /// A script compile whose graph the validation stage refused.
    Refused {
        class_dir: PathBuf,
        failure: CompileFailure,
    },
}

impl Build {
    fn class_dir(&self) -> PathBuf {
        match self {
            Self::ScriptModule(input) => input.class_path.clone(),
            Self::RustExport(export) => export.input.class_path.clone(),
            Self::Refused { class_dir, .. } => class_dir.clone(),
        }
    }

    /// Compile and write the result. Reads and writes files: run it in a task.
    fn write(self) -> Written {
        let mut done = Written::default();
        let result = match self {
            Self::ScriptModule(input) => input.write_script_module(&mut done),
            Self::RustExport(export) => export.write(&mut done),
            Self::Refused { class_dir, failure } => {
                // Another language's module is not this one's to remove.
                if pulsar_class::check_owned(&class_dir, crate::LANGUAGE_ID).is_ok() {
                    done.module_removed = remove_stale_module(&class_dir);
                }
                Err(failure)
            }
        };
        done.failure = result.err();
        done
    }
}

/// What a [`Build`] did.
#[derive(Default)]
struct Written {
    failure: Option<CompileFailure>,
    /// As [`CompileReport::files`]; the script module first.
    files: Vec<PathBuf>,
    warnings: Vec<CompileProblem>,
    module_removed: bool,
}

/// Never leave a module from an older graph behind. Whether there was one.
fn remove_stale_module(class_dir: &std::path::Path) -> bool {
    let had = crate::features::class_dirs::has_module(class_dir);
    crate::features::class_dirs::remove_module(class_dir);
    had
}

/// A failure whose diagnostics each name a graph node.
fn node_failure(names: &GraphNames, stale: Vec<(String, String)>) -> CompileFailure {
    let lines = stale
        .iter()
        .map(|(node, message)| names.turn_back(&format!("{node}: {message}")))
        .collect();
    let errors = stale
        .iter()
        .map(|(node, message)| names.problem(Some(node), message))
        .collect();
    script_failure(lines, errors)
}

fn script_failure(lines: Vec<String>, errors: Vec<CompileProblem>) -> CompileFailure {
    CompileFailure {
        message: rust_i18n::t!("Blueprint.Compile.ScriptFailed", errors = lines.join("\n"))
            .to_string(),
        errors,
    }
}

/// [`Build::write`] in a task, waited for.
async fn write_in_task(build: Build) -> Result<Written, String> {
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
    result.recv().await.map_err(|error| error.to_string())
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

    /// The nodes of the class's graphs by the ids they compile under. A graph
    /// that cannot be read has none: the compile then says why.
    pub(crate) fn graph_names(&self, cx: &App) -> GraphNames {
        let (Ok(main), Ok(library)) =
            (self.main_authored_graph(cx), self.collect_macro_library(cx))
        else {
            return GraphNames::default();
        };
        let titles = self
            .library_manager
            .get_all_subgraphs()
            .into_iter()
            .chain(&self.subgraphs)
            .map(|subgraph| (subgraph.id.clone(), subgraph.name.clone()))
            .collect();
        GraphNames::of(&main, &library, &titles)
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
            names: self.graph_names(cx),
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

    /// The toolbar's Compile for `blueprint_compile`: join the run in
    /// progress, or start one. With `start` false, start none and hand over
    /// the latest run.
    pub(crate) fn compile_for_tool(
        &mut self,
        start: bool,
        cx: &mut Context<Self>,
    ) -> Result<CompileAsk, String> {
        if let Some(error) = self.load_error.as_deref() {
            return Err(error.to_owned());
        }
        let joined = start && self.compiles.running();
        if start {
            self.start_compilation(cx);
        }
        Ok(if self.compiles.running() {
            CompileAsk::Running {
                run: self.compiles.run(),
                result: self.compiles.wait(),
                joined,
            }
        } else {
            match self.compiles.last() {
                Some(report) => CompileAsk::Ended(report),
                None => CompileAsk::Never,
            }
        })
    }

    /// A run ended: the Problems panel and whoever waits get what it found.
    fn finish_compile(&mut self, report: CompileReport) {
        self.compile_findings
            .publish(&report, self.current_class_path.as_deref());
        self.compiles.finish(report);
    }

    /// Start compilation (called from toolbar)
    pub fn start_compilation(&mut self, cx: &mut Context<Self>) {
        // Two builds of one class would write its module in either order.
        if self.compilation_status.is_compiling || self.compiles.running() {
            return;
        }
        // Before the task runs: a second start must already see this one.
        self.compiles.begin();
        self.compilation_status.is_compiling = true;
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

        let mut unsaved_changes = false;

        // Set compiling state
        let result = panel_entity.update(cx, |panel, cx| {
            unsaved_changes = panel.has_unsaved_changes(cx);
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
            let mut report = panel.run_validation_stage(validation_target, cx);
            let names = panel.graph_names(cx);
            let errors: Vec<CompileProblem> = report
                .diagnostics
                .iter()
                .map(|message| names.problem(None, message))
                .collect();
            report.diagnostics = errors.iter().map(|error| error.message.clone()).collect();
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
                let failure = CompileFailure {
                    message: rust_i18n::t!(
                        "Blueprint.History.FixErrors",
                        summary = report.summary()
                    )
                    .to_string(),
                    errors,
                };
                // The module is removed away from this thread.
                return match (&compile_mode, &panel.current_class_path) {
                    (CompileMode::BytecodeVm, Some(class_dir)) => Ok(Build::Refused {
                        class_dir: class_dir.clone(),
                        failure,
                    }),
                    _ => Err(failure),
                };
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

                    panel
                        .rust_export(cx)
                        .map(Build::RustExport)
                        .map_err(CompileFailure::from)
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
                    panel
                        .compile_input(cx)
                        .map(Build::ScriptModule)
                        .map_err(CompileFailure::from)
                }
            }
        });

        if let Ok(build) = result {
            let done = match build {
                Ok(build) => {
                    let class_dir = build.class_dir();
                    match write_in_task(build).await {
                        Ok(done) => {
                            if done.failure.is_none() {
                                // Published here: the panel may have closed
                                // while it compiled. Placed instances and a
                                // running game reload the class.
                                crate::features::prefabs::publish_class_updated(&class_dir);
                            }
                            done
                        }
                        Err(error) => Written {
                            failure: Some(error.into()),
                            ..Written::default()
                        },
                    }
                }
                Err(failure) => Written {
                    failure: Some(failure),
                    ..Written::default()
                },
            };
            let report = CompileReport {
                run: 0,
                target: compile_mode.clone(),
                compiled: done.failure.is_none(),
                errors: Vec::new(),
                warnings: done.warnings,
                files: done.files.clone(),
                module_removed: done.module_removed,
                unsaved_changes,
            };
            let compile_result = match done.failure {
                None => Ok(done.files.into_iter().next()),
                Some(failure) => Err(failure),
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

                        panel.finish_compile(report);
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
                Err(failure) => {
                    // Compilation error
                    let _ = panel_entity.update(cx, |panel, cx| {
                        let elapsed_ms = started_at.elapsed().as_millis();
                        let error_text = failure.message;
                        panel.finish_compile(CompileReport {
                            errors: failure.errors,
                            ..report
                        });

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
    use super::{
        variables_revision, Build, CompileAsk, CompileFailure, CompileInput, GraphNames, RustExport,
    };
    use crate::editor::panel::BlueprintEditorPanel;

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
                names: Default::default(),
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
            let done = std::thread::spawn(move || Build::RustExport(export).write())
                .join()
                .unwrap();
            assert!(done.failure.is_none(), "{:?}", done.failure);
            done.files
        };

        // A failed export has written the variables already.
        let mut without_events = export();
        without_events.node_types.clear();
        let done = Build::RustExport(without_events).write();
        assert!(done.failure.is_some());
        assert!(done.files.contains(&class_path.join("vars").join("mod.rs")));
        assert!(!class_path.join("events").join("events.rs").exists());

        let written = run(export());
        for file in ["vars_save.json", "events/events.rs", "mod.rs"] {
            assert!(written.contains(&class_path.join(file)), "{written:?}");
        }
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
        assert!(!run(older).contains(&vars_file));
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
            names: Default::default(),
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
        assert_eq!(
            broken.compile().err().map(|failure| failure.message),
            Some("no graph".to_owned())
        );
        let _ = std::fs::remove_dir_all(&project);
    }

    /// An authored graph of `(id, node type)` nodes, each with one execution
    /// pin in and one out, and the execution wires between them.
    fn authored(
        nodes: &[(&str, &str)],
        wires: &[(&str, &str)],
    ) -> graphy_blueprint::GraphDescription {
        let pin = |pin_type: &str| {
            serde_json::json!([{"id": "exec", "name": "exec", "pin_type": pin_type,
                                "data_type": "Execution", "connected_to": []}])
        };
        let nodes: serde_json::Map<String, serde_json::Value> = nodes
            .iter()
            .map(|(id, node_type)| {
                let node = serde_json::json!({
                    "id": id, "node_type": node_type, "position": {"x": 0.0, "y": 0.0},
                    "inputs": pin("Input"), "outputs": pin("Output"), "properties": {}
                });
                ((*id).to_owned(), node)
            })
            .collect();
        let connections: Vec<serde_json::Value> = wires
            .iter()
            .map(|(from, to)| {
                serde_json::json!({
                    "id": format!("{from}-{to}"), "source_node": from, "source_pin": "exec",
                    "target_node": to, "target_pin": "exec", "connection_type": "Execution"
                })
            })
            .collect();
        serde_json::from_value(serde_json::json!({
            "nodes": nodes, "connections": connections, "comments": [],
            "metadata": {"name": "EventGraph", "description": "", "version": "1.0.0",
                         "created_at": "", "modified_at": ""}
        }))
        .unwrap()
    }

    /// Compile `main`, whose calls of the macro `m1` (named "Open") expand to
    /// `body`, as the panel would hand it over.
    fn compile(
        main: graphy_blueprint::GraphDescription,
        body: graphy_blueprint::GraphDescription,
    ) -> Result<(), CompileFailure> {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let project = std::env::temp_dir().join(format!(
            "bp_compile_report_{}_{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir_all(project.join("Pulsar")).unwrap();
        let class_path = project.join("Door.class");
        std::fs::create_dir_all(&class_path).unwrap();
        let library = std::collections::HashMap::from([("m1".to_owned(), body)]);
        let titles = std::collections::HashMap::from([("m1".to_owned(), "Open".to_owned())]);
        let input = CompileInput {
            class_path,
            variables: Vec::new(),
            graph: blueprint_compiler::authored::expand_graph(&main, library.clone()),
            names: GraphNames::of(&main, &library, &titles),
            local_event_defs: Vec::new(),
            project_root: Some(project.clone()),
            blueprint_metadata: Default::default(),
            prefab_asset: Default::default(),
            component_event_metadata: Vec::new(),
        };
        let compiled = std::thread::spawn(move || input.compile().map(|_| ()))
            .join()
            .unwrap();
        let _ = std::fs::remove_dir_all(&project);
        compiled
    }

    #[test]
    fn a_class_with_a_macro_compiles() {
        let main = authored(
            &[("begin", "begin_play"), ("call", "macro:m1")],
            &[("begin", "call")],
        );
        let compiled = compile(main, authored(&[("in", "macro_entry")], &[]));
        assert!(compiled.is_ok(), "{:?}", compiled.err());
    }

    #[test]
    fn an_error_in_the_main_graph_names_its_node() {
        let main = authored(
            &[("begin", "begin_play"), ("bad", "no_such_node")],
            &[("begin", "bad")],
        );
        let failure = compile(main, authored(&[], &[])).expect_err("compiled");
        let at = failure.errors[0].at.as_ref().expect("a node");
        assert_eq!((at.node.as_str(), &at.graph), ("bad", &None));
        assert!(
            failure.message.contains("no_such_node"),
            "{}",
            failure.message
        );
    }

    #[test]
    fn an_error_inside_a_macro_names_the_macro_and_the_node() {
        let main = authored(
            &[("begin", "begin_play"), ("call", "macro:m1")],
            &[("begin", "call")],
        );
        let body = authored(
            &[("in", "macro_entry"), ("bad", "no_such_node")],
            &[("in", "bad")],
        );
        let failure = compile(main, body).expect_err("compiled");
        let at = failure.errors[0].at.as_ref().expect("a node");
        assert_eq!(at.node, "bad");
        assert_eq!(at.graph, Some(("m1".to_owned(), "Open".to_owned())));
        assert_eq!(at.calls, ["call"]);
        assert!(
            !failure.message.contains("call__bad"),
            "{}",
            failure.message
        );
    }

    #[gpui::test]
    fn a_second_call_while_one_runs_starts_no_other(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext as _;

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
        cx.run_until_parked();

        let ask = |panel: &mut BlueprintEditorPanel,
                   start: bool,
                   cx: &mut gpui::Context<BlueprintEditorPanel>| {
            panel.compile_for_tool(start, cx).unwrap()
        };
        let (first, second) =
            panel.update(cx, |panel, cx| (ask(panel, true, cx), ask(panel, true, cx)));
        let (
            CompileAsk::Running {
                run: 1,
                result: first,
                joined: false,
            },
            CompileAsk::Running {
                run: 1,
                result: second,
                joined: true,
            },
        ) = (first, second)
        else {
            panic!("the second call did not join the first run");
        };
        // The panel names no class, so the run ends at once, with a failure.
        cx.run_until_parked();
        for result in [first, second] {
            let report = result.try_recv().expect("the run ended");
            assert!(!report.compiled && !report.errors.is_empty());
        }
        let last = panel.update(cx, |panel, cx| ask(panel, false, cx));
        assert!(matches!(last, CompileAsk::Ended(report) if report.run == 1));
    }

    /// Compile through the panel and wait for the report.
    fn compiled(
        panel: &gpui::Entity<BlueprintEditorPanel>,
        cx: &mut gpui::VisualTestContext,
    ) -> std::sync::Arc<super::CompileReport> {
        let CompileAsk::Running { result, .. } =
            panel.update(cx, |panel, cx| panel.compile_for_tool(true, cx).unwrap())
        else {
            panic!("no run");
        };
        for _ in 0..1000 {
            cx.run_until_parked();
            if let Ok(report) = result.try_recv() {
                return report;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("the compile never ended");
    }

    #[gpui::test]
    fn a_failed_compile_removes_the_module_and_is_listed(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext as _;

        cx.executor().allow_parking();
        cx.update(|cx| {
            ui::init(cx);
            ui::themes::init(cx);
        });
        let project = std::env::temp_dir().join(format!("bp_compile_panel_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&project);
        std::fs::create_dir_all(project.join("Pulsar")).unwrap();
        let class_path = project.join("Door.class");
        std::fs::create_dir_all(&class_path).unwrap();
        let mut asset = crate::io::formats::BlueprintAsset::new();
        asset.main_graph = authored(&[("begin", "begin_play")], &[]);
        std::fs::write(
            class_path.join("graph_save.json"),
            crate::io::save_load::serialize_blueprint_asset(&asset).unwrap(),
        )
        .unwrap();

        let mut panel = None;
        let (_, cx) = cx.add_window_view(|window, cx| {
            let editor = cx.new(|cx| {
                BlueprintEditorPanel::new_with_path(class_path.clone(), window, cx).unwrap()
            });
            editor.update(cx, |panel, cx| panel.initialize_workspace(window, cx));
            panel = Some(editor.clone());
            ui::Root::new(editor.into(), window, cx)
        });
        let panel = panel.unwrap();
        for _ in 0..1000 {
            cx.run_until_parked();
            if !panel.read_with(cx, |panel, _| panel.file_loading) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panel.update(cx, |panel, _| {
            panel.compile_mode = crate::core::types::CompileMode::BytecodeVm;
        });
        // By the class's folder: another test's panel may have the same source name.
        let listed = || {
            let dir = class_path.display().to_string();
            pulsar_findings::snapshot()
                .values()
                .flat_map(|findings| findings.iter())
                .any(|finding| finding.key.starts_with(&dir))
        };

        let report = compiled(&panel, cx);
        assert!(report.compiled, "{:?}", report.errors);
        assert!(!report.files.is_empty() && !report.module_removed);
        assert!(!report.unsaved_changes);
        assert!(crate::features::class_dirs::has_module(&class_path));
        assert!(!listed());

        let broken = authored(
            &[("begin", "begin_play"), ("bad", "no_such_node")],
            &[("begin", "bad")],
        );
        panel.update(cx, |panel, cx| {
            let canvas = panel.main_canvas().unwrap().clone();
            let mut graph = canvas.read(cx).graph(cx).clone();
            let broken = blueprint_compiler::authored::expand_graph(
                &broken,
                std::collections::HashMap::new(),
            )
            .unwrap();
            graph.nodes = broken.nodes;
            graph.connections = broken.connections;
            canvas
                .update(cx, |canvas, cx| canvas.replace_graph("test", &graph, cx))
                .unwrap();
        });
        cx.run_until_parked();

        let report = compiled(&panel, cx);
        assert!(!report.compiled && report.module_removed, "{report:?}");
        assert!(report.unsaved_changes);
        assert!(!crate::features::class_dirs::has_module(&class_path));
        assert!(listed());
        let _ = std::fs::remove_dir_all(&project);
    }
}
