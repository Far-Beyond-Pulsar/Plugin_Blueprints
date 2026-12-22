//! Shared property inspector cards, controls, and node details.

use super::view::{NodeView, PinView};
use super::PropertiesRenderer;
use crate::editor::graph_canvas_panel::GraphCanvasPanel;
use gpui::*;
use std::any::Any;
use std::sync::Arc;
use ui::{h_flex, v_flex, ActiveTheme as _, IconName, StyledExt};
use ui_common::reflected_properties_panel::rgba_to_hsla;

/// The reflected type whose property editor edits a native node's pin literal,
/// when the native names one (its `pin_type.<pin>` attribute): a level pin
/// gets the level picker, the input mode a choice. The pin's script type (and
/// the saved literal, a plain value) is unchanged.
pub(crate) fn native_pin_editor_type(
    node_type: &str,
    pin: &str,
) -> Option<&'static pulsar_reflection::RuntimeTypeInfo> {
    let native = node_type.strip_prefix("native::")?;
    let name = crate::features::compilation::compiler::script_natives()
        .get(native)?
        .attr(&format!("pin_type.{pin}"))?
        .to_owned();
    pulsar_reflection::RUNTIME_TYPE_REGISTRY.get_by_name(&name)
}

pub(crate) fn pin_editor_type(
    definition: &str,
    pin: &str,
    data_type: &crate::core::types::PinDataType,
) -> Option<&'static pulsar_reflection::RuntimeTypeInfo> {
    if data_type.is_execution() || data_type.is_wildcard() {
        return None;
    }
    native_pin_editor_type(definition, pin)
        .or_else(|| data_type.runtime_type())
        .filter(|ty| ui_common::property_editor_registry::PROPERTY_EDITOR_REGISTRY.has(ty.type_id))
}

impl PropertiesRenderer {
    pub(super) fn render_multi_selection_state<T>(
        node_count: usize,
        comment_count: usize,
        tie_count: usize,
        cx: &mut Context<T>,
    ) -> AnyElement {
        let summary = [
            (node_count, "Blueprint.Selection.Nodes"),
            (comment_count, "Blueprint.Selection.Comments"),
            (tie_count, "Blueprint.Selection.ZipTies"),
        ]
        .into_iter()
        .filter(|(count, _)| *count != 0)
        .map(|(count, key)| rust_i18n::t!(key, count = count).to_string())
        .collect::<Vec<_>>()
        .join(", ");
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap_2()
            .child(
                ui::Icon::new(IconName::Copy)
                    .size(px(20.0))
                    .text_color(cx.theme().muted_foreground.opacity(0.5)),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(
                        rust_i18n::t!("Blueprint.Selection.Summary", list = summary).to_string(),
                    ),
            )
            .into_any_element()
    }

    /// Card container matching the level-editor properties panel style.
    pub(super) fn render_card<T>(
        children: impl IntoIterator<Item: IntoElement>,
        cx: &mut Context<T>,
    ) -> impl IntoElement {
        v_flex()
            .w_full()
            .bg(cx.theme().sidebar)
            .rounded(px(8.0))
            .border_1()
            .border_color(cx.theme().border)
            .overflow_hidden()
            .children(children)
    }

    pub(super) fn render_section_header<T>(
        title: &str,
        _icon: IconName,
        cx: &mut Context<T>,
    ) -> Div {
        h_flex().items_center().gap_2().child(
            div()
                .text_xs()
                .font_bold()
                .text_color(cx.theme().muted_foreground)
                .child(title.to_uppercase()),
        )
    }

    pub(super) fn render_empty_state<T>(cx: &mut Context<T>) -> AnyElement {
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap_2()
            .child(
                ui::Icon::new(IconName::Component)
                    .size(px(20.0))
                    .text_color(cx.theme().muted_foreground.opacity(0.5)),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(rust_i18n::t!("Blueprint.Properties.SelectNode").to_string()),
            )
            .into_any_element()
    }

