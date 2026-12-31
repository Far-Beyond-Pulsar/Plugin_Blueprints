//! Graph validation stage (#656): bad graphs never reach codegen.
//!
//! Runs the same UI→Graphy conversion and macro expansion codegen uses, then
//! exercises Graphy's data-flow resolver so broken connections, dangling pins
//! and unresolvable node types surface as diagnostics *before* any artifact
//! is produced.

use std::collections::HashSet;
use std::path::Path;

/// Validate every saved class graph under `root` (the project directory).
///
/// Returns `Ok(())` when no class files exist or all of them compile cleanly;
/// returns `Err(summary)` listing each failing class otherwise. Used by PiE's
/// build preflight so bad graphs stop Play before the project dylib builds.
///
/// The game it guards runs the stored modules, so a class that compiles and
/// whose module is missing or stale (its graph changed since, or an action it
/// listens to was renamed or retyped: `class_dirs::module_is_current`) has the
/// new module stored.
pub fn validate_project_classes(root: &Path) -> Result<(), String> {
    validate_project_classes_with_component_events(root, &[])
}

/// Validate saved classes against the host-owned component event catalog.
/// Headless validation receives this snapshot explicitly so it works when the
/// Blueprint language runs from a dynamic plugin.
pub fn validate_project_classes_with_component_events(
    root: &Path,
    component_events: &[plugin_editor_api::ComponentEventMetadata],
) -> Result<(), String> {
    let mut class_files = HashSet::new();
    // Current Blueprint class assets are named graph_save.json, not
    // `.blueprint`. Reuse the class discovery rules used by compilation so
    // preflight examines the same class directories as the build path.
    for class_dir in project_class_dirs(root) {
        class_files.insert(class_dir.join("graph_save.json"));
    }
    let classes = class_files.clone();
    // Also support callers that pass a class directory directly.
    let direct_graph = root.join("graph_save.json");
    if engine_fs::virtual_fs::is_file(&direct_graph) {
        class_files.insert(direct_graph);
    }

    // Retain scanning legacy standalone `.blueprint` assets.
    let classes_dir = root.join("src").join("classes");
    let scan_root = if engine_fs::virtual_fs::is_dir(&classes_dir) {
        classes_dir.as_path()
    } else {
        root
    };
    let mut legacy_files = Vec::new();
    collect_blueprint_files(scan_root, &mut legacy_files);
    class_files.extend(legacy_files);

    if class_files.is_empty() {
        return Ok(());
    }

    let mut class_files: Vec<_> = class_files.into_iter().collect();
    class_files.sort();
    let mut failures: Vec<String> = Vec::new();
    // Declared traits are part of the contract Play builds against: a
    // Blueprint missing a method of a trait it declares fails here, before the
    // project builds. Without a readable index there is nothing to check.
    let trait_index = crate::features::traits::events::project_traits(root);

    for path in class_files {
        let problem = engine_fs::virtual_fs::read_to_string(&path)
            .map_err(|e| format!("failed to read file: {e}"))
            .and_then(|content| {
                let content = crate::io::formats::strip_header_comments(&content);
                match crate::io::formats::deserialize_blueprint(&content) {
                    Ok(asset) => Ok(asset),
                    Err(current_error) => {
                        crate::io::legacy::try_parse_legacy_format(&content)
                            .map(|main_graph| crate::io::formats::BlueprintAsset {
                                format_version: crate::io::formats::current_format_version(),
                                main_graph,
                                subgraphs: Vec::new(),
                                local_events: Vec::new(),
                                variables: Vec::new(),
                                editor_state: None,
                                blueprint_metadata: Default::default(),
                            })
                            .map_err(|legacy_error| {
                                format!(
                                    "failed to parse blueprint asset ({current_error}); legacy parse also failed ({legacy_error})"
                                )
                            })
                    }
                }
            })
            .and_then(|asset| {
                let compiled = compile_asset(
                    &asset,
                    path.parent(),
                    crate::features::compilation::compiler::script_natives(),
                    component_events,
                    trait_index.as_ref(),
                );
                let mut problems: Vec<String> =
                    compiled.problems.into_iter().map(|(_, message)| message).collect();
                if let (Some(index), Ok(value)) = (&trait_index, serde_json::to_value(&asset)) {
                    problems.extend(
                        crate::features::traits::source::check_blueprint(index.db(), &value)
                            .into_iter()
                            .filter(|issue| {
                                issue.severity == pulsar_traits::conformance::Severity::Error
                            })
                            .map(|issue| format!("trait {}: {}", issue.trait_name, issue.message)),
                    );
                }
                if !problems.is_empty() {
                    return Err(problems.join("\n    "));
                }
                match (path.parent(), compiled.module) {
                    (Some(dir), Some(module))
                        if classes.contains(&path)
                            && !crate::features::class_dirs::module_is_current(
                                dir,
                                &compiled.inputs,
                            ) =>
                    {
                        tracing::info!(class = %dir.display(), "stale Blueprint module recompiled");
                        store_compiled(dir, &module, &compiled.inputs)
                    }
                    _ => Ok(()),
                }
            });

        if let Err(problem) = problem {
            failures.push(format!("  {}:\n    {}", path.display(), problem));
        }
    }

    if failures.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "{} class(es) failed validation:\n{}",
            failures.len(),
            failures.join("\n")
        ))
    }
}

