//! # `chronos.toml` Policy Schema, Security Validation & `globset` Compilation
//!
//! Loads `<workspace_root>/chronos.toml` (or an explicit `--config <path>`) with:
//! - non-symlink/reparse & canonical workspace containment validation
//! - `<= 256 KiB` size cap (enforced both by metadata and bounded read)
//! - strict `schema_version = 1` + `#[serde(deny_unknown_fields)]` on all structs
//! - linear-time `globset` compilation (`literal_separator(true)`)
//! - deterministic layer overlap checks (`priority` disambiguation; ties fail load)
//! - structural caps (`<= 64` layers, `<= 128` forbidden imports, `<= 64` threshold overrides).

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;

use anyhow::{anyhow, bail, Context, Result};
use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use serde::{Deserialize, Serialize};

use crate::quality_gate::QualityGateMode;

use super::overlap::detect_static_layer_overlaps;
pub use super::config_fs::{load_policy, load_policy_from_path};

/// Default policy file name at the workspace root.
pub const DEFAULT_POLICY_FILENAME: &str = "chronos.toml";
/// Supported `chronos.toml` schema version.
pub const SUPPORTED_SCHEMA_VERSION: u32 = 1;
/// Hard byte-size cap for `chronos.toml` (`256 KiB`).
pub const MAX_POLICY_BYTES: u64 = 256 * 1024;
/// Maximum number of `[layers.<name>]` entries allowed.
pub const MAX_LAYERS: usize = 64;
/// Maximum number of `[[forbidden_imports]]` entries allowed.
pub const MAX_FORBIDDEN_IMPORTS: usize = 128;
/// Maximum number of `[[thresholds.overrides]]` entries allowed.
pub const MAX_THRESHOLD_OVERRIDES: usize = 64;

/// Enforcement mode matching `QualityGateMode`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicyMode {
    #[default]
    Standard,
    Strict,
    Advisory,
}

impl PolicyMode {
    pub fn into_quality_gate_mode(self) -> QualityGateMode {
        match self {
            Self::Standard => QualityGateMode::Standard,
            Self::Strict => QualityGateMode::Strict,
            Self::Advisory => QualityGateMode::Advisory,
        }
    }

    pub fn from_quality_gate_mode(mode: QualityGateMode) -> Self {
        match mode {
            QualityGateMode::Standard => Self::Standard,
            QualityGateMode::Strict => Self::Strict,
            QualityGateMode::Advisory => Self::Advisory,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::Strict => "strict",
            Self::Advisory => "advisory",
        }
    }
}

/// Severity level for architecture policy rules.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicySeverity {
    Info,
    Warning,
    #[default]
    Error,
}

impl PolicySeverity {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Warning => "warning",
            Self::Error => "error",
        }
    }
}

/// Top-level `[policy]` settings.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PolicySettings {
    #[serde(default)]
    pub default_mode: PolicyMode,
    #[serde(default)]
    pub exclude: Vec<String>,
}

/// Layer boundary rule (`[layers.<name>]`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LayerRule {
    pub paths: Vec<String>,
    #[serde(default)]
    pub allow_deps: Option<Vec<String>>,
    #[serde(default)]
    pub deny_deps: Option<Vec<String>>,
    #[serde(default)]
    pub allow_unlayered: Option<bool>,
    #[serde(default)]
    pub transitive: bool,
    #[serde(default)]
    pub priority: Option<u32>,
    #[serde(default = "default_error_severity")]
    pub severity: PolicySeverity,
    #[serde(default)]
    pub message: Option<String>,
}

/// Forbidden import rule (`[[forbidden_imports]]`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ForbiddenImportRule {
    pub id: String,
    pub from: Vec<String>,
    pub deny: Vec<String>,
    #[serde(default)]
    pub allow: Vec<String>,
    #[serde(default = "default_error_severity")]
    pub severity: PolicySeverity,
    #[serde(default)]
    pub message: Option<String>,
}

