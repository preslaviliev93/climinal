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
- **Product declarations:** none apply. The app doesn't depend on non-Microsoft drivers or NT
  services.

## Submission options: restricted capability

`runFullTrust`:

> climinal is a classic Win32 desktop terminal emulator. It starts local shells (PowerShell, cmd,
> WSL and a bundled busybox-w32 Linux shell) through the Windows pseudo console, connects to
> SSH/SFTP and Telnet servers, and opens and saves files the user chooses. These need a full-trust
> desktop process. It collects no data and has no telemetry.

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

> First release in the Microsoft Store.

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

**Search terms** (7 at most): ssh client, sftp, terminal, telnet, mobaxterm alternative, putty
alternative, wsl

**Copyright and trademark info:** © 2026 preslaviliev93

**Screenshots** (1366×768 or larger, PNG): `assets/screenshots/hero-dark.png`,
`assets/screenshots/hero-light.png`, `assets/screenshots/editor.png`.

## Pricing and availability

Free, all markets, public audience.

## Not in the Store version

- The "Open climinal here" Explorer entry (the setup adds it; a package would need a COM shell
  extension).
- Portable mode. A Store copy keeps its data in its own package folder, removed with the app.
