//! NCBL v3 binary container encoder (256-bit raw RSA + ChaCha20 + zstd frames).
use super::{device::DeviceIdentity, payload};
use chacha20::{
    cipher::{KeyIvInit, StreamCipher, StreamCipherSeek},
    ChaCha20,
};
use num_bigint::BigUint;
use rand::RngCore;
use std::collections::BTreeMap;

pub(crate) const MAGIC: &[u8; 4] = b"NCBL";
pub(crate) const NCBL_VERSION: u32 = 3;
pub(crate) const HEADER_FIXED_LEN: usize = 70;
pub(crate) const META_BLOCK_TYPE: u16 = 0x4343;
pub(crate) const MAX_FRAME_BYTES: usize = 0x8000;
const RSA_N_HEX: &str = "fd90bd466ff9bc8a3fec2fbcf263b90d5c564879fa5d7aab89b31c1d5cb4139d";
const RSA_E: u32 = 65537;

pub(crate) fn parse_cookie_map(raw: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for part in raw.split(';') {
        if let Some((key, value)) = part.split_once('=') {
            let key = key.trim();
            if !key.is_empty() {
                map.insert(key.to_owned(), value.trim().to_owned());
            }
        }
    }
    map
}

/// Exact 17-key ordered compact JSON matching official desktop Dawn headers.
pub(crate) fn build_meta_json(
    cookies: &BTreeMap<String, String>,
    device: &DeviceIdentity,
) -> String {
    let get = |key: &str| cookies.get(key).map(String::as_str).unwrap_or("");
    let get_or = |key: &str, fallback: &str| -> String {
        cookies
            .get(key)
            .map(String::as_str)
            .filter(|v| !v.is_empty())
            .unwrap_or(fallback)
            .to_owned()
    };
    let os = get_or("os", "pc");
    let osver = get_or("osver", default_osver());
    let pairs: [(&str, String); 17] = [
        ("JSESSIONID-WYYY", get("JSESSIONID-WYYY").to_owned()),
        ("MUSIC_U", get("MUSIC_U").to_owned()),
        ("NMTID", get("NMTID").to_owned()),
        ("WEVNSM", get_or("WEVNSM", "1.0.0")),
        ("WNMCID", get_or("WNMCID", &device.wnmcid)),
        ("__csrf", get("__csrf").to_owned()),
        ("_iuqxldmzr_", get_or("_iuqxldmzr_", "33")),
        ("_ntes_nnid", get_or("_ntes_nnid", ",")),
        ("_ntes_nuid", get("_ntes_nuid").to_owned()),
        ("appver", get_or("appver", payload::DEFAULT_APP_VER)),
        ("channel", get_or("channel", payload::DEFAULT_CHANNEL)),
        ("clientSign", get("clientSign").to_owned()),
        ("deviceId", get_or("deviceId", &device.device_id)),
        ("mode", get("mode").to_owned()),
        ("ntes_kaola_ad", get_or("ntes_kaola_ad", "1")),
        ("os", os),
        ("osver", osver),
    ];
    let mut out = String::with_capacity(512);
    out.push('{');
    for (idx, (key, value)) in pairs.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        out.push_str(&serde_json::to_string(key).unwrap_or_else(|_| "\"\"".into()));
        out.push(':');
        out.push_str(&serde_json::to_string(value).unwrap_or_else(|_| "\"\"".into()));
    }
    out.push('}');
    out
}

pub(crate) fn build_cookie_header(
    cookies: &BTreeMap<String, String>,
    device: &DeviceIdentity,
) -> String {
    let get = |key: &str| cookies.get(key).map(String::as_str).unwrap_or("");
    let get_or = |key: &str, fallback: &str| -> String {
        cookies
            .get(key)
            .map(String::as_str)
            .filter(|v| !v.is_empty())
            .unwrap_or(fallback)
            .to_owned()
    };
    [
        ("JSESSIONID-WYYY", get("JSESSIONID-WYYY").to_owned()),
        ("MUSIC_U", get("MUSIC_U").to_owned()),
        ("NMTID", get("NMTID").to_owned()),
        ("WEVNSM", get_or("WEVNSM", "1.0.0")),
        ("WNMCID", get_or("WNMCID", &device.wnmcid)),
        ("__csrf", get("__csrf").to_owned()),
        ("__remember_me", "true".to_owned()),
        ("_iuqxldmzr_", get_or("_iuqxldmzr_", "33")),
        ("_ntes_nnid", get_or("_ntes_nnid", ",")),
        ("_ntes_nuid", get("_ntes_nuid").to_owned()),
        ("appver", get_or("appver", payload::DEFAULT_APP_VER)),
        ("channel", get_or("channel", payload::DEFAULT_CHANNEL)),
        ("clientSign", get("clientSign").to_owned()),
        ("deviceId", get_or("deviceId", &device.device_id)),
        ("mode", get("mode").to_owned()),
        ("ntes_kaola_ad", get_or("ntes_kaola_ad", "1")),
        ("os", get_or("os", "pc")),
        ("osver", get_or("osver", default_osver())),
    ]
    .into_iter()
    .map(|(k, v)| format!("{k}={v}"))
    .collect::<Vec<_>>()
    .join("; ")
}

