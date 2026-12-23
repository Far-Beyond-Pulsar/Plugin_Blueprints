//! What a multiplayer game does with a variable: which players are told its
//! value, and the custom event that runs when it changed.

use super::PropertiesRenderer;
use crate::editor::panel::BlueprintEditorPanel;
use crate::features::variables::ClassVariable;
use gpui::*;
use graphy_blueprint::VariableReplication;
use pulsar_reflection::prims::style;
use ui::button::Button;
use ui::menu::popup_menu::{PopupMenuExt as _, PopupMenuItem};
use ui::Sizable as _;

/// Writes one choice into the variable.
type Choose = fn(&mut ClassVariable, Option<String>);

impl PropertiesRenderer {
    pub(super) fn render_variable_replication(
        var: &ClassVariable,
        cx: &mut Context<BlueprintEditorPanel>,
    ) -> AnyElement {
        let text = |key: &str| rust_i18n::t!(key).to_string();
        let everyone = text("Blueprint.Properties.ReplicatedEveryone");
        let options = vec![
            (None, text("Blueprint.Properties.ReplicatedOff")),
            (Some("everyone".to_owned()), everyone),
        ];
        let chosen = (!var.replicated.is_off()).then(|| "everyone".to_owned());
        Self::variable_choice(
            "variable-replicated",
            &text("Blueprint.Properties.Replicated"),
            (options, chosen),
            &var.id,
            |var, choice| {
                var.replicated = match choice {
                    Some(_) => VariableReplication::Everyone,
                    None => VariableReplication::Off,
                };
            },
            cx,
        )
    }

    pub(super) fn render_variable_on_change(
        panel: &BlueprintEditorPanel,
        var: &ClassVariable,
        cx: &mut Context<BlueprintEditorPanel>,
    ) -> AnyElement {
        let nothing = rust_i18n::t!("Blueprint.Properties.OnChangeNothing").to_string();
        let events = panel.local_event_defs.iter();
        let events = events
            .filter(|event| event.fields.is_empty())
            .map(|event| (Some(event.uid.clone()), event.name.clone()));
        let options = std::iter::once((None, nothing)).chain(events).collect();
        Self::variable_choice(
            "variable-on-change",
            &rust_i18n::t!("Blueprint.Properties.OnChange").to_string(),
            (options, var.on_change.clone()),
            &var.id,
            |var, choice| var.on_change = choice,
            cx,
        )
    }

    /// A row with a menu of `options`; the chosen one is written into the
    /// variable with this id, wherever it is in the list by then.
    fn variable_choice(
        element: &'static str,
        label: &str,
        (options, chosen): (Vec<(Option<String>, String)>, Option<String>),
        variable: &str,
        choose: Choose,
        cx: &mut Context<BlueprintEditorPanel>,
    ) -> AnyElement {
        let shown = options.iter().find(|(value, _)| *value == chosen);
        // What it names is gone: the compiler says so too.
        let shown = shown.map_or_else(|| "?".to_owned(), |(_, label)| label.clone());
        let (panel, variable) = (cx.entity().downgrade(), variable.to_owned());
        let menu = Button::new(element)
            .label(shown)
            .dropdown_caret(true)
            .outline()
            .small()
            .popup_menu(move |menu, _, _| {
                options.iter().fold(menu, |menu, (value, label)| {
                    let (panel, variable, new) = (panel.clone(), variable.clone(), value.clone());
                    let item = PopupMenuItem::new(label.clone())
                        .checked(*value == chosen)
                        .on_click(move |_, _, cx| {
                            // The panel may be closed by now.
                            let _ = panel.update(cx, |panel, cx| {
                                panel.edit_variable(&variable, |var| choose(var, new.clone()), cx);
                            });
                        });
                    menu.item(item)
                })
            });
        style::property_row(label, menu, cx).into_any_element()
    }
}
