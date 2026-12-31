//! `ledgerful verify` execution path (0251 extract from `verify/mod.rs`).

use crate::commands::scan::{files_changed_against_work_tree, merge_base_commit};
use crate::commands::verify::VerifyBaseJson;
use crate::output::human::print_verify_plan;
use crate::output::verification::{
    VerificationReporter, dry_run_scope_line, format_assurance_line, print_dry_run_human,
    should_print_suggested_actions,
};
use crate::state::reports::ImpactFreshness;
use crate::state::storage::StorageManager;
use crate::verify::assurance::{
    AssuranceInputs, CHEAP_COMMAND_FAILED_SENTENCE, CHEAP_COMMAND_RECORDED_SENTENCE,
    build_execution_assurance, recorded_commands_are_only_git_version,
};
use crate::verify::engine::{VerificationContext, VerifyEngine};
use crate::verify::plan::{
    VerificationPlan, VerificationStep, VerifyScope, build_plan_from_config,
};
use crate::verify::predictor::{OutcomePredictor, log_unprinted};
use crate::verify::results::{VerificationReport, VerificationResult};
use crate::verify::run_coverage::RunCoverage;
use crate::verify::selection_evidence::{
    PredictionState, SelectionEvidenceInputs, SelectionEvidenceJson, build_selection_evidence,
    prediction_state_for,
};
use crate::verify::suggestions::{generate_suggestions, query_ledger_status};
use crate::verify::timeouts::{cap_auto_step_timeout, manual_timeout, manual_timeout_from_cli};
use miette::Result;
use owo_colors::{OwoColorize, Stream, Style};
use std::env;
use tracing::{debug, warn};

use super::diagnostic::refuse_mixed_verify_diagnostics;

#[path = "capture_ack.rs"]
mod capture_ack;
use capture_ack::{CaptureAck, print_human, root_json};
use std::cell::Cell;

#[path = "fast_outcome.rs"]
mod fast_outcome;
#[path = "verification_origin.rs"]
mod verification_origin;
use super::health::{emit_verify_health_json, execute_verify_health};
use super::mapping::{TestMappingState, explain_test_mappings, step_relevant_to_entity};
use super::pre_push;
pub(crate) use verification_origin::AttemptPayload;
use verification_origin::{
    CaptureAuthority, PlanningCaptureAuthority, emit_verify_dry_run_json, executed_json,
    persist_planning_projection, prepare_executed, refused_json,
};

/// Named options for [`execute_verify`] (0191). Signature flags stay in dispatch.
#[derive(Debug, Clone)]
pub struct ExecuteVerifyOpts {
    pub command: Option<String>,
    pub tx_id: Option<String>,
    pub timeout_secs: Option<u64>,
    pub no_predict: bool,
    pub explain: bool,
    pub entity: Option<String>,
    pub health: bool,
    pub dry_run: bool,
    pub scope: VerifyScope,
    /// `--base-ref`: plan for everything that differs from the merge base of
    /// this ref and `HEAD`. Fast scope only.
    pub base_ref: Option<String>,
    pub auto_index: bool,
    pub allow_full_fallback: bool,
    pub json: bool,
    pub verbose: bool,
}

pub fn execute_verify(opts: ExecuteVerifyOpts) -> Result<()> {
    execute_verify_inner(opts, None)
}

type CaptureStartup<'a> = &'a mut dyn FnMut(&crate::state::layout::Layout) -> Result<()>;

pub(crate) fn execute_verify_with_capture_request(
    opts: ExecuteVerifyOpts,
    startup: CaptureStartup<'_>,
) -> Result<()> {
    execute_verify_inner(opts, Some(startup))
}

pub(crate) fn isolated_capture_preview(capture_requested: bool, dry_run: bool) -> bool {
    capture_requested && dry_run
}

