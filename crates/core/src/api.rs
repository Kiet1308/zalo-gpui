//! Authenticated HTTP calls.

use crate::{
    Contact, Error, Kind, Message, Result, Sticker, Thread, crypto,
    http::{Client, open},
    id_of, int_of,
    login::Account,
    now_ms, packs, str_of, unwrap_json, video,
};
use reqwest::multipart::{Form, Part};
use serde_json::{Map, Value, json};
use std::{path::Path, time::Duration};

#[derive(Clone)]
pub struct Api {
    pub client: Client,
    pub acc: std::sync::Arc<Account>,
}

pub struct Group {
    pub contact: Contact,
    pub members: Vec<u64>,
    pub owner: u64,
    /// May manage the group as well.
    pub deputies: Vec<u64>,
}

/// Parts of one file on their way at the same time, as other clients do it.
const CHUNKS: u64 = 3;

/// A photo's place among those sent together, which receivers see as one grid.
#[derive(Clone, Debug, PartialEq)]
pub struct Album {
    pub id: u64,
    pub index: usize,
    pub total: usize,
}

impl Album {
    /// The server lays out at most this many together.
    const LIMIT: usize = 10;

    /// Places for `photos` pictures sent in one go. A picture on its own has none.
    pub fn places(photos: usize, id: u64) -> Vec<Option<Album>> {
        let place = |i: usize| {
            let group = i / Self::LIMIT;
            let total = (photos - group * Self::LIMIT).min(Self::LIMIT);
            (total > 1).then(|| Album { id: id + group as u64, index: i % Self::LIMIT, total })
        };
        (0..photos).map(place).collect()
    }
}

/// Whether Zalo takes this file as a picture rather than a document.
pub fn is_photo(path: &Path) -> bool {
    let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    matches!(ext.as_str(), "jpg" | "jpeg" | "png" | "webp") && imagesize::size(path).is_ok()
}

/// As listed by the server and in its events.
pub fn hidden_threads(v: &Value) -> Vec<Thread> {
    let kind = |e: &Value| if int_of(&e["is_group"]) == 1 { Kind::Group } else { Kind::User };
    let list = v.as_array().into_iter().flatten();
    list.map(|e| Thread { kind: kind(e), id: id_of(&e["thread_id"]) }).filter(|t| t.id != 0).collect()
}

pub struct Uploaded {
    pub params: Map<String, Value>,
    /// Non-image uploads finish over the socket, under this id.
    pub wait_for: Option<String>,
    pub endpoint: &'static str,
}

/// Message type codes used inside quotes.
fn quote_type(msg_type: &str) -> u32 {
    match msg_type {
        "chat.voice" => 31,
        "chat.photo" => 32,
        "chat.sticker" => 36,
        "chat.doodle" => 37,
        "chat.recommended" | "chat.link" => 38,
        "chat.location.new" => 43,
        "chat.video.msg" => 44,
        "share.file" => 46,
        "chat.gif" => 49,
        _ => 1,
    }
}

fn target(t: Thread) -> (&'static str, Value) {
    let key = if t.kind == Kind::Group { "grid" } else { "toid" };
    (key, t.id.to_string().into())
}

impl Api {
    fn base(&self, service: &str) -> Result<&str> {
        self.acc.services[service][0]
            .as_str()
            .ok_or_else(|| Error::Other(format!("Máy chủ không cung cấp dịch vụ {service}")))
    }

    fn seal(&self, params: &Value) -> Result<String> {
        crypto::encode_params(&self.acc.secret, &params.to_string())
    }

    pub(crate) async fn get(&self, service: &str, path: &str, params: Option<Value>) -> Result<Value> {
        let sealed = params.map(|p| self.seal(&p)).transpose()?;
        let mut query: Vec<_> = sealed.iter().map(|s| ("params", s.as_str())).collect();
        query.push(("nretry", "0"));
        let url = self.client.url(&format!("{}{path}", self.base(service)?), &query)?;
        let req = self.client.http.get(url).timeout(Duration::from_secs(30));
        self.finish(service, path, req).await
    }

    pub(crate) async fn post(&self, service: &str, path: &str, params: Value) -> Result<Value> {
        let url = self.client.url(&format!("{}{path}", self.base(service)?), &[("nretry", "0")])?;
        let form = [("params", self.seal(&params)?)];
        let req = self.client.http.post(url).timeout(Duration::from_secs(30)).form(&form);
        self.finish(service, path, req).await
    }

