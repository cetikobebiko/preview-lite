//! Authenticated encryption for sensitive paths stored in `app_config.json`.
//!
//! Construction (Encrypt-then-MAC, pure Rust over `sha2::Sha256` and RFC 8439 ChaCha20):
//! - Per-write 32-byte random salt from OS CSPRNG (via three `uuid::Uuid::new_v4()` values hashed
//!   with SHA-256, matching `document_security::random_file_key`).
//! - Per-write key derivation via RFC 5869 HKDF-SHA256:
//!   `enc_key (32B) || mac_key (32B) || nonce (12B) = HKDF-SHA256(master_key, salt, INFO)`.
//! - Length-hiding framing: `[u32_be plaintext_len][plaintext][0x00 padding -> 512B bucket]`.
//! - Stream encryption: RFC 8439 ChaCha20 with `initial_counter = 1`.
//! - Authentication: RFC 2104 HMAC-SHA256 over
//!   `DOMAIN || v_be || alg_len_be || alg || salt || ct_len_be || ciphertext`,
//!   verified in constant time before decryption.
//!
//! Every secret buffer is wrapped in a non-`Clone`, non-`Debug`, non-`Serialize` container that
//! wipes its memory on `Drop` via `zeroize::Zeroize`.

#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zeroize::Zeroize;

pub(crate) const VAULT_VERSION: u32 = 1;
pub(crate) const VAULT_ALGORITHM: &str = "chacha20-hkdf-sha256-hmac-sha256";
pub(crate) const PADDING_BUCKET_BYTES: usize = 512;
const HKDF_INFO: &[u8] = b"antigravity-app-config-vault-v1";
const MAC_DOMAIN: &[u8] = b"antigravity-app-config-vault-mac-v1\0";
const MAX_VAULT_PLAINTEXT_BYTES: usize = crate::app_config::MAX_CONFIG_BYTES;
// Upper bound on framed padded ciphertext: 4-byte length prefix + MAX_CONFIG_BYTES rounded up to bucket.
const MAX_VAULT_CIPHERTEXT_BYTES: usize =
    (MAX_VAULT_PLAINTEXT_BYTES + 4).div_ceil(PADDING_BUCKET_BYTES) * PADDING_BUCKET_BYTES;

/// 256-bit vault master key. Never `Clone`, `Debug`, or `Serialize`; wiped on drop.
pub(crate) struct VaultKey([u8; 32]);

impl VaultKey {
    pub(crate) fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    pub(crate) fn generate() -> Self {
        Self(generate_random_32())
    }

    pub(crate) fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl Drop for VaultKey {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

/// Variable-length secret buffer (decrypted plaintext, derived key material).
/// Never `Clone`, `Debug`, or `Serialize`; wiped on drop.
pub(crate) struct VaultBuffer(Vec<u8>);

impl VaultBuffer {
    pub(crate) fn new(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }

    pub(crate) fn as_slice(&self) -> &[u8] {
        &self.0
    }
}

impl Drop for VaultBuffer {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

/// Fixed-size zeroized byte array for internal derived keys / nonces.
struct FixedSecret<const N: usize>([u8; N]);

impl<const N: usize> FixedSecret<N> {
    fn new(bytes: [u8; N]) -> Self {
        Self(bytes)
    }

    fn as_array(&self) -> &[u8; N] {
        &self.0
    }

    fn as_slice(&self) -> &[u8] {
        &self.0
    }
}

impl<const N: usize> Drop for FixedSecret<N> {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum VaultCryptoError {
    PlaintextTooLarge,
    InvalidEnvelope,
    AuthenticationFailed,
    InvalidPadding,
    CounterOverflow,
}

impl std::fmt::Display for VaultCryptoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let message = match self {
            Self::PlaintextTooLarge => "kasa içeriği boyut sınırını aşıyor",
            Self::InvalidEnvelope => "kasa zarf biçimi geçersiz",
            Self::AuthenticationFailed => "kasa bütünlük doğrulaması başarısız",
            Self::InvalidPadding => "kasa dolgu biçimi geçersiz",
            Self::CounterOverflow => "şifreleme sayacı sınırı aşıldı",
        };
        f.write_str(message)
    }
}

/// Serialized authenticated-encryption envelope stored under `_privatePathsVault`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct VaultEnvelope {
    pub(crate) v: u32,
    pub(crate) alg: String,
    pub(crate) salt: String,
    pub(crate) ciphertext: String,
    pub(crate) tag: String,
}

/// Generates 32 bytes of uniform OS CSPRNG output by hashing 3 fresh v4 UUIDs
/// (366 bits of OS entropy -> 256-bit SHA-256 digest).
pub(crate) fn generate_random_32() -> [u8; 32] {
    let mut hasher = Sha256::new();
    for _ in 0..3 {
        let mut raw = *uuid::Uuid::new_v4().as_bytes();
        hasher.update(raw);
        raw.zeroize();
    }
    hasher.finalize().into()
}

/// Constant-time byte-slice equality.
pub(crate) fn ct_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut diff: u8 = 0;
    for (&a, &b) in left.iter().zip(right.iter()) {
        diff |= a ^ b;
    }
    std::hint::black_box(diff) == 0
}