fn execute_verify_inner(
    opts: ExecuteVerifyOpts,
    capture_startup: Option<CaptureStartup<'_>>,
) -> Result<()> {
    let capture_change_evidence = capture_startup.is_some();
    let ExecuteVerifyOpts {
        command: command_str,
        tx_id,
        timeout_secs,
        no_predict,
        explain,
        entity,
        health,
        dry_run,
        scope,
        base_ref,
        auto_index,
        allow_full_fallback,
        json,
        verbose,
    } = opts;
    if capture_change_evidence && health {
        return Err(miette::miette!(
            "--capture-change-evidence cannot be combined with verification diagnostics"
        ));
    }
    if base_ref.is_some() {
        if !scope.is_fast() {
            return Err(miette::miette!(
                "--base-ref needs the fast scope; add `--scope fast` (a run that executes defaults to full)"
            ));
        }
        if command_str.is_some() || health || capture_change_evidence {
            return Err(miette::miette!(
                "--base-ref cannot be combined with a command, --health or --capture-change-evidence"
            ));
        }
    }
    let isolated_preview = isolated_capture_preview(capture_change_evidence, dry_run);
    let capture_budget = capture_change_evidence
        .then(crate::change_evidence::pack_store::capture_budget::CaptureBudget::new);
    let current_dir = env::current_dir()
        .map_err(|e| miette::miette!("Failed to get current directory: {}", e))?;
    use crate::change_evidence::pack_store::capture_session::CaptureSession;
    use crate::state::storage::verification::{CaptureUnavailable, VerificationCaptureCommit};

    let native_layout = capture_budget
        .as_ref()
        .and_then(|_| crate::state::layout::get_layout_with_state_origin().ok());
    let (layout, origin) = match native_layout {
        Some((layout, origin)) => (layout, Some(origin)),
        None => (
            crate::commands::helpers::get_layout_or_cwd_if_not_git()?,
            None,
        ),
    };
    // 0721: the pre-push hook sets the variable. Only then, and only for its
    // plain quick check, is the setting read.
    let pushed_remote = std::env::var_os(crate::verify::runner::PRE_PUSH_ENV).filter(|_| {
        scope.is_fast()
            && base_ref.is_none()
            && command_str.is_none()
            && !(health || dry_run || json || capture_change_evidence)
    });
    let hook_config = pushed_remote
        .as_ref()
        .and_then(|_| crate::config::load::load_config(&layout).ok());
    let pushed_work = match (&pushed_remote, &hook_config) {
        // Configured steps do not use a base, so they run as before.
        (Some(remote), Some(config))
            if config.verify.checks_pushed_commits()
                && build_plan_from_config(&config.verify).is_none() =>
        {
            pre_push::bases_for_push(layout.root.as_std_path(), &remote.to_string_lossy())
        }
        _ => pre_push::PushedWork::default(),
    };
    let pushed = !pushed_work.bases.is_empty();
    let gate_enforce = hook_config
        .as_ref()
        .is_some_and(|config| config.gate.is_enforce());
    // Read before anything else looks at the changes: a comparison that cannot
    // be made is an error, never a clean tree or a fallback.
    let (base_ref, compared) = if pushed {
        let found =
            pre_push::common_base(layout.root.as_std_path(), &pushed_work.bases).and_then(|base| {
                compare_with(&layout, &base.rev).map(|compared| (base.name, compared))
            });
        match found {
            Ok((name, compared)) => (Some(name), Some(compared)),
            Err(err) => return pre_push::refused(gate_enforce, &err.to_string()),
        }
    } else {
        let compared = base_ref
            .as_deref()
            .map(|base_ref| compare_with_base(&layout, base_ref))
            .transpose()?;
        (base_ref, compared)
    };
    // Keep the exact sampled inputs through the existing emitter. For live
    // verification only a conclusive refusal can bypass ordinary execution.
    let observed_dirty_plan = (capture_change_evidence && scope.is_fast() && command_str.is_none())
        .then(|| {
            observe_dirty_fast_plan(
                &layout,
                allow_full_fallback,
                dry_run,
                origin,
                capture_budget.as_ref(),
            )
        })
        .flatten();
    let isolated_planning = isolated_preview || observed_dirty_plan.is_some();
    // Planning capture independently proves a clean checkout of the exact HEAD.
    // The fast empty-changes plan can therefore use the same isolated capture path.
    let start = capture_budget.as_ref().map(|budget| {
        if observed_dirty_plan.is_some() {
            return Err(CaptureUnavailable::CheckoutUnavailable);
        }
        let origin = origin.ok_or(CaptureUnavailable::ScopeUnavailable)?;
        if isolated_planning {
            CaptureSession::start_planning(&layout, origin, &current_dir, budget)
        } else {
            CaptureSession::start(&layout, origin, &current_dir, budget)
        }
    });
    let capture_ack = start.as_ref().map(|start| {
        let refusal = start
            .as_ref()
            .err()
            .copied()
            .map(VerificationCaptureCommit::Unavailable);
        Cell::new(CaptureAck::from_executed(refusal))
    });
    if !isolated_planning && let Some(startup) = capture_startup {
        startup(&layout)?;
    }
    let mut session = start.and_then(std::result::Result::ok);
    let has_planning_capture = session.is_some();
    let mut persist_planning = |projection| {
        if let Some(session) = session.take() {
            let authority = PlanningCaptureAuthority {
                prove: Box::new(move |layout| {
                    session
                        .finish_planning(layout)
                        .map(|(identity, storage)| CaptureAuthority { identity, storage })
                }),
                completed: Box::new(|_| {}),
            };
            let committed = persist_planning_projection(&layout, projection, authority);
            if let Some(ack) = &capture_ack {
                ack.set(CaptureAck::from_planning(committed));
            }
        }
    };
    let mut capture = has_planning_capture
        .then_some(&mut persist_planning as &mut verification_origin::CaptureObserver<'_>);
    let manual_requested = command_str.is_some();

    // 1. Initialize Context
    let (sampled_fast_plan, sampled_config, sampled_observation) = match observed_dirty_plan {
        Some(sampled) => (
            Some(sampled.plan),
            Some(sampled.config),
            Some((sampled.packet, sampled.rust)),
        ),
        None => (None, None, None),
    };
    let config = sampled_config.or(hook_config).unwrap_or_else(|| {
        crate::config::load::load_config(&layout).unwrap_or_else(|e| {
            warn!("Config load failed: {e}. Using defaults.");
            crate::config::model::Config::default()
        })
    });

    // Deferred `tx_id` resolution until after short-circuits.

    let mut ctx = VerificationContext::new(
        layout.clone(),
        current_dir.clone(),
        config.clone(),
        no_predict,
        explain,
        health,
    );
    // Keep per-step SUCCESS/FAILURE println! off stdout when emitting JSON.
    // Quiet success is orthogonal: never set suppress from `!verbose`.
    ctx.suppress_human_output = json;
    ctx.verbose = verbose;

    // 2. Load Storage and Packet
    if !isolated_planning {
        ctx.storage = match StorageManager::open_read_only(&layout) {
            Ok(storage) => Some(storage),
            Err(err) => {
                if !no_predict {
                    let warning =
                        format!("Prediction disabled: failed to initialize SQLite storage: {err}");
                    log_unprinted(json, &warning);
                    ctx.add_warning(warning);
                }
                None
            }
        };
    }
    if let Some(storage) = &ctx.storage {
        ctx.packet = match storage.get_latest_packet() {
            Ok(packet) => packet,
            Err(err) => {
                if !no_predict {
                    let warning =
                        format!("Prediction disabled: failed to load latest packet: {err}");
                    log_unprinted(json, &warning);
                    ctx.add_warning(warning);
                }
                None
            }
        };
    }

    // CG-F35 review fix: there are actually three plan-building paths, not
    // two. Besides the manual-command path (`command_str` is `Some`), a
    // config-defined plan (`[[verify.steps]]` present) takes priority over
    // `OutcomePredictor::predict` below and, like the manual path, never
    // consults `ctx.packet` at all -- `build_plan_from_config` just maps the
    // configured steps verbatim. Compute it once, here, so we can both gate
    // the staleness warning on whether prediction will actually run *and*
    // reuse this same value in the plan-building match below instead of
    // calling `build_plan_from_config` a second time.
    let config_plan = build_plan_from_config(&config.verify);
    // 0600: captured before `config_plan` is moved into the plan match below.
    let config_plan_used = config_plan.is_some();
    let base_json = base_ref
        .zip(compared.as_ref())
        .map(|(base_ref, compared)| VerifyBaseJson {
            base_ref,
            base_commit: compared.merge_base.clone(),
            base_used: config_plan_used.then_some(false),
        });
    let base_line = base_json.as_ref().map(base_line_for);

    // CG-F35 (requirement #1, #6): the packet just loaded above feeds
    // `OutcomePredictor` and the plan-reordering heuristics below. If it's
    // stale or corrupt relative to the current HEAD/working tree, those
    // predictions are quietly built on outdated data. Reuse the same
    // `ctx.add_warning` path the storage-init failure above already uses so
    // this surfaces through `VerificationReporter::report`'s warnings
    // section rather than being silent.
    //
    // Gated on `command_str.is_none() && config_plan.is_none()`: those are
    // exactly the conditions under which the plan-building match below falls
    // through to `OutcomePredictor::predict`. Both the manual-command branch
    // (`command_str` is `Some`) and the config-defined-plan branch
    // (`config_plan` is `Some`) build their plan without consulting
    // `ctx.packet` at all, so warning about stale predictions in either of
    // those paths would be inaccurate, since no prediction happens there.
    //
    // 0600: freshness is read once under that same gate. The stale warning and
    // the `selectionEvidence` impact row are both derived from this one value
    // (one `git status`, one file read, as before).
    let impact_freshness: Option<ImpactFreshness> = if command_str.is_none()
        && config_plan.is_none()
        && ctx.packet.is_some()
    {
        crate::state::reports::check_live_impact_freshness(&layout, &config.watch.ignore_patterns)
    } else {
        None
    };
    // The full plan applies path rules to the change of the work tree. A saved
    // report of another change is replaced before predictions read it.
    // `--health` looks for the programs of the same rules.
    let plans_full = !scope.is_fast() && command_str.is_none() && config_plan.is_none();
    let full_change = if health || plans_full {
        use_live_change_for_full_plan(&layout, &mut ctx.packet)
    } else {
        FullPlanChange::Saved
    };
    if let Some(reason) = impact_freshness
        .as_ref()
        .and_then(crate::state::reports::stale_reason_from_freshness)
    {
        match full_change {
            FullPlanChange::Saved => ctx.add_warning(format!(
                "Verification predictions are based on data where the {reason} — plan ordering may not reflect the current working tree."
            )),
            FullPlanChange::Clean => ctx.add_warning(format!(
                "The {reason}. It was not used: nothing has changed in the working tree."
            )),
            FullPlanChange::Live | FullPlanChange::Unreadable => {}
        }
    }

    // Health mode early exit — skip OutcomePredictor::predict and full plan building
    if health {
        refuse_mixed_verify_diagnostics(true, dry_run, false, false, false)?;
        let packet = ctx.packet.take().unwrap_or_default();
        if json {
            return emit_verify_health_json(&layout, &config, &packet);
        }
        VerificationReporter::print_prediction_warnings(&ctx.warnings);
        return execute_verify_health(&layout, &config, &packet);
    }

    // Bayesian apply hit count for honesty log + VerifyCliJson.matchedSteps (0140).
    // None = ordering not attempted; Some(n) = extract_dataset succeeded.
    let mut bayesian_matched_steps: Option<usize> = None;
    // Probability map size when extract_dataset succeeds (0144 dry-run stdout).
    let mut bayesian_dataset_keys: Option<usize> = None;

    // One material snapshot feeds prediction, overlay, and JSON. Nested Rust
    // discovery is only needed here if strict and legacy materiality differ.
    let detect_rust = scope.is_fast() && !manual_requested && config_plan.is_none();
    let (working_material, rust_crates, non_rust_present) = if sampled_fast_plan.is_some() {
        (WorkingTreeMaterial::Dirty, None, false)
    } else {
        classify_working_tree_material(
            layout.root.as_std_path(),
            detect_rust,
            // Configured steps do not use the base.
            compared
                .as_ref()
                .filter(|_| config_plan.is_none())
                .map(|compared| compared.changes.as_slice()),
        )
    };

    // A live change that replaced the report is not a clean tree, also when it
    // holds no legacy file type: the preview must predict as the run does.
    let working_material = if full_change == FullPlanChange::Live {
        WorkingTreeMaterial::Dirty
    } else {
        working_material
    };

    // 0698: the change packet and the Rust memo the fast planner saw, kept only
    // to word the result. A sampled observation brings its own; the two ordinary
    // overlay arms below store theirs in `fast_packet`.
    let fast_sampled = sampled_observation.is_some();
    let (mut fast_packet, fast_rust) = match sampled_observation {
        Some((packet, rust)) => (packet, rust),
        None => (None, rust_crates),
    };

    // 0600: true only for the 0288 clean-tree dry-run skip below.
    let mut prediction_clean_tree_skipped = false;

    // 3. Build Plan
    let (plan, steps) = match (sampled_fast_plan, command_str.as_ref()) {
        (Some(mut plan), _) => {
            for step in &mut plan.steps {
                step.timeout_secs = cap_auto_step_timeout(step.timeout_secs, timeout_secs);
            }
            announce_live_plan(&plan, json, dry_run, verbose);
            let steps = plan.steps.clone();
            (Some(plan), steps)
        }
        (None, Some(cmd)) => (
            None,
            vec![manual_step(
                cmd.clone(),
                manual_timeout(manual_timeout_from_cli(timeout_secs)),
            )],
        ),
        (None, None) => {
            if let Some(config_plan) = config_plan {
                // Plan banner only under --verbose live path (0121 quiet success).
                // Never on --dry-run: descriptions are pipe-merged walls (0144).
                if verbose && !json && !dry_run {
                    print_verify_plan(&config_plan);
                }
                (Some(config_plan.clone()), config_plan.steps)
            } else {
                // 0288: fully-clean auto-policy dry-run skips OutcomePredictor
                // (stale Temporal dump / optional-embed 10060). Do not set
                // ctx.no_predict — that also gates storage/packet warnings.
                // Manual --command and [[verify.steps]] never reach here.
                let prediction = if isolated_preview
                    || (dry_run && !working_tree_has_material_changes(working_material))
                {
                    prediction_clean_tree_skipped = true;
                    crate::verify::predict::PredictionResult::default()
                } else {
                    OutcomePredictor::predict(&mut ctx)?
                };
                let rules = crate::policy::load::load_rules(&layout)?;

                let mut plan = match &ctx.packet {
                    Some(packet) => {
                        let profile = crate::platform::repository::detect_repository(
                            layout.root.as_std_path(),
                        );
                        // 0145 B1: live-clean working tree → EmptyChanges even when
                        // a saved impact packet still lists changes (phantom packet).
                        // Kept here (not in plan.rs) so Layout::new(".") unit tests
                        // stay hermetic without a live git short-circuit.
                        if scope.is_fast() && !working_tree_has_material_changes(working_material) {
                            crate::verify::plan::build_empty_changes_plan(&profile)
                        } else if scope.is_fast() {
                            // 0203-B: classify from live git paths (replace
                            // snapshot packet.changes). Overlay is not persisted.
                            let conn = ctx.storage.as_ref().map(|s| s.get_connection());
                            let (built, live_packet) =
                                build_fast_scoped_from_overlay_or_fail_closed(
                                    Some(packet),
                                    &layout,
                                    &rules,
                                    &prediction.files,
                                    &config.verify,
                                    &profile,
                                    conn,
                                    auto_index && !isolated_preview,
                                    allow_full_fallback,
                                    rust_crates,
                                    non_rust_present,
                                    compared
                                        .as_ref()
                                        .map(|compared| compared.examined.as_slice()),
                                );
                            fast_packet = live_packet;
                            built
                        } else {
                            let conn = ctx.storage.as_ref().map(|s| s.get_connection());
                            crate::verify::plan::build_plan_scoped_with_options(
                                packet,
                                &rules,
                                &prediction.files,
                                &config.verify,
                                &profile,
                                scope,
                                conn,
                                &layout,
                                auto_index && !isolated_preview,
                                allow_full_fallback,
                            )
                        }
                    }
                    None => {
                        // No saved impact packet (0135 final codex P1 / 0203 P2):
                        // - Full scope: keep build_plan (historical).
                        // - Fast + clean working tree: EmptyChanges cheap path.
                        // - Fast + dirty: live overlay + classifier (docs-only
                        //   cheap; SharedInfra / unmapped src still refuse).
                        let profile = crate::platform::repository::detect_repository(
                            layout.root.as_std_path(),
                        );
                        let empty_packet = crate::impact::packet::ImpactPacket::default();
                        if scope.is_fast() {
                            if working_tree_has_material_changes(working_material) {
                                let conn = ctx.storage.as_ref().map(|s| s.get_connection());
                                let (built, live_packet) =
                                    build_fast_scoped_from_overlay_or_fail_closed(
                                        None,
                                        &layout,
                                        &rules,
                                        &prediction.files,
                                        &config.verify,
                                        &profile,
                                        conn,
                                        auto_index && !isolated_preview,
                                        allow_full_fallback,
                                        rust_crates,
                                        non_rust_present,
                                        compared
                                            .as_ref()
                                            .map(|compared| compared.examined.as_slice()),
                                    );
                                fast_packet = live_packet;
                                built
                            } else {
                                let conn = ctx.storage.as_ref().map(|s| s.get_connection());
                                crate::verify::plan::build_plan_scoped_with_options(
                                    &empty_packet,
                                    &rules,
                                    &prediction.files,
                                    &config.verify,
                                    &profile,
                                    scope,
                                    conn,
                                    &layout,
                                    auto_index && !isolated_preview,
                                    allow_full_fallback,
                                )
                            }
                        } else {
                            crate::verify::plan::build_plan(
                                &empty_packet,
                                &rules,
                                &[],
                                &config.verify,
                                &profile,
                                layout.root.as_std_path(),
                            )
                        }
                    }
                };

                if full_change == FullPlanChange::Unreadable {
                    note_path_rules_not_applied(&mut plan, &rules);
                }

                // Apply probabilistic ordering if storage is available
                if let Some(stg) = &ctx.storage
                    && let Ok(dataset) =
                        crate::verify::probability::extract_dataset(stg.get_connection())
                {
                    let probs = crate::verify::probability::calculate_probabilities(&dataset);
                    let matched = plan.apply_probability_ordering(&probs);
                    bayesian_matched_steps = Some(matched);
                    bayesian_dataset_keys = Some(probs.len());
                    // 0144: product surface is dry-run stdout `matched_steps=`;
                    // demote tracing so default RUST_LOG=info is not a duplicate.
                    if matched > 0 {
                        debug!(
                            "Probabilistic verification ordering applied (matched_steps={matched}, dataset_keys={})",
                            probs.len()
                        );
                    } else {
                        // Honesty: never claim "applied N models" with dataset
                        // size when zero plan steps hit the probability map.
                        debug!(
                            "Probabilistic verification ordering skipped reorder (matched_steps=0, dataset_keys={})",
                            probs.len()
                        );
                    }
                }

                if let Some(compared) = &compared {
                    check_whitespace_since(&mut plan, &compared.merge_base);
                }
                announce_live_plan(&plan, json, dry_run, verbose);
                for step in &mut plan.steps {
                    step.timeout_secs = cap_auto_step_timeout(step.timeout_secs, timeout_secs);
                }
                let steps = plan.steps.clone();
                (Some(plan), steps)
            }
        }
    };

    let isolated_prediction =
        isolated_planning && !manual_requested && !config_plan_used && !no_predict;
    let prediction_state = prediction_state_for(
        manual_requested,
        config_plan_used,
        no_predict,
        prediction_clean_tree_skipped || isolated_planning,
    );

    // Entity-scoped explanation: show tests mapped to the entity and relevant steps.
    // Skipped under --json (machine payload has steps; explain is human-only).
    if !json && explain && entity.is_some() {
        let target = entity.as_deref().unwrap_or("");
        println!(
            "\n{}",
            format!("Verification explanation for entity: {}", target)
                .if_supports_color(Stream::Stdout, |s| s.style(Style::new().bold().cyan()))
        );

        // M3: prefer resolved stored path for step relevance when alias/suffix resolved.
        let mut resolved_for_filter: Option<String> = None;

        if let Some(storage) = &ctx.storage {
            let conn = storage.get_connection();
            let normalized_entity =
                crate::util::path::normalize_relative_path(layout.root.as_std_path(), target)
                    .unwrap_or_else(|_| target.to_string());

            let mapping_state = explain_test_mappings(conn, &normalized_entity);
            resolved_for_filter = mapping_state.resolved_path().map(|p| p.to_string());

            match mapping_state {
                TestMappingState::TableMissing => {
                    println!(
                        "  Test-mapping table is not present in the index. Run `ledgerful index --incremental` to build it."
                    );
                }
                TestMappingState::TableEmpty => {
                    println!(
                        "  No test mappings have been indexed yet. Run `ledgerful index --incremental` to populate them."
                    );
                }
                TestMappingState::EntityNotIndexed => {
                    println!(
                        "  '{}' is not a recognized indexed file path or symbol name.",
                        target
                    );
                    println!(
                        "  Run `ledgerful index --incremental` if it was added or renamed recently, or confirm the path with `ledgerful search \"{}\"`.",
                        target
                    );
                }
                TestMappingState::EntityAmbiguous { query, candidates } => {
                    let total = candidates.len();
                    println!("  {} indexed paths match '{}':", total, query);
                    let show = total.min(10);
                    for p in candidates.iter().take(show) {
                        println!("    • {}", p);
                    }
                    if total > 10 {
                        println!("    … and {} more", total - 10);
                    }
                    println!("  Provide a more specific path.");
                }
                TestMappingState::NoMappingsForEntity { resolved_path } => {
                    let display = resolved_path
                        .as_deref()
                        .unwrap_or(normalized_entity.as_str());
                    let links_missing = crate::index::test_links::are_missing(conn);
                    println!(
                        "  {}",
                        crate::commands::test_mapping::no_tests_message(display, links_missing)
                    );
                    if !links_missing {
                        println!(
                            "  This may be accurate (no covering tests yet) -- use `ledgerful search \"{}\"` to confirm test coverage manually.",
                            display
                        );
                    }
                }
                TestMappingState::Mapped {
                    tests,
                    resolved_path,
                } => {
                    let display = resolved_path
                        .as_deref()
                        .unwrap_or(normalized_entity.as_str());
                    println!("  Mapped tests for '{}' ({}):", display, tests.len());
                    for t in &tests {
                        println!("    • {}", t.display_line());
                    }
                }
            }
        }

        let relevant: Vec<_> = steps
            .iter()
            .filter(|s| step_relevant_to_entity(&s.command, target, resolved_for_filter.as_deref()))
            .collect();
        println!(
            "\n  Verification steps relevant to this entity ({}):",
            relevant.len()
        );
        for s in &relevant {
            println!("    • {} (timeout: {}s)", s.command, s.timeout_secs);
        }
        println!();
    }

    // 0698: one outcome for a Deno, Python, Go or Node fast run, computed after the
    // plan is ordered and capped so the planned list is the executed order. It
    // is None for every other run, so their output does not change.
    let run_facts = fast_outcome::RunFacts {
        fast_scope: scope.is_fast(),
        manual: manual_requested,
        config_plan: config_plan_used,
        sampled: fast_sampled,
        dry_run,
        material: working_material,
        plan: plan.as_ref(),
        packet: fast_packet.as_ref(),
    };
    let fast_check = fast_outcome::classify_run(&run_facts, || {
        let profile = crate::platform::repository::detect_repository(layout.root.as_std_path());
        crate::verify::plan::fast_language(
            &profile,
            fast_rust.unwrap_or(crate::verify::plan::RustCrates::Absent),
            layout.root.as_std_path(),
        )
    });
    // 0721: a Rust run, or one without a planner, that planned no step must not
    // read as passed.
    let unowned_no_checks = fast_check
        .is_none()
        .then(|| fast_outcome::unowned_no_checks(&run_facts))
        .flatten();

    // 0874: a run without an outcome also names the changes that no check covers.
    // A full fallback runs the whole suite and does not.
    let not_examined = match (&fast_check, &plan, &fast_packet) {
        (None, Some(planned), Some(packet))
            if run_facts.applies()
                && planned.fallback_reason.is_none()
                && working_material == WorkingTreeMaterial::Dirty =>
        {
            crate::verify::plan::paths_not_examined(layout.root.as_std_path(), packet)
        }
        _ => Vec::new(),
    };

    let fast_check = match &compared {
        Some(_) => fast_check.map(fast_outcome::FastCheckOutcome::since_base),
        None => fast_check,
    };
    let unowned_no_checks = match &compared {
        Some(_) => unowned_no_checks.map(fast_outcome::NoChecksReason::since_base),
        None => unowned_no_checks,
    };
    if !json
        && !dry_run
        && let Some(line) = &base_line
    {
        println!("{line}");
    }

    // 0699, 0721: a zero-step fast run is saved as "no checks ran". The engine
    // drops this when a step ran or anything failed.
    ctx.no_checks = fast_outcome::no_checks_marker(fast_check.as_ref(), dry_run)
        .or(unowned_no_checks.map(fast_outcome::reason_label))
        .map(str::to_owned);
    // 0722: saved only with a run that executes; refused and dry runs save no row.
    ctx.coverage = Some(RunCoverage::for_run(
        manual_requested,
        config_plan_used,
        scope,
        base_json
            .as_ref()
            .map(|base| (base.base_ref.as_str(), base.base_commit.as_str())),
    ));

    // MappingRefuse early path: never execute cargo; force fail (vacuous-pass guard).
    // Dry-run and live share this: refuse → exit 1 / Err.
    let selection = SelectionInvocation {
        manual_requested,
        scope,
        prediction_state,
        impact_freshness: impact_freshness.as_ref(),
        fast_check: fast_check.as_ref(),
        not_examined: &not_examined,
        base: base_json.as_ref(),
    };
    let plan_refused = plan.as_ref().is_some_and(|p| p.refused);
    // A dry run and a refusal save no report, which is where warnings are
    // otherwise printed.
    if !json && (dry_run || plan_refused) {
        VerificationReporter::print_prediction_warnings(&ctx.warnings);
    }
    if plan_refused {
        // 0721: a refusal is not a failed check. Nothing is saved.
        if pushed {
            let reason = plan
                .as_ref()
                .and_then(|p| p.fallback_reason.as_deref())
                .unwrap_or("fast scope unavailable; refusing full suite");
            return pre_push::refused(gate_enforce, reason);
        }
        if dry_run {
            let plan_source = plan.as_ref().and_then(|p| p.source.clone());
            let assurance =
                execution_assurance_for(&steps, &[], plan_source, manual_requested, true, true);
            if json || capture.is_some() {
                let reason = plan
                    .as_ref()
                    .and_then(|p| p.fallback_reason.clone())
                    .unwrap_or_else(|| "fast scope unavailable; refusing full suite".to_string());
                let prediction_skipped = command_str.is_none()
                    && matches!(
                        working_material,
                        WorkingTreeMaterial::Clean | WorkingTreeMaterial::Unavailable
                    );
                emit_verify_dry_run_json(
                    &steps,
                    plan.as_ref(),
                    selection,
                    ctx.warnings.len(),
                    bayesian_matched_steps,
                    bayesian_dataset_keys,
                    working_material,
                    prediction_skipped,
                    isolated_prediction,
                    &assurance,
                    capture.take(),
                    capture_ack.as_ref(),
                    json,
                )?;
                if json {
                    return Err(miette::miette!("{reason}"));
                }
            }
            // P5: scope line first, then ℹ/Next, assurance, then the refused footer.
            println!("{}", dry_run_scope_line(scope));
            let reason = plan
                .as_ref()
                .and_then(|p| p.fallback_reason.clone())
                .unwrap_or_else(|| "fast scope unavailable; refusing full suite".to_string());
            print_fallback_announcement(&reason, true);
            if let Some(line) = &base_line {
                println!("{line}");
            }
            println!("{}", format_assurance_line(&assurance));
            println!(
                "\n{}",
                "Dry run mode: plan refused — no commands would be executed."
                    .if_supports_color(Stream::Stdout, |s| s.yellow())
            );
            if let Some(ack) = &capture_ack {
                print_human(ack.get());
            }
            return Err(miette::miette!("{REFUSED_REASON_ABOVE}"));
        }

        // Live refuse: emit report/JSON with ok:false, empty steps; no cargo.
        // `VerificationReport::new` moves `plan`. Source is copied first; `steps`
        // is the surviving clone. Production MappingRefuse steps are empty.
        let plan_source = plan.as_ref().and_then(|p| p.source.clone());
        let mut report = VerificationReport::new(plan, Vec::new());
        report.overall_pass = false;
        let assurance = execution_assurance_for(
            &steps,
            &report.results,
            plan_source,
            manual_requested,
            false,
            true,
        );
        if json {
            let payload = refused_json(
                &report,
                &steps,
                selection,
                ctx.warnings.len(),
                bayesian_matched_steps,
                assurance,
                capture.take(),
            );
            if let Some(ack) = &capture_ack {
                println!("{}", root_json(&payload, ack.get())?);
            } else {
                println!("{}", payload.to_json_string()?);
            }
        } else {
            println!("{}", format_assurance_line(&assurance));
            if capture.is_some() {
                refused_json(
                    &report,
                    &steps,
                    selection,
                    ctx.warnings.len(),
                    bayesian_matched_steps,
                    assurance,
                    capture.take(),
                );
            }
            if let Some(ack) = &capture_ack {
                print_human(ack.get());
            }
        }
        let reason = report.plan.as_ref().and_then(|p| p.fallback_reason.clone());
        // A text run has printed the reason on standard output already.
        if !json && reason.is_some() {
            return Err(miette::miette!("{REFUSED_REASON_ABOVE}"));
        }
        let reason =
            reason.unwrap_or_else(|| "fast scope unavailable; refusing full suite".to_string());
        return Err(miette::miette!("{reason}"));
    }

    // Dry Run early exit — plan-first scannable layout (0144).
    // No print_verify_plan (gated above); no cargo execution.
    if dry_run {
        let plan_source = plan.as_ref().and_then(|p| p.source.clone());
        let assurance =
            execution_assurance_for(&steps, &[], plan_source, manual_requested, true, false);
        if json || capture.is_some() {
            let prediction_skipped = command_str.is_none()
                && matches!(
                    working_material,
                    WorkingTreeMaterial::Clean | WorkingTreeMaterial::Unavailable
                );
            emit_verify_dry_run_json(
                &steps,
                plan.as_ref(),
                selection,
                ctx.warnings.len(),
                bayesian_matched_steps,
                bayesian_dataset_keys,
                working_material,
                prediction_skipped,
                isolated_prediction,
                &assurance,
                capture.take(),
                capture_ack.as_ref(),
                json,
            )?;
            if json {
                return Ok(());
            }
        }
        // Manual --command: keep simple Verification Plan + single step + footer.
        // P9: same `scope:` first product line as plan dry-run.
        if manual_requested {
            println!("{}", dry_run_scope_line(scope));
            println!(
                "{}",
                "Verification Plan"
                    .if_supports_color(Stream::Stdout, |s| s.style(Style::new().bold().green()))
            );
            println!(
                "  • {} (timeout: {}s)",
                command_str.as_deref().unwrap_or(""),
                manual_timeout(manual_timeout_from_cli(timeout_secs))
            );
            println!();
            println!("{}", format_assurance_line(&assurance));
            println!(
                "{}",
                "Dry run mode: verification plan displayed above. No commands were executed."
                    .if_supports_color(Stream::Stdout, |s| s.yellow())
            );
            if let Some(ack) = &capture_ack {
                print_human(ack.get());
            }
            return Ok(());
        }

        // CLI --verbose expands path lists; VERBOSE_DRY_RUN remains additive alias.
        let dry_verbose = verbose || std::env::var("VERBOSE_DRY_RUN").is_ok();
        let formatted = crate::output::verification::format_dry_run_human(
            &steps,
            bayesian_matched_steps,
            bayesian_dataset_keys,
            dry_verbose,
            scope,
            &assurance,
        );
        // SharedInfra dry-run: keep ℹ after `scope:` (first line), before the
        // rest of the 0144 layout.
        if let Some(reason) = plan.as_ref().and_then(|p| p.fallback_reason.as_deref()) {
            match formatted.split_once('\n') {
                Some((first, rest)) => {
                    println!("{first}");
                    print_fallback_announcement(reason, false);
                    print!("{rest}");
                }
                None => {
                    println!("{formatted}");
                    print_fallback_announcement(reason, false);
                }
            }
        } else {
            print_dry_run_human(
                &steps,
                bayesian_matched_steps,
                bayesian_dataset_keys,
                dry_verbose,
                scope,
                &assurance,
            );
        }
        if let Some(plan) = plan.as_ref() {
            print_sources_without_tests(plan);
        }
        if let Some(line) = fast_outcome::not_examined_line(&not_examined) {
            println!("{line}");
        }
        if let Some(line) = &base_line {
            println!("{line}");
        }
        if let Some(ack) = &capture_ack {
            print_human(ack.get());
        }
        return Ok(());
    }

    // 4. Execute
    // Explicitly release the database connection and close locks before running verification commands.
    // This prevents deadlock/lock contention when cargo test runs child Ledgerful commands.
    if let Some(storage) = ctx.storage.take() {
        let _ = storage.shutdown();
    }

    // Show progress indicator before verification execution.
    // DoD-1 quiet success: demote to debug! when !verbose so the default INFO
    // filter does not print progress noise. --verbose restores info!. Skip
    // entirely for --json (machine mode).
    if !json && !ctx.no_predict {
        let num_steps = steps.len();
        if num_steps > 0 {
            if crate::output::verification::should_emit_verify_progress_info(verbose, json) {
                tracing::info!(
                    target: "cli_summary",
                    "Running {} verification step(s)...",
                    num_steps
                );
            } else {
                tracing::debug!(
                    target: "cli_summary",
                    "Running {} verification step(s)...",
                    num_steps
                );
            }
        }
    }

    let resolved_tx_id = if let Some(ref id) = tx_id {
        match StorageManager::init_with_layout(&layout) {
            Ok(mut stg) => {
                let mgr = crate::ledger::TransactionManager::new(
                    &mut stg,
                    layout.root.clone().into(),
                    config.clone(),
                );
                let resolved = mgr
                    .resolve_tx_id(id)
                    .map_err(|e| miette::miette!("Failed to resolve tx-id '{}': {}", id, e))?;
                match mgr.get_transaction(&resolved) {
                    Ok(Some(tx)) => {
                        if tx.status != "PENDING" {
                            return Err(miette::miette!(
                                "Cannot attach to transaction '{}': status is '{}' (must be PENDING)",
                                resolved,
                                tx.status
                            ));
                        }
                    }
                    Ok(None) => {
                        return Err(miette::miette!("Transaction '{}' not found", resolved));
                    }
                    Err(e) => {
                        return Err(miette::miette!(
                            "Failed to read transaction '{}' from database: {}",
                            resolved,
                            e
                        ));
                    }
                }
                Some(resolved)
            }
            Err(_) => {
                return Err(miette::miette!(
                    "Failed to initialize storage for tx-id resolution"
                ));
            }
        }
    } else {
        let sidecar_path = layout.state_subdir().join("pending_hook_tx");
        let mut auto_id = None;
        if sidecar_path.exists() {
            match std::fs::read_to_string(&sidecar_path) {
                Ok(content) => match serde_json::from_str::<
                    crate::commands::hook_post_commit::PendingHookTx,
                >(&content)
                {
                    Ok(pending) => {
                        let repo_root = layout.root.as_std_path();
                        let mut fresh = false;

                        let editmsg_path = repo_root.join(".git").join("COMMIT_EDITMSG");
                        let index_lock_path = repo_root.join(".git").join("index.lock");

                        if editmsg_path.exists()
                            && index_lock_path.exists()
                            && let Ok(edit_msg) = std::fs::read_to_string(&editmsg_path)
                        {
                            let edit_hash =
                                crate::commands::hook_sidecar::message_hash(repo_root, &edit_msg);
                            if edit_hash == pending.commit_msg_hash {
                                fresh = true;
                            }
                        }

                        if fresh {
                            match StorageManager::init_with_layout(&layout) {
                                Ok(mut stg) => {
                                    let mgr = crate::ledger::TransactionManager::new(
                                        &mut stg,
                                        layout.root.clone().into(),
                                        config.clone(),
                                    );
                                    match mgr.resolve_tx_id(&pending.tx_id) {
                                        Ok(resolved) => match mgr.get_transaction(&resolved) {
                                            Ok(Some(tx)) => {
                                                if tx.status == "PENDING" {
                                                    auto_id = Some(resolved);
                                                } else {
                                                    warn!(
                                                        "Sidecar transaction {} is in state '{}', not PENDING; skipping auto-bind.",
                                                        resolved, tx.status
                                                    );
                                                }
                                            }
                                            Ok(None) => warn!(
                                                "Sidecar transaction {} not found in DB; skipping auto-bind.",
                                                resolved
                                            ),
                                            Err(e) => warn!(
                                                "Failed to read sidecar transaction {} from DB: {}; skipping auto-bind.",
                                                resolved, e
                                            ),
                                        },
                                        Err(e) => warn!(
                                            "Sidecar transaction {} could not be resolved: {}; skipping auto-bind.",
                                            pending.tx_id, e
                                        ),
                                    }
                                }
                                Err(e) => warn!(
                                    "Failed to initialize storage for auto-bind: {}; skipping auto-bind.",
                                    e
                                ),
                            }
                        } else {
                            warn!(
                                "Sidecar transaction {} is stale (commit_msg_hash mismatch); skipping auto-bind.",
                                pending.tx_id
                            );
                        }
                    }
                    Err(e) => warn!(
                        "Failed to parse pending hook sidecar: {}; skipping auto-bind.",
                        e
                    ),
                },
                Err(e) => warn!(
                    "Failed to read pending hook sidecar: {}; skipping auto-bind.",
                    e
                ),
            }
        }
        auto_id
    };

    let postflight = match session
        .take()
        .map(|session| session.before_execution(&layout))
    {
        Some(Ok(session)) => Some(prepare_executed(
            selection,
            bayesian_matched_steps,
            Box::new(move |layout| {
                session
                    .after_termination(layout)
                    .map(|(identity, storage)| CaptureAuthority { identity, storage })
            }),
        )),
        Some(Err(reason)) => {
            if let Some(ack) = &capture_ack {
                ack.set(CaptureAck::from_executed(Some(
                    VerificationCaptureCommit::Unavailable(reason),
                )));
            }
            None
        }
        None => None,
    };
    let command_budget = if postflight.is_some() {
        capture_budget
            .as_ref()
            .map(|budget| (budget, layout.root.as_std_path()))
    } else {
        None
    };
    let mut execution = VerifyEngine::execute_collecting(
        &mut ctx,
        plan,
        &steps,
        manual_requested,
        resolved_tx_id,
        scope,
        false,
        postflight,
        command_budget,
    )?;

    // 5. Generate Suggestions
    let ledger_status = query_ledger_status(&layout);
    let suggestions = generate_suggestions(execution.report(), &ledger_status);
    execution.add_suggestions(suggestions);
    let capture_ack = capture_ack.map(|ack| {
        execution.capture_commit().map_or_else(
            || ack.into_inner(),
            |commit| CaptureAck::from_executed(Some(commit)),
        )
    });
    let report = execution.report();
    let tests_ran =
        crate::verify::runner_evidence::tests_ran(execution.observations(), report.results.len());

    // 6. Final Reporting & IPC
    // Ordering on fail (non-json): step FAILURE lines (during run) → structured
    // fail block → Suggested Actions → miette on stderr.
    // Quiet success: suppress Suggested Actions; one trailing ok line.
    let assurance = execution_assurance_for(
        &steps,
        &report.results,
        report.plan.as_ref().and_then(|p| p.source.clone()),
        manual_requested,
        false,
        report.plan.as_ref().is_some_and(|p| p.refused),
    );
    // 0878: a full run of the automatic plan that ran no test says so.
    let no_tests = fast_check
        .is_none()
        .then(|| {
            fast_outcome::no_tests_lines(
                report,
                manual_requested,
                config_plan_used,
                scope.is_fast(),
                || {
                    crate::platform::repository::detect_repository(layout.root.as_std_path())
                        .node
                        .is_some_and(|node| {
                            node.package_manager
                                != crate::platform::repository::NodePackageManager::Ambiguous
                        })
                },
            )
        })
        .flatten();
    if !json {
        if !report.overall_pass
            && let Some(block) = crate::verify::fail_block::format_fail_block_from_report(report)
        {
            println!("{block}");
        }

        if should_print_suggested_actions(verbose, report.overall_pass) {
            VerificationReporter::report(&ctx, report);
            println!(
                "{}",
                crate::verify::runner_evidence::reconcile_assurance_line(
                    format_assurance_line(&assurance),
                    tests_ran.as_ref()
                )
            );
            print_cheap_command_line(&report.results, report.overall_pass);
            fast_outcome::print_after_assurance(fast_check.as_ref(), report);
            for line in no_tests.iter().flatten() {
                println!("{line}");
            }
            if let Some(reason) = unowned_no_checks {
                println!("{}", fast_outcome::no_checks_line(Some(reason), &[]));
            }
            if report.overall_pass
                && let Some(line) = fast_outcome::not_examined_line(&not_examined)
            {
                println!("{line}");
            }
        } else {
            // Quiet green: still surface prediction warnings on stderr; no
            // Suggested Actions header on stdout. Assurance sits immediately
            // before the trailing success line, unless every recorded command
            // is `git --version`. That recording prints the cheap sentence
            // instead of `Verification passed`.
            if !report.prediction_warnings.is_empty() {
                VerificationReporter::print_prediction_warnings(&report.prediction_warnings);
            }
            println!(
                "{}",
                crate::verify::runner_evidence::reconcile_assurance_line(
                    format_assurance_line(&assurance),
                    tests_ran.as_ref()
                )
            );
            if !print_cheap_command_line(&report.results, report.overall_pass)
                && !fast_outcome::print_pass_lines(
                    fast_check.as_ref(),
                    report,
                    false,
                    tests_ran.as_ref(),
                )
            {
                match unowned_no_checks {
                    Some(reason) => {
                        println!("{}", fast_outcome::no_checks_line(Some(reason), &[]))
                    }
                    None => match &no_tests {
                        Some(lines) => lines.iter().for_each(|line| println!("{line}")),
                        None => println!("Verification passed"),
                    },
                }
            }
            if report.overall_pass
                && let Some(line) = fast_outcome::not_examined_line(&not_examined)
            {
                println!("{line}");
            }
        }
    }

    // Push results to bridge
    let bridge_outcomes = report
        .results
        .iter()
        .map(|res| crate::bridge::model::BridgeVerifyOutcome {
            success: res.exit_code == 0,
            command: res.command.clone(),
            error_snippet: if res.exit_code != 0 {
                let err = if !res.stderr_summary.is_empty() {
                    &res.stderr_summary
                } else {
                    &res.stdout_summary
                };
                Some(err.chars().take(200).collect::<String>())
            } else {
                None
            },
        })
        .collect();
    crate::bridge::notify::push_verify_results(bridge_outcomes);

    // Emit versioned CLI payload before any error return (DoD-15 boundary):
    // JSON present + non-zero = validation rejection; no JSON + non-zero = fatal.
    if json {
        let payload = executed_json(
            &execution,
            selection,
            bayesian_matched_steps,
            assurance,
            None,
        );
        if let Some(ack) = capture_ack {
            println!("{}", root_json(&payload, ack)?);
        } else {
            println!("{}", payload.to_json_string()?);
        }
    } else if let Some(ack) = capture_ack {
        print_human(ack);
    }

    if report.overall_pass {
        // 0721: last, so that the result above does not read as the whole push.
        if let Some(line) = pushed_work.last_line {
            println!("{line}");
        }
        Ok(())
    } else {
        Err(miette::miette!("Verification failed"))
    }
}

/// A sampled dirty fast plan with the packet and Rust memo it was planned from.
/// 0698 keeps the last two only to word the result of a non-refused dry run.
struct SampledFastPlan {
    plan: VerificationPlan,
    config: crate::config::model::Config,
    packet: Option<crate::impact::packet::ImpactPacket>,
    rust: Option<crate::verify::plan::RustCrates>,
}

fn observe_dirty_fast_plan(
    layout: &crate::state::layout::Layout,
    allow_full_fallback: bool,
    dry_run: bool,
    _origin: Option<crate::state::layout::StateDirOrigin>,
    _budget: Option<&crate::change_evidence::pack_store::capture_budget::CaptureBudget>,
) -> Option<SampledFastPlan> {
    use crate::verify::plan::{FastPlanPrefix, RustCrates, classify_fast_plan_prefix};

    if !dry_run && layout.pending_legacy_state_dir().is_some() {
        return None;
    }
    let config = crate::config::load::load_config(layout).ok()?;
    if !config.verify.steps.is_empty() {
        return None;
    }
    let (material, rust, non_rust) =
        classify_working_tree_material(layout.root.as_std_path(), true, None);
    if material != WorkingTreeMaterial::Dirty {
        return None;
    }
    let rules = crate::policy::load::load_rules(layout).ok()?;
    let packet = match overlay_fast_classifier_packet_with_rust(
        layout,
        crate::impact::packet::ImpactPacket::default(),
        rust.is_some_and(RustCrates::is_strict),
        non_rust,
        None,
    ) {
        Ok(packet) => packet,
        Err(_) => {
            return match rust {
                Some(RustCrates::Unknown(class)) => Some(SampledFastPlan {
                    plan: crate::verify::plan::refuse_plan_for_trigger(&format!(
                        "Rust detection inconclusive: {class}"
                    )),
                    config,
                    packet: None,
                    rust,
                }),
                _ => None,
            };
        }
    };
    let profile = crate::platform::repository::detect_repository(layout.root.as_std_path());
    match classify_fast_plan_prefix(
        &packet,
        &rules,
        &[],
        &config.verify,
        &profile,
        layout.root.as_std_path(),
        allow_full_fallback,
        !dry_run,
        rust,
    ) {
        FastPlanPrefix::Terminal(plan) if plan.refused || dry_run => Some(SampledFastPlan {
            plan,
            config,
            packet: Some(packet),
            rust,
        }),
        #[cfg(any(windows, target_os = "linux"))]
        FastPlanPrefix::Mapping(continuation) if dry_run || !allow_full_fallback => {
            use crate::change_evidence::pack_store::capture_session::with_bound_fast_mapping;
            use crate::verify::plan::{
                build_fast_mapping_plan, decide_fast_plan_with_qualified_mapping,
            };
            let expected_head = packet.head_hash.as_deref()?;
            let decision =
                with_bound_fast_mapping(layout, _origin?, expected_head, _budget?, |tx| {
                    decide_fast_plan_with_qualified_mapping(
                        continuation,
                        &packet,
                        !dry_run,
                        tx,
                        expected_head,
                    )
                })?;
            let plan = build_fast_mapping_plan(
                decision,
                &packet,
                &rules,
                &[],
                &config.verify,
                &profile,
                layout.root.as_std_path(),
                allow_full_fallback,
            );
            (plan.refused || dry_run).then_some(SampledFastPlan {
                plan,
                config,
                packet: Some(packet),
                rust,
            })
        }
        _ => None,
    }
}

fn announce_live_plan(plan: &VerificationPlan, json: bool, dry_run: bool, verbose: bool) {
    if !json
        && !dry_run
        && let Some(reason) = &plan.fallback_reason
    {
        print_fallback_announcement(reason, plan.refused);
    }
    if !json && !dry_run {
        for path in crate::verify::plan::changed_tests_not_run(plan) {
            println!(
                "{} Not all changed tests in {path} are known to run: some are ignored, outside the nextest default filter, or not readable.",
                "ℹ".if_supports_color(Stream::Stdout, |s| s.cyan())
            );
        }
        print_sources_without_tests(plan);
    }
    if verbose && !json && !dry_run {
        print_verify_plan(plan);
    }
}

fn print_sources_without_tests(plan: &VerificationPlan) {
    let files = crate::verify::plan::changed_sources_without_tests(plan);
    if let Some(line) = sources_without_tests_line(&files) {
        println!(
            "{} {line}",
            "ℹ".if_supports_color(Stream::Stdout, |s| s.cyan())
        );
    }
}

/// A few names, then how many there are. JSON lists all of them.
fn sources_without_tests_line(files: &[String]) -> Option<String> {
    const SHOWN: usize = 3;
    if files.is_empty() {
        return None;
    }
    let names = files
        .iter()
        .take(SHOWN)
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(", ");
    let rest = match files.len().saturating_sub(SHOWN) {
        0 => String::new(),
        more => format!(" and {more} more ({} in all)", files.len()),
    };
    Some(format!(
        "Changed sources with no known test: {names}{rest}."
    ))
}

const REFUSED_REASON_ABOVE: &str = "No check ran: fast scope was refused for the reason above.";

fn print_fallback_announcement(reason: &str, refused: bool) {
    println!(
        "{} {}",
        "ℹ".if_supports_color(Stream::Stdout, |s| s.cyan()),
        reason.if_supports_color(Stream::Stdout, |s| s.yellow())
    );
    if refused {
        println!(
            "{}",
            refusal_next_steps(reason).if_supports_color(Stream::Stdout, |s| s.yellow())
        );
    }
}

fn refusal_next_steps(reason: &str) -> &'static str {
    crate::verify::plan::own_checks_next(reason).unwrap_or(
        "Next: ledgerful index --incremental\n      ledgerful verify --scope fast --auto-index\n      ledgerful verify --scope full\n      ledgerful verify --scope fast --allow-full-fallback",
    )
}