    /// For the few endpoints that want their parameters in the address.
    pub(crate) async fn post_query(&self, service: &str, path: &str, params: Value) -> Result<Value> {
        let sealed = self.seal(&params)?;
        let query = [("params", sealed.as_str()), ("nretry", "0")];
        let url = self.client.url(&format!("{}{path}", self.base(service)?), &query)?;
        self.finish(service, path, self.client.http.post(url).timeout(Duration::from_secs(30))).await
    }

    async fn finish(&self, service: &str, path: &str, req: reqwest::RequestBuilder) -> Result<Value> {
        let result = async {
            let res = req.send().await?;
            open(&self.acc.secret, &res.error_for_status()?.bytes().await?)
        }
        .await;
        if let Err(e) = &result {
            crate::log::write(format!("api {service} {path}: {e}"));
        }
        result
    }

    /// Chat endpoints differ by thread kind.
    async fn chat(&self, t: Thread, user: &str, group: &str, params: Value) -> Result<Value> {
        match t.kind {
            Kind::User => self.post("chat", user, params).await,
            Kind::Group => self.post("group", group, params).await,
        }
    }

    fn params(&self, t: Thread, mut v: Value) -> Value {
        let (k, id) = target(t);
        v[k] = id;
        v
    }

    // ---- people ----

    pub async fn me(&self) -> Result<Contact> {
        Ok(user(&self.get("profile", "/api/social/profile/me-v2", None).await?["profile"]))
    }

    pub async fn friends(&self) -> Result<Vec<Contact>> {
        let p = json!({ "incInvalid": 1, "page": 1, "count": 20000, "avatar_size": 120, "actiontime": 0,
            "imei": &*self.client.imei });
        let v = self.get("profile", "/api/social/friend/getfriends", Some(p)).await?;
        let list = v.as_array().into_iter().flatten().map(user);
        Ok(list.filter(|c| c.id != 0).map(|c| Contact { is_friend: true, ..c }).collect())
    }

    pub async fn users(&self, ids: &[u64]) -> Result<Vec<Contact>> {
        let ids: Vec<_> = ids.iter().map(|id| format!("{id}_0")).collect();
        let p = json!({ "phonebook_version": self.acc.phonebook, "friend_pversion_map": ids, "avatar_size": 120,
            "language": "vi", "show_online_status": 1, "imei": &*self.client.imei });
        let v = self.post("profile", "/api/social/friend/getprofiles/v2", p).await?;
        let map = v["changed_profiles"].as_object();
        Ok(map.into_iter().flatten().map(|(_, u)| user(u)).filter(|c| c.id != 0).collect())
    }

    pub async fn members(&self, ids: &[u64]) -> Result<Vec<Contact>> {
        let ids: Vec<_> = ids.iter().map(|id| format!("{id}_0")).collect();
        let v = self.get("profile", "/api/social/group/members", Some(json!({ "friend_pversion_map": ids }))).await?;
        let map = v["profiles"].as_object();
        Ok(map.into_iter().flatten().map(|(_, u)| user(u)).filter(|c| c.id != 0).collect())
    }

    pub async fn group_ids(&self) -> Result<Vec<u64>> {
        let v = self.get("group_poll", "/api/group/getlg/v4", None).await?;
        Ok(v["gridVerMap"].as_object().into_iter().flatten().map(|(k, _)| id_of(&k.as_str().into())).collect())
    }

    /// Groups with their member ids.
    pub async fn groups(&self, ids: &[u64]) -> Result<Vec<Group>> {
        let map: Map<String, Value> = ids.iter().map(|id| (id.to_string(), 0.into())).collect();
        let p = json!({ "gridVerMap": Value::Object(map).to_string() });
        let v = self.post("group", "/api/group/getmg-v2", p).await?;
        let groups = v["gridInfoMap"].as_object().into_iter().flatten();
        Ok(groups
            .map(|(id, g)| {
                let c = Contact {
                    id: id_of(&id.as_str().into()),
                    name: str_of(&g["name"]),
                    avatar: str_of(&g["avt"]),
                    extra: int_of(&g["totalMember"]),
                    is_friend: true,
                };
                // Entries look like "<uid>_<version>".
                let members = g["memVerList"].as_array().into_iter().flatten();
                let members = members.filter_map(|m| m.as_str()?.split('_').next()?.parse().ok()).collect();
                let deputies = g["adminIds"].as_array().into_iter().flatten().map(id_of).collect();
                Group { contact: c, members, owner: id_of(&g["creatorId"]), deputies }
            })
            .filter(|g| g.contact.id != 0)
            .collect())
    }

