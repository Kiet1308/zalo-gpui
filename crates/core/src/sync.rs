//! History sync from the phone: wire format only. The engine drives the conversation.

pub use crate::zproto::KeyPair as Keys;
use crate::{
    Body, Error, Message, Quote, Result, Status,
    http::{Client, is_zalo_host},
    id_of, int_of, parse_body, str_of,
    zproto::ZProto,
};
use serde_json::{Value, json};
use std::collections::HashMap;

/// Set by the phone while it works on a request.
pub fn device_error(status: i64) -> Option<&'static str> {
    Some(match status {
        6 => "Bạn đã từ chối đồng bộ trên điện thoại",
        7 => "Đã huỷ đồng bộ trên điện thoại",
        8 => "Điện thoại đang đồng bộ với thiết bị khác",
        9 => "Điện thoại không đủ bộ nhớ để đồng bộ",
        10 => "Zalo trên điện thoại đã đăng xuất",
        _ => return None,
    })
}

pub struct Conversation {
    pub partition: String,
    /// Noised id, resolved through the server.
    pub id: String,
    pub last_ts: i64,
}

pub struct Raw {
    pub sender: String,
    pub cli: u64,
    pub status: i64,
    pub kind: i64,
    pub ts: i64,
    pub id: u64,
    pub content: String,
    pub attach: Value,
    /// (owner, message id, name, text)
    pub quote: Option<(String, u64, String, String)>,
}

/// The module's address changes with every web release.
pub async fn download_module(client: &Client) -> Result<Vec<u8>> {
    let missing = || Error::Other("Không tìm thấy module đồng bộ trên Zalo Web".into());
    let get =
        async |url: String| -> Result<reqwest::Response> { Ok(client.http.get(url).send().await?.error_for_status()?) };
    let page = get("https://chat.zalo.me/".into()).await?.text().await?;
    let worker = find(&page, "sync-v2-worker.", ".js").ok_or_else(missing)?;
    let script = get(format!("https://chat.zalo.me/{worker}")).await?.text().await?;
    let path = find(&script, "libs/libzproto_wasm_bg.", ".wasm").ok_or_else(missing)?;
    let bytes = get(format!("https://chat.zalo.me/{path}")).await?.bytes().await?;
    if !bytes.starts_with(b"\0asm") {
        return Err(missing());
    }
    Ok(bytes.to_vec())
}

/// `start<hex>end` anywhere in `text`.
fn find<'a>(text: &'a str, start: &str, end: &str) -> Option<&'a str> {
    text.match_indices(start).find_map(|(at, _)| {
        let rest = &text[at + start.len()..];
        let hex = rest.bytes().take_while(u8::is_ascii_hexdigit).count();
        (hex > 0 && rest[hex..].starts_with(end)).then(|| &text[at..at + start.len() + hex + end.len()])
    })
}

pub fn request(sync_id: &str, kind: &str, queries: Value, index: u32, id: &Keys, ephemeral: &Keys) -> Value {
    use base64::{Engine, engine::general_purpose::STANDARD as B64};
    json!({
        "syncId": sync_id, "syncType": 0, "toDevice": 0, "tempKey": "", "ver": 1, "ussidx": index,
        "ek": B64.encode(&ephemeral.public), "ik": B64.encode(&id.public),
        "deviceName": "Zalo GPUI - Windows",
        "req": { "type": kind, "priority": if kind == "conversation" { 0 } else { 2 }, "queries": queries, "batchSize": 2000 },
    })
}

/// Decrypts and unpacks what the phone uploaded. `files` are (is metadata, content) in order.
pub fn unpack(wasm: &[u8], files: &[(bool, Vec<u8>)], id: &Keys, ephemeral: &Keys) -> Result<Vec<Vec<u8>>> {
    let mut z = ZProto::new(wasm)?;
    let (mut record, mut plain) = (vec![], vec![]);
    // Metadata first: it carries the key for the rest.
    for (_, file) in files.iter().filter(|f| f.0) {
        for chunk in split(file)? {
            let (text, r) = z.open_metadata(chunk, id, ephemeral)?;
            record = r;
            plain.push(text);
        }
    }
    for (_, file) in files.iter().filter(|f| !f.0) {
        if record.is_empty() {
            return Err(Error::Crypto("sync keys missing"));
        }
        for chunk in split(file)? {
            plain.push(z.open_message(chunk, &record)?);
        }
    }
    plain.into_iter().filter(|p| !p.is_empty()).map(|p| unzstd(&p)).collect()
}