/// Overlay live ignore-filtered git paths onto a classifier packet (`--scope fast`
/// + dirty).
///
/// Replaces `packet.changes` (does not union). Sets `head_hash` from
/// live HEAD. Does not persist the overlay or write `latest-impact.json`.
#[cfg(test)]
fn overlay_fast_classifier_packet(
    layout: &crate::state::layout::Layout,
    packet: crate::impact::packet::ImpactPacket,
) -> miette::Result<crate::impact::packet::ImpactPacket> {
    let (_, rust, non_rust_present) =
        classify_working_tree_material(layout.root.as_std_path(), true, None);
    overlay_fast_classifier_packet_with_rust(
        layout,
        packet,
        rust.is_some_and(crate::verify::plan::RustCrates::is_strict),
        non_rust_present,
        None,
    )
}

fn overlay_fast_classifier_packet_with_rust(
    layout: &crate::state::layout::Layout,
    mut packet: crate::impact::packet::ImpactPacket,
    rust: bool,
    non_rust_present: bool,
    since_base: Option<&[crate::git::FileChange]>,
) -> miette::Result<crate::impact::packet::ImpactPacket> {
    let live = match since_base {
        Some(changes) => changes.to_vec(),
        None => crate::git::status::collect_changed_files_for_filter(layout)?,
    };
    let mut changes: Vec<crate::impact::packet::ChangedFile> = live
        .into_iter()
        .filter(|c| {
            is_material_or_cheap_verify_path(&c.path, rust)
                || (non_rust_present && strict_nonlegacy_noncheap(&c.path))
        })
        .map(file_change_to_changed_file)
        .collect();
    changes.sort_by(|a, b| a.path.cmp(&b.path));
    packet.changes = changes;

    if let Ok(repo) = crate::git::repo::open_repo(layout.root.as_std_path())
        && let Ok((hash, _)) = crate::git::repo::get_head_info(&repo)
    {
        packet.head_hash = hash;
    }
    Ok(packet)
}

