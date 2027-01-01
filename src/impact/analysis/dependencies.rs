use crate::config::model::Config;
use crate::impact::analysis::ImpactProvider;
use crate::impact::enrichment::removed_callers::REMOVED_EVIDENCE;
use crate::impact::packet::{
    ApiRoute, BlastEdge, BlastRadius, Callee, ChangedFile, ImpactPacket, ReasonRole, RiskImpact,
    RiskReason, RouteChange, StructuralCoupling, route_address,
};
use crate::impact::path_class::normalize_path;
use crate::impact::temporal::TouchedPaths;
use crate::index::call_graph::VALUE_EVIDENCE;
use crate::index::resolve::{Family, file_family};
use crate::index::symbols::SymbolKind;
use crate::policy::rules::Rules;
use miette::Result;
use std::collections::BTreeSet;
use std::path::Path;

/// Whether every edge behind the coupling is a function handed over by name,
/// so the caller does not call it there (0797).
fn only_by_name(blast: &BlastRadius, coupling: &StructuralCoupling) -> bool {
    let mut edges = blast
        .edges
        .iter()
        .filter(|e| {
            e.hop == 1
                && e.from_symbol == coupling.caller_symbol_name
                && e.to_symbol == coupling.callee_symbol_name
                && Path::new(&e.from_file) == coupling.caller_file_path
        })
        .peekable();
    edges.peek().is_some() && edges.all(by_name)
}

/// Whether the function is only handed over by name there.
fn by_name(edge: &BlastEdge) -> bool {
    edge.evidence
        .trim_start_matches(REMOVED_EVIDENCE)
        .starts_with(VALUE_EVIDENCE)
}

/// Whether `callee` is the function `qualified` of `file`.
fn is_function(callee: &Callee, file: &ChangedFile, qualified: &str) -> bool {
    let to_file = normalize_path(&callee.file);
    callee.name == qualified
        && std::iter::once(&file.path)
            .chain(&file.old_path)
            .any(|path| normalize_path(&path.to_string_lossy()) == to_file)
}

/// Whether a test runner calls `name` of `path` by its name, so that no code has
/// to. A `conftest.py` holds fixtures, which can have such a name too.
fn run_by_name(path: &str, name: &str, kind: &SymbolKind) -> bool {
    let function = matches!(kind, SymbolKind::Function | SymbolKind::Method);
    match file_family(path) {
        Some(Family::Python) => {
            !is_conftest(path) && name.starts_with(if function { "test" } else { "Test" })
        }
        Some(Family::Go) => {
            function
                && path.ends_with("_test.go")
                && ["Test", "Benchmark", "Fuzz", "Example"]
                    .iter()
                    .filter_map(|prefix| name.strip_prefix(prefix))
                    .any(|rest| !rest.starts_with(char::is_lowercase))
        }
        _ => false,
    }
}

fn is_conftest(path: &str) -> bool {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    name.eq_ignore_ascii_case("conftest.py")
}

/// Whether nothing outside `file` can still need `qualified` of its tests, which
/// the change removed, or gave a new signature, when no user of it was found
/// (0824). A user of a type, of a method, and of a function in another language
/// can be missed: then this is `false`.
pub(crate) fn surely_unused(
    packet: &ImpactPacket,
    file: &ChangedFile,
    qualified: &str,
    kind: &SymbolKind,
    removed: bool,
) -> bool {
    let path = file.old_path.as_ref().unwrap_or(&file.path);
    let path = path.to_string_lossy();
    let name = qualified.rsplit([':', '.']).next().unwrap_or(qualified);
    if run_by_name(&path, name, kind) {
        return true;
    }
    let found_by_search = match file_family(&path) {
        Some(Family::Rust) => true,
        // pytest hands a fixture to a test by its name.
        Some(Family::Python) => !(removed && is_conftest(&path)),
        // A removed one is not found behind `h.make()` outside a function.
        Some(Family::Script) => !removed,
        Some(Family::C | Family::Go | Family::Java) | None => false,
    };
    let basis = &packet.change_basis;
    found_by_search
        && *kind == SymbolKind::Function
        && basis.callers_searched
        && basis
            .callees
            .values()
            .any(|callee| is_function(callee, file, qualified))
}

