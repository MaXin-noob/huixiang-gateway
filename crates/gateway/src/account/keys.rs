//! Existing protocol envelopes only. Authentication and KDF operations use ring and RustCrypto.
use super::proto::R;
use base64::{Engine, engine::general_purpose::STANDARD};
use rand_core::{OsRng, RngCore};
use ring::{aead, pbkdf2};
use sha2::{Digest, Sha512};
use zeroize::Zeroizing;
pub fn derive(email: &str, pwd: &str, purpose: &str, len: usize) -> Zeroizing<Vec<u8>> {
    let salt = Zeroizing::new(format!("{}{purpose}{pwd}", email.to_lowercase()));
    let mut out = Zeroizing::new(vec![0; len]);
    pbkdf2::derive(
        pbkdf2::PBKDF2_HMAC_SHA512,
        10_000.try_into().unwrap(),
        salt.as_bytes(),
        pwd.as_bytes(),
        &mut out,
    );
    out
}
fn aes(key: &[u8]) -> R<aead::LessSafeKey> {
    Ok(aead::LessSafeKey::new(
        aead::UnboundKey::new(&aead::AES_256_GCM, key).map_err(|_| "INVALID_KEY")?,
    ))
}
pub fn seal(key: &[u8], plaintext: &[u8]) -> R<Vec<u8>> {
    let mut nonce = [0; 12];
    OsRng.fill_bytes(&mut nonce);
    let mut body = Zeroizing::new(plaintext.to_vec());
    aes(key)?
        .seal_in_place_append_tag(
            aead::Nonce::assume_unique_for_key(nonce),
            aead::Aad::empty(),
            &mut *body,
        )
        .map_err(|_| "ENCRYPTION_FAILED")?;
    Ok([nonce.as_slice(), body.as_slice()].concat())
}
pub fn open(key: &[u8], blob: &[u8]) -> R<Zeroizing<Vec<u8>>> {
    if !(28..=1024 * 1024).contains(&blob.len()) {
        return Err("BAD_SNAPSHOT".into());
    }
    let mut buf = Zeroizing::new(blob[12..].to_vec());
    let n = aes(key)?
        .open_in_place(
            aead::Nonce::try_assume_unique_for_key(&blob[..12]).map_err(|_| "BAD_SNAPSHOT")?,
            aead::Aad::empty(),
            &mut buf,
        )
        .map_err(|_| "BAD_SNAPSHOT")?
        .len();
    buf.truncate(n);
    Ok(buf)
}
pub fn unlock(key: &[u8], blob: &[u8]) -> R<String> {
    let v = blob.first().map_or(-1, |v| i32::from(*v));
    if blob.len() != 61 || !(1..=2).contains(&v) {
        return Err(format!(
            "BOOKMARK_KEY_FORMAT_B{}_V{v}_K{}",
            blob.len(),
            key.len()
        ));
    }
    open(key, &[&blob[17..29], &blob[29..], &blob[1..17]].concat())
        .map(|k| STANDARD.encode(&*k))
        .map_err(|_| "BOOKMARK_KEY_AUTH".into())
}
pub fn open_item(key: &[u8], blob: &[u8]) -> R<Zeroizing<Vec<u8>>> {
    use ctr::cipher::{KeyIvInit, StreamCipher};
    use subtle::ConstantTimeEq;
    if !(81..=1048576).contains(&blob.len()) {
        return Err("BOOKMARK_INVALID_REPLY".into());
    }
    let mut plain = Zeroizing::new(blob[16..blob.len() - 64].to_vec());
    let mut aes = ctr::Ctr128LE::<aes::Aes256>::new_from_slices(key, &blob[..16])
        .map_err(|_| "BOOKMARK_KEY_AUTH")?;
    aes.apply_keystream(&mut plain);
    if !bool::from(
        Sha512::digest(&*plain)
            .as_slice()
            .ct_eq(&blob[blob.len() - 64..]),
    ) {
        return Err("BOOKMARK_CHECKSUM".into());
    }
    Ok(plain)
}