fn file_change_to_changed_file(
    change: crate::git::FileChange,
) -> crate::impact::packet::ChangedFile {
    let (status, old_path) = match change.change_type {
        crate::git::ChangeType::Added => ("Added".to_string(), None),
        crate::git::ChangeType::Modified => ("Modified".to_string(), None),
        crate::git::ChangeType::Deleted => ("Deleted".to_string(), None),
        crate::git::ChangeType::Renamed { old_path } => ("Renamed".to_string(), Some(old_path)),
    };
    crate::impact::packet::ChangedFile {
        path: change.path,
        status,
        old_path,
        is_staged: change.is_staged,
        ..Default::default()
    }
}

fn is_material_or_cheap_verify_path(path: &std::path::Path, rust: bool) -> bool {
    is_material_for_profile(path, rust) || crate::verify::plan::is_non_code_cheap_path(path)
}

/// 0549 D8 applies where the embedded lookup runs (Rust profile); other
/// profiles keep the legacy allowlist.
fn is_material_for_profile(path: &std::path::Path, rust: bool) -> bool {
    if rust {
        is_material_verify_path(path)
    } else {
        is_legacy_material_verify_path(path)
    }
}

const PATH_RULES_NOT_APPLIED: &str =
    "Path rules in rules.toml were not applied: the changed files could not be read.";

