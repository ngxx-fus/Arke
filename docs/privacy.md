# Privacy policy

This is the privacy policy of Arke, the file explorer you install on your PC. It was last changed on
December 31, 2026.

**Arke has no accounts, ads or telemetry. What it knows about your files stays on your PC, and none of
it is sent to the author or anyone else.**

## What Arke keeps on your PC

| What | Where | How to control it |
|---|---|---|
| Settings, favorites, open tabs, workspaces, Shelf and tags | `%APPDATA%\Arke` | Change or remove them in Arke |
| Folders you visited, commands you ran and what you opened from search | `%APPDATA%\Arke` | Turn each off in Settings; the search history has a Clear history button |
| Search index, only with "Search this PC" on (it is off until you turn it on): names, folders, sizes and dates of files, never their contents | `%LOCALAPPDATA%\Arke` | Settings › Search: turn it off, or choose which drives, folders and network locations are left out |
| Thumbnails of pictures and other files you looked at | `%LOCALAPPDATA%\Arke` | "Clear cache" in Settings |
| A log of what Arke did, for finding bugs. It can contain paths and file names | `%LOCALAPPDATA%\Arke` | Two files of up to 512 KB each; the older one is replaced |
| Copies of files you open from a server or phone | `%TEMP%\Arke` | Delete them there |
| Passwords for SFTP, WebDAV and FTP locations, only when you tick "Remember" | Windows Credential Manager | Remove them there, or by removing Arke |

Tags are also stored with the tagged file itself, so on a shared folder other people can read them.
A portable copy keeps all of this in the `data` folder next to it, and on Linux it is in Arke's folders
under your home folder.

Searching inside files reads them while the search runs. Their text isn't kept.

The optional search service (Settings › Search › Live updates) reads the names and changes on NTFS
drives with administrator rights. It never reads the contents of files and answers only on your PC.

## When Arke uses the network

- **Updates.** Arke asks GitHub for a new version about once an hour, and downloads it from there. You
  can turn the check off in Settings › About and updates. GitHub sees your IP address and Arke's
  version, as described in [GitHub's privacy statement](https://docs.github.com/site-policy/privacy-policies/github-general-privacy-statement).
- **A mirror or proxy**, only if you enter one under Download route. Whoever runs it sees your IP
  address and the version you check for or download.
- **Your network locations.** Arke connects to the shares and the SFTP, WebDAV and FTP servers you
  use. With "Search this PC" on, it also lists the names on your network drives and the shares you
  opened recently, to index them. Turn that off with "Add network drives and recently opened shares
  automatically" in Settings › Search. The index stays on your PC.

Arke doesn't connect to anything else on its own.

## Problem reports

Nothing is reported automatically, not even a crash. "Report a problem" prepares a text you can read
first, with your account name, PC name, servers and, unless you choose otherwise, file and folder names
taken out. It leaves your PC only if you post or send it yourself. What you post on GitHub is public.
Mail to the address below is read by the author and used only to answer you and fix the problem.

## How long it is kept, and deleting it

What Arke stores stays until you clear it as above or remove Arke. Settings › About and updates ›
**Remove Arke from this PC** deletes both folders above, the saved passwords and the search service.
Tick "Keep my settings" to keep `%APPDATA%\Arke`. Tags stored with your files stay with them.

If you turn "Search this PC" off, Arke no longer uses or updates the index. The file stays in
`%LOCALAPPDATA%\Arke` until you delete it or remove Arke.

[What Arke changes on your system](system-changes.md) has the full list.

## Changes and contact

Changes to this policy are published on this page, and its history is public on GitHub.

Questions: [service@koimsurai.com](mailto:service@koimsurai.com) or
[GitHub issues](https://github.com/Koimsurai/Arke/issues).
