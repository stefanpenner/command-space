use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::core::{AppEntry, LaunchTarget};

const SIGTERM: i32 = 15;
const HEALTHY_SESSION_THRESHOLD: Duration = Duration::from_secs(2);

static ACTIVE_REX_STREAM_PID: AtomicI32 = AtomicI32::new(0);
static REX_SHUTDOWN: AtomicBool = AtomicBool::new(false);

unsafe extern "C" {
    fn kill(pid: i32, sig: i32) -> i32;
}

/// Returns `true` after [`shutdown_rex_stream`] has been called.
pub fn is_shutdown_requested() -> bool {
    REX_SHUTDOWN.load(Ordering::Acquire)
}

/// Stops the Rex event watcher from respawning and sends `SIGTERM` to any active
/// `rex events` child process so it is never orphaned on app exit.
pub fn shutdown_rex_stream() {
    REX_SHUTDOWN.store(true, Ordering::Release);
    let pid = ACTIVE_REX_STREAM_PID.swap(0, Ordering::AcqRel);
    if pid > 0 {
        unsafe {
            let _ = kill(pid, SIGTERM);
        }
    }
}

/// Outcome of a single [`stream_rex_events`] connection attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamExit {
    /// Connected cleanly (received at least one valid event or stayed open >= 2s) before disconnecting.
    DisconnectedAfterEvents,
    /// Failed to spawn or disconnected quickly without receiving a valid event.
    FailedToConnect,
    /// Terminated because [`shutdown_rex_stream`] was requested.
    Shutdown,
}

/// Action to take after a `rex events` stream exits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BackoffDecision {
    pub delay: Duration,
    pub mark_dirty: bool,
}

/// Exponential backoff state machine (`5s -> 10s -> 20s -> 40s -> 60s` cap) for
/// reconnecting to `rex events`, resetting to `5s` after any healthy session.
#[derive(Debug, Clone)]
pub struct RexBackoff {
    consecutive_failures: u32,
    stale_tabs_cleared: bool,
}

impl Default for RexBackoff {
    fn default() -> Self {
        Self::new()
    }
}

impl RexBackoff {
    const INITIAL_DELAY_SECS: u64 = 5;
    const MAX_DELAY_SECS: u64 = 60;

    pub fn new() -> Self {
        Self {
            consecutive_failures: 0,
            stale_tabs_cleared: false,
        }
    }

    pub fn on_exit(&mut self, exit: StreamExit) -> Option<BackoffDecision> {
        match exit {
            StreamExit::Shutdown => None,
            StreamExit::DisconnectedAfterEvents => {
                self.consecutive_failures = 0;
                self.stale_tabs_cleared = true;
                Some(BackoffDecision {
                    delay: Duration::from_secs(Self::INITIAL_DELAY_SECS),
                    mark_dirty: true,
                })
            }
            StreamExit::FailedToConnect => {
                let shift = self.consecutive_failures.min(4);
                let secs = (Self::INITIAL_DELAY_SECS << shift).min(Self::MAX_DELAY_SECS);
                self.consecutive_failures = self.consecutive_failures.saturating_add(1);
                let mark_dirty = !self.stale_tabs_cleared;
                self.stale_tabs_cleared = true;
                Some(BackoffDecision {
                    delay: Duration::from_secs(secs),
                    mark_dirty,
                })
            }
        }
    }
}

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
struct RexBlock {
    block_id: String,
    label: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RexWindow {
    window_id: String,
    label: String,
    blocks: Vec<RexBlock>,
}

fn is_generic_shell_label(label: &str) -> bool {
    matches!(
        label.trim().to_ascii_lowercase().as_str(),
        "" | "shell" | "zsh" | "bash" | "sh" | "fish"
    )
}

/// Fetches all live Rex tabs across all sessions without auto-starting a server.
pub fn fetch_rex_tabs(rex_bin: &Path, rex_app: &Path) -> Vec<AppEntry> {
    let Ok(out) = Command::new(rex_bin)
        .args(["--autostart=false", "--timeout", "2s", "ls", "--json"])
        .stdin(Stdio::null())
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
            .stdin(Stdio::null())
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
            let win_name = if win.label.trim().is_empty() {
                "Rex Tab".to_string()
            } else {
                win.label
            };
            let id = format!("rex:{}:{}", sess.session_id, win.window_id);
            entries.push(AppEntry::new_with_target(
                id,
                win_name.clone(),
                rex_app.to_path_buf(),
                subtitle.clone(),
                LaunchTarget::RexWindow {
                    session_id: sess.session_id.clone(),
                    window_id: win.window_id.clone(),
                    block_id: None,
                    app_path: rex_app.to_path_buf(),
                },
            ));

            // Also index named non-generic panes (blocks) inside each tab (e.g. panes spawned with `!agy`).
            for blk in win.blocks {
                let blk_name = blk.label.trim();
                if is_generic_shell_label(blk_name) || blk_name.eq_ignore_ascii_case(&win_name) {
                    continue;
                }
                let blk_id = format!("rex:{}:{}:{}", sess.session_id, win.window_id, blk.block_id);
                entries.push(AppEntry::new_with_target(
                    blk_id,
                    blk_name.to_string(),
                    rex_app.to_path_buf(),
                    format!("Rex · {win_name}"),
                    LaunchTarget::RexWindow {
                        session_id: sess.session_id.clone(),
                        window_id: win.window_id.clone(),
                        block_id: Some(blk.block_id),
                        app_path: rex_app.to_path_buf(),
                    },
                ));
            }
        }
    }

    entries
}

