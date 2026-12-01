//! Zalo Web wire crypto: AES-CBC (zero IV) for HTTP, AES-GCM (16 byte IV) for socket frames.

use aes::cipher::{BlockDecryptMut, BlockEncryptMut, KeyIvInit, block_padding::Pkcs7};
use aes_gcm::{
    AesGcm, KeyInit,
    aead::{Aead, Payload, consts::U16},
};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use md5::{Digest, Md5};
use std::io::Read;

use crate::{Error, Result};

const IV: [u8; 16] = [0; 16];
/// A frame that inflates past this is corrupt or hostile.
const MAX_INFLATED: u64 = 64 << 20;

pub fn md5_hex(data: impl AsRef<[u8]>) -> String {
    hex::encode(Md5::digest(data))
}

pub fn sha256_hex(data: &[u8]) -> String {
    hex::encode(<sha2::Sha256 as sha2::Digest>::digest(data))
}

pub fn cbc_encrypt(key: &[u8], data: &[u8]) -> Result<Vec<u8>> {
    Ok(match key.len() {
        16 => cbc::Encryptor::<aes::Aes128>::new(key.into(), &IV.into()).encrypt_padded_vec_mut::<Pkcs7>(data),
        24 => cbc::Encryptor::<aes::Aes192>::new(key.into(), &IV.into()).encrypt_padded_vec_mut::<Pkcs7>(data),
        32 => cbc::Encryptor::<aes::Aes256>::new(key.into(), &IV.into()).encrypt_padded_vec_mut::<Pkcs7>(data),
        _ => return Err(Error::Crypto("bad key length")),
    })
}

pub fn cbc_decrypt(key: &[u8], data: &[u8]) -> Result<Vec<u8>> {
    match key.len() {
        16 => cbc::Decryptor::<aes::Aes128>::new(key.into(), &IV.into()).decrypt_padded_vec_mut::<Pkcs7>(data),
        24 => cbc::Decryptor::<aes::Aes192>::new(key.into(), &IV.into()).decrypt_padded_vec_mut::<Pkcs7>(data),
        32 => cbc::Decryptor::<aes::Aes256>::new(key.into(), &IV.into()).decrypt_padded_vec_mut::<Pkcs7>(data),
        _ => return Err(Error::Crypto("bad key length")),
    }
    .map_err(|_| Error::Crypto("cbc decrypt"))
}

fn unescape_b64(data: &str) -> Result<Vec<u8>> {
    let raw = percent_encoding::percent_decode_str(data).decode_utf8_lossy();
    B64.decode(raw.as_bytes()).map_err(|_| Error::Crypto("base64"))
}

fn session_key(secret_b64: &str) -> Result<Vec<u8>> {
    B64.decode(secret_b64).map_err(|_| Error::Crypto("base64"))
}

/// Encrypts request params with the base64 session key.
pub fn encode_params(secret_b64: &str, json: &str) -> Result<String> {
    Ok(B64.encode(cbc_encrypt(&session_key(secret_b64)?, json.as_bytes())?))
}

pub fn decode_response(secret_b64: &str, data: &str) -> Result<Vec<u8>> {
    cbc_decrypt(&session_key(secret_b64)?, &unescape_b64(data)?)
}

/// Login responses use the raw key string rather than a base64 one.
pub fn decode_login(key: &str, data: &str) -> Result<Vec<u8>> {
    cbc_decrypt(key.as_bytes(), &unescape_b64(data)?)
}

pub fn decode_event(encrypt: u64, data: &str, cipher_key: Option<&str>) -> Result<Vec<u8>> {
    match encrypt {
        0 => return Ok(data.as_bytes().to_vec()),
        1 => return inflate(&session_key(data)?),
        2 | 3 => {}
        _ => return Err(Error::Crypto("unknown encrypt mode")),
    }
    let buf = unescape_b64(data)?;
    let key = session_key(cipher_key.ok_or(Error::Crypto("no cipher key"))?)?;
    if buf.len() < 48 {
        return Err(Error::Crypto("short frame"));
    }
    let (iv, aad, msg) = (&buf[..16], &buf[16..32], &buf[32..]);
    let payload = Payload { msg, aad };
    let plain = match key.len() {
        16 => AesGcm::<aes::Aes128, U16>::new(key.as_slice().into()).decrypt(iv.into(), payload),
        32 => AesGcm::<aes::Aes256, U16>::new(key.as_slice().into()).decrypt(iv.into(), payload),
        _ => return Err(Error::Crypto("bad key length")),
    }
    .map_err(|_| Error::Crypto("gcm decrypt"))?;
    if encrypt == 3 { Ok(plain) } else { inflate(&plain) }
}

/// The server sends both zlib and gzip bodies; the first bytes tell them apart.
fn inflate(data: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(data.len() * 4);
    let res = if data.starts_with(&[0x1f, 0x8b]) {
        flate2::read::GzDecoder::new(data).take(MAX_INFLATED).read_to_end(&mut out)
    } else {
        flate2::read::ZlibDecoder::new(data).take(MAX_INFLATED).read_to_end(&mut out)
    };
    res.map_err(|_| Error::Crypto("inflate"))?;
    Ok(out)
}

/// Keys for the pre-session login call.
pub struct LoginKeys {
    pub zcid: String,
    pub zcid_ext: String,
    pub key: String,
}