/// Where the changed files of a full plan come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FullPlanChange {
    /// The saved report as it is, if there is one: it describes this change, or
    /// nothing changed since its commit. `scan --impact --base-ref` leaves such
    /// a report of a branch.
    Saved,
    /// Nothing changed, and the report of another commit is not used.
    Clean,
    /// The live change replaced a missing report or one of another change.
    Live,
    /// The changed files could not be listed. No report is used.
    Unreadable,
}

/// Make `packet` describe the change of the work tree, read as the quick check
/// reads it. Nothing is stored.
fn use_live_change_for_full_plan(
    layout: &crate::state::layout::Layout,
    packet: &mut Option<crate::impact::packet::ImpactPacket>,
) -> FullPlanChange {
    // `rust: true` keeps every path a rule could name, not only source files.
    let live = match overlay_fast_classifier_packet_with_rust(
        layout,
        crate::impact::packet::ImpactPacket::default(),
        true,
        false,
        None,
    ) {
        Ok(live) => live,
        Err(err) => {
            debug!("full-scope live change unavailable: {err}");
            *packet = None;
            return FullPlanChange::Unreadable;
        }
    };
    if live.changes.is_empty() {
        let other_commit = packet
            .as_ref()
            .is_some_and(|saved| saved.head_hash.is_some() && saved.head_hash != live.head_hash);
        if other_commit {
            *packet = None;
            return FullPlanChange::Clean;
        }
        return FullPlanChange::Saved;
    }
    let same_change = packet.as_ref().is_some_and(|saved| {
        let saved_paths: std::collections::BTreeSet<&std::path::Path> = saved
            .changes
            .iter()
            .map(|change| change.path.as_path())
            .filter(|path| is_material_or_cheap_verify_path(path, true))
            .collect();
        let live_paths: std::collections::BTreeSet<&std::path::Path> = live
            .changes
            .iter()
            .map(|change| change.path.as_path())
            .collect();
        saved.head_hash == live.head_hash && saved_paths == live_paths
    });
    if same_change {
        return FullPlanChange::Saved;
    }
    *packet = Some(live);
    FullPlanChange::Live
}

/// Without path rules there is nothing to say.
fn note_path_rules_not_applied(plan: &mut VerificationPlan, rules: &crate::policy::rules::Rules) {
    if rules.overrides.is_empty() {
        return;
    }
    plan.fallback_reason = Some(match plan.fallback_reason.take() {
        Some(reason) => format!("{reason}. {PATH_RULES_NOT_APPLIED}"),
        None => PATH_RULES_NOT_APPLIED.to_string(),
    });
}

/// Live overlay + classifier for `--scope fast` dirty trees. Shared by Some-packet
/// and None-packet (P2) arms. Overlay failure is fail-closed (snapshot or refuse).
///
/// Also returns the live packet the plan was built from (0698). It is `None`
/// when the changed files could not be listed (the overlay failed), which the
/// result wording then says instead of guessing.
#[allow(clippy::too_many_arguments)]
fn build_fast_scoped_from_overlay_or_fail_closed(
    snapshot: Option<&crate::impact::packet::ImpactPacket>,
    layout: &crate::state::layout::Layout,
    rules: &crate::policy::rules::Rules,
    predicted: &[crate::verify::predict::PredictedFile],
    verify_config: &crate::config::model::VerifyConfig,
    profile: &crate::platform::repository::RepositoryProfile,
    conn: Option<&rusqlite::Connection>,
    auto_index: bool,
    allow_full_fallback: bool,
    rust_crates: Option<crate::verify::plan::RustCrates>,
    non_rust_present: bool,
    since_base: Option<&[crate::git::FileChange]>,
) -> (
    crate::verify::plan::VerificationPlan,
    Option<crate::impact::packet::ImpactPacket>,
) {
    let base = snapshot.cloned().unwrap_or_default();
    let overlaid = match overlay_fast_classifier_packet_with_rust(
        layout,
        base,
        rust_crates.is_some_and(crate::verify::plan::RustCrates::is_strict),
        non_rust_present,
        since_base,
    ) {
        Ok(packet) => packet,
        Err(err) => {
            warn!("fast-scope live overlay failed: {err}");
            // Unknown alone does not reject a successfully observed cheap-only
            // packet. When the live paths are unavailable, though, a stale
            // cheap snapshot cannot prove that strict material is untouched.
            // Keep status-lock / unreadable-Git failures closed before either
            // the saved-packet route or an authorized full fallback.
            if let Some(crate::verify::plan::RustCrates::Unknown(class)) = rust_crates {
                return (
                    crate::verify::plan::refuse_plan_for_trigger(&format!(
                        "Rust detection inconclusive: {class}"
                    )),
                    None,
                );
            }
            match snapshot {
                Some(packet) => {
                    // An old report must not decide which path rules run.
                    let without_path_rules = crate::policy::rules::Rules {
                        overrides: Vec::new(),
                        ..rules.clone()
                    };
                    let mut plan = crate::verify::plan::build_plan_scoped_with_rust_crates(
                        packet,
                        &without_path_rules,
                        predicted,
                        verify_config,
                        profile,
                        crate::verify::plan::VerifyScope::Fast,
                        conn,
                        layout,
                        auto_index,
                        allow_full_fallback,
                        rust_crates,
                    );
                    if !plan.refused && plan.fallback_reason.is_some() {
                        note_path_rules_not_applied(&mut plan, rules);
                    }
                    return (plan, None);
                }
                None => {
                    if allow_full_fallback {
                        let empty = crate::impact::packet::ImpactPacket::default();
                        let mut plan = crate::verify::plan::build_plan(
                            &empty,
                            rules,
                            &[],
                            verify_config,
                            profile,
                            layout.root.as_std_path(),
                        );
                        plan.fallback_reason = Some(
                            "fast scope unavailable — no impact packet for dirty tree; run `ledgerful scan --impact`; running full"
                                .to_string(),
                        );
                        plan.refused = false;
                        note_path_rules_not_applied(&mut plan, rules);
                        return (plan, None);
                    }
                    return (
                        crate::verify::plan::refuse_plan_for_trigger(
                            "no impact packet for dirty tree; run `ledgerful scan --impact`",
                        ),
                        None,
                    );
                }
            }
        }
    };
    let plan = crate::verify::plan::build_plan_scoped_with_rust_crates(
        &overlaid,
        rules,
        predicted,
        verify_config,
        profile,
        crate::verify::plan::VerifyScope::Fast,
        conn,
        layout,
        auto_index,
        allow_full_fallback,
        rust_crates,
    );
    (plan, Some(overlaid))
}

/// Working-tree material-change probe (0321). Git open/status failure is
/// [`Unavailable`], not a clean tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WorkingTreeMaterial {
    Clean,
    Dirty,
    Unavailable,
}

/// The changes of a `--base-ref` run, read once so that the material gate and
/// the planner packet cannot disagree.
struct ComparedWithBase {
    merge_base: String,
    /// What the gate reads: like the live status, without the ignore patterns.
    changes: Vec<crate::git::FileChange>,
    /// What the planner reads: `changes` without the ignored paths.
    examined: Vec<crate::git::FileChange>,
}

fn compare_with_base(
    layout: &crate::state::layout::Layout,
    base_ref: &str,
) -> Result<ComparedWithBase> {
    compare_with(layout, base_ref)
        .map_err(|err| miette::miette!("cannot compare with --base-ref '{base_ref}': {err}"))
}

fn compare_with(layout: &crate::state::layout::Layout, base: &str) -> Result<ComparedWithBase> {
    let root = layout.root.as_std_path();
    let merge_base = merge_base_commit(root, base)?;
    let changes = files_changed_against_work_tree(root, &merge_base)?;
    let examined = crate::git::status::filter_ignored_for_layout(layout, changes.clone())?;
    Ok(ComparedWithBase {
        merge_base,
        changes,
        examined,
    })
}

fn base_line_for(base: &VerifyBaseJson) -> String {
    let short = base.base_commit.get(..12).unwrap_or(&base.base_commit);
    if base.base_used == Some(false) {
        format!(
            "Base {} (merge base {short}) was not used: [[verify.steps]] decides the plan.",
            base.base_ref
        )
    } else {
        format!(
            "Compared with {} (merge base {short}), including uncommitted changes.",
            base.base_ref
        )
    }
}

/// The work tree whitespace check sees uncommitted lines only; with a base it
/// compares the files on disk with the merge base.
fn check_whitespace_since(plan: &mut VerificationPlan, merge_base: &str) {
    for step in &mut plan.steps {
        if step.command == "git diff --check" {
            step.command = format!("git diff --check {merge_base}");
            step.description = "Check for whitespace errors since the base".to_string();
        }
    }
}

fn classify_working_tree_material(
    repo_root: &std::path::Path,
    detect_nested: bool,
    since_base: Option<&[crate::git::FileChange]>,
) -> (
    WorkingTreeMaterial,
    Option<crate::verify::plan::RustCrates>,
    bool,
) {
    let live;
    let changes = match since_base {
        Some(changes) => changes,
        None => {
            let Ok(repo) = crate::git::repo::open_repo(repo_root) else {
                return (WorkingTreeMaterial::Unavailable, None, false);
            };
            let Ok(status) = crate::git::status::get_repo_status(&repo) else {
                return if detect_nested {
                    (
                        WorkingTreeMaterial::Dirty,
                        Some(crate::verify::plan::RustCrates::Unknown("unreadable")),
                        false,
                    )
                } else {
                    (WorkingTreeMaterial::Unavailable, None, false)
                };
            };
            live = status;
            live.as_slice()
        }
    };
    let outcome = classify_material_changes(
        repo_root,
        changes,
        detect_nested,
        crate::verify::plan::repo_has_rust_crates,
    );
    widen_gate_for_planner_owned_repository(repo_root, changes, outcome, detect_nested, |root| {
        let profile = crate::platform::repository::detect_repository(root);
        // 0874: without a planner such a change must reach the 0687 refusal.
        crate::verify::plan::fast_planner_owns_repository(&profile, root)
            || (changes.iter().any(change_needs_a_planner)
                && crate::verify::plan::has_no_fast_planner(&profile, root))
    })
}