fn unzstd(data: &[u8]) -> Result<Vec<u8>> {
    use std::io::Read;
    let mut out = vec![];
    let decoder = ruzstd::decoding::StreamingDecoder::new(data).map_err(|_| Error::Crypto("zstd"))?;
    decoder.take(128 << 20).read_to_end(&mut out).map_err(|_| Error::Crypto("zstd"))?;
    Ok(out)
}

/// A file is a list of `[u32 length][chunk]`.
fn split(mut file: &[u8]) -> Result<Vec<&[u8]>> {
    let mut out = vec![];
    while !file.is_empty() {
        let (head, rest) = file.split_at_checked(4).ok_or(Error::Crypto("sync file"))?;
        let len = u32::from_le_bytes([head[0], head[1], head[2], head[3]]) as usize;
        let (chunk, rest) = rest.split_at_checked(len).ok_or(Error::Crypto("sync file"))?;
        out.push(chunk);
        file = rest;
    }
    Ok(out)
}

// ---- protobuf ----

enum Field<'a> {
    Int(u64),
    Bytes(&'a [u8]),
}

impl Field<'_> {
    fn int(&self) -> u64 {
        if let Field::Int(v) = self { *v } else { 0 }
    }

    fn text(&self) -> String {
        if let Field::Bytes(b) = self { String::from_utf8_lossy(b).into_owned() } else { String::new() }
    }

    fn bytes(&self) -> &[u8] {
        if let Field::Bytes(b) = self { b } else { &[] }
    }
}

fn fields(mut buf: &[u8], mut each: impl FnMut(u64, Field) -> Result<()>) -> Result<()> {
    const BAD: Error = Error::Crypto("sync data");
    fn varint(buf: &mut &[u8]) -> Result<u64> {
        let mut v = 0u64;
        for shift in (0..64).step_by(7) {
            let (b, rest) = buf.split_first().ok_or(BAD)?;
            *buf = rest;
            v |= u64::from(b & 0x7f) << shift;
            if b & 0x80 == 0 {
                return Ok(v);
            }
        }
        Err(BAD)
    }
    while !buf.is_empty() {
        let tag = varint(&mut buf)?;
        let mut take = |n: usize| {
            let (head, rest) = buf.split_at_checked(n).ok_or(BAD)?;
            buf = rest;
            Ok::<_, Error>(head)
        };
        match tag & 7 {
            0 => each(tag >> 3, Field::Int(varint(&mut buf)?))?,
            1 => drop(take(8)?),
            5 => drop(take(4)?),
            2 => {
                let n = varint(&mut buf)? as usize;
                let (head, rest) = buf.split_at_checked(n).ok_or(BAD)?;
                buf = rest;
                each(tag >> 3, Field::Bytes(head))?;
            }
            _ => return Err(BAD),
        }
    }
    Ok(())
}

pub fn conversations(chunk: &[u8]) -> Result<Vec<Conversation>> {
    let mut out = vec![];
    fields(chunk, |n, f| {
        if n != 2 {
            return Ok(());
        }
        let (mut id, mut kind, mut last_ts) = (String::new(), 0, 0);
        fields(f.bytes(), |n, f| {
            match n {
                1 => id = f.text(),
                2 => kind = f.int(),
                4 => last_ts = f.int() as i64,
                _ => {}
            }
            Ok(())
        })?;
        let partition = format!("{}/{id}", if kind == 2 { "group" } else { "oneone" });
        out.push(Conversation { partition, id, last_ts });
        Ok(())
    })?;
    Ok(out)
}

/// (partition, messages)
pub fn messages(chunk: &[u8]) -> Result<Vec<(String, Vec<Raw>)>> {
    let mut out = vec![];
    fields(chunk, |n, f| {
        if n != 2 {
            return Ok(());
        }
        let (mut id, mut list) = (String::new(), vec![]);
        fields(f.bytes(), |n, f| {
            match n {
                1 => id = f.text(),
                2 => list.push(message(f.bytes())?),
                _ => {}
            }
            Ok(())
        })?;
        out.push((id, list));
        Ok(())
    })?;
    Ok(out)
}

