<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/icon-dark.png" />
    <source media="(prefers-color-scheme: light)" srcset="assets/icon-light.png" />
    <img src="assets/icon-light.png" width="128" height="128" alt="CommandSpace icon" />
  </picture>
</p>

<h1 align="center">CommandSpace</h1>

<p align="center">
  An instant, minimal, dark fuzzy app launcher for macOS.
</p>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/demo-dark.gif" />
    <source media="(prefers-color-scheme: light)" srcset="assets/demo-light.gif" />
    <img src="assets/demo-light.gif" width="760" alt="CommandSpace demo" />
  </picture>
</p>

---

## What it does

**CommandSpace** replaces Spotlight's `Cmd+Space` with a single-purpose native macOS launcher focused solely on opening apps as fast as possible:

- **Instant** — native Rust + AppKit (`~600 KB` binary), microsecond fuzzy search, single-frame GPU rendering.
- **Prefix-aware fuzzy search** — type prefixes, initials, or fragments (`ac` → Activity Monitor, `vsc` → Visual Studio Code, `saf` → Safari).
- **Flat, dark, distraction-free** — no Dock icon, no web views, works over fullscreen Spaces, no Accessibility permission required.
- **Rex tabs** — fuzzy-search and jump straight to live Rex tabs (enable **Remote Control** in Rex → Settings → General).
- **Automatic updates** — installs as a standard macOS app with built-in [Sparkle](https://sparkle-project.org/) updates.

## Performance

Measured on Apple Silicon (macOS 27, 213 installed apps, 5-run medians):

| Metric | Measured | Notes |
|---|---:|---|
| **Warm open** (`Cmd+Space` → flushed frame) | **~2.0 ms** | `0.27 ms` CPU + WindowServer commit (`CATransaction::flush`) |
| **Cold open** (`exec` → flushed first frame) | **~103 ms** | Process launch, AppKit init, warm catalog load (`0.2 ms`), first frame |
| **Fuzzy search** (213 apps) | **1.0 µs** | Pure Rust `nucleo-matcher` + ASCII bitmask prefilter |
| **Keystroke UI update** (CPU) | **~75 µs** | Updates `CALayer`/`CATextLayer`; always lands on next display frame |
| **Arrow navigation** (CPU) | **~5 µs** | Moves single shared selection pill layer |
| **Live `/Applications` scan** | **2–5 ms** | Runs in background; warm cache loads in `0.2 ms` |
| **Native binary size** | **599 KB** | Stripped `arm64` Mach-O (`585 KiB`) |

## Install

### Download the app

1. Download the latest `CommandSpace-<version>.dmg` from [GitHub Releases](https://github.com/stefanpenner/command-space/releases).
2. Drag **CommandSpace.app** to `/Applications` and open it.
3. Add **CommandSpace** to **System Settings → General → Login Items** to start automatically on login.

### Or build from source

Requires macOS 27 and Rust (`cargo`):

```bash
git clone https://github.com/stefanpenner/command-space.git
cd command-space
./scripts/install.sh
```

Remove with `./scripts/uninstall.sh`.

### Free up `Cmd+Space` from Spotlight

On launch, if Spotlight still holds `Cmd+Space`, CommandSpace offers a one-click button to disable it (or open Keyboard Settings). To disable it manually:

1. Open **System Settings → Keyboard → Keyboard Shortcuts → Spotlight**.
2. Uncheck **Show Spotlight search**.

## Usage

| Shortcut | Action |
|---|---|
| `Cmd+Space` | Toggle launcher anywhere |
| Type anything | Fuzzy-filter installed apps & Rex tabs |
| `!<query>` | Filter existing Rex tabs/panes or open a new Rex pane running `<query>` (e.g. `!agy`) |
| `↑` / `↓`, `Tab` / `Shift+Tab`, `Ctrl+P` / `Ctrl+N` | Move selection |
| `Option+↑` / `Option+↓` or right-click row | Adjust entry priority (boost, demote, make first, reset) |
| `Enter` or click | Open selected app |
| `Esc` or click outside | Dismiss |
| `Cmd+A` / `C` / `V` / `X` / `Z` | Standard input editing |
| `Cmd+U` | Check for updates |

To use a different shortcut (`opt+space` or `ctrl+space` instead of `cmd+space`):

```bash
./scripts/install.sh opt+space
```
