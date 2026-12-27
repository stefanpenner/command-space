pub mod atomic_fs;
pub mod frecency;
pub mod matcher;
pub mod priority;

use std::collections::HashMap;
use std::sync::Arc;

pub use matcher::{utf16_match_ranges, AppEntry, FuzzyRanker, LaunchTarget, RankedMatch};

/// Panel visibility from `spec/Launcher.tla` (`panel \in {"Hidden", "Visible"}`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelVisibility {
    Hidden,
    Visible,
}

/// Events corresponding 1:1 to actions in `spec/Launcher.tla`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// `HotkeyToggleOn` / `HotkeyToggleOff`
    HotkeyPressed,
    /// `Escape`
    Escape,
    /// `UserClickOutside` / `DelayedResignKey(e)` carrying the `show_epoch`
    /// that was active when this window session began.
    ResignKey { show_epoch: u64 },
    /// `TypeQuery(q)`
    QueryChanged(String),
    /// `MoveDown`
    MoveDown,
    /// `MoveUp`
    MoveUp,
    /// Direct row click followed by confirm
    SelectAndConfirm(usize),
    /// Select a row without confirming launch (e.g. when opening its context menu)
    SelectRow(usize),
    /// Adjust user priority for an entry (0 resets to default)
    SetPriority { id: String, priority: i32 },
    /// Adjust user priority for the currently selected entry by a signed delta (e.g. +1 / -1)
    AdjustSelectedPriority(i32),
    /// `ConfirmLaunch`
    Confirm,
    /// `ApplyScan(s)` from background filesystem scanner
    ScanCompleted { ver: u64, apps: Vec<AppEntry> },
    /// Live Rex tab/session updates from `rex events`
    RexTabsUpdated { ver: u64, tabs: Vec<AppEntry> },
}

/// Side effects executed by the thin macOS AppKit shell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    ShowPanel { show_epoch: u64 },
    /// `restore_previous_app`: true on Escape/ToggleOff, false on LaunchApp/ResignKey
    /// so launching hands off directly to the target app without an extra hide bounce.
    HidePanel { restore_previous_app: bool },
    Render,
    LaunchApp(Arc<AppEntry>),
    SavePriorities(HashMap<String, i32>),
}

/// 1:1 Rust realization of the TLC-verified state machine in `spec/Launcher.tla`.
pub struct LauncherMachine {
    panel: PanelVisibility,
    show_epoch: u64,
    query: String,
    query_gen: u64,
    results: Vec<RankedMatch>,
    selected_idx: Option<usize>,
    app_catalog: Vec<Arc<AppEntry>>,
    rex_catalog: Vec<Arc<AppEntry>>,
    index_catalog: Vec<Arc<AppEntry>>,
    index_ver: u64,
    rex_ver: u64,
    priorities: HashMap<String, i32>,
    ranker: FuzzyRanker,
}

impl LauncherMachine {
    pub fn new(initial_catalog: Vec<AppEntry>, initial_ver: u64) -> Self {
        Self::with_priorities(initial_catalog, initial_ver, HashMap::new())
    }

    pub fn with_priorities(
        initial_catalog: Vec<AppEntry>,
        initial_ver: u64,
        mut priorities: HashMap<String, i32>,
    ) -> Self {
        priorities.retain(|id, prio| !id.is_empty() && *prio != 0);
        let mut catalog: Vec<Arc<AppEntry>> = initial_catalog.into_iter().map(Arc::new).collect();
        catalog.sort_unstable_by(|a, b| a.name_lower.cmp(&b.name_lower).then_with(|| a.id.cmp(&b.id)));
        let machine = Self {
            panel: PanelVisibility::Hidden,
            show_epoch: 0,
            query: String::new(),
            query_gen: 0,
            results: Vec::new(),
            selected_idx: None,
            app_catalog: catalog.clone(),
            rex_catalog: Vec::new(),
            index_catalog: catalog,
            index_ver: initial_ver,
            rex_ver: 0,
            priorities,
            ranker: FuzzyRanker::default(),
        };
        machine.assert_invariants();
        machine
    }