/// 0874: a change that a project without a planner cannot leave unjudged. A rename
/// also removes the file it came from.
fn change_needs_a_planner(change: &crate::git::FileChange) -> bool {
    let needs = |path: &std::path::Path| {
        is_material_verify_path(path) && !crate::verify::plan::is_document_or_image(path)
    };
    needs(&change.path)
        || matches!(&change.change_type, crate::git::ChangeType::Renamed { old_path } if needs(old_path))
}

/// 0697: on a repository where a Deno, Python, Go or Node fast planner owns the
/// project (and Rust is not strict), count and keep every path the strict
/// definition counts as material, not only the legacy file types. The third
/// tuple element is the overlay's `non_rust_present` lever; here it means "keep
/// strict non-legacy paths" even when no scanned source exists on disk.
/// `owns` is called at most once, and only when a path could change the result.
/// 0874: it is also true for a repository without a planner that has a change
/// which needs one, so that the change is kept and refused.
fn widen_gate_for_planner_owned_repository(
    repo_root: &std::path::Path,
    changes: &[crate::git::FileChange],
    outcome: (
        WorkingTreeMaterial,
        Option<crate::verify::plan::RustCrates>,
        bool,
    ),
    detect_nested: bool,
    owns: impl FnOnce(&std::path::Path) -> bool,
) -> (
    WorkingTreeMaterial,
    Option<crate::verify::plan::RustCrates>,
    bool,
) {
    let (material, rust, non_rust_present) = outcome;
    if !detect_nested || rust.is_some_and(crate::verify::plan::RustCrates::is_strict) {
        return (material, rust, non_rust_present);
    }
    let strict_only = changes.iter().any(|change| {
        is_material_verify_path(&change.path) && !is_legacy_material_verify_path(&change.path)
    });
    if !strict_only || !owns(repo_root) {
        return (material, rust, non_rust_present);
    }
    (WorkingTreeMaterial::Dirty, rust, true)
}

/// The only discovery trigger. A missing memo means NotNeeded, not a request
/// for a later planning stage to walk. The injected FnOnce also makes the
/// at-most-once rule observable without global counters or environment state.
///
/// A dirty path whose strict and legacy materiality differ always triggers
/// discovery: without it, a `.txt` template would read as a clean tree. When
/// there is no root `Cargo.toml`, a dirty **cheap-set** path (docs, README,
/// LICENSE, packaging) triggers it too: that is the only class that can
/// otherwise fall into the cheap plan and return a zero-step green for
/// referenced material (0549 DoD-2). A repo with a root manifest still never
/// walks on a docs-only edit, and a non-Rust repo is not walked for ordinary
/// source changes.
fn classify_material_changes(
    repo_root: &std::path::Path,
    changes: &[crate::git::FileChange],
    detect_rust: bool,
    detect: impl FnOnce(&std::path::Path) -> crate::verify::plan::RustCrates,
) -> (
    WorkingTreeMaterial,
    Option<crate::verify::plan::RustCrates>,
    bool,
) {
    let cheap_without_root = !repo_root.join("Cargo.toml").is_file()
        && changes
            .iter()
            .any(|change| crate::verify::plan::is_non_code_cheap_path(&change.path));
    let rust = if detect_rust
        && (cheap_without_root
            || changes.iter().any(|change| {
                is_material_verify_path(&change.path)
                    != is_legacy_material_verify_path(&change.path)
            })) {
        Some(detect(repo_root))
    } else {
        None
    };
    let non_rust_present = if detect_rust
        && !rust.is_some_and(crate::verify::plan::RustCrates::is_strict)
        && changes
            .iter()
            .any(|change| path_needs_non_rust_probe(&change.path))
    {
        matches!(
            crate::verify::plan::repo_has_non_rust_sources(repo_root),
            crate::verify::plan::NonRustPresence::Present
                | crate::verify::plan::NonRustPresence::Bounded
        )
    } else {
        false
    };
    let dirty = changes.iter().any(|change| {
        is_material_for_profile(
            &change.path,
            rust.is_some_and(crate::verify::plan::RustCrates::is_strict),
        ) || (non_rust_present
            && (strict_nonlegacy_noncheap(&change.path) || is_license_path(&change.path)))
    });
    (
        if dirty {
            WorkingTreeMaterial::Dirty
        } else {
            WorkingTreeMaterial::Clean
        },
        rust,
        non_rust_present,
    )
}

fn strict_nonlegacy_noncheap(path: &std::path::Path) -> bool {
    is_material_verify_path(path)
        && !is_legacy_material_verify_path(path)
        && !crate::verify::plan::is_non_code_cheap_path(path)
}

fn path_needs_non_rust_probe(path: &std::path::Path) -> bool {
    strict_nonlegacy_noncheap(path) || is_license_path(path)
}

fn is_license_path(path: &std::path::Path) -> bool {
    let norm = path.to_string_lossy().replace('\\', "/");
    let norm = norm.trim_start_matches("./");
    norm == "LICENSE"
}

/// True when the working tree has **material** changes that verify should not
/// ignore when there is no saved impact packet (0135 final codex P1).
///
/// Material = any changed path except an explicit exemption list (0549 D8,
/// overturning the 0321 extension allowlist so a dirty `.txt` template or
/// `.csv` fixture is not mistaken for a clean tree): `.ledgerful/**`,
/// PATH/test shims such as a root `cargo.bat`, and `.git/`, `target/`,
/// `node_modules/` trees.
///
/// On git discovery/status failure, returns false so clean EmptyChanges still
/// works in non-git fixtures (Unavailable ≠ Dirty).
fn working_tree_has_material_changes(material: WorkingTreeMaterial) -> bool {
    matches!(material, WorkingTreeMaterial::Dirty)
}

/// Print the cheap-command sentence when every recorded result is `git --version`.
///
/// Returns true when the sentence was printed. Callers that would otherwise
/// print a line equal to `Verification passed` skip that line.
fn print_cheap_command_line(
    results: &[crate::verify::results::VerificationResult],
    overall_pass: bool,
) -> bool {
    let commands: Vec<&str> = results
        .iter()
        .map(|result| result.command.as_str())
        .collect();
    if !recorded_commands_are_only_git_version(&commands) {
        return false;
    }
    if overall_pass {
        println!("{CHEAP_COMMAND_RECORDED_SENTENCE}");
    } else {
        println!("{CHEAP_COMMAND_FAILED_SENTENCE}");
    }
    true
}

fn execution_assurance_for(
    steps: &[VerificationStep],
    results: &[crate::verify::results::VerificationResult],
    plan_source: Option<crate::verify::plan::PlanSource>,
    manual_requested: bool,
    preview: bool,
    refused: bool,
) -> crate::verify::assurance::ExecutionAssuranceJson {
    build_execution_assurance(AssuranceInputs {
        planned_steps: steps,
        results,
        plan_source,
        manual_requested,
        preview,
        refused,
    })
}

#[derive(Clone, Copy)]
struct SelectionInvocation<'a> {
    manual_requested: bool,
    scope: VerifyScope,
    prediction_state: PredictionState,
    impact_freshness: Option<&'a ImpactFreshness>,
    /// 0698: the Deno, Python, Go or Node fast outcome, when one applies.
    fast_check: Option<&'a fast_outcome::FastCheckOutcome>,
    /// 0874: changed files that no check of this run covers.
    not_examined: &'a [String],
    /// `--base-ref`, when it was given.
    base: Option<&'a VerifyBaseJson>,
}

impl SelectionInvocation<'_> {
    fn build(
        self,
        steps: &[VerificationStep],
        results: &[VerificationResult],
        plan: Option<&VerificationPlan>,
        preview: bool,
        warning_count: usize,
    ) -> SelectionEvidenceJson {
        build_selection_evidence(SelectionEvidenceInputs {
            planned_steps: steps,
            results,
            plan_source: plan.and_then(|p| p.source.clone()),
            manual_requested: self.manual_requested,
            preview,
            refused: plan.is_some_and(|p| p.refused),
            scope_requested: self.scope,
            fallback_reason: plan.and_then(|p| p.fallback_reason.as_deref()),
            prediction_state: self.prediction_state,
            warning_count,
            impact_freshness: self.impact_freshness,
        })
    }
}

fn is_material_verify_path(path: &std::path::Path) -> bool {
    let norm = path.to_string_lossy().replace('\\', "/");
    let norm = norm.trim_start_matches("./");
    // PATH/test shim used by empty-repo verify tests — not product source.
    if norm.eq_ignore_ascii_case("cargo.bat")
        || norm.eq_ignore_ascii_case("cargo.cmd")
        || norm.eq_ignore_ascii_case("cargo")
    {
        return false;
    }
    // 0549 D8: VCS and build-output trees are never material.
    const EXEMPT_DIRS: &[&str] = &[".ledgerful", ".git", "target", "node_modules"];
    if norm.split('/').next().is_some_and(|first| {
        EXEMPT_DIRS
            .iter()
            .any(|exempt| crate::verify::plan::path_component_matches(first, exempt))
    }) {
        return false;
    }
    true
}

/// Pre-0549 extension allowlist, kept for repositories where the embedded
/// lookup does not run (no Rust profile; non-Rust embedding is 0570).
fn is_legacy_material_verify_path(path: &std::path::Path) -> bool {
    crate::verify::plan::is_legacy_material_path(path)
}

fn manual_step(command: String, timeout_secs: u64) -> VerificationStep {
    VerificationStep {
        description: "Manually requested verification command".to_string(),
        command,
        timeout_secs,
        shell: true,
        budget_source: Some("manual".to_string()),
    }
}

#[cfg(test)]
mod material_verify_path_tests {
    use super::is_material_verify_path;
    use std::path::Path;

    #[test]
    fn sources_without_tests_line_names_a_few_then_the_number() {
        let files: Vec<String> = ["a.rs", "b.rs", "c.rs", "d.rs", "e.rs"]
            .map(String::from)
            .to_vec();
        assert_eq!(super::sources_without_tests_line(&[]), None);
        assert_eq!(
            super::sources_without_tests_line(&files[..1]).as_deref(),
            Some("Changed sources with no known test: a.rs.")
        );
        assert_eq!(
            super::sources_without_tests_line(&files).as_deref(),
            Some("Changed sources with no known test: a.rs, b.rs, c.rs and 2 more (5 in all).")
        );
    }

    #[test]
    fn cpp_source_and_header_are_material() {
        assert!(is_material_verify_path(Path::new("src/widget.cpp")));
        assert!(is_material_verify_path(Path::new("include/widget.hpp")));
        assert!(is_material_verify_path(Path::new("src/main.c")));
        assert!(is_material_verify_path(Path::new("src/lib.h")));
        assert!(is_material_verify_path(Path::new("src/util.cc")));
        assert!(is_material_verify_path(Path::new("src/util.cxx")));
        assert!(is_material_verify_path(Path::new("include/types.hh")));
        assert!(is_material_verify_path(Path::new("include/types.hxx")));
        assert!(is_material_verify_path(Path::new("include/types.h++")));
    }

    #[test]
    fn ledgerful_and_non_source_not_material() {
        assert!(!is_material_verify_path(Path::new(
            ".ledgerful/state/ledger.cozo"
        )));
        assert!(!is_material_verify_path(Path::new(".ledgerful/state/x")));
        assert!(!is_material_verify_path(Path::new("cargo.bat")));
        assert!(!is_material_verify_path(Path::new("target/debug/x.rs")));
        assert!(!is_material_verify_path(Path::new("node_modules/a/b.js")));
        assert!(!is_material_verify_path(Path::new(".git/HEAD")));
    }

    #[test]
    fn non_source_templates_and_data_are_material_0549() {
        // 0549 D8: the 0321 `notes.txt` lock is deliberately overturned; an
        // embedded template or fixture must not read as a clean tree.
        assert!(is_material_verify_path(Path::new("notes.txt")));
        assert!(is_material_verify_path(Path::new("templates/message.txt")));
        assert!(is_material_verify_path(Path::new("data/x.csv")));
        assert!(is_material_verify_path(Path::new("assets/logo.png")));
        assert!(is_material_verify_path(Path::new("tests/fixtures/a.bin")));
    }

    #[test]
    fn packaging_homebrew_rb_is_material() {
        assert!(is_material_verify_path(Path::new(
            "packaging/homebrew/ledgerful.rb"
        )));
        assert!(is_material_verify_path(Path::new(
            "packaging/scoop/ledgerful.json"
        )));
    }
}

#[cfg(test)]
mod overlay_fast_tests {
    use super::{is_material_verify_path, overlay_fast_classifier_packet};
    use crate::impact::packet::{ChangedFile, ImpactPacket};
    use crate::state::layout::Layout;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use tempfile::tempdir;

