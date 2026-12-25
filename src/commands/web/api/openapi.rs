//! OpenAPI document generation for the Ledgerful web dashboard.

use crate::contracts::AffectedContract;

#[cfg(any(test, feature = "openapi", feature = "web"))]
use utoipa::OpenApi;

#[cfg(any(test, feature = "openapi", feature = "web"))]
use crate::commands::web::server::{
    __path_changes_handler, __path_config_handler, __path_events_handler,
    __path_get_change_evidence, __path_health_handler, __path_hotspots_handler,
    __path_ledger_handler, __path_ledger_search_handler, __path_ledger_tx_handler,
    __path_projects_handler, __path_session_exchange_handler, __path_session_handler,
    __path_snapshot_handler, __path_status_handler, __path_sync_status_handler,
};

#[cfg(any(test, feature = "openapi", feature = "web"))]
use crate::commands::web::api::handlers::{
    __path_compliance_export_handler, __path_compliance_signatures_handler,
    __path_compliance_summary_handler, __path_endpoints_changed_handler,
    __path_hotspots_trend_handler, __path_knowledge_graph_handler, __path_latest_impact_handler,
    __path_latest_verify_handler, __path_security_boundaries_handler, __path_trends_handler,
    __path_verify_health_handler, __path_verify_history_handler, __path_verify_steps_handler,
};

// Re-export shared types so the utoipa `#[openapi(components(schemas(...)))]`
// macro can resolve identifiers that live in `web::types`. They are declared
// `pub(crate)` there, so we re-export them at crate visibility.
pub(crate) use crate::commands::web::types::{
    AnswersState, AnswersStatus, ChangeEvidenceCapability, ChangeResponse, ChangedFileResponse,
    ChangesListResponse, ChangesQuery, ComplianceSignatureEntry, ComplianceSummaryResponse,
    ConfigResponse, DaemonEvent, EmbeddingState, EvidenceKey, HotspotResponse, HotspotTrendQuery,
    HotspotTrendResponse, HotspotTrendSeries, HotspotsQueryParams, KgEdge, KgNode,
    KnowledgeGraphQuery, KnowledgeGraphResponse, LedgerDetailResponse, LedgerEntryResponse,
    LedgerListQuery, LedgerSearchQuery, ProjectResponse, SecurityBoundariesResponse,
    SessionExchangeRequest, SessionExchangeResponse, SnapshotResponse, StatusResponse,
    SyncStatusResponse, TrendPointDto, TrendsQuery, TrendsResponse, UserSession,
    VerificationHealthResponse, VerificationStepResponse, VerificationTrendPoint,
    VerifyHistoryQuery,
};

#[cfg(any(test, feature = "openapi", feature = "web"))]
#[derive(OpenApi)]
#[openapi(
    info(
        title = "Ledgerful Daemon API",
        version = env!("CARGO_PKG_VERSION"),
        description = "Machine-readable OpenAPI contract for the Ledgerful daemon `/api/*` endpoints. Generated from the Rust DTOs via utoipa."
    ),
    paths(
        health_handler,
        session_handler,
        session_exchange_handler,
        snapshot_handler,
        status_handler,
        events_handler,
        projects_handler,
        ledger_handler,
        ledger_search_handler,
        ledger_tx_handler,
        changes_handler,
        get_change_evidence,
        hotspots_handler,
        config_handler,
        hotspots_trend_handler,
        latest_impact_handler,
        latest_verify_handler,
        verify_health_handler,
        verify_history_handler,
        verify_steps_handler,
        compliance_summary_handler,
        compliance_signatures_handler,
        compliance_export_handler,
        endpoints_changed_handler,
        security_boundaries_handler,
        knowledge_graph_handler,
        trends_handler,
        sync_status_handler
    ),
    modifiers(&DashboardSecurity),
    components(schemas(
        UserSession,
        SessionExchangeRequest,
        SessionExchangeResponse,
        SnapshotResponse,
        StatusResponse,
        AnswersStatus,
        AnswersState,
        EmbeddingState,
        DaemonEvent,
        ProjectResponse,
        LedgerEntryResponse,
        LedgerDetailResponse,
        ChangedFileResponse,
        LedgerListQuery,
        LedgerSearchQuery,
        ChangesQuery,
        ChangeResponse,
        ChangeEvidenceCapability,
        ChangesListResponse,
        EvidenceKey,
        HotspotsQueryParams,
        ConfigResponse,
        HotspotResponse,
        HotspotTrendQuery,
        HotspotTrendResponse,
        HotspotTrendSeries,
        VerificationHealthResponse,
        VerifyHistoryQuery,
        VerificationTrendPoint,
        VerificationStepResponse,
        ComplianceSummaryResponse,
        ComplianceSignatureEntry,
        AffectedContract,
        SecurityBoundariesResponse,
        KnowledgeGraphQuery,
        KnowledgeGraphResponse,
        KgNode,
        KgEdge,
        SyncStatusResponse,
        TrendsQuery,
        TrendsResponse,
        TrendPointDto,
        crate::commands::web::error::ProblemDetail
    )),
    tags(
        (name = "health", description = "Daemon liveness"),
        (name = "session", description = "Current user session and single-use handoff exchange"),
        (name = "snapshot", description = "Summary metrics"),
        (name = "status", description = "Daemon health status"),
        (name = "events", description = "Authenticated SSE push channel for daemon status / ledger drift"),
        (name = "projects", description = "Project list"),
        (name = "ledger", description = "Ledger transactions"),
        (name = "changes", description = "Recent changes"),
        (name = "hotspots", description = "Hotspot rankings and trends"),
        (name = "reports", description = "Latest impact/verify report JSON"),
        (name = "verify", description = "Verification health/history/steps"),
        (name = "compliance", description = "Compliance summary/signatures/export"),
        (name = "endpoints", description = "Affected API contracts"),
        (name = "security", description = "Security boundaries"),
        (name = "knowledge-graph", description = "CozoDB knowledge-graph subgraph"),
        (name = "config", description = "Daemon configuration"),
        (name = "trends", description = "Project-level trend series"),
        (name = "sync", description = "Local M0 sync state")
    )
)]
pub struct ApiDoc;

