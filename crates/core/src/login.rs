//! QR sign-in and session bootstrap.

use crate::{
    Error, Result,
    crypto::{self, LoginKeys},
    http::{API_TYPE, Client, check, is_zalo_host},
    id_of, int_of, now_ms, str_of,
};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use serde_json::{Value, json};
use std::time::Duration;

const ID: &str = "https://id.zalo.me/account";
/// The server holds scan/confirm polls open, then answers with code 8 to ask for another round.
const POLL: Duration = Duration::from_secs(75);
const QR_LIFETIME: Duration = Duration::from_secs(100);

pub enum QrEvent {
    Code(Vec<u8>),
    Scanned { name: String },
}

pub enum QrEnd {
    Done,
    Expired,
    Declined,
}

impl Client {
    async fn form(&self, path: &str, fields: &[(&str, &str)]) -> Result<Value> {
        let res = self
            .http
            .post(format!("{ID}/{path}"))
            .header("origin", "https://id.zalo.me")
            .header("referer", format!("{ID}?continue=https%3A%2F%2Fchat.zalo.me%2F"))
            .timeout(POLL)
            .form(fields)
            .send()
            .await?;
        if matches!(res.status().as_u16(), 502 | 504) {
            return Ok(json!({ "error_code": 8 }));
        }
        let v: Value = res.error_for_status()?.json().await?;
        let (code, status) = (int_of(&v["error_code"]), int_of(&v["data"]["status"]));
        crate::log::write(format!("login {path}: code {code} status {status} {}", str_of(&v["error_message"])));
        Ok(v)
    }

    async fn poll(&self, path: &str, code: &str, v: &str) -> Result<Value> {
        let fields = [("code", code), ("continue", "https://chat.zalo.me/"), ("v", v)];
        loop {
            match self.form(path, &fields).await {
                Ok(r) if int_of(&r["error_code"]) == 8 => {}
                Err(Error::Http(e)) if e.is_timeout() => {}
                other => return other,
            }
        }
    }

    pub async fn login_qr(&self, mut on: impl FnMut(QrEvent)) -> Result<QrEnd> {
        let page = self.http.get(format!("{ID}?continue=https%3A%2F%2Fchat.zalo.me%2F"));
        let html = page.header("accept", "text/html").send().await?.text().await?;
        let v = between(&html, "stc-zlogin.zdn.vn/main-", ".js")
            .ok_or_else(|| Error::Other("Không đọc được trang đăng nhập Zalo".into()))?
            .to_owned();
        let base = [("continue", "https://chat.zalo.me/"), ("v", v.as_str())];
        self.form("logininfo", &base).await?;
        let mut qr = check(self.form("authen/qr/generate", &[base[0], base[1], ("cliGenQR", "0")]).await?)?;

        let scan = loop {
            let image = str_of(&qr["image"]);
            let image = image.rsplit(',').next().unwrap_or_default();
            on(QrEvent::Code(B64.decode(image).map_err(|_| Error::Crypto("qr image"))?));
            let code = str_of(&qr["code"]);
            let Ok(scan) = tokio::time::timeout(QR_LIFETIME, self.poll("authen/qr/waiting-scan", &code, &v)).await
            else {
                return Ok(QrEnd::Expired);
            };
            let scan = check(scan?)?;
            match int_of(&scan["status"]) {
                // The account asks for a second scan with a fresh code.
                4 => qr = scan,
                5 => return Err(Error::Other("Zalo từ chối mã QR này".into())),
                _ => break scan,
            }
        };
        on(QrEvent::Scanned { name: str_of(&scan["display_name"]) });

        let code = str_of(&qr["code"]);
        let confirm = self.poll("authen/qr/waiting-confirm", &code, &v).await?;
        match int_of(&confirm["error_code"]) {
            0 => {}
            -13 => return Ok(QrEnd::Declined),
            -14 => return Ok(QrEnd::Expired),
            _ => return check(confirm).map(|_| QrEnd::Done),
        }
        let next = str_of(&confirm["data"]["url"]);
        let next = match url::Url::parse(&next) {
            Ok(u) if u.scheme() == "https" && u.host_str().is_some_and(is_zalo_host) => next,
            _ => format!("{ID}/checksession?continue=https%3A%2F%2Fchat.zalo.me%2Findex.html"),
        };
        let res = self.http.get(next).header("accept", "text/html").send().await?;
        crate::log::write(format!("login session page: {}", res.status()));
        let info: Value = self.http.get("https://jr.chat.zalo.me/jr/userinfo").send().await?.json().await?;
        crate::log::write(format!("login userinfo: code {} logged {}", info["error_code"], info["data"]["logged"]));
        match info["data"]["logged"].as_bool() {
            Some(true) => Ok(QrEnd::Done),
            _ => Err(Error::Other("Zalo chưa xác nhận phiên đăng nhập".into())),
        }
    }

