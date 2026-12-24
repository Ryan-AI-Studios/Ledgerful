//! Auto-tuner for semantic indexing concurrency.
//!
//! Resolves how many rayon threads to use for AST parsing and how many concurrent
//! embedding requests to issue against the local model. Distinguishes between
//! CPU-bound work (parse), which scales with logical cores, and network-bound
//! work (embed), which is capped to avoid overwhelming the local ONNX server
//! (see commit `90da256` — embedding callsites crashed at 16+ concurrent).
//!
//! Precedence: CLI override (`-j`) > `[semantic].concurrency` config > auto.
//! Auto uses [`std::thread::available_parallelism`] so cgroup/affinity limits
//! are respected under WSL, Docker, and CI containers.

use crate::config::model::SemanticConfig;
use std::num::NonZeroUsize;

/// Resolved thread counts for semantic indexing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResolvedConcurrency {
    /// Threads for CPU-bound AST parsing (rayon pool size).
    pub parse_threads: NonZeroUsize,
    /// Source trace for parse threads.
    pub parse_source: ConcurrencySource,
    /// Max concurrent embedding requests in flight.
    pub embed_threads: NonZeroUsize,
    /// Source trace for embed threads.
    pub embed_source: ConcurrencySource,
    /// Max resolved embed cap.
    pub embed_cap: NonZeroUsize,
    /// Source trace for embed cap.
    pub cap_source: ConcurrencySource,
    /// Requested embed threads before clamping to the cap.
    pub requested_embed_threads: NonZeroUsize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConcurrencySource {
    Cli,
    ConfigParse,
    ConfigEmbed,
    ConfigEmbedCap,
    ConfigLegacy,
    ConfigLocalModel,
    Default,
    Auto,
}

impl std::fmt::Display for ConcurrencySource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cli => write!(f, "CLI (-j)"),
            Self::ConfigParse => write!(f, "[semantic].parse_concurrency"),
            Self::ConfigEmbed => write!(f, "[semantic].embed_concurrency"),
            Self::ConfigEmbedCap => write!(f, "[semantic].embed_concurrency_cap"),
            Self::ConfigLegacy => write!(f, "[semantic].concurrency (legacy)"),
            Self::ConfigLocalModel => write!(f, "[local_model].concurrency"),
            Self::Default => write!(f, "default"),
            Self::Auto => write!(f, "auto-detected"),
        }
    }
}

/// Options controlling the auto-tuner.
#[derive(Debug, Clone, Copy)]
pub struct ResolveOptions {
    /// Upper bound on concurrent embed requests. Defaults to 4.
    pub embed_cap: NonZeroUsize,
    /// Source trace for the cap.
    pub cap_source: ConcurrencySource,
    /// Override for the "auto" branch. `None` reads
    /// [`std::thread::available_parallelism`].
    pub available_parallelism: Option<NonZeroUsize>,
}

impl Default for ResolveOptions {
    fn default() -> Self {
        Self {
            embed_cap: NonZeroUsize::new(DEFAULT_EMBED_CAP)
                .expect("DEFAULT_EMBED_CAP must be non-zero"),
            cap_source: ConcurrencySource::Default,
            available_parallelism: None,
        }
    }
}

/// Default cap on concurrent embed requests. Picked to stay below the local
/// ONNX server's crash threshold (see commit `90da256`).
pub const DEFAULT_EMBED_CAP: usize = 4;

/// Resolve parse/embed thread counts and cap given the split config model,
/// optional CLI overrides, and tuning options.
pub fn resolve_split_semantic_concurrency(
    cli_override: Option<usize>,
    config: &SemanticConfig,
    legacy_local_concurrency: Option<usize>,
    opts: ResolveOptions,
) -> ResolvedConcurrency {
    // 1. Resolve Cap
    let (embed_cap, cap_source) = if let Some(cap) = config.semantic_embed_concurrency_cap() {
        (
            NonZeroUsize::new(cap).unwrap_or(NonZeroUsize::new(1).unwrap()),
            ConcurrencySource::ConfigEmbedCap,
        )
    } else {
        (opts.embed_cap, opts.cap_source)
    };

    // 2. Resolve Parse Threads
    let (parse_threads, parse_source) = if let Some(cli) = cli_override.filter(|n| *n > 0) {
        (NonZeroUsize::new(cli).unwrap(), ConcurrencySource::Cli)
    } else if let Some(parse) = config.semantic_parse_concurrency() {
        (
            NonZeroUsize::new(parse).unwrap(),
            ConcurrencySource::ConfigParse,
        )
    } else if let Some(legacy) = config.semantic_concurrency() {
        tracing::warn!(
            "Use of deprecated configuration field [semantic].concurrency. Please use parse_concurrency and embed_concurrency instead."
        );
        (
            NonZeroUsize::new(legacy).unwrap(),
            ConcurrencySource::ConfigLegacy,
        )
    } else if let Some(local) = legacy_local_concurrency.filter(|n| *n > 0) {
        (
            NonZeroUsize::new(local).unwrap(),
            ConcurrencySource::ConfigLocalModel,
        )
    } else {
        let auto_val = opts.available_parallelism.map_or(1, |n| n.get()).max(1);
        (
            NonZeroUsize::new(auto_val).unwrap(),
            ConcurrencySource::Auto,
        )
    };

    // 3. Resolve Embed Threads
    let (embed_threads, embed_source) = if let Some(cli) = cli_override.filter(|n| *n > 0) {
        (NonZeroUsize::new(cli).unwrap(), ConcurrencySource::Cli)
    } else if let Some(embed) = config.semantic_embed_concurrency() {
        (
            NonZeroUsize::new(embed).unwrap(),
            ConcurrencySource::ConfigEmbed,
        )
    } else if let Some(legacy) = config.semantic_concurrency() {
        (
            NonZeroUsize::new(legacy).unwrap(),
            ConcurrencySource::ConfigLegacy,
        )
    } else {
        let default_val = DEFAULT_EMBED_CAP.max(1);
        (
            NonZeroUsize::new(default_val).unwrap(),
            ConcurrencySource::Default,
        )
    };

    // Clamp effective embed threads to the resolved cap
    let final_embed = std::cmp::min(embed_threads, embed_cap);

    ResolvedConcurrency {
        parse_threads,
        parse_source,
        embed_threads: final_embed,
        embed_source,
        embed_cap,
        cap_source,
        requested_embed_threads: embed_threads,
    }
}

