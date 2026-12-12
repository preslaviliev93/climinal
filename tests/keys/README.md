# Test keys

Throwaway keys for climinal's tests. They protect nothing: never add them to a real server.

| File | Made with | Passphrase |
|---|---|---|
| `ed25519`, `ed25519.pub` | `ssh-keygen -t ed25519` (OpenSSH format) | none |
| `ed25519_enc`, `ed25519_enc.pub` | `ssh-keygen -t ed25519` (OpenSSH format, bcrypt) | `hunter2` |
| `ecdsa_pkcs8_enc` | `ssh-keygen -t ecdsa -b 256 -m PKCS8` (no `.pub` on purpose) | `hunter2` |
| `rsa_pem_enc`, `rsa_pem_enc.pub` | `ssh-keygen -t rsa -b 2048 -m PEM` (PKCS#1, AES-128-CBC) | `hunter2` |
| `ed25519.ppk`, `ed25519_enc.ppk` | PuTTY format 3 (Argon2), from the [ssh-key](https://github.com/RustCrypto/SSH) crate's test examples (MIT/Apache-2.0) | none / `123` |
| `rsa_enc.ppk2` | PuTTY format 2, from the same examples | `123` |
