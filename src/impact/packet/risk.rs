use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "camelCase")]
pub enum RiskLevel {
    Low,
    Medium,
    High,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TemporalCoupling {
    pub file_a: PathBuf,
    pub file_b: PathBuf,
    pub score: f32,
}

impl Eq for TemporalCoupling {}

impl PartialOrd for TemporalCoupling {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for TemporalCoupling {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.file_a
            .cmp(&other.file_a)
            .then_with(|| self.file_b.cmp(&other.file_b))
            .then_with(|| {
                self.score
                    .partial_cmp(&other.score)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct StructuralCoupling {
    pub caller_symbol_name: String,
    pub callee_symbol_name: String,
    pub caller_file_path: PathBuf,
    /// Lives for one run only: it orders the callers that a risk reason names.
    #[serde(skip)]
    pub caller_is_test: bool,
}

impl StructuralCoupling {
    /// Whether the caller is a file and no symbol: it uses the function outside
    /// any function (0798). No symbol has the path of its file as its name.
    pub fn is_file_use(&self) -> bool {
        std::path::Path::new(&self.caller_symbol_name) == self.caller_file_path
    }
}

impl Eq for StructuralCoupling {}

impl PartialOrd for StructuralCoupling {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for StructuralCoupling {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.caller_symbol_name
            .cmp(&other.caller_symbol_name)
            .then_with(|| self.callee_symbol_name.cmp(&other.callee_symbol_name))
            .then_with(|| self.caller_file_path.cmp(&other.caller_file_path))
            .then_with(|| self.caller_is_test.cmp(&other.caller_is_test))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CentralityRisk {
    pub symbol_name: String,
    pub entrypoints_reachable: usize,
}

impl Eq for CentralityRisk {}

impl PartialOrd for CentralityRisk {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for CentralityRisk {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.symbol_name
            .cmp(&other.symbol_name)
            .then_with(|| self.entrypoints_reachable.cmp(&other.entrypoints_reachable))
    }
}

/// What a reason is, for the one level rule that needs more than the maximum:
/// a large change together with a medium reason about code is high (0819).
#[derive(Debug, Default, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum ReasonRole {
    #[default]
    Other,
    /// About code that the change did, outside tests.
    Code,
    /// Ten or more weighted production files.
    LargeChange,
}

/// One reason and how much it asks of the reader. The level of a change is that
/// of its strongest reason (0819).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RiskReason {
    pub level: RiskLevel,
    pub text: String,
    /// Plain words for the first line of a report, when `text` is not.
    pub plain: Option<String>,
    pub role: ReasonRole,
}

impl RiskReason {
    pub fn new(level: RiskLevel, text: impl Into<String>) -> Self {
        Self {
            level,
            text: text.into(),
            plain: None,
            role: ReasonRole::Other,
        }
    }

    pub fn low(text: impl Into<String>) -> Self {
        Self::new(RiskLevel::Low, text)
    }

    pub fn medium(text: impl Into<String>) -> Self {
        Self::new(RiskLevel::Medium, text)
    }

    pub fn high(text: impl Into<String>) -> Self {
        Self::new(RiskLevel::High, text)
    }

    pub fn with_role(mut self, role: ReasonRole) -> Self {
        self.role = role;
        self
    }

    pub fn with_plain(mut self, plain: impl Into<String>) -> Self {
        self.plain = Some(plain.into());
        self
    }

    /// What the change edited in the code of a test asks for no more than low:
    /// read it and run the tests (0824). What code outside the change can break
    /// keeps its level, so it does not come through here.
    pub fn for_test_code(mut self, of_test: bool) -> Self {
        if of_test {
            self.level = RiskLevel::Low;
            self.role = ReasonRole::Other;
        }
        self
    }

    /// A file with a path weight below one half (docs, generated files) asks
    /// for no more than low.
    pub fn for_path_weight(mut self, weight: f64) -> Self {
        if weight < 0.5 {
            self.level = RiskLevel::Low;
        }
        self
    }
}

#[derive(Debug, Default, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RiskImpact {
    pub reasons: Vec<RiskReason>,
}

impl RiskImpact {
    /// The reason texts, in the order of the provider.
    pub fn texts(&self) -> Vec<String> {
        self.reasons
            .iter()
            .map(|reason| reason.text.clone())
            .collect()
    }

    /// The level of the strongest reason, or `None` without reasons.
    pub fn level(&self) -> Option<RiskLevel> {
        self.reasons.iter().map(|reason| reason.level).max()
    }
}