/// RFC 2104 HMAC-SHA256 implemented directly over `sha2::Sha256`.
pub(crate) fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; 32] {
    hmac_sha256_slices(key, &[message])
}

fn hmac_sha256_slices(key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    const BLOCK_SIZE: usize = 64;

    let mut key_block = [0u8; BLOCK_SIZE];
    if key.len() > BLOCK_SIZE {
        let mut digest: [u8; 32] = Sha256::digest(key).into();
        if let Some(prefix) = key_block.get_mut(..32) {
            prefix.copy_from_slice(&digest);
        }
        digest.zeroize();
    } else if let Some(prefix) = key_block.get_mut(..key.len()) {
        prefix.copy_from_slice(key);
    }

    let mut ipad = [0x36u8; BLOCK_SIZE];
    let mut opad = [0x5cu8; BLOCK_SIZE];
    for ((ip, op), &kb) in ipad.iter_mut().zip(opad.iter_mut()).zip(key_block.iter()) {
        *ip ^= kb;
        *op ^= kb;
    }
    key_block.zeroize();

    let mut inner = Sha256::new();
    inner.update(ipad);
    for part in parts {
        inner.update(part);
    }
    let mut inner_digest: [u8; 32] = inner.finalize().into();
    ipad.zeroize();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_digest);
    let mac: [u8; 32] = outer.finalize().into();

    opad.zeroize();
    inner_digest.zeroize();
    mac
}

/// RFC 5869 HKDF-Extract (SHA-256).
pub(crate) fn hkdf_sha256_extract(salt: &[u8], ikm: &[u8]) -> [u8; 32] {
    if salt.is_empty() {
        let zeros = [0u8; 32];
        hmac_sha256(&zeros, ikm)
    } else {
        hmac_sha256(salt, ikm)
    }
}

/// RFC 5869 HKDF-Expand (SHA-256).
pub(crate) fn hkdf_sha256_expand(
    prk: &[u8; 32],
    info: &[u8],
    out: &mut [u8],
) -> Result<(), VaultCryptoError> {
    if out.len() > 255 * 32 {
        return Err(VaultCryptoError::InvalidEnvelope);
    }
    let mut prev = [0u8; 32];
    let mut prev_len: usize = 0;
    let mut offset: usize = 0;
    let mut counter: u8 = 1;

    while offset < out.len() {
        let counter_byte = [counter];
        let prev_slice = prev.get(..prev_len).unwrap_or(&[]);
        let mut block = hmac_sha256_slices(prk, &[prev_slice, info, &counter_byte]);
        let take = (out.len() - offset).min(32);
        if let (Some(dst), Some(src)) = (out.get_mut(offset..offset + take), block.get(..take)) {
            dst.copy_from_slice(src);
        }
        prev.copy_from_slice(&block);
        block.zeroize();
        prev_len = 32;
        offset += take;
        counter = counter.wrapping_add(1);
    }
    prev.zeroize();
    Ok(())
}