fn message(buf: &[u8]) -> Result<Raw> {
    let mut m = Raw {
        sender: String::new(),
        cli: 0,
        status: 0,
        kind: 0,
        ts: 0,
        id: 0,
        content: String::new(),
        attach: Value::Null,
        quote: None,
    };
    fields(buf, |n, f| {
        match n {
            1 => m.sender = f.text(),
            2 => m.cli = f.int(),
            3 => m.status = f.int() as i64,
            4 => m.kind = f.int() as i32 as i64,
            5 => m.ts = f.int() as i64,
            6 => m.id = f.int(),
            7 => m.content = f.text(),
            8 => fields(f.bytes(), |n, f| {
                match n {
                    1 if m.attach.is_null() => m.attach = attach(f.bytes())?,
                    4 => m.quote = Some(quote(f.bytes())?),
                    _ => {}
                }
                Ok(())
            })?,
            _ => {}
        }
        Ok(())
    })?;
    Ok(m)
}

fn attach(buf: &[u8]) -> Result<Value> {
    let mut v = json!({});
    fields(buf, |n, f| {
        let key = match n {
            1 => "type",
            3 => "action",
            4 => "params",
            5 => "title",
            6 => "href",
            7 => "thumb",
            8 => "description",
            9 => "catId",
            10 => "id",
            _ => return Ok(()),
        };
        v[key] = if n >= 9 { f.int().into() } else { f.text().into() };
        Ok(())
    })?;
    Ok(v)
}

fn quote(buf: &[u8]) -> Result<(String, u64, String, String)> {
    let mut q = (String::new(), 0, String::new(), String::new());
    fields(buf, |n, f| {
        match n {
            2 => q.0 = f.text(),
            4 => q.2 = f.text(),
            6 => q.1 = f.int(),
            7 => q.3 = f.text(),
            _ => {}
        }
        Ok(())
    })?;
    Ok(q)
}

// Kinds in the phone's own numbering, which differs from the one used inside quotes.
const CONTACT: i64 = 12;
const GROUP_NOTICE: i64 = 20;
const CARD: i64 = 21;
const FILE: i64 = 22;
const POLL: i64 = 26;
const DELETED: i64 = 33;
const RECALLED: i64 = 36;

fn type_name(kind: i64) -> &'static str {
    match kind {
        2 => "chat.doodle",
        3 | 4 | 31 => "chat.photo",
        6 => "chat.voice",
        10 => "chat.sticker",
        18 => "chat.location.new",
        19 | 25 => "chat.video.msg",
        22 => "share.file",
        23 => "chat.gif",
        _ => "webchat",
    }
}

/// One line for kinds that have no view of their own yet.
fn label(kind: i64, content: &str, attach: &Value) -> Option<String> {
    let title = ["title", "description"].iter().map(|k| str_of(&attach[*k])).find(|s| !s.is_empty());
    let name = match kind {
        CONTACT => "Danh thiếp",
        CARD => "Thiệp",
        POLL => "Bình chọn",
        GROUP_NOTICE => {
            let written = Some(content.trim()).filter(|c| !c.is_empty() && !c.starts_with('{'));
            return Some(written.map(str::to_owned).or(title).unwrap_or_else(|| "Nhóm có thay đổi".into()));
        }
        _ => return None,
    };
    Some(match title {
        Some(t) => format!("[{name}] {t}"),
        None => format!("[{name}]"),
    })
}

/// Works from what the message contains. The numeric kinds differ between app versions and are only a hint.
fn body_of(kind: i64, content: String, attach: &Value) -> Body {
    let object = serde_json::from_str::<Value>(&content).ok().filter(Value::is_object);
    if kind == RECALLED {
        return Body::Recalled;
    }
    if let Some(label) =
        label(kind, &content, if attach.is_object() { attach } else { object.as_ref().unwrap_or(&Value::Null) })
    {
        let raw = json!({ "k": kind, "c": content, "a": attach }).to_string().chars().take(8_000).collect();
        return Body::Other { label, raw };
    }
    // Formatted text carries its plain form as the title.
    if attach["action"] == "rtf" {
        let title = str_of(&attach["title"]);
        return Body::Text { text: if title.is_empty() { content } else { title } };
    }
    // A file may say nothing but its name and where it is, which looks like a link. Here the kind has to decide.
    let shape_of = |v: &Value| if kind == FILE { "share.file" } else { guess(v).unwrap_or(type_name(kind)) };
    let has_attach = attach.as_object().is_some_and(|a| !a.is_empty());
    if has_attach {
        let shape = shape_of(attach);
        let written = object.is_none() && !content.trim().is_empty();
        // Text with a link preview: the text is the message.
        if written && matches!(shape, "chat.recommended" | "webchat") {
            return Body::Text { text: content };
        }
        let mut body = parse_body(shape, attach);
        if let (Body::Photo { caption, .. }, true) = (&mut body, written) {
            *caption = content.clone();
        }
        if let (Body::File { name, .. }, true) = (&mut body, written)
            && name.is_empty()
        {
            *name = content.clone();
        }
        if !matches!(body, Body::Other { .. }) {
            return body;
        }
    }
    match object {
        Some(v) => match parse_body(shape_of(&v), &v) {
            Body::Other { .. } => Body::unknown(&json!({ "k": kind, "c": v, "a": attach })),
            body => body,
        },
        None if !content.trim().is_empty() => Body::Text { text: content },
        None => Body::unknown(&json!({ "k": kind, "a": attach })),
    }
}