/// Shared optional metric thresholds for `[thresholds]` and `[[thresholds.overrides]]`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThresholdRule {
    #[serde(default)]
    pub max_cyclomatic: Option<u32>,
    #[serde(default)]
    pub max_fan_in: Option<u32>,
    #[serde(default)]
    pub max_fan_out: Option<u32>,
    #[serde(default)]
    pub max_loop_depth: Option<u32>,
    #[serde(default)]
    pub max_transitive_loop_depth: Option<u32>,
    #[serde(default)]
    pub max_cognitive_load: Option<f64>,
    #[serde(default)]
    pub max_file_loc: Option<usize>,
    #[serde(default)]
    pub min_line_coverage_pct: Option<f64>,
    #[serde(default)]
    pub skip_tests: Option<bool>,
    #[serde(default)]
    pub severity: Option<PolicySeverity>,
}

impl ThresholdRule {
    fn has_any_metric(&self) -> bool {
        self.max_cyclomatic.is_some()
            || self.max_fan_in.is_some()
            || self.max_fan_out.is_some()
            || self.max_loop_depth.is_some()
            || self.max_transitive_loop_depth.is_some()
            || self.max_cognitive_load.is_some()
            || self.max_file_loc.is_some()
            || self.min_line_coverage_pct.is_some()
    }
}

/// Path-scoped threshold override (`[[thresholds.overrides]]`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThresholdOverride {
    pub paths: Vec<String>,
    #[serde(default)]
    pub max_cyclomatic: Option<u32>,
    #[serde(default)]
    pub max_fan_in: Option<u32>,
    #[serde(default)]
    pub max_fan_out: Option<u32>,
    #[serde(default)]
    pub max_loop_depth: Option<u32>,
    #[serde(default)]
    pub max_transitive_loop_depth: Option<u32>,
    #[serde(default)]
    pub max_cognitive_load: Option<f64>,
    #[serde(default)]
    pub max_file_loc: Option<usize>,
    #[serde(default)]
    pub min_line_coverage_pct: Option<f64>,
    #[serde(default)]
    pub skip_tests: Option<bool>,
    #[serde(default)]
    pub severity: Option<PolicySeverity>,
}

impl ThresholdOverride {
    fn as_rule(&self) -> ThresholdRule {
        ThresholdRule {
            max_cyclomatic: self.max_cyclomatic,
            max_fan_in: self.max_fan_in,
            max_fan_out: self.max_fan_out,
            max_loop_depth: self.max_loop_depth,
            max_transitive_loop_depth: self.max_transitive_loop_depth,
            max_cognitive_load: self.max_cognitive_load,
            max_file_loc: self.max_file_loc,
            min_line_coverage_pct: self.min_line_coverage_pct,
            skip_tests: self.skip_tests,
            severity: self.severity,
        }
    }
}

/// `[thresholds]` section holding global defaults plus `[[thresholds.overrides]]`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThresholdsConfig {
    #[serde(default)]
    pub max_cyclomatic: Option<u32>,
    #[serde(default)]
    pub max_fan_in: Option<u32>,
    #[serde(default)]
    pub max_fan_out: Option<u32>,
    #[serde(default)]
    pub max_loop_depth: Option<u32>,
    #[serde(default)]
    pub max_transitive_loop_depth: Option<u32>,
    #[serde(default)]
    pub max_cognitive_load: Option<f64>,
    #[serde(default)]
    pub max_file_loc: Option<usize>,
    #[serde(default)]
    pub min_line_coverage_pct: Option<f64>,
    #[serde(default)]
    pub skip_tests: Option<bool>,
    #[serde(default)]
    pub severity: Option<PolicySeverity>,
    #[serde(default)]
    pub overrides: Vec<ThresholdOverride>,
}

impl ThresholdsConfig {
    fn base_rule(&self) -> ThresholdRule {
        ThresholdRule {
            max_cyclomatic: self.max_cyclomatic,
            max_fan_in: self.max_fan_in,
            max_fan_out: self.max_fan_out,
            max_loop_depth: self.max_loop_depth,
            max_transitive_loop_depth: self.max_transitive_loop_depth,
            max_cognitive_load: self.max_cognitive_load,
            max_file_loc: self.max_file_loc,
            min_line_coverage_pct: self.min_line_coverage_pct,
            skip_tests: self.skip_tests,
            severity: self.severity,
        }
    }
}

