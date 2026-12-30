//! The picker entries that depend on the open asset: local macros, custom
//! event dispatch, and the engine and component events. The base node
//! catalogue is the profile's; these are published into its `ProfileData` by
//! [`BlueprintEditorPanel::refresh_catalog`] whenever they may have changed.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use gpui::App;
use graphy::DataType;
use graphy_gpui::CatalogEntry;
use graphy_render::geom::parse_hex;

use crate::canvas_profile::datatype_from_str;
use crate::core::definitions::NodeDefinition;
use crate::core::subgraph_ref::SubGraphReference;
use crate::editor::panel::BlueprintEditorPanel;
use crate::features::events::engine_events;

const MACRO_COLOR: &str = "#9B59B6";
const CUSTOM_EVENT_COLOR: &str = "#E67E22";
const ENGINE_EVENT_COLOR: &str = "#C0392B";

fn entry_from_definition(def: &NodeDefinition, category: &str, color: &str) -> CatalogEntry {
    CatalogEntry {
        definition: def.id.clone(),
        title: def.name.clone(),
        category: category.to_string(),
        description: def.description.clone(),
        icon: def.icon.clone(),
        color: parse_hex(color),
        inputs: Some(
            def.inputs
                .iter()
                .map(|p| datatype_from_str(&p.data_type.to_string()))
                .collect(),
        ),
        ..Default::default()
    }
}

/// Events grouped by category, as `(category, definitions)`.
fn push_event_categories(
    out: &mut Vec<CatalogEntry>,
    definitions: &mut HashMap<String, NodeDefinition>,
    events: impl IntoIterator<Item = (String, NodeDefinition)>,
) {
    let mut by_category: BTreeMap<String, Vec<NodeDefinition>> = BTreeMap::new();
    for (category, def) in events {
        definitions.insert(def.id.clone(), def.clone());
        by_category.entry(category).or_default().push(def);
    }
    for (category, defs) in by_category {
        out.extend(
            defs.iter()
                .map(|def| entry_from_definition(def, &category, ENGINE_EVENT_COLOR)),
        );
    }
}

impl BlueprintEditorPanel {
    /// The picker entries that depend on this asset.
    pub fn catalog_extras(&self, cx: &App) -> (Vec<CatalogEntry>, HashMap<String, NodeDefinition>) {
        let mut definitions = HashMap::new();
        let mut out = Vec::new();

        for m in self
            .subgraphs
            .iter()
            .filter(|m| m.kind == graphy_blueprint::SubGraphKind::Macro)
        {
            out.push(CatalogEntry {
                definition: SubGraphReference::new(
                    m.id.clone(),
                    graphy_blueprint::SubGraphKind::Macro,
                )
                .encode(),
                title: m.name.clone(),
                category: rust_i18n::t!("Blueprint.Palette.LocalMacros").into_owned(),
                description: m.description.clone(),
                icon: "📦".into(),
                color: parse_hex(MACRO_COLOR),
                inputs: Some(
                    m.interface
                        .inputs
                        .iter()
                        .map(|p| datatype_from_str(&p.data_type.to_string()))
                        .collect(),
                ),
                ..Default::default()
            });
        }

        for def in &self.local_event_defs {
            let mut inputs = vec![DataType::Exec];
            inputs.extend(def.fields.iter().map(|f| datatype_from_str(&f.type_name)));
            out.push(CatalogEntry {
                definition: format!("custom_event_dispatch:{}", def.uid),
                title: format!("Dispatch {}", def.name),
                category: rust_i18n::t!("Blueprint.Palette.CustomEvents").into_owned(),
                description: format!("Dispatches the '{}' custom event", def.name),
                icon: "📡".into(),
                color: parse_hex(CUSTOM_EVENT_COLOR),
                inputs: Some(inputs),
                ..Default::default()
            });
        }

        // Engine events (#924): On / Send / Broadcast nodes for the built-in
        // events, other classes' events and this class's own, by category.
        let class_path = self.current_class_path.clone();
        let class_name = class_path
            .as_deref()
            .and_then(crate::features::class_dirs::class_name_of)
            .unwrap_or_else(|| "unnamed_blueprint".to_owned());
        push_event_categories(
            &mut out,
            &mut definitions,
            engine_events::event_node_definitions_fast(&class_name, &self.local_event_defs),
        );

        // Use the host's snapshot rather than this editor DLL's local inventory,
        // which can differ from the registrations in the host. The typed
        // EventDecl preserves structured payload pins hidden by the opaque byte
        // descriptor.
        if let Some(catalog) = cx.try_global::<plugin_editor_api::ComponentEventCatalog>() {
            push_event_categories(
                &mut out,
                &mut definitions,
                engine_events::component_event_node_definitions(&catalog.events),
            );
        }
        push_event_categories(&mut out, &mut definitions, self.trait_event_definitions());
        (out, definitions)
    }