/// Legacy resolver wrapping the split implementation for compatibility.
pub fn resolve_semantic_concurrency(
    cli_override: Option<usize>,
    config_value: Option<usize>,
    opts: ResolveOptions,
) -> ResolvedConcurrency {
    let config = SemanticConfig {
        concurrency: config_value,
        ..Default::default()
    };
    resolve_split_semantic_concurrency(cli_override, &config, None, opts)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nz(n: usize) -> NonZeroUsize {
        NonZeroUsize::new(n).expect("test value must be non-zero")
    }

    #[test]
    fn cli_override_wins_over_config() {
        let opts = ResolveOptions {
            available_parallelism: Some(nz(32)),
            ..Default::default()
        };
        let config = SemanticConfig {
            parse_concurrency: Some(16),
            embed_concurrency: Some(8),
            ..Default::default()
        };
        let r = resolve_split_semantic_concurrency(Some(2), &config, None, opts);
        assert_eq!(r.parse_threads.get(), 2);
        assert_eq!(r.parse_source, ConcurrencySource::Cli);
        assert_eq!(r.embed_threads.get(), 2);
        assert_eq!(r.embed_source, ConcurrencySource::Cli);
    }

    #[test]
    fn split_field_overrides_legacy() {
        let opts = ResolveOptions {
            available_parallelism: Some(nz(32)),
            ..Default::default()
        };
        let config = SemanticConfig {
            concurrency: Some(6),
            parse_concurrency: Some(12),
            embed_concurrency: Some(3),
            ..Default::default()
        };
        let r = resolve_split_semantic_concurrency(None, &config, None, opts);
        assert_eq!(r.parse_threads.get(), 12);
        assert_eq!(r.parse_source, ConcurrencySource::ConfigParse);
        assert_eq!(r.embed_threads.get(), 3);
        assert_eq!(r.embed_source, ConcurrencySource::ConfigEmbed);
    }

    #[test]
    fn parse_and_embed_resolve_independently() {
        let opts = ResolveOptions {
            available_parallelism: Some(nz(32)),
            ..Default::default()
        };
        let config = SemanticConfig {
            parse_concurrency: Some(24),
            ..Default::default()
        };
        let r = resolve_split_semantic_concurrency(None, &config, None, opts);
        assert_eq!(r.parse_threads.get(), 24);
        assert_eq!(r.parse_source, ConcurrencySource::ConfigParse);
        assert_eq!(r.embed_threads.get(), 4); // DEFAULT_EMBED_CAP
        assert_eq!(r.embed_source, ConcurrencySource::Default);
    }

    #[test]
    fn embed_defaults_to_4_when_unset() {
        let opts = ResolveOptions::default();
        let config = SemanticConfig::default();
        let r = resolve_split_semantic_concurrency(None, &config, None, opts);
        assert_eq!(r.embed_threads.get(), 4);
        assert_eq!(r.embed_source, ConcurrencySource::Default);
    }

    #[test]
    fn custom_embed_cap_is_respected() {
        let opts = ResolveOptions {
            available_parallelism: Some(nz(32)),
            embed_cap: nz(2),
            cap_source: ConcurrencySource::Default,
        };
        let config = SemanticConfig {
            embed_concurrency_cap: Some(16),
            embed_concurrency: Some(8),
            ..Default::default()
        };
        let r = resolve_split_semantic_concurrency(None, &config, None, opts);
        assert_eq!(r.embed_cap.get(), 16);
        assert_eq!(r.embed_threads.get(), 8);
    }
}