    /// Render a pin list section — type display (badge color, resolved name)
    /// is sourced entirely from `PinDataType`/`RuntimeTypeInfo`, the same
    /// canonical reflection-backed lookup the graph view uses for pin colors,
    /// so the panel and graph always agree visually.
    pub(crate) fn render_input_pin_row(
        canvas: &mut GraphCanvasPanel,
        canvas_entity: &Entity<GraphCanvasPanel>,
        node: &NodeView,
        pin: &PinView,
        inline: bool,
        window: &mut Window,
        cx: &mut Context<GraphCanvasPanel>,
    ) -> AnyElement {
        let row = Self::render_pin_row(pin, cx);
        if canvas.canvas.read(cx).read_only()
            || canvas.is_pin_connected(&node.id, &pin.id, true, cx)
        {
            return row.into_any_element();
        }

        let Some(type_info) = pin_editor_type(&node.definition_id, &pin.id, &pin.data_type) else {
            return row.into_any_element();
        };

        let state_key = format!("{}#{}", node.id, pin.id);
        let current_json = canvas
            .graph(cx)
            .nodes
            .get(&node.id)
            .and_then(|node| node.properties.get(&pin.id))
            .map(|value| ui_common::inspector::normalize_pin_value(value, type_info).into_owned())
            .unwrap_or_default();
        let current_any: Box<dyn Any> = if current_json.is_null() {
            Box::new(())
        } else {
            pulsar_reflection::RUNTIME_TYPE_REGISTRY
                .deserialize_json_for_type(type_info, current_json.clone())
                .unwrap_or_else(|_| Box::new(()))
        };

        let canvas_for_wb = canvas_entity.clone();
        let node_id_for_wb = node.id.clone();
        let pin_id_for_wb = pin.id.clone();
        let write_back = Arc::new(
            move |new_val: Box<dyn Any + Send>, _window: &mut Window, cx: &mut App| {
                if let Ok(json) = pulsar_reflection::RUNTIME_TYPE_REGISTRY
                    .serialize_json_for_any(new_val.as_ref())
                {
                    canvas_for_wb.update(cx, |canvas, cx| {
                        canvas.update_node_input_property(
                            &node_id_for_wb,
                            &pin_id_for_wb,
                            json,
                            cx,
                        );
                    });
                }
            },
        );

        let label = if inline {
            String::new()
        } else {
            Self::format_property_name(&pin.name)
        };
        let editor = ui_common::render_property_row_runtime(
            if inline {
                &mut canvas.inline_pin_state
            } else {
                &mut canvas.pin_property_state
            },
            "node-input",
            &state_key,
            &node.definition_id,
            &label,
            &pin.id,
            type_info,
            current_any.as_ref(),
            write_back,
            window,
            cx,
        );

        editor
    }

    pub(super) fn render_pin_row<T>(pin: &PinView, cx: &mut Context<T>) -> impl IntoElement {
        let badge_color: gpui::Hsla = rgba_to_hsla(pin.data_type.display_color()).into();

        let type_label = if pin.data_type.is_execution() {
            rust_i18n::t!("Blueprint.Properties.Execution").to_string()
        } else if pin.data_type.is_wildcard() {
            rust_i18n::t!("Blueprint.Properties.Wildcard").to_string()
        } else {
            pin.data_type.type_name.clone()
        };

        use pulsar_reflection::prims::style;
        let name = if pin.name.is_empty() {
            rust_i18n::t!("Blueprint.Properties.UnnamedPin").to_string()
        } else {
            pin.name.clone()
        };
        style::property_row(
            &name,
            h_flex()
                .flex_1()
                .min_w_0()
                .gap_1()
                .items_center()
                .child(
                    div()
                        .size(px(6.))
                        .rounded_full()
                        .bg(badge_color)
                        .flex_none(),
                )
                .child(
                    style::mono()
                        .text_color(cx.theme().muted_foreground)
                        .min_w_0()
                        .truncate()
                        .child(type_label),
                ),
            cx,
        )
    }

    pub(super) fn render_property_field<T>(
        key: &str,
        value: &str,
        cx: &mut Context<T>,
    ) -> impl IntoElement {
        Self::render_info_row(&Self::format_property_name(key), value, cx)
    }

    pub(super) fn render_info_row<T>(
        label: &str,
        value: &str,
        cx: &mut Context<T>,
    ) -> impl IntoElement {
        use pulsar_reflection::prims::style;
        style::property_row(
            label,
            style::mono()
                .flex_1()
                .min_w_0()
                .truncate()
                .child(value.to_owned()),
            cx,
        )
    }

