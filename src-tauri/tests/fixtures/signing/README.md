# TEST ONLY signing credentials (Prompt 11 G3)

Every key, certificate and PKCS#12 file in this directory is **TEST ONLY**. They were
generated once with OpenSSL 4.1 by `generate.sh` and are committed; they protect nothing and
must never be used outside the test suite. Every subject carries `O=TEST ONLY`.

| File | Contents | Password | Expected |
|---|---|---|---|
| `rsa.p12`, `p256.p12`, `p384.p12` | signer + intermediate + root, PBES2 AES-256-CBC, HMAC-SHA-256 MAC | `TEST-ONLY-pass` | accepted |
| `rsa-aes128.p12` | as `rsa.p12`, AES-128-CBC | `TEST-ONLY-pass` | accepted |
| `rsa-pbmac1.p12` | as `rsa.p12`, PBMAC1 (RFC 9579) MAC | `TEST-ONLY-pass` | accepted |
| `unicode.p12` | as `rsa.p12` | `TEST-ONLY-şifre-✓` | accepted |
| `empty-password.p12` | as `rsa.p12` | (empty) | accepted |
| `rsa-legacy.p12` | `-legacy`: 3DES key, RC2-40 certificates, HMAC-SHA-1 MAC | `TEST-ONLY-pass` | `SIGNATURE_PKCS12_LEGACY_UNSUPPORTED` |
| `rsa-nomac.p12` | no MAC | `TEST-ONLY-pass` | `SIGNATURE_PKCS12_INVALID` |
| `expired.p12` | validity 2020–2021 | `TEST-ONLY-pass` | `SIGNATURE_CERTIFICATE_NOT_VALID_NOW` |
| `not-yet-valid.p12` | validity 2060–2070 | `TEST-ONLY-pass` | `SIGNATURE_CERTIFICATE_NOT_VALID_NOW` |
| `certsign-only.p12` | KeyUsage keyCertSign only | `TEST-ONLY-pass` | `SIGNATURE_CERTIFICATE_KEY_USAGE` |
| `no-key-usage.p12` | no KeyUsage | `TEST-ONLY-pass` | accepted with a warning |
| `weak-rsa1024.p12` | RSA-1024 | `TEST-ONLY-pass` | `SIGNATURE_ALGORITHM_FORBIDDEN` |
| `key-without-matching-certificate.p12` | key + CA certificates only | `TEST-ONLY-pass` | `SIGNATURE_KEY_CERT_MISMATCH` |
| `certificates-only.p12` | certificates, no key | `TEST-ONLY-pass` | `SIGNATURE_KEY_NOT_AVAILABLE` |
| `TEST-ONLY-*.crt` | public certificates for `openssl cms -verify -CAfile` | — | — |

None of these files is part of the application bundle
(`signature_surface::test_only_signing_credentials_are_not_bundled_or_referenced`).