fn collect_blueprint_files(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    let Ok(entries) = engine_fs::virtual_fs::list_dir(dir) else {
        return;
    };
    for entry in entries {
        let path = dir.join(&entry.name);
        if entry.is_dir {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if matches!(name, "target" | ".build" | "node_modules") {
                continue;
            }
            collect_blueprint_files(&path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("blueprint") {
            out.push(path);
        }
    }
}

/// Which compile pipeline a validation pass is guarding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValidationTarget {
    DirectRust,
    BytecodeVm,
}

impl ValidationTarget {
    pub fn label(self) -> &'static str {
        match self {
            ValidationTarget::DirectRust => "DirectRust",
            ValidationTarget::BytecodeVm => "BytecodeVm",
        }
    }
}

/// Result of one validation pass over the panel's current graph.
#[derive(Debug, Clone, Default)]
pub struct ValidationReport {
    pub target: Option<ValidationTarget>,
    /// Human-readable problems; empty means the graph is clean.
    pub diagnostics: Vec<String>,
}

impl ValidationReport {
    pub fn has_errors(&self) -> bool {
        !self.diagnostics.is_empty()
    }

    pub fn summary(&self) -> String {
        if self.diagnostics.is_empty() {
            rust_i18n::t!("Blueprint.Validation.Passed").to_string()
        } else if self.diagnostics.len() == 1 {
            rust_i18n::t!("Blueprint.Validation.OneError").to_string()
        } else {
            rust_i18n::t!(
                "Blueprint.Validation.Errors",
                count = self.diagnostics.len()
            )
            .to_string()
        }
    }

    pub(crate) fn push(&mut self, message: String) {
        self.diagnostics.push(message);
    }

    pub(crate) fn merge(&mut self, other: Vec<String>) {
        self.diagnostics.extend(other);
    }
}

/// Structural diagnostics for a UI-level graph description.
pub(crate) fn check_ui_graph_diagnostics(
    graph: &graphy_blueprint::GraphDescription,
) -> Vec<String> {
    let mut report = ValidationReport::default();
    check_ui_graph(graph, &mut report);
    report.diagnostics
}

/// Structural checks on the raw UI graph — the checks conversion silently
/// skips (dangling endpoints) are reported loudly here instead.
fn check_ui_graph(graph: &graphy_blueprint::GraphDescription, report: &mut ValidationReport) {
    for (id, node) in &graph.nodes {
        if node.node_type.trim().is_empty() {
            report.push(format!(
                "node `{id}` has an empty node type and will compile to nothing"
            ));
        }
    }

    for conn in &graph.connections {
        let Some(source) = graph.nodes.get(&conn.source_node) else {
            report.push(format!(
                "connection {}:{} → {}:{} references missing source node",
                conn.source_node, conn.source_pin, conn.target_node, conn.target_pin
            ));
            continue;
        };
        let Some(target) = graph.nodes.get(&conn.target_node) else {
            report.push(format!(
                "connection {}:{} → {}:{} references missing target node",
                conn.source_node, conn.source_pin, conn.target_node, conn.target_pin
            ));
            continue;
        };
        if !source.outputs.iter().any(|p| p.id == conn.source_pin) {
            report.push(format!(
                "connection {}:{} → {}:{} references missing output pin on source",
                conn.source_node, conn.source_pin, conn.target_node, conn.target_pin
            ));
        }
        if !target.inputs.iter().any(|p| p.id == conn.target_pin) {
            report.push(format!(
                "connection {}:{} → {}:{} references missing input pin on target",
                conn.source_node, conn.source_pin, conn.target_node, conn.target_pin
            ));
        }
    }
}

/// Validate an already-converted + expanded Graphy graph with the same
/// data-flow analysis codegen runs. Errors here are hard failures that
/// would otherwise abort compilation mid-codegen.
fn check_graphy_graph(graph: &graphy::GraphDescription, report: &mut ValidationReport) {
    let metadata_provider = crate::std_nodes::StdNodeProvider::new();
    match graphy::DataResolver::build(graph, &metadata_provider) {
        Ok(_) => {}
        Err(e) => report.push(format!("data flow analysis failed: {e}")),
    }
    let _ = graphy::ExecutionRouting::build_from_graph(graph);
}