/// Finds the connected macOS Rex.app client ID via `rex client ls --json`.
fn find_macos_client_id(rex_bin: &Path) -> Option<String> {
    let out = Command::new(rex_bin)
        .args(["--autostart=false", "--timeout", "2s", "client", "ls", "--json"])
        .stdin(Stdio::null())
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
pub fn focus_rex_window(
    rex_bin: &Path,
    session_id: &str,
    window_id: &str,
    block_id: Option<&str>,
) {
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
            .stdin(Stdio::null())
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
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();

    if let Some(bid) = block_id {
        let _ = Command::new(rex_bin)
            .args([
                "--autostart=false",
                "--timeout",
                "3s",
                "block",
                "focus",
                bid,
                "-s",
                session_id,
                "-w",
                window_id,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

/// Opens a new split pane in the active Rex session/tab and runs `command`
/// through an interactive login zsh shell so `~/.zshrc` aliases (like `agy`)
/// and PATH entries work automatically. Falls back to `rex run` if no session exists.
pub fn open_pane_and_run(rex_bin: &Path, command: &str) {
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".to_string());
    let label: String = command.chars().take(48).collect();

    if let Some((session_id, _window_id, block_id)) = find_active_session_and_block(rex_bin) {
        let mut cmd = Command::new(rex_bin);
        cmd.args([
            "--autostart=true",
            "--timeout",
            "5s",
            "split",
            "-s",
            &session_id,
            "-b",
            &block_id,
            "--split=right",
            "--focus",
            "--label",
            &label,
            "--shell=none",
            "--",
            &shell,
            "-lic",
            command,
        ])
        .stdin(Stdio::null());
        if let Ok(out) = cmd.output() {
            if out.status.success() {
                return;
            }
            let err = String::from_utf8_lossy(&out.stderr);
            if !err.trim().is_empty() {
                eprintln!("rex split: {}", err.trim());
            }
        }
    }

    // Fallback: create a new Rex window/session running the command.
    let out = Command::new(rex_bin)
        .args([
            "--autostart=true",
            "--timeout",
            "5s",
            "run",
            "--focus",
            "--label",
            &label,
            "--shell=none",
            "--",
            &shell,
            "-lic",
            command,
        ])
        .stdin(Stdio::null())
        .output();
    if let Ok(o) = out {
        if !o.status.success() {
            let err = String::from_utf8_lossy(&o.stderr);
            if !err.trim().is_empty() {
                eprintln!("rex run: {}", err.trim());
            }
        }
    }
}

fn find_active_session_and_block(rex_bin: &Path) -> Option<(String, String, String)> {
    // Prefer the session currently attached to the macOS Rex.app client, falling back to first session.
    let session_id = find_macos_client_session_id(rex_bin).or_else(|| {
        let out = Command::new(rex_bin)
            .args(["--autostart=false", "--timeout", "2s", "ls", "--json"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        parse_sessions_json(&String::from_utf8_lossy(&out.stdout))
            .into_iter()
            .next()
            .map(|s| s.session_id)
    })?;

    let wout = Command::new(rex_bin)
        .args([
            "--autostart=false",
            "--timeout",
            "2s",
            "window",
            "ls",
            "-s",
            &session_id,
            "--json",
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !wout.status.success() {
        return None;
    }
    let (window_id, block_id) =
        parse_active_window_and_block_json(&String::from_utf8_lossy(&wout.stdout))?;
    Some((session_id, window_id, block_id))
}

fn find_macos_client_session_id(rex_bin: &Path) -> Option<String> {
    let out = Command::new(rex_bin)
        .args(["--autostart=false", "--timeout", "2s", "client", "ls", "--json"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    parse_macos_client_session_id_json(&String::from_utf8_lossy(&out.stdout))
}

/// RAII guard that tracks the active child PID for [`shutdown_rex_stream`] and
/// guarantees the spawned child process is killed and reaped on drop.
struct ManagedChild {
    child: Child,
    tracked_pid: i32,
}

impl ManagedChild {
    fn new(child: Child) -> Self {
        let pid = i32::try_from(child.id()).unwrap_or(0);
        if pid > 0 {
            ACTIVE_REX_STREAM_PID.store(pid, Ordering::Release);
            if REX_SHUTDOWN.load(Ordering::Acquire)
                && ACTIVE_REX_STREAM_PID
                    .compare_exchange(pid, 0, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
            {
                unsafe {
                    let _ = kill(pid, SIGTERM);
                }
            }
        }
        Self {
            child,
            tracked_pid: pid,
        }
    }
}

impl Drop for ManagedChild {
    fn drop(&mut self) {
        if self.tracked_pid > 0 {
            let _ = ACTIVE_REX_STREAM_PID.compare_exchange(
                self.tracked_pid,
                0,
                Ordering::AcqRel,
                Ordering::Acquire,
            );
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// One-bit coalescing mailbox that decouples a fast event reader from a slower worker.
///
/// The reader only flips `dirty = true` and notifies the condvar (O(1) time and memory,
/// never blocking on I/O), so the child process's stdout pipe can never fill up.
pub struct CoalescingTrigger {
    state: Mutex<TriggerState>,
    cv: Condvar,
}

struct TriggerState {
    dirty: bool,
    closed: bool,
}

impl Default for CoalescingTrigger {
    fn default() -> Self {
        Self::new()
    }
}

impl CoalescingTrigger {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(TriggerState {
                dirty: false,
                closed: false,
            }),
            cv: Condvar::new(),
        }
    }

    /// Marks work pending without blocking. Multiple calls before the worker wakes
    /// coalesce into a single wakeup.
    pub fn mark_dirty(&self) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !guard.dirty {
            guard.dirty = true;
            self.cv.notify_one();
        }
    }

    /// Signals the worker to exit after draining any pending work.
    pub fn close(&self) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.closed = true;
        self.cv.notify_all();
    }

    /// Blocks until marked dirty or closed. Returns `true` if dirty work is ready,
    /// or `false` if closed with no remaining work.
    pub fn wait_dirty(&self) -> bool {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while !guard.dirty && !guard.closed {
            guard = self.cv.wait(guard).unwrap_or_else(|e| e.into_inner());
        }
        if guard.dirty {
            guard.dirty = false;
            true
        } else {
            false
        }
    }

    /// Sleeps for `settle` to coalesce bursts, then clears any dirty marks accumulated
    /// during the settle window so the upcoming refresh captures them all at once.
    pub fn settle_and_clear(&self, settle: Duration) {
        if !settle.is_zero() {
            std::thread::sleep(settle);
        }
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.dirty = false;
    }
}

/// Typed representation of a Rex event line from `rex events --json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RexEvent {
    /// Top-level server event (e.g. `session_created`, `session_destroyed`).
    Server(String),
    /// Session-scoped event wrapped in `{"type":"session_event","payload":{"event":{"type":...}}}`.
    Session { inner_type: String },
}

impl RexEvent {
    /// Fail-closed allowlist of Rex events that can change session, window, or pane tabs.
    ///
    /// Client connection churn (`client_connected`, `client_disconnected`, `client_joined`,
    /// `client_left`, `session_attached`), block output (`block_event`), and unknown events
    /// are explicitly excluded so our own `rex ls` / `rex window ls` queries can never
    /// feed back into another refresh.
    pub fn requires_tab_refresh(&self) -> bool {
        match self {
            RexEvent::Server(kind) => matches!(
                kind.as_str(),
                "session_created"
                    | "session_destroyed"
                    | "session_moved"
                    | "session_label_changed"
            ),
            RexEvent::Session { inner_type } => matches!(
                inner_type.as_str(),
                "session_label_changed"
                    | "window_created"
                    | "window_closed"
                    | "window_changed"
                    | "window_label_changed"
                    | "block_created"
                    | "block_closed"
                    | "block_label_changed"
            ),
        }
    }
}

/// Parses a single JSON line from `rex events --json` into a typed `RexEvent`.
pub fn parse_rex_event(line: &str) -> Option<RexEvent> {
    let trimmed = line.trim();
    if !trimmed.starts_with('{') || !trimmed.ends_with('}') {
        return None;
    }
    let top_type = extract_string_field(trimmed, "type")?;
    if top_type == "session_event" {
        let payload = find_named_object(trimmed, "payload")?;
        let event = find_named_object(payload, "event")?;
        let inner_type = extract_string_field(event, "type")?;
        Some(RexEvent::Session { inner_type })
    } else {
        Some(RexEvent::Server(top_type))
    }
}

/// Runs `rex events --json` (session scope, without `--all`) and marks `trigger` dirty
/// whenever a structural session/window/block event arrives.
///
/// Never runs blocking work on the reader thread so the OS pipe stays drained at all times.
/// Returns a [`StreamExit`] classification when the event stream disconnects; the child
/// process is killed and reaped on drop.
pub fn stream_rex_events(rex_bin: &Path, trigger: &CoalescingTrigger) -> StreamExit {
    let mut cmd = Command::new(rex_bin);
    cmd.args(["--autostart=false", "events", "--json"]);
    stream_events_from_command(cmd, trigger)
}

fn stream_events_from_command(mut cmd: Command, trigger: &CoalescingTrigger) -> StreamExit {
    if is_shutdown_requested() {
        return StreamExit::Shutdown;
    }

    let started = Instant::now();
    let Ok(child) = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return if is_shutdown_requested() {
            StreamExit::Shutdown
        } else {
            StreamExit::FailedToConnect
        };
    };
    let mut managed = ManagedChild::new(child);
    let mut saw_valid_event = false;

    if let Some(stdout) = managed.child.stdout.take() {
        let reader = BufReader::new(stdout);
        for line in reader.lines().map_while(Result::ok) {
            if let Some(ev) = parse_rex_event(&line) {
                saw_valid_event = true;
                if ev.requires_tab_refresh() {
                    trigger.mark_dirty();
                }
            }
        }
    }

    drop(managed);

    if is_shutdown_requested() {
        StreamExit::Shutdown
    } else if saw_valid_event || started.elapsed() >= HEALTHY_SESSION_THRESHOLD {
        StreamExit::DisconnectedAfterEvents
    } else {
        StreamExit::FailedToConnect
    }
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
            let mut blocks = Vec::new();
            if let Some(layers_arr) = find_named_array(obj, "layers") {
                for layer_obj in iter_top_level_objects(layers_arr) {
                    if let Some(blocks_arr) = find_named_array(layer_obj, "blocks") {
                        for blk_obj in iter_top_level_objects(blocks_arr) {
                            if let Some(block_id) = extract_string_field(blk_obj, "block_id") {
                                let blk_label =
                                    extract_string_field(blk_obj, "label").unwrap_or_default();
                                blocks.push(RexBlock {
                                    block_id,
                                    label: blk_label,
                                });
                            }
                        }
                    }
                }
            }
            out.push(RexWindow {
                window_id,
                label,
                blocks,
            });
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

fn parse_macos_client_session_id_json(json: &str) -> Option<String> {
    let arr = find_named_array(json, "clients")?;
    for obj in iter_top_level_objects(arr) {
        if let Some(info_obj) = find_named_object(obj, "info") {
            let kind = extract_string_field(info_obj, "kind");
            let platform = extract_string_field(info_obj, "platform");
            if kind.as_deref() == Some("app") && platform.as_deref() == Some("macos") {
                if let Some(sids) = find_named_array(obj, "session_ids") {
                    if let Some(q) = sids.find('"') {
                        if let Some((sid, _)) = parse_json_string(sids, q) {
                            return Some(sid);
                        }
                    }
                }
            }
        }
    }
    None
}

fn parse_active_window_and_block_json(json: &str) -> Option<(String, String)> {
    let active_win = extract_string_field(json, "active_window_id");
    let arr = find_named_array(json, "windows")?;
    let mut fallback: Option<(String, String)> = None;
    for obj in iter_top_level_objects(arr) {
        let Some(wid) = extract_string_field(obj, "window_id") else {
            continue;
        };
        let Some(bid) = extract_string_field(obj, "focused_block_id") else {
            continue;
        };
        if active_win.as_deref() == Some(wid.as_str()) {
            return Some((wid, bid));
        }
        if fallback.is_none() {
            fallback = Some((wid, bid));
        }
    }
    fallback
}

/// Skips over a JSON string starting at `start_quote` without heap allocation,
/// returning the byte index immediately after the closing `"`.
fn skip_json_string(bytes: &[u8], start_quote: usize) -> Option<usize> {
    if bytes.get(start_quote) != Some(&b'"') {
        return None;
    }
    let mut i = start_quote + 1;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => return Some(i + 1),
            b'\\' => {
                i += 2;
                if i > bytes.len() {
                    return None;
                }
            }
            _ => i += 1,
        }
    }
    None
}

/// Finds the byte offset of the value for a top-level field `"key": <value>`
/// inside a JSON object `{ ... }`, ignoring keys nested inside child objects,
/// arrays, or string values without allocating for nested strings.
fn find_top_level_field_value(obj: &str, key: &str) -> Option<usize> {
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
                let next_i = skip_json_string(bytes, i)?;
                if depth != 1 {
                    i = next_i;
                    continue;
                }
                let mut colon_i = next_i;
                while colon_i < bytes.len() && bytes[colon_i].is_ascii_whitespace() {
                    colon_i += 1;
                }
                if colon_i < bytes.len() && bytes[colon_i] == b':' {
                    let raw = &obj[i + 1..next_i - 1];
                    let matched = if raw.as_bytes().contains(&b'\\') {
                        parse_json_string(obj, i).is_some_and(|(s, _)| s == key)
                    } else {
                        raw == key
                    };
                    if matched {
                        let mut val_i = colon_i + 1;
                        while val_i < bytes.len() && bytes[val_i].is_ascii_whitespace() {
                            val_i += 1;
                        }
                        if val_i < bytes.len() {
                            return Some(val_i);
                        }
                    }
                }
                i = next_i;
            }
            _ => i += 1,
        }
    }
    None
}

/// Extracts a top-level object field `"key": { ... }` from a JSON object `{ ... }`.
fn find_named_object<'a>(s: &'a str, key: &str) -> Option<&'a str> {
    let start = find_top_level_field_value(s, key)?;
    if s.as_bytes().get(start) != Some(&b'{') {
        return None;
    }
    let end = find_matching_delim(s, start, b'{', b'}')?;
    Some(&s[start..=end])
}

/// Extracts the body slice of a top-level array field `"key": [ ... ]` from a JSON object `{ ... }`.
fn find_named_array<'a>(s: &'a str, key: &str) -> Option<&'a str> {
    let start = find_top_level_field_value(s, key)?;
    if s.as_bytes().get(start) != Some(&b'[') {
        return None;
    }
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
    let start = find_top_level_field_value(obj, key)?;
    if obj.as_bytes().get(start) != Some(&b'"') {
        return None;
    }
    let (val, _) = parse_json_string(obj, start)?;
    Some(val)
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
                b'b' => out.push('\u{0008}'),
                b'f' => out.push('\u{000C}'),
                b'n' => out.push('\n'),
                b'r' => out.push('\r'),
                b't' => out.push('\t'),
                b'u' => {
                    let hex = s.get(i + 1..i + 5)?;
                    if let Ok(code) = u32::from_str_radix(hex, 16) {
                        if (0xD800..=0xDBFF).contains(&code) {
                            if bytes.get(i + 5) == Some(&b'\\')
                                && bytes.get(i + 6) == Some(&b'u')
                                && let Some(low_hex) = s.get(i + 7..i + 11)
                                && let Ok(low) = u32::from_str_radix(low_hex, 16)
                                && (0xDC00..=0xDFFF).contains(&low)
                            {
                                let combined = 0x10000 + (((code - 0xD800) << 10) | (low - 0xDC00));
                                if let Some(ch) = char::from_u32(combined) {
                                    out.push(ch);
                                }
                                i += 11;
                                continue;
                            }
                            out.push(char::REPLACEMENT_CHARACTER);
                        } else if (0xDC00..=0xDFFF).contains(&code) {
                            out.push(char::REPLACEMENT_CHARACTER);
                        } else if let Some(ch) = char::from_u32(code) {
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
    fn parses_active_window_and_focused_block() {
        let win_json = r#"{
          "session_id": "session:1",
          "active_window_id": "window:222",
          "windows": [
            { "window_id": "window:111", "focused_block_id": "block:aaa" },
            { "window_id": "window:222", "focused_block_id": "block:bbb" }
          ]
        }"#;
        assert_eq!(
            parse_active_window_and_block_json(win_json),
            Some(("window:222".to_string(), "block:bbb".to_string()))
        );
    }

    #[test]
    fn client_churn_and_block_events_never_trigger_tab_refresh() {
        let non_structural = [
            // Exact real Rex lines that caused the self-feeding event storm
            r#"{"type":"session_event","payload":{"session_id":"session:01a26301","event":{"type":"client_connected","payload":{"client_id":"client:1","principal":{"pid":85337}}}}}"#,
            r#"{"type":"session_event","payload":{"session_id":"session:01a26301","event":{"type":"client_disconnected","payload":{"client_id":"client:1","principal":{"pid":85337}}}}}"#,
            r#"{"type":"client_joined","payload":{"client":{"client_id":"client:2","info":{"kind":"cli","name":"rex"}}}}"#,
            r#"{"type":"client_left","payload":{"client_id":"client:2"}}"#,
            r#"{"type":"client_changed","payload":{"client_id":"client:2"}}"#,
            r#"{"type":"session_event","payload":{"session_id":"session:1","event":{"type":"session_attached","payload":{}}}}"#,
            r#"{"type":"tailscale_status_changed","payload":{"state":"running"}}"#,
            // Adversarial payload injection: structural event names inside string values
            r#"{"type":"session_event","payload":{"session_id":"session:1","event":{"type":"block_event","payload":{"text":"window_created session_created block_closed renamed removed"}}}}"#,
            r#"{"type":"session_event","payload":{"session_id":"session:1","event":{"type":"window_event","payload":{"note":"window_label_changed"}}}}"#,
            r#"{"type":"unknown_future_event","payload":{"session_id":"session:1"}}"#,
            "not json at all window_created session_created",
            "",
        ];

        for line in non_structural {
            let triggers = parse_rex_event(line).is_some_and(|ev| ev.requires_tab_refresh());
            assert!(
                !triggers,
                "non-structural event must not trigger refresh: {line}"
            );
        }
    }

    #[test]
    fn structural_session_window_and_block_events_trigger_tab_refresh() {
        let structural = [
            r#"{"type":"session_created","payload":{"session_id":"session:1"}}"#,
            r#"{"type":"session_destroyed","payload":{"session_id":"session:1"}}"#,
            r#"{"type":"session_moved","payload":{"session_id":"session:1"}}"#,
            r#"{"type":"session_label_changed","payload":{"session_id":"session:1","label":"work"}}"#,
            r#"{"type":"session_event","payload":{"session_id":"session:1","event":{"type":"session_label_changed","payload":{"label":"work"}}}}"#,
            r#"{"type":"session_event","payload":{"session_id":"session:1","event":{"type":"window_created","payload":{"window_id":"window:1"}}}}"#,
            r#"{"type":"session_event","payload":{"session_id":"session:1","event":{"type":"window_closed","payload":{"window_id":"window:1"}}}}"#,
            r#"{"type":"session_event","payload":{"session_id":"session:1","event":{"type":"window_changed","payload":{"window_id":"window:1"}}}}"#,
            r#"{"type":"session_event","payload":{"session_id":"session:1","event":{"type":"window_label_changed","payload":{"window_id":"window:1","label":"API"}}}}"#,
            r#"{"type":"session_event","payload":{"session_id":"session:1","event":{"type":"block_created","payload":{"block_id":"block:1"}}}}"#,
            r#"{"type":"session_event","payload":{"session_id":"session:1","event":{"type":"block_closed","payload":{"block_id":"block:1"}}}}"#,
            r#"{"type":"session_event","payload":{"session_id":"session:1","event":{"type":"block_label_changed","payload":{"block_id":"block:1","label":"agy"}}}}"#,
        ];

        for line in structural {
            let triggers = parse_rex_event(line).is_some_and(|ev| ev.requires_tab_refresh());
            assert!(
                triggers,
                "structural event must trigger refresh: {line}"
            );
        }
    }

    #[test]
    fn json_field_scanner_ignores_keys_inside_string_values() {
        let line = r#"{"note":"payload","type":"session_event","payload":{"comment":"event","event":{"type":"window_created"}}}"#;
        assert_eq!(
            parse_rex_event(line),
            Some(RexEvent::Session {
                inner_type: "window_created".to_string()
            })
        );

        let windows_json = r#"{
          "note": "windows: [{\"window_id\":\"fake\"}]",
          "windows": [
            {
              "window_id": "window:real",
              "label": "layers [blocks]",
              "layers": [
                { "blocks": [ { "block_id": "block:real", "label": "agy" } ] }
              ]
            }
          ]
        }"#;
        let windows = parse_windows_json(windows_json);
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0].window_id, "window:real");
        assert_eq!(windows[0].blocks.len(), 1);
        assert_eq!(windows[0].blocks[0].block_id, "block:real");
    }

    #[test]
    fn coalescing_trigger_collapses_event_burst_without_blocking_reader() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        use std::time::Instant;

        let trigger = Arc::new(CoalescingTrigger::new());
        let refreshes = Arc::new(AtomicUsize::new(0));

        let wt = Arc::clone(&trigger);
        let wr = Arc::clone(&refreshes);
        let worker = std::thread::spawn(move || {
            while wt.wait_dirty() {
                wt.settle_and_clear(Duration::from_millis(25));
                wr.fetch_add(1, Ordering::SeqCst);
            }
        });

        let start = Instant::now();
        for _ in 0..2_000 {
            trigger.mark_dirty();
        }
        let mark_elapsed = start.elapsed();
        trigger.close();
        worker.join().expect("worker thread panicked");

        let count = refreshes.load(Ordering::SeqCst);
        assert!(
            mark_elapsed < Duration::from_millis(50),
            "reader mark_dirty must stay non-blocking, took {mark_elapsed:?}"
        );
        assert!(
            (1..=2).contains(&count),
            "2000 burst events must coalesce to 1-2 refreshes, got {count}"
        );
    }

    #[test]
    fn rex_backoff_doubles_to_cap_and_resets_on_healthy_session() {
        let mut backoff = RexBackoff::new();

        // Repeated failures back off 5s -> 10s -> 20s -> 40s -> 60s -> 60s.
        // Only the first disconnect marks dirty to clear any stale tabs.
        assert_eq!(
            backoff.on_exit(StreamExit::FailedToConnect),
            Some(BackoffDecision {
                delay: Duration::from_secs(5),
                mark_dirty: true,
            })
        );
        assert_eq!(
            backoff.on_exit(StreamExit::FailedToConnect),
            Some(BackoffDecision {
                delay: Duration::from_secs(10),
                mark_dirty: false,
            })
        );
        assert_eq!(
            backoff.on_exit(StreamExit::FailedToConnect),
            Some(BackoffDecision {
                delay: Duration::from_secs(20),
                mark_dirty: false,
            })
        );
        assert_eq!(
            backoff.on_exit(StreamExit::FailedToConnect),
            Some(BackoffDecision {
                delay: Duration::from_secs(40),
                mark_dirty: false,
            })
        );
        assert_eq!(
            backoff.on_exit(StreamExit::FailedToConnect),
            Some(BackoffDecision {
                delay: Duration::from_secs(60),
                mark_dirty: false,
            })
        );
        assert_eq!(
            backoff.on_exit(StreamExit::FailedToConnect),
            Some(BackoffDecision {
                delay: Duration::from_secs(60),
                mark_dirty: false,
            })
        );

        // A healthy session resets the delay back to 5s and marks dirty to reconcile/clear.
        assert_eq!(
            backoff.on_exit(StreamExit::DisconnectedAfterEvents),
            Some(BackoffDecision {
                delay: Duration::from_secs(5),
                mark_dirty: true,
            })
        );
        // Subsequent connect failure starts at 5s again without re-marking dirty.
        assert_eq!(
            backoff.on_exit(StreamExit::FailedToConnect),
            Some(BackoffDecision {
                delay: Duration::from_secs(5),
                mark_dirty: false,
            })
        );
        assert_eq!(backoff.on_exit(StreamExit::Shutdown), None);
    }

    #[test]
    fn shutdown_rex_stream_terminates_active_child_within_200ms() {
        struct ResetShutdown;
        impl Drop for ResetShutdown {
            fn drop(&mut self) {
                REX_SHUTDOWN.store(false, Ordering::Release);
            }
        }
        REX_SHUTDOWN.store(false, Ordering::Release);
        let _reset = ResetShutdown;

        let trigger = std::sync::Arc::new(CoalescingTrigger::new());
        let wt = std::sync::Arc::clone(&trigger);
        let handle = std::thread::spawn(move || {
            let mut cmd = Command::new("/bin/sleep");
            cmd.arg("30");
            stream_events_from_command(cmd, &wt)
        });

        // Wait for the child PID to be registered.
        let wait_start = Instant::now();
        let mut child_pid = 0;
        while wait_start.elapsed() < Duration::from_secs(2) {
            child_pid = ACTIVE_REX_STREAM_PID.load(Ordering::Acquire);
            if child_pid > 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(child_pid > 0, "expected active child PID to be registered");

        let t0 = Instant::now();
        shutdown_rex_stream();
        let exit = handle.join().expect("stream thread panicked");
        let elapsed = t0.elapsed();

        assert_eq!(exit, StreamExit::Shutdown);
        assert!(
            elapsed < Duration::from_millis(200),
            "shutdown_rex_stream took too long to terminate child: {elapsed:?}"
        );
        assert_eq!(ACTIVE_REX_STREAM_PID.load(Ordering::Acquire), 0);
        // Verify child process is no longer alive (kill(pid, 0) fails with ESRCH).
        assert_ne!(unsafe { kill(child_pid, 0) }, 0);
    }

    #[test]
    fn decodes_utf16_surrogate_pairs_and_skips_nested_strings() {
        let json = r#"{"nested":{"deep":"\"escaped\" and \uD83D\uDE80","target":"wrong"},"arr":["one","two",{"target":"also wrong"}],"target":"\uD83D\uDE80 Build"}"#;
        assert_eq!(
            extract_string_field(json, "target").as_deref(),
            Some("🚀 Build")
        );

        // Escaped key name at top level still matches.
        let escaped_key_json = r#"{"\u006cabel":"\uD83D\uDE80 Deploy \u2713"}"#;
        assert_eq!(
            extract_string_field(escaped_key_json, "label").as_deref(),
            Some("🚀 Deploy ✓")
        );

        // Lone surrogates degrade safely to replacement characters rather than dropping/panicking.
        let lone_json = r#"{"a":"\uD83D lone","b":"\uDE80 lone"}"#;
        assert_eq!(extract_string_field(lone_json, "a").as_deref(), Some("\u{FFFD} lone"));
        assert_eq!(extract_string_field(lone_json, "b").as_deref(), Some("\u{FFFD} lone"));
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
