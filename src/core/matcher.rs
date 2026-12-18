use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32String};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppEntry {
    /// Canonical identifier (normalized path string).
    pub id: String,
    /// Display name shown in the launcher (e.g. "Visual Studio Code").
    pub name: String,
    /// Pre-lowercased name for zero-allocation deterministic sorting.
    pub name_lower: String,
    /// Pre-converted UTF-32 haystack so keystrokes avoid UTF-8 -> UTF-32 conversion.
    pub name_utf32: Utf32String,
    /// Path to the `.app` bundle.
    pub path: PathBuf,
    /// Compact directory label (e.g. "/Applications").
    pub subtitle: String,
}

impl AppEntry {
    pub fn new(id: String, name: String, path: PathBuf, subtitle: String) -> Self {
        let name_lower = name.to_lowercase();
        let name_utf32 = Utf32String::from(name.as_str());
        Self {
            id,
            name,
            name_lower,
            name_utf32,
            path,
            subtitle,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RankedMatch {
    pub app: Arc<AppEntry>,
    pub score: u32,
}

pub struct FuzzyRanker {
    matcher: Matcher,
    scratch: Vec<(u32, u32, usize)>,
}

impl Default for FuzzyRanker {
    fn default() -> Self {
        Self {
            matcher: Matcher::new(Config::DEFAULT),
            scratch: Vec::with_capacity(256),
        }
    }
}

impl FuzzyRanker {
    /// Mirrors `RankAndFilter(q, cat, frec)` in `spec/Launcher.tla`.
    /// Pre-converted UTF-32 haystacks + reusable scratch buffer keep per-keystroke
    /// matching in the tens-of-microseconds range with zero String/PathBuf clones.
    pub fn rank_and_filter(
        &mut self,
        query: &str,
        catalog: &[Arc<AppEntry>],
        frecency: &HashMap<String, u32>,
    ) -> Vec<RankedMatch> {
        let trimmed = query.trim();
        self.scratch.clear();

        if trimmed.is_empty() {
            for (idx, app) in catalog.iter().enumerate() {
                let frec = frecency.get(&app.id).copied().unwrap_or(0);
                self.scratch.push((frec, frec, idx));
            }
            self.scratch.sort_unstable_by(|a, b| {
                let app_a = &catalog[a.2];
                let app_b = &catalog[b.2];
                b.1.cmp(&a.1)
                    .then_with(|| app_a.name_lower.cmp(&app_b.name_lower))
                    .then_with(|| app_a.id.cmp(&app_b.id))
            });
        } else {
            let pattern = Pattern::parse(trimmed, CaseMatching::Smart, Normalization::Smart);
            for (idx, app) in catalog.iter().enumerate() {
                let haystack = app.name_utf32.slice(..);
                if let Some(match_score) = pattern.score(haystack, &mut self.matcher) {
                    let frec = frecency.get(&app.id).copied().unwrap_or(0);
                    let boosted = match_score.saturating_add(frec.min(64).saturating_mul(6));
                    self.scratch.push((boosted, frec, idx));
                }
            }
            self.scratch.sort_unstable_by(|a, b| {
                let app_a = &catalog[a.2];
                let app_b = &catalog[b.2];
                b.0.cmp(&a.0)
                    .then_with(|| b.1.cmp(&a.1))
                    .then_with(|| app_a.name.len().cmp(&app_b.name.len()))
                    .then_with(|| app_a.name_lower.cmp(&app_b.name_lower))
                    .then_with(|| app_a.id.cmp(&app_b.id))
            });
        }

        self.scratch
            .iter()
            .map(|&(score, _, idx)| RankedMatch {
                app: Arc::clone(&catalog[idx]),
                score,
            })
            .collect()
    }
}
