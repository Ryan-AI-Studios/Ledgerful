use crate::impact::enrichment::{EnrichmentContext, EnrichmentProvider, previous_version};
use crate::impact::packet::{ImpactPacket, PreviousContent, RuntimeUsageDelta, primary_changes};
use crate::index::runtime_usage::extract_runtime_usage;
use miette::Result;

pub struct RuntimeUsageProvider;

impl EnrichmentProvider for RuntimeUsageProvider {
    fn name(&self) -> &'static str {
        "Runtime Usage Enrichment Provider"
    }

    fn enrich(&self, context: &EnrichmentContext, packet: &mut ImpactPacket) -> Result<()> {
        previous_version::load(&context.project_root, packet);
        let Some(files) = packet.change_basis.files.as_ref() else {
            return Ok(());
        };
        let mut deltas = Vec::new();

        for change in primary_changes(&packet.changes) {
            let current_env_vars = change
                .runtime_usage
                .as_ref()
                .map(|u| u.env_vars.len())
                .unwrap_or(0);
            let current_env_var_names: Vec<String> = change
                .runtime_usage
                .as_ref()
                .map(|u| u.env_vars.clone())
                .unwrap_or_default();
            let current_config_keys = change
                .runtime_usage
                .as_ref()
                .map(|u| u.config_keys.len())
                .unwrap_or(0);

            let mut previous_env_vars = 0;
            let mut previous_env_var_names: Vec<String> = Vec::new();
            let mut previous_config_keys = 0;

            match files.get(&change.path).map(|basis| &basis.previous) {
                Some(PreviousContent::Text(content)) => {
                    if let Some(prev_usage) = extract_runtime_usage(&change.path, content) {
                        previous_env_vars = prev_usage.env_vars.len();
                        previous_env_var_names = prev_usage.env_vars;
                        previous_config_keys = prev_usage.config_keys.len();
                    }
                }
                Some(PreviousContent::Absent) => {}
                // Nothing to compare with: claim no difference.
                Some(PreviousContent::Unknown) | None => continue,
            }

            let identity_changed = {
                let same_len = current_env_var_names.len() == previous_env_var_names.len();
                !same_len || current_env_var_names != previous_env_var_names
            };

            if current_env_vars != previous_env_vars
                || current_config_keys != previous_config_keys
                || identity_changed
            {
                deltas.push(RuntimeUsageDelta {
                    file_path: change.path.to_string_lossy().to_string(),
                    env_vars_previous_count: previous_env_vars,
                    env_vars_current_count: current_env_vars,
                    config_keys_previous_count: previous_config_keys,
                    config_keys_current_count: current_config_keys,
                    env_vars_previous: previous_env_var_names,
                    env_vars_current: current_env_var_names,
                });
            }
        }

        packet.set_runtime_usage_delta(deltas);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::impact::packet::{ChangedFile, FileAnalysisStatus};
    use crate::state::migrations::get_migrations;
    use crate::state::storage::StorageManager;
    use rusqlite::Connection;
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    #[test]
    fn enrich_no_runtime_usage_when_no_changes() {
        let mut conn = Connection::open_in_memory().unwrap();
        get_migrations().to_latest(&mut conn).unwrap();
        let storage = StorageManager::init_from_conn(conn);
        let config = crate::config::model::Config::default();
        let context = EnrichmentContext {
            storage: &storage,
            config: &config,
            file_id_map: HashMap::new(),
            project_root: PathBuf::from(r"C:\dev\ledgerful"),
            warnings: Arc::new(Mutex::new(Vec::new())),
            deadline: std::time::Instant::now() + std::time::Duration::from_secs(120),
            skip_git_history_enrichment: false,
            history_budget: None,
            overall_deadline: None,
        };
        let mut packet = ImpactPacket::default();

        RuntimeUsageProvider.enrich(&context, &mut packet).unwrap();

        assert!(packet.runtime_usage_delta.is_empty());
    }

    #[test]
    fn enrich_no_delta_when_counts_unchanged() {
        let mut conn = Connection::open_in_memory().unwrap();
        get_migrations().to_latest(&mut conn).unwrap();
        let storage = StorageManager::init_from_conn(conn);
        let config = crate::config::model::Config::default();
        let context = EnrichmentContext {
            storage: &storage,
            config: &config,
            file_id_map: HashMap::new(),
            project_root: PathBuf::from(r"C:\dev\ledgerful"),
            warnings: Arc::new(Mutex::new(Vec::new())),
            deadline: std::time::Instant::now() + std::time::Duration::from_secs(120),
            skip_git_history_enrichment: false,
            history_budget: None,
            overall_deadline: None,
        };
        let mut packet = ImpactPacket {
            changes: vec![ChangedFile {
                path: PathBuf::from("nonexistent.rs"),
                status: "Modified".to_string(),
                old_path: None,
                is_staged: false,
                symbols: None,
                imports: None,
                runtime_usage: None,
                analysis_status: FileAnalysisStatus::default(),
                analysis_warnings: Vec::new(),
                api_routes: Vec::new(),
                data_models: Vec::new(),
                ci_gates: Vec::new(),
            }],
            ..Default::default()
        };

        RuntimeUsageProvider.enrich(&context, &mut packet).unwrap();

        assert!(packet.runtime_usage_delta.is_empty());
    }
}