    fn git(cwd: &Path, args: &[&str]) -> std::process::Output {
        Command::new("git")
            .args(args)
            .current_dir(cwd)
            .env("GIT_AUTHOR_NAME", "test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .output()
            .expect("git command")
    }

    fn init_repo_with_commit(dir: &Path) {
        assert!(git(dir, &["init", "-b", "main"]).status.success());
        assert!(
            git(dir, &["config", "user.email", "test@example.com"])
                .status
                .success()
        );
        assert!(git(dir, &["config", "user.name", "test"]).status.success());
        fs::write(dir.join("README.md"), "hello\n").expect("write tracked");
        assert!(git(dir, &["add", "."]).status.success());
        assert!(git(dir, &["commit", "-m", "init"]).status.success());
    }

    fn overlay_paths(dir: &Path, snapshot: ImpactPacket) -> Vec<String> {
        let root = camino::Utf8Path::from_path(dir).expect("utf8 path");
        let layout = Layout::new(root);
        let overlaid = overlay_fast_classifier_packet(&layout, snapshot).expect("overlay");
        let mut paths: Vec<String> = overlaid
            .changes
            .iter()
            .map(|c| c.path.to_string_lossy().replace('\\', "/"))
            .collect();
        paths.sort();
        paths
    }

    fn snapshot_with_src() -> ImpactPacket {
        ImpactPacket {
            head_hash: Some("stale-snapshot-hash".to_string()),
            changes: vec![ChangedFile {
                path: PathBuf::from("src/foo.rs"),
                status: "Modified".to_string(),
                ..Default::default()
            }],
            ..ImpactPacket::default()
        }
    }

    fn unknown_live_plan(
        root: &Path,
        snapshot: Option<&ImpactPacket>,
        profile: &crate::platform::repository::RepositoryProfile,
        allow_full: bool,
    ) -> crate::verify::plan::VerificationPlan {
        let layout = Layout::new(camino::Utf8Path::from_path(root).unwrap());
        super::build_fast_scoped_from_overlay_or_fail_closed(
            snapshot,
            &layout,
            &crate::policy::rules::Rules::default(),
            &[],
            &crate::config::model::VerifyConfig::default(),
            profile,
            None,
            false,
            allow_full,
            Some(crate::verify::plan::RustCrates::Unknown("unreadable")),
            false,
            None,
        )
        .0
    }

    #[rstest::rstest]
    #[case("docs/example.txt", false)]
    #[case("LICENSE", false)]
    #[case("notes.txt", true)]
    fn unknown_detection_uses_actual_live_path_cheapness(
        #[case] path: &str,
        #[case] refused: bool,
    ) {
        let dir = tempdir().unwrap();
        init_repo_with_commit(dir.path());
        let changed = dir.path().join(path);
        fs::create_dir_all(changed.parent().unwrap()).unwrap();
        fs::write(changed, "changed").unwrap();
        let snapshot = snapshot_with_src();
        let plan = unknown_live_plan(
            dir.path(),
            Some(&snapshot),
            &crate::platform::repository::RepositoryProfile::default(),
            false,
        );
        assert_eq!(plan.refused, refused, "{:?}", plan.fallback_reason);
        assert!(plan.steps.is_empty());
        if refused {
            assert!(
                plan.fallback_reason
                    .as_deref()
                    .unwrap()
                    .contains("Rust detection inconclusive: unreadable")
            );
        } else {
            assert_eq!(plan.fallback_reason, None);
        }
    }

    #[test]
    fn unknown_detection_with_failed_overlay_does_not_trust_cheap_snapshot() {
        let dir = tempdir().unwrap(); // intentionally not a Git repository
        let snapshot = ImpactPacket {
            changes: vec![ChangedFile {
                path: "README.md".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let plan = unknown_live_plan(
            dir.path(),
            Some(&snapshot),
            &crate::platform::repository::RepositoryProfile::default(),
            true,
        );
        assert!(plan.refused);
        assert!(plan.steps.is_empty());
        assert!(
            plan.fallback_reason
                .as_deref()
                .unwrap()
                .contains("Rust detection inconclusive: unreadable")
        );
    }

    #[test]
    fn unknown_detection_cheap_live_path_keeps_broken_root_manifest_guard() {
        let dir = tempdir().unwrap();
        init_repo_with_commit(dir.path());
        fs::write(dir.path().join("Cargo.toml"), "not valid toml {{{").unwrap();
        fs::write(dir.path().join("LICENSE"), "changed").unwrap();
        let profile = crate::platform::repository::detect_repository(dir.path());
        let plan = unknown_live_plan(dir.path(), None, &profile, false);
        assert!(plan.refused);
        assert!(
            plan.fallback_reason
                .as_deref()
                .unwrap()
                .contains("malformed Cargo.toml")
        );
    }

    #[test]
    fn full_plan_keeps_a_report_only_when_it_describes_the_change() {
        let dir = tempdir().unwrap();
        init_repo_with_commit(dir.path());
        fs::write(dir.path().join("CHANGELOG.md"), "unreleased\n").unwrap();
        let layout = Layout::new(camino::Utf8Path::from_path(dir.path()).unwrap());
        let mut current = overlay_fast_classifier_packet(&layout, ImpactPacket::default()).unwrap();
        current.risk_reasons = vec!["from the report".to_string()];

        let mut packet = Some(current.clone());
        assert_eq!(
            super::use_live_change_for_full_plan(&layout, &mut packet),
            super::FullPlanChange::Saved
        );
        assert_eq!(packet.unwrap().risk_reasons, current.risk_reasons);

        let mut packet = Some(snapshot_with_src());
        assert_eq!(
            super::use_live_change_for_full_plan(&layout, &mut packet),
            super::FullPlanChange::Live
        );
        let paths: Vec<PathBuf> = packet
            .unwrap()
            .changes
            .into_iter()
            .map(|c| c.path)
            .collect();
        assert_eq!(paths, [PathBuf::from("CHANGELOG.md")]);
    }

    #[test]
    fn unreadable_change_applies_no_path_rule_and_says_so() {
        let dir = tempdir().unwrap(); // intentionally not a Git repository
        let layout = Layout::new(camino::Utf8Path::from_path(dir.path()).unwrap());
        let rules: crate::policy::rules::Rules = toml::from_str(
            "[[overrides]]\npattern = \"src/**\"\nrequired_verifications = [\"old-rule\"]\n",
        )
        .unwrap();
        let snapshot = snapshot_with_src();
        for saved in [Some(&snapshot), None] {
            let plan = super::build_fast_scoped_from_overlay_or_fail_closed(
                saved,
                &layout,
                &rules,
                &[],
                &crate::config::model::VerifyConfig::default(),
                &crate::platform::repository::RepositoryProfile::default(),
                None,
                false,
                true,
                None,
                false,
                None,
            )
            .0;
            assert!(!plan.steps.iter().any(|step| step.command == "old-rule"));
            assert!(
                plan.fallback_reason
                    .as_deref()
                    .unwrap()
                    .contains(super::PATH_RULES_NOT_APPLIED),
                "{:?}",
                plan.fallback_reason
            );
        }
    }

    #[test]
    fn overlay_fast_replaces_snapshot_changes_not_union() {
        let dir = tempdir().expect("tempdir");
        init_repo_with_commit(dir.path());
        fs::write(dir.path().join("CHANGELOG.md"), "unreleased\n").expect("changelog");
        fs::create_dir_all(dir.path().join("docs")).expect("docs dir");
        fs::write(dir.path().join("docs").join("installation.md"), "docs\n").expect("docs");

        let paths = overlay_paths(dir.path(), snapshot_with_src());
        assert!(
            paths.iter().any(|p| p == "CHANGELOG.md"),
            "live CHANGELOG must replace snapshot, got {paths:?}"
        );
        assert!(
            paths.iter().any(|p| p == "docs/installation.md"),
            "live docs must be classified, got {paths:?}"
        );
        assert!(
            !paths.iter().any(|p| p == "src/foo.rs"),
            "must replace snapshot src, not union, got {paths:?}"
        );
    }

    #[test]
    fn overlay_fast_sets_live_head_hash() {
        let dir = tempdir().expect("tempdir");
        init_repo_with_commit(dir.path());
        fs::write(dir.path().join("CHANGELOG.md"), "unreleased\n").expect("changelog");
        let root = camino::Utf8Path::from_path(dir.path()).expect("utf8 path");
        let layout = Layout::new(root);
        let overlaid =
            overlay_fast_classifier_packet(&layout, snapshot_with_src()).expect("overlay");
        let repo = crate::git::repo::open_repo(dir.path()).expect("open");
        let (live_head, _) = crate::git::repo::get_head_info(&repo).expect("head");
        assert_eq!(
            overlaid.head_hash, live_head,
            "overlay head_hash must be live HEAD, not snapshot"
        );
        assert_ne!(
            overlaid.head_hash.as_deref(),
            Some("stale-snapshot-hash"),
            "must not keep snapshot head"
        );
    }

    #[test]
    fn overlay_fast_retains_packaging_rb_drops_ledgerful_and_cargo_bat() {
        let dir = tempdir().expect("tempdir");
        init_repo_with_commit(dir.path());
        let pkg = dir.path().join("packaging").join("homebrew");
        fs::create_dir_all(&pkg).expect("packaging dir");
        fs::write(pkg.join("ledgerful.rb"), "class Ledgerful\n").expect("rb");
        let state = dir.path().join(".ledgerful").join("state");
        fs::create_dir_all(&state).expect("ledgerful state");
        fs::write(state.join("x"), "nope\n").expect("state file");
        fs::write(dir.path().join("cargo.bat"), "@echo off\n").expect("cargo.bat");

        let paths = overlay_paths(dir.path(), ImpactPacket::default());
        assert!(
            paths.iter().any(|p| p == "packaging/homebrew/ledgerful.rb"),
            "packaging rb must be retained, got {paths:?}"
        );
        assert!(
            !paths.iter().any(|p| p.contains(".ledgerful")),
            ".ledgerful must be ignore-filtered, got {paths:?}"
        );
        assert!(
            !paths.iter().any(|p| p.eq_ignore_ascii_case("cargo.bat")),
            "cargo.bat must not be classified, got {paths:?}"
        );
        assert!(!is_material_verify_path(Path::new("cargo.bat")));
        assert!(!is_material_verify_path(Path::new(".ledgerful/state/x")));
    }
}

#[cfg(test)]
mod base_ref_whitespace_tests {
    use super::*;
    use crate::verify::assurance::is_whitespace_check_since_commit;

    #[test]
    fn worktree_whitespace_check_compares_with_the_base_and_stays_a_known_command() {
        let merge_base = "0123456789abcdef0123456789abcdef01234567";
        let mut plan = VerificationPlan {
            source: None,
            steps: vec![
                manual_step("git diff --check".to_string(), 60),
                manual_step("git diff --cached --check".to_string(), 60),
            ],
            fallback_reason: None,
            refused: false,
        };
        check_whitespace_since(&mut plan, merge_base);
        assert_eq!(
            plan.steps[0].command,
            format!("git diff --check {merge_base}")
        );
        assert_eq!(plan.steps[1].command, "git diff --cached --check");
        assert!(is_whitespace_check_since_commit(&plan.steps[0].command));
        assert!(!is_whitespace_check_since_commit("git diff --check main"));
        assert!(!is_whitespace_check_since_commit("git diff --check"));
    }
}

#[cfg(test)]
mod execute_verify_json_gate_tests {
    /// DoD-15: clap-level fatal rejects before `execute_verify` runs — no path
    /// that could emit a partial `VerifyCliJson` payload.
    #[test]
    fn verify_json_invalid_scope_is_clap_fatal() {
        use crate::cli::Cli;
        use clap::Parser;
        let err = Cli::try_parse_from(["ledgerful", "verify", "--json", "--scope", "not-a-scope"]);
        assert!(
            err.is_err(),
            "invalid --scope under --json must fail at clap (fatal, no partial JSON)"
        );
        let msg = err.unwrap_err().to_string();
        assert!(
            msg.contains("not-a-scope") || msg.contains("scope") || msg.contains("fast"),
            "clap error should mention scope; got {msg}"
        );
    }

    /// DoD-15: mix-refuse stays an error (health+dry-run). Allowed diagnostic
    /// `--json` paths emit sibling kinds, not executed `VerifyCliJson`.
    #[test]
    fn verify_json_rejected_combos_are_errors_not_partial_payloads() {
        let src = include_str!("execute.rs");
        assert!(
            src.contains("refuse_mixed_verify_diagnostics(true, dry_run"),
            "health+dry-run must still refuse in execute"
        );
        assert!(
            src.contains("emit_verify_health_json"),
            "health+json must emit verifyHealth"
        );
        assert!(
            src.contains("emit_verify_dry_run_json"),
            "dry-run+json must emit verifyDryRun"
        );
        let prod = src
            .split("#[cfg(test)]")
            .next()
            .expect("production body before unit tests");
        assert!(
            !prod.contains("verify --json cannot be combined with --health"),
            "stale health+json refuse must not block the allow path"
        );
        assert!(
            !prod.contains("verify --json cannot be combined with --dry-run"),
            "stale dry-run+json refuse must not block the allow path"
        );
        // Emit-before-err boundary: executed JSON println is immediately before overall_pass check.
        let emit_idx = src
            .find("payload.to_json_string()")
            .expect("JSON emit site");
        let fail_idx = src
            .find("if report.overall_pass")
            .expect("overall_pass gate");
        assert!(
            emit_idx < fail_idx,
            "DoD-15 boundary: JSON must emit before validation-rejection Err"
        );
    }

    /// 0144 B1: dry-run must not print the plan-banner wall; both call sites gate
    /// `print_verify_plan` with `!dry_run` (and verbose && !json).
    #[test]
    fn execute_verify_print_verify_plan_gated_off_dry_run() {
        let src = include_str!("execute.rs");
        // Production body only — include_str also sees this test module.
        let prod = src
            .split("#[cfg(test)]")
            .next()
            .expect("production body before unit tests");
        let mut from = 0usize;
        let mut gated_sites = 0usize;
        while let Some(rel) = prod[from..].find("print_verify_plan(") {
            let abs = from + rel;
            // Look back a short window for the dry-run gate on the same call site.
            let window_start = abs.saturating_sub(120);
            let window = &prod[window_start..abs];
            assert!(
                window.contains("!dry_run"),
                "print_verify_plan at byte {abs} must be gated by !dry_run; nearby: {window:?}"
            );
            gated_sites += 1;
            from = abs + "print_verify_plan(".len();
        }
        assert!(
            gated_sites >= 2,
            "expected both config_plan and plan print_verify_plan sites; found {gated_sites}"
        );
    }

    /// 0288 DoD-3: auto-policy dry-run on a fully-clean tree must skip
    /// `OutcomePredictor::predict` via the material-changes gate — not by
    /// assigning `ctx.no_predict`. Bayesian `extract_dataset` stays after.
    #[test]
    fn execute_verify_clean_dry_run_skips_predict_not_no_predict_flag() {
        let src = include_str!("execute.rs");
        let prod = src
            .split("#[cfg(test)]")
            .next()
            .expect("production body before unit tests");
        assert!(
            !prod.contains("ctx.no_predict ="),
            "DoD-3: do not set ctx.no_predict (storage/packet warning gates)"
        );
        let predict_at = prod
            .find("OutcomePredictor::predict(&mut ctx)")
            .expect("predict call");
        let window_start = predict_at.saturating_sub(280);
        let gate = &prod[window_start..predict_at];
        assert!(
            gate.contains("dry_run")
                && gate.contains("working_tree_has_material_changes(working_material)"),
            "clean dry-run must gate predict with dry_run + the material snapshot; nearby: {gate:?}"
        );
        // 0549 D8 hoists ONE material snapshot and feeds it to prediction,
        // overlay, and JSON, so the gate argument is no longer the raw
        // `layout.root.as_std_path()` this test used to look for. Assert the
        // equivalent fact instead: that snapshot is still classified from the
        // real repo root path, not from an abstract flag.
        let unspaced: String = prod.chars().filter(|c| !c.is_whitespace()).collect();
        assert!(
            unspaced
                .contains("classify_working_tree_material(layout.root.as_std_path(),detect_rust,"),
            "material snapshot must be classified from the real repo root path"
        );
        let extract_at = prod
            .find("probability::extract_dataset")
            .expect("Bayesian extract_dataset");
        assert!(
            predict_at < extract_at,
            "extract_dataset must remain after the predict arm"
        );
    }
}

#[cfg(test)]
mod rust_detection_trigger_tests {
    use super::*;
    use crate::verify::plan::RustCrates;
    use std::cell::Cell;
    use std::path::{Path, PathBuf};

    fn change(path: &str) -> crate::git::FileChange {
        crate::git::FileChange {
            path: PathBuf::from(path),
            change_type: crate::git::ChangeType::Modified,
            is_staged: false,
        }
    }

    #[rstest::rstest]
    #[case(&[], true)]
    #[case(&["README.md"], true)]
    #[case(&["docs/guide.md", "data/a.json", "data/b.yaml", "data/c.sql"], true)]
    #[case(&["message.txt"], false)]
    fn not_needed_never_calls_discovery(#[case] paths: &[&str], #[case] enabled: bool) {
        let tmp = tempfile::tempdir().unwrap();
        // Even root presence cannot bypass the single materiality trigger.
        std::fs::write(tmp.path().join("Cargo.toml"), "[package]\nname=\"fx\"\n").unwrap();
        let changes: Vec<_> = paths.iter().map(|p| change(p)).collect();
        let (_, memo, _) = classify_material_changes(tmp.path(), &changes, enabled, |_| {
            panic!("NotNeeded must not discover Rust");
        });
        assert_eq!(memo, None);
    }

    #[rstest::rstest]
    #[case("Target/x.rs")]
    #[case("Node_Modules/a.js")]
    #[case(".LEDGERFUL/state/x.db")]
    #[case(".GIT/HEAD")]
    fn leading_exempt_components_share_platform_case_policy(#[case] path: &str) {
        assert_eq!(is_material_verify_path(Path::new(path)), !cfg!(windows));
        assert!(is_material_verify_path(Path::new("targeted/x.rs")));
    }

    #[test]
    fn multiple_strict_paths_compute_one_unknown_memo_and_stay_dirty() {
        let calls = Cell::new(0);
        let (material, memo, _) = classify_material_changes(
            Path::new("unused"),
            &[change("a.txt"), change("b.csv")],
            true,
            |_| {
                calls.set(calls.get() + 1);
                RustCrates::Unknown("unreadable")
            },
        );
        assert_eq!(calls.get(), 1);
        assert_eq!(material, WorkingTreeMaterial::Dirty);
        assert_eq!(memo, Some(RustCrates::Unknown("unreadable")));
    }

    #[test]
    fn absent_rust_keeps_non_source_legacy_clean() {
        let (material, memo, _) =
            classify_material_changes(Path::new("unused"), &[change("notes.txt")], true, |_| {
                RustCrates::Absent
            });
        assert_eq!(material, WorkingTreeMaterial::Clean);
        assert_eq!(memo, Some(RustCrates::Absent));
    }

    #[test]
    fn no_root_manifest_triggers_detection_for_a_docs_only_change() {
        // 0549 DoD-2: a nested-only repo must not return a zero-step green for
        // a referenced document. With no root manifest the root-based profile
        // cannot rule out crates below the root, so discovery must run even
        // though a `.md` edit matches strict *and* legacy materiality.
        let tmp = tempfile::tempdir().unwrap();
        let calls = Cell::new(0);
        let (material, memo, _) =
            classify_material_changes(tmp.path(), &[change("docs/contract.md")], true, |_| {
                calls.set(calls.get() + 1);
                RustCrates::Present
            });
        assert_eq!(calls.get(), 1);
        assert_eq!(material, WorkingTreeMaterial::Dirty);
        assert_eq!(memo, Some(RustCrates::Present));
    }

    #[test]
    fn root_manifest_keeps_a_docs_only_change_from_walking() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("Cargo.toml"), "[package]\nname=\"fx\"\n").unwrap();
        let (material, memo, _) =
            classify_material_changes(tmp.path(), &[change("docs/contract.md")], true, |_| {
                panic!("a root manifest plus a docs-only edit must not walk");
            });
        assert_eq!(material, WorkingTreeMaterial::Dirty);
        assert_eq!(memo, None);
    }

    #[test]
    fn no_root_manifest_still_respects_detect_rust_off() {
        let tmp = tempfile::tempdir().unwrap();
        let (material, memo, _) =
            classify_material_changes(tmp.path(), &[change("docs/contract.md")], false, |_| {
                panic!("detect_rust=false must not walk")
            });
        assert_eq!(material, WorkingTreeMaterial::Dirty);
        assert_eq!(memo, None);
    }

    #[test]
    fn no_root_manifest_does_not_walk_for_a_non_cheap_legacy_only_change() {
        // `notes/guide.md` is legacy material (`.md`) but not cheap-set, so it
        // reaches the mapping/refusal route instead of the cheap plan. Walking
        // here would only add cost and could over-refuse a non-Rust repo.
        let tmp = tempfile::tempdir().unwrap();
        let (material, memo, _) =
            classify_material_changes(tmp.path(), &[change("notes/guide.md")], true, |_| {
                panic!("a non-cheap legacy-only change must not walk")
            });
        assert_eq!(material, WorkingTreeMaterial::Dirty);
        assert_eq!(memo, None);
    }

    #[test]
    #[allow(non_snake_case)] // project test naming: feature__condition__expected
    fn non_rust_txt_only__sources_present__is_dirty() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("app.py"), b"x = 1\n").unwrap();
        let (material, memo, present) =
            classify_material_changes(tmp.path(), &[change("notes.txt")], true, |_| {
                RustCrates::Absent
            });
        assert_eq!(material, WorkingTreeMaterial::Dirty);
        assert_eq!(memo, Some(RustCrates::Absent));
        assert!(present);
    }

