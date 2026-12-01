//! Checks the read-only calls with the saved session. Prints codes, counts and field names, never content.
//! `cargo run --example probe -- <data dir>`

use serde_json::Value;
use std::{path::PathBuf, sync::Arc};
use zalo_core::{Kind, api::Api, http::Client, parse_message, vault};

#[allow(dead_code)]
fn shape(v: &Value) -> String {
    match v {
        Value::Object(m) => {
            let f = |(k, v): (&String, &Value)| match v {
                Value::Array(a) => format!("{k}[{}]", a.len()),
                Value::Object(o) => format!("{k}{{{}}}", o.len()),
                Value::String(s) => format!("{k}:str{}", s.len()),
                other => format!("{k}:{other}"),
            };
            m.iter().map(f).collect::<Vec<_>>().join(" ")
        }
        Value::Array(a) => format!("array[{}]", a.len()),
        _ => "scalar".into(),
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
        let mut services: Vec<_> = acc.services.as_object().unwrap().keys().cloned().collect();
        services.sort();
        println!("version {}  services {services:?}", client.api_version);
        let me = acc.uid;
        let api = Api { client, acc: Arc::new(acc) };
        match api.friends().await {
            Ok(f) => println!("friends {}", f.len()),
            Err(e) => println!("friends: {e}"),
        }
        let ids = match api.group_ids().await {
            Ok(ids) => ids,
            Err(e) => return println!("groups: {e}"),
        };
        println!("groups {}", ids.len());
        let (mut with, mut empty, mut failed, mut pages) = (0, 0, 0, 0);
        let mut kinds = std::collections::BTreeMap::<String, usize>::new();
        let mut unparsed = 0;
        for id in &ids {
            let (mut before, mut old, mut found) = (0, false, 0);
            for _ in 0..4 {
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                pages += 1;
                match api.group_history(*id, before, old).await {
                    Ok(v) => {
                        let msgs = v["groupMsgs"].as_array().cloned().unwrap_or_default();
                        for m in &msgs {
                            *kinds.entry(m["msgType"].to_string()).or_default() += 1;
                            unparsed += parse_message(m, Kind::Group, me).is_none() as usize;
                        }
                        found += msgs.len();
                        let last = zalo_core::id_of(&v["lastMsgId"]);
                        let more = zalo_core::int_of(&v["hasMore"]) == 1;
                        if found > 0 || !more || last == 0 || last == before {
                            break;
                        }
                        (before, old) = (last, zalo_core::int_of(&v["isOld"]) == 1);
                    }
                    Err(e) => {
                        println!("  error {e}");
                        failed += 1;
                        break;
                    }
                }
            }
            if found > 0 { with += 1 } else { empty += 1 }
        }
        println!("groups with messages {with}, empty {empty}, errors {failed}, requests {pages}, unparsed {unparsed}");
        println!("types {kinds:?}");
    });
}