/// The message type an attachment looks like.
fn guess(v: &Value) -> Option<&'static str> {
    let set = |k: &str| !matches!(str_of(&v[k]).as_str(), "" | "0");
    let p = crate::unwrap_json(&v["params"]);
    let has = |k: &str| !p[k].is_null() && !matches!(str_of(&p[k]).as_str(), "" | "0");
    let path = str_of(&v["href"]).to_lowercase();
    let path = path.split(['?', '#']).next().unwrap_or_default();
    let ends = |list: &[&str]| list.iter().any(|e| path.ends_with(e));
    Some(if set("id") && (set("catId") || set("cateId")) {
        "chat.sticker"
    } else if has("fileSize") && (has("fileExt") || has("fType") || has("checksum")) && !has("width") {
        "share.file"
    } else if has("latitude") || has("longitude") {
        "chat.location.new"
    } else if has("video_width") || has("video_height") || ends(&[".mp4"]) {
        "chat.video.msg"
    } else if ends(&[".aac", ".m4a", ".amr", ".mp3"]) {
        "chat.voice"
    } else if has("width") || has("hd") || ends(&[".jpg", ".jpeg", ".png", ".webp", ".gif", ".jxl"]) {
        "chat.photo"
    } else if set("href") {
        "chat.recommended"
    } else {
        return None;
    })
}

