use std::process::Command;

use objc2_app_kit::NSWorkspace;
use objc2_foundation::{NSString, NSURL};

const SYMBOLIC_HOTKEYS_DOMAIN: &str = "com.apple.symbolichotkeys";
const SYMBOLIC_HOTKEYS_KEY: &str = "AppleSymbolicHotKeys";
const SPOTLIGHT_SHOW_SEARCH_ID: &str = "64";
const DISABLED_SPOTLIGHT_ENTRY_PLIST: &str = "<dict><key>enabled</key><false/><key>value</key><dict><key>parameters</key><array><integer>32</integer><integer>49</integer><integer>1048576</integer></array><key>type</key><string>standard</string></dict></dict>";
const ACTIVATE_SETTINGS_PATH: &str =
    "/System/Library/PrivateFrameworks/SystemAdministration.framework/Resources/activateSettings";
const KEYBOARD_SETTINGS_URL: &str =
    "x-apple.systempreferences:com.apple.Keyboard-Settings.extension";

/// Returns true if macOS Spotlight's "Show Spotlight search" shortcut (ID 64)
/// is currently enabled on `Cmd+Space`.
///
/// On a fresh macOS install, entry 64 may be absent from `com.apple.symbolichotkeys`,
/// in which case Spotlight defaults to enabled on `Cmd+Space`.
pub fn is_spotlight_cmd_space_enabled() -> bool {
    let output = Command::new("/usr/bin/defaults")
        .args(["read", SYMBOLIC_HOTKEYS_DOMAIN, SYMBOLIC_HOTKEYS_KEY])
        .output();

    let Ok(output) = output else {
        return true;
    };
    if !output.status.success() {
        return true;
    }

    let text = String::from_utf8_lossy(&output.stdout);
    parse_spotlight_cmd_space_enabled(&text)
}

/// Disables macOS Spotlight's `Cmd+Space` shortcut (symbolic hotkey 64) via
/// `defaults` and applies the change immediately with `activateSettings -u`.
pub fn disable_spotlight_cmd_space() -> Result<(), String> {
    let write_out = Command::new("/usr/bin/defaults")
        .args([
            "write",
            SYMBOLIC_HOTKEYS_DOMAIN,
            SYMBOLIC_HOTKEYS_KEY,
            "-dict-add",
            SPOTLIGHT_SHOW_SEARCH_ID,
            DISABLED_SPOTLIGHT_ENTRY_PLIST,
        ])
        .output()
        .map_err(|e| format!("failed to run defaults: {e}"))?;

    if !write_out.status.success() {
        let stderr = String::from_utf8_lossy(&write_out.stderr);
        return Err(format!(
            "defaults write failed ({}): {}",
            write_out.status,
            stderr.trim()
        ));
    }

    let activate_out = Command::new(ACTIVATE_SETTINGS_PATH)
        .arg("-u")
        .output()
        .map_err(|e| format!("failed to run activateSettings: {e}"))?;

    if !activate_out.status.success() {
        let stderr = String::from_utf8_lossy(&activate_out.stderr);
        return Err(format!(
            "activateSettings failed ({}): {}",
            activate_out.status,
            stderr.trim()
        ));
    }

    Ok(())
}

/// Opens macOS System Settings directly to the Keyboard settings pane.
pub fn open_keyboard_settings() -> bool {
    let url_str = NSString::from_str(KEYBOARD_SETTINGS_URL);
    let Some(url) = NSURL::URLWithString(&url_str) else {
        return false;
    };
    NSWorkspace::sharedWorkspace().openURL(&url)
}

/// Parses the OpenStep plist output of `defaults read com.apple.symbolichotkeys AppleSymbolicHotKeys`
/// to determine whether Spotlight's `Cmd+Space` shortcut (key `64`) is enabled.
fn parse_spotlight_cmd_space_enabled(defaults_output: &str) -> bool {
    let Some(block) = extract_top_level_entry(defaults_output, SPOTLIGHT_SHOW_SEARCH_ID) else {
        // Key 64 absent => macOS default (Spotlight Cmd+Space enabled).
        return true;
    };

    if let Some(enabled) = parse_enabled_flag(block) {
        if !enabled {
            return false;
        }
    }

    // If parameters are present, verify it is still bound to Cmd+Space:
    // (32 = ASCII space, 49 = kVK_Space, 1048576 = 0x100000 = Cmd).
    if let Some(params) = parse_parameters(block) {
        return params == [32, 49, 1_048_576];
    }

    true
}

