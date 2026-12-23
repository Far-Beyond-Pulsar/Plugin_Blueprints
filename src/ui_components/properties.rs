//! Unified multi-mode Properties panel.
//!
//! Dispatches to the appropriate detail renderer based on the current
//! selection type (prefab component, macro, event, variable, graph node,
//! or comment).  Mutual exclusivity of selection types is enforced by the
//! sidebar / graph click handlers — the renderer simply reads whichever
//! selection field is populated.

use gpui::prelude::FluentBuilder;
use gpui::*;
use pulsar_reflection::REGISTRY;
use ui::{button::ButtonVariants as _, h_flex, v_flex, ActiveTheme as _, Sizable, StyledExt};
use ui::{
    input::{InputEvent, InputState},
    scroll::ScrollbarAxis,
    IconName,
};

use self::view::CommentView;
use crate::editor::graph_canvas_panel::GraphCanvasPanel;
use crate::editor::panel::BlueprintEditorPanel;
use crate::features::prefabs::panel::group_rows_by_category;
use std::any::Any;
use std::sync::Arc;
use ui_common::inspector::{Inspector, InspectorRow};
use ui_common::inspector_model::{CardDesc, PropDesc};
use ui_common::properties_inspector;

/// Unified multi-mode Properties panel renderer.
///
/// Dispatches to the appropriate sub-renderer based on selection priority:
/// prefab component → macro → event → variable → graph node → comment → empty.
mod event_details;
mod macro_details;
mod shared_controls;
mod variable_details;
pub(crate) use shared_controls::pin_editor_type;
pub(crate) mod view;

pub struct PropertiesRenderer;

#[derive(Clone, Copy, Debug, PartialEq)]
enum SelectionKind {
    PrefabComponent,
    Macro,
    Event,
    Variable,
    GraphNode(usize),
    Comment(usize),
    ZipTie(usize),
    Multi,
    None,
}

impl PropertiesRenderer {
    pub fn render(
        panel: &mut BlueprintEditorPanel,
        window: &mut Window,
        cx: &mut Context<BlueprintEditorPanel>,
    ) -> impl IntoElement {
        let active_canvas = panel.active_canvas().cloned();
        if let Some(canvas) = active_canvas.as_ref() {
            canvas.update(cx, |canvas, cx| {
                canvas.sync_comment_inspector_state(window, cx)
            });
            let (name, input) = {
                let canvas = canvas.read(cx);
                (
                    canvas.comment_caret_name(cx),
                    canvas.comment_text_input.clone(),
                )
            };
            if let Some(name) = name {
                panel.share.caret(&input, &name, window, cx);
            }
        }

        let selection_kind = Self::active_selection_kind(panel, &active_canvas, cx);

        if matches!(selection_kind, SelectionKind::GraphNode(_)) {
            if let Some(canvas) = active_canvas {
                return canvas.update(cx, |canvas, cx| {
                    Self::render_selected_node_properties(canvas, window, cx)
                });
            }
        }

        v_flex()
            .size_full()
            .bg(cx.theme().sidebar)
            .child(Self::render_header(selection_kind, cx))
            .child(
                v_flex().flex_1().overflow_hidden().child(
                    div()
                        .size_full()
                        .p_3()
                        .scrollable(ScrollbarAxis::Vertical)
                        .child(Self::render_properties_content(panel, window, cx)),
                ),
            )
            .into_any_element()
    }

