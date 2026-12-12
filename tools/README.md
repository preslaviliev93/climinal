# tools

Third-party programs shipped next to `climinal.exe`. They are downloaded and checked here by
`scripts/fetch-tools.ps1` (pinned versions, SHA256-verified) and are **never committed**.
`build.rs` copies them beside the built exe (`target/<profile>/tools/`, the ConPTY files into
`target/<profile>/` itself).

| File | What | License |
|---|---|---|
| `busybox.exe` | [busybox-w32](https://frippery.org/busybox/), the "Linux shell" | GPLv2 |
| `busybox-w32-<release>.tgz` | Its source code, published with each release | GPLv2 |
| `conpty.dll`, `OpenConsole.exe` | Windows Terminal's console host, from Microsoft's [ConPTY NuGet package](https://www.nuget.org/packages/Microsoft.Windows.Console.ConPTY) (x64, Microsoft-signed) | MIT |

`climinal-profile.sh` is ours (committed): the Linux shell's startup file, run through `ENV`,
which sets the coloured prompt.
