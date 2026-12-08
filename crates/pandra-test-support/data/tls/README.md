# Test TLS certificates

A certificate authority and a server certificate for `TlsServer`, the in-process HTTPS server of the tests. They secure nothing: the CA's private key was discarded after signing, and the server key is committed on purpose.

| File | What | Valid until | SHA-256 |
|---|---|---|---|
| `ca.pem` | EC P-256, `CN=Pandra Test CA`, `basicConstraints=critical,CA:TRUE`, `keyUsage=critical,keyCertSign,cRLSign` | 2099-12-31 | `b2f7bca7e6619f2292bdeb27d4daa47b830affc85b32441333ab5073f5bf10e6` |
| `server.pem` | EC P-256, `CN=localhost`, `subjectAltName=DNS:localhost,IP:127.0.0.1`, `extendedKeyUsage=serverAuth`, signed by `ca.pem` | 2029-02-13 | `b482ab60bcfcc6169b0b32626b11762a77f87a58a32ba3daba6e619963e6eab3` |
| `server-key.pem` | the server's key, PKCS#8 | | `d03bf5a0fcb1eb8360741048451bee328319d063794d772833980efd27ba676d` |

The server certificate is valid for 825 days because macOS's SSL policy refuses a server certificate valid for longer, even under a custom anchor.

## Renewing

The server certificate expires on 2029-02-13. Since the CA key is gone, renewing means making all three files again (OpenSSL 3, run in this directory), then updating the dates and hashes above:

```sh
T=$(mktemp -d)
D=$(( ( $(date -d 2100-01-01 +%s) - $(date +%s) ) / 86400 ))  # days until 2100; on macOS: date -j -f %Y-%m-%d 2100-01-01 +%s
openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256 -out $T/ca-key.pem
openssl req -x509 -new -key $T/ca-key.pem -subj "/CN=Pandra Test CA" -days $D \
  -addext "basicConstraints=critical,CA:TRUE" -addext "keyUsage=critical,keyCertSign,cRLSign" -out ca.pem
openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256 -out server-key.pem
openssl req -new -key server-key.pem -subj "/CN=localhost" -out $T/server.csr
printf 'basicConstraints=CA:FALSE\nkeyUsage=critical,digitalSignature\nextendedKeyUsage=serverAuth\nsubjectAltName=DNS:localhost,IP:127.0.0.1\n' > $T/server.ext
openssl x509 -req -in $T/server.csr -CA ca.pem -CAkey $T/ca-key.pem -CAserial $T/ca.srl -CAcreateserial -days 825 -extfile $T/server.ext -out server.pem
openssl verify -CAfile ca.pem server.pem
rm -rf $T
```

On macOS, also check that the SSL policy accepts the server certificate: `security verify-cert -c server.pem -r ca.pem -p ssl -s localhost`.