/// Full deserialized `chronos.toml` schema (`schema_version = 1`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PolicyConfig {
    pub schema_version: u32,
    #[serde(default)]
    pub policy: PolicySettings,
    #[serde(default)]
    pub layers: BTreeMap<String, LayerRule>,
    #[serde(default)]
    pub forbidden_imports: Vec<ForbiddenImportRule>,
    #[serde(default)]
    pub thresholds: ThresholdsConfig,
}

/// Layer dependency policy compiled for fast evaluation.
#[derive(Debug, Clone)]
pub enum LayerDepMode {
    AllowList(HashSet<String>),
    DenyList(HashSet<String>),
    Unconstrained,
}

/// Compiled layer boundary rule.
#[derive(Debug, Clone)]
pub struct CompiledLayer {
    pub name: String,
    pub patterns: Vec<String>,
    pub matcher: GlobSet,
    pub dep_mode: LayerDepMode,
    pub allow_unlayered: bool,
    pub transitive: bool,
    pub priority: u32,
    pub severity: PolicySeverity,
    pub message: Option<String>,
}

impl CompiledLayer {
    /// Return `true` when a dependency from `self` to `target_layer` is permitted.
    pub fn allows_dependency(&self, target_layer: Option<&str>) -> bool {
        if target_layer == Some(self.name.as_str()) {
            return match &self.dep_mode {
                LayerDepMode::DenyList(denied) => !denied.contains(&self.name),
                LayerDepMode::AllowList(_) | LayerDepMode::Unconstrained => true,
            };
        }
        match (&self.dep_mode, target_layer) {
            (LayerDepMode::Unconstrained, _) => true,
            (LayerDepMode::AllowList(allowed), Some(target)) => allowed.contains(target),
            (LayerDepMode::DenyList(denied), Some(target)) => !denied.contains(target),
            (LayerDepMode::AllowList(_), None) | (LayerDepMode::DenyList(_), None) => {
                self.allow_unlayered
            }
        }
    }
}

/// Compiled forbidden import rule.
#[derive(Debug, Clone)]
pub struct CompiledForbiddenImport {
    pub id: String,
    pub from: GlobSet,
    pub deny: GlobSet,
    pub allow: GlobSet,
    pub severity: PolicySeverity,
    pub message: Option<String>,
}

/// Compiled path-scoped threshold override.
#[derive(Debug, Clone)]
pub struct CompiledThresholdOverride {
    pub paths: GlobSet,
    pub rule: ThresholdRule,
}

/// Resolved per-file thresholds pairing each active limit with its effective severity.
#[derive(Debug, Clone)]
pub struct EffectiveThresholds {
    pub max_cyclomatic: Option<(u32, PolicySeverity)>,
    pub max_fan_in: Option<(u32, PolicySeverity)>,
    pub max_fan_out: Option<(u32, PolicySeverity)>,
    pub max_loop_depth: Option<(u32, PolicySeverity)>,
    pub max_transitive_loop_depth: Option<(u32, PolicySeverity)>,
    pub max_cognitive_load: Option<(f64, PolicySeverity)>,
    pub max_file_loc: Option<(usize, PolicySeverity)>,
    pub min_line_coverage_pct: Option<(f64, PolicySeverity)>,
    pub skip_tests: bool,
}

impl EffectiveThresholds {
    pub fn is_empty(&self) -> bool {
        self.max_cyclomatic.is_none()
            && self.max_fan_in.is_none()
            && self.max_fan_out.is_none()
            && self.max_loop_depth.is_none()
            && self.max_transitive_loop_depth.is_none()
            && self.max_cognitive_load.is_none()
            && self.max_file_loc.is_none()
            && self.min_line_coverage_pct.is_none()
    }

    fn apply_rule(&mut self, rule: &ThresholdRule, default_sev: PolicySeverity) {
        let sev = rule.severity.unwrap_or(default_sev);
        if let Some(s) = rule.skip_tests {
            self.skip_tests = s;
        }
        if !rule.has_any_metric() {
            if let Some(override_sev) = rule.severity {
                self.set_all_severities(override_sev);
            }
            return;
        }
        if let Some(v) = rule.max_cyclomatic { self.max_cyclomatic = Some((v, sev)); }
        if let Some(v) = rule.max_fan_in { self.max_fan_in = Some((v, sev)); }
        if let Some(v) = rule.max_fan_out { self.max_fan_out = Some((v, sev)); }
        if let Some(v) = rule.max_loop_depth { self.max_loop_depth = Some((v, sev)); }
        if let Some(v) = rule.max_transitive_loop_depth {
            self.max_transitive_loop_depth = Some((v, sev));
        }
        if let Some(v) = rule.max_cognitive_load { self.max_cognitive_load = Some((v, sev)); }
        if let Some(v) = rule.max_file_loc { self.max_file_loc = Some((v, sev)); }
        if let Some(v) = rule.min_line_coverage_pct {
            self.min_line_coverage_pct = Some((v, sev));
        }
    }