    fn active_selection_kind(
        panel: &BlueprintEditorPanel,
        active_canvas: &Option<Entity<GraphCanvasPanel>>,
        cx: &Context<BlueprintEditorPanel>,
    ) -> SelectionKind {
        if panel.selected_prefab_component.is_some() {
            return SelectionKind::PrefabComponent;
        }
        if panel.selected_macro.is_some() {
            return SelectionKind::Macro;
        }
        if panel.selected_event.is_some() {
            return SelectionKind::Event;
        }
        if panel.selected_variable.is_some() {
            return SelectionKind::Variable;
        }
        if let Some(canvas) = active_canvas {
            let canvas = canvas.read(cx);
            let n = canvas.selected_nodes(cx).len();
            let c = canvas.selected_comments(cx).len();
            let t = canvas.selected_ties(cx).len();
            if n > 1 || (n > 0 && (c > 0 || t > 0)) || c > 1 || (c > 0 && t > 0) || t > 1 {
                return SelectionKind::Multi;
            }
            if n == 1 {
                return SelectionKind::GraphNode(1);
            }
            if c == 1 {
                return SelectionKind::Comment(1);
            }
            if t == 1 {
                return SelectionKind::ZipTie(1);
            }
        }
        SelectionKind::None
    }

    fn render_header(
        selection_kind: SelectionKind,
        cx: &Context<BlueprintEditorPanel>,
    ) -> impl IntoElement {
        let badge = match &selection_kind {
            SelectionKind::PrefabComponent => {
                rust_i18n::t!("Blueprint.Properties.Component").to_string()
            }
            SelectionKind::Macro => rust_i18n::t!("Blueprint.Properties.Macro").to_string(),
            SelectionKind::Event => rust_i18n::t!("Blueprint.Common.Event").to_string(),
            SelectionKind::Variable => rust_i18n::t!("Blueprint.Common.Variable").to_string(),
            SelectionKind::GraphNode(_) => rust_i18n::t!("Blueprint.Properties.Node").to_string(),
            SelectionKind::Comment(_) => rust_i18n::t!("Blueprint.Common.Comment").to_string(),
            SelectionKind::ZipTie(_) => rust_i18n::t!("Blueprint.Properties.ZipTie").to_string(),
            SelectionKind::Multi => rust_i18n::t!("Blueprint.Properties.Multiple").to_string(),
            SelectionKind::None => rust_i18n::t!("Blueprint.Properties.None").to_string(),
        };

        let has_selection = !matches!(selection_kind, SelectionKind::None);

        properties_inspector::render_header(
            rust_i18n::t!("Blueprint.Panel.Properties").to_string(),
            has_selection,
            badge,
            "properties-more",
            cx,
        )
    }

    fn render_properties_content(
        panel: &mut BlueprintEditorPanel,
        window: &mut Window,
        cx: &mut Context<BlueprintEditorPanel>,
    ) -> AnyElement {
        // ── Prefab component selected ──────────────────────────────────────
        if let Some(index) = panel.selected_prefab_component {
            return Self::render_prefab_component_properties(panel, index, window, cx);
        }

        // ── Macro selected ─────────────────────────────────────────────────
        if let Some(index) = panel.selected_macro {
            return Self::render_macro_details(panel, index, window, cx);
        }

        // ── Event selected ─────────────────────────────────────────────────
        if let Some(index) = panel.selected_event {
            return Self::render_event_details(panel, index, window, cx);
        }

        // ── Variable selected ──────────────────────────────────────────────
        if let Some(index) = panel.selected_variable {
            return Self::render_variable_details(panel, index, cx);
        }

        let active_canvas_opt = panel.active_canvas().cloned();
        let canvas_ref = active_canvas_opt.as_ref().map(|c| c.read(cx));
        let Some(canvas) = canvas_ref else {
            return Self::render_empty_state(cx);
        };

        let sel_nodes = canvas.selected_nodes(cx);
        let sel_comments = canvas.selected_comments(cx);
        let sel_ties = canvas.selected_ties(cx);
        let sel_count = sel_nodes.len();
        let com_count = sel_comments.len();

        if sel_ties.len() == 1 && sel_count == 0 && com_count == 0 {
            if let Some(active_canvas) = active_canvas_opt.clone() {
                let index = sel_ties[0];
                let input = active_canvas.update(cx, |canvas, cx| {
                    canvas.sync_zip_tie_length_input(index, window, cx)
                });
                let name = format!("graphs/{}/ties/{index}", active_canvas.read(cx).id);
                panel.share.caret(&input, &name, window, cx);
                return Self::render_zip_tie_properties(&active_canvas, index, input, cx);
            }
        }

        // ── Single comment selected ──────────────────────────────────────
        if com_count == 1 && sel_count == 0 && sel_ties.is_empty() {
            let selected_comment = canvas.comment_view(sel_comments[0], cx);
            if let Some(comment) = selected_comment {
                return Self::render_comment_properties(panel, &comment, window, cx);
            }
            return Self::render_empty_state(cx);
        }

        // ── Multi-selection ───────────────────────────────────────────────
        if sel_count + com_count + sel_ties.len() > 1 {
            return Self::render_multi_selection_state(sel_count, com_count, sel_ties.len(), cx);
        }

        // ── Nothing selected ──────────────────────────────────────────────
        Self::render_empty_state(cx)
    }

