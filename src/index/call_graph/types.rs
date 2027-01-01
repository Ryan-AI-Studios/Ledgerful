use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CallKind {
    Direct,
    MethodCall,
    TraitDispatch,
    Dynamic,
    External,
}

impl CallKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            CallKind::Direct => "DIRECT",
            CallKind::MethodCall => "METHOD_CALL",
            CallKind::TraitDispatch => "TRAIT_DISPATCH",
            CallKind::Dynamic => "DYNAMIC",
            CallKind::External => "EXTERNAL",
        }
    }

    pub fn default_confidence(&self) -> f64 {
        match self {
            CallKind::Direct | CallKind::MethodCall => 1.0,
            CallKind::TraitDispatch => 0.8,
            CallKind::Dynamic => 0.5,
            CallKind::External => 0.3,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ResolutionStatus {
    Resolved,
    Ambiguous,
    Unresolved,
    Capped,
}

impl ResolutionStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            ResolutionStatus::Resolved => "RESOLVED",
            ResolutionStatus::Ambiguous => "AMBIGUOUS",
            ResolutionStatus::Unresolved => "UNRESOLVED",
            ResolutionStatus::Capped => "CAPPED",
        }
    }
}

/// The start of the evidence of a function that is handed over by name and not
/// called there (0797). Such a row is stored only with a target.
pub(crate) const VALUE_EVIDENCE: &str = "value:";

/// Ends the evidence of a use of the module function by its own name, inside it
/// (0814).
pub(crate) const ITSELF_EVIDENCE: &str = " #itself";
/// Ends the evidence of a use of the own name of another function value inside
/// it (0815). The callee is the name of the row of that function.
pub(crate) const OWN_EVIDENCE: &str = " #own";

/// Before the class at the end of the evidence of `new List().push()` in a
/// script (0818).
pub(crate) const NEW_EVIDENCE: &str = " #new:";

/// The class of [`NEW_EVIDENCE`].
pub(crate) fn constructed(evidence: &str) -> Option<&str> {
    let (_, class) = evidence.rsplit_once(NEW_EVIDENCE)?;
    let named = |c: char| c.is_alphanumeric() || matches!(c, '_' | '$');
    (evidence.starts_with("method_call:") && !class.is_empty() && class.chars().all(named))
        .then_some(class)
}

/// Before the name in front of a Go call and the paths of the imports that it
/// can be, `=path` for a written alias, at the end of the evidence (0863). `.`
/// stands for the dot imports of a plain call.
pub(crate) const GO_EVIDENCE: &str = " #go:";

/// Before what a Go file says of the receiver of a method call, as JSON, at the
/// end of the evidence, after [`GO_EVIDENCE`] (0877).
pub(crate) const GO_RECEIVER_EVIDENCE: &str = " #gorecv:";

/// The evidence of a Go call without its marks, the receiver of
/// [`GO_RECEIVER_EVIDENCE`], and the imports of [`GO_EVIDENCE`].
pub(crate) fn go_marks(evidence: &str) -> (&str, Option<&str>, Option<&str>) {
    let (rest, receiver) = match evidence.rsplit_once(GO_RECEIVER_EVIDENCE) {
        Some((rest, receiver)) if receiver.starts_with('{') => (rest, Some(receiver)),
        _ => (evidence, None),
    };
    match rest.rsplit_once(GO_EVIDENCE) {
        Some((text, imports)) => (text, receiver, Some(imports)),
        None => (rest, receiver, None),
    }
}

/// Before what a Java file says of a call, as JSON, at the end of the evidence
/// (0870).
pub(crate) const JAVA_EVIDENCE: &str = " #java:";

/// Before `Owner.name` at the end of the evidence of `this.name` or `super.name`
/// in a script, when the file says which method that is (0816).
pub(crate) const THIS_EVIDENCE: &str = " #this:";
/// Before the imported base class at the end of that evidence, when the method
/// can only be one of it.
pub(crate) const SUPER_EVIDENCE: &str = " #super:";
/// Ends the evidence of `super().name` of Python when nothing says which method
/// that is: it is not linked by its name (0823).
pub(crate) const ABOVE_EVIDENCE: &str = " #above";
/// Ends the evidence of `x().name()`, `"a".name()` and the like in Python (0908)
/// and in scripts (0907), where the object is a call, a construction or a
/// literal: it is linked by its class only, never by its name.
pub(crate) const EXPRESSION_EVIDENCE: &str = " #expr";

/// Before the class of the calling file around `self.name` of Python, at the end
/// of the evidence or before a [`SUPER_EVIDENCE`] mark: the order of Python
/// through all classes above is asked when nothing else gives a target (0906).
pub(crate) const ORDER_EVIDENCE: &str = " #order:";

