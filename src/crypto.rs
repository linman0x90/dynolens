//! Haltech "HEPS" file encryption (see MECHANICS.md, sections 1 and 2).

use aes::cipher::{block_padding::Pkcs7, BlockDecryptMut, KeyIvInit};
use md5::{Digest, Md5};

const MAGIC: &[u8] = b"HEPS\0";
const SALT: &[u8] = b"35osnfivndufue";
const ITERATIONS: u32 = 1000;

type Aes256CbcDec = cbc::Decryptor<aes::Aes256>;

fn md5_upper_hex(text: &str) -> String {
    let digest = Md5::digest(text.as_bytes());
    digest.iter().map(|b| format!("{b:02X}")).collect()
}

/// The password the program builds from four words and a seed:
/// second(third(seed) + "-" + first(seed) + "-" + fourth(seed)), then MD5 in upper-case hex.
fn build_password(seed: &str, first: &str, second: &str, third: &str, fourth: &str) -> String {
    let inner = format!("{third}{seed}-{first}{seed}-{fourth}{seed}");
    md5_upper_hex(&format!("{second}{inner}"))
}

/// Password for .hlgzip logs.
pub fn log_password() -> String {
    build_password("XVLD", "Log", "Trace", "Samples", "Playback")
}

/// Password for .nexmap tunes (WinZip AES zip).
pub fn map_password() -> String {
    build_password("Incorrect", "Off by", "Maybe", "Nissian", "Toyota")
}

/// Password for .hdef ECU definition files.
pub fn definition_password() -> String {
    build_password("Find", "Pulses", "CAM Control", "6 Cylinder", "Boost")
}

pub fn is_heps(data: &[u8]) -> bool {
    data.len() > MAGIC.len() && &data[..MAGIC.len()] == MAGIC
}

/// Decrypt a HEPS container: "HEPS\0", i32 LE IV length, IV, AES-256-CBC PKCS7 body.
pub fn heps_decrypt(data: &[u8], password: &str) -> Result<Vec<u8>, String> {
    if !is_heps(data) {
        return Err("This file is not in Haltech's encrypted format.".into());
    }
    let mut pos = MAGIC.len();
    if data.len() < pos + 4 {
        return Err("The file is too short.".into());
    }
    let iv_len = i32::from_le_bytes(data[pos..pos + 4].try_into().unwrap());
    pos += 4;
    if iv_len != 16 || data.len() < pos + 16 {
        return Err(format!("Unexpected IV length {iv_len}."));
    }
    let iv = &data[pos..pos + 16];
    pos += 16;
    let mut key = [0u8; 32];
    pbkdf2::pbkdf2_hmac::<sha1::Sha1>(password.as_bytes(), SALT, ITERATIONS, &mut key);
    let mut body = data[pos..].to_vec();
    if body.len() % 16 != 0 {
        // A file cut off while it was being written: drop the incomplete block.
        let keep = body.len() - body.len() % 16;
        body.truncate(keep);
    }
    let dec = Aes256CbcDec::new(&key.into(), iv.into());
    match dec.decrypt_padded_mut::<Pkcs7>(&mut body) {
        Ok(plain) => Ok(plain.to_vec()),
        Err(_) => {
            // Padding failed (usually a partial file). Decrypt without padding and keep everything.
            let dec = Aes256CbcDec::new(&key.into(), iv.into());
            let mut body2 = data[MAGIC.len() + 20..].to_vec();
            let keep = body2.len() - body2.len() % 16;
            body2.truncate(keep);
            dec.decrypt_padded_mut::<aes::cipher::block_padding::NoPadding>(&mut body2)
                .map(|p| p.to_vec())
                .map_err(|_| "Could not decrypt the file.".to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn passwords_match_known_values() {
        assert_eq!(log_password(), "3EEBEB31F9E48875C92EE99475B60585");
        assert_eq!(map_password(), "F974C0B7F6C02748249C0722B8BCAD10");
        assert_eq!(definition_password(), "1A07CEECFB4234FEE6F49402715BC0AE");
    }
}