    fn rebuild_merged_catalog(&mut self) {
        let mut merged = Vec::with_capacity(self.app_catalog.len() + self.rex_catalog.len());
        merged.extend(self.app_catalog.iter().cloned());
        merged.extend(self.rex_catalog.iter().cloned());
        merged.sort_unstable_by(|a, b| a.name_lower.cmp(&b.name_lower).then_with(|| a.id.cmp(&b.id)));
        self.index_catalog = merged;
    }

    pub fn panel(&self) -> PanelVisibility {
        self.panel
    }

    pub fn show_epoch(&self) -> u64 {
        self.show_epoch
    }

    pub fn query(&self) -> &str {
        &self.query
    }

    pub fn query_gen(&self) -> u64 {
        self.query_gen
    }

    pub fn results(&self) -> &[RankedMatch] {
        &self.results
    }

    pub fn catalog(&self) -> &[Arc<AppEntry>] {
        &self.index_catalog
    }

    pub fn selected_idx(&self) -> Option<usize> {
        self.selected_idx
    }

    pub fn index_ver(&self) -> u64 {
        self.index_ver
    }

    pub fn priority_of(&self, id: &str) -> i32 {
        self.priorities.get(id).copied().unwrap_or(0)
    }

    pub fn priorities(&self) -> &HashMap<String, i32> {
        &self.priorities
    }

    pub fn match_indices_for(&mut self, entry: &AppEntry) -> Vec<u32> {
        self.ranker.match_indices(&self.query, entry)
    }

    /// Runtime assertion of the core TLA+ safety invariants (`SelectionInBounds`).
    fn assert_invariants(&self) {
        match self.panel {
            PanelVisibility::Hidden => {
                debug_assert!(self.selected_idx.is_none());
                debug_assert!(self.query.is_empty());
                debug_assert!(self.results.is_empty());
            }
            PanelVisibility::Visible => {
                if self.results.is_empty() {
                    debug_assert!(self.selected_idx.is_none());
                } else {
                    debug_assert!(matches!(self.selected_idx, Some(i) if i < self.results.len()));
                }
            }
        }
    }

    fn hide_panel(&mut self) {
        self.panel = PanelVisibility::Hidden;
        if !self.query.is_empty() {
            self.query.clear();
            self.query_gen = self.query_gen.wrapping_add(1);
        }
        self.results.clear();
        self.selected_idx = None;
    }

    fn recompute_results_reset_selection(&mut self) {
        self.results =
            self.ranker
                .rank_and_filter(&self.query, &self.index_catalog, &self.priorities);
        self.selected_idx = if self.results.is_empty() {
            None
        } else {
            Some(0)
        };
    }

    /// Mirrors `PreserveSelection(old_res, old_idx, new_res)` in `spec/Launcher.tla`.
    fn preserve_selection(
        old_results: &[RankedMatch],
        old_idx: Option<usize>,
        new_results: &[RankedMatch],
    ) -> Option<usize> {
        if new_results.is_empty() {
            return None;
        }
        if let Some(idx) = old_idx {
            if let Some(prev) = old_results.get(idx) {
                if let Some(pos) = new_results.iter().position(|r| r.app.id == prev.app.id) {
                    return Some(pos);
                }
                return Some(idx.min(new_results.len() - 1));
            }
        }
        Some(0)
    }

