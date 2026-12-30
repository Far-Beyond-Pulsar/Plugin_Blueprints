//! The Add-menu nodes of the project's structs and enums.

use std::collections::HashMap;

use blueprint_compiler::user_types::{
    UserTypes, BREAK_PREFIX, MAKE_PREFIX, SWITCH_DEFAULT, SWITCH_PREFIX, VALUE_PREFIX,
};

use crate::core::definitions::{NodeDefinition, PinDefinition};
use crate::core::types::{PinDataType, PinType};

fn pin(name: &str, ty: &str, pin_type: PinType) -> PinDefinition {
    PinDefinition {
        id: name.to_owned(),
        name: name.to_owned(),
        data_type: PinDataType::from_type_str(ty),
        pin_type,
    }
}

fn node(
    node_type: String,
    name: String,
    doc: &str,
    inputs: Vec<PinDefinition>,
    outputs: Vec<PinDefinition>,
) -> NodeDefinition {
    NodeDefinition {
        id: node_type,
        description: name.clone(),
        name,
        icon: "📦".to_owned(),
        documentation: doc.to_owned(),
        inputs,
        outputs,
        properties: HashMap::new(),
        color: Some("#00BCD4".to_owned()),
        is_event: false,
    }
}

/// `(category, definition)` for every node of `types`.
pub fn node_definitions(types: &UserTypes) -> Vec<(String, NodeDefinition)> {
    let mut out = Vec::new();
    for (name, fields) in types.structs() {
        let category = format!("Types/{name}");
        let inputs = || -> Vec<PinDefinition> {
            fields
                .iter()
                .map(|f| pin(&f.name, &f.type_name, PinType::Input))
                .collect()
        };
        let outputs = || -> Vec<PinDefinition> {
            fields
                .iter()
                .map(|f| pin(&f.name, &f.type_name, PinType::Output))
                .collect()
        };
        out.push((
            category.clone(),
            node(
                format!("{MAKE_PREFIX}{name}"),
                format!("Make {name}"),
                "A new value of the struct. An unwired field takes its default.",
                inputs(),
                vec![pin("result", name, PinType::Output)],
            ),
        ));
        out.push((
            category,
            node(
                format!("{BREAK_PREFIX}{name}"),
                format!("Break {name}"),
                "The fields of a struct value.",
                vec![pin("value", name, PinType::Input)],
                outputs(),
            ),
        ));
    }
    for (name, variants) in types.enums() {
        let category = format!("Types/{name}");
        for (variant, _) in variants {
            out.push((
                category.clone(),
                node(
                    format!("{VALUE_PREFIX}{name}::{variant}"),
                    format!("{name}: {variant}"),
                    "One variant of the enum.",
                    Vec::new(),
                    vec![pin("result", name, PinType::Output)],
                ),
            ));
        }
        let mut outputs: Vec<PinDefinition> = variants
            .iter()
            .map(|(variant, _)| pin(variant, "execution", PinType::Output))
            .collect();
        outputs.push(pin(SWITCH_DEFAULT, "execution", PinType::Output));
        out.push((
            category,
            node(
                format!("{SWITCH_PREFIX}{name}"),
                format!("Switch on {name}"),
                "Runs the wire of the variant the value is.",
                vec![
                    pin("exec", "execution", PinType::Input),
                    pin("value", name, PinType::Input),
                ],
                outputs,
            ),
        ));
    }
    out
}