    fn set_all_severities(&mut self, sev: PolicySeverity) {
        macro_rules! set_sev {
            ($field:expr) => {
                if let Some((v, _)) = $field {
                    $field = Some((v, sev));
                }
            };
        }
        set_sev!(self.max_cyclomatic);
        set_sev!(self.max_fan_in);
        set_sev!(self.max_fan_out);
        set_sev!(self.max_loop_depth);
        set_sev!(self.max_transitive_loop_depth);
        set_sev!(self.max_cognitive_load);
        set_sev!(self.max_file_loc);
        set_sev!(self.min_line_coverage_pct);
    }
}

/// Validated and compiled `chronos.toml` policy ready for fast linear-time matching.
#[derive(Debug, Clone)]
pub struct CompiledPolicy {
    pub settings: PolicySettings,
    pub exclude: GlobSet,
    pub layers: Vec<CompiledLayer>,
    pub layer_by_name: BTreeMap<String, usize>,
    pub forbidden_imports: Vec<CompiledForbiddenImport>,
    pub base_thresholds: ThresholdRule,
    pub threshold_overrides: Vec<CompiledThresholdOverride>,
}

impl CompiledPolicy {
    /// Validate and compile a parsed `PolicyConfig`.
    pub fn compile(cfg: PolicyConfig) -> Result<Self> {
        if cfg.schema_version != SUPPORTED_SCHEMA_VERSION {
            bail!(
                "Unsupported chronos.toml schema_version={} (expected {})",
                cfg.schema_version,
                SUPPORTED_SCHEMA_VERSION
            );
        }
        if cfg.layers.len() > MAX_LAYERS {
            bail!(
                "chronos.toml exceeds max layers cap: {} > {}",
                cfg.layers.len(),
                MAX_LAYERS
            );
        }
        if cfg.forbidden_imports.len() > MAX_FORBIDDEN_IMPORTS {
            bail!(
                "chronos.toml exceeds max forbidden_imports cap: {} > {}",
                cfg.forbidden_imports.len(),
                MAX_FORBIDDEN_IMPORTS
            );
        }
        if cfg.thresholds.overrides.len() > MAX_THRESHOLD_OVERRIDES {
            bail!(
                "chronos.toml exceeds max thresholds.overrides cap: {} > {}",
                cfg.thresholds.overrides.len(),
                MAX_THRESHOLD_OVERRIDES
            );
        }

        let exclude = compile_glob_set(&cfg.policy.exclude, "policy.exclude")?;
        let layer_names: HashSet<&str> = cfg.layers.keys().map(String::as_str).collect();

        let mut layers = Vec::with_capacity(cfg.layers.len());
        let mut layer_by_name = BTreeMap::new();
        for (name, rule) in &cfg.layers {
            let trimmed = name.trim();
            if trimmed.is_empty() || trimmed != name {
                bail!("Invalid layer name '{name}' (must be non-empty without surrounding whitespace)");
            }
            if rule.paths.is_empty() {
                bail!("Layer '{name}' must specify at least one glob pattern in `paths`");
            }
            if rule.allow_deps.is_some() && rule.deny_deps.is_some() {
                bail!("Layer '{name}' cannot set both `allow_deps` and `deny_deps`");
            }
            let matcher = compile_glob_set(&rule.paths, &format!("layers.{name}.paths"))?;
            let (dep_mode, default_unlayered) = match (&rule.allow_deps, &rule.deny_deps) {
                (Some(allowed), None) => {
                    validate_layer_refs(name, "allow_deps", allowed, &layer_names)?;
                    (LayerDepMode::AllowList(allowed.iter().cloned().collect()), false)
                }
                (None, Some(denied)) => {
                    validate_layer_refs(name, "deny_deps", denied, &layer_names)?;
                    (LayerDepMode::DenyList(denied.iter().cloned().collect()), true)
                }
                (None, None) => (LayerDepMode::Unconstrained, true),
                (Some(_), Some(_)) => unreachable!(),
            };
            let idx = layers.len();
            layer_by_name.insert(name.clone(), idx);
            layers.push(CompiledLayer {
                name: name.clone(),
                patterns: rule.paths.iter().map(|p| normalize_glob_pattern(p)).collect(),
                matcher,
                dep_mode,
                allow_unlayered: rule.allow_unlayered.unwrap_or(default_unlayered),
                transitive: rule.transitive,
                priority: rule.priority.unwrap_or(0),
                severity: rule.severity,
                message: rule.message.clone(),
            });
        }

        // Detect static overlaps between equal-priority layers before evaluation.
        detect_static_layer_overlaps(&layers)?;

        let mut seen_ids: HashSet<String> = HashSet::new();
        let mut forbidden_imports = Vec::with_capacity(cfg.forbidden_imports.len());
        for (i, rule) in cfg.forbidden_imports.iter().enumerate() {
            let id = rule.id.trim();
            if id.is_empty() {
                bail!("forbidden_imports[{i}].id must be non-empty");
            }
            if !seen_ids.insert(id.to_string()) {
                bail!("Duplicate forbidden_imports id '{id}'");
            }
            if rule.from.is_empty() {
                bail!("forbidden_imports '{id}' must specify non-empty `from` globs");
            }
            if rule.deny.is_empty() {
                bail!("forbidden_imports '{id}' must specify non-empty `deny` globs");
            }
            forbidden_imports.push(CompiledForbiddenImport {
                id: id.to_string(),
                from: compile_glob_set(&rule.from, &format!("forbidden_imports.{id}.from"))?,
                deny: compile_glob_set(&rule.deny, &format!("forbidden_imports.{id}.deny"))?,
                allow: compile_glob_set(&rule.allow, &format!("forbidden_imports.{id}.allow"))?,
                severity: rule.severity,
                message: rule.message.clone(),
            });
        }

        let base_thresholds = cfg.thresholds.base_rule();
        validate_threshold_rule(&base_thresholds, "thresholds")?;

        let mut threshold_overrides = Vec::with_capacity(cfg.thresholds.overrides.len());
        for (i, ov) in cfg.thresholds.overrides.iter().enumerate() {
            if ov.paths.is_empty() {
                bail!("thresholds.overrides[{i}] must specify non-empty `paths`");
            }
            let rule = ov.as_rule();
            validate_threshold_rule(&rule, &format!("thresholds.overrides[{i}]"))?;
            threshold_overrides.push(CompiledThresholdOverride {
                paths: compile_glob_set(&ov.paths, &format!("thresholds.overrides[{i}].paths"))?,
                rule,
            });
        }

        Ok(Self {
            settings: cfg.policy,
            exclude,
            layers,
            layer_by_name,
            forbidden_imports,
            base_thresholds,
            threshold_overrides,
        })
    }