fn default_osver() -> &'static str {
    if cfg!(target_os = "macos") {
        "macOS"
    } else if cfg!(target_os = "linux") {
        "Linux"
    } else if cfg!(target_os = "android") {
        "Android"
    } else {
        "Microsoft-Windows-10-Professional-build-19045-64bit"
    }
}

pub(crate) fn rsa_wrap(key_a: &[u8; 32]) -> [u8; 32] {
    let n = BigUint::parse_bytes(RSA_N_HEX.as_bytes(), 16).expect("valid RSA modulus");
    let e = BigUint::from(RSA_E);
    let m = BigUint::from_bytes_be(key_a);
    let c = m.modpow(&e, &n);
    let bytes = c.to_bytes_be();
    let mut out = [0u8; 32];
    let start = 32usize.saturating_sub(bytes.len());
    out[start..].copy_from_slice(&bytes[bytes.len().saturating_sub(32)..]);
    out
}

pub(crate) fn chacha20_apply(
    key: &[u8; 32],
    nonce: &[u8; 12],
    counter: u32,
    data: &[u8],
) -> Vec<u8> {
    let mut buf = data.to_vec();
    let mut cipher = ChaCha20::new(key.into(), nonce.into());
    cipher.seek(u64::from(counter) * 64);
    cipher.apply_keystream(&mut buf);
    buf
}

pub(crate) fn encrypt_ncbl_v3(
    meta_json: &[u8],
    body: &[u8],
    base_seq: u32,
) -> Result<(Vec<u8>, u32), std::io::Error> {
    let mut key_a = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut key_a);
    let mut uuid = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut uuid);
    uuid[6] = (uuid[6] & 0x0f) | 0x40;
    uuid[8] = (uuid[8] & 0x3f) | 0x80;
    encrypt_ncbl_v3_with_params(meta_json, body, base_seq, key_a, uuid)
}