    /// The Add-menu nodes of the declared traits' methods (memory only).
    fn trait_event_definitions(&self) -> Vec<(String, NodeDefinition)> {
        crate::features::traits::events::node_definitions(
            &self.trait_event_class_name(),
            &self.trait_method_specs(),
        )
    }

    /// Republishes only the trait entries of the Add menu. Adding or removing
    /// a trait takes this path, not [`Self::refresh_catalog`], which also reads
    /// other classes' compiled modules from disk.
    pub fn refresh_trait_catalog(&self) {
        let mut data = self.profile_data.write().unwrap_or_else(|e| e.into_inner());
        publish_trait_entries(&mut data, self.trait_event_definitions());
    }

    /// Publishes [`Self::catalog_extras`] to the canvas profile. Call it when
    /// macros, events, the class or the prefab change.
    ///
    /// The nodes known without reading anything are published at once. The rest
    /// (other classes' events, the project's input actions, what the components'
    /// assets declare) need files read, so they load in the background as an
    /// editor task and are added when ready; until then the palette lists what
    /// it has with a loading indicator, and the entries of the last load stay
    /// (nothing flickers out while it reloads). A refresh that is overtaken by a
    /// newer one drops its result.
    pub fn refresh_catalog(&self, cx: &App) {
        let (extras, definitions) = self.catalog_extras(cx);
        let generation = {
            let mut data = self.profile_data.write().unwrap_or_else(|e| e.into_inner());
            let (kept_entries, kept_definitions) =
                (data.slow_catalog.clone(), data.slow_definitions.clone());
            data.extra_catalog = extras;
            data.extra_catalog.extend(kept_entries);
            data.extra_definitions = definitions;
            data.extra_definitions.extend(kept_definitions);
            data.catalog_generation += 1;
            data.catalog_loading = true;
            data.catalog_version += 1;
            data.catalog_generation
        };

        let shared = self.profile_data.clone();
        let class_path = self.current_class_path.clone();
        let prefab = self.prefab_asset.clone();
        // Made here: a task cancelled while queued drops it too, which ends the
        // loading indicator.
        let loading = LoadingGuard {
            data: shared.clone(),
            generation,
        };
        editor_task_queue::global().submit(
            editor_task_queue::TaskDescription::new(
                rust_i18n::t!("Blueprint.Task.LoadingPalette").to_string(),
                "Blueprint",
                editor_task_queue::TaskDuration::Short,
            ),
            move |ctx| {
                let _loading = loading;
                let FileNodes {
                    entries,
                    definitions,
                    families,
                } = Arc::unwrap_or_clone(file_nodes(class_path.as_deref(), &prefab, |phase| {
                    ctx.set_phase(phase)
                }));

                let mut data = shared.write().unwrap_or_else(|e| e.into_inner());
                if data.catalog_generation != generation {
                    // A newer refresh is on its way; its result is the one.
                    return Ok(());
                }
                let old: std::collections::HashSet<String> = data
                    .slow_catalog
                    .iter()
                    .map(|entry| entry.definition.clone())
                    .collect();
                data.extra_catalog
                    .retain(|entry| !old.contains(&entry.definition));
                for id in &old {
                    data.extra_definitions.remove(id);
                }
                data.extra_catalog.extend(entries.iter().cloned());
                data.extra_definitions.extend(definitions.clone());
                data.slow_catalog = entries;
                data.slow_definitions = definitions;
                data.event_families = families;
                data.families_loaded = class_path.is_some();
                data.class_dir = class_path.clone();
                data.catalog_version += 1;
                Ok(())
            },
        );
    }
}

/// The Add-menu nodes that need files read, as [`file_nodes`] answers them.
#[derive(Clone)]
struct FileNodes {
    entries: Vec<CatalogEntry>,
    definitions: HashMap<String, NodeDefinition>,
    families: HashMap<String, engine_backend::EventFamily>,
}

/// What the nodes of [`file_nodes`] were read from: they stand while all of it
/// does.
struct ReadFrom {
    class_dir: PathBuf,
    /// The prefab's components, which the inspector edits before they are saved.
    components: Vec<pulsar_class::prefab::PrefabComponent>,
    /// `engine_fs::events::generation` and `pulsar_plugins::generation`.
    generations: (u64, u64),
    /// Some node titles are translated.
    locale: String,
}

impl ReadFrom {
    fn holds_for(&self, now: &ReadFrom) -> bool {
        // Slot ids are left out: no node depends on one, and a prefab saved
        // before there were any gets new ones at each load.
        let same_components = self.components.len() == now.components.len()
            && self.components.iter().zip(&now.components).all(|(a, b)| {
                a.class_name == b.class_name && a.enabled == b.enabled && a.data == b.data
            });
        self.class_dir == now.class_dir
            && self.generations == now.generations
            && self.locale == now.locale
            && same_components
    }
}