    pub(super) fn format_property_name(key: &str) -> String {
        // Convert snake_case to Title Case
        key.split('_')
            .map(|word| {
                let mut chars = word.chars();
                match chars.next() {
                    None => String::new(),
                    Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                }
            })
            .collect::<Vec<String>>()
            .join(" ")
    }
}

impl PropertiesRenderer {
    /// The parameters of an event family node as rows of chips: a `Choice`
    /// picks one option, a `Multi` toggles each. A click edits the node through
    /// `GraphCanvasPanel::update_family_param`, which brings its pins and
    /// compile snapshot in line as one undo step. Below the chips, why the
    /// parameters do not make sense yet, if they do not.
    pub(super) fn render_family_params(
        canvas_entity: &Entity<GraphCanvasPanel>,
        family: &engine_backend::EventFamily,
        node: &NodeView,
        cx: &mut Context<GraphCanvasPanel>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let mut body = v_flex().w_full().p_3().gap_3();
        let mut values = engine_backend::ParamValues::new();
        for param in &family.params {
            // The node is bound to its primary choice (the action): it is not
            // offered as a parameter while it exists, the palette has a node
            // for each.
            let bound = crate::features::events::asset_events::primary_choice(family)
                .is_some_and(|primary| primary.name == param.name);
            let current = node
                .properties
                .get(&param.name)
                .cloned()
                .unwrap_or_else(|| param.default.clone());
            values.insert(param.name.clone(), current.clone());
            let selected: Vec<String> = current
                .split(',')
                .map(|part| part.trim().to_owned())
                .filter(|part| !part.is_empty())
                .collect();
            let chips = param.options.iter().map(|option| {
                let on = selected.contains(&option.id);
                let next = match param.kind {
                    engine_backend::ParamKind::Choice => option.id.clone(),
                    engine_backend::ParamKind::Multi => param
                        .options
                        .iter()
                        .filter(|other| (other.id == option.id) != selected.contains(&other.id))
                        .map(|other| other.id.clone())
                        .collect::<Vec<_>>()
                        .join(","),
                };
                let (entity, node_id, key) =
                    (canvas_entity.clone(), node.id.clone(), param.name.clone());
                let label = if option.detail.is_empty() {
                    option.label.clone()
                } else {
                    format!("{}  ·  {}", option.label, option.detail)
                };
                div()
                    .id(SharedString::from(format!(
                        "family-{}-{}-{}",
                        node.id, param.name, option.id
                    )))
                    .px_2()
                    .py_1()
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(if on { theme.accent } else { theme.border })
                    .bg(if on {
                        theme.accent.opacity(0.15)
                    } else {
                        gpui::transparent_black()
                    })
                    .text_xs()
                    .text_color(if on {
                        theme.foreground
                    } else {
                        theme.muted_foreground
                    })
                    .cursor_pointer()
                    .child(label)
                    .on_click(move |_, _window, cx| {
                        entity.update(cx, |canvas, cx| {
                            if bound {
                                canvas.retarget_node(&node_id, &next, cx);
                            } else {
                                canvas.update_family_param(&node_id, &key, next.clone(), cx);
                            }
                        });
                    })
            });
            // Shown only to retarget a node whose choice is gone.
            if bound && param.options.iter().any(|option| option.id == current) {
                continue;
            }
            body = body.child(
                v_flex()
                    .gap_1p5()
                    .child(
                        div()
                            .text_xs()
                            .font_medium()
                            .text_color(theme.muted_foreground)
                            .child(param.label.clone()),
                    )
                    .child(h_flex().flex_wrap().gap_1().children(chips)),
            );
        }
        if let Err(why) = (family.resolve)(family, &values) {
            body = body.child(div().text_xs().text_color(theme.danger).child(why));
        }
        Self::render_card(
            [
                Self::render_section_header(&family.label, IconName::Settings, cx)
                    .px_3()
                    .pt_3()
                    .into_any_element(),
                body.into_any_element(),
            ],
            cx,
        )
        .into_any_element()
    }
}
