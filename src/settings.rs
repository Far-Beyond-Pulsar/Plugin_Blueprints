//! The Blueprint editor's settings: a person's preferences for the graph
//! canvas, the same in every project.

use crate::core::types::CompileMode;
use pulsar_config::{ConfigValue, DropdownOption, FieldType, NamespaceSchema, SchemaEntry};

const SNAP: &str = "snap_to_grid";
const GRID: &str = "grid_size";
const TARGET: &str = "compile_target";

/// What the canvas reads.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CanvasSettings {
    /// Nodes and comments snap to the grid when placed or moved.
    pub snap_to_grid: bool,
    /// The grid's spacing in graph units.
    pub grid_size: f64,
}

impl Default for CanvasSettings {
    fn default() -> Self {
        Self {
            snap_to_grid: true,
            grid_size: 10.0,
        }
    }
}

impl CanvasSettings {
    /// A graph coordinate as the canvas places it: on the grid, or as it is.
    pub fn snap(&self, v: f64) -> f64 {
        if self.snap_to_grid {
            (v / self.grid_size).round() * self.grid_size
        } else {
            v
        }
    }

    /// The settings `value` holds, defaults where it has none.
    fn from_values(value: impl Fn(&str) -> Option<ConfigValue>) -> Self {
        let defaults = Self::default();
        Self {
            snap_to_grid: value(SNAP)
                .and_then(|v| v.as_bool().ok())
                .unwrap_or(defaults.snap_to_grid),
            grid_size: value(GRID)
                .and_then(|v| v.as_str().ok().and_then(|size| size.parse().ok()))
                .filter(|size: &f64| *size > 0.0)
                .unwrap_or(defaults.grid_size),
        }
    }
}

pub(crate) fn schema() -> NamespaceSchema {
    NamespaceSchema::new(
        "Blueprint Editor",
        rust_i18n::t!("Blueprint.Settings.Namespace").to_string(),
    )
    .setting(
        SNAP,
        SchemaEntry::new(
            rust_i18n::t!("Blueprint.Settings.SnapDescription").to_string(),
            true,
        )
        .label(rust_i18n::t!("Blueprint.Settings.SnapLabel").to_string())
        .page("Canvas")
        .field_type(FieldType::Checkbox),
    )
    .setting(
        GRID,
        SchemaEntry::new(
            rust_i18n::t!("Blueprint.Settings.GridDescription").to_string(),
            "10",
        )
        .label(rust_i18n::t!("Blueprint.Settings.GridLabel").to_string())
        .page("Canvas")
        .field_type(FieldType::Dropdown {
            options: ["5", "10", "20", "40"]
                .map(|size| DropdownOption::new(size, size))
                .to_vec(),
        }),
    )
    .setting(
        TARGET,
        SchemaEntry::new(
            rust_i18n::t!("Blueprint.Settings.TargetDescription").to_string(),
            "VM",
        )
        .label(rust_i18n::t!("Blueprint.Settings.TargetLabel").to_string())
        .page("Compiling")
        .field_type(FieldType::Dropdown {
            options: ["VM", "Rust"]
                .map(|target| DropdownOption::new(target, target))
                .to_vec(),
        }),
    )
}

/// What an editor opened now compiles to.
pub(crate) fn compile_mode() -> CompileMode {
    pulsar_settings::plugin::editor_handle(pulsar_plugins::origin!(), "")
        .and_then(|handle| handle.value(TARGET))
        .map_or_else(CompileMode::default, |value| compile_mode_from(&value))
}

fn compile_mode_from(value: &ConfigValue) -> CompileMode {
    match value.as_str() {
        Ok("Rust") => CompileMode::DirectRust,
        _ => CompileMode::BytecodeVm,
    }
}

/// The person's settings now (the defaults while the group is not registered).
pub(crate) fn current() -> CanvasSettings {
    pulsar_settings::plugin::editor_handle(pulsar_plugins::origin!(), "")
        .map(|handle| CanvasSettings::from_values(|key| handle.value(key)))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use pulsar_config::ConfigManager;

    #[test]
    fn the_compile_target_is_the_vm_until_a_person_picks_rust() {
        let config = ConfigManager::new();
        let handle = config.register("editor", "blueprints", schema()).unwrap();
        let read = || compile_mode_from(&handle.get(TARGET).unwrap());
        assert_eq!(read(), CompileMode::BytecodeVm);
        handle.set(TARGET, "Rust".to_string()).unwrap();
        assert_eq!(read(), CompileMode::DirectRust);
    }

    #[test]
    fn the_settings_decide_where_the_canvas_places_things() {
        let config = ConfigManager::new();
        let handle = config.register("editor", "blueprints", schema()).unwrap();
        let read = || CanvasSettings::from_values(|key| handle.get(key).ok());
        assert_eq!(read(), CanvasSettings::default());
        assert_eq!(read().snap(33.0), 30.0);
        handle.set(GRID, "20".to_string()).unwrap();
        assert_eq!(read().snap(33.0), 40.0);
        handle.set(SNAP, false).unwrap();
        assert_eq!(read().snap(33.0), 33.0);
    }
}
