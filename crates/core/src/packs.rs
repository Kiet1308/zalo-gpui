//! Sticker packs: what the account's list and the public sticker shop say about them.

use crate::{Sticker, id_of, int_of, str_of};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Pack {
    pub id: u64,
    pub name: String,
    pub icon: String,
    /// What the shop calls it; empty for packs from elsewhere.
    pub key: String,
}

/// Every pack, with pictures that need no sign-in.
pub const SHOP: &str = "https://stickers.zaloapp.com/sticker";

/// The stickers of one pack in the shop.
pub fn shop_pack(key: &str) -> Option<String> {
    let plain = !key.is_empty() && key.bytes().all(|b| b.is_ascii_hexdigit());
    plain.then(|| format!("https://stickers.zaloapp.com/cate-stickers?cid={key}"))
}

/// The still picture of a sticker.
pub fn picture(id: u64) -> String {
    format!("https://zalo-api.zadn.vn/api/emoticon/sticker/webpc?eid={id}&size=130")
}

/// All frames of a sticker side by side, each a square.
pub fn frames(id: u64) -> String {
    format!("https://zalo-api.zadn.vn/api/emoticon/sprite?eid={id}&size=130")
}

/// The number in a path, right before one of these folders.
fn number_before(url: &str, folders: &[&str]) -> Option<u64> {
    let parts: Vec<&str> = url.split('/').collect();
    let at = parts.iter().position(|p| folders.contains(p))?;
    parts.get(at.checked_sub(1)?)?.parse().ok().filter(|id| *id != 0)
}

/// From the shop. Its own ids are encoded, the real one is in the addresses of the pictures.
pub fn from_shop(v: &Value) -> Vec<Pack> {
    let list = v["value"]["all"].as_array().into_iter().flatten();
    list.filter_map(|p| {
        let (icon, thumb) = (str_of(&p["iconUrl"]), str_of(&p["thumbImg"]));
        let folders = ["icon_pre", "preview", "icon"];
        let id = number_before(&icon, &folders).or_else(|| number_before(&thumb, &folders))?;
        Some(Pack { id, name: str_of(&p["name"]), icon, key: str_of(&p["id"]) })
    })
    .collect()
}

/// From the list of an account. `without` are packs it must not be offered.
pub fn from_list(v: &Value, without: &[u64]) -> Vec<Pack> {
    let list = v.as_array().into_iter().flatten();
    list.filter_map(|p| {
        let id = id_of(&p["id"]);
        let icon = ["iconUrl", "thumbUrl", "iconPreview", "thumbImg"].iter().map(|k| str_of(&p[*k]));
        let icon = icon.into_iter().find(|u| !u.is_empty()).unwrap_or_default();
        let known = id != 0 && !without.contains(&id) && int_of(&p["is_hidden"]) != 1;
        known.then(|| Pack {
            id,
            name: str_of(&p["name"]),
            icon: icon.replacen("http://", "https://", 1),
            key: String::new(),
        })
    })
    .collect()
}

/// Both lists as one: the account's order first, each pack once.
pub fn merge(own: Vec<Pack>, shop: Vec<Pack>) -> Vec<Pack> {
    let mut out: Vec<Pack> = vec![];
    for mut p in own.into_iter().chain(shop.iter().cloned()) {
        if out.iter().any(|o| o.id == p.id) {
            continue;
        }
        if let Some(s) = shop.iter().find(|s| s.id == p.id) {
            p.key = s.key.clone();
            if p.icon.is_empty() {
                p.icon = s.icon.clone();
            }
        }
        out.push(p);
    }
    out
}

/// The stickers of a pack in the shop. What kind each is takes a question to the server before sending.
pub fn shop_stickers(v: &Value, pack: u64) -> Vec<Sticker> {
    let list = v["value"].as_array().into_iter().flatten();
    list.filter_map(|s| {
        let url = str_of(&s["url"]);
        let id = url.split(['?', '&']).find_map(|p| p.strip_prefix("eid="))?.parse().ok()?;
        Some(Sticker { id, cate: pack, kind: 0, url: picture(id) })
    })
    .collect()
}

/// Stickers as the account's server describes them.
pub fn stickers(v: &Value) -> Vec<Sticker> {
    let list = v.as_array().into_iter().flatten();
    list.filter_map(|s| {
        let pick = |names: &[&str]| names.iter().map(|k| id_of(&s[*k])).find(|n| *n != 0).unwrap_or(0);
        let id = pick(&["id", "sticker_id", "stickerId"]);
        (id != 0).then(|| Sticker { id, cate: pick(&["cateId", "cate_id"]), kind: pick(&["type"]), url: picture(id) })
    })
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_shop_is_understood() {
        let shop = json!({ "value": { "all": [
            { "id": "632477e34ba6", "name": "Peep Peep", "totalImage": "12 sticker",
              "iconUrl": "https://zalo-api.zadn.vn/2/e/2/3/b/11672/icon_pre/peeppeep_thumb.png",
              "thumbImg": "https://zalo-api.zadn.vn/2/e/2/3/b/11672/preview/240x240.png" },
            { "id": "x", "name": "ohne", "iconUrl": "https://a/b.png", "thumbImg": "" } ] } });
        let packs = from_shop(&shop);
        assert_eq!(packs.len(), 1);
        assert_eq!((packs[0].id, packs[0].key.as_str()), (11672, "632477e34ba6"));
        assert!(shop_pack("632477e34ba6").unwrap().ends_with("cid=632477e34ba6"));
        assert_eq!((shop_pack(""), shop_pack("1&x=2")), (None, None));
        let one = json!({ "value": [{ "id": "q", "url": "https://zalo-api.zadn.vn/w?eid=41455&size=130&version=2" }, { "url": "" }] });
        let list = shop_stickers(&one, 11672);
        assert_eq!((list.len(), list[0].id, list[0].cate, list[0].kind), (1, 41455, 11672, 0));
    }

    #[test]
    fn both_lists_become_one() {
        let own = json!([{ "id": 7, "name": "A", "iconUrl": "http://x/a.png" }, { "id": 8, "name": "B" }, { "id": 9, "is_hidden": 1 }]);
        let own = from_list(&own, &[8]);
        assert_eq!((own.len(), own[0].icon.as_str()), (1, "https://x/a.png"));
        let shop = [7, 5].map(|id| Pack { id, name: "S".into(), icon: "i".into(), key: format!("k{id}") });
        let all = merge(own, shop.to_vec());
        assert_eq!(
            all.iter().map(|p| (p.id, p.name.as_str(), p.key.as_str())).collect::<Vec<_>>(),
            [(7, "A", "k7"), (5, "S", "k5")]
        );
    }

    #[test]
    fn stickers_of_the_server() {
        let v = json!([{ "id": 1, "cateId": 2, "type": 7 }, { "sticker_id": "3", "cate_id": 4, "type": 5 }, {}]);
        let s = stickers(&v);
        assert_eq!(s.iter().map(|s| (s.id, s.cate, s.kind)).collect::<Vec<_>>(), [(1, 2, 7), (3, 4, 5)]);
    }
}
