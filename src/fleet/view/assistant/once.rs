//! What the texts of a decision say (which acts they name, which sentence asks) is read many times for one
//! frame: by every layout that is tried, by the gate, and by each key. It is worked out once a frame.
//!
//! That is only for what follows from the text alone: nothing here ever has to be told of a change. What
//! goes by the rest of the app too is kept while one screen is made, and no longer ([`still`]).

use std::any::Any;
use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;

use super::AItem;

type Known = HashMap<(&'static str, String), Rc<dyn Any>>;

thread_local!(static KNOWN: RefCell<Known> = RefCell::default());

/// A frame begins: what was worked out for the last one goes.
pub(in crate::fleet::view) fn frame() {
    KNOWN.with_borrow_mut(HashMap::clear);
}

/// What `make` gives for `of`, which has all that it goes by. `what` names it.
pub(super) fn once<T: Clone + 'static>(
    what: &'static str,
    of: &[&str],
    make: impl FnOnce() -> T,
) -> T {
    let mut key = String::with_capacity(of.iter().map(|t| t.len() + 5).sum());
    for t in of {
        // No two of them read the same together.
        key.push_str(&format!("{} ", t.len()));
        key.push_str(t);
    }
    let key = (what, key);
    let known = KNOWN.with_borrow(|k| k.get(&key).cloned());
    if let Some(is) = known.and_then(|is| is.downcast_ref::<T>().cloned()) {
        return is;
    }
    // It may ask for others.
    let is = make();
    KNOWN.with_borrow_mut(|k| k.insert(key, Rc::new(is.clone())));
    is
}

/// What it is, whose (the id of a decision, and which of those in [`Seen::items`]), and what else it goes by.
type Of = (&'static str, (i64, usize), u64);

/// What was worked out for the decisions while nothing changes.
#[derive(Default)]
struct Seen {
    /// Each as it was asked for: by its id, and mostly one.
    items: HashMap<i64, Vec<AItem>>,
    is: HashMap<Of, Rc<dyn Any>>,
}

thread_local!(static STILL: RefCell<Option<Seen>> = const { RefCell::new(None) });

/// While this is held nothing the screen is made from changes: it is made from one `&App`.
pub(in crate::fleet::view) struct Still(bool);

/// Hold what [`of_item`] works out, until this is dropped.
pub(in crate::fleet::view) fn still() -> Still {
    STILL.with_borrow_mut(|s| {
        let first = s.is_none();
        s.get_or_insert_with(Seen::default);
        Still(first)
    })
}

impl Drop for Still {
    fn drop(&mut self) {
        if self.0 {
            STILL.with_borrow_mut(|s| *s = None);
        }
    }
}

/// What `make` gives for decision `i` as it stands in the app, once while the app is [`still`].
/// `what` names it, and `by` is all else it goes by.
pub(super) fn of_item<T: Clone + 'static>(
    what: &'static str,
    i: &AItem,
    by: impl Hash,
    make: impl FnOnce() -> T,
) -> T {
    let mut all = DefaultHasher::new();
    by.hash(&mut all);
    let by = all.finish();
    let whose = STILL.with_borrow_mut(|s| {
        let of = s.as_mut()?.items.entry(i.id).or_default();
        let at = of.iter().position(|of| of == i).unwrap_or_else(|| {
            of.push(i.clone());
            of.len() - 1
        });
        Some((i.id, at))
    });
    let Some(key) = whose.map(|w| (what, w, by)) else {
        return make();
    };
    let known = STILL.with_borrow(|s| s.as_ref()?.is.get(&key).cloned());
    if let Some(is) = known.and_then(|is| is.downcast_ref::<T>().cloned()) {
        return is;
    }
    // It may ask for others.
    let is = make();
    STILL.with_borrow_mut(|s| {
        if let Some(s) = s {
            s.is.insert(key, Rc::new(is.clone()));
        }
    });
    is
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_is_worked_out_once_a_frame() {
        let made = std::cell::Cell::new(0);
        let len = |of: &[&str]| {
            once("test", of, || {
                made.set(made.get() + 1);
                of.concat().len()
            })
        };
        assert_eq!([len(&["ab", "c"]), len(&["ab", "c"])], [3, 3]);
        assert_eq!(made.get(), 1);
        // Other parts are another.
        assert_eq!([len(&["a", "bc"]), len(&["abc"])], [3, 3]);
        assert_eq!(made.get(), 3);
        assert_eq!(once("other", &["abc"], || 7usize), 7);
        frame();
        assert_eq!(len(&["abc"]), 3);
        assert_eq!(made.get(), 4);
    }

    #[test]
    fn a_decision_is_worked_out_again_once_the_app_may_have_changed() {
        let made = std::cell::Cell::new(0);
        let one: AItem = serde_json::from_value(serde_json::json!({
            "id": 1, "level": "shadow", "care": "normal", "kind": "held",
        }))
        .unwrap();
        let of = |i: &AItem, by: u8| {
            of_item("test", i, by, || {
                made.set(made.get() + 1);
                format!("{}{by}", i.name)
            })
        };
        // Nobody says that nothing changes.
        of(&one, 0);
        of(&one, 0);
        assert_eq!(made.replace(0), 2);
        {
            let _still = still();
            of(&one, 0);
            {
                let _within = still();
                of(&one, 0);
            }
            of(&one.clone(), 0);
            assert_eq!(made.get(), 1);
            // The same decision as it is elsewhere, and what else it goes by.
            let mut other = one.clone();
            other.name = "b".into();
            assert_eq!([of(&other, 0), of(&one, 1), of(&one, 0)], ["b0", "1", "0"]);
            assert_eq!(made.replace(0), 3);
        }
        let _still = still();
        of(&one, 0);
        assert_eq!(made.get(), 1);
    }
}