impl LoginKeys {
    pub fn new(api_type: u32, imei: &str, now_ms: u64) -> Result<Self> {
        let mut rnd = [0u8; 6];
        getrandom::fill(&mut rnd).map_err(|_| Error::Crypto("rng"))?;
        Self::derive(api_type, imei, now_ms, hex::encode(rnd))
    }

    fn derive(api_type: u32, imei: &str, now_ms: u64, zcid_ext: String) -> Result<Self> {
        let seed = format!("{api_type},{imei},{now_ms}");
        let zcid = hex::encode_upper(cbc_encrypt(b"3FC4F0D2AB50057BCE0D90D9187A22B1", seed.as_bytes())?);
        let ext = md5_hex(&zcid_ext).to_uppercase();
        let even = |s: &str, n| s.chars().step_by(2).take(n).collect::<String>();
        let odd: Vec<char> = zcid.chars().skip(1).step_by(2).collect();
        let odd_rev: String = odd.iter().rev().take(12).collect();
        let key = even(&ext, 8) + &even(&zcid, 12) + &odd_rev;
        Ok(Self { zcid, zcid_ext, key })
    }

    pub fn encrypt(&self, json: &str) -> Result<String> {
        Ok(B64.encode(cbc_encrypt(self.key.as_bytes(), json.as_bytes())?))
    }
}

/// `params` must already be sorted by key.
pub fn sign(kind: &str, params: &[(&str, String)]) -> String {
    debug_assert!(params.is_sorted_by_key(|p| p.0));
    let mut s = format!("zsecure{kind}");
    params.iter().for_each(|(_, v)| s.push_str(v));
    md5_hex(s)
}

pub fn new_imei(user_agent: &str) -> Result<String> {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).map_err(|_| Error::Crypto("rng"))?;
    b[6] = b[6] & 0x0f | 0x40;
    b[8] = b[8] & 0x3f | 0x80;
    let h = hex::encode(b);
    Ok(format!("{}-{}-{}-{}-{}-{}", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..], md5_hex(user_agent)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn params_roundtrip_every_key_size() {
        let json = r#"{"a":"tiếng Việt"}"#;
        for n in [16, 24, 32] {
            let key = B64.encode(vec![7u8; n]);
            let enc = encode_params(&key, json).unwrap();
            let escaped = enc.replace('+', "%2B").replace('/', "%2F").replace('=', "%3D");
            assert_eq!(decode_response(&key, &escaped).unwrap(), json.as_bytes());
        }
        assert!(encode_params(&B64.encode([0; 5]), "x").is_err());
    }

    #[test]
    fn login_key_shape() {
        let k = LoginKeys::derive(30, "imei", 1_700_000_000_000, "abcdef123456".into()).unwrap();
        assert_eq!(k.key.len(), 32);
        let ext = md5_hex("abcdef123456").to_uppercase();
        let (key, zcid) = (k.key.as_bytes(), k.zcid.as_bytes());
        assert_eq!(key[..2], [ext.as_bytes()[0], ext.as_bytes()[2]]);
        assert_eq!(key[8..10], [zcid[0], zcid[2]]);
        assert_eq!(key[20], zcid[zcid.len() - 1]);
        assert_eq!(decode_login(&k.key, &k.encrypt("hi").unwrap()).unwrap(), b"hi");
    }

    #[test]
    fn events_all_modes() {
        let body = br#"{"data":{"msgs":[]}}"#;
        let mut z = flate2::write::ZlibEncoder::new(vec![], flate2::Compression::fast());
        z.write_all(body).unwrap();
        let zipped = z.finish().unwrap();
        let mut g = flate2::write::GzEncoder::new(vec![], flate2::Compression::fast());
        g.write_all(body).unwrap();
        let gz = g.finish().unwrap();
        assert_eq!(decode_event(0, "raw", None).unwrap(), b"raw");
        assert_eq!(decode_event(1, &B64.encode(&zipped), None).unwrap(), body);
        assert_eq!(decode_event(1, &B64.encode(&gz), None).unwrap(), body);

        let (iv, aad) = ([1u8; 16], [2u8; 16]);
        let seal = |key: &[u8], msg: &[u8]| {
            let ct =
                AesGcm::<aes::Aes128, U16>::new(key.into()).encrypt((&iv).into(), Payload { msg, aad: &aad }).unwrap();
            B64.encode([&iv[..], &aad[..], &ct].concat())
        };
        let key = [9u8; 16];
        let kb = B64.encode(key);
        assert_eq!(decode_event(2, &seal(&key, &zipped), Some(&kb)).unwrap(), body);
        assert_eq!(decode_event(3, &seal(&key, body), Some(&kb)).unwrap(), body);
        assert!(decode_event(2, &seal(&key, &zipped), None).is_err());
        assert!(decode_event(2, "AAAA", Some(&kb)).is_err());
        assert!(decode_event(2, &seal(&[8; 16], &zipped), Some(&kb)).is_err());
        assert!(decode_event(9, "AAAA", Some(&kb)).is_err());
    }

    #[test]
    fn imei_is_uuid_v4_plus_md5() {
        let id = new_imei("ua").unwrap();
        assert_eq!(id.len(), 36 + 1 + 32);
        assert_eq!(id.as_bytes()[14], b'4');
    }
}