    pub fn is_excluded(&self, file_rel: &str) -> bool {
        self.exclude.is_match(file_rel)
    }

    /// Classify `file_rel` into a single layer, failing on equal-priority overlap ties.
    pub fn resolve_layer(&self, file_rel: &str) -> Result<Option<&CompiledLayer>> {
        let mut best: Option<&CompiledLayer> = None;
        let mut tied: Vec<&str> = Vec::new();
        for layer in &self.layers {
            if !layer.matcher.is_match(file_rel) {
                continue;
            }
            match best {
                None => {
                    best = Some(layer);
                    tied.clear();
                    tied.push(&layer.name);
                }
                Some(curr) if layer.priority > curr.priority => {
                    best = Some(layer);
                    tied.clear();
                    tied.push(&layer.name);
                }
                Some(curr) if layer.priority == curr.priority => {
                    tied.push(&layer.name);
                }
                Some(_) => {}
            }
        }
        if tied.len() > 1 {
            bail!(
                "Ambiguous layer overlap for '{file_rel}': layers [{}] share priority {}",
                tied.join(", "),
                best.map_or(0, |l| l.priority)
            );
        }
        Ok(best)
    }

    /// Verify no concrete file path matches multiple layers with tied priority.
    pub fn validate_files(&self, files: &[String]) -> Result<()> {
        for f in files {
            if !self.is_excluded(f) {
                let _ = self.resolve_layer(f)?;
            }
        }
        Ok(())
    }