/// A caller of the function `qualified` of `file` that is outside the change and
/// no test, so the change did not update it (0819). A function handed over by
/// name is no proof, nor is a call of a namesake in this or another file.
/// With `tests_too` a caller that is a test counts as well, and so does one
/// that only hands the function over by name (0824).
pub(crate) fn outside_user<'a>(
    packet: &'a ImpactPacket,
    touched: &TouchedPaths,
    file: &ChangedFile,
    qualified: &str,
    tests_too: bool,
) -> Option<&'a StructuralCoupling> {
    let callees = &packet.change_basis.callees;
    let is_it = |id: i64| {
        callees
            .get(&id)
            .is_some_and(|callee| is_function(callee, file, qualified))
    };
    let name = qualified.rsplit([':', '.']).next().unwrap_or(qualified);
    packet.structural_couplings.iter().find(|coupling| {
        let callee = coupling.callee_symbol_name.as_str();
        let named = callee == name
            || callee
                .strip_suffix(name)
                .is_some_and(|start| start.ends_with("::"));
        let left_out = coupling.caller_is_test && !tests_too;
        if !named || left_out || touched.contains(&coupling.caller_file_path) {
            return false;
        }
        // It has no edge.
        if coupling.is_file_use() {
            let mut users = packet.change_basis.file_users.iter();
            return users.any(|(user, id)| *user == coupling.caller_file_path && is_it(*id));
        }
        let Some(blast) = packet.blast_radius.as_ref() else {
            return true;
        };
        let mut edges = blast.edges.iter().filter(|e| {
            e.hop == 1
                && e.from_symbol == coupling.caller_symbol_name
                && e.to_symbol == coupling.callee_symbol_name
                && Path::new(&e.from_file) == coupling.caller_file_path
        });
        // A call without an edge was cut from the list, so nothing proves which
        // function it means.
        edges.any(|e| e.callee_id.is_some_and(is_it) && (tests_too || !by_name(e)))
    })
}

/// Whether the only changed symbols that `coupling` can lead to are classes.
fn is_class(packet: &ImpactPacket, coupling: &StructuralCoupling) -> bool {
    // A removed or moved class is no current symbol of its old file (0901).
    let gone = packet
        .changes
        .iter()
        .filter_map(|c| packet.symbol_comparison(c))
        .flat_map(|c| c.removed_classes.iter().chain(&c.moved_classes));
    let symbols = packet
        .changes
        .iter()
        .flat_map(|c| c.symbols.iter().flatten())
        .chain(gone);
    let mut named = symbols
        .filter(|s| s.name == coupling.callee_symbol_name)
        .peekable();
    named.peek().is_some() && named.all(|s| s.kind == SymbolKind::Class)
}

/// "calls", "makes" for a class whose object is made (0899), or "uses" for a file that names a function outside any function or a
/// function that is handed over by name.
pub(crate) fn use_verb(packet: &ImpactPacket, coupling: &StructuralCoupling) -> &'static str {
    let blast = packet.blast_radius.as_ref();
    if coupling.is_file_use() || blast.is_some_and(|blast| only_by_name(blast, coupling)) {
        "uses"
    } else if is_class(packet, coupling) {
        "makes"
    } else {
        "calls"
    }
}

/// Provider that analyzes dependency-related risk: coupling, data contracts, and APIs.
pub struct DependencyImpactProvider;