    #[test]
    #[allow(non_snake_case)] // project test naming: feature__condition__expected
    fn non_rust_txt_only__no_sources__stays_clean() {
        let tmp = tempfile::tempdir().unwrap();
        let (material, memo, present) =
            classify_material_changes(tmp.path(), &[change("notes.txt")], true, |_| {
                RustCrates::Absent
            });
        assert_eq!(material, WorkingTreeMaterial::Clean);
        assert_eq!(memo, Some(RustCrates::Absent));
        assert!(!present);
    }

    #[test]
    #[allow(non_snake_case)] // project test naming: feature__condition__expected
    fn python_basename_helper__license_only_tree__is_dirty() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("app.py"), b"x = 1\n").unwrap();
        let (material, memo, present) =
            classify_material_changes(tmp.path(), &[change("LICENSE")], true, |_| {
                RustCrates::Absent
            });
        assert_eq!(material, WorkingTreeMaterial::Dirty);
        assert_eq!(memo, Some(RustCrates::Absent));
        assert!(present);
    }
}

#[cfg(test)]
mod owned_repository_gate_tests {
    use super::*;
    use crate::verify::plan::RustCrates;
    use std::cell::Cell;
    use std::path::{Path, PathBuf};

    type Outcome = (WorkingTreeMaterial, Option<RustCrates>, bool);

    fn change(path: &str) -> crate::git::FileChange {
        crate::git::FileChange {
            path: PathBuf::from(path),
            change_type: crate::git::ChangeType::Modified,
            is_staged: false,
        }
    }

    fn rename(from: &str, to: &str) -> crate::git::FileChange {
        crate::git::FileChange {
            path: PathBuf::from(to),
            change_type: crate::git::ChangeType::Renamed {
                old_path: PathBuf::from(from),
            },
            is_staged: true,
        }
    }

    /// A clean tree whose Rust memo is Absent: what the gate returns before the widening.
    fn clean_absent() -> Outcome {
        (WorkingTreeMaterial::Clean, Some(RustCrates::Absent), false)
    }

    /// Runs the widening with an `owns` probe that counts its calls and answers `owned`.
    fn widen(
        changes: &[crate::git::FileChange],
        outcome: Outcome,
        detect_nested: bool,
        owned: bool,
    ) -> (Outcome, usize) {
        let calls = Cell::new(0usize);
        let result = widen_gate_for_planner_owned_repository(
            Path::new("unused"),
            changes,
            outcome,
            detect_nested,
            |_| {
                calls.set(calls.get() + 1);
                owned
            },
        );
        (result, calls.get())
    }

    #[test]
    fn owned_repository_gate_lone_non_legacy_path_is_dirty_with_lever() {
        let (result, calls) = widen(&[change("setup.cfg")], clean_absent(), true, true);
        assert_eq!(
            result,
            (WorkingTreeMaterial::Dirty, Some(RustCrates::Absent), true)
        );
        assert_eq!(calls, 1);
    }

    #[test]
    fn owned_repository_gate_strict_memo_returns_input_without_probe() {
        for memo in [RustCrates::Present, RustCrates::Unknown("unreadable")] {
            let input = (WorkingTreeMaterial::Dirty, Some(memo), false);
            let (result, calls) = widen(&[change("notes.txt")], input, true, true);
            assert_eq!(result, input, "{memo:?}");
            assert_eq!(calls, 0, "{memo:?}");
        }
    }

    #[test]
    fn owned_repository_gate_not_owned_returns_input() {
        let (result, calls) = widen(&[change("setup.cfg")], clean_absent(), true, false);
        assert_eq!(result, clean_absent());
        assert_eq!(calls, 1);
    }

    #[test]
    fn owned_repository_gate_legacy_and_exempt_paths_return_input_without_probe() {
        let legacy = [
            "src/a.py",
            "a/a.go",
            "src/a.ts",
            "README.md",
            "docs/guide.md",
            "go.mod",
            "pyproject.toml",
            "packaging/logo.png",
        ];
        let exempt = [
            ".ledgerful/x",
            ".git/x.txt",
            "target/x.txt",
            "node_modules/x.txt",
            "cargo.bat",
            "target/x.go",
            "node_modules/x.js",
        ];
        for path in legacy.iter().chain(exempt.iter()) {
            let (result, calls) = widen(&[change(path)], clean_absent(), true, true);
            assert_eq!(result, clean_absent(), "{path}");
            assert_eq!(calls, 0, "{path}");
        }
    }

    #[test]
    fn owned_repository_gate_detect_nested_off_returns_input_without_probe() {
        let (result, calls) = widen(&[change("notes.txt")], clean_absent(), false, true);
        assert_eq!(result, clean_absent());
        assert_eq!(calls, 0);
    }

    #[test]
    fn owned_repository_gate_rename_into_docs_is_dirty_with_lever() {
        let (result, calls) = widen(
            &[rename("src/pkg/mod.py", "docs/mod.txt")],
            clean_absent(),
            true,
            true,
        );
        assert_eq!(
            result,
            (WorkingTreeMaterial::Dirty, Some(RustCrates::Absent), true)
        );
        assert_eq!(calls, 1);
    }
}

#[cfg(test)]
mod refusal_next_steps_tests {
    use super::refusal_next_steps;
    use crate::verify::plan::refuse_plan_for_trigger;

    /// 0855: only refusals that no index command can change have their own list.
    #[test]
    fn rust_and_index_refusals_keep_the_index_commands() {
        for trigger in [
            "test_mapping is empty; run `ledgerful index --incremental` or use `--auto-index`",
            "Rust detection inconclusive: unreadable directory",
            "no impact packet for dirty tree; run `ledgerful scan --impact`",
        ] {
            let reason = refuse_plan_for_trigger(trigger)
                .fallback_reason
                .unwrap_or_default();
            assert_eq!(
                refusal_next_steps(&reason),
                "Next: ledgerful index --incremental\n      ledgerful verify --scope fast --auto-index\n      ledgerful verify --scope full\n      ledgerful verify --scope fast --allow-full-fallback",
                "{reason}"
            );
        }
    }
}
