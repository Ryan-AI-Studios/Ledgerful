//! Cloud egress policy for completion / ask / MCP child processes (track 0073).
//!
//! # Propagation
//!
//! MCP `run_ledgerful_tool` sets `LEDGERFUL_CLOUD_POLICY=forbidden` on every
//! tool child (unless host `LEDGERFUL_MCP_ALLOW_CLOUD_EGRESS=1|true`) plus
//! `LEDGERFUL_NON_INTERACTIVE=1`. Children resolve policy via [`CloudPolicy::from_env`].
//!
//! # Caller matrix (Forbidden vs Allowed)
//!
//! | Caller | Policy |
//! |---|---|
//! | MCP tool spawn (all tools) | Forbidden unless host opt-in |
//! | MCP `ask` child | Forbidden (inherits marker) |
//! | CLI `ask --backend local` | Local only; a failure never goes to the cloud (0747) |
//! | CLI `ask --backend gemini` / openrouter / ollama_cloud | Allowed |
//! | CLI `ask` default (no backend) | unchanged legacy |
//! | Semantic extract (`--fast`) | Forbidden when env marker set |
//! | Intent drafter (commit-msg hook) | Loopback only by construction (0614 D3): never enters the cloud cascade |
//! | Bridge CLI spawn | Not HTTP policy; allowlist (M2) |
//!
//! Under Forbidden: zero cloud on complete*, provider chain Local-only,
//! direct Gemini blocked, non-interactive degrade→Gemini blocked.
//!
//! # Offline flag (0614 D2)
//!
//! A truthy `LEDGERFUL_NO_NETWORK` forces Forbidden before anything else is
//! consulted (neither `LEDGERFUL_CLOUD_POLICY` nor the MCP host opt-in can
//! clear it), and every model transport refuses at
//! `crate::local_model::egress::authorize` before DNS or TCP — including
//! endpoints labelled local. Required calls fail with
//! [`model_network_disabled_error`].

use crate::config::machine::AnswersMode;
use crate::config::model::Provider;

/// Structured error code substring used in error messages and MCP clients.
pub const CLOUD_POLICY_FORBIDDEN_CODE: &str = "cloud_policy_forbidden";

/// Host-level opt-in env var that MCP parent reads before spawning children.
pub const MCP_ALLOW_CLOUD_EGRESS_ENV: &str = "LEDGERFUL_MCP_ALLOW_CLOUD_EGRESS";

/// Env var set on MCP children to force zero cloud egress.
pub const CLOUD_POLICY_ENV: &str = "LEDGERFUL_CLOUD_POLICY";

/// Value of [`CLOUD_POLICY_ENV`] that forces Forbidden.
pub const CLOUD_POLICY_FORBIDDEN_VALUE: &str = "forbidden";

/// Reason given when `LEDGERFUL_NO_NETWORK` blocks a model call (0614 D2).
pub const MODEL_NETWORK_DISABLED_MSG: &str =
    "Model network access is disabled by LEDGERFUL_NO_NETWORK.";

/// Why the effective policy is Forbidden.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForbiddenCause {
    /// `LEDGERFUL_NO_NETWORK` is truthy (checked first; nothing clears it).
    NoNetwork,
    /// `LEDGERFUL_CLOUD_POLICY=forbidden` (MCP child marker).
    PolicyEnv,
    /// This machine's answers are `off` or `local` (`machine.toml`). Only a
    /// cloud `--backend` on the command line lifts it.
    Machine,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CloudPolicy {
    /// Cloud fallbacks and direct cloud completions are permitted.
    #[default]
    Allowed,
    /// Zero cloud egress: local-only provider chain; hard error if cloud required.
    Forbidden,
}

impl CloudPolicy {
    /// Resolve policy from process environment.
    ///
    /// `LEDGERFUL_CLOUD_POLICY=forbidden` (case-insensitive) → Forbidden.
    /// Repo config / `.env` cannot clear Forbidden once this marker is set —
    /// only process env is consulted here; MCP parent is the sole writer of
    /// the marker (host opt-in decides whether the marker is set at spawn).
    ///
    /// A truthy `LEDGERFUL_NO_NETWORK` is checked first and always yields
    /// Forbidden (0614 D2).
    pub fn from_env() -> Self {
        if Self::forbidden_cause().is_some() {
            CloudPolicy::Forbidden
        } else {
            CloudPolicy::Allowed
        }
    }