    /// Ends the web session on Zalo's side.
    pub async fn logout(&self) -> Result<()> {
        let req = self.http.post("https://id.zalo.me/jr/logout-token").form(&[("continue", "https://chat.zalo.me/")]);
        let token = str_of(&check(req.send().await?.json().await?)?["token"]);
        let req = self.http.post(format!("{ID}/logout")).form(&[("token", token.as_str())]);
        let page = req.send().await?.text().await?;
        // The page expires each domain's cookies by loading these urls.
        let list = between(&page, "listSetSidUrls", "]").and_then(|s| Some(&s[s.find('[')?..]));
        let urls: Vec<String> = serde_json::from_str(&format!("{}]", list.unwrap_or("[")))?;
        for u in urls.iter().filter_map(|u| url::Url::parse(u).ok()) {
            if u.scheme() == "https" && u.host_str().is_some_and(is_zalo_host) {
                self.http.get(u).send().await?;
            }
        }
        Ok(())
    }

    async fn server_info(&self, dr: (i64, i64), after_login: bool) -> Result<Value> {
        let mut p = vec![
            ("bkt", dr.1.to_string()),
            ("client_version", self.api_version.to_string()),
            ("computer_name", "Web".into()),
        ];
        if after_login {
            p.push(("floatMenuPos", "null".into()));
        }
        p.extend([("imei", self.imei.to_string()), ("sp_mtn", dr.0.to_string()), ("type", API_TYPE.to_string())]);
        p.push(("signkey", crypto::sign("getserverinfo", &p)));
        let url = "https://wpa.chat.zalo.me/api/login/getServerInfo";
        check(self.http.get(url).query(&p).send().await?.error_for_status()?.json().await?)
    }