    /// Real ids behind the noised ones used by history sync.
    pub async fn resolve_ids(&self, noised: &[String]) -> Result<Vec<(String, u64)>> {
        let p = json!({ "globalUids": Value::from(noised).to_string() });
        Ok(crate::sync::resolved(&self.get("profile", "/api/gid/decrypt", Some(p)).await?).collect())
    }

    pub async fn pinned(&self) -> Result<Vec<Thread>> {
        let p = json!({ "imei": &*self.client.imei });
        let v = self.get("conversation", "/api/pinconvers/list", Some(p)).await?;
        let ids = v["conversations"].as_array().into_iter().flatten().filter_map(|c| c.as_str());
        Ok(ids
            .map(|c| Thread {
                kind: if c.starts_with('g') { Kind::Group } else { Kind::User },
                id: id_of(&c.trim_start_matches('u').into()),
            })
            .filter(|t| t.id != 0)
            .collect())
    }

    pub async fn pin(&self, t: Thread, on: bool) -> Result<()> {
        let id = format!("{}{}", if t.kind == Kind::Group { 'g' } else { 'u' }, t.id);
        let p = json!({ "actionType": if on { 1 } else { 2 }, "conversations": [id] });
        self.post("conversation", "/api/pinconvers/updatev2", p).await.map(drop)
    }

    /// For so many seconds; -1 is until further notice and 0 ends it.
    pub async fn mute(&self, t: Thread, secs: i64) -> Result<()> {
        let p = json!({ "toid": t.id.to_string(), "duration": if secs == 0 { -1 } else { secs },
            "action": if secs == 0 { 3 } else { 1 }, "startTime": now_ms() / 1000,
            "muteType": if t.kind == Kind::Group { 2 } else { 1 }, "imei": &*self.client.imei });
        self.post("profile", "/api/social/profile/setmute", p).await.map(drop)
    }

    /// Conversations and when each gets loud again, in seconds. 1 is never.
    pub async fn muted(&self) -> Result<Vec<(Thread, i64)>> {
        let v = self.get("profile", "/api/social/profile/getmute", Some(json!({ "imei": &*self.client.imei }))).await?;
        let pick = |k: &str, kind| {
            let list = v[k].as_array().cloned().unwrap_or_default();
            list.into_iter().map(move |e| {
                let (start, secs) = (int_of(&e["startTime"]), int_of(&e["duration"]));
                (Thread { kind, id: id_of(&e["id"]) }, if secs < 0 { 1 } else { start + secs })
            })
        };
        let now = now_ms() as i64 / 1000;
        let all = pick("chatEntries", Kind::User).chain(pick("groupChatEntries", Kind::Group));
        Ok(all.filter(|(t, until)| t.id != 0 && (*until == 1 || *until > now)).collect())
    }

    /// The hidden conversations, and the MD5 of the PIN that shows them.
    pub async fn hidden(&self) -> Result<(String, Vec<Thread>)> {
        let p = json!({ "imei": &*self.client.imei });
        let v = self.get("conversation", "/api/hiddenconvers/get-all", Some(p)).await?;
        Ok((str_of(&v["pin"]), hidden_threads(&v["threads"])))
    }

    pub async fn hide(&self, t: Thread, on: bool) -> Result<()> {
        let list = json!([{ "thread_id": t.id.to_string(), "is_group": (t.kind == Kind::Group) as u8 }]).to_string();
        let (add, del) = if on { (list, "[]".into()) } else { ("[]".to_owned(), list) };
        let p = json!({ "add_threads": add, "del_threads": del, "imei": &*self.client.imei });
        self.post("conversation", "/api/hiddenconvers/add-remove", p).await.map(drop)
    }

    pub async fn set_pin(&self, md5: &str) -> Result<()> {
        let p = json!({ "new_pin": md5, "imei": &*self.client.imei });
        self.get("conversation", "/api/hiddenconvers/update-pin", Some(p)).await.map(drop)
    }

