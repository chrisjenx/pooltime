//! Items as a server may send them: a field this version can't read costs that field, never the
//! item, nor the lists it is in.

use serde::{Deserialize, Deserializer};
use serde_json::{Map, Value};

use super::AItem;
use crate::fleet::proto::ItemBrief;

/// A list of items. One without its number or its kind is no item.
pub(super) fn items<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<AItem>, D::Error> {
    let all = Vec::<Value>::deserialize(d).unwrap_or_default();
    Ok(all.into_iter().filter_map(item).collect())
}

fn item(v: Value) -> Option<AItem> {
    if let Ok(i) = AItem::deserialize(&v) {
        return Some(i);
    }
    let Value::Object(mut all) = v else {
        return None;
    };
    // The least it is known by. A level or care it doesn't know is the most careful one.
    let mut least = Map::new();
    for (key, or) in [("level", "watch"), ("care", "strict")] {
        let own = all.remove(key).unwrap_or_default();
        least.insert(key.into(), own);
        for need in ["id", "kind"] {
            least.insert(need.into(), all.get(need)?.clone());
        }
        let mut whole = least.clone();
        whole.entry("care").or_insert("strict".into());
        if AItem::deserialize(Value::Object(whole)).is_err() {
            least.insert(key.into(), or.into());
        }
    }
    if let Some(Value::Object(brief)) = all.get_mut("brief") {
        *brief = readable::<ItemBrief>(&Map::new(), std::mem::take(brief));
    }
    AItem::deserialize(Value::Object(readable::<AItem>(&least, all))).ok()
}

/// `least` with those fields of `all` that can be read as part of a `T`.
fn readable<T: for<'a> Deserialize<'a>>(
    least: &Map<String, Value>,
    all: Map<String, Value>,
) -> Map<String, Value> {
    let mut out = least.clone();
    for (key, v) in all {
        let mut one = least.clone();
        one.insert(key.clone(), v.clone());
        if T::deserialize(Value::Object(one)).is_ok() {
            out.insert(key, v);
        }
    }
    out
}