/// The evidence without the mark of [`ORDER_EVIDENCE`] and what follows it, and
/// the class of that mark.
pub(crate) fn order_mark(evidence: &str) -> Option<(&str, &str)> {
    let (text, rest) = evidence.rsplit_once(ORDER_EVIDENCE)?;
    let class = rest
        .split_once(SUPER_EVIDENCE)
        .map_or(rest, |(class, _)| class);
    let named = !class.is_empty() && class.chars().all(|c| c.is_alphanumeric() || c == '_');
    named.then_some((text, class))
}

/// What the mark of `this.name` or `super.name` says (0816).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ThisMark<'e> {
    /// The qualified name of a method of the caller's file.
    Own(&'e str),
    /// The name under which the file imports a base class.
    Base(&'e str),
}

/// The mark of [`THIS_EVIDENCE`] or [`SUPER_EVIDENCE`].
pub(crate) fn this_mark(evidence: &str) -> Option<ThisMark<'_>> {
    let named = |text: &str| {
        !text.is_empty()
            && text
                .chars()
                .all(|c| c.is_alphanumeric() || matches!(c, '_' | '$' | '#' | '.'))
    };
    if let Some((_, own)) = evidence.rsplit_once(THIS_EVIDENCE)
        && named(own)
    {
        return Some(ThisMark::Own(own));
    }
    let (_, base) = evidence.rsplit_once(SUPER_EVIDENCE)?;
    named(base).then_some(ThisMark::Base(base))
}

/// Before `Owner.constructor`, `Owner.__init__` or `Owner.__new__` at the end of the evidence of
/// a construction whose class stands in the calling file (0822).
pub(crate) const INIT_EVIDENCE: &str = " #init:";
/// Before the imported base class at the end of that evidence, when only it can
/// have the constructor.
pub(crate) const INIT_BASE_EVIDENCE: &str = " #initbase:";

/// Before the class of the calling file that a construction makes, when it has no
/// constructor of its own and the file has none above it (0899). A mark of
/// [`INIT_BASE_EVIDENCE`] can follow.
pub(crate) const MADE_EVIDENCE: &str = " #made:";

/// What the mark of a construction says (0822).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InitMark<'e> {
    /// The qualified name of a constructor of the caller's file.
    Own(&'e str),
    /// The name under which the file imports a base class.
    Base(&'e str),
}

/// The class of the mark [`MADE_EVIDENCE`] (0899).
pub(crate) fn made_mark(evidence: &str) -> Option<&str> {
    if evidence.starts_with(LOADED_CALL) {
        return None;
    }
    let text = match init_mark(evidence) {
        Some(InitMark::Base(_)) => evidence.rsplit_once(INIT_BASE_EVIDENCE)?.0,
        Some(InitMark::Own(_)) => return None,
        None => evidence,
    };
    let (_, class) = text.rsplit_once(MADE_EVIDENCE)?;
    let named = !class.is_empty()
        && class
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '$'));
    named.then_some(class)
}

/// The mark of [`INIT_EVIDENCE`] or [`INIT_BASE_EVIDENCE`].
pub(crate) fn init_mark(evidence: &str) -> Option<InitMark<'_>> {
    // `require('./x #init:A')` ends with a path.
    if evidence.starts_with(LOADED_CALL) {
        return None;
    }
    let named = |text: &str| {
        !text.is_empty()
            && text
                .chars()
                .all(|c| c.is_alphanumeric() || matches!(c, '_' | '$' | '.'))
    };
    if let Some((_, own)) = evidence.rsplit_once(INIT_EVIDENCE)
        && named(own)
    {
        return Some(InitMark::Own(own));
    }
    let (_, base) = evidence.rsplit_once(INIT_BASE_EVIDENCE)?;
    named(base).then_some(InitMark::Base(base))
}

/// The evidence as it is stored and shown, without a mark at its end that only
/// the resolver reads. Calls are never resolved again from stored rows.
pub(crate) fn stored_evidence(evidence: &str) -> &str {
    if let Some((text, _)) = evidence.split_once(JAVA_EVIDENCE) {
        return text;
    }
    let (text, receiver, imports) = go_marks(evidence);
    if receiver.is_some() || imports.is_some() {
        return text;
    }
    if let Some(text) = evidence.strip_suffix(EXPRESSION_EVIDENCE) {
        return text;
    }
    if let Some((text, _)) = order_mark(evidence) {
        return text;
    }
    if made_mark(evidence).is_some() {
        return evidence
            .rsplit_once(MADE_EVIDENCE)
            .map_or(evidence, |(text, _)| text);
    }
    if this_mark(evidence).is_some()
        || constructed(evidence).is_some()
        || init_mark(evidence).is_some()
        || evidence.ends_with(ABOVE_EVIDENCE)
    {
        return evidence
            .rsplit_once(" #")
            .map_or(evidence, |(text, _)| text);
    }
    evidence
        .strip_suffix(ITSELF_EVIDENCE)
        .or_else(|| evidence.strip_suffix(OWN_EVIDENCE))
        .unwrap_or(evidence)
}

