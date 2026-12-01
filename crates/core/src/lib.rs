//! UI-free Zalo client: protocol, local store and the engine thread that drives both.

pub mod api;
pub mod blocks;
pub mod crypto;
pub mod download;
pub mod engine;
pub mod http;
pub mod log;
pub mod login;
pub mod model;
pub mod packs;
pub mod social;
pub mod socket;
pub mod store;
pub mod sync;
pub mod vault;
pub mod video;
pub mod zip;
pub mod zproto;

pub use engine::{Cmd, Engine, Event};
pub use model::*;
pub use social::{GroupChange, Request};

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
            Error::Http(e) => match e.status() {
                Some(s) if s.is_server_error() => write!(f, "Máy chủ Zalo đang gặp lỗi ({})", s.as_u16()),
                Some(s) => write!(f, "Máy chủ Zalo từ chối yêu cầu ({})", s.as_u16()),
                None => write!(f, "Kết nối mạng bị gián đoạn"),
            },
            // Zalo ends a session when the account signs in on another computer, but does not say so.
            Error::Api { code: 102, .. } => {
                write!(f, "Phiên đã kết thúc, có thể do bạn đăng nhập ở máy tính khác")
            }
            Error::Api { code, message } => write!(f, "{message} (mã {code})"),
            Error::Crypto(e) => write!(f, "Lỗi giải mã: {e}"),
            Error::Db(e) => write!(f, "Lỗi dữ liệu: {e}"),
            Error::Json(_) => write!(f, "Máy chủ Zalo trả lời không đúng định dạng"),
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

/// Lowercases and strips Vietnamese marks, so "dang" finds "Đặng".
pub fn fold(s: &str) -> String {
    s.chars().flat_map(char::to_lowercase).filter_map(fold_char).collect()
}

pub fn fold_char(c: char) -> Option<char> {
    Some(match c {
        'à' | 'á' | 'ả' | 'ã' | 'ạ' | 'ă' | 'ằ' | 'ắ' | 'ẳ' | 'ẵ' | 'ặ' | 'â' | 'ầ' | 'ấ' | 'ẩ' | 'ẫ' | 'ậ' => {
            'a'
        }
        'è' | 'é' | 'ẻ' | 'ẽ' | 'ẹ' | 'ê' | 'ề' | 'ế' | 'ể' | 'ễ' | 'ệ' => 'e',
        'ì' | 'í' | 'ỉ' | 'ĩ' | 'ị' => 'i',
        'ò' | 'ó' | 'ỏ' | 'õ' | 'ọ' | 'ô' | 'ồ' | 'ố' | 'ổ' | 'ỗ' | 'ộ' | 'ơ' | 'ờ' | 'ớ' | 'ở' | 'ỡ' | 'ợ' => {
            'o'
        }
        'ù' | 'ú' | 'ủ' | 'ũ' | 'ụ' | 'ư' | 'ừ' | 'ứ' | 'ử' | 'ữ' | 'ự' => 'u',
        'ỳ' | 'ý' | 'ỷ' | 'ỹ' | 'ỵ' => 'y',
        'đ' => 'd',
        // Combining marks from decomposed input.
        '\u{300}'..='\u{36f}' => return None,
        c => c,
    })
}
