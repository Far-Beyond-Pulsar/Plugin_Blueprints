//! Undo entries for what the class is made of beside its graphs: components,
//! variables, events and macros.
//!
//! An entry keeps the items it changed as they were before and after, by id.
//! Others may edit the same class in a session, so a step takes back only what
//! is still as the edit left it. It also keeps what the editor changed in the
//! graphs to follow the edit (the pins of an event's nodes, and the wires that
//! went with them), which is no step of its own.

use std::time::{Duration, Instant};

use graphy::{ChangeSet, GraphCommand};
use serde_json::Value;

/// How long after an edit the next one of the same value still belongs to it
/// (a drag, a burst of typing), as in the other editors.
const GESTURE: Duration = Duration::from_millis(900);

/// The lists an edit can change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Part {
    Components,
    Variables,
    Events,
    Macros,
    Traits,
}

/// One of the lists: each item's id and what it holds.
pub(crate) type Items = Vec<(String, Value)>;

fn get<'a>(items: &'a Items, id: &str) -> Option<&'a Value> {
    items.iter().find(|(i, _)| i == id).map(|(_, value)| value)
}

/// The value an edit sets. Edits of one value in quick succession are one step.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct EditedValue {
    /// The id of the item, and what of it is set.
    pub(crate) of: (String, String),
    /// It is written in a text field, where Ctrl+Z brings the old text back:
    /// setting the value to what it was takes the edit back, and is no new one.
    pub(crate) typed: bool,
}

/// A list on one side of an edit.
#[derive(Clone, Debug, PartialEq)]
struct Side {
    /// Every item, in order.
    order: Vec<String>,
    /// The items that differ from the other side.
    changed: Items,
}

impl Side {
    fn of(own: &Items, other: &Items) -> Self {
        Self {
            order: own.iter().map(|(id, _)| id.clone()).collect(),
            changed: own
                .iter()
                .filter(|(id, value)| get(other, id) != Some(value))
                .cloned()
                .collect(),
        }
    }
}

/// What an edit did to one list.
#[derive(Clone, Debug)]
struct ListEdit {
    part: Part,
    before: Side,
    after: Side,
}

impl ListEdit {
    /// `now` with the edit taken back, or made again when `forward`; `None`
    /// when it no longer can be.
    fn step(&self, now: &Items, forward: bool) -> Option<Items> {
        let (from, to) = if forward {
            (&self.before, &self.after)
        } else {
            (&self.after, &self.before)
        };
        let restored = |id: &str| -> Option<(String, Value)> {
            let mut value = match get(now, id) {
                Some(value) => value.clone(),
                None => return Some((id.to_owned(), get(&to.changed, id)?.clone())),
            };
            if let (Some(from), Some(to)) = (get(&from.changed, id), get(&to.changed, id)) {
                take(&mut value, from, to);
            }
            Some((id.to_owned(), value))
        };
        if from.order == to.order {
            return now.iter().map(|(id, _)| restored(id)).collect();
        }
        if now.iter().map(|(id, _)| id).eq(&from.order) {
            return to.order.iter().map(|id| restored(id)).collect();
        }
        // Others changed the list meanwhile. A component's parent is a
        // position, so its old positions cannot come back.
        if self.part == Part::Components {
            return None;
        }
        let mut made: Items = now
            .iter()
            .filter(|(id, _)| to.order.contains(id) || !from.order.contains(id))
            .map(|(id, _)| restored(id))
            .collect::<Option<_>>()?;
        for (at, id) in to.order.iter().enumerate() {
            if !from.order.contains(id) && get(&made, id).is_none() {
                made.insert(at.min(made.len()), restored(id)?);
            }
        }
        Some(made)
    }

    /// Keep what the step takes away as it is `now`, for when it is made again.
    fn keep_removed(&mut self, now: &Items, forward: bool) {
        let (from, to) = if forward {
            (&mut self.before, &self.after)
        } else {
            (&mut self.after, &self.before)
        };
        for (id, value) in &mut from.changed {
            if !to.order.contains(id) {
                if let Some(now) = get(now, id) {
                    *value = now.clone();
                }
            }
        }
    }
}