#[inline]
fn quarter_round(state: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize) {
    let (mut va, mut vb, mut vc, mut vd) = match (
        state.get(a).copied(),
        state.get(b).copied(),
        state.get(c).copied(),
        state.get(d).copied(),
    ) {
        (Some(va), Some(vb), Some(vc), Some(vd)) => (va, vb, vc, vd),
        _ => return,
    };

    va = va.wrapping_add(vb);
    vd ^= va;
    vd = vd.rotate_left(16);

    vc = vc.wrapping_add(vd);
    vb ^= vc;
    vb = vb.rotate_left(12);

    va = va.wrapping_add(vb);
    vd ^= va;
    vd = vd.rotate_left(8);

    vc = vc.wrapping_add(vd);
    vb ^= vc;
    vb = vb.rotate_left(7);

    if let Some(slot) = state.get_mut(a) {
        *slot = va;
    }
    if let Some(slot) = state.get_mut(b) {
        *slot = vb;
    }
    if let Some(slot) = state.get_mut(c) {
        *slot = vc;
    }
    if let Some(slot) = state.get_mut(d) {
        *slot = vd;
    }
}

fn read_u32_le(bytes: &[u8], offset: usize) -> u32 {
    let slice = bytes.get(offset..offset + 4);
    match slice {
        Some([b0, b1, b2, b3]) => u32::from_le_bytes([*b0, *b1, *b2, *b3]),
        _ => 0,
    }
}

/// RFC 8439 §2.3 ChaCha20 block function (64-byte keystream block).
pub(crate) fn chacha20_block(key: &[u8; 32], counter: u32, nonce: &[u8; 12]) -> [u8; 64] {
    let mut initial = [
        0x6170_7865u32,
        0x3320_646eu32,
        0x7962_2d32u32,
        0x6b20_6574u32,
        read_u32_le(key, 0),
        read_u32_le(key, 4),
        read_u32_le(key, 8),
        read_u32_le(key, 12),
        read_u32_le(key, 16),
        read_u32_le(key, 20),
        read_u32_le(key, 24),
        read_u32_le(key, 28),
        counter,
        read_u32_le(nonce, 0),
        read_u32_le(nonce, 4),
        read_u32_le(nonce, 8),
    ];

    let mut working = initial;
    for _ in 0..10 {
        // Column rounds
        quarter_round(&mut working, 0, 4, 8, 12);
        quarter_round(&mut working, 1, 5, 9, 13);
        quarter_round(&mut working, 2, 6, 10, 14);
        quarter_round(&mut working, 3, 7, 11, 15);
        // Diagonal rounds
        quarter_round(&mut working, 0, 5, 10, 15);
        quarter_round(&mut working, 1, 6, 11, 12);
        quarter_round(&mut working, 2, 7, 8, 13);
        quarter_round(&mut working, 3, 4, 9, 14);
    }

    let mut out = [0u8; 64];
    for (idx, (&w, &init)) in working.iter().zip(initial.iter()).enumerate() {
        let word = w.wrapping_add(init).to_le_bytes();
        if let Some(dst) = out.get_mut(idx * 4..idx * 4 + 4) {
            dst.copy_from_slice(&word);
        }
    }

    initial.zeroize();
    working.zeroize();
    out
}

/// RFC 8439 §2.4 ChaCha20 XOR stream transformation with explicit overflow checking.
pub(crate) fn chacha20_xor(
    key: &[u8; 32],
    nonce: &[u8; 12],
    initial_counter: u32,
    data: &mut [u8],
) -> Result<(), VaultCryptoError> {
    let total_blocks = data.len().div_ceil(64);
    if total_blocks > 0 {
        let last_offset =
            u32::try_from(total_blocks - 1).map_err(|_| VaultCryptoError::CounterOverflow)?;
        if initial_counter.checked_add(last_offset).is_none() {
            return Err(VaultCryptoError::CounterOverflow);
        }
    }

    for (block_idx, chunk) in data.chunks_mut(64).enumerate() {
        let offset = u32::try_from(block_idx).map_err(|_| VaultCryptoError::CounterOverflow)?;
        let counter = initial_counter
            .checked_add(offset)
            .ok_or(VaultCryptoError::CounterOverflow)?;
        let mut keystream = chacha20_block(key, counter, nonce);
        for (byte, &ks) in chunk.iter_mut().zip(keystream.iter()) {
            *byte ^= ks;
        }
        keystream.zeroize();
    }
    Ok(())
}

struct DerivedMaterials {
    enc_key: FixedSecret<32>,
    mac_key: FixedSecret<32>,
    nonce: FixedSecret<12>,
}

