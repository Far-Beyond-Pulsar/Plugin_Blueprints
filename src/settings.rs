//! The Blueprint editor's settings: a person's preferences for the graph
//! canvas, the same in every project.

use pulsar_config::{ConfigValue, DropdownOption, FieldType, NamespaceSchema, SchemaEntry};

const SNAP: &str = "snap_to_grid";
const GRID: &str = "grid_size";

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
    NamespaceSchema::new("Blueprint Editor", "The Blueprint graph canvas")
        .setting(
            SNAP,
            SchemaEntry::new(
                "Nodes and comments snap to the grid when they are placed or moved. Off, \
                 they stay where they are put",
                true,
            )
            .label("Snap to Grid")
            .page("Canvas")
            .field_type(FieldType::Checkbox),
        )
        .setting(
            GRID,
            SchemaEntry::new("The spacing, in graph units, that snapping rounds to", "10")
                .label("Grid Spacing")
                .page("Canvas")
                .field_type(FieldType::Dropdown {
                    options: ["5", "10", "20", "40"]
                        .map(|size| DropdownOption::new(size, size))
                        .to_vec(),
                }),
        )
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
