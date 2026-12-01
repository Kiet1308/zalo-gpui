//! Friend requests and group management.

use crate::{Contact, Error, Result, api::Api, id_of, int_of, now_ms, str_of};
use serde_json::{Value, json};

/// Somebody who wants to be a friend, or whom we asked.
#[derive(Clone, Debug, PartialEq)]
pub struct Request {
    pub who: Contact,
    pub message: String,
    pub ts: i64,
    /// Ours, waiting for their answer.
    pub sent: bool,
}

/// What can be changed about a group.
#[derive(Clone, Debug)]
pub enum GroupChange {
    Add(Vec<u64>),
    Kick(u64),
    Leave,
    Rename(String),
    Deputy(u64, bool),
    Owner(u64),
    Disband,
}

/// The error code for "no requests".
const NONE: i64 = 112;
/// No account with this phone number, or it does not want to be found.
const NOBODY: i64 = 216;

fn person(v: &Value) -> Contact {
    let first = |keys: &[&str]| keys.iter().map(|k| str_of(&v[*k])).find(|s| !s.is_empty()).unwrap_or_default();
    Contact {
        id: [&v["userId"], &v["uid"]].into_iter().map(id_of).find(|id| *id != 0).unwrap_or(0),
        name: first(&["displayName", "display_name", "zaloName", "zalo_name"]),
        avatar: first(&["avatar"]),
        ..Default::default()
    }
}

fn received(v: &Value) -> Vec<Request> {
    let items = v["recommItems"].as_array().into_iter().flatten().map(|i| &i["dataInfo"]);
    // The list also suggests people nobody asked for.
    let asked = items.filter(|d| int_of(&d["recommType"]) == 2);
    let request = |d: &Value| Request {
        who: person(d),
        message: str_of(&d["recommInfo"]["message"]),
        ts: int_of(&d["recommTime"]),
        sent: false,
    };
    asked.map(request).filter(|r| r.who.id != 0).collect()
}

fn sent(v: &Value) -> Vec<Request> {
    let request = |(id, d): (&String, &Value)| {
        let mut who = person(d);
        if who.id == 0 {
            who.id = id.parse().unwrap_or(0);
        }
        Request { who, message: str_of(&d["fReqInfo"]["message"]), ts: int_of(&d["fReqInfo"]["time"]), sent: true }
    };
    v.as_object().into_iter().flatten().map(request).filter(|r| r.who.id != 0).collect()
}

impl Api {
    /// Received ones first, newest first.
    pub async fn requests(&self) -> Result<Vec<Request>> {
        let imei = || Some(json!({ "imei": &*self.client.imei }));
        let none = |r: Result<Value>| match r {
            Err(Error::Api { code: NONE, .. }) => Ok(Value::Null),
            r => r,
        };
        let (a, b) = futures_util::future::join(
            self.get("friend", "/api/friend/recommendsv2/list", imei()),
            self.get("friend", "/api/friend/requested/list", imei()),
        )
        .await;
        let (mut list, mut ours) = (received(&none(a)?), sent(&none(b)?));
        list.sort_by_key(|r| -r.ts);
        ours.sort_by_key(|r| -r.ts);
        list.extend(ours);
        Ok(list)
    }

    /// Accepts or turns down somebody's request.
    pub async fn answer_request(&self, id: u64, accept: bool) -> Result<()> {
        let path = if accept { "/api/friend/accept" } else { "/api/friend/reject" };
        let mut p = json!({ "fid": id.to_string() });
        if accept {
            p["language"] = "vi".into();
        }
        self.post("friend", path, p).await.map(drop)
    }

    pub async fn undo_request(&self, id: u64) -> Result<()> {
        self.post("friend", "/api/friend/undo", json!({ "fid": id.to_string() })).await.map(drop)
    }

    pub async fn request_friend(&self, id: u64, message: &str) -> Result<()> {
        let id = id.to_string();
        let p = json!({ "toid": id, "msg": message, "reqsrc": 30, "imei": &*self.client.imei, "language": "vi",
            "srcParams": json!({ "uidTo": id }).to_string() });
        self.post("friend", "/api/friend/sendreq", p).await.map(drop)
    }

    pub async fn unfriend(&self, id: u64) -> Result<()> {
        let p = json!({ "fid": id.to_string(), "imei": &*self.client.imei });
        self.post("friend", "/api/friend/remove", p).await.map(drop)
    }

