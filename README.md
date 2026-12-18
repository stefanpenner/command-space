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

Releases are automated via `.github/workflows/release.yml` and host both the app archives and the EdDSA-signed `appcast.xml` on GitHub Releases:

1. Generate a Sparkle Ed25519 keypair once:
   ```bash
   ./scripts/bundle.sh --fetch-sparkle
   ./.cache/sparkle/Sparkle-2.7.0/bin/generate_keys
   ./.cache/sparkle/Sparkle-2.7.0/bin/generate_keys -x sparkle_private.key
   ```
2. Add two repository secrets in GitHub (**Settings → Secrets and variables → Actions**):
   - `SPARKLE_PUBLIC_ED_KEY` — the base64 public key printed by `generate_keys`
   - `SPARKLE_PRIVATE_ED_KEY` — the contents of `sparkle_private.key` (delete the local file after saving to your password manager)
3. Tag and push a release:
   ```bash
   git tag v0.2.0
   git push origin v0.2.0
   ```

GitHub Actions builds `CommandSpace.app` with Sparkle embedded, signs `appcast.xml`, and publishes the `.dmg`, `.zip`, and `appcast.xml` to the release so existing installs update automatically.