/// How many classes' nodes are kept: the Blueprint tabs one works in.
const CLASSES_KEPT: usize = 8;

/// The nodes of the class at `class_path` that are not known from memory: what
/// its components' assets declare, other classes' events, the project's traits
/// and input actions. Reading them walks the project, so they are kept until a
/// file of the project, the components or the plugins change. `phase` hears
/// what is being read.
fn file_nodes(
    class_path: Option<&std::path::Path>,
    prefab: &pulsar_class::PrefabAsset,
    phase: impl Fn(&str),
) -> Arc<FileNodes> {
    static KEPT: Mutex<Vec<(ReadFrom, Arc<FileNodes>)>> = Mutex::new(Vec::new());

    let Some((class_dir, root)) =
        class_path.and_then(|dir| Some((dir, crate::features::class_dirs::project_root_of(dir)?)))
    else {
        return Arc::new(read_file_nodes(class_path, prefab, phase));
    };
    // Its watcher is what hears the changes made outside the editor. Without it
    // (it reports its own error) only the editor's writes are seen.
    let _ = engine_fs::open_project_file_index(&root);
    // Taken before the read, so a change made during it is read next time.
    let now = ReadFrom {
        class_dir: class_dir.to_path_buf(),
        components: prefab.components.clone(),
        generations: (
            engine_fs::events::generation(),
            pulsar_plugins::generation(),
        ),
        locale: rust_i18n::locale().to_string(),
    };
    let kept = KEPT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|(from, _)| from.holds_for(&now))
        .map(|(_, nodes)| nodes.clone());
    if let Some(nodes) = kept {
        return nodes;
    }
    let nodes = Arc::new(read_file_nodes(class_path, prefab, phase));
    let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
    kept.retain(|(from, _)| from.class_dir != now.class_dir);
    if kept.len() >= CLASSES_KEPT {
        kept.remove(0);
    }
    kept.push((now, nodes.clone()));
    nodes
}

/// Reads what [`file_nodes`] keeps.
fn read_file_nodes(
    class_path: Option<&std::path::Path>,
    prefab: &pulsar_class::PrefabAsset,
    phase: impl Fn(&str),
) -> FileNodes {
    phase(&rust_i18n::t!("Blueprint.Task.ReadingComponentAssets").to_string());
    let asset_events = crate::features::events::asset_events::of_prefab(class_path, prefab);
    phase(&rust_i18n::t!("Blueprint.Task.ReadingEvents").to_string());
    let slow = engine_events::event_node_definitions_slow(class_path, &asset_events);
    let (mut entries, mut definitions) = (Vec::new(), HashMap::new());
    push_event_categories(&mut entries, &mut definitions, slow);
    let traits = class_path
        .and_then(crate::features::class_dirs::project_root_of)
        .and_then(|root| crate::features::traits::events::project_traits(&root));
    if let Some(index) = traits {
        push_event_categories(
            &mut entries,
            &mut definitions,
            crate::features::traits::events::call_node_definitions(&index),
        );
    }
    if let Some(root) = class_path.and_then(crate::features::class_dirs::project_root_of) {
        let (types, _) = crate::features::types::load_project_types(&root).user_types();
        push_event_categories(
            &mut entries,
            &mut definitions,
            crate::features::types::node_definitions(&types),
        );
    }
    FileNodes {
        entries,
        definitions,
        families: crate::features::events::asset_events::families(&asset_events),
    }
}

/// The ids of the Add-menu nodes that opening the class at `class_dir`, or
/// editing its components, reads files for: one palette rebuild, without the
/// editor around it (its budget: `event_budgets.txt` of the installed tests).
pub fn palette_nodes_from_files(class_dir: &std::path::Path) -> Result<Vec<String>, String> {
    let prefab = pulsar_class::PrefabAsset::load_from_dir(class_dir)?;
    let nodes = file_nodes(Some(class_dir), &prefab, |_| {});
    Ok(nodes
        .entries
        .iter()
        .map(|entry| entry.definition.clone())
        .collect())
}

/// Clears the profile's loading flag when a palette load ends, however it ends
/// (a result, a stale result, a panic), unless a newer load has taken over.
struct LoadingGuard {
    data: crate::canvas_profile::SharedProfileData,
    generation: u64,
}

impl Drop for LoadingGuard {
    fn drop(&mut self) {
        let mut data = self.data.write().unwrap_or_else(|e| e.into_inner());
        if data.catalog_generation == self.generation {
            data.catalog_loading = false;
            data.catalog_version += 1;
        }
    }
}

