use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::core::{AppEntry, LaunchTarget};

/// Locates the `rex` CLI binary even under minimal `launchd` PATH environments.
pub fn find_rex_binary() -> Option<PathBuf> {
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join("rex");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    if let Some(home) = std::env::var_os("HOME") {
        let home = PathBuf::from(home);
        let candidates = [
            home.join("Library/Application Support/com.superlogical.rex/RexServer/Versions/Current/Rex Server.app/Contents/MacOS/rex"),
            home.join(".local/bin/rex"),
        ];
        for c in candidates {
            if c.is_file() {
                return Some(c);
            }
        }
    }

    for sys in ["/opt/homebrew/bin/rex", "/usr/local/bin/rex"] {
        let p = PathBuf::from(sys);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

pub fn find_rex_app() -> PathBuf {
    let primary = PathBuf::from("/Applications/Rex.app");
    if primary.exists() {
        return primary;
    }
    if let Some(home) = std::env::var_os("HOME") {
        let user = PathBuf::from(home).join("Applications/Rex.app");
        if user.exists() {
            return user;
        }
    }
    primary
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RexSession {
    session_id: String,
    label: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RexWindow {
    window_id: String,
    label: String,
}

/// Fetches all live Rex tabs across all sessions without auto-starting a server.
pub fn fetch_rex_tabs(rex_bin: &Path, rex_app: &Path) -> Vec<AppEntry> {
    let Ok(out) = Command::new(rex_bin)
        .args(["--autostart=false", "--timeout", "2s", "ls", "--json"])
        .stderr(Stdio::null())
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }

    let sessions = parse_sessions_json(&String::from_utf8_lossy(&out.stdout));
    let mut entries = Vec::new();

    for sess in sessions {
        let Ok(wout) = Command::new(rex_bin)
            .args([
                "--autostart=false",
                "--timeout",
                "2s",
                "window",
                "ls",
                "-s",
                &sess.session_id,
                "--json",
            ])
            .stderr(Stdio::null())
            .output()
        else {
            continue;
        };
        if !wout.status.success() {
            continue;
        }

        let windows = parse_windows_json(&String::from_utf8_lossy(&wout.stdout));
        let subtitle = if sess.label.is_empty() {
            "Rex".to_string()
        } else {
            format!("Rex · {}", sess.label)
        };

        for win in windows {
            let name = if win.label.trim().is_empty() {
                "Rex Tab".to_string()
            } else {
                win.label
            };
            let id = format!("rex:{}:{}", sess.session_id, win.window_id);
            entries.push(AppEntry::new_with_target(
                id,
                name,
                rex_app.to_path_buf(),
                subtitle.clone(),
                LaunchTarget::RexWindow {
                    session_id: sess.session_id.clone(),
                    window_id: win.window_id,
                    app_path: rex_app.to_path_buf(),
                },
            ));
        }
    }

    entries
}

/// Finds the connected macOS Rex.app client ID via `rex client ls --json`.
fn find_macos_client_id(rex_bin: &Path) -> Option<String> {
    let out = Command::new(rex_bin)
        .args(["--autostart=false", "--timeout", "2s", "client", "ls", "--json"])
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    parse_macos_client_id_json(&String::from_utf8_lossy(&out.stdout))
}

/// Switches Rex.app to the target session and tab (`window_id`). Runs off the UI thread.
///
/// Uses the `session.select` client action (which requires Remote Control enabled
/// in Rex.app -> Settings -> General), plus `rex window focus` to sync server state.
pub fn focus_rex_window(rex_bin: &Path, session_id: &str, window_id: &str) {
    if let Some(client_id) = find_macos_client_id(rex_bin) {
        let out = Command::new(rex_bin)
            .args([
                "--autostart=false",
                "--timeout",
                "3s",
                "-C",
                &client_id,
                "do",
                "session.select",
                &format!("session_id={session_id}"),
                &format!("window_id={window_id}"),
            ])
            .output();
        if let Ok(o) = out {
            if !o.status.success() {
                let err = String::from_utf8_lossy(&o.stderr);
                let msg = err.trim();
                if !msg.is_empty() {
                    eprintln!("rex focus: {msg}");
                }
            }
        }
    }

    let _ = Command::new(rex_bin)
        .args([
            "--autostart=false",
            "--timeout",
            "3s",
            "window",
            "focus",
            window_id,
            "-s",
            session_id,
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// Runs `rex events --all --json` and invokes `on_change` whenever Rex sessions
/// or windows change. Returns when the event stream disconnects.
pub fn stream_rex_events<F>(rex_bin: &Path, mut on_change: F)
where
    F: FnMut(),
{
    let Ok(mut child) = Command::new(rex_bin)
        .args(["--autostart=false", "events", "--all", "--json"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return;
    };

    if let Some(stdout) = child.stdout.take() {
        let reader = BufReader::new(stdout);
        for line in reader.lines().map_while(Result::ok) {
            if is_structural_rex_event(&line) {
                on_change();
            }
        }
    }
    let _ = child.wait();
}

fn is_structural_rex_event(line: &str) -> bool {
    // Only refresh on session/window lifecycle or rename events; ignore noisy terminal output/focus ticks.
    line.contains("window_")
        || line.contains("session_")
        || line.contains("\"window\"")
        || line.contains("\"session\"")
        || line.contains("renamed")
        || line.contains("created")
        || line.contains("closed")
        || line.contains("removed")
}

// ---------------------------------------------------------------------------
// Minimal zero-dependency JSON parsers for `rex ls --json` & `rex window ls --json`
// ---------------------------------------------------------------------------

fn parse_sessions_json(json: &str) -> Vec<RexSession> {
    let Some(arr) = find_named_array(json, "sessions") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for obj in iter_top_level_objects(arr) {
        if let Some(session_id) = extract_string_field(obj, "session_id") {
            let label = extract_string_field(obj, "label").unwrap_or_default();
            out.push(RexSession { session_id, label });
        }
    }
    out
}

fn parse_windows_json(json: &str) -> Vec<RexWindow> {
    let Some(arr) = find_named_array(json, "windows") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for obj in iter_top_level_objects(arr) {
        if let Some(window_id) = extract_string_field(obj, "window_id") {
            let label = extract_string_field(obj, "label").unwrap_or_default();
            out.push(RexWindow { window_id, label });
        }
    }
    out
}

fn parse_macos_client_id_json(json: &str) -> Option<String> {
    let arr = find_named_array(json, "clients")?;
    for obj in iter_top_level_objects(arr) {
        if let Some(info_obj) = find_named_object(obj, "info") {
            let kind = extract_string_field(info_obj, "kind");
            let platform = extract_string_field(info_obj, "platform");
            if kind.as_deref() == Some("app") && platform.as_deref() == Some("macos") {
                if let Some(cid) = extract_string_field(obj, "client_id") {
                    return Some(cid);
                }
            }
        }
    }
    None
}

fn find_named_object<'a>(s: &'a str, key: &str) -> Option<&'a str> {
    let needle = format!("\"{key}\"");
    let idx = s.find(&needle)?;
    let rest = &s[idx + needle.len()..];
    let brace_rel = rest.find('{')?;
    let start = idx + needle.len() + brace_rel;
    let end = find_matching_delim(s, start, b'{', b'}')?;
    Some(&s[start..=end])
}

/// Finds the slice `[ ... ]` belonging to `"<key>": [ ... ]` at the outer level.
fn find_named_array<'a>(s: &'a str, key: &str) -> Option<&'a str> {
    let needle = format!("\"{key}\"");
    let idx = s.find(&needle)?;
    let rest = &s[idx + needle.len()..];
    let bracket_rel = rest.find('[')?;
    let start = idx + needle.len() + bracket_rel;
    let end = find_matching_delim(s, start, b'[', b']')?;
    Some(&s[start + 1..end])
}

/// Iterates over top-level `{ ... }` objects inside a JSON array body.
fn iter_top_level_objects(arr_body: &str) -> Vec<&str> {
    let bytes = arr_body.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    let mut in_str = false;
    let mut escape = false;

    while i < bytes.len() {
        let b = bytes[i];
        if in_str {
            if escape {
                escape = false;
            } else if b == b'\\' {
                escape = true;
            } else if b == b'"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' => {
                in_str = true;
                i += 1;
            }
            b'{' => {
                if let Some(end) = find_matching_delim(arr_body, i, b'{', b'}') {
                    out.push(&arr_body[i..=end]);
                    i = end + 1;
                } else {
                    break;
                }
            }
            _ => i += 1,
        }
    }
    out
}

/// Extracts a top-level string field `"key": "value"` from a JSON object `{ ... }`,
/// ignoring fields nested inside child arrays or objects (such as `layers` / `blocks`).
fn extract_string_field(obj: &str, key: &str) -> Option<String> {
    let bytes = obj.as_bytes();
    let mut i = 0;
    let mut depth = 0usize;

    while i < bytes.len() {
        match bytes[i] {
            b'{' | b'[' => {
                depth += 1;
                i += 1;
            }
            b'}' | b']' => {
                depth = depth.saturating_sub(1);
                i += 1;
            }
            b'"' => {
                let (s, next_i) = parse_json_string(obj, i)?;
                i = next_i;
                if depth == 1 && s == key {
                    // Skip whitespace and colon
                    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                        i += 1;
                    }
                    if i < bytes.len() && bytes[i] == b':' {
                        i += 1;
                        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                            i += 1;
                        }
                        if i < bytes.len() && bytes[i] == b'"' {
                            let (val, _) = parse_json_string(obj, i)?;
                            return Some(val);
                        }
                    }
                }
            }
            _ => i += 1,
        }
    }
    None
}

fn find_matching_delim(s: &str, start: usize, open: u8, close: u8) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut depth = 0usize;
    let mut in_str = false;
    let mut escape = false;
    let mut i = start;
    while i < bytes.len() {
        let b = bytes[i];
        if in_str {
            if escape {
                escape = false;
            } else if b == b'\\' {
                escape = true;
            } else if b == b'"' {
                in_str = false;
            }
        } else if b == b'"' {
            in_str = true;
        } else if b == open {
            depth += 1;
        } else if b == close {
            depth -= 1;
            if depth == 0 {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

fn parse_json_string(s: &str, start_quote: usize) -> Option<(String, usize)> {
    let bytes = s.as_bytes();
    if bytes.get(start_quote) != Some(&b'"') {
        return None;
    }
    let mut out = String::new();
    let mut i = start_quote + 1;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'"' {
            return Some((out, i + 1));
        }
        if b == b'\\' {
            i += 1;
            let esc = *bytes.get(i)?;
            match esc {
                b'"' => out.push('"'),
                b'\\' => out.push('\\'),
                b'/' => out.push('/'),
                b'n' => out.push('\n'),
                b'r' => out.push('\r'),
                b't' => out.push('\t'),
                b'u' => {
                    let hex = s.get(i + 1..i + 5)?;
                    if let Ok(code) = u32::from_str_radix(hex, 16) {
                        if let Some(ch) = char::from_u32(code) {
                            out.push(ch);
                        }
                    }
                    i += 4;
                }
                other => out.push(other as char),
            }
            i += 1;
        } else {
            let ch = s[i..].chars().next()?;
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_rex_sessions_and_windows_ignoring_nested_block_labels() {
        let sessions_json = r#"{
          "sessions": [
            {
              "session_id": "session:01a26301-4bb6-7514-a22a-78d7fc41d23a",
              "label": "starlift-flywheel"
            }
          ]
        }"#;
        let sessions = parse_sessions_json(sessions_json);
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].label, "starlift-flywheel");

        let windows_json = r#"{
          "session_id": "session:01a26301-4bb6-7514-a22a-78d7fc41d23a",
          "windows": [
            {
              "window_id": "window:111",
              "label": "Cockpit",
              "layers": [
                { "blocks": [ { "block_id": "block:1", "label": "shell" } ] }
              ]
            },
            {
              "window_id": "window:222",
              "label": "Bazel delta",
              "layers": [
                { "blocks": [ { "block_id": "block:2", "label": "shell" } ] }
              ]
            }
          ]
        }"#;
        let windows = parse_windows_json(windows_json);
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].window_id, "window:111");
        assert_eq!(windows[0].label, "Cockpit");
        assert_eq!(windows[1].window_id, "window:222");
        assert_eq!(windows[1].label, "Bazel delta");
    }

    #[test]
    fn parses_macos_rex_app_client_id() {
        let clients_json = r#"{
          "clients": [
            {
              "client_id": "client:cli-1",
              "info": { "kind": "cli", "platform": "macos", "name": "rex" }
            },
            {
              "client_id": "client:app-1",
              "info": { "kind": "app", "platform": "macos", "name": "Rex" }
            }
          ]
        }"#;
        assert_eq!(
            parse_macos_client_id_json(clients_json).as_deref(),
            Some("client:app-1")
        );
    }

    #[test]
    fn live_rex_discovery_if_installed() {
        if let Some(bin) = find_rex_binary() {
            let tabs = fetch_rex_tabs(&bin, &find_rex_app());
            eprintln!("discovered {} live Rex tabs via {}", tabs.len(), bin.display());
            for t in &tabs {
                eprintln!("  - {} ({})", t.name, t.subtitle);
            }
        }
    }
}
