//! Blueprint graphs in other plugins' files.
//!
//! A plugin whose file holds a graph shows it on a
//! `graphy_gpui::canvas::GraphCanvas` of its own with [`BlueprintGraphs::profile`]
//! (wrapped, when it has nodes of its own), and turns it into a script module
//! with [`BlueprintGraphs::compile`]. Nodes the compiler does not know are
//! rewritten by their owner first.
//!
//! ```ignore
//! let Some(blueprints) = blueprint_api::graphs() else { return };  // disabled
//! let canvas = GraphCanvas::new(graph, (blueprints.profile)(), ..);
//! let module = (blueprints.compile)(&Source { name: "a.b", graph: &graph, variables: &[] })?;
//! ```

use std::sync::Arc;

use graphy::{DataType, GraphDescription};
use graphy_gpui::canvas::GpuiProfile;
use pulsar_reflection::RuntimeTypeInfo;
use serde_json::Value;

/// A graph to compile, as a script class.
pub struct Source<'a> {
    /// The class name its module gets.
    pub name: &'a str,
    /// Nodes, wires and reroutes; it may call no macro of a class.
    pub graph: &'a GraphDescription,
    /// What `get_<name>` and `set_<name>` nodes read and write.
    pub variables: &'a [Variable],
}

#[derive(Clone, Debug, PartialEq)]
pub struct Variable {
    /// Its value survives a reload by this id.
    pub id: String,
    pub name: String,
    /// As a pin's type: `f64`, `String`, `Entity`.
    pub type_name: String,
    pub default: Option<Value>,
}

/// Something the graph's author has to fix, at a node where there is one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem {
    pub node: Option<String>,
    pub message: String,
}

/// A compiled graph, for a script runtime to load.
#[derive(Clone, Debug)]
pub struct Compiled {
    /// Readable, for a project.
    pub json: String,
    /// Compact, for a packaged game.
    pub binary: Vec<u8>,
}

pub struct BlueprintGraphs {
    /// The package that submitted it (`pulsar_plugins::origin!()`).
    pub origin: &'static str,
    /// What a canvas needs to show and edit a graph; one per open graph. It
    /// lists the node library, not what a class adds to it (its variables,
    /// macros and events).
    pub profile: fn() -> Arc<dyn GpuiProfile>,
    /// The type whose property editor sets an unwired input, by its node's type
    /// and its id. The value is the node's property of the pin's id.
    pub pin_editor: fn(&str, &str, &DataType) -> Option<&'static RuntimeTypeInfo>,
    pub compile: fn(&Source<'_>) -> Result<Compiled, Vec<Problem>>,
}

impl pulsar_plugins::Contribution for BlueprintGraphs {
    const CATEGORY: &'static str = "blueprint.graphs";

    fn origin(&self) -> &'static str {
        self.origin
    }

    fn id(&self) -> String {
        "blueprint.graphs".to_owned()
    }
}

pulsar_plugins::registration!(BlueprintGraphs);

/// The Blueprint plugin's graphs; `None` where it is not enabled.
pub fn graphs() -> Option<&'static BlueprintGraphs> {
    pulsar_plugins::registered::<BlueprintGraphs>().next()
}
