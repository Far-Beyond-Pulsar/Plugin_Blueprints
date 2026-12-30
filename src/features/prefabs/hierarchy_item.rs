//! HierarchyItem implementation for PrefabComponent (Prefab Components)
//!
//! This allows prefab components to be displayed in the HierarchicalTreeView with nesting support

use gpui::*;
use pulsar_class::prefab::PrefabComponent;
use ui::{menu::popup_menu::PopupMenu, ActiveTheme, HierarchyItem, IconName};

/// Drag payload for components
#[derive(Clone)]
pub struct ComponentDrag {
    pub component_index: usize,
    /// The component's prefab slot id (stable across reorders).
    pub slot_id: String,
    pub class_name: String,
}

/// Wrapper for PrefabComponent that implements HierarchyItem
#[derive(Clone)]
pub struct ComponentHierarchyItem {
    pub panel: WeakEntity<crate::editor::panel::BlueprintEditorPanel>,
    pub component: PrefabComponent,
    pub index: usize,
    pub is_selected: bool,
    pub children_indices: Vec<usize>,
}

impl HierarchyItem for ComponentHierarchyItem {
    type Id = usize;
    type DragPayload = ComponentDrag;

    fn id(&self) -> Self::Id {
        self.index
    }

    fn name(&self) -> String {
        self.component.class_name.clone()
    }

    fn icon(&self) -> IconName {
        IconName::Component
    }

    fn icon_color<V>(&self, cx: &Context<V>) -> Hsla
    where
        V: Render,
    {
        // Blue color for components
        cx.theme().accent
    }

    fn children_ids(&self) -> Vec<Self::Id> {
        self.children_indices.clone()
    }

    fn is_selected(&self) -> bool {
        self.is_selected
    }

    fn create_drag_payload(&self) -> Self::DragPayload {
        ComponentDrag {
            component_index: self.index,
            slot_id: self.component.slot_id.clone(),
            class_name: self.component.class_name.clone(),
        }
    }

    fn drag_drop_id(&self) -> String {
        format!("component-{}", self.index)
    }

    fn extra_row_content<V>(&self, cx: &mut Context<V>) -> Option<AnyElement>
    where
        V: Render,
    {
        use ui::{h_flex, ActiveTheme};

        Some(
            h_flex()
                .gap_1()
                .items_center()
                .child(
                    // Enabled/disabled indicator
                    div()
                        .w(px(8.0))
                        .h(px(8.0))
                        .rounded_full()
                        .bg(if self.component.enabled {
                            cx.theme().success
                        } else {
                            cx.theme().muted
                        }),
                )
                .into_any_element(),
        )
    }

    fn build_context_menu(
        &self,
        menu: PopupMenu,
        _window: &mut Window,
        _cx: &mut Context<PopupMenu>,
    ) -> PopupMenu {
        let (index, enabled) = (self.index, self.component.enabled);
        let (toggle_panel, delete_panel) = (self.panel.clone(), self.panel.clone());
        let toggle = if enabled {
            rust_i18n::t!("Blueprint.Components.Disable")
        } else {
            rust_i18n::t!("Blueprint.Components.Enable")
        };
        menu.menu_handler(toggle.to_string(), move |_window, cx| {
            let _ = toggle_panel.update(cx, |panel, cx| {
                panel.set_prefab_component_enabled(index, !enabled, cx);
                cx.notify();
            });
        })
        .menu_handler(
            rust_i18n::t!("Blueprint.Components.Delete").to_string(),
            move |_window, cx| {
                let _ = delete_panel.update(cx, |panel, cx| {
                    panel.remove_prefab_component(index, cx);
                    panel.refresh_catalog(cx);
                    cx.notify();
                });
            },
        )
    }
}

// Implement Render for ComponentDrag to show drag preview
impl Render for ComponentDrag {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        use ui::{h_flex, ActiveTheme};

        h_flex()
            .px_3()
            .py_1()
            .rounded(px(4.0))
            .bg(cx.theme().background)
            .border_1()
            .border_color(cx.theme().border)
            .text_sm()
            .text_color(cx.theme().foreground)
            .child(format!("📦 {}", self.class_name))
    }
}
