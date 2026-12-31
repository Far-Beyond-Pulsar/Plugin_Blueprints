use crate::editor::panel::BlueprintEditorPanel;
use crate::features::prefabs::hierarchy_item::ComponentHierarchyItem;
use gpui::*;
use std::collections::HashSet;
use std::sync::Arc;
use ui::{
    button::Button, dropdown::SearchableList, popover::Popover, v_flex, ActiveTheme,
    HierarchicalTreeView, HierarchyConfig, HierarchyLayout, IconName, Sizable,
};
pub struct PrefabHierarchyRenderer;

impl PrefabHierarchyRenderer {
    /// Get the parent index of a component from its data
    fn get_parent_index(component: &pulsar_class::prefab::PrefabComponent) -> Option<usize> {
        component
            .data
            .get("__parent_index")
            .and_then(|v| v.as_u64())
            .map(|v| v as usize)
    }

    /// Open every parent of the component at `index`, so that its row shows.
    fn expand_parents(
        collapsed: &mut HashSet<String>,
        components: &[pulsar_class::prefab::PrefabComponent],
        index: usize,
    ) {
        let parent = |i: usize| components.get(i).and_then(Self::get_parent_index);
        // Bounded, so that parents that form a loop in a damaged file end.
        for i in std::iter::successors(parent(index), |&i| parent(i)).take(components.len()) {
            if let Some(component) = components.get(i) {
                collapsed.remove(&component.slot_id);
            }
        }
    }

    /// Get all children indices of a component
    fn get_children(
        components: &[pulsar_class::prefab::PrefabComponent],
        parent_index: usize,
    ) -> Vec<usize> {
        components
            .iter()
            .enumerate()
            .filter_map(|(idx, comp)| {
                if Self::get_parent_index(comp) == Some(parent_index) {
                    Some(idx)
                } else {
                    None
                }
            })
            .collect()
    }

    pub fn render(
        panel: &mut BlueprintEditorPanel,
        cx: &mut Context<BlueprintEditorPanel>,
    ) -> impl IntoElement {
        let list = panel.prefab_component_list.clone();

        // Whatever selected it (the viewport, undo, adding), show the row.
        let components = &panel.prefab_asset.components;
        let selected = panel
            .selected_prefab_component
            .and_then(|i| Some((i, components.get(i)?.slot_id.clone())));
        let selected_id = selected.as_ref().map(|(_, id)| id.clone());
        if selected_id != panel.revealed_prefab_component {
            if let Some((index, _)) = selected {
                Self::expand_parents(&mut panel.collapsed_prefab_components, components, index);
            }
            panel.revealed_prefab_component = selected_id;
        }

        let add_popover = Popover::<SearchableList<&'static str>>::new("prefab-component-picker")
            .anchor(Corner::TopRight)
            .trigger(
                Button::new("prefab_component_add")
                    .label(rust_i18n::t!("Blueprint.Components.Add").to_string())
                    .icon(IconName::Component)
                    .small(),
            )
            .content(move |_window, _cx| list.clone())
            .into_any_element();

        v_flex()
            .size_full()
            .bg(cx.theme().background)
            .child(Self::render_hierarchy(panel, add_popover, cx))
    }

