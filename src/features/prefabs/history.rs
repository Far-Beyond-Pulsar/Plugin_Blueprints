//! Undo entries for the class's components: values, places in the view,
//! adding, removing, turning on and off, nesting and order.
//!
//! An entry keeps the components it changed as they were before and after,
//! by slot. Others may edit the same class in a session, so a step takes back
//! only what is still as the edit left it.

use std::time::{Duration, Instant};

use pulsar_class::prefab::PrefabComponent;
use serde_json::Value;

/// How long after an edit the next one of the same value still belongs to it
/// (a drag, a burst of typing), as in the other editors.
const GESTURE: Duration = Duration::from_millis(900);

/// The components an edit changed, on one side of it.
#[derive(Clone, Debug, PartialEq)]
struct Side {
    /// Every slot, in order.
    order: Vec<String>,
    /// The components that differ from the other side.
    changed: Vec<PrefabComponent>,
}

impl Side {
    fn get(&self, slot: &str) -> Option<&PrefabComponent> {
        self.changed.iter().find(|c| c.slot_id == slot)
    }
}

/// One undoable edit of the class's components.
#[derive(Clone, Debug)]
pub struct ComponentEdit {
    /// A key of the locale files, translated when shown.
    label: &'static str,
    /// The value the edit sets: the slot and the property. Edits of one value
    /// in quick succession are one step.
    value: Option<(String, String)>,
    at: Instant,
    /// Its place among the editor's edits ([`crate::features::undo`]).
    pub(crate) order: u64,
    before: Side,
    after: Side,
}

impl ComponentEdit {
    /// The edit that made `after` of `before`; `None` when nothing changed.
    pub fn between(
        label: &'static str,
        value: Option<(String, String)>,
        before: &[PrefabComponent],
        after: &[PrefabComponent],
    ) -> Option<Self> {
        if before == after {
            return None;
        }
        let side = |own: &[PrefabComponent], other: &[PrefabComponent]| Side {
            order: own.iter().map(|c| c.slot_id.clone()).collect(),
            changed: own
                .iter()
                .filter(|c| other.iter().find(|o| o.slot_id == c.slot_id) != Some(*c))
                .cloned()
                .collect(),
        };
        Some(Self {
            label,
            value,
            at: Instant::now(),
            order: crate::features::undo::next_order(),
            before: side(before, after),
            after: side(after, before),
        })
    }

    /// Takes the edit back in `components`, or makes it again when `forward`.
    /// `false`, with nothing changed, when it no longer can: what it added,
    /// removed or moved was changed around it since.
    pub fn step(&self, components: &mut Vec<PrefabComponent>, forward: bool) -> bool {
        let (from, to) = if forward {
            (&self.before, &self.after)
        } else {
            (&self.after, &self.before)
        };
        let restore = |component: &mut PrefabComponent| {
            let slot = component.slot_id.as_str();
            if let (Some(from), Some(to)) = (from.get(slot), to.get(slot)) {
                take(&mut component.data, &from.data, &to.data);
                if component.enabled == from.enabled {
                    component.enabled = to.enabled;
                }
            }
        };
        if from.order == to.order {
            components.iter_mut().for_each(restore);
            return true;
        }
        // A component's parent is a position, so a list that others changed
        // meanwhile cannot take the old positions back.
        if !components.iter().map(|c| &c.slot_id).eq(&from.order) {
            return false;
        }
        let made: Option<Vec<_>> = to
            .order
            .iter()
            .map(
                |slot| match components.iter().find(|c| c.slot_id == *slot) {
                    Some(component) => {
                        let mut component = component.clone();
                        restore(&mut component);
                        Some(component)
                    }
                    None => to.get(slot).cloned(),
                },
            )
            .collect();
        match made {
            Some(made) => {
                *components = made;
                true
            }
            None => false,
        }
    }
}

/// Bring `current` from `from` to `to`, except where it is no longer `from`.
fn take(current: &mut Value, from: &Value, to: &Value) {
    if from == to {
        return;
    }
    if current == from {
        *current = to.clone();
        return;
    }
    let (Value::Object(current), Value::Object(from), Value::Object(to)) = (current, from, to)
    else {
        return;
    };
    for (key, old) in from {
        match (current.get_mut(key), to.get(key)) {
            (Some(value), Some(new)) => take(value, old, new),
            (Some(value), None) if value == old => {
                current.remove(key);
            }
            _ => {}
        }
    }
    for (key, new) in to {
        if !from.contains_key(key) && !current.contains_key(key) {
            current.insert(key.clone(), new.clone());
        }
    }
}

