mod adr_lifecycle;
mod ask_auto_scan;
mod ask_empty_tree;
mod ask_kg_fallback;
mod ask_structural_queries;
mod bench;
mod binstall_metadata;
mod bridge_ask_tests;
mod bridge_export_tests;
mod bridge_import_tests;
mod bridge_ipc_tests;
mod bridge_lineage_tests;
mod bridge_notify_tests;
mod bridge_query_tests;
mod bridge_tests;
mod bump_manifests;
mod cargo_lock_orphan_pruning;
mod cedar_orphan_pruning;
mod ci_prediction;
mod cli_architecture;
mod cli_architecture_proposal;
mod cli_ask;
mod cli_attribute_functions;
mod cli_audit;
#[cfg(feature = "web")]
mod cli_axum_mounts;
mod cli_base_methods;
mod cli_baseline;
mod cli_before_init;
mod cli_binary;
mod cli_c_calls;
mod cli_call_graph_state;
mod cli_call_reach;
mod cli_change_context;
mod cli_change_evidence;
mod cli_ci;
mod cli_class_calls;
mod cli_class_methods;
mod cli_config;
mod cli_config_models;
mod cli_config_set;
mod cli_configure;
mod cli_constructor_calls;
mod cli_coupling_direction;
mod cli_cwd_honesty;
mod cli_data_models_populated;
mod cli_dead_code;
mod cli_dead_code_prune;
mod cli_default_imports;
mod cli_default_template_ignore_floor;
mod cli_dependencies;
mod cli_dependency_changes;
mod cli_deploy_impact_populated;
mod cli_deploy_manifests;
mod cli_derived_rows;
mod cli_doctor;
mod cli_doctor_hook_refresh;
mod cli_dogfood_0186;
mod cli_dx1_prompts;
mod cli_dx7_config_hints;
mod cli_entry_reasons;
mod cli_env_reasons;
mod cli_export_provenance;
mod cli_federate;
mod cli_field_methods;
mod cli_file_uses;
mod cli_function_forms;
mod cli_gate;
mod cli_gate_names_blockers;
mod cli_go_calls;
mod cli_gone_imports;
mod cli_graph_export;
mod cli_graph_path;
mod cli_hook_repair;
mod cli_hotspots;
mod cli_hotspots_explain;
mod cli_impact;
mod cli_imported_objects;
mod cli_incremental_skip;
mod cli_index;
mod cli_index_full_history;
mod cli_index_of_another_commit;
mod cli_index_options;
mod cli_index_repair;
mod cli_init;
mod cli_inline_handlers;
mod cli_inline_modules;
mod cli_intent_demo;
mod cli_java_calls;
mod cli_json_list_envelope;
mod cli_ledger_gc;
mod cli_ledger_graph;
mod cli_ledger_stack;
mod cli_ledger_validator_list;
mod cli_local_names;
mod cli_made_classes;
mod cli_member_values;
mod cli_migration_prompt;
mod cli_misleading_messages;
mod cli_module_calls;
mod cli_module_function;
mod cli_named_callers;
mod cli_namespaces;
mod cli_no_fast_check;
mod cli_no_guessed_calls;
mod cli_not_examined;
mod cli_plain_call_imports;
mod cli_pre_push_committed;
mod cli_prospective_paths;
mod cli_prototype_methods;
mod cli_python_class_order;
mod cli_python_constructors;
mod cli_python_flat_tests;
mod cli_python_rows_of_calls;
mod cli_python_unused_methods;
mod cli_qualified_python_classes;
mod cli_range_flows;
mod cli_read_list;
mod cli_rebound_python_variables;
mod cli_release;
mod cli_removed_callers;
mod cli_removed_classes;
mod cli_reset;
mod cli_returned_objects;
mod cli_review_symbols;
mod cli_route_mounts;
mod cli_routes_of_each_file;
mod cli_scan;
mod cli_scannability;
mod cli_script_tests;
mod cli_search;
mod cli_search_trigrams;
mod cli_self_methods;
mod cli_semantic_honesty;
mod cli_semantic_portions;
mod cli_semantic_progress_0161;
mod cli_services_diff_messaging;
mod cli_services_diff_populated;
mod cli_session;
mod cli_session_notice;
mod cli_setup;
mod cli_sibling_helpers;
mod cli_sparse_empty_states;
mod cli_surfaces;
mod cli_symbols;
mod cli_table_style;
mod cli_test_code_risk;
mod cli_this_methods;
mod cli_typescript_field_types;
mod cli_typescript_return_types;
mod cli_update;
#[cfg(feature = "usage-metrics")]
mod cli_usage;
mod cli_value_refs;
mod cli_variable_methods;
mod cli_verify;
mod cli_verify_assurance;
mod cli_verify_base_ref;
mod cli_verify_coverage;
mod cli_verify_embedded;
mod cli_verify_embedded_qualification;
mod cli_verify_explain_test_mapping;
mod cli_verify_fast_non_code;
mod cli_verify_path_rules;
mod cli_verify_rules;
mod cli_verify_stacks;
mod cli_viz;
mod cli_watch;
mod cli_young_project;
mod common;
mod complexity_scoring;
mod config_schema_diff_honesty;
mod cozo_refusal_recovery;
mod cozo_schema_migration;
mod cozo_vector_ops;
mod cozodb_integrity;
mod cross_platform_doctor;
mod crypto_key_migrate;
mod daemon_lifecycle;
mod demo_command;
mod doc_generation;
mod dotenv_origin;
mod dump_rust_tree;
#[cfg(feature = "export")]
mod export_cli_parity;
#[cfg(feature = "export")]
mod export_control_tests;
mod federated_discovery;
mod gate_mode;
mod hook_commit_msg;
mod hook_entry_binding;
mod hook_links;
mod hook_portable;
mod hook_post_commit;
mod hook_post_merge;
mod hotspot_ranking;
mod impact_verify_pipeline;
mod incremental_graph_consistency;
mod java_index;
mod latest_impact_freshness;
mod ledger_adopt;
mod ledger_adr;
mod ledger_bulk;
mod ledger_chain_hash;
mod ledger_cli_parsing;
mod ledger_crypto;
mod ledger_diagnose;
mod ledger_drift;
mod ledger_enforcement;
mod ledger_enforcement_gate;
mod ledger_export_public;
mod ledger_federation;
mod ledger_git_commit;
mod ledger_graph_edges;
mod ledger_lifecycle;
mod ledger_provenance;
mod ledger_re_sign;
mod ledger_search;
mod ledger_search_cli;
mod ledger_signature_fix;
mod lifecycle_integrity;
mod m33_migration;
mod milestone_j_remediation;
mod narrative_golden;
mod observability_cedar_graph_test;
mod observability_empty_honesty;
mod observability_preview;
mod path_security;
mod pending_entity_collision;
mod persistence;
mod platform_windows;
mod platform_wsl;
mod policy_check;
mod policy_integration;
mod predictor;
mod protected_paths_defaults;
mod qualify_packets;
mod recovery_boundaries;
mod repro_w2_extraction;
mod require_secret;
mod risk_analysis;
mod rollup;
mod rust_parser_modular;
mod scan_pr_tests;
mod scip_integration;
mod search_correctness;
mod search_definition_witness;
mod semantic_search;
mod symbol_identity;
mod tantivy_hardening;
mod temporal_coupling;
mod test_mapping_graph;
mod track_f_repro;
mod track_k4_services;
mod track_ta34;
mod track_z2_repro;
mod track_z3_repro;
mod track_z4_repro;
mod track_z5_repro;
mod track_z6_repro;
mod watch_graph_sync;
mod watch_keeps_callers;

