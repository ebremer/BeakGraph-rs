# TLS test credentials

Throwaway credentials for the `https:` tests (`crates/beakgraph/tests/https.rs`),
made once with OpenSSL; they protect nothing.

| File | What it is |
|---|---|
| `ca.pem` | A self-signed CA, `CN=BeakGraph test CA` (ECDSA P-256, to 2126). Its key was deleted after it signed the server's certificate, so it signs nothing more. |
| `server.pem` | The server's certificate, `CN=localhost`, for `localhost`, `127.0.0.1` and `::1`, signed by the CA. |
| `server.key` | The server's private key (PKCS#8, ECDSA P-256). |
