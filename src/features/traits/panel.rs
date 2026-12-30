use gpui::prelude::*;
use gpui::*;
use ui::{
    button::{Button, ButtonVariants as _},
    dropdown::SearchableList,
    h_flex,
    popover::Popover,
    v_flex, ActiveTheme, IconName, Sizable,
};

use crate::editor::panel::BlueprintEditorPanel;

#[derive(Clone, Debug)]
pub struct TraitAssetSummary {
    /// Stable id; Blueprints reference the trait by this.
    pub id: String,
    pub path: String,
    pub name: String,
    pub display_name: String,
    pub description: String,
    /// The methods an implementer provides (supertraits' included), each of
    /// which becomes an event node in the Add menu.
    pub methods: Vec<super::events::TraitMethodSpec>,
}

/// Renderer for the Blueprint's implemented-trait sidebar tab.
pub struct ImplementedTraitsRenderer;

impl ImplementedTraitsRenderer {
    pub fn render(
        editor: &mut BlueprintEditorPanel,
        _window: &mut Window,
        cx: &mut Context<BlueprintEditorPanel>,
    ) -> impl IntoElement {
        if !editor.implemented_trait_catalog_loaded && !editor.implemented_trait_catalog_loading {
            editor.refresh_implemented_trait_catalog(cx);
        }

        let theme = cx.theme();
        let selected = editor.implemented_trait_refs();
        let catalog = editor.implemented_trait_catalog.clone();
        let catalog_error = editor.implemented_trait_catalog_error.clone();
        let status = editor.implemented_trait_status.clone();
        let picker = editor.implemented_trait_picker.clone();
        let add_trait =
            Popover::<SearchableList<TraitAssetSummary>>::new("implemented-trait-picker")
                .anchor(Corner::BottomRight)
                .trigger(
                    Button::new("implemented-trait-add")
                        .label(rust_i18n::t!("Blueprint.Traits.Add").to_string())
                        .icon(IconName::Plus)
                        .small()
                        .dropdown_caret(true)
                        .on_click(cx.listener(|editor, _, _, cx| {
                            editor.refresh_implemented_trait_catalog(cx);
                        })),
                )
                .content(move |_window, _cx| picker.clone());
        let refresh = Button::new("refresh-trait-catalog")
            .label(rust_i18n::t!("Blueprint.Common.Refresh").to_string())
            .ghost()
            .on_click(cx.listener(|editor, _, _, cx| {
                editor.rescan_implemented_trait_catalog(cx);
                cx.notify();
            }));

        v_flex()
            .size_full()
            .gap_3()
            .p_3()
            .overflow_y_scroll()
            .child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(rust_i18n::t!("Blueprint.Traits.Heading").to_string()),
                    )
                    .child(refresh),
            )
            .when_some(catalog_error, |element, error| {
                element.child(
                    div()
                        .p_2()
                        .rounded_md()
                        .bg(theme.danger.opacity(0.12))
                        .text_sm()
                        .text_color(theme.danger)
                        .child(error),
                )
            })
            .when(editor.implemented_trait_catalog_loading, |element| {
                element.child(
                    div()
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .child(rust_i18n::t!("Blueprint.Traits.Loading").to_string()),
                )
            })
            .child(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(rust_i18n::t!("Blueprint.Traits.Note").to_string()),
            )
            .child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(rust_i18n::t!("Blueprint.Traits.Assigned").to_string()),
                    )
                    .child(add_trait),
            )
            .when(selected.is_empty(), |element| {
                element.child(
                    div()
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .child(rust_i18n::t!("Blueprint.Traits.NoneImplemented").to_string()),
                )
            })
            .children(selected.iter().map(|reference| {
                let summary = catalog
                    .iter()
                    .find(|asset| &asset.id == reference || &asset.path == reference);
                let title = summary
                    .map(|asset| asset.display_name.clone())
                    .unwrap_or_else(|| {
                        rust_i18n::t!("Blueprint.Traits.Missing", reference = reference).to_string()
                    });
                let detail = summary
                    .map(|asset| format!("{} · {}", asset.name, asset.path))
                    .unwrap_or_else(|| reference.clone());
                let path = reference.clone();
                let remove = Button::new(format!("remove-trait-{}", stable_button_key(&path)))
                    .label(rust_i18n::t!("Blueprint.Common.Remove").to_string())
                    .danger()
                    .on_click(cx.listener(move |editor, _, window, cx| {
                        editor.remove_implemented_trait(&path, window, cx);
                    }));
                v_flex()
                    .gap_1()
                    .p_2()
                    .rounded_md()
                    .border_1()
                    .border_color(theme.border)
                    .child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(title))
                            .child(remove),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(detail),
                    )
            }))
            .when_some(status, |element, (status, is_error)| {
                let color = if is_error {
                    theme.danger
                } else {
                    theme.success
                };
                element.child(div().text_xs().text_color(color).child(status))
            })
    }
}

fn stable_button_key(path: &str) -> u64 {
    path.bytes().fold(14695981039346656037_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(1099511628211)
    })
}