    pub fn handle(&mut self, event: Event) -> Vec<Effect> {
        let mut effects = Vec::new();
        let prev_ver = self.index_ver;

        match event {
            Event::HotkeyPressed => match self.panel {
                PanelVisibility::Hidden => {
                    self.panel = PanelVisibility::Visible;
                    self.show_epoch = self.show_epoch.saturating_add(1);
                    if !self.query.is_empty() {
                        self.query.clear();
                        self.query_gen = self.query_gen.wrapping_add(1);
                    }
                    self.recompute_results_reset_selection();
                    effects.push(Effect::ShowPanel {
                        show_epoch: self.show_epoch,
                    });
                }
                PanelVisibility::Visible => {
                    self.hide_panel();
                    effects.push(Effect::HidePanel {
                        restore_previous_app: true,
                    });
                }
            },

            Event::Escape => {
                if self.panel == PanelVisibility::Visible {
                    self.hide_panel();
                    effects.push(Effect::HidePanel {
                        restore_previous_app: true,
                    });
                }
            }

            Event::ResignKey { show_epoch } => {
                // TLA+ `StaleResignCannotCloseFreshPanel`:
                // Only dismiss if the panel is visible AND the resign belongs to the current epoch.
                if self.panel == PanelVisibility::Visible && show_epoch == self.show_epoch {
                    self.hide_panel();
                    effects.push(Effect::HidePanel {
                        restore_previous_app: false,
                    });
                }
            }

            Event::QueryChanged(new_query) => {
                if self.panel == PanelVisibility::Visible && new_query != self.query {
                    self.query = new_query;
                    self.query_gen = self.query_gen.wrapping_add(1);
                    self.recompute_results_reset_selection();
                    effects.push(Effect::Render);
                }
            }

            Event::MoveDown => {
                if self.panel == PanelVisibility::Visible && !self.results.is_empty() {
                    let next = match self.selected_idx {
                        Some(i) => (i + 1) % self.results.len(),
                        None => 0,
                    };
                    self.selected_idx = Some(next);
                    effects.push(Effect::Render);
                }
            }

            Event::MoveUp => {
                if self.panel == PanelVisibility::Visible && !self.results.is_empty() {
                    let next = match self.selected_idx {
                        Some(0) | None => self.results.len() - 1,
                        Some(i) => i - 1,
                    };
                    self.selected_idx = Some(next);
                    effects.push(Effect::Render);
                }
            }

            Event::SelectAndConfirm(idx) => {
                if self.panel == PanelVisibility::Visible && idx < self.results.len() {
                    self.selected_idx = Some(idx);
                    effects.extend(self.confirm_selected());
                }
            }

            Event::SelectRow(idx) => {
                if self.panel == PanelVisibility::Visible
                    && idx < self.results.len()
                    && self.selected_idx != Some(idx)
                {
                    self.selected_idx = Some(idx);
                    effects.push(Effect::Render);
                }
            }

            Event::SetPriority { id, priority } => {
                effects.extend(self.apply_priority(&id, priority));
            }

            Event::AdjustSelectedPriority(delta) => {
                if self.panel == PanelVisibility::Visible && delta != 0 {
                    if let Some(matched) = self.selected_idx.and_then(|i| self.results.get(i)) {
                        if !matches!(matched.app.target, LaunchTarget::RexRun { .. }) {
                            let id = matched.app.id.clone();
                            let next_priority = matched.priority.saturating_add(delta);
                            effects.extend(self.apply_priority(&id, next_priority));
                        }
                    }
                }
            }

            Event::Confirm => {
                if self.panel == PanelVisibility::Visible {
                    effects.extend(self.confirm_selected());
                }
            }

            Event::ScanCompleted { ver, apps } => {
                // TLA+ `IndexMonotonic`: ignore stale/out-of-order scans.
                if ver > self.index_ver {
                    self.app_catalog = apps.into_iter().map(Arc::new).collect();
                    self.index_ver = ver;
                    self.rebuild_merged_catalog();
                    if self.panel == PanelVisibility::Visible {
                        let old_results = std::mem::take(&mut self.results);
                        let old_idx = self.selected_idx;
                        let new_results = self.ranker.rank_and_filter(
                            &self.query,
                            &self.index_catalog,
                            &self.priorities,
                        );
                        self.selected_idx =
                            Self::preserve_selection(&old_results, old_idx, &new_results);
                        self.results = new_results;
                        effects.push(Effect::Render);
                    }
                }
            }

            Event::RexTabsUpdated { ver, tabs } => {
                if ver > self.rex_ver {
                    self.rex_catalog = tabs.into_iter().map(Arc::new).collect();
                    self.rex_ver = ver;
                    self.rebuild_merged_catalog();
                    if self.panel == PanelVisibility::Visible {
                        let old_results = std::mem::take(&mut self.results);
                        let old_idx = self.selected_idx;
                        let new_results = self.ranker.rank_and_filter(
                            &self.query,
                            &self.index_catalog,
                            &self.priorities,
                        );
                        self.selected_idx =
                            Self::preserve_selection(&old_results, old_idx, &new_results);
                        self.results = new_results;
                        effects.push(Effect::Render);
                    }
                }
            }
        }

        debug_assert!(self.index_ver >= prev_ver);
        self.assert_invariants();
        effects
    }