/// Type name that goes with a body, as the server spells it.
fn name_of(body: &Body, hint: &'static str) -> &'static str {
    match body {
        Body::Text { .. } => "webchat",
        Body::Photo { .. } if matches!(hint, "chat.doodle" | "chat.gif") => hint,
        Body::Photo { .. } => "chat.photo",
        Body::Sticker { .. } => "chat.sticker",
        Body::Video { .. } => "chat.video.msg",
        Body::Voice { .. } => "chat.voice",
        Body::File { .. } => "share.file",
        Body::Link { .. } => "chat.recommended",
        Body::Location { .. } => "chat.location.new",
        Body::Recalled | Body::Other { .. } => hint,
        Body::Call { .. } => "chat.recommended",
    }
}

/// `ids` maps noised ids to real ones, `names` real ids to display names.
pub fn to_message(r: Raw, me: u64, ids: &HashMap<String, u64>, names: &HashMap<u64, String>) -> Option<Message> {
    let id = if r.id != 0 { r.id } else { r.cli };
    let from = *ids.get(&r.sender)?;
    if id == 0 || r.ts == 0 || r.kind == DELETED {
        return None;
    }
    let msg_type = type_name(r.kind);
    let body = body_of(r.kind, r.content, &r.attach);
    let msg_type = name_of(&body, msg_type);
    let quote = r.quote.map(|(owner, msg_id, name, text)| {
        let text = if text.is_empty() { "[Đính kèm]".into() } else { Body::Text { text }.preview() };
        Box::new(Quote { owner: ids.get(&owner).copied().unwrap_or(0), msg_id, name, text })
    });
    Some(Message {
        id,
        cli_id: r.cli,
        from,
        from_name: names.get(&from).cloned().unwrap_or_default(),
        ts: r.ts,
        msg_type: msg_type.into(),
        body,
        quote,
        status: match r.status {
            5 if from == me => Status::Seen,
            4 if from == me => Status::Delivered,
            _ => Status::Sent,
        },
        reacts: vec![],
    })
}

/// The file's url and whether it carries the keys, or why the phone failed to send it.
pub type File = std::result::Result<(String, bool), i64>;

/// A finished batch: its position, whether it is the last one, and its file.
pub fn batch(v: &Value) -> Option<(i64, bool, File)> {
    let idx = v["idx"].as_i64()?;
    let last = v["isLast"].as_bool().unwrap_or(int_of(&v["isLast"]) == 1);
    let code = if v["errorCode"].is_null() { int_of(&v["err"]) } else { int_of(&v["errorCode"]) };
    let url = str_of(&v["msgUrl"]);
    let ok = url::Url::parse(&url).is_ok_and(|u| u.scheme() == "https" && u.host_str().is_some_and(is_zalo_host));
    let file = if code == 0 && ok { Ok((url, int_of(&v["batchType"]) == 2)) } else { Err(code) };
    Some((idx, last, file))
}

/// Real ids from the server's answer.
pub fn resolved(v: &Value) -> impl Iterator<Item = (String, u64)> + '_ {
    let map = if v["data"].is_object() { &v["data"] } else { v };
    map.as_object().into_iter().flatten().map(|(k, v)| (k.clone(), id_of(v))).filter(|(_, id)| *id != 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tag(n: u64, wire: u64, out: &mut Vec<u8>) {
        varint(n << 3 | wire, out);
    }
    fn varint(mut v: u64, out: &mut Vec<u8>) {
        while v >= 0x80 {
            out.push(v as u8 | 0x80);
            v >>= 7;
        }
        out.push(v as u8);
    }
    fn int(n: u64, v: u64) -> Vec<u8> {
        let mut out = vec![];
        tag(n, 0, &mut out);
        varint(v, &mut out);
        out
    }
    fn blob(n: u64, b: &[u8]) -> Vec<u8> {
        let mut out = vec![];
        tag(n, 2, &mut out);
        varint(b.len() as u64, &mut out);
        out.extend(b);
        out
    }

    #[test]
    fn finds_hashed_names() {
        assert_eq!(find("x sync-v2-worker.a0f.js y", "sync-v2-worker.", ".js"), Some("sync-v2-worker.a0f.js"));
        assert_eq!(find("sync-v2-worker.zz.js", "sync-v2-worker.", ".js"), None);
    }

    #[test]
    fn decodes_conversations_and_messages() {
        let conv = [blob(1, b"AB"), int(2, 2), int(4, 1_700_000_000_000)].concat();
        let list = conversations(&[int(1, 1), blob(2, &conv)].concat()).unwrap();
        assert_eq!((list[0].partition.as_str(), list[0].last_ts), ("group/AB", 1_700_000_000_000));

        let photo = [blob(6, b"https://h"), blob(7, b"https://t"), blob(4, br#"{"width":10,"height":20}"#)].concat();
        let meta = [blob(1, &photo), blob(4, &[blob(2, b"Q"), int(6, 5), blob(7, b"cu")].concat())].concat();
        let text = [blob(1, b"S"), int(2, 11), int(3, 5), int(4, 1), int(5, 99), int(6, 7001), blob(7, b"hi")].concat();
        let pic = [blob(1, b"S"), int(2, 12), int(4, 32), int(5, 100), int(6, 7002), blob(8, &meta)].concat();
        let part = [blob(1, b"oneone/X"), blob(2, &text), blob(2, &pic)].concat();
        let got = messages(&blob(2, &part)).unwrap().remove(0);
        assert_eq!(got.0, "oneone/X");
        let ids = HashMap::from([("S".to_string(), 42), ("Q".to_string(), 43)]);
        let mut it = got.1.into_iter().filter_map(|r| to_message(r, 42, &ids, &HashMap::new()));
        let m = it.next().unwrap();
        assert_eq!((m.id, m.from, m.status), (7001, 42, Status::Seen));
        let m = it.next().unwrap();
        assert!(matches!(&m.body, Body::Photo { url, w: 10, h: 20, .. } if url == "https://h"));
        assert_eq!(m.quote.unwrap().owner, 43);
    }

    #[test]
    fn bodies_come_from_structure_not_kind() {
        let text = |kind, s: &str| body_of(kind, s.into(), &Value::Null);
        for kind in [0, 1, 7, 999] {
            assert_eq!(text(kind, "chào"), Body::Text { text: "chào".into() });
        }
        // Text that merely looks like data stays text.
        assert_eq!(text(0, "123"), Body::Text { text: "123".into() });
        assert_eq!(text(0, "{ không phải json"), Body::Text { text: "{ không phải json".into() });
        assert!(matches!(text(0, ""), Body::Other { .. }));

        let photo = json!({"href":"https://x/a.jpg","thumb":"https://x/t","params":"{\"width\":10,\"height\":20}"});
        match body_of(0, "xem này".into(), &photo) {
            Body::Photo { w: 10, h: 20, caption, .. } => assert_eq!(caption, "xem này"),
            b => panic!("{b:?}"),
        }
        assert!(matches!(body_of(0, photo.to_string(), &Value::Null), Body::Photo { .. }));
        let file = json!({"title":"a.zip","href":"https://x/a","params":"{\"fileSize\":\"9\",\"fileExt\":\"zip\"}"});
        assert!(matches!(body_of(7, String::new(), &file), Body::File { size: 9, .. }));
        let sticker = json!({"id": 22, "catId": 5, "type": "1"});
        assert!(matches!(body_of(0, String::new(), &sticker), Body::Sticker { id: 22, .. }));
        let voice = json!({"href":"https://x/v.m4a?k=1","params":"{\"duration\":3000}"});
        assert!(matches!(body_of(0, String::new(), &voice), Body::Voice { .. }));
        let video = json!({"href":"https://x/v.mp4","thumb":"https://x/t.jpg","params":"{\"duration\":3000,\"video_width\":4}"});
        assert!(matches!(body_of(0, String::new(), &video), Body::Video { .. }));
        let link = json!({"href":"https://x/","title":"X"});
        assert!(matches!(body_of(0, String::new(), &link), Body::Link { .. }));
        assert_eq!(body_of(38, "đọc https://x/".into(), &link), Body::Text { text: "đọc https://x/".into() });

        // A file that gives little away.
        let file = json!({"title":"bài.docx","href":"https://x.dlfl.vn/a/b","params":"{\"fileSize\":\"2048\"}"});
        let want = Body::File { url: "https://x.dlfl.vn/a/b".into(), name: "bài.docx".into(), size: 2048 };
        assert_eq!(body_of(22, "bài.docx".into(), &file), want);
        let bare = json!({"href":"https://x.dlfl.vn/a/b"});
        assert!(matches!(body_of(22, "a.mp3".into(), &bare), Body::File { name, .. } if name == "a.mp3"));
        // Kinds as the phone numbers them.
        assert_eq!(body_of(36, String::new(), &json!({"params":"{}"})), Body::Recalled);
        let rtf = json!({"action":"rtf","title":"đậm","params":"{}"});
        assert_eq!(body_of(0, String::new(), &rtf), Body::Text { text: "đậm".into() });
        let is = |b: Body, want: &str| assert_eq!(b.preview(), want);
        is(body_of(12, String::new(), &json!({"title":"An"})), "[Danh thiếp] An");
        is(body_of(26, String::new(), &json!({})), "[Bình chọn]");
        is(body_of(20, r#"{"users":[1]}"#.into(), &Value::Null), "Nhóm có thay đổi");
        is(body_of(20, "An đã vào nhóm".into(), &Value::Null), "An đã vào nhóm");
        assert!(matches!(body_of(10, String::new(), &sticker), Body::Sticker { id: 22, .. }));

        // Unknown data keeps its original for later.
        match body_of(77, r#"{"zz":1}"#.into(), &Value::Null) {
            Body::Other { raw, .. } => assert!(raw.contains("zz") && raw.contains("77")),
            b => panic!("{b:?}"),
        }
    }

    #[test]
    fn rejects_damaged_data() {
        assert!(conversations(&[0x12, 0x7f, 1]).is_err());
        assert!(messages(&[0x80]).is_err());
        assert!(split(&[9, 0, 0, 0, 1]).is_err());
        assert_eq!(split(&[1, 0, 0, 0, 7]).unwrap(), [&[7]]);
        assert!(unzstd(b"nope").is_err());
    }

    #[test]
    fn batches_only_from_zalo() {
        let ok = json!({"idx":0,"isLast":true,"err":0,"batchType":2,"msgUrl":"https://f.zdn.vn/a"});
        assert!(matches!(batch(&ok), Some((0, true, Ok((_, true))))));
        let bad = json!({"idx":1,"isLast":false,"err":0,"msgUrl":"https://evil.com/a"});
        assert!(matches!(batch(&bad), Some((1, false, Err(0)))));
        assert!(batch(&json!({})).is_none());
    }
}
