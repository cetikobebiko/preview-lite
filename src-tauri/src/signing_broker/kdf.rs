//! RFC 7292 Appendix B.2 key derivation: the PKCS#12 MAC key (ID = 3).
//!
//! No maintained crate in the dependency graph implements it (design §20, G3 decision:
//! hand-written over `sha2` with known-answer tests). It is used only to derive the integrity
//! MAC key; PBES2 decryption uses PBKDF2 (`pbkdf2` crate).

use sha2::Digest;
use zeroize::Zeroizing;

/// Purpose byte `ID` of RFC 7292 B.3: 3 = MAC key.
pub(crate) const ID_MAC_KEY: u8 = 3;

/// Derives `out_len` bytes. `block` is the digest's block size `v` in bytes (64 for SHA-256,
/// 128 for SHA-384/512). `password_bmp` is the BMPString password with its terminator.
/// `iterations` is at least 1 (checked by the caller).
pub(crate) fn pkcs12_kdf<D: Digest>(
    block: usize,
    password_bmp: &[u8],
    salt: &[u8],
    id: u8,
    iterations: u32,
    out_len: usize,
) -> Zeroizing<Vec<u8>> {
    let diversifier = vec![id; block];
    let repeat = |input: &[u8]| -> Zeroizing<Vec<u8>> {
        if input.is_empty() {
            return Zeroizing::new(Vec::new());
        }
        let length = input.len().div_ceil(block).saturating_mul(block);
        Zeroizing::new(input.iter().copied().cycle().take(length).collect())
    };
    let mut i_buffer = repeat(salt);
    i_buffer.extend_from_slice(&repeat(password_bmp));

    let mut out = Zeroizing::new(Vec::with_capacity(out_len));
    loop {
        let mut hasher = D::new();
        hasher.update(&diversifier);
        hasher.update(&*i_buffer);
        let mut a = Zeroizing::new(hasher.finalize().to_vec());
        for _ in 1..iterations {
            a = Zeroizing::new(D::digest(&*a).to_vec());
        }
        let wanted = out_len.saturating_sub(out.len());
        out.extend(a.iter().take(wanted));
        if out.len() >= out_len {
            break;
        }
        // B = A repeated to v bytes; each v-byte block I_j = (I_j + B + 1) mod 2^(8v).
        let b: Zeroizing<Vec<u8>> = Zeroizing::new(a.iter().copied().cycle().take(block).collect());
        for chunk in i_buffer.chunks_mut(block) {
            let mut carry: u16 = 1;
            for (byte, addend) in chunk.iter_mut().rev().zip(b.iter().rev()) {
                let sum = u16::from(*byte)
                    .saturating_add(u16::from(*addend))
                    .saturating_add(carry);
                *byte = (sum & 0xff) as u8;
                carry = sum >> 8;
            }
        }
    }
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::*;
    use crate::signing_broker::secret::Password;

    fn hex(bytes: &[u8]) -> String {
        crate::hex_lower(bytes)
    }

    /// The known-answer check of this KDF is external: the OpenSSL-generated TEST ONLY `.p12`
    /// files only verify if the derived MAC key is right (`pkcs12::tests`, ASCII, unicode and
    /// empty passwords). These tests pin the structure: prefix property, iterations, purpose.
    #[test]
    fn structure_of_multi_block_output() {
        let password = Password::new("TEST-ONLY-pass".into());
        let salt = [0x11u8; 16];
        let short = pkcs12_kdf::<sha2::Sha256>(64, &password.bmp(), &salt, ID_MAC_KEY, 1, 32);
        assert_eq!(short.len(), 32);
        // A longer output starts with the shorter one and needs the I_j update loop.
        let long = pkcs12_kdf::<sha2::Sha256>(64, &password.bmp(), &salt, ID_MAC_KEY, 1, 80);
        assert_eq!(long.len(), 80);
        assert_eq!(&long[..32], &short[..]);
        // Iterations change the output; the purpose byte changes it too.
        let iterated = pkcs12_kdf::<sha2::Sha256>(64, &password.bmp(), &salt, ID_MAC_KEY, 2, 32);
        assert_ne!(hex(&iterated), hex(&short));
        let other_id = pkcs12_kdf::<sha2::Sha256>(64, &password.bmp(), &salt, 1, 1, 32);
        assert_ne!(hex(&other_id), hex(&short));
    }

    /// RFC 7292 B.2 with one iteration and one block is `H(D || S' || P')`; check it directly.
    #[test]
    fn first_block_matches_the_definition() {
        let password = Password::new("pw".into());
        let salt = [1u8, 2, 3];
        let bmp = password.bmp();
        let mut expected = sha2::Sha256::new();
        expected.update([ID_MAC_KEY; 64]);
        expected.update(salt.iter().copied().cycle().take(64).collect::<Vec<_>>());
        expected.update(bmp.iter().copied().cycle().take(64).collect::<Vec<_>>());
        let expected = expected.finalize();
        let derived = pkcs12_kdf::<sha2::Sha256>(64, &bmp, &salt, ID_MAC_KEY, 1, 32);
        assert_eq!(&derived[..], expected.as_slice());
    }
}
