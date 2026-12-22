# Export container fixtures

Fictional data only. Used by the tests of `src/export_container.rs` and
`src/export_file.rs` and by the Kotlin smoke test.

| File | Written by | Password | Plaintext |
|---|---|---|---|
| `ios_scexport_v3.hex` | the iOS `AccountCrypto.encrypt` | `senha-fictícia-ção-日本` | `payload.json` |
| `ios_scbackup_v3_empty_password.hex` | the iOS `AccountCrypto.encrypt` | empty | `{"kind":"stackconnect.backup"}` |
| `scexport_v1.hex`, `scexport_v2.hex` | Node.js `crypto`, from the format description; opened with the iOS `AccountCrypto.decrypt` before being committed (iOS no longer writes these versions) | `fictional-password` | `payload.json` |

Each `.hex` file is the whole file in lowercase hexadecimal.
