//! What the server says about hidden, muted and set aside conversations: field names and counts, never ids.

use serde_json::{Value, json};
use std::{path::PathBuf, sync::Arc};
use zalo_core::{api::Api, http::Client, vault};

fn shape(v: &Value, depth: usize) -> String {
    match v {
        Value::Object(m) if depth < 3 => {
            let f = |(k, v): (&String, &Value)| format!("{k}: {}", shape(v, depth + 1));
            format!("{{{}}}", m.iter().map(f).collect::<Vec<_>>().join(", "))
        }
        Value::Object(m) => format!("{{{}}}", m.len()),
        Value::Array(a) => format!("[{} x {}]", a.len(), a.first().map_or(String::new(), |v| shape(v, depth + 1))),
        Value::String(s) => format!("str{}", s.len()),
        Value::Number(n) if n.as_i64().is_some_and(|n| n.abs() < 100) => n.to_string(),
        Value::Number(_) => "num".into(),
        other => other.to_string(),
    }
}

fn main() {
    let dir = PathBuf::from(std::env::args().nth(1).expect("data dir"));
    let session = vault::load(&dir.join("session.bin")).unwrap().expect("no session");
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(async {
        let mut client = Client::new(&session.imei, Some(&session.cookies)).unwrap();
        if let Some(v) = client.detect_version(None).await {
            client.api_version = v.1;
        }
        let acc = client.sign_in().await.unwrap();
        let imei = client.imei.to_string();
        let api = Api { client, acc: Arc::new(acc) };
        let ask = [
            ("conversation", "/api/hiddenconvers/get-all", json!({ "imei": imei })),
            ("label", "/api/archivedchat/list", json!({ "version": 1, "imei": imei })),
            ("label", "/api/archivedchat/list", json!({ "version": 0, "imei": imei })),
            ("profile", "/api/social/profile/getmute", json!({ "imei": imei })),
            ("conversation", "/api/pinconvers/list", json!({ "imei": imei })),
            ("label", "/api/convlabel/get", json!({ "imei": imei })),
            ("conversation", "/api/conv/autodelete/getConvers", json!({ "imei": imei })),
            ("conversation", "/api/preloadconvers/get-last-msgs", json!({ "imei": imei })),
            ("sticker", "/api/message/sticker/personalized/list", json!({ "imei": imei })),
        ];
        for (service, path, p) in ask {
            match api.get(service, path, Some(p)).await {
                Ok(v) => println!("{path}: {}", shape(&v, 0).chars().take(900).collect::<String>()),
                Err(e) => println!("{path}: {e}"),
            }
        }
    });
}
