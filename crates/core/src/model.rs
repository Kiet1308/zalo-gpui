use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
#[repr(u8)]
pub enum Kind {
    User = 0,
    Group = 1,
}

impl From<u8> for Kind {
    fn from(v: u8) -> Self {
        if v == 0 { Kind::User } else { Kind::Group }
    }
}

/// Zalo ids are decimal strings that fit a u64, so they are kept as integers everywhere.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
pub struct Thread {
    pub kind: Kind,
    pub id: u64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Contact {
    pub id: u64,
    pub name: String,
    pub avatar: String,
    /// Last activity in ms for users, member count for groups.
    pub extra: i64,
    pub is_friend: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Conv {
    pub thread: Thread,
    pub name: String,
    pub avatar: String,
    pub preview: String,
    /// Who the preview is from.
    pub last_from: u64,
    pub last_name: String,
    pub last_ts: i64,
    pub unread: u32,
    pub pinned: bool,
    pub muted: bool,
    /// Only shown to whoever knows the PIN.
    pub hidden: bool,
    /// In the other tab, out of the way.
    pub archived: bool,
    /// Taken off the list until somebody writes again.
    pub removed: bool,
}

impl Conv {
    /// Must not call for attention.
    pub fn quiet(&self) -> bool {
        self.muted || self.hidden || self.archived
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t")]
pub enum Body {
    Text {
        text: String,
    },
    Photo {
        url: String,
        thumb: String,
        w: u32,
        h: u32,
        caption: String,
    },
    Sticker {
        id: u64,
        cate: u64,
        kind: u64,
    },
    Video {
        url: String,
        thumb: String,
        w: u32,
        h: u32,
        secs: u32,
    },
    Voice {
        url: String,
        /// Length in milliseconds, 0 when unknown.
        #[serde(default)]
        ms: u32,
    },
    File {
        url: String,
        name: String,
        size: u64,
    },
    Link {
        url: String,
        title: String,
        desc: String,
        thumb: String,
    },
    Location {
        lat: f64,
        lng: f64,
        label: String,
    },
    Recalled,
    Call {
        missed: bool,
        /// Going on right now.
        ringing: bool,
        secs: u32,
    },
    /// `raw` keeps what arrived, so a later version can show it without asking the phone again.
    Other {
        label: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        raw: String,
    },
}

impl Body {
    pub fn unknown(raw: &Value) -> Self {
        // Enough to identify any message; a runaway payload is not worth keeping.
        let raw: String = raw.to_string().chars().take(8_000).collect();
        Body::Other { label: "[Tin nhắn chưa hỗ trợ]".into(), raw }
    }

    /// One-line text for the conversation list, quotes and notifications.
    pub fn preview(&self) -> String {
        match self {
            Body::Text { text } => one_line(&crate::blocks::plain(text)),
            Body::Photo { caption, .. } if !caption.is_empty() => format!("[Ảnh] {}", one_line(caption)),
            Body::Photo { .. } => "[Ảnh]".into(),
            Body::Sticker { .. } => "[Nhãn dán]".into(),
            Body::Video { .. } => "[Video]".into(),
            Body::Voice { .. } => "[Tin nhắn thoại]".into(),
            Body::File { name, .. } => format!("[Tệp] {name}"),
            Body::Link { title, url, .. } => format!("[Liên kết] {}", if title.is_empty() { url } else { title }),
            Body::Location { .. } => "[Vị trí]".into(),
            Body::Recalled => "Tin nhắn đã được thu hồi".into(),
            Body::Call { missed: true, .. } => "Cuộc gọi nhỡ".into(),
            Body::Call { ringing: true, .. } => "Đang gọi, hãy nghe trên điện thoại".into(),
            Body::Call { secs: 0, .. } => "Cuộc gọi".into(),
            Body::Call { secs, .. } => format!("Cuộc gọi, {}:{:02}", secs / 60, secs % 60),
            Body::Other { label, .. } => label.clone(),
        }
    }
}

fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(120).collect()
}

/// What the overview of a conversation lists.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Media {
    Photos,
    Files,
    Links,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Quote {
    pub owner: u64,
    pub msg_id: u64,
    pub name: String,
    pub text: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[repr(u8)]
pub enum Status {
    Sending = 0,
    Sent = 1,
    Delivered = 2,
    Seen = 3,
    Failed = 4,
}

impl From<u8> for Status {
    fn from(v: u8) -> Self {
        match v {
            0 => Status::Sending,
            2 => Status::Delivered,
            3 => Status::Seen,
            4 => Status::Failed,
            _ => Status::Sent,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    /// Server id; 0 while the message is still being sent.
    pub id: u64,
    pub cli_id: u64,
    pub from: u64,
    pub from_name: String,
    pub ts: i64,
    pub msg_type: String,
    pub body: Body,
    pub quote: Option<Box<Quote>>,
    pub status: Status,
    /// (user, icon)
    pub reacts: Vec<(u64, String)>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Sticker {
    pub id: u64,
    pub cate: u64,
    pub kind: u64,
    pub url: String,
}

/// Reaction icons: (wire code, rType, emoji drawn in the UI).
pub const REACTIONS: [(&str, u32, &str); 6] = [
    ("/-heart", 5, "❤️"),
    ("/-strong", 3, "👍"),
    (":>", 0, "😆"),
    (":o", 32, "😮"),
    (":-((", 2, "😭"),
    (":-h", 20, "😡"),
];

pub fn reaction_emoji(code: &str) -> &'static str {
    REACTIONS.iter().find(|r| r.0 == code).map_or("🙂", |r| r.2)
}

// ---- lenient JSON access: the server mixes strings and numbers for the same field ----

pub fn id_of(v: &Value) -> u64 {
    match v {
        Value::Number(n) => n.as_u64().unwrap_or(0),
        Value::String(s) => s.trim_start_matches('g').parse().unwrap_or(0),
        _ => 0,
    }
}

pub fn int_of(v: &Value) -> i64 {
    match v {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)).unwrap_or(0),
        Value::String(s) => s.parse().unwrap_or(0),
        Value::Bool(b) => *b as i64,
        _ => 0,
    }
}

pub fn str_of(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}

/// Objects are sometimes delivered as JSON text.
pub fn unwrap_json(v: &Value) -> Value {
    match v {
        Value::String(s) => serde_json::from_str(s).unwrap_or(Value::Null),
        other => other.clone(),
    }
}

/// Parsed socket message. A recall comes back as `Err(target message id)`.
pub fn parse_message(raw: &Value, kind: Kind, me: u64) -> Option<(Thread, Result<Message, u64>)> {
    let from = id_of(&raw["uidFrom"]);
    let to = id_of(&raw["idTo"]);
    let id = match kind {
        Kind::Group => to,
        Kind::User if from == 0 || from == me => to,
        Kind::User => from,
    };
    if id == 0 {
        return None;
    }
    let thread = Thread { kind, id };
    let content = &raw["content"];
    if content.is_object() && content.get("deleteMsg").is_some() {
        return Some((thread, Err(id_of(&content["globalMsgId"]))));
    }
    let msg_id = id_of(&raw["msgId"]);
    if msg_id == 0 {
        return None;
    }
    let msg_type = str_of(&raw["msgType"]);
    let quote = raw.get("quote").filter(|q| q.is_object()).map(|q| {
        let text = str_of(&q["msg"]);
        let text = if text.is_empty() { quote_attach(&unwrap_json(&q["attach"])) } else { one_line(&text) };
        Box::new(Quote {
            owner: id_of(&q["ownerId"]),
            msg_id: id_of(&q["globalMsgId"]),
            name: str_of(&q["fromD"]),
            text,
        })
    });
    Some((
        thread,
        Ok(Message {
            id: msg_id,
            cli_id: id_of(&raw["cliMsgId"]),
            from: if from == 0 { me } else { from },
            from_name: str_of(&raw["dName"]),
            ts: int_of(&raw["ts"]),
            body: parse_body(&msg_type, content),
            msg_type,
            quote,
            status: Status::Sent,
            reacts: vec![],
        }),
    ))
}

fn quote_attach(a: &Value) -> String {
    let title = str_of(&a["title"]);
    if title.is_empty() { "[Đính kèm]".into() } else { one_line(&title) }
}

/// Calls leave a message behind that tells how they went.
fn call(c: &Value) -> Option<Body> {
    let secs = int_of(&unwrap_json(&c["params"])["duration"]).clamp(0, 86_400) as u32;
    let (missed, ringing) = match str_of(&c["action"]).as_str() {
        "recommened.misscall" => (true, false),
        "recommened.calltime" => (false, false),
        "recommened.calling" | "recommened.receivecall" => (false, true),
        _ => return None,
    };
    Some(Body::Call { missed, ringing, secs })
}

pub fn parse_body(msg_type: &str, c: &Value) -> Body {
    if let Value::String(text) = c {
        return Body::Text { text: text.clone() };
    }
    let p = unwrap_json(&c["params"]);
    let href = || str_of(&c["href"]);
    let thumb = || str_of(&c["thumb"]);
    let dim = |v: &Value| int_of(v).clamp(0, 20_000) as u32;
    match msg_type {
        "chat.photo" | "chat.doodle" | "chat.gif" => Body::Photo {
            url: match str_of(&p["hd"]) {
                hd if hd.is_empty() => href(),
                hd => hd,
            },
            thumb: thumb(),
            w: dim(&p["width"]),
            h: dim(&p["height"]),
            caption: str_of(&c["title"]),
        },
        "chat.sticker" => Body::Sticker {
            id: id_of(&c["id"]),
            cate: id_of(if c["catId"].is_null() { &c["cateId"] } else { &c["catId"] }),
            kind: id_of(&c["type"]),
        },
        "chat.video.msg" => Body::Video {
            url: href(),
            thumb: thumb(),
            w: dim(&p["video_width"]),
            h: dim(&p["video_height"]),
            secs: (int_of(&p["duration"]).max(0) / 1000) as u32,
        },
        "chat.voice" => Body::Voice { url: href(), ms: int_of(&p["duration"]).clamp(0, 3_600_000) as u32 },
        "share.file" => {
            Body::File { url: href(), name: str_of(&c["title"]), size: int_of(&p["fileSize"]).max(0) as u64 }
        }
        "chat.recommended" if call(c).is_some() => call(c).unwrap_or_else(|| Body::unknown(c)),
        "chat.link" | "chat.recommended" => {
            Body::Link { url: href(), title: str_of(&c["title"]), desc: str_of(&c["description"]), thumb: thumb() }
        }
        "chat.location.new" => Body::Location {
            lat: p["latitude"].as_f64().unwrap_or(0.),
            lng: p["longitude"].as_f64().unwrap_or(0.),
            label: str_of(&c["description"]),
        },
        _ => {
            let title = ["title", "msg", "description"].iter().map(|k| str_of(&c[*k])).find(|s| !s.is_empty());
            match title {
                Some(text) => Body::Text { text },
                None => Body::unknown(c),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn text_from_friend_and_self() {
        let m = json!({"msgId":"7001","cliMsgId":"1","uidFrom":"42","idTo":"0","dName":"An","ts":"1700000000000",
            "msgType":"webchat","content":"chào  bạn"});
        let (t, r) = parse_message(&m, Kind::User, 9).unwrap();
        assert_eq!(t, Thread { kind: Kind::User, id: 42 });
        let r = r.unwrap();
        assert_eq!((r.from, r.id, r.body.preview().as_str()), (42, 7001, "chào bạn"));

        let m = json!({"msgId":7002,"uidFrom":"0","idTo":"42","msgType":"webchat","content":"x"});
        let (t, r) = parse_message(&m, Kind::User, 9).unwrap();
        assert_eq!((t.id, r.unwrap().from), (42, 9));
    }

    #[test]
    fn group_recall_and_quote() {
        let m = json!({"msgId":"1","uidFrom":"5","idTo":"77","content":{"deleteMsg":1,"globalMsgId":7001}});
        assert_eq!(parse_message(&m, Kind::Group, 9).unwrap().1, Err(7001));
        let m = json!({"msgId":"2","uidFrom":"5","idTo":"g77","msgType":"webchat","content":"ok",
            "quote":{"ownerId":6,"globalMsgId":3,"fromD":"B","msg":"","attach":"{\"title\":\"a.pdf\"}"}});
        let (t, r) = parse_message(&m, Kind::Group, 9).unwrap();
        assert_eq!(t.id, 77);
        assert_eq!(r.unwrap().quote.unwrap().text, "a.pdf");
    }

    #[test]
    fn attachments() {
        let photo =
            json!({"href":"n","thumb":"t","title":"","params":"{\"width\":800,\"height\":\"600\",\"hd\":\"h\"}"});
        assert_eq!(
            parse_body("chat.photo", &photo),
            Body::Photo { url: "h".into(), thumb: "t".into(), w: 800, h: 600, caption: String::new() }
        );
        let file = json!({"title":"a.zip","href":"u","params":"{\"fileSize\":\"1234\"}"});
        assert_eq!(parse_body("share.file", &file), Body::File { url: "u".into(), name: "a.zip".into(), size: 1234 });
        assert!(matches!(parse_body("weird", &json!({})), Body::Other { .. }));
        assert!(matches!(parse_body("chat.photo", &Value::Null), Body::Photo { .. }));
    }

    #[test]
    fn calls_tell_how_they_went() {
        let c = |action: &str, params: &str| {
            parse_body("chat.recommended", &json!({ "action": action, "title": "x", "params": params })).preview()
        };
        assert_eq!(c("recommened.misscall", ""), "Cuộc gọi nhỡ");
        assert_eq!(c("recommened.calltime", r#"{"duration":75}"#), "Cuộc gọi, 1:15");
        assert_eq!(c("recommened.user", ""), parse_body("chat.recommended", &json!({ "title": "x" })).preview());
    }

    #[test]
    fn rejects_messages_without_ids() {
        assert!(parse_message(&json!({}), Kind::User, 9).is_none());
        assert!(parse_message(&json!({"uidFrom":"4","content":"x"}), Kind::User, 9).is_none());
    }
}
