# command-space

Minimal, native macOS fuzzy application launcher written in Rust (`objc2-app-kit` + `nucleo-matcher`) with its core state machine formally verified in TLA+.

## Formal Model (TLA+)

The state machine in [spec/Launcher.tla](spec/Launcher.tla) models:

- **Panel visibility & focus epochs (`show_epoch`)**: prevents delayed macOS `windowDidResignKey:` notifications from an earlier hide from closing a freshly re-opened panel (`StaleResignCannotCloseFreshPanel`).
- **Concurrent background `.app` scans (`index_ver`)**: out-of-order scans never regress the loaded index (`IndexMonotonic`), and refreshing while open preserves the highlighted app (`SelectionInBounds`).
- **Launch atomicity (`LaunchAlwaysHidesPanel`)**: confirming an app immediately hides the panel, updates monotonic frecency (`FrecencyMonotonic`), and opens the exact highlighted match (`LastLaunchValid`).
- **Liveness**: in-flight scans and launches always complete and the loaded index eventually catches up to disk changes.

Verify with TLC:

```bash
tlc --no-deadlock spec/Launcher.tla
```

## Build & Install

```bash
# Run unit tests
cargo test

# Build release binary + macOS CommandSpace.app bundle (no Dock icon)
./scripts/bundle.sh

# Install into /Applications/CommandSpace.app + launchd auto-start on Cmd+Space
./scripts/install.sh

# Uninstall LaunchAgent + /Applications/CommandSpace.app
./scripts/uninstall.sh

# Or run from CLI with a different hotkey
cargo run --release -- --hotkey opt+space --open --timing
```

### Disabling Spotlight's `Cmd+Space`

If macOS Spotlight still intercepts `Cmd+Space`:
1. Open **System Settings → Keyboard → Keyboard Shortcuts → Spotlight**.
2. Uncheck **Show Spotlight search**.

## Controls

- `Cmd+Space` (default; or `--hotkey opt+space` / `ctrl+space`): toggle launcher
- Type anything: instant fuzzy search (`nucleo-matcher` + frecency)
- `↑` / `↓`, `Tab` / `Shift+Tab`, `Ctrl+P` / `Ctrl+N`: move selection
- `Enter` or click: launch highlighted app
- `Esc` or click outside: dismiss