    pub async fn archived(&self) -> Result<Vec<Thread>> {
        let p = json!({ "version": 1, "imei": &*self.client.imei });
        let v = self.get("label", "/api/archivedchat/list", Some(p)).await?;
        let list = v["items"].as_array().into_iter().flatten();
        let kind = |e: &Value| if int_of(&e["type"]) == 1 { Kind::Group } else { Kind::User };
        Ok(list.map(|e| Thread { kind: kind(e), id: id_of(&e["id"]) }).filter(|t| t.id != 0).collect())
    }

    pub async fn archive(&self, t: Thread, on: bool) -> Result<()> {
        let ids = json!([{ "id": t.id.to_string(), "type": (t.kind == Kind::Group) as u8 }]);
        let p = json!({ "actionType": if on { 0 } else { 1 }, "ids": ids, "version": now_ms(),
            "imei": &*self.client.imei });
        self.post("label", "/api/archivedchat/update", p).await.map(drop)
    }

    // ---- history ----

    /// One page of group history, newest first from `before` (0 = latest).
    pub async fn group_history(&self, group: u64, before: u64, old: bool) -> Result<Value> {
        let p = json!({ "groupId": group.to_string(), "globalMsgId": before.to_string(), "count": 50, "msgIds": [],
            "imei": &*self.client.imei, "src": if before == 0 { 1 } else { 3 } });
        let path = if old { "/api/cm/getoldv2" } else { "/api/cm/getrecentv2" };
        Ok(unwrap_json(&self.get("group_cloud_message", path, Some(p)).await?))
    }

    // ---- sending ----

    pub async fn send_text(
        &self,
        t: Thread,
        cli: u64,
        text: &str,
        quote: Option<&Message>,
        mentions: &[(u64, usize, usize)],
    ) -> Result<u64> {
        let group = t.kind == Kind::Group;
        let mut p = self.params(t, json!({ "message": text, "clientId": cli, "ttl": 0 }));
        if group {
            p["visibility"] = 0.into();
        } else {
            p["imei"] = (*self.client.imei).into();
        }
        let mentioned = group && !mentions.is_empty();
        if mentioned {
            let list: Vec<_> = mentions
                .iter()
                .map(|(uid, pos, len)| json!({ "uid": uid.to_string(), "pos": pos, "len": len, "type": 0 }))
                .collect();
            p["mentionInfo"] = Value::from(list).to_string().into();
        }
        let path = if let Some(q) = quote {
            p["qmsgOwner"] = q.from.to_string().into();
            p["qmsgId"] = q.id.to_string().into();
            p["qmsgCliId"] = q.cli_id.to_string().into();
            p["qmsgType"] = quote_type(&q.msg_type).into();
            p["qmsgTs"] = q.ts.to_string().into();
            p["qmsg"] = q.body.preview().into();
            p["qmsgTTL"] = 0.into();
            if group {
                p["qmsgAttach"] = json!({}).to_string().into();
            }
            "quote"
        } else if mentioned {
            "mention"
        } else if group {
            "sendmsg"
        } else {
            "sms"
        };
        let v = self.chat(t, &format!("/api/message/{path}"), &format!("/api/group/{path}"), p).await?;
        Ok(id_of(&v["msgId"]))
    }

    pub async fn send_sticker(&self, t: Thread, cli: u64, s: &Sticker) -> Result<u64> {
        let p = self.params(
            t,
            json!({ "stickerId": s.id, "cateId": s.cate, "type": s.kind, "clientId": cli,
            "imei": &*self.client.imei, "zsource": 101 }),
        );
        Ok(id_of(&self.chat(t, "/api/message/sticker", "/api/group/sticker", p).await?["msgId"]))
    }