impl ImpactProvider for DependencyImpactProvider {
    fn name(&self) -> &'static str {
        "Dependency Impact Provider"
    }

    fn analyze(
        &self,
        packet: &ImpactPacket,
        _rules: &Rules,
        config: &Config,
    ) -> Result<RiskImpact> {
        let mut reasons = Vec::new();

        // 1. Structural Coupling Risk
        // The callers a reader has to look at first: outside the change, then
        // inside, then tests. The order is kept otherwise.
        let touched = TouchedPaths::of(&packet.changes);
        let mut callers: Vec<_> = packet.structural_couplings.iter().collect();
        callers.sort_by_key(|c| (c.caller_is_test, touched.contains(&c.caller_file_path)));
        // The reason tells names only: one that reads like an earlier one, for a
        // caller of the same name in another file, goes behind all others.
        let mut told = BTreeSet::new();
        let (first, repeated): (Vec<_>, Vec<_>) = callers
            .into_iter()
            .partition(|c| told.insert((&c.caller_symbol_name, &c.callee_symbol_name)));
        // Two callers are enough to name.
        for coupling in first.into_iter().chain(repeated).take(2) {
            let (caller, callee) = (&coupling.caller_symbol_name, &coupling.callee_symbol_name);
            // Two functions of one name would read as one that calls itself (0788).
            let place = if caller == callee {
                let path = coupling.caller_file_path.to_string_lossy();
                format!(" ({})", path.replace('\\', "/"))
            } else {
                String::new()
            };
            let verb = use_verb(packet, coupling);
            let text = format!("Structurally coupled: {caller}{place} {verb} {callee}");
            // Only a caller that the change does not touch and that is no test
            // still has to be checked (0819).
            let reason = if coupling.caller_is_test || touched.contains(&coupling.caller_file_path)
            {
                RiskReason::low(text)
            } else {
                RiskReason::medium(text).with_role(ReasonRole::Code)
            };
            reasons.push(reason);
        }

        // Routes and models of a compared file are reasons only when they
        // changed (0732). A path can be listed twice; it is compared once.
        let compared = packet.change_basis.surfaces.as_ref();

        // 2. Data Contract Risk
        let mut counted = BTreeSet::new();
        for change in &packet.changes {
            let weight = config.impact.get_path_weight(&change.path);
            let path = normalize_path(&change.path.to_string_lossy());
            match compared.and_then(|files| files.get(&change.path)?.models.as_ref()) {
                Some(models) => {
                    if counted.insert(&change.path) {
                        for model in models {
                            let what = if model.removed { "removed" } else { "changed" };
                            let text =
                                format!("Data model {what}: {} ({})", model.name, model.kind);
                            let reason = if model.added {
                                RiskReason::low(text)
                            } else {
                                // Nothing links a model to its users.
                                RiskReason::medium(text)
                            };
                            reasons.push(
                                reason
                                    .with_role(ReasonRole::Code)
                                    .for_test_code(packet.is_test_code(change))
                                    .for_path_weight(weight)
                                    .about(&path, &model.name, None),
                            );
                        }
                    }
                }
                None => {
                    for model in &change.data_models {
                        let text = format!(
                            "Data model changed: {} ({})",
                            model.model_name, model.model_kind
                        );
                        reasons.push(
                            surface_of(change, text)
                                .with_role(ReasonRole::Code)
                                .for_test_code(packet.is_test_code(change))
                                .for_path_weight(weight)
                                .about(&path, &model.model_name, None),
                        );
                    }
                }
            }
        }

        // 3. API Surface Risk
        let mut counted = BTreeSet::new();
        for change in &packet.changes {
            let weight = config.impact.get_path_weight(&change.path);
            match compared.and_then(|files| files.get(&change.path)?.routes.as_ref()) {
                Some(routes) => {
                    if counted.insert(&change.path) {
                        for route in routes {
                            let what = if route.removed {
                                "removal"
                            } else if route.added {
                                "route added"
                            } else {
                                "route change"
                            };
                            let text = format!(
                                "Public API {what}: {} {}",
                                route.method,
                                address_of(route, &change.api_routes)
                            );
                            let reason = if route.added {
                                RiskReason::low(text)
                            } else {
                                RiskReason::medium(text)
                            };
                            reasons.push(
                                reason
                                    .with_role(ReasonRole::Code)
                                    .for_test_code(packet.is_test_code(change))
                                    .for_path_weight(weight),
                            );
                        }
                    }
                }
                None => {
                    for route in &change.api_routes {
                        let text = format!(
                            "Public API route change: {} {}",
                            route.method,
                            route_address(
                                &route.framework,
                                route.mount_prefix.as_deref(),
                                &route.path_pattern
                            )
                        );
                        reasons.push(
                            surface_of(change, text)
                                .with_role(ReasonRole::Code)
                                .for_test_code(packet.is_test_code(change))
                                .for_path_weight(weight),
                        );
                    }
                }
            }
        }

        // 4. SDK Dependencies
        if let Some(ref delta) = packet.sdk_dependencies_delta {
            for sdk in &delta.added {
                reasons.push(RiskReason::low(format!(
                    "New SDK dependency: {}",
                    sdk.sdk_name
                )));
            }
            for sdk in &delta.modified {
                reasons.push(RiskReason::low(format!(
                    "Modified SDK dependency: {}",
                    sdk.sdk_name
                )));
            }
        }

        // 5. Cross-Service Impact
        if let Some(ref delta) = packet.service_map_delta {
            let count = delta.affected_services.len();
            if count >= config.coverage.services.cross_service_elevation_threshold as usize {
                reasons.push(RiskReason::medium(format!(
                    "Cross-service change affecting {} services",
                    count
                )));
            }
        }

        Ok(RiskImpact { reasons })
    }
}