#[test]
fn test_integration_harness_init() {
    // Basic test to ensure the harness compiles and runs.
    let init = true;
    assert!(init);
}

#[cfg(feature = "sync")]
mod sync_apply;
#[cfg(feature = "sync")]
mod sync_bundle;
#[cfg(feature = "sync")]
mod sync_crypto;
#[cfg(feature = "sync")]
mod sync_extract;
#[cfg(feature = "sync")]
mod sync_golden;
#[cfg(feature = "sync")]
mod sync_hlc;
#[cfg(feature = "sync")]
mod sync_init;
#[cfg(feature = "sync")]
mod sync_pair;
#[cfg(feature = "sync")]
mod sync_setup;
#[cfg(feature = "sync")]
mod sync_transport;
mod timings;
mod track_ta12;
#[cfg(feature = "sync")]
mod verify_synced_signatures;

/// 0614 PR-2 (D3): commit-msg hook drafts only with a loopback model.
mod hook_draft_loopback;
/// 0073 MCP cloud-egress process-level tests (spawn env + real ask child).
/// Not gated on mcp feature: exercises the CLI binary with spawn-env pairs,
/// not the MCP stdio server.
mod mcp_cloud_egress;
#[cfg(feature = "mcp")]
mod mcp_server;
/// 0614 PR-1 (D2): `LEDGERFUL_NO_NETWORK` authoritative for model network.
mod no_network_egress;

#[cfg(feature = "daemon")]
mod cli_daemon_help;
mod cli_damaged_database;
mod cli_tests_command;
#[cfg(feature = "web")]
mod cli_web_status;
#[cfg(all(feature = "web", feature = "mcp"))]
mod cross_surface_contract;
#[cfg(feature = "web")]
mod openapi_contract;
#[cfg(feature = "web")]
mod web_api;
#[cfg(feature = "web")]
mod web_change_evidence;
#[cfg(all(feature = "web", any(windows, target_os = "linux")))]
mod web_change_evidence_special;
#[cfg(feature = "web")]
mod web_security;
#[cfg(feature = "web")]
mod web_verification_evidence;