/// What the editor changed in the graph of tab `tab` to follow an edit.
#[derive(Clone, Debug)]
pub(crate) struct GraphStep {
    pub(crate) tab: String,
    pub(crate) commands: Vec<GraphCommand>,
    pub(crate) changes: ChangeSet,
}

/// One undoable edit of the class.
#[derive(Clone, Debug)]
pub struct ClassEdit {
    /// A key of the locale files, translated when shown.
    label: &'static str,
    value: Option<EditedValue>,
    at: Instant,
    /// Its place among the editor's edits ([`super::next_order`]).
    pub(crate) order: u64,
    /// When it was last taken back, in the same count; 0 before that.
    pub(crate) undone: u64,
    lists: Vec<ListEdit>,
    pub(crate) graphs: Vec<GraphStep>,
}

impl ClassEdit {
    /// The edit that changed `lists` (each before and after); `None` when
    /// nothing changed.
    pub(crate) fn between(
        label: &'static str,
        value: Option<EditedValue>,
        lists: impl IntoIterator<Item = (Part, Items, Items)>,
    ) -> Option<Self> {
        let lists: Vec<_> = lists
            .into_iter()
            .filter(|(_, before, after)| before != after)
            .map(|(part, before, after)| ListEdit {
                part,
                before: Side::of(&before, &after),
                after: Side::of(&after, &before),
            })
            .collect();
        (!lists.is_empty()).then(|| Self {
            label,
            value,
            at: Instant::now(),
            order: super::next_order(),
            undone: 0,
            lists,
            graphs: Vec::new(),
        })
    }

    /// Whether this edit only sets a typed value back to what it was before
    /// `last`.
    pub(crate) fn takes_back(&self, last: &Self) -> bool {
        self.value.as_ref().is_some_and(|value| value.typed)
            && self.value == last.value
            && self.lists.len() == last.lists.len()
            && self
                .lists
                .iter()
                .zip(&last.lists)
                .all(|(own, last)| own.after == last.before)
    }