fn derive_per_write_materials(
    master_key: &VaultKey,
    salt: &[u8; 32],
) -> Result<DerivedMaterials, VaultCryptoError> {
    let prk = FixedSecret::new(hkdf_sha256_extract(salt, master_key.as_bytes()));
    let mut okm = FixedSecret::new([0u8; 76]);
    hkdf_sha256_expand(prk.as_array(), HKDF_INFO, &mut okm.0)?;

    let mut enc = [0u8; 32];
    let mut mac = [0u8; 32];
    let mut nonce = [0u8; 12];
    if let (Some(e), Some(m), Some(n)) = (
        okm.as_slice().get(0..32),
        okm.as_slice().get(32..64),
        okm.as_slice().get(64..76),
    ) {
        enc.copy_from_slice(e);
        mac.copy_from_slice(m);
        nonce.copy_from_slice(n);
    } else {
        return Err(VaultCryptoError::InvalidEnvelope);
    }

    Ok(DerivedMaterials {
        enc_key: FixedSecret::new(enc),
        mac_key: FixedSecret::new(mac),
        nonce: FixedSecret::new(nonce),
    })
}

fn compute_envelope_mac(
    mac_key: &[u8; 32],
    version: u32,
    alg: &str,
    salt: &[u8; 32],
    ciphertext: &[u8],
) -> Result<[u8; 32], VaultCryptoError> {
    let version_be = version.to_be_bytes();
    let alg_len_be = u32::try_from(alg.len())
        .map_err(|_| VaultCryptoError::InvalidEnvelope)?
        .to_be_bytes();
    let ct_len_be = u64::try_from(ciphertext.len())
        .map_err(|_| VaultCryptoError::InvalidEnvelope)?
        .to_be_bytes();
    Ok(hmac_sha256_slices(
        mac_key,
        &[
            MAC_DOMAIN,
            &version_be,
            &alg_len_be,
            alg.as_bytes(),
            salt,
            &ct_len_be,
            ciphertext,
        ],
    ))
}

fn frame_and_pad(plaintext: &[u8]) -> Result<VaultBuffer, VaultCryptoError> {
    if plaintext.len() > MAX_VAULT_PLAINTEXT_BYTES {
        return Err(VaultCryptoError::PlaintextTooLarge);
    }
    let len_u32 =
        u32::try_from(plaintext.len()).map_err(|_| VaultCryptoError::PlaintextTooLarge)?;
    let raw_len = plaintext
        .len()
        .checked_add(4)
        .ok_or(VaultCryptoError::PlaintextTooLarge)?;
    let padded_len = raw_len
        .div_ceil(PADDING_BUCKET_BYTES)
        .checked_mul(PADDING_BUCKET_BYTES)
        .ok_or(VaultCryptoError::PlaintextTooLarge)?;
    if padded_len > MAX_VAULT_CIPHERTEXT_BYTES {
        return Err(VaultCryptoError::PlaintextTooLarge);
    }

    let mut buffer = vec![0u8; padded_len];
    if let Some(header) = buffer.get_mut(..4) {
        header.copy_from_slice(&len_u32.to_be_bytes());
    }
    if let Some(body) = buffer.get_mut(4..4 + plaintext.len()) {
        body.copy_from_slice(plaintext);
    }
    Ok(VaultBuffer::new(buffer))
}

fn unframe_and_verify_padding(padded: &[u8]) -> Result<VaultBuffer, VaultCryptoError> {
    if padded.len() < 4 || !padded.len().is_multiple_of(PADDING_BUCKET_BYTES) {
        return Err(VaultCryptoError::InvalidPadding);
    }
    let header = padded.get(..4).ok_or(VaultCryptoError::InvalidPadding)?;
    let len_bytes: [u8; 4] = header
        .try_into()
        .map_err(|_| VaultCryptoError::InvalidPadding)?;
    let payload_len = usize::try_from(u32::from_be_bytes(len_bytes))
        .map_err(|_| VaultCryptoError::InvalidPadding)?;
    if payload_len > MAX_VAULT_PLAINTEXT_BYTES {
        return Err(VaultCryptoError::InvalidPadding);
    }
    let end = payload_len
        .checked_add(4)
        .ok_or(VaultCryptoError::InvalidPadding)?;
    if end > padded.len() {
        return Err(VaultCryptoError::InvalidPadding);
    }
    let expected_padded_len = end
        .div_ceil(PADDING_BUCKET_BYTES)
        .checked_mul(PADDING_BUCKET_BYTES)
        .ok_or(VaultCryptoError::InvalidPadding)?;
    if padded.len() != expected_padded_len {
        return Err(VaultCryptoError::InvalidPadding);
    }
    let pad_slice = padded.get(end..).ok_or(VaultCryptoError::InvalidPadding)?;
    let mut pad_or: u8 = 0;
    for &byte in pad_slice {
        pad_or |= byte;
    }
    if std::hint::black_box(pad_or) != 0 {
        return Err(VaultCryptoError::InvalidPadding);
    }
    let payload = padded.get(4..end).ok_or(VaultCryptoError::InvalidPadding)?;
    Ok(VaultBuffer::new(payload.to_vec()))
}

