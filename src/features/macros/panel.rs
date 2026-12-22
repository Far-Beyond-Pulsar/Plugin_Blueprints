//! Macros panel - Rendering for the macros sidebar panel

use super::hierarchy_item::MacroHierarchyItem;
use gpui::*;
use std::sync::Arc;
use ui::{
    button::{Button, ButtonVariants as _},
    HierarchicalTreeView, HierarchyConfig, HierarchyLayout, IconName,
};

use crate::editor::panel::{BlueprintEditorPanel, RenameTarget};

pub struct MacrosRenderer;

impl MacrosRenderer {
    pub fn render(
        panel: &BlueprintEditorPanel,
        cx: &mut Context<BlueprintEditorPanel>,
    ) -> impl IntoElement {
        let add_button = Button::new("create-macro")
            .icon(IconName::Plus)
            .ghost()
            .compact()
            .tooltip(rust_i18n::t!("Blueprint.Macros.Create").to_string())
            .on_click(cx.listener(|panel, _, window, cx| {
                panel.create_new_local_macro(window, cx);
            }))
            .into_any_element();

        Self::render_macros_hierarchy(panel, add_button, cx)
    }

    fn render_macros_hierarchy(
        panel: &BlueprintEditorPanel,
        add_button: AnyElement,
        cx: &mut Context<BlueprintEditorPanel>,
    ) -> impl IntoElement {
        // Convert macros to hierarchy items
        let panel_entity = cx.entity().clone();
        let panel_entity_for_drop = panel_entity.clone();
        let items: Vec<MacroHierarchyItem> = panel
            .subgraphs
            .iter()
            .enumerate()
            .filter(|(_, subgraph)| subgraph.kind == graphy_blueprint::SubGraphKind::Macro)
            .map(|(index, subgraph)| {
                let is_renaming = panel.renaming_target.as_ref().map_or(
                    false,
                    |t| matches!(t, RenameTarget::Macro(id) if *id == subgraph.id),
                );
                MacroHierarchyItem {
                    subgraph: subgraph.clone(),
                    index,
                    is_selected: panel.selected_macro == Some(index),
                    panel: cx.entity().downgrade(),
                    is_renaming,
                    rename_input: if is_renaming {
                        Some(panel.rename_input.clone())
                    } else {
                        None
                    },
                }
            })
            .collect();

        let root_ids: Vec<usize> = items.iter().map(|item| item.index).collect();

        let config = HierarchyConfig {
            items: items.into(),
            root_ids: root_ids.into(),
            layout: HierarchyLayout::Panel,

            // Panel header
            title: Some(rust_i18n::t!("Blueprint.Macros.LocalHeading").to_string()),
            header_buttons: vec![add_button],

            // No root drop zone for macros
            root_drop_zone: None,

            // Widget config (not used in Panel mode)
            widget_title: None,
            widget_icon: None,
            widget_add_button: None,
            empty_message: rust_i18n::t!("Blueprint.Macros.Empty").to_string(),

            // Drag-and-drop options
            disable_nesting: true, // Macros are a flat list - no nesting

            // Callbacks - Use on_click_custom() in HierarchyItem for macro opening
            is_expanded: Arc::new(|_: &usize| false),
            on_toggle_expand: Arc::new(|_: &usize, _window, _cx| {}),
            on_select: Arc::new(move |id: &usize, window, cx| {
                let selected_id = *id;
                let panel = panel_entity.clone();
                let window_handle = window.window_handle();
                cx.defer(move |cx| {
                    let _ = cx.update_window(window_handle, |_, window, cx| {
                        panel.update(cx, |panel, cx| {
                            panel.clear_sidebar_selections(false, true, false, false);
                            panel.clear_graph_selections(cx);
                            panel.selected_macro = Some(selected_id);
                            cx.notify();

                            if let Some(macro_def) = panel.subgraphs.get(selected_id) {
                                let macro_id = macro_def.id.clone();
                                let macro_name = macro_def.name.clone();
                                panel.open_local_macro(macro_id, macro_name, window, cx);
                            }
                        });
                    });
                });
            }),
            on_drop: Arc::new(
                move |payload, target_id: &usize, _modifiers: &Modifiers, _window, cx| {
                    let from_index = payload.macro_index;
                    let to_index = *target_id;
                    let panel = panel_entity_for_drop.clone();

                    if from_index != to_index {
                        cx.defer(move |cx| {
                            panel.update(cx, |panel, cx| {
                                // Reorder macros
                                if from_index < panel.subgraphs.len()
                                    && to_index < panel.subgraphs.len()
                                {
                                    let macro_def = panel.subgraphs.remove(from_index);
                                    panel.subgraphs.insert(to_index, macro_def);
                                    cx.notify();
                                }
                            });
                        });
                    }
                },
            ),
        };

        let content_key = config.content_key();
        HierarchicalTreeView::new(config)
            .with_list_state(panel.macros_list.clone(), content_key)
            .render(cx)
    }
}