    /// The lists as they are with the edit taken back, or made again when
    /// `forward`. `None` when it no longer can be: what it added, removed or
    /// moved was changed around it since.
    pub(crate) fn step(
        &mut self,
        now: impl Fn(Part) -> Items,
        forward: bool,
    ) -> Option<Vec<(Part, Items)>> {
        let now: Vec<Items> = self.lists.iter().map(|list| now(list.part)).collect();
        let made = self
            .lists
            .iter()
            .zip(&now)
            .map(|(list, now)| Some((list.part, list.step(now, forward)?)))
            .collect::<Option<_>>()?;
        for (list, now) in self.lists.iter_mut().zip(&now) {
            list.keep_removed(now, forward);
        }
        Some(made)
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

impl plugin_editor_api::UndoEntry for ClassEdit {
    fn label(&self) -> String {
        rust_i18n::t!(self.label).into_owned()
    }

    fn merge(&mut self, next: &Self) -> bool {
        let one_gesture = self.value.is_some()
            && self.value == next.value
            && next.at.saturating_duration_since(self.at) < GESTURE
            && self.lists.len() == next.lists.len();
        if one_gesture {
            self.at = next.at;
            self.order = next.order;
            for (list, next) in self.lists.iter_mut().zip(&next.lists) {
                list.after = next.after.clone();
            }
        }
        one_gesture
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use plugin_editor_api::UndoEntry as _;
    use serde_json::json;

    fn edit(part: Part, before: &Items, after: &Items) -> ClassEdit {
        ClassEdit::between(
            "Blueprint.Undo.EditComponent",
            None,
            [(part, before.clone(), after.clone())],
        )
        .unwrap()
    }

    /// Takes a step in one list; `false` when it cannot be taken.
    fn step(edit: &mut ClassEdit, now: &mut Items, forward: bool) -> bool {
        match edit.step(|_| now.clone(), forward) {
            Some(mut made) => {
                *now = made.remove(0).1;
                true
            }
            None => false,
        }
    }

    fn lamp(color: Value, intensity: f64) -> Items {
        let data = json!({ "color": { "color": color }, "intensity": { "intensity": intensity } });
        vec![("lamp".into(), json!({ "enabled": true, "data": data }))]
    }

    fn named(names: &[&str]) -> Items {
        let item = |name: &&str| (name.to_string(), json!({ "name": name }));
        names.iter().map(item).collect()
    }

    #[test]
    fn a_value_goes_back_and_forth() {
        let (white, red) = (lamp(json!([1, 1, 1]), 5.0), lamp(json!([1, 0, 0]), 5.0));
        let mut edit = edit(Part::Components, &white, &red);
        let mut now = red.clone();
        assert!(step(&mut edit, &mut now, false));
        assert_eq!(now, white);
        assert!(step(&mut edit, &mut now, true));
        assert_eq!(now, red);
        let same = [(Part::Components, red.clone(), red)];
        assert!(ClassEdit::between("", None, same).is_none());
    }

    #[test]
    fn a_step_leaves_what_someone_else_changed_since() {
        let (white, red) = (lamp(json!([1, 1, 1]), 5.0), lamp(json!([1, 0, 0]), 5.0));
        let mut edit = edit(Part::Components, &white, &red);
        // Another value of the same component.
        let mut now = lamp(json!([1, 0, 0]), 9.0);
        assert!(step(&mut edit, &mut now, false));
        assert_eq!(now, lamp(json!([1, 1, 1]), 9.0));
        // The same value.
        let mut now = lamp(json!([0, 0, 1]), 5.0);
        assert!(step(&mut edit, &mut now, false));
        assert_eq!(now, lamp(json!([0, 0, 1]), 5.0));
    }

    #[test]
    fn a_removed_item_comes_back_in_its_place() {
        let (before, after) = (named(&["post", "arm", "bulb"]), named(&["post", "bulb"]));
        for part in [Part::Components, Part::Variables] {
            let mut edit = edit(part, &before, &after);
            let mut now = after.clone();
            assert!(step(&mut edit, &mut now, false));
            assert_eq!(now, before);
            assert!(step(&mut edit, &mut now, true));
            assert_eq!(now, after);

            // Someone added an item. A component's parent is a position, so
            // there the old positions no longer hold.
            now.extend(named(&["other"]));
            let positions = part == Part::Components;
            assert_eq!(step(&mut edit, &mut now, false), !positions);
            let expected: &[&str] = if positions {
                &["post", "bulb", "other"]
            } else {
                &["post", "arm", "bulb", "other"]
            };
            assert_eq!(now, named(expected));
        }
    }

    #[test]
    fn an_added_item_comes_back_with_what_was_done_to_it() {
        let mut edit = edit(Part::Macros, &named(&[]), &named(&["m"]));
        let mut now: Items = vec![("m".into(), json!({ "name": "m", "graph": [1] }))];
        let used = now.clone();
        assert!(step(&mut edit, &mut now, false));
        assert!(now.is_empty());
        assert!(step(&mut edit, &mut now, true));
        assert_eq!(now, used);
    }

    #[test]
    fn a_drag_of_one_value_is_one_step() {
        let of = |value: &str, from: f64, to: f64| {
            let value = EditedValue {
                of: ("lamp".into(), value.into()),
                typed: true,
            };
            let side = |intensity| lamp(json!([1, 1, 1]), intensity);
            let lists = [(Part::Components, side(from), side(to))];
            ClassEdit::between("Blueprint.Undo.EditComponent", Some(value), lists).unwrap()
        };
        let mut drag = of("intensity", 1.0, 2.0);
        assert!(drag.merge(&of("intensity", 2.0, 3.0)));
        let mut now = lamp(json!([1, 1, 1]), 3.0);
        assert!(step(&mut drag, &mut now, false));
        assert_eq!(now, lamp(json!([1, 1, 1]), 1.0));

        assert!(of("intensity", 3.0, 1.0).takes_back(&drag));
        assert!(!of("intensity", 3.0, 2.0).takes_back(&drag));

        assert!(!drag.merge(&of("range", 3.0, 4.0)));
        let mut later = of("intensity", 3.0, 4.0);
        later.at = drag.at + GESTURE;
        assert!(!drag.merge(&later));
    }
}