    fn apply_priority(&mut self, id: &str, priority: i32) -> Vec<Effect> {
        let mut effects = Vec::new();
        if id.is_empty() {
            return effects;
        }
        let prev = self.priority_of(id);
        if prev != priority {
            if priority == 0 {
                self.priorities.remove(id);
            } else {
                self.priorities.insert(id.to_string(), priority);
            }
            if self.panel == PanelVisibility::Visible {
                let old_results = std::mem::take(&mut self.results);
                let old_idx = self.selected_idx;
                let new_results = self.ranker.rank_and_filter(
                    &self.query,
                    &self.index_catalog,
                    &self.priorities,
                );
                self.selected_idx = new_results
                    .iter()
                    .position(|r| r.app.id == id)
                    .or_else(|| Self::preserve_selection(&old_results, old_idx, &new_results));
                self.results = new_results;
                effects.push(Effect::Render);
            }
            effects.push(Effect::SavePriorities(self.priorities.clone()));
        }
        effects
    }

    fn confirm_selected(&mut self) -> Vec<Effect> {
        let Some(idx) = self.selected_idx else {
            return Vec::new();
        };
        let Some(target) = self.results.get(idx).map(|r| Arc::clone(&r.app)) else {
            return Vec::new();
        };

        // TLA+ `LaunchAlwaysHidesPanel`: hide immediately before opening app.
        self.hide_panel();

        vec![
            Effect::HidePanel {
                restore_previous_app: false,
            },
            Effect::LaunchApp(target),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn app(name: &str) -> AppEntry {
        let path = PathBuf::from(format!("/Applications/{name}.app"));
        AppEntry::new(
            path.to_string_lossy().into_owned(),
            name.to_string(),
            path,
            "/Applications".to_string(),
        )
    }

    fn sample_catalog() -> Vec<AppEntry> {
        vec![
            app("Visual Studio Code"),
            app("Safari"),
            app("Slack"),
            app("Terminal"),
            app("Ghostty"),
        ]
    }

    #[test]
    fn hotkey_toggles_and_increments_show_epoch() {
        let mut m = LauncherMachine::new(sample_catalog(), 1);
        assert_eq!(m.panel(), PanelVisibility::Hidden);

        let fx = m.handle(Event::HotkeyPressed);
        assert_eq!(m.panel(), PanelVisibility::Visible);
        assert_eq!(m.show_epoch(), 1);
        assert_eq!(m.selected_idx(), Some(0));
        assert_eq!(fx, vec![Effect::ShowPanel { show_epoch: 1 }]);

        let fx = m.handle(Event::HotkeyPressed);
        assert_eq!(m.panel(), PanelVisibility::Hidden);
        assert_eq!(m.selected_idx(), None);
        assert_eq!(
            fx,
            vec![Effect::HidePanel {
                restore_previous_app: true
            }]
        );

        let fx = m.handle(Event::HotkeyPressed);
        assert_eq!(m.show_epoch(), 2);
        assert_eq!(fx, vec![Effect::ShowPanel { show_epoch: 2 }]);
    }

    #[test]
    fn stale_resign_key_cannot_close_fresh_panel() {
        let mut m = LauncherMachine::new(sample_catalog(), 1);
        m.handle(Event::HotkeyPressed); // epoch 1
        m.handle(Event::Escape); // hidden
        m.handle(Event::HotkeyPressed); // epoch 2

        let fx = m.handle(Event::ResignKey { show_epoch: 1 });
        assert!(fx.is_empty());
        assert_eq!(m.panel(), PanelVisibility::Visible);

        let fx = m.handle(Event::ResignKey { show_epoch: 2 });
        assert_eq!(
            fx,
            vec![Effect::HidePanel {
                restore_previous_app: false
            }]
        );
        assert_eq!(m.panel(), PanelVisibility::Hidden);
    }

    #[test]
    fn fuzzy_match_and_confirm_launches_and_hides_without_reordering() {
        let mut m = LauncherMachine::new(sample_catalog(), 1);
        m.handle(Event::HotkeyPressed);
        m.handle(Event::QueryChanged("vsc".into()));

        assert_eq!(m.results().len(), 1);
        assert_eq!(m.results()[0].app.name, "Visual Studio Code");

        let fx = m.handle(Event::Confirm);
        assert_eq!(m.panel(), PanelVisibility::Hidden);
        assert_eq!(fx.len(), 2);
        assert_eq!(
            fx[0],
            Effect::HidePanel {
                restore_previous_app: false
            }
        );
        assert!(matches!(&fx[1], Effect::LaunchApp(a) if a.name == "Visual Studio Code"));

        // Reopening preserves deterministic alphabetical order (no frecency boost).
        m.handle(Event::HotkeyPressed);
        assert_eq!(m.results()[0].app.name, "Ghostty");
    }

    #[test]
    fn out_of_order_scans_never_regress_index_version() {
        let mut m = LauncherMachine::new(sample_catalog(), 1);
        m.handle(Event::HotkeyPressed);

        let mut newer = sample_catalog();
        newer.push(app("Zed"));
        m.handle(Event::ScanCompleted {
            ver: 3,
            apps: newer,
        });
        assert_eq!(m.index_ver(), 3);
        assert_eq!(m.results().len(), 6);

        let fx = m.handle(Event::ScanCompleted {
            ver: 2,
            apps: vec![app("Safari")],
        });
        assert!(fx.is_empty());
        assert_eq!(m.index_ver(), 3);
        assert_eq!(m.results().len(), 6);
    }

    #[test]
    fn background_scan_preserves_highlighted_app_and_clamps_on_removal() {
        let mut m = LauncherMachine::new(sample_catalog(), 1);
        m.handle(Event::HotkeyPressed);
        m.handle(Event::MoveDown); // Safari
        m.handle(Event::MoveDown); // Slack
        assert_eq!(m.results()[m.selected_idx().unwrap()].app.name, "Slack");

        let mut with_aaa = sample_catalog();
        with_aaa.push(app("AAA"));
        m.handle(Event::ScanCompleted {
            ver: 2,
            apps: with_aaa,
        });
        assert_eq!(m.results()[m.selected_idx().unwrap()].app.name, "Slack");

        m.handle(Event::ScanCompleted {
            ver: 3,
            apps: vec![app("Safari")],
        });
        assert_eq!(m.selected_idx(), Some(0));
        assert_eq!(m.results()[0].app.name, "Safari");

        m.handle(Event::ScanCompleted {
            ver: 4,
            apps: vec![],
        });
        assert_eq!(m.selected_idx(), None);
    }

    #[test]
    fn navigation_wraps_cleanly() {
        let mut m = LauncherMachine::new(vec![app("Alpha"), app("Beta")], 1);
        m.handle(Event::HotkeyPressed);
        assert_eq!(m.selected_idx(), Some(0));
        m.handle(Event::MoveUp);
        assert_eq!(m.selected_idx(), Some(1));
        m.handle(Event::MoveDown);
        assert_eq!(m.selected_idx(), Some(0));
    }

    #[test]
    fn rex_tabs_merge_with_apps_without_clobbering_either_source() {
        let mut m = LauncherMachine::new(vec![app("Safari"), app("Notes")], 1);
        m.handle(Event::HotkeyPressed);

        let rex_tab = AppEntry::new_with_target(
            "rex:session:1:window:1".into(),
            "Bazel delta".into(),
            PathBuf::from("/Applications/Rex.app"),
            "Rex · starlift-flywheel".into(),
            LaunchTarget::RexWindow {
                session_id: "session:1".into(),
                window_id: "window:1".into(),
                block_id: None,
                app_path: PathBuf::from("/Applications/Rex.app"),
            },
        );
        m.handle(Event::RexTabsUpdated {
            ver: 1,
            tabs: vec![rex_tab],
        });
        assert_eq!(m.results().len(), 3);

        // App scan must keep Rex tabs intact.
        m.handle(Event::ScanCompleted {
            ver: 2,
            apps: vec![app("Safari")],
        });
        assert_eq!(m.results().len(), 2);

        m.handle(Event::QueryChanged("baz".into()));
        assert_eq!(m.results().len(), 1);
        assert_eq!(m.results()[0].app.name, "Bazel delta");
        assert!(matches!(
            m.results()[0].app.target,
            LaunchTarget::RexWindow { .. }
        ));
    }

    #[test]
    fn bang_command_autocompletes_rex_panes_and_offers_new_pane() {
        let mut m = LauncherMachine::new(vec![app("Rex"), app("Safari")], 1);
        let rex_tab = AppEntry::new_with_target(
            "rex:session:1:window:1".into(),
            "Bazel delta".into(),
            PathBuf::from("/Applications/Rex.app"),
            "Rex · starlift-flywheel".into(),
            LaunchTarget::RexWindow {
                session_id: "session:1".into(),
                window_id: "window:1".into(),
                block_id: None,
                app_path: PathBuf::from("/Applications/Rex.app"),
            },
        );
        m.handle(Event::RexTabsUpdated {
            ver: 1,
            tabs: vec![rex_tab],
        });
        m.handle(Event::HotkeyPressed);

        // Bare "!" lists existing Rex tabs/panes.
        m.handle(Event::QueryChanged("!".into()));
        assert_eq!(m.results().len(), 1);
        assert_eq!(m.results()[0].app.name, "Bazel delta");

        // "!baz" autocompletes existing "Bazel delta" first, with "baz (new pane)" second.
        m.handle(Event::QueryChanged("!baz".into()));
        assert_eq!(m.results().len(), 2);
        assert_eq!(m.results()[0].app.name, "Bazel delta");
        assert!(matches!(
            m.results()[0].app.target,
            LaunchTarget::RexWindow { .. }
        ));
        assert_eq!(m.results()[1].app.name, "baz");
        assert!(matches!(
            m.results()[1].app.target,
            LaunchTarget::RexRun { .. }
        ));

        // "!agy" has no existing Rex match, so "agy (new pane)" is #1.
        m.handle(Event::QueryChanged("!agy".into()));
        assert_eq!(m.results().len(), 1);
        assert_eq!(m.results()[0].app.name, "agy");
        assert_eq!(m.results()[0].app.subtitle, "Rex · new pane");
        assert!(matches!(
            &m.results()[0].app.target,
            LaunchTarget::RexRun { command, .. } if command == "agy"
        ));

        let fx = m.handle(Event::Confirm);
        assert_eq!(m.panel(), PanelVisibility::Hidden);
        assert_eq!(fx.len(), 2);
        assert!(matches!(
            &fx[1],
            Effect::LaunchApp(a) if matches!(&a.target, LaunchTarget::RexRun { command, .. } if command == "agy")
        ));
    }

    #[test]
    fn set_priority_reorders_live_results_and_tracks_adjusted_entry() {
        let mut m = LauncherMachine::new(
            vec![
                app("Chrome Remote Desktop"),
                app("Chrome Remote Desktop Host Uninstaller"),
                app("Google Chrome"),
                app("Chirp"),
            ],
            1,
        );
        m.handle(Event::HotkeyPressed);
        m.handle(Event::QueryChanged("chr".into()));
        assert_eq!(m.results()[0].app.name, "Chrome Remote Desktop");

        let chrome_id = m
            .results()
            .iter()
            .find(|r| r.app.name == "Google Chrome")
            .unwrap()
            .app
            .id
            .clone();

        let fx = m.handle(Event::SetPriority {
            id: chrome_id.clone(),
            priority: 1,
        });
        assert_eq!(m.results()[0].app.name, "Google Chrome");
        assert_eq!(m.selected_idx(), Some(0));
        assert!(fx.iter().any(|e| matches!(e, Effect::Render)));
        assert!(fx
            .iter()
            .any(|e| matches!(e, Effect::SavePriorities(map) if map.get(&chrome_id) == Some(&1))));

        // Resetting back to 0 restores default fuzzy order and removes from map.
        let fx_reset = m.handle(Event::SetPriority {
            id: chrome_id.clone(),
            priority: 0,
        });
        assert_eq!(m.results()[0].app.name, "Chrome Remote Desktop");
        assert!(fx_reset
            .iter()
            .any(|e| matches!(e, Effect::SavePriorities(map) if !map.contains_key(&chrome_id))));
    }

    #[test]
    fn adjust_selected_priority_moves_highlighted_entry_up_and_down() {
        let mut m = LauncherMachine::new(
            vec![
                app("Chrome Remote Desktop"),
                app("Chrome Remote Desktop Host Uninstaller"),
                app("Google Chrome"),
                app("Chirp"),
            ],
            1,
        );
        m.handle(Event::HotkeyPressed);
        m.handle(Event::QueryChanged("chr".into()));

        // Navigate down to Google Chrome (index 2).
        m.handle(Event::MoveDown);
        m.handle(Event::MoveDown);
        assert_eq!(m.results()[m.selected_idx().unwrap()].app.name, "Google Chrome");

        // Option+Up (+1) promotes Google Chrome straight to #1 and keeps it selected.
        let fx = m.handle(Event::AdjustSelectedPriority(1));
        assert_eq!(m.selected_idx(), Some(0));
        assert_eq!(m.results()[0].app.name, "Google Chrome");
        assert_eq!(m.results()[0].priority, 1);
        assert!(fx.iter().any(|e| matches!(e, Effect::Render)));
        assert!(fx.iter().any(|e| matches!(e, Effect::SavePriorities(_))));

        // Option+Down (-1) returns it to 0 and keeps it selected in its original spot.
        m.handle(Event::AdjustSelectedPriority(-1));
        assert_eq!(m.results()[m.selected_idx().unwrap()].app.name, "Google Chrome");
        assert_eq!(m.results()[m.selected_idx().unwrap()].priority, 0);
        assert_eq!(m.results()[0].app.name, "Chrome Remote Desktop");
    }

    #[test]
    fn query_gen_stays_stable_across_arrow_navigation_and_increments_on_query_change() {
        let mut m = LauncherMachine::new(
            vec![app("Alpha"), app("Beta"), app("Gamma"), app("Delta")],
            1,
        );
        m.handle(Event::HotkeyPressed);
        let g0 = m.query_gen();

        m.handle(Event::MoveDown);
        m.handle(Event::MoveDown);
        m.handle(Event::MoveUp);
        assert_eq!(m.query_gen(), g0, "arrow navigation must not bump query_gen");

        m.handle(Event::QueryChanged("a".into()));
        let g1 = m.query_gen();
        assert_ne!(g1, g0, "query change must bump query_gen");

        m.handle(Event::MoveDown);
        assert_eq!(m.query_gen(), g1, "arrow navigation under active query must not bump query_gen");

        m.handle(Event::Escape);
        assert_ne!(m.query_gen(), g1, "clearing non-empty query on hide must bump query_gen");
    }
}