    /// The cause of a Forbidden policy in the current process environment,
    /// or `None` when cloud egress is allowed. `NoNetwork` wins over `PolicyEnv`.
    pub fn forbidden_cause() -> Option<ForbiddenCause> {
        if crate::util::network::network_disabled_from_env() {
            return Some(ForbiddenCause::NoNetwork);
        }
        match std::env::var(CLOUD_POLICY_ENV) {
            Ok(v) if v.trim().eq_ignore_ascii_case(CLOUD_POLICY_FORBIDDEN_VALUE) => {
                Some(ForbiddenCause::PolicyEnv)
            }
            _ => matches!(
                crate::local_model::egress::machine_answers(),
                Some(AnswersMode::Off | AnswersMode::Local)
            )
            .then_some(ForbiddenCause::Machine),
        }
    }

    pub fn is_forbidden(self) -> bool {
        matches!(self, CloudPolicy::Forbidden)
    }

    pub fn is_allowed(self) -> bool {
        matches!(self, CloudPolicy::Allowed)
    }
}

/// True when the host has opted into MCP cloud egress (`1` or `true`, case-insensitive).
pub fn mcp_allow_cloud_egress_from_env() -> bool {
    std::env::var(MCP_ALLOW_CLOUD_EGRESS_ENV)
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false)
}

/// Env pairs to apply to every MCP tool subprocess spawn.
///
/// Always sets `LEDGERFUL_NON_INTERACTIVE=1`. Sets
/// `LEDGERFUL_CLOUD_POLICY=forbidden` unless host allow-cloud opt-in is true.
///
/// When allow-cloud is set, callers must also apply
/// [`mcp_tool_spawn_env_removes`] (or equivalent `Command::env_remove`) so a
/// pre-existing inherited Forbidden marker cannot stick on the child.
pub fn mcp_tool_spawn_env() -> Vec<(String, String)> {
    let mut env = vec![("LEDGERFUL_NON_INTERACTIVE".to_string(), "1".to_string())];
    if !mcp_allow_cloud_egress_from_env() {
        env.push((
            CLOUD_POLICY_ENV.to_string(),
            CLOUD_POLICY_FORBIDDEN_VALUE.to_string(),
        ));
    }
    env
}

/// Env vars that MCP tool spawns must **remove** from the child environment.
///
/// When host `LEDGERFUL_MCP_ALLOW_CLOUD_EGRESS` is set, the Forbidden marker is
/// omitted from set-pairs; it must also be explicitly removed so inheritance
/// cannot leave `LEDGERFUL_CLOUD_POLICY=forbidden` on the child.
pub fn mcp_tool_spawn_env_removes() -> Vec<String> {
    if mcp_allow_cloud_egress_from_env() {
        vec![CLOUD_POLICY_ENV.to_string()]
    } else {
        Vec::new()
    }
}

/// Required-call error under `LEDGERFUL_NO_NETWORK`: exactly
/// `cloud_policy_forbidden: Model network access is disabled by LEDGERFUL_NO_NETWORK.`
pub fn model_network_disabled_error() -> String {
    format!("{CLOUD_POLICY_FORBIDDEN_CODE}: {MODEL_NETWORK_DISABLED_MSG}")
}

/// Build a structured Forbidden error naming the opt-in env var.
///
/// When the cause is `LEDGERFUL_NO_NETWORK`, returns exactly
/// [`model_network_disabled_error`] (the context is dropped: no opt-in clears
/// the offline flag).
pub fn cloud_policy_forbidden_error(context: &str) -> String {
    match CloudPolicy::forbidden_cause() {
        Some(ForbiddenCause::NoNetwork) => return model_network_disabled_error(),
        Some(ForbiddenCause::Machine) => {
            let backup = match crate::local_model::egress::machine_answers() {
                Some(AnswersMode::Local) => {
                    " To allow it as a backup: `ledgerful config models --backup cloud --backup-provider <name>`."
                }
                _ => "",
            };
            return format!(
                "{CLOUD_POLICY_FORBIDDEN_CODE}: {context}. \
                 This machine's model settings do not allow cloud answers. \
                 See `ledgerful config models`, or name a cloud --backend for one command.{backup}"
            );
        }
        Some(ForbiddenCause::PolicyEnv) | None => {}
    }
    format!(
        "{CLOUD_POLICY_FORBIDDEN_CODE}: {context}. \
         Cloud egress is blocked by {CLOUD_POLICY_ENV}={CLOUD_POLICY_FORBIDDEN_VALUE}. \
         Host opt-in: set {MCP_ALLOW_CLOUD_EGRESS_ENV}=1 (MCP parent only; repo config/.env cannot clear Forbidden)."
    )
}