pub(crate) fn encrypt_ncbl_v3_with_params(
    meta_json: &[u8],
    body: &[u8],
    base_seq: u32,
    mut key_a: [u8; 32],
    uuid: [u8; 16],
) -> Result<(Vec<u8>, u32), std::io::Error> {
    if key_a[0] >= 0xa3 {
        key_a[0] = 0xa2;
    }
    let key_b = rsa_wrap(&key_a);
    let nonce: [u8; 12] = uuid[0..12].try_into().expect("12-byte nonce");
    let counter = u32::from_le_bytes(uuid[12..16].try_into().expect("4-byte counter")) >> 2;

    let meta_cipher = chacha20_apply(&key_b, &nonce, counter, meta_json);
    let meta_cipher_len: u16 = meta_cipher
        .len()
        .try_into()
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "meta too large"))?;
    let header_len: u16 = (HEADER_FIXED_LEN + 4 + meta_cipher.len())
        .try_into()
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "header too large"))?;

    let compressed = zstd::bulk::compress(body, 3)?;
    let mut trailing = Vec::with_capacity(compressed.len() + 32);
    let mut seq = base_seq;
    let mut frame_count = 0u32;
    let mut offset = 0usize;
    loop {
        let end = (offset + MAX_FRAME_BYTES).min(compressed.len());
        let cipher = chacha20_apply(&key_a, &nonce, counter, &compressed[offset..end]);
        let cipher_len: u16 = cipher.len().try_into().map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "frame too large")
        })?;
        trailing.extend_from_slice(&cipher_len.to_le_bytes());
        trailing.extend_from_slice(&seq.to_le_bytes());
        trailing.extend_from_slice(&cipher);
        seq = seq.wrapping_add(1);
        frame_count += 1;
        offset = end;
        if offset >= compressed.len() {
            break;
        }
    }

    let last_seq = base_seq.wrapping_add(frame_count.saturating_sub(1));
    let trailing_len: u32 = trailing
        .len()
        .try_into()
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "payload too large"))?;

    let mut out = Vec::with_capacity(HEADER_FIXED_LEN + 4 + meta_cipher.len() + trailing.len());
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&NCBL_VERSION.to_le_bytes());
    out.extend_from_slice(&header_len.to_le_bytes());
    out.extend_from_slice(&uuid);
    out.extend_from_slice(&key_b);
    out.extend_from_slice(&base_seq.to_le_bytes());
    out.extend_from_slice(&last_seq.to_le_bytes());
    out.extend_from_slice(&trailing_len.to_le_bytes());
    out.extend_from_slice(&META_BLOCK_TYPE.to_le_bytes());
    out.extend_from_slice(&meta_cipher_len.to_le_bytes());
    out.extend_from_slice(&meta_cipher);
    out.extend_from_slice(&trailing);
    Ok((out, frame_count))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_header_meta_and_zstd_frames() {
        let device = DeviceIdentity {
            device_id: "DEV-123".into(),
            wnmcid: "abc.1.01.0".into(),
        };
        let cookies = parse_cookie_map("MUSIC_U=secret; __csrf=tok; os=pc");
        let meta = build_meta_json(&cookies, &device);
        let keys: Vec<&str> = meta
            .trim_matches(|c| c == '{' || c == '}')
            .split(',')
            .filter_map(|pair| pair.split_once(':').map(|(k, _)| k.trim_matches('"')))
            .collect();
        assert_eq!(keys.len(), 17);
        assert_eq!(keys[0], "JSESSIONID-WYYY");
        assert_eq!(keys[1], "MUSIC_U");
        assert_eq!(keys[12], "deviceId");
        assert_eq!(keys[16], "osver");

        let mut key_a = [0x11u8; 32];
        key_a[0] = 0xff; // Must clamp to 0xa2.
        let uuid = [0x22u8; 16];
        let body =
            b"1760000000\x01_plv\x01{\"id\":\"1\"}1760000010\x01_pld\x01{\"id\":\"1\",\"time\":10}";
        let (packet, frames) =
            encrypt_ncbl_v3_with_params(meta.as_bytes(), body, 500, key_a, uuid).unwrap();

        assert_eq!(&packet[0..4], b"NCBL");
        assert_eq!(u32::from_le_bytes(packet[4..8].try_into().unwrap()), 3);
        let header_len = u16::from_le_bytes(packet[8..10].try_into().unwrap()) as usize;
        assert_eq!(&packet[10..26], &uuid);
        let key_b: [u8; 32] = packet[26..58].try_into().unwrap();
        let mut clamped = key_a;
        clamped[0] = 0xa2;
        assert_eq!(key_b, rsa_wrap(&clamped));
        assert_eq!(u32::from_le_bytes(packet[58..62].try_into().unwrap()), 500);
        assert_eq!(
            u32::from_le_bytes(packet[62..66].try_into().unwrap()),
            500 + frames - 1
        );
        let trailing_len = u32::from_le_bytes(packet[66..70].try_into().unwrap()) as usize;
        assert_eq!(packet.len(), header_len + trailing_len);
        assert_eq!(
            u16::from_le_bytes(packet[70..72].try_into().unwrap()),
            0x4343
        );
        let meta_cipher_len = u16::from_le_bytes(packet[72..74].try_into().unwrap()) as usize;
        assert_eq!(header_len, 70 + 4 + meta_cipher_len);

        let nonce: [u8; 12] = uuid[0..12].try_into().unwrap();
        let counter = u32::from_le_bytes(uuid[12..16].try_into().unwrap()) >> 2;
        let decrypted_meta =
            chacha20_apply(&key_b, &nonce, counter, &packet[74..74 + meta_cipher_len]);
        assert_eq!(decrypted_meta, meta.as_bytes());

        let mut cursor = header_len;
        let mut compressed = Vec::new();
        while cursor < packet.len() {
            let len = u16::from_le_bytes(packet[cursor..cursor + 2].try_into().unwrap()) as usize;
            cursor += 6;
            let plain = chacha20_apply(&clamped, &nonce, counter, &packet[cursor..cursor + len]);
            compressed.extend_from_slice(&plain);
            cursor += len;
        }
        let decompressed = zstd::bulk::decompress(&compressed, 1024 * 1024).unwrap();
        assert_eq!(decompressed, body);
    }
}