/// The address of a compared route. The mount can stand in another file. It is
/// of the router, so it is taken from the indexed routes of the same router,
/// when they agree on one prefix. A route whose router is not in the index has
/// the prefix of the file itself.
fn address_of(route: &RouteChange, indexed: &[ApiRoute]) -> String {
    let own = route.own_prefix.as_deref().unwrap_or("");
    let mut prefixes = indexed
        .iter()
        .filter(|row| route.router.is_some() && row.router == route.router)
        .map(|row| whole_prefix(row, own));
    let prefix = prefixes
        .next()
        .filter(|first| prefixes.all(|other| other == *first))
        .unwrap_or_else(|| own.to_string());
    route_address(
        &route.framework,
        Some(prefix.as_str()).filter(|prefix| !prefix.is_empty()),
        &route.path_pattern,
    )
}

/// The prefix of an indexed route when its file gives it `own` now. In Flask the
/// prefix of a mount replaces that of the file, so it holds whatever `own` is.
fn whole_prefix(row: &ApiRoute, own: &str) -> String {
    let whole = row.mount_prefix.as_deref().unwrap_or("");
    match whole.strip_suffix(row.own_prefix.as_deref().unwrap_or("")) {
        Some("") => own.to_string(),
        Some(outer) if row.framework != "flask" => format!("{outer}{own}"),
        _ => whole.to_string(),
    }
}

/// A route or model of a file that was not compared: new in a new file, else
/// it may have changed.
fn surface_of(file: &ChangedFile, text: String) -> RiskReason {
    if file.status == "Added" {
        RiskReason::low(text)
    } else {
        RiskReason::medium(text)
    }
}

#[cfg(test)]
mod tests {
    use super::DependencyImpactProvider;
    use crate::config::model::Config;
    use crate::impact::analysis::ImpactProvider;
    use crate::impact::packet::{ImpactPacket, Service, ServiceMapDelta};
    use crate::policy::rules::Rules;
    use std::path::PathBuf;

    #[test]
    fn callers_outside_the_change_are_named_first_and_tests_last() {
        use crate::impact::packet::{ChangedFile, StructuralCoupling};
        let caller = |name: &str| StructuralCoupling {
            caller_symbol_name: name.to_string(),
            callee_symbol_name: "f".to_string(),
            caller_file_path: PathBuf::from(if name.contains("in") {
                "src/in.rs"
            } else {
                "src/out.rs"
            }),
            caller_is_test: name.contains("test"),
        };
        let cases: [(&[&str], &[&str]); 11] = [
            (&[], &[]),
            (&["a_test_in"], &["a_test_in"]),
            (&["a_test_in", "b_test_out"], &["b_test_out", "a_test_in"]),
            (&["a_test_in", "b_in"], &["b_in", "a_test_in"]),
            (
                &["a_test_out", "b_test_in", "c_in", "d_out"],
                &["d_out", "c_in"],
            ),
            (&["a_in", "b_in", "c_out"], &["c_out", "a_in"]),
            (&["a_out", "b_out", "c_out"], &["a_out", "b_out"]),
            (
                &["a_test_out", "b_test_out", "c_in"],
                &["c_in", "a_test_out"],
            ),
            // Callers of one name.
            (&["a_out", "a_out", "b_out"], &["a_out", "b_out"]),
            (&["a_out", "a_out", "b_test_in"], &["a_out", "b_test_in"]),
            (&["a_out", "a_out"], &["a_out", "a_out"]),
        ];
        for (callers, told) in cases {
            let packet = ImpactPacket {
                changes: vec![ChangedFile {
                    path: PathBuf::from("src/in.rs"),
                    ..ChangedFile::default()
                }],
                structural_couplings: callers.iter().map(|name| caller(name)).collect(),
                ..ImpactPacket::default()
            };
            let impact = DependencyImpactProvider
                .analyze(&packet, &Rules::default(), &Config::default())
                .expect("analyze");
            let expected: Vec<String> = told
                .iter()
                .map(|name| format!("Structurally coupled: {name} calls f"))
                .collect();
            assert_eq!(impact.texts(), expected, "{callers:?}");
            // Only a caller outside the change that is no test asks for more (0819).
            for reason in &impact.reasons {
                let outside = !reason.text.contains("_in") && !reason.text.contains("test");
                assert_eq!(
                    reason.level == crate::impact::packet::RiskLevel::Medium,
                    outside,
                    "{callers:?} {reason:?}"
                );
            }
        }
    }

