<p align="center">
  <img src="assets/icon-1024.png" width="128" height="128" alt="CommandSpace icon" />
</p>

<h1 align="center">CommandSpace</h1>

<p align="center">
  An instant, minimal, dark fuzzy app launcher for macOS.
</p>

---

## What it is

**CommandSpace** replaces Spotlight's `Cmd+Space` with a single-purpose, native macOS app launcher built in Rust and AppKit:

- **Instant** — ~590 KB native binary, 1 µs fuzzy search, single-frame GPU rendering, and ~3 ms hotkey wakeup.
- **Fuzzy & frequency-aware** — type fragments or initials (`vsc` → Visual Studio Code, `saf` → Safari) and apps you open most naturally rise to the top.
- **Stay-out-of-your-way UI** — flat dark floating panel, zero Dock icon, works over fullscreen Spaces, no Accessibility permission required.
- **Auto-updating** — ships as a standard macOS `.app` bundle with built-in [Sparkle 2](https://sparkle-project.org/) updates.

## Install

### Option 1: Download the macOS app (recommended)

1. Download the latest `CommandSpace-<version>.dmg` from [GitHub Releases](https://github.com/stefanpenner/command-space/releases).
2. Drag **CommandSpace.app** into `/Applications` and open it.
3. Add **CommandSpace** to **System Settings → General → Login Items** so it starts automatically on login.

Once installed, CommandSpace checks for updates automatically in the background via Sparkle (or press `Cmd+U` inside the launcher to check manually).

### Option 2: Build and install from source

Requires macOS 13+ and Rust (`cargo`):

```bash
git clone https://github.com/stefanpenner/command-space.git
cd command-space
./scripts/install.sh
```

This builds `/Applications/CommandSpace.app` (with Sparkle embedded) and installs a `launchd` LaunchAgent so it runs automatically at login on `Cmd+Space`.

To uninstall:

```bash
./scripts/uninstall.sh
```

### Disable Spotlight's `Cmd+Space` shortcut

So `Cmd+Space` opens CommandSpace instead of Spotlight:

1. Open **System Settings → Keyboard → Keyboard Shortcuts → Spotlight**.
2. Uncheck **Show Spotlight search**.

## Usage

| Shortcut | Action |
|---|---|
| `Cmd+Space` | Toggle launcher anywhere (works over fullscreen apps) |
| Type anything | Fuzzy-filter installed apps |
| `↑` / `↓`, `Tab` / `Shift+Tab`, `Ctrl+P` / `Ctrl+N` | Move selection |
| `Enter` or click | Open selected app |
| `Esc` or click outside | Dismiss |
| `Cmd+A` / `C` / `V` / `X` / `Z` | Standard input editing |
| `Cmd+U` | Check for updates (Sparkle) |

### Alternate hotkey (CLI)

If you prefer a different shortcut when running from the terminal:

```bash
/Applications/CommandSpace.app/Contents/MacOS/command-space --hotkey opt+space
# Supported presets: cmd+space (default), opt+space, ctrl+space
```

Or install the LaunchAgent with an alternate hotkey:

```bash
./scripts/install.sh opt+space
```

## Publishing Updates (Sparkle)

Releases are built and signed locally from your Mac (your Sparkle Ed25519 private key stays in macOS Keychain — no CI or uploaded secrets needed):

1. Generate your Sparkle Ed25519 keypair once:
   ```bash
   ./scripts/bundle.sh --fetch-sparkle
   ./.cache/sparkle/Sparkle-2.7.0/bin/generate_keys
   ```
2. Publish a release:
   ```bash
   ./scripts/release.sh 0.1.0
   ```

`scripts/release.sh` runs tests, builds `CommandSpace.app` (with Sparkle embedded and your Keychain public key in `Info.plist`), creates `.dmg` and `.zip`, signs `appcast.xml` via Sparkle, pushes the `v0.1.0` tag, and publishes everything to GitHub Releases so existing installs update automatically.