    // ── Prefab component properties ──────────────────────────────────────────

    fn render_prefab_component_properties(
        panel: &mut BlueprintEditorPanel,
        index: usize,
        window: &mut Window,
        cx: &mut Context<BlueprintEditorPanel>,
    ) -> AnyElement {
        let Some(component) = panel.prefab_asset.components.get(index).cloned() else {
            return Self::render_empty_state(cx);
        };

        let class_name = component.class_name.clone();
        let state_key = format!("{}#{}", index, class_name);
        let mut missing_in_registry = false;
        let mut row_data: Vec<(
            AnyElement,
            Option<String>,
            Option<String>,
            bool,
            Option<usize>,
        )> = Vec::new();

        if let Some(instance) = REGISTRY.create_instance(&class_name) {
            for prop in instance.get_properties() {
                let current_value = component
                    .data
                    .as_object()
                    .and_then(|obj| obj.get(prop.name))
                    .cloned()
                    .unwrap_or_else(|| {
                        let default_value = (prop.getter)(instance.as_ref());
                        pulsar_reflection::RUNTIME_TYPE_REGISTRY
                            .serialize_json_for_any(default_value.as_ref())
                            .unwrap_or(serde_json::json!(null))
                    });

                let current_any: Box<dyn Any> = if current_value.is_null() {
                    Box::new(())
                } else {
                    pulsar_reflection::RUNTIME_TYPE_REGISTRY
                        .deserialize_json_for_type(prop.type_info, current_value.clone())
                        .unwrap_or_else(|_| Box::new(()))
                };

                let panel_for_wb = cx.entity().clone();
                let prop_name_for_wb = prop.name.to_string();
                let write_back = Arc::new(
                    move |new_val: Box<dyn Any + Send>, _window: &mut Window, cx: &mut App| {
                        if let Ok(json) = pulsar_reflection::RUNTIME_TYPE_REGISTRY
                            .serialize_json_for_any(new_val.as_ref())
                        {
                            panel_for_wb.update(cx, |panel, cx| {
                                panel.update_prefab_component_property(
                                    index,
                                    &prop_name_for_wb,
                                    json,
                                );
                                // The class's events follow what its components name
                                // (a mapping, a graph): the palette is rebuilt from the
                                // edited prefab (a cached read).
                                panel.refresh_catalog(cx);
                                cx.notify();
                            });
                        }
                    },
                );

                let row = ui_common::render_property_row_runtime(
                    &mut panel.prefab_property_state,
                    "prefab",
                    &state_key,
                    &class_name,
                    &prop.display_name,
                    prop.name,
                    prop.type_info,
                    current_any.as_ref(),
                    write_back,
                    window,
                    cx,
                );

                row_data.push((
                    row,
                    prop.category.map(str::to_string),
                    prop.category_color.map(str::to_string),
                    prop.category_default_collapsed,
                    prop.category_order,
                ));
            }
        } else {
            missing_in_registry = true;
        }

        Self::render_card(
            [
                h_flex()
                    .w_full()
                    .p_3()
                    .gap_2()
                    .items_center()
                    .child(ui::Icon::new(IconName::Component).size(px(16.0)))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(cx.theme().foreground)
                            .child(class_name.clone()),
                    )
                    .into_any_element(),
                if missing_in_registry {
                    div()
                        .w_full()
                        .px_3()
                        .pb_3()
                        .text_sm()
                        .text_color(cx.theme().warning)
                        .child(rust_i18n::t!("Blueprint.Properties.ClassMissing").to_string())
                        .into_any_element()
                } else {
                    let (mut uncategorized, categorized) = group_rows_by_category(row_data);
                    let category_elements =
                        Self::render_categorized_rows(panel, index, categorized, cx);
                    uncategorized.extend(category_elements);

                    v_flex()
                        .w_full()
                        .p_3()
                        .gap_2()
                        .children(uncategorized)
                        .into_any_element()
                },
            ],
            cx,
        )
        .into_any_element()
    }

    fn render_categorized_rows(
        panel: &BlueprintEditorPanel,
        component_index: usize,
        mut categorized_rows: Vec<(String, Vec<AnyElement>, Option<String>, bool, usize)>,
        cx: &mut Context<BlueprintEditorPanel>,
    ) -> Vec<AnyElement> {
        categorized_rows.sort_by_key(|(_, _, _, _, order)| *order);

        categorized_rows
            .into_iter()
            .map(
                |(category_name, category_rows, category_color_hex, default_collapsed, _)| {
                    let category_key = (component_index, category_name.clone());

                    let is_collapsed = if panel.prefab_collapsed_categories.contains(&category_key)
                    {
                        true
                    } else if panel.prefab_expanded_categories.contains(&category_key) {
                        false
                    } else {
                        default_collapsed
                    };

                    let toggle_key = category_key.clone();
                    let was_collapsed = is_collapsed;
                    let accent = category_color_hex
                        .as_deref()
                        .and_then(crate::features::viewport::coordinates::parse_hex_color);

                    div()
                        .w_full()
                        .pb(px(8.0))
                        .child(
                            h_flex()
                                .w_full()
                                .items_stretch()
                                .gap_1p5()
                                .child(
                                    div()
                                        .w(px(3.0))
                                        .rounded_full()
                                        .flex_shrink_0()
                                        .when_some(accent, |el, color| el.bg(color.opacity(0.85)))
                                        .when(accent.is_none(), |el| {
                                            el.bg(cx.theme().muted.opacity(0.35))
                                        }),
                                )
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .gap_1()
                                        .child(
                                            h_flex()
                                                .w_full()
                                                .items_center()
                                                .justify_between()
                                                .cursor_pointer()
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(
                                                        move |this, _event, _window, cx| {
                                                            if was_collapsed {
                                                                this.prefab_collapsed_categories
                                                                    .remove(&toggle_key);
                                                                this.prefab_expanded_categories
                                                                    .insert(toggle_key.clone());
                                                            } else {
                                                                this.prefab_expanded_categories
                                                                    .remove(&toggle_key);
                                                                this.prefab_collapsed_categories
                                                                    .insert(toggle_key.clone());
                                                            }
                                                            cx.notify();
                                                        },
                                                    ),
                                                )
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .when_some(accent, |el, color| {
                                                            el.text_color(color)
                                                        })
                                                        .when(accent.is_none(), |el| {
                                                            el.text_color(
                                                                cx.theme().muted_foreground,
                                                            )
                                                        })
                                                        .child(category_name),
                                                )
                                                .child(
                                                    ui::Icon::new(if is_collapsed {
                                                        IconName::ChevronRight
                                                    } else {
                                                        IconName::ChevronDown
                                                    })
                                                    .xsmall()
                                                    .when_some(accent, |el, color| {
                                                        el.text_color(color)
                                                    })
                                                    .when(accent.is_none(), |el| {
                                                        el.text_color(cx.theme().muted_foreground)
                                                    }),
                                                ),
                                        )
                                        .when(!is_collapsed, |el| el.children(category_rows)),
                                ),
                        )
                        .into_any_element()
                },
            )
            .collect()
    }

    // ── Macro details (editable pins) ────────────────────────────────────────

    fn render_variable_details(
        panel: &BlueprintEditorPanel,
        index: usize,
        cx: &mut Context<BlueprintEditorPanel>,
    ) -> AnyElement {
        let Some(var) = panel.class_variables.get(index) else {
            return Self::render_empty_state(cx);
        };

        v_flex()
            .gap_3()
            // Title card
            .child(Self::render_card(
                [
                    h_flex()
                        .w_full()
                        .p_3()
                        .gap_3()
                        .items_center()
                        .child(
                            ui::Icon::new(IconName::Component)
                                .size(px(18.0))
                                .text_color(cx.theme().info),
                        )
                        .child(
                            div()
                                .text_lg()
                                .font_bold()
                                .text_color(cx.theme().foreground)
                                .child(var.name.clone()),
                        )
                        .into_any_element(),
                    div()
                        .w_full()
                        .px_3()
                        .pb_3()
                        .child(
                            div()
                                .px_2()
                                .py_1()
                                .rounded(px(4.0))
                                .bg(cx.theme().info.opacity(0.15))
                                .border_1()
                                .border_color(cx.theme().info.opacity(0.3))
                                .text_xs()
                                .font_semibold()
                                .text_color(cx.theme().info)
                                .child(rust_i18n::t!("Blueprint.Common.Variable").to_string()),
                        )
                        .into_any_element(),
                ],
                cx,
            ))
            // Variable Info card
            .child(Self::render_card(
                [
                    Self::render_section_header(
                        &rust_i18n::t!("Blueprint.Properties.VariableInfo").to_string(),
                        IconName::Info,
                        cx,
                    )
                    .px_3()
                    .pt_3()
                    .into_any_element(),
                    v_flex()
                        .w_full()
                        .p_3()
                        .gap_2p5()
                        .child(Self::render_info_row(
                            &rust_i18n::t!("Blueprint.Common.Type").to_string(),
                            &var.var_type,
                            cx,
                        ))
                        .child(Self::render_info_row(
                            &rust_i18n::t!("Blueprint.Properties.DefaultValue").to_string(),
                            &var.default_value.clone().unwrap_or_else(|| "—".to_string()),
                            cx,
                        ))
                        .child(Self::render_variable_replication(var, cx))
                        .child(Self::render_variable_on_change(panel, var, cx))
                        .into_any_element(),
                ],
                cx,
            ))
            .into_any_element()
    }

    fn render_selected_node_properties(
        canvas: &mut GraphCanvasPanel,
        window: &mut Window,
        cx: &mut Context<GraphCanvasPanel>,
    ) -> AnyElement {
        let Some(node) = canvas
            .selected_nodes(cx)
            .first()
            .and_then(|id| canvas.node_view(id, cx))
        else {
            return Self::render_empty_state(cx);
        };
        let mut fields = Vec::new();
        if crate::features::events::asset_events::family_of_node_type(&node.definition_id)
            .and_then(|id| canvas.bp_profile.event_family(id))
            .is_some()
        {
            fields.push(PropDesc::graph_field(
                "parameters",
                rust_i18n::t!("Blueprint.Properties.EventParameters").to_string(),
                &rust_i18n::t!("Blueprint.Common.Event").to_string(),
                0,
                false,
            ));
        }
        fields.extend(node.inputs.iter().map(|pin| {
            PropDesc::graph_field(
                &pin.id,
                Self::format_property_name(&pin.name),
                &rust_i18n::t!("Blueprint.Common.Inputs").to_string(),
                1,
                false,
            )
        }));
        fields.extend(node.outputs.iter().map(|pin| {
            PropDesc::graph_field(
                &pin.id,
                Self::format_property_name(&pin.name),
                &rust_i18n::t!("Blueprint.Common.Outputs").to_string(),
                2,
                true,
            )
        }));
        let mut keys: Vec<_> = node
            .properties
            .keys()
            .filter(|key| !node.inputs.iter().any(|pin| &pin.id == *key))
            .collect();
        keys.sort_unstable();
        fields.extend(keys.into_iter().map(|key| {
            PropDesc::graph_field(
                key,
                Self::format_property_name(key),
                &rust_i18n::t!("Blueprint.Panel.Properties").to_string(),
                3,
                false,
            )
        }));
        // The names are what `render_inspector_row` matches; labels are drawn.
        let info = rust_i18n::t!("Blueprint.Properties.NodeInfo").to_string();
        fields.extend(
            [
                (
                    "Node ID",
                    rust_i18n::t!("Blueprint.Properties.NodeId").to_string(),
                ),
                (
                    "Position",
                    rust_i18n::t!("Blueprint.Common.Position").to_string(),
                ),
                ("Size", rust_i18n::t!("Blueprint.Common.Size").to_string()),
            ]
            .map(|(name, label)| PropDesc::graph_field(name, label, &info, 4, true)),
        );
        let card = CardDesc {
            key: node.definition_id.clone(),
            title: node.title.clone(),
            props: fields,
            custom: false,
            note: None,
        };
        canvas.inspected_node = Some(Arc::new(node));
        let inspector = canvas.node_inspector.get_or_insert_with(|| {
            Inspector::new(
                "blueprint-node-details",
                ui_common::inspector::SearchPlaceholder::Translated(|| {
                    rust_i18n::t!("Blueprint.Panel.SearchNodeProperties").into_owned()
                }),
                0,
                |this: &mut GraphCanvasPanel| {
                    this.node_inspector
                        .as_mut()
                        .expect("node inspector initialized")
                },
                window,
                cx,
            )
        });
        inspector.set_cards(vec![card]);
        inspector.render(Self::render_inspector_row, cx)
    }

    fn render_inspector_row(
        canvas: &mut GraphCanvasPanel,
        row: InspectorRow,
        window: &mut Window,
        cx: &mut Context<GraphCanvasPanel>,
    ) -> AnyElement {
        let InspectorRow::Property { card, prop } = row else {
            return div().into_any_element();
        };
        let Some(node) = canvas.inspected_node.clone() else {
            return div().into_any_element();
        };
        let Some(field) = canvas
            .node_inspector
            .as_ref()
            .and_then(|i| i.card(card))
            .and_then(|c| c.props.get(prop))
            .cloned()
        else {
            return div().into_any_element();
        };
        let entity = cx.entity();
        let element = match field.category.as_deref() {
            Some(c) if c == rust_i18n::t!("Blueprint.Common.Event") => {
                crate::features::events::asset_events::family_of_node_type(&node.definition_id)
                    .and_then(|id| canvas.bp_profile.event_family(id))
                    .map(|family| Self::render_family_params(&entity, &family, &node, cx))
            }
            Some(c) if c == rust_i18n::t!("Blueprint.Common.Inputs") => node
                .inputs
                .iter()
                .find(|pin| pin.id == field.name)
                .map(|pin| {
                    Self::render_input_pin_row(canvas, &entity, &node, pin, false, window, cx)
                }),
            Some(c) if c == rust_i18n::t!("Blueprint.Common.Outputs") => node
                .outputs
                .iter()
                .find(|pin| pin.id == field.name)
                .map(|pin| Self::render_pin_row(pin, cx).into_any_element()),
            Some(c) if c == rust_i18n::t!("Blueprint.Panel.Properties") => {
                node.properties.get(&field.name).map(|value| {
                    Self::render_property_field(&field.name, value, cx).into_any_element()
                })
            }
            Some(c) if c == rust_i18n::t!("Blueprint.Properties.NodeInfo") => {
                let value = match field.name.as_str() {
                    "Node ID" => node.id.clone(),
                    "Position" => format!("({:.0}, {:.0})", node.position.x, node.position.y),
                    _ => format!("{:.0} × {:.0} px", node.size.width, node.size.height),
                };
                Some(Self::render_info_row(&field.display_name, &value, cx).into_any_element())
            }
            _ => None,
        };
        let element = element.unwrap_or_else(|| div().into_any_element());
        canvas
            .node_inspector
            .as_ref()
            .expect("node inspector initialized")
            .wrap_row(card, prop, element, cx)
    }

    fn render_zip_tie_properties(
        canvas: &Entity<GraphCanvasPanel>,
        index: usize,
        input: Entity<InputState>,
        cx: &mut Context<BlueprintEditorPanel>,
    ) -> AnyElement {
        let Some((wire_count, position)) = canvas
            .read(cx)
            .graph(cx)
            .zip_ties
            .get(index)
            .map(|tie| (tie.wires.len(), (tie.position.x, tie.position.y)))
        else {
            return Self::render_empty_state(cx).into_any_element();
        };
        Self::render_card(
            [
                Self::render_section_header(
                    &rust_i18n::t!("Blueprint.Properties.ZipTie").to_string(),
                    IconName::Link,
                    cx,
                )
                .px_3()
                .pt_3()
                .into_any_element(),
                v_flex()
                    .w_full()
                    .p_3()
                    .gap_3()
                    .child(
                        v_flex()
                            .gap_2()
                            .child(
                                div()
                                    .text_xs()
                                    .font_semibold()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(
                                        rust_i18n::t!("Blueprint.Properties.StraightLength")
                                            .to_string(),
                                    ),
                            )
                            .child(div().w_full().child(input)),
                    )
                    .child(Self::render_info_row(
                        &rust_i18n::t!("Blueprint.Properties.ClampedWires").to_string(),
                        &wire_count.to_string(),
                        cx,
                    ))
                    .child(Self::render_info_row(
                        &rust_i18n::t!("Blueprint.Common.Position").to_string(),
                        &format!("({:.1}, {:.1})", position.0, position.1),
                        cx,
                    ))
                    .into_any_element(),
            ],
            cx,
        )
        .into_any_element()
    }

    fn render_comment_properties(
        panel: &BlueprintEditorPanel,
        comment: &CommentView,
        window: &mut Window,
        cx: &mut Context<BlueprintEditorPanel>,
    ) -> AnyElement {
        let active_canvas = panel.active_canvas().cloned();
        let comment_color = comment.color;
        let mut color_picker = None;
        let mut comment_text_input = None;

        if let Some(canvas) = active_canvas {
            comment_text_input = Some(canvas.read(cx).comment_text_input.clone());
            let (index, id) = (comment.index, comment.id.clone());
            color_picker = Some(canvas.update(cx, |canvas, cx| {
                canvas.comment_picker(index, &id, window, cx)
            }));
        }

        // Keep the picker controls initialized from the selected comment.
        if let Some(picker) = color_picker.as_ref() {
            if picker.read(cx).value() != Some(comment_color) {
                picker.update(cx, |picker, cx| picker.set_value(comment_color, window, cx));
            }
        }

        v_flex()
            .gap_3()
            // Title card
            .child(Self::render_card(
                [
                    h_flex()
                        .w_full()
                        .p_3()
                        .gap_3()
                        .items_center()
                        .child(
                            ui::Icon::new(IconName::Info)
                                .size(px(18.0))
                                .text_color(cx.theme().info),
                        )
                        .child(
                            div()
                                .text_lg()
                                .font_bold()
                                .text_color(cx.theme().foreground)
                                .child(comment.text.clone()),
                        )
                        .into_any_element(),
                    div()
                        .w_full()
                        .px_3()
                        .pb_3()
                        .child(
                            div()
                                .px_2()
                                .py_1()
                                .rounded(px(4.0))
                                .bg(comment_color.opacity(0.15))
                                .border_1()
                                .border_color(comment_color.opacity(0.3))
                                .text_xs()
                                .font_semibold()
                                .text_color(comment_color)
                                .child(rust_i18n::t!("Blueprint.Common.Comment").to_string()),
                        )
                        .into_any_element(),
                ],
                cx,
            ))
            // Comment Properties card
            .child(Self::render_card(
                [
                    Self::render_section_header(&rust_i18n::t!("Blueprint.Properties.CommentProperties").to_string(), IconName::Settings, cx)
                        .px_3()
                        .pt_3()
                        .into_any_element(),
                    v_flex()
                        .w_full()
                        .p_3()
                        .gap_3()
                        .child(
                            v_flex()
                                .gap_2()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_semibold()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(rust_i18n::t!("Blueprint.Common.Name").to_string()),
                                )
                                .child(
                                    comment_text_input
                                        .map(|input| div().w_full().child(input).into_any_element())
                                        .unwrap_or_else(|| {
                                            div()
                                                .w_full()
                                                .text_sm()
                                                .text_color(cx.theme().muted_foreground)
                                                .child(rust_i18n::t!("Blueprint.Properties.NoCommentEditor").to_string())
                                                .into_any_element()
                                        }),
                                ),
                        )
                        .child(
                            v_flex()
                                .gap_2()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_semibold()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(rust_i18n::t!("Blueprint.Common.Color").to_string()),
                                )
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            div()
                                                .w(px(24.0))
                                                .h(px(24.0))
                                                .rounded(px(4.0))
                                                .border_1()
                                                .border_color(cx.theme().border)
                                                .bg(comment_color)
                                                .into_any_element(),
                                        )
                                        .child(
                                            color_picker
                                                .map(|picker| {
                                                    div()
                                                        .w_full()
                                                        .child(ui::color_picker::ColorPicker::new(
                                                            &picker,
                                                        ))
                                                        .into_any_element()
                                                })
                                                .unwrap_or_else(|| {
                                                    div()
                                                        .text_xs()
                                                        .text_color(cx.theme().muted_foreground)
                                                        .child(rust_i18n::t!("Blueprint.Properties.NoColorPicker").to_string())
                                                        .into_any_element()
                                                }),
                                        ),
                                ),
                        )
                        .into_any_element(),
                ],
                cx,
            ))
            // Comment Info card
            .child(Self::render_card(
                [
                    Self::render_section_header(&rust_i18n::t!("Blueprint.Properties.CommentInfo").to_string(), IconName::Info, cx)
                        .px_3()
                        .pt_3()
                        .into_any_element(),
                    v_flex()
                        .w_full()
                        .p_3()
                        .gap_2p5()
                        .child(Self::render_info_row(&rust_i18n::t!("Blueprint.Properties.CommentId").to_string(), &comment.id, cx))
                        .child(Self::render_info_row(
                            &rust_i18n::t!("Blueprint.Common.Position").to_string(),
                            &format!("({:.0}, {:.0})", comment.position.x, comment.position.y),
                            cx,
                        ))
                        .child(Self::render_info_row(
                            &rust_i18n::t!("Blueprint.Common.Size").to_string(),
                            &format!("{:.0} × {:.0} px", comment.size.width, comment.size.height),
                            cx,
                        ))
                        .child(Self::render_info_row(
                            &rust_i18n::t!("Blueprint.Properties.ContainedNodes").to_string(),
                            &comment.contained_node_ids.len().to_string(),
                            cx,
                        ))
                        .into_any_element(),
                ],
                cx,
            ))
            .into_any_element()
    }
}