/// Before the module in the evidence of `require('./a')(..)` (0814).
pub(crate) const LOADED_CALL: &str = "call_expr:require:";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CallEdge {
    pub caller_name: String,
    pub caller_file: PathBuf,
    pub callee_name: String,
    pub callee_file: Option<PathBuf>,
    pub call_kind: CallKind,
    pub resolution_status: ResolutionStatus,
    pub confidence: f64,
    pub evidence: String,
    /// `T` when a Rust call is written `self.name(..)` or `Self::name(..)` in a
    /// method of the type or trait `T`. In C++ what the call names before the
    /// function: `a.B` for `a::B::run()`, or `this` (0868).
    #[serde(default)]
    pub self_type: Option<String>,
    /// The number of arguments of a Rust call. It is read with the call and is
    /// not stored: calls are never resolved again from stored rows.
    #[serde(default)]
    pub args: Option<usize>,
    /// The byte where the call starts. It finds the caller among functions of
    /// one name and is not stored.
    #[serde(default)]
    pub at: Option<usize>,
}

impl CallEdge {
    /// The kind of the row, which has a target when `linked`. The call of a local
    /// is `DYNAMIC` until an import gives the local its function (0817); then it
    /// is stored as the same call of an import of the file.
    pub(crate) fn row_kind(&self, linked: bool) -> CallKind {
        if !linked || self.call_kind != CallKind::Dynamic {
            self.call_kind.clone()
        } else if self.evidence.starts_with("new_expr:") {
            CallKind::MethodCall
        } else {
            CallKind::Direct
        }
    }
}

pub struct CallGraph {
    pub edges: Vec<CallEdge>,
}

impl CallGraph {
    /// Enumerate all call chains starting from the given routes up to `max_depth`.
    pub fn enumerate_call_chains(
        &self,
        routes: &[crate::impact::packet::ApiRoute],
        max_depth: usize,
    ) -> Vec<crate::impact::packet::CallChain> {
        use crate::impact::packet::CallChainNode;

        let mut chains = Vec::new();
        let mut edges_by_caller: HashMap<String, Vec<&CallEdge>> = HashMap::new();
        for edge in &self.edges {
            edges_by_caller
                .entry(edge.caller_name.clone())
                .or_default()
                .push(edge);
        }

        for route in routes {
            let start_symbol = route
                .handler_symbol_name
                .as_ref()
                .cloned()
                .unwrap_or_else(|| "".to_string());
            if start_symbol.is_empty() {
                continue;
            }

            // Find starting edge to get the file path for the handler
            let start_file = self
                .edges
                .iter()
                .find(|e| e.caller_name == start_symbol)
                .map(|e| e.caller_file.clone())
                .unwrap_or_else(|| PathBuf::from(&route.route_source));

            let mut current_path = vec![CallChainNode {
                symbol: start_symbol.clone(),
                file_path: start_file,
                is_data_model: false, // Will be populated by coupling detection
                is_external: false,
            }];

            let mut visited = std::collections::HashSet::new();
            visited.insert(start_symbol.clone());

            self.walk_chains(
                &start_symbol,
                &edges_by_caller,
                &mut current_path,
                &mut visited,
                max_depth,
                &mut chains,
            );
        }

        chains
    }

    fn walk_chains(
        &self,
        current_symbol: &str,
        edges_by_caller: &HashMap<String, Vec<&CallEdge>>,
        current_path: &mut Vec<crate::impact::packet::CallChainNode>,
        visited: &mut std::collections::HashSet<String>,
        max_depth: usize,
        chains: &mut Vec<crate::impact::packet::CallChain>,
    ) {
        use crate::impact::packet::{CallChain, CallChainNode};

        if current_path.len() >= max_depth {
            chains.push(CallChain {
                nodes: current_path.clone(),
                has_cycle: false,
            });
            return;
        }

        let next_edges = match edges_by_caller.get(current_symbol) {
            Some(edges) => edges,
            None => {
                if current_path.len() > 1 {
                    chains.push(CallChain {
                        nodes: current_path.clone(),
                        has_cycle: false,
                    });
                }
                return;
            }
        };

        for edge in next_edges {
            if is_stdlib_symbol(&edge.callee_name) {
                continue;
            }

            let node = CallChainNode {
                symbol: edge.callee_name.clone(),
                file_path: edge.callee_file.clone().unwrap_or_default(),
                is_data_model: false,
                is_external: edge.call_kind == CallKind::External,
            };

            if visited.contains(&edge.callee_name) {
                let mut final_path = current_path.clone();
                final_path.push(node);
                chains.push(CallChain {
                    nodes: final_path,
                    has_cycle: true,
                });
                continue;
            }

            current_path.push(node);
            visited.insert(edge.callee_name.clone());

            self.walk_chains(
                &edge.callee_name,
                edges_by_caller,
                current_path,
                visited,
                max_depth,
                chains,
            );

            visited.remove(&edge.callee_name);
            current_path.pop();
        }
    }
}