/// Seals `plaintext` into a fresh authenticated [`VaultEnvelope`].
pub(crate) fn seal(
    master_key: &VaultKey,
    plaintext: &[u8],
) -> Result<VaultEnvelope, VaultCryptoError> {
    let mut framed = frame_and_pad(plaintext)?;
    let salt = generate_random_32();
    let materials = derive_per_write_materials(master_key, &salt)?;

    chacha20_xor(
        materials.enc_key.as_array(),
        materials.nonce.as_array(),
        1,
        &mut framed.0,
    )?;

    let tag = compute_envelope_mac(
        materials.mac_key.as_array(),
        VAULT_VERSION,
        VAULT_ALGORITHM,
        &salt,
        framed.as_slice(),
    )?;

    Ok(VaultEnvelope {
        v: VAULT_VERSION,
        alg: VAULT_ALGORITHM.to_string(),
        salt: URL_SAFE_NO_PAD.encode(salt),
        ciphertext: URL_SAFE_NO_PAD.encode(framed.as_slice()),
        tag: URL_SAFE_NO_PAD.encode(tag),
    })
}

/// Verifies and decrypts `envelope` using `master_key`. Fail-closed on any metadata,
/// authentication, or padding anomaly.
pub(crate) fn open(
    master_key: &VaultKey,
    envelope: &VaultEnvelope,
) -> Result<VaultBuffer, VaultCryptoError> {
    if envelope.v != VAULT_VERSION || envelope.alg != VAULT_ALGORITHM {
        return Err(VaultCryptoError::InvalidEnvelope);
    }
    let salt_vec = URL_SAFE_NO_PAD
        .decode(&envelope.salt)
        .map_err(|_| VaultCryptoError::InvalidEnvelope)?;
    let salt: [u8; 32] = salt_vec
        .try_into()
        .map_err(|_| VaultCryptoError::InvalidEnvelope)?;

    let tag_vec = URL_SAFE_NO_PAD
        .decode(&envelope.tag)
        .map_err(|_| VaultCryptoError::InvalidEnvelope)?;
    let tag: [u8; 32] = tag_vec
        .try_into()
        .map_err(|_| VaultCryptoError::InvalidEnvelope)?;

    let ciphertext = URL_SAFE_NO_PAD
        .decode(&envelope.ciphertext)
        .map_err(|_| VaultCryptoError::InvalidEnvelope)?;
    if ciphertext.len() < 4
        || ciphertext.len() > MAX_VAULT_CIPHERTEXT_BYTES
        || !ciphertext.len().is_multiple_of(PADDING_BUCKET_BYTES)
    {
        return Err(VaultCryptoError::InvalidEnvelope);
    }

    let materials = derive_per_write_materials(master_key, &salt)?;
    let expected_tag = compute_envelope_mac(
        materials.mac_key.as_array(),
        envelope.v,
        &envelope.alg,
        &salt,
        &ciphertext,
    )?;
    if !ct_eq(&expected_tag, &tag) {
        return Err(VaultCryptoError::AuthenticationFailed);
    }

    let mut decrypted = VaultBuffer::new(ciphertext);
    chacha20_xor(
        materials.enc_key.as_array(),
        materials.nonce.as_array(),
        1,
        &mut decrypted.0,
    )?;

    unframe_and_verify_padding(decrypted.as_slice())
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]
mod tests {
    use super::*;