    /// Compute effective merged thresholds for `file_rel`.
    pub fn effective_thresholds(&self, file_rel: &str) -> EffectiveThresholds {
        let base_sev = self.base_thresholds.severity.unwrap_or(PolicySeverity::Warning);
        let mut eff = EffectiveThresholds {
            max_cyclomatic: None,
            max_fan_in: None,
            max_fan_out: None,
            max_loop_depth: None,
            max_transitive_loop_depth: None,
            max_cognitive_load: None,
            max_file_loc: None,
            min_line_coverage_pct: None,
            skip_tests: self.base_thresholds.skip_tests.unwrap_or(true),
        };
        eff.apply_rule(&self.base_thresholds, base_sev);
        for ov in &self.threshold_overrides {
            if ov.paths.is_match(file_rel) {
                eff.apply_rule(&ov.rule, base_sev);
            }
        }
        eff
    }
}

/// Wrapper distinguishing "no default `chronos.toml`" from a loaded, compiled policy.
#[derive(Debug, Clone)]
pub struct LoadedPolicy {
    pub policy_loaded: bool,
    pub path: Option<PathBuf>,
    pub compiled: Option<CompiledPolicy>,
}

impl LoadedPolicy {
    pub fn none() -> Self {
        Self {
            policy_loaded: false,
            path: None,
            compiled: None,
        }
    }

    pub fn mode(&self) -> PolicyMode {
        self.compiled
            .as_ref()
            .map_or(PolicyMode::Standard, |c| c.settings.default_mode)
    }

    pub fn path_display(&self) -> Option<String> {
        self.path.as_ref().map(|p| p.to_string_lossy().replace('\\', "/"))
    }
}

/// Parse and compile raw TOML text (shared by tests and `load_policy`).
pub fn parse_and_compile_toml(text: &str) -> Result<CompiledPolicy> {
    let config: PolicyConfig = toml::from_str(text).context("TOML parse error in chronos.toml")?;
    CompiledPolicy::compile(config)
}

fn default_error_severity() -> PolicySeverity {
    PolicySeverity::Error
}

fn normalize_glob_pattern(raw: &str) -> String {
    let mut s = raw.trim().replace('\\', "/");
    while let Some(rest) = s.strip_prefix("./") {
        s = rest.to_string();
    }
    s
}

fn compile_glob_set(patterns: &[String], label: &str) -> Result<GlobSet> {
    let mut builder = GlobSetBuilder::new();
    for raw in patterns {
        let norm = normalize_glob_pattern(raw);
        if norm.is_empty() {
            bail!("Empty glob pattern in `{label}`");
        }
        let glob = GlobBuilder::new(&norm)
            .literal_separator(true)
            .build()
            .map_err(|e| anyhow!("Invalid glob '{raw}' in `{label}`: {e}"))?;
        builder.add(glob);
    }
    builder
        .build()
        .map_err(|e| anyhow!("Failed to compile globset for `{label}`: {e}"))
}

fn validate_layer_refs(
    layer_name: &str,
    field: &str,
    refs: &[String],
    known_layers: &HashSet<&str>,
) -> Result<()> {
    for target in refs {
        if !known_layers.contains(target.as_str()) {
            bail!("Layer '{layer_name}' references unknown layer '{target}' in `{field}`");
        }
    }
    Ok(())
}

fn validate_threshold_rule(rule: &ThresholdRule, label: &str) -> Result<()> {
    if let Some(cog) = rule.max_cognitive_load {
        if !cog.is_finite() || cog < 0.0 {
            bail!("{label}.max_cognitive_load must be finite and >= 0.0 (got {cog})");
        }
    }
    if let Some(cov) = rule.min_line_coverage_pct {
        if !cov.is_finite() || !(0.0..=100.0).contains(&cov) {
            bail!("{label}.min_line_coverage_pct must be within 0.0..=100.0 (got {cov})");
        }
    }
    Ok(())
}
