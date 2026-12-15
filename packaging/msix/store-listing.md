# Microsoft Store listing (T9.8)

Text for Partner Center, kept here so each submission starts from the same words. Language: English
(United States).

## Properties

- **Category:** Developer tools, subcategory Networking; secondary category Utilities & tools
- **Personal information:** "Yes, my product uses personal information". climinal sends nothing to
  its authors, but it keeps sign-in details (user names, passwords, keys) in its vault and sends
  them to the servers the user connects to, and the Store counts credentials as personal
  information.
- **Privacy policy URL:** https://github.com/preslaviliev93/climinal#privacy-policy
- **Website:** https://github.com/preslaviliev93/climinal
- **Support contact info:** https://github.com/preslaviliev93/climinal/issues
- **Product declarations:** "install to alternate drives" stays checked. "Include this app's data
  in automatic backups to OneDrive" is unchecked: the data holds `bookmarks.toml` (host and user
  names, not encrypted) and a vault that DPAPI ties to this PC, so a restored copy couldn't be
  opened anyway. The app doesn't depend on non-Microsoft drivers or NT services, and accessibility
  is not tested, so those stay unchecked.
- **System requirements:** Keyboard minimum, Mouse recommended; nothing else.
- **Display mode:** none (Mixed Reality only).
- **Support info:** phone and address empty (they are shown publicly).

## Packages

Upload `climinal-X.Y.Z-store.msix`, unsigned (the Store signs it). Device families: Windows 10/11
Desktop only; "Let Microsoft decide… future device families" unchecked. The Arm notice is about
AArch32 and doesn't apply: x64 runs under emulation on Windows 11 on Arm.

## Submission options: restricted capability

`runFullTrust`:

> climinal is a classic Win32 desktop terminal emulator. It starts local shells (PowerShell, cmd,
> WSL and a bundled busybox-w32 Linux shell) through the Windows pseudo console, connects to
> SSH/SFTP and Telnet servers, and opens and saves files the user chooses. These need a full-trust
> desktop process. It collects no data and has no telemetry.

Publishing hold: publish as soon as it passes certification.

## Notes for certification (Additional Testing Information)

> No account or server is needed to test. On start climinal opens a local PowerShell tab; the "+"
> menu opens Command Prompt, WSL (if installed) and a built-in Linux shell (busybox). SSH/Telnet
> sessions need a server the tester chooses. The vault master password is set by the tester on
> first use. The app starts cmd, PowerShell and bash by design (it is a terminal), so it is not
> intended for Windows in S mode.

The last sentence answers the WACK "Blocked executables" result before a reviewer asks.

## Age rating (IARC questionnaire)

Category: Utility / productivity. Every content question: No. It has no user-to-user communication
of its own (it connects to servers the user names), no purchases, no ads, no location, and no
user-generated content shared with others. Expected result: 3+ / Everyone.

## Store listing

**Product name:** climinal

**Short description** (shown first; under 270 characters):

> A fast, lightweight terminal and SSH/SFTP/Telnet client for Windows. Tabs, split panes, a remote
> file panel and saved connections with an encrypted password vault.

**Description:**

> climinal is a native Windows terminal and remote-access client in one small app.
>
> Open local shells (PowerShell, Command Prompt, WSL and a built-in Linux shell based on busybox-w32)
> next to SSH and Telnet sessions, in tabs and split panes. The file panel browses the remote
> server over SFTP or SCP, and can follow the folder you `cd` into. Edit a remote file in your
> Windows editor and it is uploaded again when you save.
>
> Save connections as bookmarks in folders, import them from PuTTY, MobaXterm or your OpenSSH
> config, and keep their passwords in an encrypted vault: a master password (Argon2id), two layers of
> encryption (AES-256-GCM and XChaCha20-Poly1305) and Windows DPAPI. SSH keys work from files,
> ssh-agent and Pageant.
>
> It starts in a quarter of a second, uses little memory, and has no telemetry: climinal connects
> only to the servers you open.
>
> climinal is open source under the MIT license: https://github.com/preslaviliev93/climinal

**What's new in this version:**

> A fresh new look for climinal:
> - New glass themes: Aurora (the new default), Sunset and Orchid, each in dark and light, plus
>   refreshed graphite and warm-white glass themes.
> - Redesigned sidebar: one field both searches your bookmarks and connects to user@host.
> - Every dialog has the same clean glass look; the bookmark editor and settings window are rebuilt
>   and easier to use.
> - The interface now uses Windows' own font, Segoe UI Variable, with consistent text sizes
>   everywhere.
> - Better contrast: text stays readable in every theme, whatever is behind the window.

(1.1.0. Replace it with the new version's highlights on each update; 1.0.x said "First release in
the Microsoft Store.")

**Product features** (one per line):

- Local shells: PowerShell, Command Prompt, WSL and a built-in Linux shell
- SSH with keys, ssh-agent and Pageant; Telnet
- SFTP/SCP file panel that can follow the terminal's folder
- Edit remote files in your editor; saved changes are uploaded
- Tabs and split panes, with broadcast typing to several sessions
- Bookmarks in folders, imported from PuTTY, MobaXterm and OpenSSH
- Encrypted password vault with a master password
- Restores your tabs and panes on the next start
- Light and dark glass themes and terminal color schemes
- No telemetry, open source (MIT)

**Search terms** (7 at most): ssh client, sftp, terminal, telnet, ssh, scp, wsl. No other
products' names: Store policy forbids misleading keywords, and "putty/mobaxterm alternative" risks
a certification failure (naming them in the description is fine, the import is real).

**Developed by:** preslaviliev93

**Copyright and trademark info:** © 2026 preslaviliev93

**Screenshots** (Desktop, 1366×768 or larger, PNG): `assets/screenshots/hero-dark.png`,
`assets/screenshots/hero-light.png` and `assets/screenshots/editor.png`, in that order, all 1512×972,
taken from the v1.1.0 portable build with demo bookmarks only (example.com names and documentation
IP ranges, no real hosts or user names). No Store logos or trailers: the listing uses the package
icon.

## Pricing and availability

Free, all markets, public audience.

## Not in the Store version

- The "Open climinal here" Explorer entry (the setup adds it; a package would need a COM shell
  extension).
- Portable mode. A Store copy keeps its data in its own package folder, removed with the app.