    pub async fn find_phone(&self, phone: &str) -> Result<Option<Contact>> {
        let p = json!({ "phone": international(phone), "avatar_size": 240, "language": "vi",
            "imei": &*self.client.imei, "reqSrc": 40 });
        match self.get("friend", "/api/friend/profile/get", Some(p)).await {
            Ok(v) => Ok(Some(person(&v)).filter(|c| c.id != 0)),
            Err(Error::Api { code: NOBODY, .. }) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Returns the new group's id.
    pub async fn create_group(&self, name: &str, members: &[u64]) -> Result<u64> {
        let now = now_ms();
        let p = json!({ "clientId": now, "gname": if name.is_empty() { now.to_string() } else { name.to_owned() },
            "gdesc": null, "members": ids(members), "membersTypes": vec![-1; members.len()],
            "nameChanged": !name.is_empty() as u8, "createLink": 1, "clientLang": "vi",
            "imei": &*self.client.imei, "zsource": 601 });
        let v = self.post_query("group", "/api/group/create/v2", p).await?;
        match id_of(&v["groupId"]) {
            0 => Err(Error::Other("Máy chủ không tạo được nhóm".into())),
            id => Ok(id),
        }
    }

    pub async fn change_group(&self, group: u64, change: &GroupChange) -> Result<()> {
        let grid = group.to_string();
        let imei = &*self.client.imei;
        match change {
            GroupChange::Add(people) => {
                let p = json!({ "grid": grid, "members": ids(people), "memberTypes": vec![-1; people.len()],
                    "imei": imei, "clientLang": "vi" });
                self.post("group", "/api/group/invite/v2", p).await
            }
            GroupChange::Kick(id) => {
                let p = json!({ "grid": grid, "members": ids(&[*id]), "imei": imei });
                self.post("group", "/api/group/kickout", p).await
            }
            GroupChange::Leave => {
                let p = json!({ "grids": [grid], "imei": imei, "silent": 0, "language": "vi" });
                self.post("group", "/api/group/leave", p).await
            }
            GroupChange::Rename(name) => {
                let p = json!({ "grid": grid, "gname": name, "imei": imei });
                self.post("group", "/api/group/updateinfo", p).await
            }
            GroupChange::Deputy(id, on) => {
                let p = json!({ "grid": grid, "members": ids(&[*id]), "imei": imei });
                let path = if *on { "/api/group/admins/add" } else { "/api/group/admins/remove" };
                self.get("group", path, Some(p)).await
            }
            GroupChange::Owner(id) => {
                let p = json!({ "grid": grid, "newAdminId": id.to_string(), "imei": imei, "language": "vi" });
                self.get("group", "/api/group/change-owner", Some(p)).await
            }
            GroupChange::Disband => {
                self.post("group", "/api/group/disperse", json!({ "grid": grid, "imei": imei })).await
            }
        }
        .map(drop)
    }
}

fn ids(list: &[u64]) -> Vec<String> {
    list.iter().map(u64::to_string).collect()
}

/// `0912 345 678` as the server wants it: `84912345678`.
fn international(phone: &str) -> String {
    let digits: String = phone.chars().filter(char::is_ascii_digit).collect();
    match digits.strip_prefix('0') {
        Some(rest) => format!("84{rest}"),
        None => digits,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_are_told_from_suggestions() {
        let v = json!({ "recommItems": [
            { "dataInfo": { "userId": "5", "displayName": "An", "avatar": "a", "recommType": 2, "recommTime": 9,
                "recommInfo": { "message": "chào" } } },
            { "dataInfo": { "userId": "6", "zaloName": "Bình", "recommType": 1 } },
            { "dataInfo": { "recommType": 2 } },
        ] });
        let list = received(&v);
        assert_eq!(list.len(), 1);
        assert_eq!((list[0].who.id, &*list[0].who.name, &*list[0].message, list[0].ts), (5, "An", "chào", 9));
        assert!(received(&Value::Null).is_empty());
    }

    #[test]
    fn sent_requests() {
        let v = json!({ "7": { "userId": "7", "zaloName": "Châu", "fReqInfo": { "message": "kb nhé", "time": 3 } },
            "8": { "displayName": "Dũng" } });
        let mut list = sent(&v);
        list.sort_by_key(|r| r.who.id);
        assert_eq!((list[0].who.id, &*list[0].who.name, list[0].ts, list[0].sent), (7, "Châu", 3, true));
        assert_eq!(list[1].who.id, 8);
        assert!(sent(&Value::Null).is_empty());
    }

    #[test]
    fn phone_numbers() {
        assert_eq!(international("0912 345 678"), "84912345678");
        assert_eq!(international("+84 912-345-678"), "84912345678");
        assert_eq!(international("84912345678"), "84912345678");
    }
}