/// What compiling one saved class produced.
pub(crate) struct AssetCompile {
    /// The module, when the class compiled with no problem at all.
    pub module: Option<pulsar_script_vm::Module>,
    /// Every problem, as `(graph node, message)`.
    pub problems: Vec<(Option<String>, String)>,
    /// What the module takes from the assets the class's components name.
    pub inputs: crate::features::events::asset_events::ModuleInputs,
}

/// Compile a saved class the way Play runs it: structural checks, the
/// UI -> Graphy conversion, local macro expansion, data-flow analysis and the
/// script module compile against `natives`. No GPUI state is involved.
/// `traits` is the project's, for the trait events the class declares.
pub(crate) fn compile_asset(
    asset: &crate::io::formats::BlueprintAsset,
    class_dir: Option<&std::path::Path>,
    natives: &pulsar_script_vm::NativeRegistry,
    component_events: &[plugin_editor_api::ComponentEventMetadata],
    traits: Option<&pulsar_traits::TraitIndex>,
) -> AssetCompile {
    let mut report = ValidationReport::default();
    check_ui_graph(&asset.main_graph, &mut report);

    let mut graph = match blueprint_compiler::authored::expand_graph(
        &asset.main_graph,
        asset
            .subgraphs
            .iter()
            .map(|m| (m.id.clone(), m.graph.clone())),
    ) {
        Ok(graph) => graph,
        Err(error) => {
            report.push(error);
            return AssetCompile {
                module: None,
                problems: report.diagnostics.into_iter().map(|m| (None, m)).collect(),
                inputs: Default::default(),
            };
        }
    };
    // As the editor's own compile does: a family node's saved snapshot is
    // brought in line with the live catalog, so a renamed or retyped action
    // compiles as it is now and not as it was when the graph was saved.
    let asset_events = crate::features::events::asset_events::of_class(class_dir);
    crate::features::events::asset_events::reconcile_family_nodes(
        &mut graph,
        &crate::features::events::asset_events::families(&asset_events),
    );
    check_graphy_graph(&graph, &mut report);
    let mut problems: Vec<(Option<String>, String)> =
        report.diagnostics.into_iter().map(|m| (None, m)).collect();

    // Compile exactly what Play will run.
    let variables: Vec<blueprint_compiler::VariableSource> = asset
        .variables
        .iter()
        .map(|v| blueprint_compiler::VariableSource {
            id: Some(v.id.clone()),
            name: v.name.clone(),
            type_name: v.data_type.to_string(),
            default: v
                .default_value
                .as_deref()
                .map(crate::features::compilation::compiler::property_value_from_raw),
            replicate: crate::features::compilation::compiler::replicate_to(v.replicated),
            on_change: v.on_change.clone(),
            dont_save: v.dont_save,
        })
        .collect();
    let class_name = class_dir
        .and_then(crate::features::class_dirs::class_name_of)
        .unwrap_or_else(|| "validation".to_owned());
    let mut events: Vec<blueprint_compiler::EventSource> = asset
        .local_events
        .iter()
        .map(|e| blueprint_compiler::EventSource {
            uid: e.uid.clone(),
            name: e.name.clone(),
            fields: e
                .fields
                .iter()
                .map(|f| (f.name.clone(), f.type_name.clone()))
                .collect(),
            runs_on: crate::features::compilation::compiler::runs_on(e.runs_on),
            unreliable: e.unreliable,
        })
        .collect();
    // Trait events a Blueprint declares are part of what it compiles with.
    if let Some(index) = traits {
        let local: Vec<&str> = asset.local_events.iter().map(|e| e.name.as_str()).collect();
        events.extend(crate::features::traits::events::declared_event_sources(
            &asset.blueprint_metadata,
            index,
            &local,
        ));
    }
    if let Some(index) = traits {
        for (node, message) in crate::features::traits::events::check_trait_calls(&graph, index) {
            problems.push((Some(node), format!("compile: {message}")));
        }
    }
    for (node, message) in
        crate::features::events::asset_events::check_asset_calls(&graph, &asset_events, natives)
    {
        problems.push((Some(node), format!("compile: {message}")));
    }
    let known_events =
        crate::features::events::engine_events::known_event_signatures_with_components_and_assets(
            class_dir,
            component_events,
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
    let project_root = class_dir.and_then(crate::features::class_dirs::project_root_of);
    let mut used_types = String::new();
    let module =
        match crate::features::types::compile_class(&source, natives, project_root.as_deref()) {
            Ok((module, used)) => {
                used_types = used;
                Some(module)
            }
            Err(diagnostics) => {
                for diagnostic in diagnostics {
                    let mut line = format!("compile: {diagnostic}");
                    if let Some(why) =
                        plugin_editor_api::pulsar_world_registry::explain_disabled_plugin(&line)
                    {
                        line = format!("{line} ({why})");
                    }
                    problems.push((diagnostic.node.clone(), line));
                }
                None
            }
        };
    let mut inputs = crate::features::events::asset_events::module_inputs(&asset_events, &graph);
    inputs.declared.push_str(&used_types);
    AssetCompile {
        module: module.filter(|_| problems.is_empty()),
        problems,
        inputs,
    }
}

/// The class directories of the project holding a saved graph that are this
/// language's alone (a class that is two languages' is the host's problem
/// to report: `pulsar_class::class_problems`), sorted.
pub fn project_class_dirs(root: &Path) -> Vec<std::path::PathBuf> {
    crate::features::class_dirs::project_class_dirs(root)
        .into_iter()
        .filter(|dir| pulsar_class::is_owned_by(dir, crate::LANGUAGE_ID))
        .collect()
}

const GRAPH_FILE: &str = blueprint_compiler::GRAPH_FILE;

/// Compile one class directory's saved graph and store its module in the
/// project's module store (`pulsar_class::modules`; the class folder is
/// never written, so a read-only class compiles too). On failure no module
/// is left behind (a stale one would run old code).
fn compile_class_dir(
    dir: &Path,
    natives: &pulsar_script_vm::NativeRegistry,
    component_events: &[plugin_editor_api::ComponentEventMetadata],
    traits: Option<&pulsar_traits::TraitIndex>,
) -> Result<(), Vec<plugin_editor_api::CompileDiagnostic>> {
    use plugin_editor_api::CompileDiagnostic;
    let class = crate::features::class_dirs::class_name_of(dir);
    let graph_file = dir.join(GRAPH_FILE);
    let fail = |message: String| {
        crate::features::class_dirs::remove_module(dir);
        vec![CompileDiagnostic::error(
            class.clone(),
            Some(graph_file.clone()),
            message,
        )]
    };
    let text = engine_fs::virtual_fs::read_to_string(&graph_file)
        .map_err(|e| fail(format!("failed to read: {e}")))?;
    let asset = crate::io::formats::deserialize_blueprint(
        &crate::io::formats::strip_header_comments(&text),
    )
    .map_err(|e| fail(format!("failed to parse blueprint asset: {e}")))?;
    let compiled = compile_asset(&asset, Some(dir), natives, component_events, traits);
    let Some(module) = compiled.module else {
        crate::features::class_dirs::remove_module(dir);
        return Err(compiled
            .problems
            .into_iter()
            .map(|(node, message)| CompileDiagnostic {
                location: node.map(|n| format!("node {n}")),
                ..CompileDiagnostic::error(class.clone(), Some(graph_file.clone()), message)
            })
            .collect());
    };
    store_compiled(dir, &module, &compiled.inputs).map_err(fail)
}

/// Store a class's compiled module in its project's module store, and record
/// the assets it depends on.
fn store_compiled(
    dir: &Path,
    module: &pulsar_script_vm::Module,
    inputs: &crate::features::events::asset_events::ModuleInputs,
) -> Result<(), String> {
    let json = module
        .to_json()
        .map_err(|e| format!("failed to serialise module: {e}"))?;
    crate::features::class_dirs::store_module(dir, json.as_bytes(), inputs)?;
    crate::features::events::asset_events::record_dependencies(dir, &inputs.assets);
    Ok(())
}

/// Compile every Blueprint class of the project at `root` headlessly
/// (#879): each class's `graph_save.json` to its module in the project's
/// module store, linking native calls against `natives`.
///
/// Classes may handle each other's events, which they learn from their
/// siblings' compiled modules; a class that fails because a sibling was
/// not compiled yet is retried after the others, for as long as a round
/// makes progress. Returns the problems of the classes that still fail.
pub fn compile_project_classes(
    root: &Path,
    natives: &pulsar_script_vm::NativeRegistry,
) -> Vec<plugin_editor_api::CompileDiagnostic> {
    compile_project_classes_with_component_events(root, natives, &[])
}

/// Compile each class with the component event catalog supplied by the host.
pub fn compile_project_classes_with_component_events(
    root: &Path,
    natives: &pulsar_script_vm::NativeRegistry,
    component_events: &[plugin_editor_api::ComponentEventMetadata],
) -> Vec<plugin_editor_api::CompileDiagnostic> {
    let mut pending = project_class_dirs(root);
    let traits = crate::features::traits::events::project_traits(root);
    let mut failures = Vec::new();
    while !pending.is_empty() {
        failures.clear();
        let mut failed = Vec::new();
        for dir in &pending {
            match compile_class_dir(dir, natives, component_events, traits.as_ref()) {
                Ok(()) => tracing::info!(class = %dir.display(), "Blueprint class compiled"),
                Err(problems) => {
                    failures.extend(problems);
                    failed.push(dir.clone());
                }
            }
        }
        if failed.len() == pending.len() {
            break;
        }
        pending = failed;
    }
    failures
}