    fn decode_hex(hex: &str) -> Vec<u8> {
        let cleaned: String = hex.chars().filter(|c| !c.is_whitespace()).collect();
        assert!(cleaned.len().is_multiple_of(2));
        (0..cleaned.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&cleaned[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn rfc4231_hmac_sha256_test_vectors() {
        // Test Case 1
        assert_eq!(
            crate::hex_lower(hmac_sha256(&[0x0b; 20], b"Hi There")),
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
        );
        // Test Case 2
        assert_eq!(
            crate::hex_lower(hmac_sha256(b"Jefe", b"what do ya want for nothing?")),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        // Test Case 3
        assert_eq!(
            crate::hex_lower(hmac_sha256(&[0xaa; 20], &[0xdd; 50])),
            "773ea91e36800e46854db8ebd09181a72959098b3ef8c122d9635514ced565fe"
        );
        // Test Case 4
        let key4 = decode_hex("0102030405060708090a0b0c0d0e0f10111213141516171819");
        assert_eq!(
            crate::hex_lower(hmac_sha256(&key4, &[0xcd; 50])),
            "82558a389a443c0ea4cc819899f2083a85f0faa3e578f8077a2e3ff46729665b"
        );
        // Test Case 6 (key > 64 bytes)
        assert_eq!(
            crate::hex_lower(hmac_sha256(
                &[0xaa; 131],
                b"Test Using Larger Than Block-Size Key - Hash Key First"
            )),
            "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
        );
        // Test Case 7 (key > 64 bytes and data > 64 bytes)
        assert_eq!(
            crate::hex_lower(hmac_sha256(
                &[0xaa; 131],
                b"This is a test using a larger than block-size key and a larger than block-size data. The key needs to be hashed before being used by the HMAC algorithm."
            )),
            "9b09ffa71b942fcb27635fbcd5b0e944bfdc63644f0713938a7f51535c3a35e2"
        );
    }

    #[test]
    fn rfc5869_hkdf_sha256_test_vectors() {
        // Test Case 1
        let ikm = [0x0bu8; 22];
        let salt = decode_hex("000102030405060708090a0b0c");
        let info = decode_hex("f0f1f2f3f4f5f6f7f8f9");
        let prk = hkdf_sha256_extract(&salt, &ikm);
        assert_eq!(
            crate::hex_lower(prk),
            "077709362c2e32df0ddc3f0dc47bba6390b6c73bb50f9c3122ec844ad7c2b3e5"
        );
        let mut okm = [0u8; 42];
        hkdf_sha256_expand(&prk, &info, &mut okm).unwrap();
        assert_eq!(
            crate::hex_lower(okm),
            "3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf34007208d5b887185865"
        );

        // Test Case 3 (empty salt and empty info)
        let prk3 = hkdf_sha256_extract(&[], &ikm);
        assert_eq!(
            crate::hex_lower(prk3),
            "19ef24a32c717b167f33a91d6f648bdf96596776afdb6377ac434c1c293ccb04"
        );
        let mut okm3 = [0u8; 42];
        hkdf_sha256_expand(&prk3, &[], &mut okm3).unwrap();
        assert_eq!(
            crate::hex_lower(okm3),
            "8da4e775a563c18f715f802a063c5a31b8a11f5c5ee1879ec3454e5f3c738d2d9d201395faa4b61a96c8"
        );
    }

    #[test]
    fn rfc8439_chacha20_block_and_encryption_test_vectors() {
        // RFC 8439 §2.3.2
        let key: [u8; 32] =
            decode_hex("000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f")
                .try_into()
                .unwrap();
        let nonce: [u8; 12] = decode_hex("000000090000004a00000000").try_into().unwrap();
        let block = chacha20_block(&key, 1, &nonce);
        assert_eq!(
            crate::hex_lower(block),
            "10f1e7e4d13b5915500fdd1fa32071c4c7d1f4c733c068030422aa9ac3d46c4ed2826446079faa0914c2d705d98b02a2b5129cd1de164eb9cbd083e8a2503c4e"
        );

        // RFC 8439 §2.4.2 Sunscreen encryption vector
        let nonce2: [u8; 12] = decode_hex("000000000000004a00000000").try_into().unwrap();
        let mut msg = b"Ladies and Gentlemen of the class of '99: If I could offer you only one tip for the future, sunscreen would be it.".to_vec();
        chacha20_xor(&key, &nonce2, 1, &mut msg).unwrap();
        assert_eq!(
            crate::hex_lower(&msg),
            "6e2e359a2568f98041ba0728dd0d6981e97e7aec1d4360c20a27afccfd9fae0bf91b65c5524733ab8f593dabcd62b3571639d624e65152ab8f530c359f0861d807ca0dbf500d6a6156a38e088a22b65e52bc514d16ccf806818ce91ab77937365af90bbf74a35be6b40b8eedf2785e42874d"
        );
    }

    #[test]
    fn seal_open_round_trip_and_non_determinism() {
        let key = VaultKey::generate();
        for payload in [
            b"".as_slice(),
            b"{}".as_slice(),
            &vec![b'a'; PADDING_BUCKET_BYTES - 4],
            &vec![b'b'; PADDING_BUCKET_BYTES - 3],
            br#"{"recentFiles":["/vault-fixture/Confidential/merger-2026.pdf"]}"#.as_slice(),
        ] {
            let env1 = seal(&key, payload).unwrap();
            let env2 = seal(&key, payload).unwrap();
            assert_ne!(env1.salt, env2.salt);
            assert_ne!(env1.ciphertext, env2.ciphertext);
            assert_ne!(env1.tag, env2.tag);

            let ct1 = URL_SAFE_NO_PAD.decode(&env1.ciphertext).unwrap();
            assert!(ct1.len().is_multiple_of(PADDING_BUCKET_BYTES));

            let opened1 = open(&key, &env1).unwrap();
            let opened2 = open(&key, &env2).unwrap();
            assert_eq!(opened1.as_slice(), payload);
            assert_eq!(opened2.as_slice(), payload);
        }
    }

    #[test]
    fn open_fails_closed_on_tampering_or_wrong_key() {
        let key = VaultKey::generate();
        let wrong_key = VaultKey::generate();
        let env = seal(&key, br#"{"recentFiles":["/secret/doc.pdf"]}"#).unwrap();

        // Wrong key
        assert_eq!(
            open(&wrong_key, &env).err(),
            Some(VaultCryptoError::AuthenticationFailed)
        );

        // Tampered ciphertext bit
        let mut ct = URL_SAFE_NO_PAD.decode(&env.ciphertext).unwrap();
        ct[10] ^= 0x01;
        let mut tampered_ct = env.clone();
        tampered_ct.ciphertext = URL_SAFE_NO_PAD.encode(&ct);
        assert_eq!(
            open(&key, &tampered_ct).err(),
            Some(VaultCryptoError::AuthenticationFailed)
        );

        // Tampered tag bit
        let mut tag = URL_SAFE_NO_PAD.decode(&env.tag).unwrap();
        tag[0] ^= 0x80;
        let mut tampered_tag = env.clone();
        tampered_tag.tag = URL_SAFE_NO_PAD.encode(&tag);
        assert_eq!(
            open(&key, &tampered_tag).err(),
            Some(VaultCryptoError::AuthenticationFailed)
        );

        // Tampered salt bit
        let mut salt = URL_SAFE_NO_PAD.decode(&env.salt).unwrap();
        salt[31] ^= 0x04;
        let mut tampered_salt = env.clone();
        tampered_salt.salt = URL_SAFE_NO_PAD.encode(&salt);
        assert_eq!(
            open(&key, &tampered_salt).err(),
            Some(VaultCryptoError::AuthenticationFailed)
        );

        // Tampered version / algorithm
        let mut bad_ver = env.clone();
        bad_ver.v = 2;
        assert_eq!(
            open(&key, &bad_ver).err(),
            Some(VaultCryptoError::InvalidEnvelope)
        );

        let mut bad_alg = env.clone();
        bad_alg.alg = "none".to_string();
        assert_eq!(
            open(&key, &bad_alg).err(),
            Some(VaultCryptoError::InvalidEnvelope)
        );
    }

    #[test]
    fn unframe_rejects_nonzero_padding_and_bad_lengths() {
        let mut bad_pad = vec![0u8; PADDING_BUCKET_BYTES];
        bad_pad[3] = 2;
        bad_pad[4] = b'{';
        bad_pad[5] = b'}';
        bad_pad[PADDING_BUCKET_BYTES - 1] = 1;
        assert_eq!(
            unframe_and_verify_padding(&bad_pad).err(),
            Some(VaultCryptoError::InvalidPadding)
        );

        let mut over_len = vec![0u8; PADDING_BUCKET_BYTES];
        over_len[..4].copy_from_slice(&(PADDING_BUCKET_BYTES as u32).to_be_bytes());
        assert_eq!(
            unframe_and_verify_padding(&over_len).err(),
            Some(VaultCryptoError::InvalidPadding)
        );
    }
}