/// Replace the trait entries of the Add menu, and the node definitions the
/// canvas creates them from, leaving every other entry alone.
///
/// A menu entry only names a node (`CatalogEntry::definition`); the canvas
/// creates the node by looking that name up again (`BlueprintProfile::create_node`).
/// The static node library has no class-specific events, so the definitions
/// are published with the entries, and both must change together.
pub(crate) fn publish_trait_entries(
    data: &mut crate::canvas_profile::ProfileData,
    definitions: Vec<(String, NodeDefinition)>,
) {
    let is_trait = |category: &str| {
        category.starts_with(crate::features::traits::events::TRAIT_EVENT_CATEGORY)
    };
    let stale: Vec<String> = data
        .extra_catalog
        .iter()
        .filter(|entry| is_trait(&entry.category))
        .map(|entry| entry.definition.clone())
        .collect();
    for id in stale {
        data.extra_definitions.remove(&id);
    }
    data.extra_catalog
        .retain(|entry| !is_trait(&entry.category));
    let mut entries = Vec::new();
    push_event_categories(&mut entries, &mut data.extra_definitions, definitions);
    data.extra_catalog.extend(entries);
    data.catalog_version += 1;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::canvas_profile::{BlueprintProfile, ProfileData};
    use crate::features::traits::events::{node_definitions, TraitMethodSpec};
    use graphy::{GraphDescription, Position};
    use graphy_gpui::GraphProfile;
    use std::sync::{Arc, RwLock};

    fn spec(name: &str, params: &[(&str, &str)]) -> TraitMethodSpec {
        TraitMethodSpec {
            trait_id: "t1".into(),
            trait_name: "Mode".into(),
            name: name.into(),
            params: params
                .iter()
                .map(|(n, t)| ((*n).into(), (*t).into()))
                .collect(),
            return_type: "()".into(),
            doc: String::new(),
        }
    }

    /// The path the Add menu takes: the entry's `definition` string goes to
    /// `BlueprintProfile::create_node`, and the node is added to the graph.
    #[test]
    fn a_trait_event_picked_from_the_menu_creates_a_node_in_the_graph() {
        let data = Arc::new(RwLock::new(ProfileData::default()));
        let specs = [spec("on_game_start", &[]), spec("score", &[("who", "u32")])];
        publish_trait_entries(
            &mut data.write().unwrap(),
            node_definitions("Player", &specs),
        );
        let profile = BlueprintProfile::blueprint(data.clone());

        let entry = profile
            .catalog()
            .into_iter()
            .find(|entry| entry.definition == "event::on::Player.score")
            .expect("the menu offers the trait method");
        assert_eq!(entry.category, "Events/Trait/Mode");

        let node = profile
            .create_node(&entry.definition, "n1", Position::new(10.0, 20.0))
            .expect("the canvas can create what the menu offers");
        assert_eq!(node.node_type, "event::on::Player.score");
        let outputs: Vec<_> = node.outputs.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(outputs, ["Body", "who"]);
        assert!(node.inputs.is_empty(), "an entry point has no inputs");
        assert!(node.outputs[0].data_type().is_execution());
        assert_eq!(node.outputs[1].data_type().type_string(), Some("i64"));

        let mut graph = GraphDescription::new("g");
        graph.add_node(node);
        assert!(graph.nodes.contains_key("n1"));
    }

    #[test]
    fn removing_the_trait_removes_the_entries_and_their_definitions() {
        let data = Arc::new(RwLock::new(ProfileData::default()));
        publish_trait_entries(
            &mut data.write().unwrap(),
            node_definitions("Player", &[spec("on_game_start", &[])]),
        );
        let profile = BlueprintProfile::blueprint(data.clone());
        assert!(profile
            .create_node("event::on::Player.on_game_start", "a", Position::zero())
            .is_some());

        publish_trait_entries(&mut data.write().unwrap(), Vec::new());
        assert!(profile
            .catalog()
            .iter()
            .all(|e| e.definition != "event::on::Player.on_game_start"));
        assert!(profile
            .create_node("event::on::Player.on_game_start", "b", Position::zero())
            .is_none());
    }

    #[test]
    fn a_finished_load_clears_loading_unless_a_newer_one_started() {
        let shared: crate::canvas_profile::SharedProfileData = Default::default();
        {
            let mut data = shared.write().unwrap();
            data.catalog_generation = 2;
            data.catalog_loading = true;
        }
        drop(LoadingGuard {
            data: shared.clone(),
            generation: 1,
        });
        assert!(
            shared.read().unwrap().catalog_loading,
            "an older load ending leaves the newer one's indicator"
        );
        let before = shared.read().unwrap().catalog_version;
        drop(LoadingGuard {
            data: shared.clone(),
            generation: 2,
        });
        let data = shared.read().unwrap();
        assert!(!data.catalog_loading);
        assert!(
            data.catalog_version > before,
            "the picker is told to look again"
        );
    }
}
