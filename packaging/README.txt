climinal {VERSION} (portable)
=============================

A lightweight terminal, SSH and Telnet client for 64-bit Windows.

Start
-----
Unzip the folder anywhere (a USB stick works) and run climinal.exe. Nothing needs installing.

Your data stays in this folder
------------------------------
Because climinal.portable sits next to climinal.exe, everything climinal saves goes into the
"data" folder beside it: settings, bookmarks, known hosts, the password vault and the logs.
Nothing is written to %APPDATA% or the registry. To move climinal to another PC, copy the whole
folder. To remove it, delete the folder.

The password vault is protected by your master password only, without Windows' per-user
encryption (DPAPI), so it still opens on another PC. Choose a strong master password.

Delete climinal.portable to use %APPDATA%\climinal instead, like the installed version.

What's in the folder
--------------------
climinal.exe                 the app
telnet.exe                   the "telnet" command for the Linux shell
conpty.dll, OpenConsole.exe  Windows Terminal's console host (Microsoft, MIT), used for local shells
tools\busybox.exe            the Linux shell (busybox-w32): ls, grep, sed, awk, vi and more
tools\climinal-profile.sh    the Linux shell's start-up file (sets the prompt)
climinal.portable            the marker that keeps all data in this folder
LICENSE.txt                  climinal's license (MIT)
THIRD-PARTY-LICENSES.txt     licenses of the fonts, icons and libraries inside climinal
tools\BUSYBOX-LICENSE.txt    busybox's license (GNU GPL v2) and where to get its source code
CONPTY-LICENSE.txt           the console host's license (MIT)

Help and source code: see the project page where you downloaded this zip.
