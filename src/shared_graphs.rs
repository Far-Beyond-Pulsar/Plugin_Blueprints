//! Blueprint graphs for other plugins' files (`blueprint_api`).

use std::sync::Arc;

use blueprint_api::{BlueprintGraphs, Compiled, Problem, Source};
use blueprint_compiler::{ClassSource, VariableSource};
use graphy_gpui::canvas::GpuiProfile;

use crate::canvas_profile::{BlueprintProfile, SharedProfileData};
use crate::features::compilation::compiler::script_natives;
use crate::features::events::engine_events::known_event_signatures_with_components_and_assets;

pub(crate) fn build(p: &mut pulsar_plugins::PluginBuilder) {
    p.add(BlueprintGraphs {
        origin: p.origin(),
        profile,
        pin_editor,
        compile,
    });
}

fn profile() -> Arc<dyn GpuiProfile> {
    Arc::new(BlueprintProfile::blueprint(SharedProfileData::default()))
}

fn pin_editor(
    node_type: &str,
    pin: &str,
    data_type: &graphy::DataType,
) -> Option<&'static pulsar_reflection::RuntimeTypeInfo> {
    let graphy::DataType::Data(info) = data_type else {
        return None;
    };
    let data_type = crate::core::types::PinDataType::from_type_str(info.type_string.clone());
    crate::ui_components::properties::pin_editor_type(node_type, pin, &data_type)
}

fn compile(source: &Source<'_>) -> Result<Compiled, Vec<Problem>> {
    let variables: Vec<VariableSource> = source
        .variables
        .iter()
        .map(|variable| VariableSource {
            id: Some(variable.id.clone()),
            name: variable.name.clone(),
            type_name: variable.type_name.clone(),
            default: variable.default.clone(),
            ..VariableSource::default()
        })
        .collect();
    let class = ClassSource {
        name: source.name,
        graph: source.graph,
        variables: &variables,
        events: &[],
        known_events: &known_event_signatures_with_components_and_assets(
            None,
            &[],
            &[],
            source.graph,
        ),
        version: 0,
    };
    let module = blueprint_compiler::compile(&class, script_natives()).map_err(|diagnostics| {
        let problems = diagnostics.into_iter().map(|diagnostic| Problem {
            node: diagnostic.node,
            message: diagnostic.message,
        });
        problems.collect::<Vec<_>>()
    })?;
    let json = module.to_json().map_err(|error| {
        vec![Problem {
            node: None,
            message: format!("it cannot be written: {error}"),
        }]
    })?;
    Ok(Compiled {
        json,
        binary: module.to_binary(),
    })
}