/// Return an error when this machine's cloud answers go to another provider.
pub(crate) fn deny_if_not_pinned(provider: Provider) -> Result<(), String> {
    match crate::local_model::egress::machine_answers() {
        Some(AnswersMode::Cloud {
            provider: pinned, ..
        }) if pinned != provider => Err(format!(
            "{CLOUD_POLICY_FORBIDDEN_CODE}: this machine's cloud answers go to {} only. \
             See `ledgerful config models`, or name a cloud --backend for one command.",
            pinned.display_name()
        )),
        _ => Ok(()),
    }
}

/// Return an error if policy is Forbidden (for direct cloud entrypoints).
pub fn deny_if_forbidden(context: &str) -> Result<(), String> {
    if CloudPolicy::from_env().is_forbidden() {
        Err(cloud_policy_forbidden_error(context))
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    mod env_guard {
        include!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/integration/common/env_guard.rs"
        ));
    }
    use env_guard::TempEnv;

    #[test]
    #[serial_test::serial(env)]
    fn from_env_default_allowed() {
        let _g = TempEnv::remove(CLOUD_POLICY_ENV);
        assert_eq!(CloudPolicy::from_env(), CloudPolicy::Allowed);
    }

    #[test]
    #[serial_test::serial(env)]
    fn from_env_forbidden_case_insensitive() {
        let _g = TempEnv::set(CLOUD_POLICY_ENV, "Forbidden");
        assert_eq!(CloudPolicy::from_env(), CloudPolicy::Forbidden);
    }

    #[test]
    #[serial_test::serial(env)]
    fn mcp_spawn_env_sets_forbidden_and_non_interactive() {
        let _a = TempEnv::remove(MCP_ALLOW_CLOUD_EGRESS_ENV);
        let env = mcp_tool_spawn_env();
        assert!(
            env.iter()
                .any(|(k, v)| k == "LEDGERFUL_NON_INTERACTIVE" && v == "1")
        );
        assert!(
            env.iter()
                .any(|(k, v)| k == CLOUD_POLICY_ENV && v == CLOUD_POLICY_FORBIDDEN_VALUE)
        );
    }

    #[test]
    #[serial_test::serial(env)]
    fn mcp_spawn_env_omits_forbidden_when_allow_cloud() {
        let _a = TempEnv::set(MCP_ALLOW_CLOUD_EGRESS_ENV, "1");
        let env = mcp_tool_spawn_env();
        assert!(
            env.iter()
                .any(|(k, v)| k == "LEDGERFUL_NON_INTERACTIVE" && v == "1")
        );
        assert!(!env.iter().any(|(k, _)| k == CLOUD_POLICY_ENV));
        // When allow-cloud, child must also remove any inherited Forbidden marker.
        let removes = mcp_tool_spawn_env_removes();
        assert!(
            removes.iter().any(|k| k == CLOUD_POLICY_ENV),
            "allow-cloud must env_remove LEDGERFUL_CLOUD_POLICY"
        );
    }

    #[test]
    #[serial_test::serial(env)]
    fn mcp_spawn_env_allow_true_case_insensitive() {
        let _a = TempEnv::set(MCP_ALLOW_CLOUD_EGRESS_ENV, "TRUE");
        let env = mcp_tool_spawn_env();
        assert!(!env.iter().any(|(k, _)| k == CLOUD_POLICY_ENV));
        assert!(mcp_tool_spawn_env_removes().contains(&CLOUD_POLICY_ENV.to_string()));
    }

    #[test]
    #[serial_test::serial(env)]
    fn mcp_spawn_env_removes_empty_when_forbidden() {
        let _a = TempEnv::remove(MCP_ALLOW_CLOUD_EGRESS_ENV);
        assert!(mcp_tool_spawn_env_removes().is_empty());
    }

    /// D2 required-call text (0614): code + sentence, nothing else.
    const NO_NETWORK_FORBIDDEN: &str =
        "cloud_policy_forbidden: Model network access is disabled by LEDGERFUL_NO_NETWORK.";

    /// 0614 DoD-2 (RED): a truthy `LEDGERFUL_NO_NETWORK` forces Forbidden and
    /// the required-call error is exactly the D2 code + sentence.
    #[rstest::rstest]
    #[case::one("1")]
    #[case::true_lower("true")]
    #[case::true_upper("TRUE")]
    #[case::padded(" true ")]
    #[serial_test::serial(env)]
    fn no_network_truthy_spellings_force_forbidden(#[case] value: &str) {
        let _policy = TempEnv::remove(CLOUD_POLICY_ENV);
        let _allow = TempEnv::remove(MCP_ALLOW_CLOUD_EGRESS_ENV);
        let _flag = TempEnv::set(crate::util::network::NO_NETWORK_ENV, value);
        assert_eq!(
            CloudPolicy::from_env(),
            CloudPolicy::Forbidden,
            "LEDGERFUL_NO_NETWORK={value:?} must force Forbidden"
        );
        assert_eq!(
            deny_if_forbidden("direct gemini_complete blocked"),
            Err(NO_NETWORK_FORBIDDEN.to_string())
        );
    }

    /// 0614 DoD-2 (CONTROL): falsy spellings leave the policy Allowed.
    #[rstest::rstest]
    #[case::zero("0")]
    #[case::false_lower("false")]
    #[case::empty("")]
    #[case::yes("yes")]
    #[serial_test::serial(env)]
    fn no_network_falsy_spellings_stay_allowed(#[case] value: &str) {
        let _policy = TempEnv::remove(CLOUD_POLICY_ENV);
        let _flag = TempEnv::set(crate::util::network::NO_NETWORK_ENV, value);
        assert_eq!(CloudPolicy::from_env(), CloudPolicy::Allowed, "{value:?}");
        assert_eq!(deny_if_forbidden("ctx"), Ok(()));
    }

    /// 0614 DoD-2 (RED): the MCP host opt-in and `LEDGERFUL_CLOUD_POLICY`
    /// cannot clear the offline flag.
    #[test]
    #[serial_test::serial(env)]
    fn no_network_overrides_mcp_allow_cloud_egress() {
        let _allow = TempEnv::set(MCP_ALLOW_CLOUD_EGRESS_ENV, "1");
        let _policy = TempEnv::set(CLOUD_POLICY_ENV, "allowed");
        let _flag = TempEnv::set(crate::util::network::NO_NETWORK_ENV, "1");
        // The host opt-in still drops the policy marker from MCP children ...
        assert!(
            !mcp_tool_spawn_env()
                .iter()
                .any(|(k, _)| k == CLOUD_POLICY_ENV)
        );
        // ... but the inherited offline flag keeps every child Forbidden.
        assert_eq!(CloudPolicy::from_env(), CloudPolicy::Forbidden);
        assert_eq!(
            cloud_policy_forbidden_error("local model unreachable; cloud fallback denied"),
            NO_NETWORK_FORBIDDEN
        );
    }

    #[test]
    #[serial_test::serial(env)]
    fn machine_local_or_off_forbids_until_a_cloud_backend_is_named() {
        use crate::local_model::egress;
        let _flag = TempEnv::remove(crate::util::network::NO_NETWORK_ENV);
        let _policy = TempEnv::remove(CLOUD_POLICY_ENV);
        for mode in [AnswersMode::Off, AnswersMode::Local] {
            egress::publish_host_config(
                egress::begin_host_config_load(),
                std::iter::empty(),
                Some(mode),
            );
            assert_eq!(
                CloudPolicy::forbidden_cause(),
                Some(ForbiddenCause::Machine)
            );
            assert!(cloud_policy_forbidden_error("ctx").contains("ledgerful config models"));
            let _explicit = egress::allow_explicit_cloud(Provider::Gemini);
            assert_eq!(CloudPolicy::forbidden_cause(), None);
        }
        let _policy = TempEnv::set(CLOUD_POLICY_ENV, CLOUD_POLICY_FORBIDDEN_VALUE);
        let _explicit = egress::allow_explicit_cloud(Provider::Gemini);
        assert_eq!(
            CloudPolicy::forbidden_cause(),
            Some(ForbiddenCause::PolicyEnv)
        );
        egress::clear_host_config_origins();
    }

    #[test]
    #[serial_test::serial(env)]
    fn forbidden_error_names_code_and_opt_in() {
        // The offline flag replaces the opt-in text (D2); test the policy case.
        let _flag = TempEnv::remove(crate::util::network::NO_NETWORK_ENV);
        let err = cloud_policy_forbidden_error("test context");
        assert!(err.contains(CLOUD_POLICY_FORBIDDEN_CODE));
        assert!(err.contains(MCP_ALLOW_CLOUD_EGRESS_ENV));
        assert!(err.contains(CLOUD_POLICY_ENV));
    }
}