    /// Uploads one file chunk by chunk, reading only a chunk at a time.
    /// `progress` gets the bytes the server has.
    pub async fn upload(
        &self,
        t: Thread,
        cli: u64,
        path: &Path,
        album: Option<Album>,
        progress: impl Fn(u64, u64),
    ) -> Result<Uploaded> {
        use std::io::Read;
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
        let size = std::fs::metadata(path)?.len();
        if size == 0 || size > self.acc.max_file_mb << 20 {
            return Err(Error::Other(format!("Tệp phải từ 1 byte đến {} MB", self.acc.max_file_mb)));
        }
        let dims = if is_photo(path) { imagesize::size(path).ok() } else { None };
        let (group, (key, id)) = (t.kind == Kind::Group, target(t));
        let chunks = size.div_ceil(self.acc.chunk as u64);
        let kind = if dims.is_some() { "photo_original" } else { "asyncfile" };
        let scope = if group { "group" } else { "message" };
        let base = format!("{}/api/{scope}/{kind}/upload", self.base("file")?);

        let mut file = std::fs::File::open(path)?;
        let mut hash = <md5::Md5 as md5::Digest>::new();
        let mut reply = Value::Null;
        progress(0, size);
        let mut sent = 0;
        for first in (1..=chunks).step_by(CHUNKS as usize) {
            let mut group_of = vec![];
            for chunk in first..=chunks.min(first + CHUNKS - 1) {
                let mut buf = Vec::new();
                (&mut file).take(self.acc.chunk as u64).read_to_end(&mut buf)?;
                md5::Digest::update(&mut hash, &buf);
                sent += buf.len() as u64;
                let mut p = json!({ "totalChunk": chunks, "fileName": name, "clientId": cli, "totalSize": size,
                    "imei": &*self.client.imei, "isE2EE": 0, "jxl": 0, "chunkId": chunk });
                p[key] = id.clone();
                let sealed = self.seal(&p)?;
                let url = self.client.url(&base, &[("type", if group { "11" } else { "2" }), ("params", &sealed)])?;
                let name = &name;
                group_of.push(async move {
                    let mut tries = 0;
                    // One lost part must not cost the whole file.
                    loop {
                        tries += 1;
                        let part = Part::bytes(buf.clone()).file_name(name.clone());
                        let part = part.mime_str("application/octet-stream")?;
                        let req = self.client.http.post(url.clone()).timeout(Duration::from_secs(300));
                        let got = async {
                            let res = req.multipart(Form::new().part("chunkContent", part)).send().await?;
                            res.error_for_status()?.bytes().await
                        };
                        match got.await {
                            Ok(bytes) => return open(&self.acc.secret, &bytes),
                            Err(e) if tries == 4 => return Err(e.into()),
                            Err(_) => tokio::time::sleep(Duration::from_secs(tries * 2)).await,
                        }
                    }
                });
            }
            let done = |v: &Value, k: &str| !v[k].is_null() && str_of(&v[k]) != "-1";
            let answers = futures_util::future::try_join_all(group_of).await?;
            if let Some(v) = answers.into_iter().find(|v| done(v, "photoId") || done(v, "fileId")) {
                reply = v;
            }
            progress(sent, size);
        }
        if reply.is_null() {
            return Err(Error::Other("Máy chủ không xác nhận tệp tải lên".into()));
        }

        let mut p = Map::new();
        p.insert(key.into(), id);
        p.insert("ttl".into(), 0.into());
        p.insert("zsource".into(), (-1).into());
        if let Some(d) = dims {
            p.extend([
                ("photoId".into(), reply["photoId"].clone()),
                ("clientId".into(), cli.to_string().into()),
                ("desc".into(), "".into()),
                ("width".into(), d.width.into()),
                ("height".into(), d.height.into()),
                ("rawUrl".into(), reply["normalUrl"].clone()),
                ("hdUrl".into(), reply["hdUrl"].clone()),
                ("thumbUrl".into(), reply["thumbUrl"].clone()),
                (if group { "oriUrl" } else { "normalUrl" }.into(), reply["normalUrl"].clone()),
                ("hdSize".into(), size.to_string().into()),
                ("jcp".into(), r#"{"convertible":"jxl"}"#.into()),
            ]);
            if let Some(a) = album {
                p.extend([
                    ("groupLayoutId".into(), a.id.to_string().into()),
                    ("isGroupLayout".into(), 1.into()),
                    ("idInGroup".into(), a.index.into()),
                    ("totalItemInGroup".into(), a.total.into()),
                    (
                        "extMsgProp".into(),
                        json!({ "groupMediaMsg": { "groupLayoutId": a.id.to_string() } }).to_string().into(),
                    ),
                ]);
            }
            return Ok(Uploaded { params: p, wait_for: None, endpoint: "photo_original/send" });
        }
        p.extend([
            ("fileId".into(), reply["fileId"].clone()),
            ("checksum".into(), hex::encode(md5::Digest::finalize(hash)).into()),
            ("checksumSha".into(), "".into()),
            ("extention".into(), ext.into()),
            ("totalSize".into(), size.into()),
            ("fileName".into(), name.into()),
            ("clientId".into(), cli.into()),
            ("fType".into(), 1.into()),
            ("fileCount".into(), 0.into()),
            ("fdata".into(), "{}".into()),
        ]);
        Ok(Uploaded { params: p, wait_for: Some(str_of(&reply["fileId"])), endpoint: "asyncfile/msg" })
    }

    pub async fn send_uploaded(&self, t: Thread, up: Uploaded) -> Result<u64> {
        let scope = if t.kind == Kind::Group { "group" } else { "message" };
        let path = format!("/api/{scope}/{}", up.endpoint);
        Ok(id_of(&self.post("file", &path, Value::Object(up.params)).await?["msgId"]))
    }

    /// Sends an uploaded video so that it plays inside the conversation. `thumb` is an uploaded picture.
    pub async fn send_video(
        &self,
        t: Thread,
        cli: u64,
        url: &str,
        thumb: &str,
        size: u64,
        v: &video::Info,
    ) -> Result<u64> {
        let info = json!({ "videoUrl": url, "thumbUrl": thumb, "duration": v.ms, "width": v.w, "height": v.h,
            "fileSize": size, "title": "", "properties": { "color": -1, "size": -1, "type": 1003, "subType": 0,
            "ext": { "sSrcType": -1, "sSrcStr": "", "msg_warning_type": 0 } } });
        let p = json!({ "ttl": 0, "zsource": 704, "msgType": 5, "clientId": cli.to_string(),
            "msgInfo": info.to_string(), "imei": &*self.client.imei });
        self.forward_media(t, p).await
    }

    /// Sends an uploaded recording as a voice message.
    pub async fn send_voice(&self, t: Thread, cli: u64, url: &str, size: u64) -> Result<u64> {
        let info = json!({ "voiceUrl": url, "m4aUrl": url, "fileSize": size });
        let p = json!({ "ttl": 0, "zsource": -1, "msgType": 3, "clientId": cli.to_string(),
            "msgInfo": info.to_string(), "imei": &*self.client.imei });
        self.forward_media(t, p).await
    }

    /// A new message around something the server already has.
    async fn forward_media(&self, t: Thread, mut p: Value) -> Result<u64> {
        let path = if t.kind == Kind::Group {
            p["grid"] = t.id.to_string().into();
            p["visibility"] = 0.into();
            "/api/group/forward"
        } else {
            p["toId"] = t.id.to_string().into();
            "/api/message/forward"
        };
        Ok(id_of(&self.post("file", path, p).await?["msgId"]))
    }

    // ---- message actions ----

    pub async fn react(&self, t: Thread, m: &Message, code: &str, rtype: i32) -> Result<()> {
        let body = json!({ "rMsg": [{ "gMsgID": m.id, "cMsgID": m.cli_id, "msgType": 1 }], "rIcon": code,
            "rType": rtype, "source": 6 });
        let mut p = self.params(t, json!({ "react_list": [{ "message": body.to_string(), "clientId": now_ms() }] }));
        if t.kind == Kind::Group {
            p["imei"] = (*self.client.imei).into();
        }
        let path = if t.kind == Kind::Group { "/api/group/reaction" } else { "/api/message/reaction" };
        self.post("reaction", path, p).await.map(drop)
    }

    pub async fn undo(&self, t: Thread, id: u64, cli: u64) -> Result<()> {
        let mut p =
            self.params(t, json!({ "msgId": id.to_string(), "clientId": now_ms(), "cliMsgIdUndo": cli.to_string() }));
        if t.kind == Kind::Group {
            p["visibility"] = 0.into();
            p["imei"] = (*self.client.imei).into();
        }
        self.chat(t, "/api/message/undo", "/api/group/undomsg", p).await.map(drop)
    }

    pub async fn typing(&self, t: Thread) -> Result<()> {
        let mut p = self.params(t, json!({ "imei": &*self.client.imei }));
        if t.kind == Kind::User {
            p["destType"] = 3.into();
        }
        self.chat(t, "/api/message/typing", "/api/group/typing", p).await.map(drop)
    }

    pub async fn seen(&self, t: Thread, m: &Message, me: u64) -> Result<()> {
        let to = if t.kind == Kind::Group || m.from == me { t.id } else { 0 };
        let mut info = json!({ "data": [{ "cmi": m.cli_id.to_string(), "gmi": m.id.to_string(),
            "si": m.from.to_string(), "di": to.to_string(), "mt": m.msg_type, "st": 0, "at": 0, "cmd": 0, "ts": 0 }] });
        info[if t.kind == Kind::Group { "grid" } else { "senderId" }] = t.id.to_string().into();
        let mut p = json!({ "msgInfos": info.to_string() });
        if t.kind == Kind::Group {
            p["imei"] = (*self.client.imei).into();
        }
        self.chat(t, "/api/message/seenv2", "/api/group/seenv2", p).await.map(drop)
    }

    // ---- stickers ----

    /// Two searches: one by meaning, which knows few but fitting ones, and one by name.
    pub async fn find_stickers(&self, keyword: &str) -> Result<Vec<Sticker>> {
        let imei = &*self.client.imei;
        let p = json!({ "keyword": keyword, "gif": 1, "guggy": 0, "imei": imei });
        let suggested = self.get("sticker", "/api/message/sticker/suggest/stickers", Some(p));
        let p = json!({ "keyword": keyword, "limit": 60, "srcType": 0, "imei": imei });
        let named = self.get("sticker", "/api/message/sticker/search", Some(p));
        let (suggested, named) = tokio::join!(suggested, named);
        let mut out: Vec<Sticker> = vec![];
        for list in
            [suggested.as_ref().map(|v| packs::stickers(&v["sugg_sticker"])), named.as_ref().map(packs::stickers)]
        {
            for s in list.unwrap_or_default() {
                if out.iter().all(|o| o.id != s.id) {
                    out.push(s);
                }
            }
        }
        match (suggested, named) {
            (Err(e), Err(_)) => Err(e),
            _ => Ok(out),
        }
    }

    /// What has to be known of a sticker to send it.
    pub async fn sticker(&self, id: u64) -> Result<Sticker> {
        let v = self.get("sticker", "/api/message/sticker/sticker_detail", Some(json!({ "sid": id }))).await?;
        Ok(Sticker { id, cate: id_of(&v["cateId"]), kind: id_of(&v["type"]), url: packs::picture(id) })
    }

    /// The packs of this account. Returns them, or where they are, and which are not for it.
    pub async fn packs(&self) -> Result<Value> {
        self.get("sticker", "/api/message/sticker/category/list/v2", Some(json!({}))).await
    }

    pub async fn pack(&self, id: u64) -> Result<Vec<Sticker>> {
        let p = json!({ "cid": id.to_string() });
        Ok(packs::stickers(&self.get("sticker", "/api/message/sticker/category/sticker_detail", Some(p)).await?))
    }
}

fn user(u: &Value) -> Contact {
    let id = ["userId", "id", "uid"].iter().map(|k| id_of(&u[*k])).find(|id| *id != 0);
    let name = ["displayName", "zaloName", "dName"].iter().map(|k| str_of(&u[*k])).find(|n| !n.is_empty());
    Contact {
        id: id.unwrap_or(0),
        name: name.unwrap_or_default(),
        avatar: str_of(&u["avatar"]),
        extra: int_of(&u["lastActionTime"]),
        is_friend: int_of(&u["isFr"]) == 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn photos_sent_together_share_a_grid() {
        assert_eq!(Album::places(1, 7), [None]);
        let two = Album::places(2, 7);
        assert_eq!(two[1], Some(Album { id: 7, index: 1, total: 2 }));
        let many = Album::places(13, 7);
        assert_eq!(many[9], Some(Album { id: 7, index: 9, total: 10 }));
        assert_eq!(many[10], Some(Album { id: 8, index: 0, total: 3 }));
        // The eleventh alone is an ordinary photo.
        assert_eq!(Album::places(11, 7)[10], None);
        assert!(Album::places(0, 7).is_empty());
    }

    #[test]
    fn user_shapes() {
        let c = user(&json!({"userId":"12","displayName":"","zaloName":"Z","avatar":"a","isFr":1,"lastActionTime":5}));
        assert_eq!((c.id, c.name.as_str(), c.extra, c.is_friend), (12, "Z", 5, true));
        assert_eq!(user(&json!({"id": 7, "dName": "D"})).name, "D");
        assert_eq!(user(&Value::Null).id, 0);
    }
}