impl plugin_editor_api::UndoEntry for ComponentEdit {
    fn label(&self) -> String {
        rust_i18n::t!(self.label).into_owned()
    }

    fn merge(&mut self, next: &Self) -> bool {
        let one_gesture = self.value.is_some()
            && self.value == next.value
            && next.at.saturating_duration_since(self.at) < GESTURE;
        if one_gesture {
            self.at = next.at;
            self.order = next.order;
            self.after = next.after.clone();
        }
        one_gesture
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use plugin_editor_api::UndoEntry as _;
    use serde_json::json;

    fn component(slot: &str, data: Value) -> PrefabComponent {
        PrefabComponent {
            slot_id: slot.to_owned(),
            class_name: "Lamp".to_owned(),
            enabled: true,
            data,
        }
    }

    fn edit(before: &[PrefabComponent], after: &[PrefabComponent]) -> ComponentEdit {
        ComponentEdit::between("Blueprint.Undo.EditComponent", None, before, after).unwrap()
    }

    fn lamp(color: Value, intensity: f64) -> PrefabComponent {
        let data = json!({ "color": { "color": color }, "intensity": { "intensity": intensity } });
        component("lamp", data)
    }

    #[test]
    fn a_value_goes_back_and_forth() {
        let (white, red) = (
            vec![lamp(json!([1, 1, 1]), 5.0)],
            vec![lamp(json!([1, 0, 0]), 5.0)],
        );
        let edit = edit(&white, &red);
        let mut now = red.clone();
        assert!(edit.step(&mut now, false));
        assert_eq!(now, white);
        assert!(edit.step(&mut now, true));
        assert_eq!(now, red);
        assert!(ComponentEdit::between("", None, &red, &red).is_none());
    }

    #[test]
    fn a_step_leaves_what_someone_else_changed_since() {
        let edit = edit(
            &[lamp(json!([1, 1, 1]), 5.0)],
            &[lamp(json!([1, 0, 0]), 5.0)],
        );
        // Another value of the same component.
        let mut now = vec![lamp(json!([1, 0, 0]), 9.0)];
        assert!(edit.step(&mut now, false));
        assert_eq!(now, [lamp(json!([1, 1, 1]), 9.0)]);
        // The same value.
        let mut now = vec![lamp(json!([0, 0, 1]), 5.0)];
        assert!(edit.step(&mut now, false));
        assert_eq!(now, [lamp(json!([0, 0, 1]), 5.0)]);
    }

    #[test]
    fn a_removed_component_comes_back_with_what_was_under_it() {
        let under = |parent: u64| json!({ pulsar_class::PARENT_INDEX_KEY: parent });
        let before = vec![
            component("post", json!({})),
            component("arm", under(0)),
            component("bulb", under(1)),
        ];
        let mut asset = pulsar_class::PrefabAsset {
            components: before.clone(),
            ..Default::default()
        };
        asset.remove_component(1);
        let edit = edit(&before, &asset.components);
        let after = asset.components.clone();
        assert!(edit.step(&mut asset.components, false));
        assert_eq!(asset.components, before);
        assert!(edit.step(&mut asset.components, true));
        assert_eq!(asset.components, after);

        // Someone added a component: the old positions no longer hold.
        asset.components.push(component("other", json!({})));
        let now = asset.components.clone();
        assert!(!edit.step(&mut asset.components, false));
        assert_eq!(asset.components, now);
    }

    #[test]
    fn a_drag_of_one_value_is_one_step() {
        let of = |value: &str, from: f64, to: f64| {
            let value = Some(("lamp".to_owned(), value.to_owned()));
            let side = |intensity| [lamp(json!([1, 1, 1]), intensity)];
            ComponentEdit::between(
                "Blueprint.Undo.EditComponent",
                value,
                &side(from),
                &side(to),
            )
            .unwrap()
        };
        let mut drag = of("intensity", 1.0, 2.0);
        assert!(drag.merge(&of("intensity", 2.0, 3.0)));
        let mut now = vec![lamp(json!([1, 1, 1]), 3.0)];
        assert!(drag.step(&mut now, false));
        assert_eq!(now, [lamp(json!([1, 1, 1]), 1.0)]);

        assert!(!drag.merge(&of("range", 3.0, 4.0)));
        let mut later = of("intensity", 3.0, 4.0);
        later.at = drag.at + GESTURE;
        assert!(!drag.merge(&later));
    }
}
