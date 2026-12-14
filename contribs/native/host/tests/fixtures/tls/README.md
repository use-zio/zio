# TEST-ONLY TLS fixtures

Nothing here is a secret and nothing here may be used outside the
contracts: the private keys are committed on purpose so the tests are
reproducible offline.

- `ca-cert.pem` / `ca-key.pem` — a local test CA (`CN=Zio Test CA`).
- `leaf-cert.pem` / `leaf-key.pem` — a leaf for `localhost` and
  `127.0.0.1` (100-year validity, PKCS#8 key), signed by that CA.
- `other-ca-cert.pem` — an UNRELATED CA, used as an untrusted root.

Regenerate with `openssl` (4.1.1):

```sh
openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048 -out ca-key.pem
openssl req -x509 -new -key ca-key.pem -sha256 -days 36500 -subj "/CN=Zio Test CA" \
  -addext "basicConstraints=critical,CA:TRUE" \
  -addext "keyUsage=critical,keyCertSign,cRLSign" -out ca-cert.pem
openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048 -out leaf-key.pem
openssl req -new -key leaf-key.pem -subj "/CN=localhost" -out leaf.csr
printf 'subjectAltName=DNS:localhost,IP:127.0.0.1\nbasicConstraints=CA:FALSE\nkeyUsage=digitalSignature,keyEncipherment\nextendedKeyUsage=serverAuth\n' > leaf.ext
openssl x509 -req -in leaf.csr -CA ca-cert.pem -CAkey ca-key.pem -CAcreateserial \
  -days 36500 -sha256 -extfile leaf.ext -out leaf-cert.pem
openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048 -out other-ca-key.pem
openssl req -x509 -new -key other-ca-key.pem -sha256 -days 36500 -subj "/CN=Zio Other Test CA" \
  -addext "basicConstraints=critical,CA:TRUE" \
  -addext "keyUsage=critical,keyCertSign,cRLSign" -out other-ca-cert.pem
rm leaf.csr leaf.ext ca-cert.srl other-ca-key.pem
```
