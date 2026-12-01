//! Secret holders of the signing broker (design §2.7, §2.9).
//!
//! The PKCS#12 password, the PKCS#12 bytes and every decrypted buffer live in these types.
//! They zero their memory on drop, on success and on every error path alike. They are
//! deliberately **not** `Clone`, `Debug` or `Serialize`: a secret cannot be duplicated,
//! printed or written by accident (`tests::secret_types_are_not_clone_debug_or_serialize`).
//!
//! Known limit (recorded in design §2.9): memory pages are not locked (`mlock`), and copies
//! made before the value reaches the broker (the Tauri IPC JSON buffer) are outside its
//! control. The broker takes ownership immediately and keeps the value for one operation.

use zeroize::Zeroizing;

/// A PKCS#12 password. Owned by the broker for one operation and zeroed on drop.
pub struct Password(Zeroizing<String>);

impl Password {
    /// Takes ownership of `value`; its buffer is zeroed when the password is dropped.
    pub fn new(value: String) -> Self {
        Self(Zeroizing::new(value))
    }

    /// UTF-8 bytes: the PBKDF2 password of PBES2 and PBMAC1 (RFC 8018, RFC 9579).
    pub(crate) fn utf8(&self) -> &[u8] {
        self.0.as_bytes()
    }

    /// RFC 7292 Appendix B.1: big-endian UTF-16 followed by two zero bytes. Used only by the
    /// PKCS#12 MAC key derivation.
    pub(crate) fn bmp(&self) -> Zeroizing<Vec<u8>> {
        let mut out = Zeroizing::new(Vec::with_capacity(
            self.0.len().saturating_mul(2).saturating_add(2),
        ));
        for unit in self.0.encode_utf16() {
            out.extend_from_slice(&unit.to_be_bytes());
        }
        out.extend_from_slice(&[0, 0]);
        out
    }
}

/// Secret bytes: PKCS#12 file contents, decrypted bags, the PKCS#8 private key.
pub struct SecretBytes(Zeroizing<Vec<u8>>);

impl SecretBytes {
    pub fn new(bytes: Vec<u8>) -> Self {
        Self(Zeroizing::new(bytes))
    }

    pub(crate) fn from_zeroizing(bytes: Zeroizing<Vec<u8>>) -> Self {
        Self(bytes)
    }

    pub(crate) fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
pub(crate) mod tests {
    use super::*;
    use std::marker::PhantomData;

    // Autoref specialisation: `probe!(T, Trait)` is true only if `T: Trait`.
    pub(crate) struct Probe<T>(pub(crate) PhantomData<T>);
    macro_rules! implements {
        ($ty:ty, $trait:path) => {{
            #[allow(dead_code)]
            trait Yes {
                fn get(&self) -> bool {
                    true
                }
            }
            #[allow(dead_code)]
            trait No {
                fn get(&self) -> bool {
                    false
                }
            }
            impl<T: $trait> Yes for $crate::signing_broker::secret::tests::Probe<T> {}
            impl<T> No for &$crate::signing_broker::secret::tests::Probe<T> {}
            (&$crate::signing_broker::secret::tests::Probe::<$ty>(PhantomData)).get()
        }};
    }
    pub(crate) use implements;

    #[test]
    fn secret_types_are_not_clone_debug_or_serialize() {
        assert!(!implements!(Password, Clone));
        assert!(!implements!(Password, std::fmt::Debug));
        assert!(!implements!(Password, serde::Serialize));
        assert!(!implements!(SecretBytes, Clone));
        assert!(!implements!(SecretBytes, std::fmt::Debug));
        assert!(!implements!(SecretBytes, serde::Serialize));
        // The probe itself works.
        assert!(implements!(String, Clone));
    }

    #[test]
    fn bmp_password_is_big_endian_utf16_with_terminator() {
        assert_eq!(&*Password::new(String::new()).bmp(), &[0, 0]);
        assert_eq!(
            &*Password::new("ab".into()).bmp(),
            &[0, b'a', 0, b'b', 0, 0]
        );
        // ş = U+015F, ✓ = U+2713
        assert_eq!(
            &*Password::new("ş✓".into()).bmp(),
            &[0x01, 0x5f, 0x27, 0x13, 0, 0]
        );
        assert_eq!(Password::new("ş".into()).utf8(), "ş".as_bytes());
    }
}