pub(crate) fn is_stdlib_symbol(name: &str) -> bool {
    name.starts_with("std::")
        || name.starts_with("core::")
        || name.starts_with("alloc::")
        || name.starts_with("tokio::")
        || name.starts_with("actix_web::")
        || name.starts_with("axum::")
}

/// Stats returned after building the call graph.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CallGraphStats {
    pub total_edges: usize,
    pub resolved_edges: usize,
    pub unresolved_edges: usize,
    pub ambiguous_edges: usize,
    pub files_processed: usize,
    pub files_skipped: usize,
}

#[cfg(test)]
mod this_mark_tests {
    use super::*;

    #[test]
    fn the_marks_of_go_come_in_one_order_and_are_not_stored() {
        let text = "method_call:a.b";
        let imports = " #go:a m/a";
        let receiver = r#" #gorecv:{"start":{"Package":"a"}}"#;
        for (marked, with_receiver, with_imports) in [
            (text.to_string(), false, false),
            (format!("{text}{imports}"), false, true),
            (format!("{text}{receiver}"), true, false),
            (format!("{text}{imports}{receiver}"), true, true),
        ] {
            let (found, r, i) = go_marks(&marked);
            assert_eq!(found, text, "{marked}");
            assert_eq!(r.is_some(), with_receiver, "{marked}");
            assert_eq!(i, with_imports.then_some("a m/a"), "{marked}");
            assert_eq!(stored_evidence(&marked), text);
        }
    }

    #[test]
    fn the_mark_of_the_order_is_read_and_not_stored() {
        let alone = "method_call:self.a() #order:Kit";
        assert_eq!(order_mark(alone), Some(("method_call:self.a()", "Kit")));
        assert_eq!(this_mark(alone), None);
        assert_eq!(stored_evidence(alone), "method_call:self.a()");
        let base = "value:self.a #order:Kit #super:B";
        assert_eq!(order_mark(base), Some(("value:self.a", "Kit")));
        assert_eq!(this_mark(base), Some(ThisMark::Base("B")));
        assert_eq!(stored_evidence(base), "value:self.a");
        let plain = "method_call:self.a(' #order:Kit')";
        assert_eq!(order_mark(plain), None);
        let expression = "method_call:a().b() #expr";
        assert_eq!(stored_evidence(expression), "method_call:a().b()");
        let quoted = "method_call:a().b(' #expr')";
        assert_eq!(stored_evidence(quoted), quoted);
        assert_eq!(stored_evidence(plain), plain);
    }

    #[test]
    fn the_mark_of_this_is_read_and_not_stored() {
        let own = "method_call:this.a() #this:A.#a";
        assert_eq!(this_mark(own), Some(ThisMark::Own("A.#a")));
        assert_eq!(stored_evidence(own), "method_call:this.a()");
        let base = "value:this.a #super:B";
        assert_eq!(this_mark(base), Some(ThisMark::Base("B")));
        assert_eq!(stored_evidence(base), "value:this.a");
        assert_eq!(made_mark("call_expr:A() #made:A"), Some("A"));
        assert_eq!(made_mark("call_expr:A() #made:A #initbase:B"), Some("A"));
        assert_eq!(made_mark("call_expr:A() #init:A.__init__"), None);
        assert_eq!(made_mark("method_call:a(' #made:A')"), None);
        // A text of a call that only looks like a mark.
        for plain in [
            "method_call:a(' #this:A.b')",
            "call_expr:a()",
            "call_expr:require:./x #init:A",
        ] {
            assert_eq!(this_mark(plain), None, "{plain}");
            assert_eq!(init_mark(plain), None, "{plain}");
            assert_eq!(stored_evidence(plain), plain);
        }
        for (marked, stored) in [
            ("call_expr:a() #own", "call_expr:a()"),
            ("value:a #itself", "value:a"),
            ("method_call:new A().b() #new:A", "method_call:new A().b()"),
            ("method_call:super().a() #above", "method_call:super().a()"),
            ("call_expr:A() #made:A", "call_expr:A()"),
            ("new_expr:new A() #made:A #initbase:B", "new_expr:new A()"),
        ] {
            assert_eq!(stored_evidence(marked), stored);
        }
    }
}
