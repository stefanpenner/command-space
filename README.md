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

- **Instant** — native Rust + AppKit (`~590 KB` binary), microsecond fuzzy search, single-frame GPU rendering.
- **Fuzzy & frecency-ranked** — type initials or fragments (`vsc` → Visual Studio Code, `saf` → Safari); apps you open often float to the top.
- **Flat, dark, distraction-free** — no Dock icon, no web views, works over fullscreen Spaces, no Accessibility permission required.
- **Automatic updates** — installs as a standard macOS app with built-in [Sparkle](https://sparkle-project.org/) updates.

## Performance

Measured on Apple Silicon (212 installed apps, median of 5 runs):

| Metric | Latency / Size |
|---|---:|
| Fuzzy search (212 apps) | **1.0 µs** |
| Arrow navigation + render | **4.9 µs** |
| Keystroke + full UI render | **74.5 µs** |
| Hotkey open (warm) | **2.9 ms** |
| Live `/Applications` scan | **1.4 ms** |
| Cold process startup | **75.5 ms** |
| Native binary size | **588 KB** |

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

1. Open **System Settings → Keyboard → Keyboard Shortcuts → Spotlight**.
2. Uncheck **Show Spotlight search**.

## Usage

| Shortcut | Action |
|---|---|
| `Cmd+Space` | Toggle launcher anywhere |
| Type anything | Fuzzy-filter installed apps |
| `↑` / `↓`, `Tab` / `Shift+Tab`, `Ctrl+P` / `Ctrl+N` | Move selection |
| `Enter` or click | Open selected app |
| `Esc` or click outside | Dismiss |
| `Cmd+A` / `C` / `V` / `X` / `Z` | Standard input editing |
| `Cmd+U` | Check for updates |

To use a different shortcut (`opt+space` or `ctrl+space` instead of `cmd+space`):

```bash
./scripts/install.sh opt+space
```