/// Extracts the `{ ... }` body of a top-level dictionary key (at brace depth 1)
/// from OpenStep plist text.
fn extract_top_level_entry<'a>(text: &'a str, target_key: &str) -> Option<&'a str> {
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    let mut depth: usize = 0;

    while i < len {
        match bytes[i] {
            b'{' => {
                depth += 1;
                i += 1;
            }
            b'}' => {
                depth = depth.saturating_sub(1);
                i += 1;
            }
            b'"' => {
                // Skip quoted string literals cleanly (handling escapes).
                let start = i + 1;
                i += 1;
                while i < len {
                    if bytes[i] == b'\\' {
                        i += 2;
                        continue;
                    }
                    if bytes[i] == b'"' {
                        break;
                    }
                    i += 1;
                }
                let end = i;
                if i < len {
                    i += 1;
                }
                if depth == 1 && &text[start..end] == target_key {
                    if let Some(body) = consume_assignment_block(text, &mut i) {
                        return Some(body);
                    }
                }
            }
            c if depth == 1 && (c.is_ascii_alphanumeric() || c == b'_') => {
                let start = i;
                while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                if &text[start..i] == target_key {
                    if let Some(body) = consume_assignment_block(text, &mut i) {
                        return Some(body);
                    }
                }
            }
            _ => {
                i += 1;
            }
        }
    }

    None
}

/// Given an index right after a key token at depth 1, matches `= { ... }` and
/// returns the slice inside the matching braces.
fn consume_assignment_block<'a>(text: &'a str, idx: &mut usize) -> Option<&'a str> {
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut i = *idx;

    while i < len && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if i >= len || bytes[i] != b'=' {
        return None;
    }
    i += 1;
    while i < len && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if i >= len || bytes[i] != b'{' {
        return None;
    }

    let body_start = i + 1;
    let mut nested = 1usize;
    i += 1;
    while i < len && nested > 0 {
        match bytes[i] {
            b'"' => {
                i += 1;
                while i < len {
                    if bytes[i] == b'\\' {
                        i += 2;
                        continue;
                    }
                    if bytes[i] == b'"' {
                        break;
                    }
                    i += 1;
                }
                if i < len {
                    i += 1;
                }
            }
            b'{' => {
                nested += 1;
                i += 1;
            }
            b'}' => {
                nested -= 1;
                if nested == 0 {
                    *idx = i + 1;
                    return Some(&text[body_start..i]);
                }
                i += 1;
            }
            _ => {
                i += 1;
            }
        }
    }
    None
}

fn parse_enabled_flag(block: &str) -> Option<bool> {
    for line in block.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("enabled") {
            let rest = rest.trim_start();
            if let Some(val) = rest.strip_prefix('=') {
                let val = val.trim().trim_end_matches(';').trim();
                return match val {
                    "0" | "false" | "FALSE" | "NO" => Some(false),
                    "1" | "true" | "TRUE" | "YES" => Some(true),
                    _ => None,
                };
            }
        }
    }
    None
}

fn parse_parameters(block: &str) -> Option<[i64; 3]> {
    let pos = block.find("parameters")?;
    let after = &block[pos + "parameters".len()..];
    let open = after.find('(')?;
    let inside = &after[open + 1..];
    let close = inside.find(')')?;
    let list = &inside[..close];

    let nums: Vec<i64> = list
        .split(',')
        .filter_map(|part| part.trim().parse::<i64>().ok())
        .collect();
    if nums.len() == 3 {
        Some([nums[0], nums[1], nums[2]])
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_enabled_spotlight_cmd_space() {
        let sample = r#"{
    64 =     {
        enabled = 1;
        value =         {
            parameters =             (
                32,
                49,
                1048576
            );
            type = standard;
        };
    };
}"#;
        assert!(parse_spotlight_cmd_space_enabled(sample));
    }

    #[test]
    fn detects_disabled_spotlight_cmd_space() {
        let sample = r#"{
    64 =     {
        enabled = 0;
        value =         {
            parameters =             (
                32,
                49,
                1048576
            );
            type = standard;
        };
    };
}"#;
        assert!(!parse_spotlight_cmd_space_enabled(sample));
    }

    #[test]
    fn ignores_spotlight_rebound_to_other_shortcut() {
        let sample = r#"{
    "64" =     {
        enabled = 1;
        value =         {
            parameters =             (
                32,
                49,
                524288
            );
            type = standard;
        };
    };
}"#;
        assert!(!parse_spotlight_cmd_space_enabled(sample));
    }

    #[test]
    fn missing_key_64_defaults_to_enabled_and_ignores_similar_keys() {
        let sample = r#"{
    164 =     {
        enabled = 0;
        value =         {
            parameters =             (
                32,
                49,
                1048576
            );
            type = standard;
        };
    };
    640 =     {
        enabled = 0;
    };
}"#;
        assert!(parse_spotlight_cmd_space_enabled(sample));
    }
}
