#!/usr/bin/env bash
# TEST ONLY signing credentials (Prompt 11 G3). Never use these keys for anything else.
#
# Generated once with OpenSSL 4.1 and committed: the keys, salts and IVs are random, so a
# re-run produces different bytes (the tests only depend on the documented passwords,
# subjects and validity dates). Every certificate carries "TEST ONLY" in its subject.
#
#   OPENSSL=/opt/homebrew/bin/openssl tests/fixtures/signing/generate.sh
#
# Passwords (also in tests/signing_support/mod.rs):
#   TEST-ONLY-pass        every file unless noted
#   TEST-ONLY-şifre-✓     unicode.p12 (non-ASCII: BMPString MAC vs UTF-8 PBES2)
#   (empty)               empty-password.p12
set -euo pipefail

OPENSSL="${OPENSSL:-openssl}"
DIR="$(cd "$(dirname "$0")" && pwd)"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
cd "$WORK"

PASS="TEST-ONLY-pass"
UNICODE_PASS="TEST-ONLY-şifre-✓"

ext() {
  # $1 file, $2 basicConstraints, $3 keyUsage (empty = no extension)
  {
    echo "basicConstraints=critical,$2"
    echo "subjectKeyIdentifier=hash"
    echo "authorityKeyIdentifier=keyid"
    if [ -n "$3" ]; then echo "keyUsage=critical,$3"; fi
  } >"$1"
}

key_rsa() { "$OPENSSL" genpkey -quiet -algorithm RSA -pkeyopt "rsa_keygen_bits:$2" -out "$1"; }
key_ec() { "$OPENSSL" genpkey -quiet -algorithm EC -pkeyopt "ec_paramgen_curve:$2" -out "$1"; }

# issue <name> <subject CN> <issuer name> <not_before> <not_after> <basicConstraints> <keyUsage>
issue() {
  ext "$1.ext" "$6" "$7"
  "$OPENSSL" req -new -key "$1.key" -subj "/CN=$2/O=TEST ONLY/C=TR" -out "$1.csr"
  "$OPENSSL" x509 -req -in "$1.csr" -CA "$3.crt" -CAkey "$3.key" -set_serial "0x$(od -An -N8 -tx1 /dev/urandom | tr -d ' \n')" \
    -not_before "$4" -not_after "$5" -sha256 -extfile "$1.ext" -out "$1.crt"
}

key_rsa ca.key 2048
ext ca.ext "CA:TRUE" "keyCertSign,cRLSign"
"$OPENSSL" req -x509 -key ca.key -subj "/CN=TEST ONLY Root CA/O=TEST ONLY/C=TR" -sha256 \
  -not_before 20260101000000Z -not_after 20460101000000Z -extensions v3 \
  -config <(printf '[req]\ndistinguished_name=dn\n[dn]\n[v3]\nbasicConstraints=critical,CA:TRUE\nkeyUsage=critical,keyCertSign,cRLSign\nsubjectKeyIdentifier=hash\n') \
  -out ca.crt

key_rsa int.key 2048
issue int "TEST ONLY Intermediate CA" ca 20260101000000Z 20460101000000Z "CA:TRUE,pathlen:0" "keyCertSign,cRLSign"
cat int.crt ca.crt >chain.pem

SIGN_KU="digitalSignature,nonRepudiation"
key_rsa rsa.key 2048;        issue rsa "TEST ONLY Signer RSA" int 20260101000000Z 20460101000000Z "CA:FALSE" "$SIGN_KU"
key_ec p256.key P-256;       issue p256 "TEST ONLY Signer P-256" int 20260101000000Z 20460101000000Z "CA:FALSE" "$SIGN_KU"
key_ec p384.key P-384;       issue p384 "TEST ONLY Signer P-384" int 20260101000000Z 20460101000000Z "CA:FALSE" "$SIGN_KU"
key_rsa expired.key 2048;    issue expired "TEST ONLY Signer Expired" int 20200101000000Z 20210101000000Z "CA:FALSE" "$SIGN_KU"
key_rsa notyet.key 2048;     issue notyet "TEST ONLY Signer Not Yet Valid" int 20600101000000Z 20700101000000Z "CA:FALSE" "$SIGN_KU"
key_rsa certsign.key 2048;   issue certsign "TEST ONLY Signer CertSign Only" int 20260101000000Z 20460101000000Z "CA:FALSE" "keyCertSign"
key_rsa noku.key 2048;       issue noku "TEST ONLY Signer No KeyUsage" int 20260101000000Z 20460101000000Z "CA:FALSE" ""
key_rsa weak.key 1024;       issue weak "TEST ONLY Signer RSA-1024" int 20260101000000Z 20460101000000Z "CA:FALSE" "$SIGN_KU"

export_p12() {
  # export_p12 <out> <key> <cert> <password> [extra openssl args...]
  local out="$1" key="$2" cert="$3" pass="$4"
  shift 4
  "$OPENSSL" pkcs12 -export -inkey "$key" -in "$cert" -certfile chain.pem \
    -passout "pass:$pass" -name "TEST ONLY" "$@" -out "$DIR/$out"
}

# Modern OpenSSL defaults: PBES2 (PBKDF2-HMAC-SHA256, AES-256-CBC), HMAC-SHA256 MAC.
export_p12 rsa.p12 rsa.key rsa.crt "$PASS"
export_p12 p256.p12 p256.key p256.crt "$PASS"
export_p12 p384.p12 p384.key p384.crt "$PASS"
export_p12 rsa-pbmac1.p12 rsa.key rsa.crt "$PASS" -pbmac1_pbkdf2
export_p12 rsa-aes128.p12 rsa.key rsa.crt "$PASS" -keypbe AES-128-CBC -certpbe AES-128-CBC
export_p12 unicode.p12 rsa.key rsa.crt "$UNICODE_PASS"
export_p12 empty-password.p12 rsa.key rsa.crt ""
# Legacy: 3DES key bag, RC2-40 certificate bag, HMAC-SHA1 MAC (expected: refused).
export_p12 rsa-legacy.p12 rsa.key rsa.crt "$PASS" -legacy
export_p12 rsa-nomac.p12 rsa.key rsa.crt "$PASS" -nomac
export_p12 expired.p12 expired.key expired.crt "$PASS"
export_p12 not-yet-valid.p12 notyet.key notyet.crt "$PASS"
export_p12 certsign-only.p12 certsign.key certsign.crt "$PASS"
export_p12 no-key-usage.p12 noku.key noku.crt "$PASS"
export_p12 weak-rsa1024.p12 weak.key weak.crt "$PASS"
# A key with only CA certificates: no certificate matches the key.
"$OPENSSL" pkcs12 -export -inkey rsa.key -nocerts -certfile chain.pem -passout "pass:$PASS" \
  -out "$DIR/key-without-matching-certificate.p12"
# Certificates only, no key.
"$OPENSSL" pkcs12 -export -nokeys -in rsa.crt -certfile chain.pem -passout "pass:$PASS" \
  -out "$DIR/certificates-only.p12"

# Public certificates for external checks (openssl cms -verify -CAfile).
cp ca.crt "$DIR/TEST-ONLY-root-ca.crt"
cp int.crt "$DIR/TEST-ONLY-intermediate-ca.crt"
cp rsa.crt "$DIR/TEST-ONLY-signer-rsa.crt"
echo "TEST ONLY signing fixtures written to $DIR"