    fn render_hierarchy(
        panel: &BlueprintEditorPanel,
        add_button: AnyElement,
        cx: &mut Context<BlueprintEditorPanel>,
    ) -> impl IntoElement {
        let components = &panel.prefab_asset.components;

        // Build hierarchy items with children calculated
        let items: Vec<ComponentHierarchyItem> = components
            .iter()
            .enumerate()
            .map(|(index, component)| {
                let children_indices = Self::get_children(components, index);
                ComponentHierarchyItem {
                    panel: cx.entity().downgrade(),
                    component: component.clone(),
                    index,
                    is_selected: panel.selected_prefab_component == Some(index),
                    children_indices,
                }
            })
            .collect();

        // Calculate root IDs (components without a parent)
        let root_ids: Vec<usize> = components
            .iter()
            .enumerate()
            .filter_map(|(idx, comp)| {
                if Self::get_parent_index(comp).is_none() {
                    Some(idx)
                } else {
                    None
                }
            })
            .collect();

        let collapsed: HashSet<usize> = components
            .iter()
            .enumerate()
            .filter(|(_, c)| panel.collapsed_prefab_components.contains(&c.slot_id))
            .map(|(index, _)| index)
            .collect();

        // Capture panel entity for callbacks
        let panel_entity = cx.entity().clone();
        let panel_entity_for_toggle = panel_entity.clone();
        let panel_entity_for_drop = panel_entity.clone();

        let config = HierarchyConfig {
            items: items.into(),
            root_ids: root_ids.into(),
            layout: HierarchyLayout::Panel,

            title: None,
            header_buttons: vec![add_button],

            root_drop_zone: None,

            widget_title: None,
            widget_icon: None,
            widget_add_button: None,
            empty_message: rust_i18n::t!("Blueprint.Components.Empty").to_string(),

            // Drag-and-drop options
            disable_nesting: false, // Components CAN be nested

            // Callbacks
            is_expanded: Arc::new(move |id: &usize| !collapsed.contains(id)),
            on_toggle_expand: Arc::new(move |id: &usize, _window, cx| {
                let index = *id;
                let panel = panel_entity_for_toggle.clone();
                cx.defer(move |cx| {
                    panel.update(cx, |panel, cx| {
                        let Some(component) = panel.prefab_asset.components.get(index) else {
                            return;
                        };
                        let id = component.slot_id.clone();
                        if !panel.collapsed_prefab_components.remove(&id) {
                            panel.collapsed_prefab_components.insert(id);
                        }
                        cx.notify();
                    });
                });
            }),
            on_select: Arc::new(move |id: &usize, _window, cx| {
                let selected_id = *id;
                let panel = panel_entity.clone();
                cx.defer(move |cx| {
                    panel.update(cx, |panel, cx| {
                        panel.clear_sidebar_selections(false, false, false, true);
                        panel.clear_graph_selections(cx);
                        panel.selected_prefab_component = Some(selected_id);
                        cx.notify();
                    });
                });
            }),
            on_drop: Arc::new(
                move |payload, target_id: &usize, modifiers: &Modifiers, _window, cx| {
                    let from_index = payload.component_index;
                    let to_index = *target_id;
                    let panel = panel_entity_for_drop.clone();
                    let mods = modifiers.clone();

                    if from_index != to_index {
                        cx.defer(move |cx| {
                            panel.update(cx, |panel, cx| {
                                panel.drop_prefab_component(from_index, to_index, &mods, cx);
                                cx.notify();
                            });
                        });
                    }
                },
            ),
        };

        let content_key = config.content_key();
        HierarchicalTreeView::new(config)
            .with_list_state(panel.prefab_components_list.clone(), content_key)
            .render(cx)
    }
}

/// Collects a flat list of `(row, category?, color?, default_collapsed, order)`
/// rows into uncategorised + categorised buckets — direct port of the level
/// editor's `category_section::group_rows_by_category` so both panels group
/// reflected properties identically.
pub fn group_rows_by_category(
    rows: Vec<(
        AnyElement,
        Option<String>,
        Option<String>,
        bool,
        Option<usize>,
    )>,
) -> (
    Vec<AnyElement>,
    Vec<(String, Vec<AnyElement>, Option<String>, bool, usize)>,
) {
    let mut uncategorized: Vec<AnyElement> = Vec::new();
    let mut categorized: Vec<(String, Vec<AnyElement>, Option<String>, bool, usize)> = Vec::new();
    let mut category_index: std::collections::HashMap<String, usize> =
        std::collections::HashMap::new();

    for (row, category, category_color, default_collapsed, category_order) in rows {
        if let Some(cat) = category.filter(|c| !c.trim().is_empty()) {
            if let Some(&ix) = category_index.get(&cat) {
                let entry = &mut categorized[ix];
                entry.1.push(row);
                if entry.2.is_none() {
                    entry.2 = category_color;
                }
                entry.3 = entry.3 || default_collapsed;
                if category_order.unwrap_or(usize::MAX) < entry.4 {
                    entry.4 = category_order.unwrap_or(usize::MAX);
                }
            } else {
                let ix = categorized.len();
                category_index.insert(cat.clone(), ix);
                categorized.push((
                    cat,
                    vec![row],
                    category_color,
                    default_collapsed,
                    category_order.unwrap_or(usize::MAX),
                ));
            }
        } else {
            uncategorized.push(row);
        }
    }

    (uncategorized, categorized)
}

#[cfg(test)]
mod tests {
    use super::PrefabHierarchyRenderer;
    use pulsar_class::prefab::PrefabComponent;
    use std::collections::HashSet;

    fn component(id: &str, parent: Option<usize>) -> PrefabComponent {
        PrefabComponent {
            slot_id: id.into(),
            class_name: "Component".into(),
            enabled: true,
            data: serde_json::json!({ "__parent_index": parent }),
        }
    }

    #[test]
    fn selecting_a_child_opens_its_parents_and_nothing_else() {
        let components = [
            component("root", None),
            component("middle", Some(0)),
            component("leaf", Some(1)),
            component("other", None),
        ];
        let all = ["root", "middle", "leaf", "other"].map(String::from);
        let mut collapsed = HashSet::from(all);
        PrefabHierarchyRenderer::expand_parents(&mut collapsed, &components, 2);
        assert_eq!(collapsed, HashSet::from(["leaf", "other"].map(String::from)));
    }

    #[test]
    fn a_loop_of_parents_ends() {
        let components = [component("a", Some(1)), component("b", Some(0))];
        let mut collapsed = HashSet::new();
        PrefabHierarchyRenderer::expand_parents(&mut collapsed, &components, 0);
    }
}
