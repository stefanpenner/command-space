pub mod frecency;
pub mod matcher;

use std::collections::HashMap;
use std::sync::Arc;

pub use matcher::{AppEntry, FuzzyRanker, LaunchTarget, RankedMatch};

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
    PersistFrecency,
}

/// 1:1 Rust realization of the TLC-verified state machine in `spec/Launcher.tla`.
pub struct LauncherMachine {
    panel: PanelVisibility,
    show_epoch: u64,
    query: String,
    results: Vec<RankedMatch>,
    selected_idx: Option<usize>,
    frecency: HashMap<String, u32>,
    app_catalog: Vec<Arc<AppEntry>>,
    rex_catalog: Vec<Arc<AppEntry>>,
    index_catalog: Vec<Arc<AppEntry>>,
    index_ver: u64,
    rex_ver: u64,
    ranker: FuzzyRanker,
}

impl LauncherMachine {
    pub fn new(
        initial_catalog: Vec<AppEntry>,
        initial_ver: u64,
        frecency: HashMap<String, u32>,
    ) -> Self {
        let mut catalog: Vec<Arc<AppEntry>> = initial_catalog.into_iter().map(Arc::new).collect();
        catalog.sort_unstable_by(|a, b| a.name_lower.cmp(&b.name_lower).then_with(|| a.id.cmp(&b.id)));
        let machine = Self {
            panel: PanelVisibility::Hidden,
            show_epoch: 0,
            query: String::new(),
            results: Vec::new(),
            selected_idx: None,
            frecency,
            app_catalog: catalog.clone(),
            rex_catalog: Vec::new(),
            index_catalog: catalog,
            index_ver: initial_ver,
            rex_ver: 0,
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

    pub fn frecency(&self) -> &HashMap<String, u32> {
        &self.frecency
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
        self.query.clear();
        self.results.clear();
        self.selected_idx = None;
    }

    fn recompute_results_reset_selection(&mut self) {
        self.results =
            self.ranker
                .rank_and_filter(&self.query, &self.index_catalog, &self.frecency);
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
                    self.query.clear();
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
                            &self.frecency,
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
                            &self.frecency,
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

    fn confirm_selected(&mut self) -> Vec<Effect> {
        let Some(idx) = self.selected_idx else {
            return Vec::new();
        };
        let Some(target) = self.results.get(idx).map(|r| Arc::clone(&r.app)) else {
            return Vec::new();
        };

        let persist = !matches!(target.target, LaunchTarget::RexRun { .. });
        if persist {
            let entry = self.frecency.entry(target.id.clone()).or_insert(0);
            *entry = entry.saturating_add(1);
        }

        // TLA+ `LaunchAlwaysHidesPanel`: hide immediately before opening app.
        self.hide_panel();

        let mut effects = vec![
            Effect::HidePanel {
                restore_previous_app: false,
            },
            Effect::LaunchApp(target),
        ];
        if persist {
            effects.push(Effect::PersistFrecency);
        }
        effects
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
        let mut m = LauncherMachine::new(sample_catalog(), 1, HashMap::new());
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
        let mut m = LauncherMachine::new(sample_catalog(), 1, HashMap::new());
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
    fn fuzzy_match_and_confirm_updates_frecency_and_hides() {
        let mut m = LauncherMachine::new(sample_catalog(), 1, HashMap::new());
        m.handle(Event::HotkeyPressed);
        m.handle(Event::QueryChanged("vsc".into()));

        assert_eq!(m.results().len(), 1);
        assert_eq!(m.results()[0].app.name, "Visual Studio Code");

        let fx = m.handle(Event::Confirm);
        assert_eq!(m.panel(), PanelVisibility::Hidden);
        assert_eq!(
            fx[0],
            Effect::HidePanel {
                restore_previous_app: false
            }
        );
        assert!(matches!(&fx[1], Effect::LaunchApp(a) if a.name == "Visual Studio Code"));
        assert_eq!(fx[2], Effect::PersistFrecency);

        m.handle(Event::HotkeyPressed);
        assert_eq!(m.results()[0].app.name, "Visual Studio Code");
    }

    #[test]
    fn out_of_order_scans_never_regress_index_version() {
        let mut m = LauncherMachine::new(sample_catalog(), 1, HashMap::new());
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
        let mut m = LauncherMachine::new(sample_catalog(), 1, HashMap::new());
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
        let mut m = LauncherMachine::new(vec![app("Alpha"), app("Beta")], 1, HashMap::new());
        m.handle(Event::HotkeyPressed);
        assert_eq!(m.selected_idx(), Some(0));
        m.handle(Event::MoveUp);
        assert_eq!(m.selected_idx(), Some(1));
        m.handle(Event::MoveDown);
        assert_eq!(m.selected_idx(), Some(0));
    }

    #[test]
    fn rex_tabs_merge_with_apps_without_clobbering_either_source() {
        let mut m = LauncherMachine::new(vec![app("Safari"), app("Notes")], 1, HashMap::new());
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
        let mut m = LauncherMachine::new(vec![app("Rex"), app("Safari")], 1, HashMap::new());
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
}
