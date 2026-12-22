<div align="center">

<img src="assets/icon/climinal-256.png" width="112" alt="climinal icon">

# climinal

**A lightweight terminal, SSH and Telnet client for Windows.**

Local shells, SSH, Telnet, split panes, saved connections and a remote file panel in one small,
fast app with a Liquid Glass look.

[![CI](https://github.com/preslaviliev93/climinal/actions/workflows/ci.yml/badge.svg)](https://github.com/preslaviliev93/climinal/actions/workflows/ci.yml)
[![Latest release](https://img.shields.io/github/v/release/preslaviliev93/climinal?color=2a7bff&label=release)](https://github.com/preslaviliev93/climinal/releases)
[![License: MIT](https://img.shields.io/badge/license-MIT-2a7bff)](LICENSE)
![Platform: Windows 10/11 x64](https://img.shields.io/badge/platform-Windows%2010%20%7C%2011%20x64-1650d8)
![Written in Rust](https://img.shields.io/badge/written%20in-Rust-00b3a8)

</div>

<p align="center">
  <img src="assets/screenshots/hero-dark.png" alt="climinal in the Aurora dark theme with three split panes and the bookmarks sidebar">
</p>

## Why climinal

Most people who look after servers from Windows end up juggling a terminal, an SSH client, a
file transfer tool and a text file full of host names. climinal puts the parts you use every day
into one window, and leaves the rest out.

- **One small app.** A single 13 MB executable that starts in about a quarter of a second and
  uses no CPU while idle. No runtime to install, no account, no telemetry.
- **Everything in tabs and panes.** PowerShell, cmd, Git Bash, WSL, a built-in Linux shell, SSH
  and Telnet side by side, split any way you like.
- **Your connections, organised.** A searchable bookmarks sidebar with folders and icons, and
  passwords kept in an encrypted vault instead of in plain text.
- **Files next to the shell.** An SFTP (or SCP) panel beside every SSH session that follows your
  `cd`, with drag-and-drop uploads and in-place editing of remote files.

## Features

### Terminal

- Fast, correct terminal emulation (powered by `alacritty_terminal`): 16, 256 and true colour,
  wide and emoji characters, mouse support for `htop`, `tmux` and `vim`, bracketed paste.
- Ships the console host from Windows Terminal, so local shells print large output as fast as
  Windows Terminal does (a 50 MB file in about half a second) while the window stays responsive.
- Tabs with drag-to-reorder and rename, and split panes in any direction with resizable
  dividers, zoom and keyboard navigation.
- **MultiExec**: type once into several panes, all tabs, or only the panes you tick.
- **MultiPaste**: paste one script into the sessions you choose, with optional Enter and delay.
- **Snippets**: saved commands in folders, with `{placeholders}` asked for when they run, into
  the focused pane or the panes you pick; import and export as a file.
- **Session logs**: plain text with timestamps and no escape sequences, per session or always
  for a bookmark, named after the session in a folder of your choice.
- **Command palette** (Ctrl+Shift+P): every action with its shortcut, every bookmark, shell,
  snippet and settings page, found by fuzzy typing and run with Enter.
- **Update check**, only if you say yes: once a day climinal asks GitHub where its latest
  release is and shows a mark when there is a newer one. Nothing else is sent.
- **Tab title and colour per bookmark**: a bookmark can name its tab and mark it with a colour.
- **Open again**: the same session once more, from a tab's menu or a pane's header.
- **Tray icon** (optional): a notification area icon whose menu opens any bookmark or a shell.
- **Drop to upload**: drag files from Explorer onto an SSH tab and they upload to its folder.
- **Copy with colours**: the selection as HTML for Word, Outlook or Teams, plain text alongside.
- Selection, copy on select, right-click paste, clickable links, configurable scrollback.
- Nine colour schemes (Solarized, Gruvbox, Dracula, Nord, One Dark, Tokyo Night and more), your
  own schemes from TOML (Alacritty theme files work as they are), any installed monospaced font.
- Glass themes that recolour the whole window: Aurora (the default), Sunset and Orchid, each in
  dark and light, plus plain graphite and warm-white glass and solid themes.

### Shells

- Detects PowerShell 7, Windows PowerShell, Command Prompt, Git Bash and every WSL distribution.
- A **built-in Linux shell** (busybox-w32) with about 200 Unix tools (`ls`, `grep`, `sed`, `awk`,
  `find`, `tar`, `vi`, `wget`) and a `telnet` command, with no WSL or Git Bash needed. The same
  tools can be made available inside PowerShell and cmd.
- **Open climinal here** in the Explorer menu of any folder or drive.

### SSH and Telnet

- SSH with password, keyboard-interactive and key login: the Windows OpenSSH agent, Pageant, and
  key files in OpenSSH, PEM, PKCS#8 or PuTTY `.ppk` format.
- Host key verification with SHA256 fingerprints and a clear warning when a key changes; reads
  and writes the OpenSSH `known_hosts` format.
- Keepalives, a visible "Disconnected" state and automatic reconnect that keeps the tab and its
  scrollback.
- **Persistent remote shells**: optionally run the session inside `tmux` or `screen` on the server
  and reattach to it after a dropped connection.
- **Port forwarding**: local, remote and SOCKS5 (`-L`, `-R`, `-D`) forwards per bookmark, started
  with the session and back after a reconnect, with a tunnel manager that shows their state and
  traffic and switches them on and off.
- **Jump hosts**: reach a server through one or more bastions (ProxyJump), each with its own login;
  the file panel goes through the same route.
- A key manager that lists, generates (Ed25519, RSA 4096), imports and exports SSH keys.
- Telnet for switches, routers and other devices, with automatic login at custom device prompts.

### Remote files

- A file panel beside every SSH session over SFTP, or SCP for servers without SFTP.
- Follows the shell's current folder, sortable columns, filter, hidden files.
- Upload by drag and drop from Explorer, download files and whole folders, with progress, speed,
  cancel and retry.
- Rename, delete, create, change permissions, and **edit remote files** in your own editor: every
  save is uploaded back.

### Bookmarks and sessions

- Bookmarks for SSH, Telnet and local shells in nested folders, with search as you type,
  drag and drop, and any of over 1,000 icons in your own colour (or your own image).
- Import from your OpenSSH `~/.ssh/config` (hosts, keys, forwards and ProxyJump), PuTTY saved
  sessions or a MobaXterm export.
- The whole workspace (tabs, split layouts, names) is restored at the next start.

<p align="center">
  <img src="assets/screenshots/editor.png" width="88%" alt="The bookmark editor open over the main window">
</p>

### Security

- Saved passwords and key passphrases live in an encrypted vault protected by a master password:
  Argon2id key derivation and AES-256-GCM inside XChaCha20-Poly1305. Installed copies add Windows
  DPAPI on top, so the file is useless on another account or PC; the portable version leaves that
  layer out so the vault can travel with it.
- Windows Hello (face, fingerprint or PIN) can unlock the vault once you turn it on: the vault's key
  is wrapped for this PC's Hello key, the master password keeps working and stays the recovery path.
- Secrets are never written to settings files or logs, and the vault locks itself after a period
  of inactivity and when Windows locks.
- Unencrypted Telnet sessions are clearly marked.

<p align="center">
  <img src="assets/screenshots/hero-light.png" width="88%" alt="climinal in the Aurora light theme">
</p>

## Install

climinal runs on 64-bit Windows 10 (version 1809 or newer) and Windows 11.

**Microsoft Store.** The easiest way: [get climinal from the Microsoft Store](https://apps.microsoft.com/detail/9P12P6Q73782).
The Store signs it and keeps it up to date. The Store version has no "Open climinal here" Explorer
entry and no portable mode.

Or download one of these from the [Releases](https://github.com/preslaviliev93/climinal/releases) page:

| Download | Best for |
|---|---|
| `climinal-X.Y.Z-setup.exe` | Most people. Installs for your user without administrator rights, adds a Start Menu entry and, if you want, a desktop shortcut and "Open climinal here". Newer versions upgrade in place. |
| `climinal-X.Y.Z-portable.zip` | USB sticks and locked-down PCs. Unzip anywhere and run; all settings stay in a `data` folder beside the exe. |

Each release lists the SHA256 of every download in `SHA256SUMS.txt`. Compare it with the output of
`Get-FileHash climinal-X.Y.Z-setup.exe` in PowerShell.

**SmartScreen.** Until releases are code-signed and have built up a download reputation, Windows
may say "Windows protected your PC" when you start the setup. Choose **More info**, then
**Run anyway**, after checking the file's hash. See the [code signing policy](#code-signing-policy).

**Scripted installs.** The setup supports unattended use:

```powershell
climinal-X.Y.Z-setup.exe /VERYSILENT                                   # for the current user
climinal-X.Y.Z-setup.exe /VERYSILENT /ALLUSERS                         # Program Files, needs admin
climinal-X.Y.Z-setup.exe /VERYSILENT /TASKS="desktopicon,contextmenu"  # with the extras
unins000.exe /VERYSILENT                    # uninstall, keeping settings and bookmarks
unins000.exe /VERYSILENT /REMOVEUSERDATA    # uninstall and remove them too
```

## Getting started

Start climinal and you get your default shell in the first tab. From there:

- Type `user@host` (or `telnet://host`) into **Quick connect** in the sidebar and press Enter.
- Right-click a tab and choose **Save as bookmark**, or press **+** in the sidebar.
- Open **Settings** from the `...` menu in the title bar, or with Ctrl+,.

### Keyboard shortcuts

| Action | Shortcut |
|---|---|
| New tab / close tab | Ctrl+Shift+T / Ctrl+Shift+W |
| Next / previous tab | Ctrl+Tab / Ctrl+Shift+Tab |
| Jump to tab 1 to 8, last tab | Ctrl+1 ... Ctrl+8, Ctrl+9 |
| Split right / split down | Ctrl+Shift+D / Ctrl+Shift+E |
| Move between panes | Alt+Arrow keys |
| Zoom the focused pane | Ctrl+Shift+Z |
| MultiExec on / off | Ctrl+Shift+I |
| MultiPaste | Ctrl+Shift+Alt+V |
| Snippets | Ctrl+Shift+S |
| Command palette | Ctrl+Shift+P |
| Copy / paste | Ctrl+Shift+C / Ctrl+Shift+V (Ctrl+C copies when text is selected) |
| Font size | Ctrl+= / Ctrl+- / Ctrl+0 |
| Bookmarks sidebar / file panel | Ctrl+Shift+B / Ctrl+Shift+F |
| Settings | Ctrl+, |

Every shortcut can be changed or turned off in the `[keybindings]` section of `settings.toml`.

### Command line

```text
climinal                              open the default shell (or the saved workspace)
climinal ssh://user@host[:port]       open an SSH session
climinal ssh://user@host -i <keyfile> try this key first
climinal telnet://host[:port]         open a Telnet session
climinal -b <bookmark>                open a saved bookmark by name
climinal -d <folder>                  start the shell in a folder
climinal -e <program> [args...]       run a program instead of the default shell
climinal --version | --help
```

## Configuration

Settings, bookmarks, known hosts, the vault and logs live in `%APPDATA%\climinal`, or in the
`data` folder beside the exe when running portable. Most options are in the Settings window;
everything is also plain TOML:

| File | Contents |
|---|---|
| `settings.toml` | All settings, with defaults for anything you leave out |
| `bookmarks.toml` | Saved connections and folders |
| `known_hosts` | Trusted SSH host keys (OpenSSH format) |
| `workspace.toml` | Open tabs and layouts, restored at start-up |
| `themes/*.toml`, `schemes/*.toml` | Your own UI themes and terminal colour schemes |
| `logs/` | Daily log files, kept for 7 days |

## Building from source

You need Windows 10 or 11 (x64), [Rust](https://rustup.rs) stable with the MSVC toolchain, and
the Visual Studio Build Tools ("Desktop development with C++").

```powershell
git clone https://github.com/preslaviliev93/climinal.git
cd climinal
powershell -ExecutionPolicy Bypass -File scripts\fetch-tools.ps1   # pinned, SHA256-checked busybox
cargo run --release
```

Other useful commands:

```powershell
cargo test                       # unit and integration tests
cargo clippy -- -D warnings      # lint; must be clean
cargo fmt                        # format
powershell -ExecutionPolicy Bypass -File scripts\package.ps1       # portable zip + setup.exe
```

Building the installer needs [Inno Setup](https://jrsoftware.org/isinfo.php) 6.6 or newer
(`winget install JRSoftware.InnoSetup`); `scripts\package.ps1 -ZipOnly` builds only the zip.

### How it is built

| Area | Crates |
|---|---|
| Window and UI | `eframe` / `egui` (OpenGL), `window-vibrancy` |
| Terminal | `alacritty_terminal`, `portable-pty`, Windows Terminal's ConPTY host |
| SSH and SFTP | `russh`, `russh-sftp`, with SCP and Telnet implemented in climinal |
| Vault | `argon2`, `aes-gcm`, `chacha20poly1305`, Windows DPAPI, Windows Hello |
| Async | `tokio`, on background threads so the UI never waits on the network |

## Project status

climinal 1.0 is the first stable release: the features above are implemented and in daily use.
Planned next: SSH port forwarding and jump hosts, serial connections, session logging, snippets and
an update check. See the [changelog](CHANGELOG.md) for what each release changed.

Bug reports and ideas are welcome in [Issues](https://github.com/preslaviliev93/climinal/issues).

## Code signing policy

Releases are not code-signed yet, so Windows SmartScreen asks you to confirm before the setup runs.
Check the download against `SHA256SUMS.txt` in the release. When signing is added, these rules apply:

- **What gets signed:** only files built from this repository by the
  [Release workflow](.github/workflows/release.yml) on GitHub Actions: `climinal.exe`,
  `telnet.exe`, the setup and its uninstaller. Each release is built from its version tag, and every
  signing request is approved by hand.
- **What is not signed by this project:** the bundled third-party programs, shipped as their
  authors publish them: [busybox-w32](https://frippery.org/busybox/) (GPL-2.0) and Windows
  Terminal's ConPTY, `OpenConsole.exe` and `conpty.dll` (MIT, published by Microsoft).
- **Committers and reviewers:** [preslaviliev93](https://github.com/preslaviliev93). Changes from
  anyone else arrive as pull requests and are reviewed before they are merged.
- **Approvers:** [preslaviliev93](https://github.com/preslaviliev93).

### Privacy policy

This program will not transfer any information to other networked systems unless
specifically requested by the user or the person installing or operating it. climinal has no
telemetry, analytics or update check. It connects only to the hosts you open sessions to, and opens
links only when you click them. Settings, bookmarks, logs and the encrypted password vault stay on
your PC (or beside the exe in the portable version).

## License

climinal is released under the [MIT License](LICENSE).

Releases also contain `THIRD-PARTY-LICENSES.txt` with the licenses of every library, font and icon
set compiled into climinal, and the built-in Linux shell, [busybox-w32](https://frippery.org/busybox/),
which is distributed under the GNU GPL version 2 with its source code available alongside each
release.
