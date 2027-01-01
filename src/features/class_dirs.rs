//! Where a project's Blueprint classes live, and what they are called.
//!
//! A class is a directory holding `graph_save.json`: either
//! `<project>/src/classes/<Name>/` or a `<Name>.class/` folder anywhere in
//! the project (what the content browser creates). Its class name is the
//! folder name without the `.class` extension. The engine's
//! `pulsar_class` registry finds classes by the same rules.

use crate::features::events::asset_events::ModuleInputs;
use engine_fs::virtual_fs as vfs;
use std::path::{Path, PathBuf};

const GRAPH_FILE: &str = blueprint_compiler::GRAPH_FILE;

/// `name` without a trailing `.class` extension.
pub fn strip_class_ext(name: &str) -> &str {
    name.strip_suffix(".class")
        .filter(|n| !n.is_empty())
        .unwrap_or(name)
}

/// The class name of the class directory `dir` (`Door.class/` → `Door`).
pub fn class_name_of(dir: &Path) -> Option<String> {
    let name = dir.file_name()?.to_str()?;
    Some(strip_class_ext(name).to_owned())
}

fn is_class_dir(dir: &Path) -> bool {
    vfs::is_file(&dir.join(GRAPH_FILE))
}

fn skip_when_searching(name: &str) -> bool {
    name.starts_with('.')
        || matches!(
            name,
            "target" | "node_modules" | "Content" | "build" | "dist"
        )
}

/// The project a class directory belongs to, by the engine's rule
/// ([`pulsar_class::project_root_of_class_dir`]): the module store, the
/// events and the traits of a compile must all be the same project's.
pub fn project_root_of(class_dir: &Path) -> Option<PathBuf> {
    pulsar_class::project_root_of_class_dir(class_dir)
}

/// Every class directory of the project at `root`, sorted.
pub fn project_class_dirs(root: &Path) -> Vec<PathBuf> {
    // This library's copy of `engine_fs` knows no mounted project of the host's: without
    // this the plugins' folders (`plugins/Gameplay/classes/PlayerCharacter.class`) are
    // not in the listing, and a class the project uses is never compiled. Idempotent.
    vfs::mount_project(root);
    let mut found: Vec<PathBuf> = vfs::list_dir(&root.join("src").join("classes"))
        .map(|entries| {
            entries
                .into_iter()
                .map(|e| root.join("src").join("classes").join(&e.name))
                .filter(|p| is_class_dir(p))
                .collect()
        })
        .unwrap_or_default();
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        let Ok(entries) = vfs::list_dir(&dir) else {
            continue;
        };
        for entry in entries {
            if !entry.is_dir {
                continue;
            }
            let path = dir.join(&entry.name);
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if skip_when_searching(name) {
                continue;
            }
            // `<project>/plugins/` is the mount of the installed plugins' folders. A
            // plugin's `examples/` ship read-only example classes: samples to copy, not
            // classes of the project (compiling or validating them with the project
            // would fail them on its missing siblings and traits). A plugin's `classes/`
            // ship classes the project uses as they are (the Gameplay plugin's default
            // player character): they compile into the project's module store, the
            // class folder itself staying read-only.
            if name == "examples" && path.starts_with(root.join("plugins")) {
                continue;
            }
            let is_class_folder = path.extension().and_then(|e| e.to_str()) == Some("class");
            if is_class_folder && is_class_dir(&path) {
                found.push(path);
            } else if !is_class_folder && depth < 16 && !is_class_dir(&path) {
                stack.push((path, depth + 1));
            }
        }
    }
    found.sort();
    found.dedup();
    found
}

/// Every class directory of the project `class_dir` belongs to, falling
/// back to its sibling class directories when no project root is found.
pub fn sibling_class_dirs(class_dir: &Path) -> Vec<PathBuf> {
    if let Some(root) = project_root_of(class_dir) {
        return project_class_dirs(&root);
    }
    let Some(parent) = class_dir.parent() else {
        return Vec::new();
    };
    let mut dirs: Vec<PathBuf> = vfs::list_dir(parent)
        .map(|entries| {
            entries
                .into_iter()
                .map(|e| parent.join(&e.name))
                .filter(|p| is_class_dir(p))
                .collect()
        })
        .unwrap_or_default();
    dirs.sort();
    dirs
}

/// This language's id, as written next to the artifacts it produces.
pub const LANGUAGE_ID: &str = "blueprint";

/// The class at `dir` and the module store of its project
/// (`pulsar_class::modules`): where its compiled module goes, keyed by its
/// class id. `None` when `dir` is in no project.
pub fn class_and_store(
    dir: &Path,
) -> Option<(pulsar_class::ClassEntry, pulsar_class::ModuleStore)> {
    pulsar_class::ModuleStore::for_class_dir(dir)
}

/// The files a Blueprint compile reads, whose hash the module store records
/// ([`pulsar_class::ModuleSource::source_hash`]).
pub fn source_files(dir: &Path) -> Vec<PathBuf> {
    [
        "graph_save.json",
        "vars_save.json",
        pulsar_class::PREFAB_FILE,
    ]
    .iter()
    .map(|name| dir.join(name))
    .collect()
}

