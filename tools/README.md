# tools

Third-party programs shipped next to `climinal.exe`. They are downloaded and checked here by
`scripts/fetch-tools.ps1` (pinned versions, SHA256-verified) and are **never committed**.
`build.rs` copies them beside the built exe (`target/<profile>/tools/`).

| File | What | License |
|---|---|---|
| `busybox.exe` | [busybox-w32](https://frippery.org/busybox/), the "Linux shell" | GPLv2 |

`climinal-profile.sh` is ours (committed): the Linux shell's startup file, run through `ENV`,
which sets the coloured prompt.