    #[test]
    fn a_caller_with_the_name_of_what_it_calls_is_told_with_its_file() {
        use crate::impact::packet::StructuralCoupling;
        let packet = ImpactPacket {
            structural_couplings: vec![StructuralCoupling {
                caller_symbol_name: "load".to_string(),
                callee_symbol_name: "load".to_string(),
                caller_file_path: PathBuf::from("src").join("data.ts"),
                caller_is_test: false,
            }],
            ..ImpactPacket::default()
        };
        let impact = DependencyImpactProvider
            .analyze(&packet, &Rules::default(), &Config::default())
            .expect("analyze");
        assert_eq!(
            impact.texts(),
            ["Structurally coupled: load (src/data.ts) calls load"]
        );
    }

    #[test]
    fn routes_and_models_of_test_code_are_low() {
        use crate::impact::packet::{ApiRoute, DataModel};
        use crate::impact::packet::{ChangedFile, RiskLevel};
        for (path, expected) in [
            ("app/models.py", RiskLevel::Medium),
            ("app/tests.py", RiskLevel::Low),
            ("app/conftest.py", RiskLevel::Low),
            ("tests/models.py", RiskLevel::Low),
        ] {
            let packet = ImpactPacket {
                changes: vec![ChangedFile {
                    path: PathBuf::from(path),
                    status: "Modified".to_string(),
                    data_models: vec![DataModel {
                        model_name: "Cart".to_string(),
                        model_kind: "STRUCT".to_string(),
                        confidence: 1.0,
                        evidence: None,
                    }],
                    api_routes: vec![ApiRoute {
                        method: "GET".to_string(),
                        path_pattern: "/cart".to_string(),
                        handler_symbol_name: None,
                        framework: "flask".to_string(),
                        route_source: "DECORATOR".to_string(),
                        mount_prefix: None,
                        own_prefix: None,
                        router: None,
                        is_dynamic: false,
                        route_confidence: 1.0,
                        evidence: String::new(),
                        auth_requirements: None,
                        schema_refs: None,
                        owning_service: None,
                        consumers: None,
                    }],
                    ..ChangedFile::default()
                }],
                ..ImpactPacket::default()
            };
            let impact = DependencyImpactProvider
                .analyze(&packet, &Rules::default(), &Config::default())
                .expect("analyze");
            let levels: Vec<_> = impact.reasons.iter().map(|reason| reason.level).collect();
            assert_eq!(levels, [expected, expected], "{path}");
        }
    }

