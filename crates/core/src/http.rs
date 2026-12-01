use crate::{Error, Result, crypto, int_of, str_of};
use cookie_store::{CookieStore, RawCookie};
use reqwest::header::{HeaderMap, HeaderValue};
use serde_json::Value;
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use url::Url;

/// The web endpoints reject clients that do not look like a browser.
pub const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:133.0) Gecko/20100101 Firefox/133.0";
pub const API_TYPE: u32 = 30;
/// Used when the live version cannot be detected.
pub const API_VERSION: u32 = 695;

pub struct Jar(Mutex<CookieStore>);

impl Jar {
    fn lock(&self) -> std::sync::MutexGuard<'_, CookieStore> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn export(&self) -> Result<Value> {
        let mut buf = vec![];
        cookie_store::serde::json::save_incl_expired_and_nonpersistent(&self.lock(), &mut buf)
            .map_err(|e| Error::Other(e.to_string()))?;
        Ok(serde_json::from_slice(&buf)?)
    }

    fn import(v: &Value) -> Result<Self> {
        let text = serde_json::to_vec(v)?;
        let store = cookie_store::serde::json::load_all(text.as_slice()).map_err(|e| Error::Other(e.to_string()))?;
        Ok(Self(Mutex::new(store)))
    }

    pub fn header(&self, url: &Url) -> String {
        let store = self.lock();
        let pairs: Vec<_> = store.get_request_values(url).map(|(k, v)| format!("{k}={v}")).collect();
        pairs.join("; ")
    }
}

impl reqwest::cookie::CookieStore for Jar {
    fn set_cookies(&self, headers: &mut dyn Iterator<Item = &HeaderValue>, url: &Url) {
        let cookies = headers.filter_map(|h| RawCookie::parse(h.to_str().ok()?.to_owned()).ok());
        self.lock().store_response_cookies(cookies, url);
    }

    fn cookies(&self, url: &Url) -> Option<HeaderValue> {
        let h = self.header(url);
        if h.is_empty() { None } else { HeaderValue::from_str(&h).ok() }
    }
}

#[derive(Clone)]
pub struct Client {
    pub http: reqwest::Client,
    pub jar: Arc<Jar>,
    pub imei: Arc<str>,
    pub api_version: u32,
}

impl Client {
    pub fn new(imei: &str, cookies: Option<&Value>) -> Result<Self> {
        let jar = Arc::new(match cookies {
            Some(v) => Jar::import(v)?,
            None => Jar(Mutex::default()),
        });
        let mut headers = HeaderMap::new();
        for (k, v) in [
            ("accept", "application/json, text/plain, */*"),
            ("accept-language", "vi-VN,vi;q=0.9,en-US;q=0.6,en;q=0.5"),
            ("origin", "https://chat.zalo.me"),
            ("referer", "https://chat.zalo.me/"),
        ] {
            headers.insert(k, HeaderValue::from_static(v));
        }
        let http = reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .default_headers(headers)
            .cookie_provider(jar.clone())
            .connect_timeout(Duration::from_secs(15))
            .pool_max_idle_per_host(2)
            .pool_idle_timeout(Duration::from_secs(30))
            .build()?;
        Ok(Self { http, jar, imei: imei.into(), api_version: API_VERSION })
    }

    /// Builds a service url with the api version, dropping anything that is not https on a Zalo host.
    pub fn url(&self, base: &str, query: &[(&str, &str)]) -> Result<Url> {
        let mut url = Url::parse(base).map_err(|_| Error::Other(format!("URL dịch vụ không hợp lệ: {base}")))?;
        if !matches!(url.scheme(), "https" | "wss") || !url.host_str().is_some_and(is_zalo_host) {
            return Err(Error::Other("Máy chủ trả về địa chỉ lạ".into()));
        }
        url.query_pairs_mut()
            .extend_pairs(query)
            .append_pair("zpw_ver", &self.api_version.to_string())
            .append_pair("zpw_type", &API_TYPE.to_string());
        Ok(url)
    }
}

/// Session cookies and params must never leave these domains.
pub fn is_zalo_host(host: &str) -> bool {
    ["zalo.me", "zalo.vn", "zadn.vn", "zdn.vn", "zaloapp.com"]
        .iter()
        .any(|d| host == *d || host.strip_suffix(d).is_some_and(|p| p.ends_with('.')))
}

/// Unwraps `{error_code, error_message, data}`.
pub fn check(mut v: Value) -> Result<Value> {
    match int_of(&v["error_code"]) {
        0 => Ok(v["data"].take()),
        code => Err(Error::Api { code, message: str_of(&v["error_message"]) }),
    }
}

/// Unwraps the outer envelope, decrypts `data` and unwraps the inner one.
pub fn open(secret: &str, body: &[u8]) -> Result<Value> {
    let data = check(serde_json::from_slice(body)?)?;
    let Value::String(data) = data else { return Ok(data) };
    check(serde_json::from_slice(&crypto::decode_response(secret, &data)?)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;

    #[test]
    fn only_zalo_hosts_get_requests() {
        assert!(is_zalo_host("tt-chat2-wpa.chat.zalo.me"));
        assert!(is_zalo_host("zalo.me"));
        assert!(!is_zalo_host("evilzalo.me"));
        assert!(!is_zalo_host("zalo.me.evil.com"));
        let c = Client::new("i", None).unwrap();
        assert!(c.url("http://chat.zalo.me/x", &[]).is_err());
        assert!(c.url("https://evil.com/x", &[]).is_err());
        let u = c.url("https://chat.zalo.me/x?a=1", &[("params", "a+b/=")]).unwrap();
        assert_eq!(u.query().unwrap(), "a=1&params=a%2Bb%2F%3D&zpw_ver=695&zpw_type=30");
    }

    #[test]
    fn envelope() {
        let secret = base64::engine::general_purpose::STANDARD.encode([3u8; 16]);
        let inner = crypto::encode_params(&secret, r#"{"error_code":0,"data":{"ok":1}}"#).unwrap();
        let outer = serde_json::json!({"error_code":0,"data":inner}).to_string();
        assert_eq!(open(&secret, outer.as_bytes()).unwrap()["ok"], 1);
        let err = open(&secret, br#"{"error_code":-216,"error_message":"no"}"#).unwrap_err();
        assert!(matches!(err, Error::Api { code: -216, .. }));
    }

    #[test]
    fn cookies_survive_export() {
        let c = Client::new("i", None).unwrap();
        let url: Url = "https://chat.zalo.me/".parse().unwrap();
        let h = HeaderValue::from_static("zpw_sek=abc; Domain=zalo.me; Path=/; HttpOnly; Secure");
        reqwest::cookie::CookieStore::set_cookies(&*c.jar, &mut [&h].into_iter(), &url);
        let again = Client::new("i", Some(&c.jar.export().unwrap())).unwrap();
        assert_eq!(again.jar.header(&"https://wpa.chat.zalo.me/".parse().unwrap()), "zpw_sek=abc");
    }
}