    /// Opens a session with the stored cookies.
    pub async fn sign_in(&self) -> Result<Account> {
        // Disaster-recovery hints from the first call are echoed back in the second, as the web app does.
        let dr = match self.server_info((-1, -1), false).await {
            Ok(info) => {
                let c = &settings(&info)["features"]["dr_config"];
                let get = |k: &str| if c[k].is_null() { -1 } else { int_of(&c[k]) };
                (get("supportMaintenance"), get("bucketId"))
            }
            Err(_) => (-1, -1),
        };

        let keys = LoginKeys::new(API_TYPE, &self.imei, now_ms())?;
        let body = json!({ "computer_name": "Web", "imei": &*self.imei, "language": "vi", "ts": now_ms() });
        let mut p = vec![
            ("client_version", self.api_version.to_string()),
            ("enc_ver", "v2".into()),
            ("params", keys.encrypt(&body.to_string())?),
            ("type", API_TYPE.to_string()),
            ("zcid", keys.zcid.clone()),
            ("zcid_ext", keys.zcid_ext.clone()),
        ];
        p.push(("signkey", crypto::sign("getlogininfo", &p)));
        p.push(("nretry", "0".into()));
        let url = self.url("https://wpa.chat.zalo.me/api/login/getLoginInfo", &[])?;
        let res: Value = self.http.get(url).query(&p).send().await?.error_for_status()?.json().await?;
        crate::log::write(format!("login getLoginInfo: code {}", res["error_code"]));
        let data = str_of(&check(res)?);
        let info: Value = serde_json::from_slice(&crypto::decode_login(&keys.key, &data)?)?;
        crate::log::write(format!("login getLoginInfo inner: code {}", info["error_code"]));
        let info = check(info)?;

        let secret = str_of(&info["zpw_enk"]);
        let uid = id_of(&info["uid"]);
        if secret.is_empty() || uid == 0 {
            return Err(Error::Api { code: -1, message: "Phiên đăng nhập đã hết hạn".into() });
        }
        let server = self.server_info(dr, true).await?;
        let features = &settings(&server)["features"];
        let share = &features["sharefile"];
        let or = |v: &Value, d: i64| if int_of(v) > 0 { int_of(v) } else { d };
        Ok(Account {
            uid,
            secret,
            services: info["zpw_service_map_v3"].clone(),
            sockets: info["zpw_ws"].as_array().into_iter().flatten().map(str_of).collect(),
            ping: Duration::from_millis(or(&features["socket"]["ping_interval"], 180_000) as u64),
            chunk: or(&share["chunk_size_file"], 3 << 20) as usize,
            max_file_mb: or(&share["max_size_share_file_v3"], 1024) as u64,
            phonebook: int_of(&server["extra_ver"]["phonebook"]),
            cloud: id_of(&info["send2me_id"]),
        })
    }

    /// Reads the version the live web app uses. `cached` is the last (bundle url, version) pair.
    pub async fn detect_version(&self, cached: Option<(String, u32)>) -> Option<(String, u32)> {
        let html = self.http.get("https://chat.zalo.me/").send().await.ok()?.text().await.ok()?;
        let mut urls: Vec<&str> = html
            .split("src=")
            .filter_map(|s| s.get(1..)?.split(['"', '\'']).next())
            .filter(|u| u.ends_with(".js") && u.contains("//zalo-chat-static."))
            .collect();
        urls.sort_by_key(|u| !u.contains("default-embed-render"));
        if let Some(c) = cached.filter(|c| urls.contains(&c.0.as_str())) {
            return Some(c);
        }
        for u in urls {
            let full = if u.starts_with("//") { format!("https:{u}") } else { u.to_owned() };
            let Ok(res) = self.http.get(&full).send().await else { continue };
            let Ok(js) = res.text().await else { continue };
            if let Some(v) = parse_version(&js) {
                return Some((u.to_owned(), v));
            }
        }
        None
    }
}

#[derive(Clone)]
pub struct Account {
    pub uid: u64,
    pub secret: String,
    pub services: Value,
    pub sockets: Vec<String>,
    pub ping: Duration,
    pub chunk: usize,
    pub max_file_mb: u64,
    pub phonebook: i64,
    /// The conversation with oneself, 0 when the account has none.
    pub cloud: u64,
}

/// The server currently misspells this field.
fn settings(v: &Value) -> &Value {
    if v["setttings"].is_null() { &v["settings"] } else { &v["setttings"] }
}

fn between<'a>(s: &'a str, start: &str, end: &str) -> Option<&'a str> {
    let rest = &s[s.find(start)? + start.len()..];
    Some(&rest[..rest.find(end)?])
}

fn parse_version(js: &str) -> Option<u32> {
    let rest = &js[js.find("apiVersion:")? + 11..];
    rest[..rest.find(|c: char| !c.is_ascii_digit())?].parse().ok().filter(|v| *v > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrapes() {
        assert_eq!(
            between("x https://stc-zlogin.zdn.vn/main-2.44.7.js y", "stc-zlogin.zdn.vn/main-", ".js"),
            Some("2.44.7")
        );
        assert_eq!(parse_version(r#"a,apiVersion:695,apiType:30"#), Some(695));
        assert_eq!(parse_version("apiVersion:x"), None);
        assert_eq!(settings(&json!({"settings":1})), &json!(1));
    }
}