    #[test]
    fn the_address_has_the_prefix_of_the_mount() {
        use super::address_of;
        use crate::impact::packet::{ApiRoute, RouteChange};
        let text = |value: &str| Some(value.to_string()).filter(|value| !value.is_empty());
        let row = |router: &str, framework: &str, whole: &str, own: &str| ApiRoute {
            method: "GET".to_string(),
            path_pattern: "/new".to_string(),
            handler_symbol_name: None,
            framework: framework.to_string(),
            route_source: "DECORATOR".to_string(),
            mount_prefix: text(whole),
            own_prefix: text(own),
            router: text(router),
            is_dynamic: false,
            route_confidence: 1.0,
            evidence: String::new(),
            auth_requirements: None,
            schema_refs: None,
            owning_service: None,
            consumers: None,
        };
        let address = |router: &str, own: &str, rows: &[ApiRoute]| {
            let route = RouteChange {
                method: "GET".to_string(),
                path_pattern: "/new".to_string(),
                framework: rows
                    .first()
                    .map_or("Express", |row| row.framework.as_str())
                    .to_string(),
                own_prefix: text(own),
                router: text(router),
                added: false,
                removed: false,
            };
            address_of(&route, rows)
        };
        // The mount replaces the prefix of the file.
        let flask = [row("bp", "flask", "/orders", "/old")];
        assert_eq!(address("bp", "/old", &flask), "/orders/new");
        assert_eq!(address("bp", "/v2", &flask), "/orders/new");
        // The mount stands before the prefix of the file, which can be edited.
        let fastapi = [row("api", "fastapi", "/api/old", "/old")];
        assert_eq!(address("api", "/old", &fastapi), "/api/old/new");
        assert_eq!(address("api", "/v2", &fastapi), "/api/v2/new");
        let axum = [row("router", "Axum", "/api/old", "/old")];
        assert_eq!(address("router", "/v2", &axum), "/api/v2/new");
        // Axum serves `/` of a nested router at the prefix, the others below it.
        let root = |framework: &str, prefix: &str| {
            crate::impact::packet::route_address(framework, Some(prefix), "/")
        };
        assert_eq!(root("Axum", "/users"), "/users");
        assert_eq!(root("Axum", "/users/"), "/users/");
        assert_eq!(root("fastapi", "/users"), "/users/");
        // The prefix of the file only.
        let alone = [row("bp", "flask", "/old", "/old")];
        assert_eq!(address("bp", "/v2", &alone), "/v2/new");
        // Two routers of one file with the same path.
        let two = [
            row("public", "flask", "/api/public", "/public"),
            row("admin", "flask", "/api/admin", "/admin"),
        ];
        assert_eq!(address("public", "/public", &two), "/api/public/new");
        assert_eq!(address("admin", "/admin", &two), "/api/admin/new");
        // A router that is not in the index, or that no other file can mount.
        assert_eq!(address("other", "/old", &two), "/old/new");
        assert_eq!(address("", "/old", &two), "/old/new");
        let differ = [
            row("default", "express", "/a", ""),
            row("default", "express", "/b", ""),
        ];
        assert_eq!(address("default", "", &differ), "/new");
    }

    fn named(name: &str) -> Service {
        Service {
            name: name.to_string(),
            directory: PathBuf::from(name),
            routes: Vec::new(),
            data_models: Vec::new(),
            owners: Vec::new(),
            runtime_name: None,
            queues: Vec::new(),
            topics: Vec::new(),
            rpc_endpoints: Vec::new(),
        }
    }

    fn packet_with(affected: &[&str], extra_services: &[&str]) -> ImpactPacket {
        let mut names: Vec<&str> = affected.to_vec();
        names.extend(extra_services.iter().copied());
        names.sort_unstable();
        names.dedup();
        ImpactPacket {
            service_map_delta: Some(ServiceMapDelta {
                services: names.iter().copied().map(named).collect(),
                affected_services: affected.iter().map(|name| (*name).to_string()).collect(),
                cross_service_edges: Vec::new(),
                total_services: names.len(),
            }),
            ..Default::default()
        }
    }

    #[test]
    fn cross_service_elevation_counts_filtered_affected_services() {
        let config = Config::default();
        assert_eq!(
            config.coverage.services.cross_service_elevation_threshold,
            2
        );
        let rules = Rules::default();
        let provider = DependencyImpactProvider;

        // "src" is the directory label and "billing" is a neighbor. Neither is affected.
        let one = packet_with(&["web"], &["src", "billing"]);
        let one_impact = provider.analyze(&one, &rules, &config).unwrap();
        assert!(
            one_impact
                .texts()
                .iter()
                .all(|reason| !reason.contains("Cross-service change affecting")),
            "{:?}",
            one_impact.texts()
        );
        assert_eq!(one_impact.level(), None);

        let two = packet_with(&["billing", "web"], &["notify"]);
        let two_impact = provider.analyze(&two, &rules, &config).unwrap();
        assert_eq!(
            two_impact.texts(),
            vec!["Cross-service change affecting 2 services".to_string()]
        );
        assert_eq!(
            two_impact.level(),
            Some(crate::impact::packet::RiskLevel::Medium)
        );
    }
}