/// The hash of everything the class at `dir` compiles from: its own files and
/// the events its components' assets declare.
fn source_hash(dir: &Path, inputs: &ModuleInputs) -> String {
    pulsar_class::modules::source_hash_with(&source_files(dir), &inputs.declared)
}

/// Store `module_json` as `dir`'s compiled module, written by this language
/// from the class's files and `inputs`. Returns where it went. The caller also
/// records the assets the class depends on
/// (`asset_events::record_dependencies`; blocking, so off the UI thread).
pub fn store_module(
    dir: &Path,
    module_json: &[u8],
    inputs: &ModuleInputs,
) -> Result<PathBuf, String> {
    let (entry, store) =
        class_and_store(dir).ok_or_else(|| format!("{} is in no project", dir.display()))?;
    store.write(&entry, LANGUAGE_ID, source_hash(dir, inputs), module_json)
}

/// The hash of the class's own files as they are now: taken before a compile
/// that runs off the UI thread, for [`store_module_compiled_since`].
pub fn files_hash(dir: &Path) -> String {
    pulsar_class::modules::source_hash_with(&source_files(dir), "")
}

/// [`store_module`] for a compile that began when the files hashed to
/// `files_before`. A save made while it ran is not in the module, so the
/// module is then recorded as coming from the older files: it reads as stale
/// and is compiled again.
pub fn store_module_compiled_since(
    dir: &Path,
    module_json: &[u8],
    inputs: &ModuleInputs,
    files_before: &str,
) -> Result<PathBuf, String> {
    let (entry, store) =
        class_and_store(dir).ok_or_else(|| format!("{} is in no project", dir.display()))?;
    let hash = if files_hash(dir) == files_before {
        source_hash(dir, inputs)
    } else {
        files_before.to_owned()
    };
    store.write(&entry, LANGUAGE_ID, hash, module_json)
}

/// Whether `dir`'s stored module was compiled from the class's files as they
/// are now and from `inputs`.
pub fn module_is_current(dir: &Path, inputs: &ModuleInputs) -> bool {
    class_and_store(dir)
        .is_some_and(|(entry, store)| store.is_current(&entry.id, &source_hash(dir, inputs)))
}

/// Whether `dir` has a compiled module in the project's store.
pub(crate) fn has_module(dir: &Path) -> bool {
    class_and_store(dir)
        .is_some_and(|(entry, store)| engine_fs::virtual_fs::is_file(&store.module_path(&entry.id)))
}

/// Remove `dir`'s compiled module (its graph no longer compiles: no module
/// from an older graph is left to run).
pub fn remove_module(dir: &Path) {
    if let Some((entry, store)) = class_and_store(dir) {
        store.remove(&entry.id);
    }
}

/// A new project folder for a test. A class that is in no project takes the
/// nearest folder above it with a `Pulsar` folder as its project: for the
/// system's temporary folder that can be the engine's app data, all of which
/// is then searched. The folder all of them are in is marked as well, for a task
/// that runs after its test has removed the project.
#[cfg(test)]
pub(crate) fn test_project(name: &str) -> PathBuf {
    let all = std::env::temp_dir().join("pulsar_blueprint_tests");
    let root = all.join(format!("{name}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(all.join("Pulsar.toml"), "").unwrap();
    std::fs::write(root.join("Pulsar.toml"), "").unwrap();
    root
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_module_compiled_across_a_save_reads_as_stale() {
        let root = std::env::temp_dir().join(format!("bp_stale_module_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let class = root.join("Door.class");
        std::fs::create_dir_all(root.join("Pulsar")).unwrap();
        std::fs::create_dir_all(&class).unwrap();
        std::fs::write(class.join(GRAPH_FILE), "{}").unwrap();
        let inputs = ModuleInputs::default();

        let before = files_hash(&class);
        store_module_compiled_since(&class, b"{}", &inputs, &before).unwrap();
        assert!(module_is_current(&class, &inputs));

        std::fs::write(class.join(GRAPH_FILE), "{ }").unwrap();
        store_module_compiled_since(&class, b"{}", &inputs, &before).unwrap();
        assert!(!module_is_current(&class, &inputs));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn class_folders_anywhere_in_the_project_are_found_and_named_without_extension() {
        let dir = std::env::temp_dir().join(format!("bp_class_dirs_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let root = dir.as_path();
        std::fs::create_dir_all(root.join("Pulsar")).unwrap();
        for dir in [
            "src/classes/Door",
            "content/blueprints/Lamp.class",
            "Enemy.class",
        ] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
            std::fs::write(root.join(dir).join(GRAPH_FILE), "{}").unwrap();
        }
        std::fs::create_dir_all(root.join("target/debug/Stale.class")).unwrap();
        std::fs::write(root.join("target/debug/Stale.class").join(GRAPH_FILE), "{}").unwrap();

        let dirs = project_class_dirs(root);
        let names: Vec<_> = dirs.iter().filter_map(|d| class_name_of(d)).collect();
        assert_eq!(dirs.len(), 3, "{dirs:?}");
        for name in ["Door", "Lamp", "Enemy"] {
            assert!(names.iter().any(|n| n == name), "{names:?}");
        }
        let lamp = root.join("content/blueprints/Lamp.class");
        assert_eq!(project_root_of(&lamp).as_deref(), Some(root));
        assert_eq!(sibling_class_dirs(&lamp).len(), 3);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
