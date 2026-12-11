# WSL Pilot

<p align="center">
  <img src="assets/logo/logo.png" width="128" height="128" alt="WSL Pilot logo" />
</p>

WSL Pilot manages Windows Subsystem for Linux distributions from a native Windows GUI and CLI. View instance state, configure keepalive and Windows login startup per distribution, and open a terminal, VS Code, or Explorer from the same card.

WSL Pilot is a fork of [WSL Dashboard by owu](https://github.com/owu/wsl-dashboard). The Pilot icon keeps the upstream penguin and four-pane window and adds a flight helmet and goggles.

---

<p align="left">
  <a href="https://www.rust-lang.org" target="_blank"><img src="https://img.shields.io/badge/rust-v1.95+-orange.svg" alt="Rust" /></a>
  <a href="https://slint.dev" target="_blank"><img src="https://img.shields.io/badge/UI-Slint-blue.svg" alt="Slint" /></a>
  <a href="https://tokio.rs" target="_blank"><img src="https://img.shields.io/badge/Async-Tokio-000000.svg" alt="Tokio" /></a>
  <a href="https://github.com/microsoft/windows-rs" target="_blank"><img src="https://img.shields.io/badge/OS-Windows-0078D6.svg" alt="Windows" /></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-GPL--3.0-blue.svg" alt="License" /></a>
</p>

README I18N :  English | [简体中文](./manual/README_zh_CN.md) | [繁體中文](./manual/README_zh_TW.md) | [हिन्दी](./manual/README_hi.md) | [Español](./manual/README_es.md) | [Français](./manual/README_fr.md) | [العربية](./manual/README_ar.md) | [বাংলা](./manual/README_bn.md) | [Português](./manual/README_pt.md) | [Русский](./manual/README_ru.md) | [اردو](./manual/README_ur.md) | [Bahasa Indonesia](./manual/README_id.md) | [Deutsch](./manual/README_de.md) | [日本語](./manual/README_ja.md) | [Türkçe](./manual/README_tr.md) | [한국어](./manual/README_ko.md) | [Italiano](./manual/README_it.md) | [Nederlands](./manual/README_nl.md) | [Svenska](./manual/README_sv.md) | [Čeština](./manual/README_cs.md) | [Ελληνικά](./manual/README_el.md) | [Magyar](./manual/README_hu.md) | [עברית](./manual/README_he.md) | [Norsk](./manual/README_no.md) | [Dansk](./manual/README_da.md) | [Suomi](./manual/README_fi.md) | [Slovenčina](./manual/README_sk.md) | [Slovenščina](./manual/README_sl.md) | [Íslenska](./manual/README_is.md) | [Tiếng Việt](./manual/README_vi.md) | [తెలుగు](./manual/README_te.md) | [Basa Jawa](./manual/README_jv.md) | [ภาษาไทย](./manual/README_th.md) | [தமிழ்](./manual/README_ta.md) | [Filipino](./manual/README_fil.md) | [ਪੰਜਾਬੀ](./manual/README_pa.md) | [Bahasa Melayu](./manual/README_ms.md) | [Polski](./manual/README_pl.md) | [Українська](./manual/README_uk.md) | [فارسی](./manual/README_fa.md) | [ಕನ್ನಡ](./manual/README_kn.md) | [मराठी](./manual/README_mr.md) | [Hausa](./manual/README_ha.md) | [မြန်မာ](./manual/README_my.md) | [Oʻzbek](./manual/README_uz.md) | [Azərbaycan](./manual/README_az.md) | [Cebuano](./manual/README_ceb.md) | [മലയാളം](./manual/README_ml.md) | [سنڌي](./manual/README_sd.md) | [አማርኛ](./manual/README_am.md)

---

## 📑 Table of Contents
[🌍 Language Support](#-language-support) | [🚀 Key Features & Usage](#-key-features--usage) | [🖼️ Screenshots](#️-screenshots) | [📦 Installation](#-installation) | [Community and upstream](#community-and-upstream) | [📄 License](#-license)

---

### Required disks before a Pilot-managed start

For a disk already attached bare, open **Mount Disk**, check **Required at start** on its
card, confirm the current disk label and choose its filesystem. Pilot stores the GPT
partition identity plus the filesystem UUID and type as a shared requirement in
the current profile's `startup-physical.toml`. All Pilot-managed WSL 2 starts wait
for the verified attachment; WSL 1 does not use the shared policy. Previously recorded
mounts are not automatically required. Clear the checkbox to remove the requirement
without detaching the disk. Pilot does not grant elevation or install a privileged task
when changing this setting. On machines that need an administrative pre-attach, run the
mount-only helper below for the same Windows user login session.

The CLI uses the same saved disk records and startup rule as the GUI. Use
`disk discover-physical INDEX --json` to inspect the partitions of a bare disk already
attached to WSL. `disk remember-physical INDEX --json` saves that attachment in disk
history. Use the returned record ID and the exact partition identity for `disk required set`.

```powershell
wsl-pilot disk remembered --json
wsl-pilot disk required list --json
wsl-pilot disk required set RECORD-ID PARTUUID UUID FSTYPE --json
wsl-pilot disk required verify RECORD-ID --json
wsl-pilot disk required clear RECORD-ID --json
```

`verify` without a record ID checks all requirements. It reads the current attachment
and filesystem identity without attaching or detaching a disk. Read `ready` and each
rule's `status` in its JSON output. A completed check can report a missing disk or an
identity mismatch. Clearing a requirement changes the next startup check and leaves
the current attachment in use.
Live disk queries can start the WSL system distribution to read mount or block
inventory. `required list` and verification of an empty rule set only read the profile.

Create `startup-mounts.toml` in the same Windows profile directory as
`instances.toml` (normally `%USERPROFILE%\.wsl-pilot`, or the existing
`%USERPROFILE%\.wsldashboard` profile). Mark only disks that are required.
For example, a data VHD that WSL Pilot should try to mount if missing:

```toml
[[mount]]
distro = "Arch"
name = "data"                   # exact mount point: /mnt/wsl/data
uuid = "12345678-1234-1234-1234-123456789abc"  # replace with the actual filesystem UUID
vhd = 'D:\Data\arch-data.vhdx'   # an absolute data-disk path, not a distro root VHD
partition = 1                   # omit for a whole-disk filesystem
filesystem = "ext4"             # omit to use WSL's default
```

For a GPT physical disk, bind the policy to the stable partition GUID and use the
filesystem UUID already configured in the distro's `/etc/fstab`:

```toml
[[mount]]
distro = "Arch"
name = "home-disk"                                        # descriptive, not a mount path
physical_partuuid = "fedcba98-7654-4321-8765-abcdef012345" # replace with actual GPT PARTUUID
uuid = "12345678-1234-1234-1234-123456789abc"               # filesystem UUID, not PARTUUID
filesystem = "btrfs"
```

Do not specify `vhd` or `partition` in a physical entry. Pilot verifies the partition
GUID, filesystem UUID and type in the WSL system distribution without starting the target
distro. If not attached, it looks up the physical disk by GPT GUID on Windows, rejects
ambiguous disks and Windows boot/system, clustered or mounted disks, and requests
`--bare` only. It verifies identity again afterwards. The distro still mounts its own
subvolume at `/home` according to its own configuration. Pilot will not detach or remount
a different filesystem. Physical device attachment is shared across WSL 2.

Pilot does not request elevation or alter the Windows login task's least-privilege
setting. If the disk is already attached from an authorized administrator session or
a separately approved mount-only startup mechanism, ordinary Pilot startup can verify it.
For a mount-only administrative setup, run
`wsl-pilot disk ensure-physical PARTUUID UUID FSTYPE` with exact identifiers before
requesting the normal Pilot start. It uses the same verification and bare attach with
the caller's existing permissions. It reads no startup-mounts configuration, does not
start a user distro or the Pilot daemon, and does not register a login task. Continue
to the normal Pilot start only after the foreground command reports success.
Otherwise bare attachment can succeed only if the Pilot process already has Windows
permission to attach the disk. A denied attachment blocks startup unless an immediate
recheck proves the exact disk was attached concurrently. After the disk becomes
available, a new explicit Pilot start immediately rechecks the policy; no timer
or approval prompt is needed for that check.

Without either `vhd` or `physical_partuuid`, the entry checks an externally managed
mount at `/mnt/wsl/<name>`; omit `partition` and `filesystem` in that case.
VHD and external mounts use `findmnt` to verify the actual mount and its filesystem
UUID. A new VHD mount is checked again after the mount command. A missing required
disk, a mismatch, a failed probe or timeout prevents startup; an already matching
filesystem is left alone. The checks apply to GUI/CLI starts, login startup and
keepalive recovery. Existing running distros are not forcibly stopped. Windows shortcuts
and direct `wsl.exe -d Arch` do not go through Pilot. Unconfigured distros behave as before.

## 🌍 Language Support

English, Simplified Chinese, Traditional Chinese, Hindi, Spanish, French, Arabic, Bengali, Portuguese, Russian, Urdu, Indonesian, German, Japanese, Turkish, Korean, Italian, Dutch, Swedish, Czech, Greek, Hungarian, Hebrew, Norwegian, Danish, Finnish, Slovak, Slovenian, Icelandic, Vietnamese, Telugu, Javanese, Thai, Tamil, Filipino, Punjabi, Malay, Polish, Ukrainian, Persian, Kannada, Marathi, Hausa, Burmese, Uzbek, Azerbaijani, Cebuano, Malayalam, Sindhi, Amharic

<p align="left">
  <img src="assets/flags/us.svg" width="32" title="English" alt="English" />
  <img src="assets/flags/cn.svg" width="32" title="Simplified Chinese" alt="Simplified Chinese" />
  <img src="assets/flags/tw.svg" width="32" title="Traditional Chinese" alt="Traditional Chinese" />
  <img src="assets/flags/in.svg" width="32" title="Hindi" alt="Hindi" />
  <img src="assets/flags/es.svg" width="32" title="Spanish" alt="Spanish" />
  <img src="assets/flags/fr.svg" width="32" title="French" alt="French" />
  <img src="assets/flags/sa.svg" width="32" title="Arabic" alt="Arabic" />
  <img src="assets/flags/bd.svg" width="32" title="Bengali" alt="Bengali" />
  <img src="assets/flags/pt.svg" width="32" title="Portuguese" alt="Portuguese" />
  <img src="assets/flags/ru.svg" width="32" title="Russian" alt="Russian" />
  <img src="assets/flags/pk.svg" width="32" title="Urdu" alt="Urdu" />
  <img src="assets/flags/id.svg" width="32" title="Indonesian" alt="Indonesian" />
  <img src="assets/flags/de.svg" width="32" title="German" alt="German" />
  <img src="assets/flags/jp.svg" width="32" title="Japanese" alt="Japanese" />
  <img src="assets/flags/tr.svg" width="32" title="Turkish" alt="Turkish" />
  <img src="assets/flags/kr.svg" width="32" title="Korean" alt="Korean" />
  <img src="assets/flags/it.svg" width="32" title="Italian" alt="Italian" />
  <img src="assets/flags/nl.svg" width="32" title="Dutch" alt="Dutch" />
  <img src="assets/flags/se.svg" width="32" title="Swedish" alt="Swedish" />
  <img src="assets/flags/cz.svg" width="32" title="Czech" alt="Czech" />
  <img src="assets/flags/gr.svg" width="32" title="Greek" alt="Greek" />
  <img src="assets/flags/hu.svg" width="32" title="Hungarian" alt="Hungarian" />
  <img src="assets/flags/il.svg" width="32" title="Hebrew" alt="Hebrew" />
  <img src="assets/flags/no.svg" width="32" title="Norwegian" alt="Norwegian" />
  <img src="assets/flags/dk.svg" width="32" title="Danish" alt="Danish" />
  <img src="assets/flags/fi.svg" width="32" title="Finnish" alt="Finnish" />
  <img src="assets/flags/sk.svg" width="32" title="Slovak" alt="Slovak" />
  <img src="assets/flags/si.svg" width="32" title="Slovenian" alt="Slovenian" />
  <img src="assets/flags/is.svg" width="32" title="Icelandic" alt="Icelandic" />
  <img src="assets/flags/vn.svg" width="32" title="Vietnamese" alt="Vietnamese" />
  <img src="assets/flags/in.svg" width="32" title="Telugu" alt="Telugu" />
  <img src="assets/flags/id.svg" width="32" title="Javanese" alt="Javanese" />
  <img src="assets/flags/th.svg" width="32" title="Thai" alt="Thai" />
  <img src="assets/flags/in.svg" width="32" title="Tamil" alt="Tamil" />
  <img src="assets/flags/ph.svg" width="32" title="Filipino" alt="Filipino" />
  <img src="assets/flags/pk.svg" width="32" title="Punjabi" alt="Punjabi" />
  <img src="assets/flags/my.svg" width="32" title="Malay" alt="Malay" />
  <img src="assets/flags/pl.svg" width="32" title="Polish" alt="Polish" />
  <img src="assets/flags/ua.svg" width="32" title="Ukrainian" alt="Ukrainian" />
  <img src="assets/flags/ir.svg" width="32" title="Persian" alt="Persian" />
  <img src="assets/flags/in.svg" width="32" title="Kannada" alt="Kannada" />
  <img src="assets/flags/in.svg" width="32" title="Marathi" alt="Marathi" />
  <img src="assets/flags/ng.svg" width="32" title="Hausa" alt="Hausa" />
  <img src="assets/flags/mm.svg" width="32" title="Burmese" alt="Burmese" />
  <img src="assets/flags/uz.svg" width="32" title="Uzbek" alt="Uzbek" />
  <img src="assets/flags/az.svg" width="32" title="Azerbaijani" alt="Azerbaijani" />
  <img src="assets/flags/ph.svg" width="32" title="Cebuano" alt="Cebuano" />
  <img src="assets/flags/in.svg" width="32" title="Malayalam" alt="Malayalam" />
  <img src="assets/flags/pk.svg" width="32" title="Sindhi" alt="Sindhi" />
  <img src="assets/flags/et.svg" width="32" title="Amharic" alt="Amharic" />
</p>

## 🚀 Key Features & Usage

- **Modern Native UI**: Intuitive GUI with Dark/Light mode support, smooth animations, and high-performance rendering powered by **Skia**.
- **System Tray Integration**: Full support for system tray minimizing, double-click to toggle, and a functional right-click menu.
- **Intelligent Startup**: Configure the dashboard to start with Windows, minimize to tray (silent mode with `/silent`), and auto-shutdown distributions on exit.
- **Task Scheduler**: Flexible task scheduler management, supporting automatic execution of scripts and commands in WSL instances at specified times or intervals for automated operations.
- **Comprehensive Instance Control**: One-click Start, Stop, Terminate, and Unregister. Real-time status monitoring and detailed insights into disk usage and file locations.
- **Distro Management**: Set as default, migration (Move VHDX to other drives), and export/clone to `.tar` or `.tar.gz` archives.
- **Disk Mount**: Directly mount and manage WSL instance VHDX virtual disks, supporting mount, unmount, and disk management operations, making it easy to transfer files between the host and WSL.
- **Quick Integration**: Instant launch into Terminal, VS Code, or File Explorer with customizable working directories and startup script hooks.
- **Distro Installation**: Install Linux distributions via Microsoft Store, GitHub, local files (RootFS/VHDX), or Online Mirrors (with auto speed-test to pick the fastest mirror and built-in RootFS download helper).
- **Global Safety**: Mutex locks for safe concurrent migration/backup operations and automatic Appx cleanup on removal.
- **Ultra-Low Memory Footprint**: Highly optimized for efficiency. Silent startup (system tray) uses only **~12MB** RAM, while windowed mode uses **~20MB**.
- **Advanced Networking**: Seamless port forwarding management (with automatic firewall rule creation) and global HTTP proxy configuration for unified connectivity.
- **USB Device Management**: Full integration with `usbipd-win` for effortless binding, attaching, and managing of local USB devices across your WSL instances directly from the dashboard UI.
- **Configuration & Logs**: Manage the default install directory, log directory and level, UI language, dark mode, update-check frequency, autostart and close behavior, plus sidebar visibility, all from one Settings view.
- **Distro Keepalive**: Pilot attaches one session to a running distro. An enabled distro that is stopped waits until it is started.
- **Global Shortcuts**: Define global hotkeys to show/hide the main window or open a chosen distro's terminal instantly.


## 🖼️ Screenshots
<p align="center">
  <img src="assets/screenshot/home.png" width="48%" />
  <img src="assets/screenshot/home-dark.png" width="48%" />
</p>

These screenshots show the upstream WSL Dashboard layout.

## 📦 Installation

Download the Windows x64 installer `WSLPilot.<version>.Setup.x64.exe` from [WSL Pilot Releases](https://github.com/BryanHeBY/wsl-pilot/releases). New installations default to `C:\Program Files\WSL Pilot`. An upgrade moves an installation named `WSL Dashboard` to the sibling `WSL Pilot` directory. Setup updates existing Pilot login task and GUI startup executable paths. Custom install directories with other names remain in use. Existing profiles keep their configuration directory. New profiles use `%USERPROFILE%\.wsl-pilot`.

To build from source on Windows, use Rust 1.95 or newer and the MSVC toolchain. Inno Setup 6 is required to build the installer.

```powershell
git clone https://github.com/BryanHeBY/wsl-pilot.git
cd wsl-pilot
cargo build --locked --release --bins
.\build\setup\build.ps1 -Arch x64 -Hash
```

On Windows, `wsl-pilot-gui.exe` opens the dashboard and `wsl-pilot.exe` is the console
client. The installer replaces the old shortcuts and redirects the existing Pilot
login task to `wsl-pilot-gui.exe`. Existing instance login preferences continue
to use their original scheduled trigger after upgrade.

Each distro card shows Windows state, keepalive activity and the Windows login
startup setting. Enabling login startup also enables keepalive that time. The
switches are independent after that. Turning off keepalive releases Pilot's
session. Pilot waits for the next start after you stop a distro.

```powershell
wsl-pilot status Arch --json
wsl-pilot watch Arch
wsl-pilot keepalive Arch enable
wsl-pilot login-startup Arch status
wsl-pilot start Arch
wsl-pilot stop Arch
wsl-pilot list --json
wsl-pilot restart Arch
wsl-pilot compact Arch
wsl-pilot disk list --json
wsl-pilot disk mount vhd 'D:\WSL Data\scratch.vhdx' --bare
wsl-pilot disk unmount vhd 'D:\WSL Data\scratch.vhdx'
```

With the background process unavailable, `status` reads Windows and saved
preferences without launching the daemon. `daemon login-task` manages the
Windows task for the background process. Use `login-startup DISTRO enable`
or `disable` to control an individual distro's login behavior.

`restart DISTRO` runs one daemon-managed stop/start of the named distro. It
checks required startup mounts before stopping a running distro and again before
starting. It does not shut down other distributions or change keepalive or login
preferences. If Windows confirms the distro is stopped, it performs a guarded
start. An unknown state is not restarted.

`compact DISTRO` requires a stopped WSL 2 distribution. It compacts the
registered VHDX offline; it does not stop the distro, compact physical partitions,
or move data from the guest. In text mode this command reports Windows's measured
percentage to stderr when available. Otherwise it reports indeterminate
progress. Only native success means complete. `--json` keeps a single final
response; `watch DISTRO --json` streams status including available
`compact_percent` and `compact_failed`.

`disk list` gives Windows physical-disk inventory. Use `disk remembered --json`
to inspect saved disks and their observed WSL attachment state. `disk restore RECORD-ID`
uses the saved mount parameters for one record. `disk remove RECORD-ID` removes a
specific saved record without detaching it. Clear any startup requirement on the
record first. An attachment state of `unknown` means Pilot could not verify it.
Mount and unmount operate on explicit `physical INDEX` or `vhd PATH` targets
and use the Windows account's current privileges. Run from an elevated terminal
when WSL requires it. Physical indices can change: check the listed disk
identity first. A physical disk attachment is shared across WSL 2, not scoped
to one distro. `--bare` attaches without mounting and cannot be combined
with `--name`, `--partition`, `--type` or `--options`. WSL accepts only
filesystem-specific mount options (not generic `ro`/`rw`). The CLI never
falls back to a global unmount or WSL shutdown, and manual disk operations
do not write `startup-mounts.toml`.

`distro list`, `distro show DISTRO` and `distro set-default DISTRO` work with
registered distributions. `distro install NAME` uses the WSL catalog and keeps
the new instance stopped. `distro import` takes a tar archive or VHDX and a new
distribution name and installation directory. `distro export DISTRO FILE --vhd`
takes a read-only copy of a stopped WSL 2 distro's VHDX into a new file, and
`distro clone SOURCE NEW-NAME INSTALL-DIR` uses the stopped WSL 2 source image.
Native WSL tar export can terminate the source, so Pilot exposes the guarded
VHDX export. `distro move` takes a new or empty local destination and requires a
stopped WSL 2 distro. `distro unregister DISTRO --yes` permanently removes that one
distribution. `shutdown --yes` explicitly stops the WSL environment.

`distro settings DISTRO show` reads Pilot's saved instance settings. `set FILE` applies
a partial TOML update with `terminal-dir`, `vscode-dir`, `distro-notes`, `startup-script`
or `terminal-proxy`. Use `keepalive` and `login-startup` for the lifecycle preferences.
`distro config DISTRO show --start` reads `/etc/wsl.conf`, and `set FILE --start`
writes it for the next normal start. `--start` authorizes a Pilot-managed start if the
guest is stopped. Saving leaves a running guest in place.

The console client uses the same settings and Windows integrations as the GUI.

- `network interfaces` lists host interfaces. `network ports list` shows saved rules
  and active Windows listeners. `ports add` saves a rule, `ports apply` takes an explicit
  destination IPv4 address, and `ports remove` removes the selected rule and its listener.
  `network proxy set` and `network proxy clear` edit Pilot's saved proxy preference.
- `usb list`, `bind`, `unbind`, `attach` and `detach` use the GUI's `usbipd-win` integration.
  Attach names a running distro. `usb config list` and `usb config set` manage Pilot's saved
  boot-attach, auto-attach and force-bind preferences.
- `scheduler list`, `validate`, `create`, `update`, `enable`, `disable`, `run` and `delete`
  manage Pilot's scheduled tasks.
- `update check` checks the configured update channel or an explicit `stable` or `beta`.
  `update download` downloads the installer for manual execution.
- `shortcut set toggle-window Ctrl+Alt+W` saves a toggle shortcut. `terminal:DISTRO`
  chooses a distro terminal. Use `shortcut list` or `clear` to inspect or remove a binding.
- `settings show` lists supported GUI preferences. `settings set dark-mode true`
  saves a preference for the next GUI load.

Run `wsl-pilot --help` for argument order. Append `--json` as the last argument for
machine-readable stdout. Errors use a nonzero exit status.

## Community and upstream

Use [WSL Pilot issues](https://github.com/BryanHeBY/wsl-pilot/issues) for Pilot bugs and feature requests. WSL Dashboard documentation and community links are maintained by the upstream project at [wslui.com](https://www.wslui.com/).

## 📄 License

This project is licensed under the GPL-3.0 – see the [LICENSE](LICENSE) file for details.


---

❤️ Thanks to these communities: [Rust Programming Language](https://www.rust-lang.org), [Slint](https://slint.dev), [WSL](https://github.com/microsoft/WSL), [Tokio](https://tokio.rs), [Windows Developer Community](https://developer.microsoft.com/en-us/windows/community), [Reddit](https://www.reddit.com), [Hacker News](https://news.ycombinator.com), [Linux.do](https://linux.do), [V2EX](https://www.v2ex.com).
