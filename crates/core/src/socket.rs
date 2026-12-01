//! Realtime socket: framing and decoding. Frame = version u8, cmd u16 LE, sub u8, JSON.

use crate::{
    Error, Result, crypto,
    http::{Client, USER_AGENT},
    int_of, now_ms,
};
use futures_util::{SinkExt, StreamExt, stream::SplitSink, stream::SplitStream};
use serde_json::{Value, json};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async,
    tungstenite::{Message as Ws, client::IntoClientRequest, http::HeaderValue},
};

type Stream = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

/// The command that announces another session. As a close code, 3000 means that we are not signed in.
const MAX_CONNECTION: u16 = 3000;
pub const KICKED: u16 = 3003;

pub struct Writer(SplitSink<Stream, Ws>);

pub struct Reader {
    stream: SplitStream<Stream>,
    key: Option<String>,
}

pub enum Frame {
    /// The cipher key arrived: the connection is usable.
    Ready,
    Data {
        cmd: u16,
        sub: u8,
        code: i64,
        data: Value,
    },
    Closed(u16),
}

pub async fn connect(client: &Client, endpoint: &str) -> Result<(Writer, Reader)> {
    let url = client.url(endpoint, &[("t", &now_ms().to_string())])?;
    let cookie = client.jar.header(&"https://chat.zalo.me/".parse().expect("static url"));
    let mut req = url.as_str().into_client_request().map_err(ws_err)?;
    for (k, v) in [("origin", "https://chat.zalo.me"), ("user-agent", USER_AGENT), ("cookie", cookie.as_str())] {
        req.headers_mut().insert(k, HeaderValue::from_str(v).map_err(|_| Error::Other("cookie".into()))?);
    }
    let (stream, _) = connect_async(req).await.map_err(ws_err)?;
    let (tx, rx) = stream.split();
    Ok((Writer(tx), Reader { stream: rx, key: None }))
}

fn ws_err(e: tokio_tungstenite::tungstenite::Error) -> Error {
    // Display of some variants includes the URL; keep only the kind.
    Error::Other(match e {
        tokio_tungstenite::tungstenite::Error::Http(r) => format!("Máy chủ từ chối kết nối ({})", r.status()),
        _ => "Mất kết nối realtime".into(),
    })
}

impl Writer {
    pub async fn send(&mut self, cmd: u16, sub: u8, data: &Value) -> Result<()> {
        self.0.send(Ws::Binary(encode(cmd, sub, data).into())).await.map_err(ws_err)
    }

    pub async fn ping(&mut self) -> Result<()> {
        self.send(2, 1, &json!({ "eventId": now_ms() })).await
    }

    /// Asks for the messages the server still queues for this account, after the action `last`.
    pub async fn request_recent(&mut self, req: u32, group: bool, last: u64, first: bool) -> Result<()> {
        let last = if last == 0 { Value::Null } else { last.to_string().into() };
        let data = json!({ "first": first, "lastId": last, "preIds": [], "req_id": format!("req_{req}") });
        self.send(if group { 511 } else { 510 }, 1, &data).await
    }

    pub async fn close(&mut self) {
        let _ = self.0.close().await;
    }
}

impl Reader {
    pub async fn next(&mut self) -> Frame {
        loop {
            let buf = match self.stream.next().await {
                Some(Ok(Ws::Binary(b))) => b,
                Some(Ok(Ws::Close(c))) => return Frame::Closed(c.map_or(1006, |c| c.code.into())),
                Some(Ok(_)) => continue,
                Some(Err(_)) | None => return Frame::Closed(1006),
            };
            // One undecodable frame must not take the connection down.
            match decode(&buf, &mut self.key) {
                Some(f) => return f,
                None => continue,
            }
        }
    }
}

fn encode(cmd: u16, sub: u8, data: &Value) -> Vec<u8> {
    let mut out = vec![1];
    out.extend(cmd.to_le_bytes());
    out.push(sub);
    serde_json::to_writer(&mut out, data).expect("Value serializes");
    out
}

fn decode(buf: &[u8], key: &mut Option<String>) -> Option<Frame> {
    let (head, body) = buf.split_at_checked(4)?;
    let (cmd, sub) = (u16::from_le_bytes([head[1], head[2]]), head[3]);
    if body.is_empty() {
        return None;
    }
    let mut v: Value = serde_json::from_slice(body).ok()?;
    if head[0] == 1 && cmd == 1 && sub == 1 {
        *key = Some(v["key"].as_str()?.to_owned());
        return Some(Frame::Ready);
    }
    if cmd == MAX_CONNECTION {
        return Some(Frame::Closed(KICKED));
    }
    if let (Some(data), true) = (v["data"].as_str(), v["encrypt"].is_number()) {
        let plain = crypto::decode_event(int_of(&v["encrypt"]).max(0) as u64, data, key.as_deref()).ok()?;
        v = serde_json::from_slice(&plain).ok()?;
    }
    Some(Frame::Data { cmd, sub, code: int_of(&v["error_code"]), data: v["data"].take() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn framing() {
        let f = encode(510, 1, &json!({"a": 1}));
        assert_eq!(&f[..4], &[1, 0xfe, 0x01, 1]);
        assert_eq!(&f[4..], br#"{"a":1}"#);

        let mut key = None;
        assert!(matches!(decode(&encode(1, 1, &json!({"key": "k"})), &mut key), Some(Frame::Ready)));
        assert_eq!(key.as_deref(), Some("k"));
        let raw = encode(501, 0, &json!({"encrypt": 0, "data": "{\"data\":{\"msgs\":[1]}}"}));
        match decode(&raw, &mut key) {
            Some(Frame::Data { cmd: 501, sub: 0, data, .. }) => assert_eq!(data["msgs"][0], 1),
            _ => panic!(),
        }
        assert!(matches!(decode(&encode(3000, 0, &json!({})), &mut key), Some(Frame::Closed(KICKED))));
        for junk in [&b""[..], b"\x01\x01", b"\x01\x01\x00\x01", b"\x01\xf5\x01\x00not json"] {
            assert!(decode(junk, &mut key).is_none());
        }
    }
}
