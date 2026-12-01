//! UI-free Zalo client: protocol, local store and the engine thread that drives both.

pub mod api;
pub mod crypto;
pub mod download;
pub mod engine;
pub mod http;
pub mod log;
pub mod login;
pub mod model;
pub mod socket;
pub mod store;
pub mod sync;
pub mod vault;
pub mod zproto;

pub use engine::{Cmd, Engine, Event};
pub use model::*;

#[derive(Debug)]
pub enum Error {
    Http(reqwest::Error),
    Api { code: i64, message: String },
    Crypto(&'static str),
    Db(rusqlite::Error),
    Json(serde_json::Error),
    Io(std::io::Error),
    Other(String),
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            // The URL carries session params, keep it out of anything shown or logged.
            Error::Http(e) if e.is_timeout() => write!(f, "Hết thời gian chờ máy chủ"),
            Error::Http(e) if e.is_connect() => write!(f, "Không kết nối được máy chủ"),
            Error::Http(e) => write!(f, "Lỗi mạng ({:?})", e.status()),
            Error::Api { code, message } => write!(f, "{message} (mã {code})"),
            Error::Crypto(e) => write!(f, "Lỗi giải mã: {e}"),
            Error::Db(e) => write!(f, "Lỗi dữ liệu: {e}"),
            Error::Json(e) => write!(f, "Dữ liệu không hợp lệ: {e}"),
            Error::Io(e) => write!(f, "Lỗi tệp: {e}"),
            Error::Other(e) => f.write_str(e),
        }
    }
}

impl std::error::Error for Error {}

macro_rules! from {
    ($($ty:ty => $variant:ident),*) => {
        $(impl From<$ty> for Error {
            fn from(e: $ty) -> Self { Error::$variant(e) }
        })*
    };
}
from!(reqwest::Error => Http, rusqlite::Error => Db, serde_json::Error => Json, std::io::Error => Io);

pub fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}