#[cfg(any(test, feature = "openapi", feature = "web"))]
struct DashboardSecurity;

#[cfg(any(test, feature = "openapi", feature = "web"))]
impl utoipa::Modify for DashboardSecurity {
    fn modify(&self, api: &mut utoipa::openapi::OpenApi) {
        use utoipa::openapi::security::{
            Http, HttpAuthScheme, SecurityRequirement, SecurityScheme,
        };
        if let Some(components) = &mut api.components {
            components.add_security_scheme(
                "changeEvidenceBearer",
                SecurityScheme::Http(Http::new(HttpAuthScheme::Bearer)),
            );
        }
        api.security = Some(vec![SecurityRequirement::new(
            "changeEvidenceBearer",
            Vec::<String>::new(),
        )]);
        // These operations are registered outside the dashboard bearer middleware.
        if let Some(operation) = api
            .paths
            .paths
            .get_mut("/health")
            .and_then(|path| path.get.as_mut())
        {
            operation.security = Some(Vec::new());
        }
        if let Some(operation) = api
            .paths
            .paths
            .get_mut("/api/session/exchange")
            .and_then(|path| path.post.as_mut())
        {
            operation.security = Some(Vec::new());
        }
    }
}

/// Generate the canonical OpenAPI JSON string for this build.
#[cfg(any(test, feature = "openapi", feature = "web"))]
pub fn generate_openapi_json() -> String {
    use utoipa::OpenApi;
    ApiDoc::openapi().to_pretty_json().unwrap_or_else(|e| {
        tracing::error!("OpenAPI serialization failed: {e}");
        String::from("{}")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generate_openapi_json_produces_valid_json() {
        let json = generate_openapi_json();
        assert!(json.starts_with('{'));
        let parsed: serde_json::Value = serde_json::from_str(&json).expect("OpenAPI JSON parses");
        assert!(parsed.get("openapi").is_some());
    }

    #[test]
    fn openapi_info_version_matches_cargo_pkg_version() {
        let json = generate_openapi_json();
        let parsed: serde_json::Value = serde_json::from_str(&json).expect("OpenAPI JSON parses");
        let version = parsed
            .get("info")
            .and_then(|i| i.get("version"))
            .and_then(|v| v.as_str())
            .expect("info.version present");
        assert_eq!(
            version,
            env!("CARGO_PKG_VERSION"),
            "OpenAPI info.version must track CARGO_PKG_VERSION (0146)"
        );
    }

    /// T-1a (0625): both places the `days` query parameter of `GET /api/trends` is published
    /// advertise the range the handler clamps to.
    #[test]
    fn trends_days_parameter_advertises_the_clamp_range() {
        use crate::commands::web::types::{TRENDS_DAYS_MAX, TRENDS_DAYS_MIN};
        let json = generate_openapi_json();
        let doc: serde_json::Value = serde_json::from_str(&json).expect("OpenAPI JSON parses");
        let param_schema = doc["paths"]["/api/trends"]["get"]["parameters"]
            .as_array()
            .expect("/api/trends GET parameters array")
            .iter()
            .find(|p| p["name"] == "days")
            .map(|p| p["schema"].clone())
            .expect("days parameter on /api/trends");
        let component = doc["components"]["schemas"]["TrendsQuery"]["properties"]["days"].clone();
        for (location, schema) in [
            (
                "paths./api/trends.get.parameters[days].schema",
                &param_schema,
            ),
            ("components.schemas.TrendsQuery.properties.days", &component),
        ] {
            assert_eq!(
                schema["minimum"].as_f64(),
                Some(TRENDS_DAYS_MIN as f64),
                "{location}: minimum must be {TRENDS_DAYS_MIN}, schema = {schema}"
            );
            assert_eq!(
                schema["maximum"].as_f64(),
                Some(TRENDS_DAYS_MAX as f64),
                "{location}: maximum must be {TRENDS_DAYS_MAX}, schema = {schema}"
            );
        }
    }

    /// 0629: the evidence problem schema publishes `causeCode` as an optional string with no
    /// enum; the four required properties are unchanged.
    #[test]
    fn evidence_problem_schema_publishes_an_optional_cause_code() {
        let parsed: serde_json::Value =
            serde_json::from_str(&generate_openapi_json()).expect("OpenAPI JSON parses");
        let schema = &parsed["components"]["schemas"]["EvidenceProblemSchema"];
        let cause = &schema["properties"]["causeCode"];
        assert!(cause.is_object(), "causeCode missing: {schema}");
        let is_string = match &cause["type"] {
            serde_json::Value::String(kind) => kind == "string",
            serde_json::Value::Array(kinds) => kinds.iter().any(|kind| kind == "string"),
            _ => false,
        };
        assert!(is_string, "causeCode is not a string: {cause}");
        assert!(
            cause.get("enum").is_none(),
            "causeCode must not be an enum: {cause}"
        );
        let required: Vec<&str> = schema["required"]
            .as_array()
            .expect("required list")
            .iter()
            .filter_map(serde_json::Value::as_str)
            .collect();
        for key in ["type", "title", "status", "reasonCode"] {
            assert!(
                required.contains(&key),
                "{key} must stay required: {required:?}"
            );
        }
        assert!(
            !required.contains(&"causeCode"),
            "causeCode must be optional"
        );
    }
}
