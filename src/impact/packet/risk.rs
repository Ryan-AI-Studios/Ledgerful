use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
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
    /// Lives for one run only: see `say_where`.
    #[serde(skip)]
    pub symbol: Option<SymbolPlace>,
}

/// The symbol that a reason is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SymbolPlace {
    /// Its file, with forward slashes.
    pub path: String,
    pub name: String,
    /// `Kit.save`, or the name again for a symbol that has no other.
    pub qualified: String,
}

impl RiskReason {
    pub fn new(level: RiskLevel, text: impl Into<String>) -> Self {
        Self {
            level,
            text: text.into(),
            plain: None,
            role: ReasonRole::Other,
            symbol: None,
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

    pub fn about(mut self, path: &str, name: &str, qualified: Option<&str>) -> Self {
        self.symbol = Some(SymbolPlace {
            path: path.to_string(),
            name: name.to_string(),
            qualified: qualified.unwrap_or(name).to_string(),
        });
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

/// Several files, or several types of one file, can have a symbol of one name.
/// Their reasons would read the same and not say which is meant, so those, and
/// only those, are rewritten. It takes all reasons of a report, before any list
/// is cut, so that a text does not depend on how much is shown (0827).
pub(crate) fn say_where(reasons: &mut [RiskReason]) {
    // What reads the same is decided on the texts as they were made.
    let texts = files_by(reasons, |reason| Some(reason.text.as_str()));
    let plains = files_by(reasons, |reason| reason.plain.as_deref());
    for reason in reasons {
        let Some(symbol) = &reason.symbol else {
            continue;
        };
        if let Some((name, say_file)) = told_as(texts.get(&reason.text), symbol) {
            // Only a text that ends with the name can take the qualified one.
            if let Some(head) = reason
                .text
                .strip_suffix(symbol.name.as_str())
                .filter(|head| head.ends_with(": "))
            {
                reason.text = format!("{head}{name}");
            }
            if say_file {
                reason.text = format!("{} in {}", reason.text, symbol.path);
            }
        }
        if let Some(plain) = &reason.plain
            && let Some((name, say_file)) = told_as(plains.get(plain), symbol)
        {
            // The name starts a plain text, or follows these words.
            let start = if plain.starts_with("signature of ") {
                "signature of ".len()
            } else {
                0
            };
            let (head, tail) = plain.split_at(start);
            if let Some(rest) = tail.strip_prefix(symbol.name.as_str()) {
                let file = if say_file {
                    format!(" in {}", symbol.path)
                } else {
                    String::new()
                };
                reason.plain = Some(format!("{head}{name}{file}{rest}"));
            }
        }
    }
}

/// For each text, the files of the symbols that have a reason which reads so.
fn files_by(
    reasons: &[RiskReason],
    text_of: fn(&RiskReason) -> Option<&str>,
) -> BTreeMap<String, Vec<String>> {
    let mut files: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for reason in reasons {
        if let (Some(text), Some(symbol)) = (text_of(reason), &reason.symbol) {
            files
                .entry(text.to_string())
                .or_default()
                .push(symbol.path.clone());
        }
    }
    files
}

/// The name to say for `symbol` and whether to say its file, given the files of
/// the reasons that read like its own. `None` when there is no other one.
fn told_as<'a>(files: Option<&Vec<String>>, symbol: &'a SymbolPlace) -> Option<(&'a str, bool)> {
    let files = files.filter(|files| files.len() > 1)?;
    let of_this_file = files.iter().filter(|file| **file == symbol.path).count();
    let name = if of_this_file > 1 {
        symbol.qualified.as_str()
    } else {
        symbol.name.as_str()
    };
    Some((name, of_this_file < files.len()))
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

#[cfg(test)]
mod tests {
    use super::*;

    const KIND: &str = "Public symbol modified";

    /// The texts after `say_where` of one reason per file, name and qualified name.
    fn told(symbols: &[(&str, &str, &str)]) -> Vec<String> {
        let mut reasons: Vec<RiskReason> = symbols
            .iter()
            .map(|&(path, name, qualified)| {
                RiskReason::medium(format!("{KIND}: {name}")).about(path, name, Some(qualified))
            })
            .collect();
        say_where(&mut reasons);
        reasons
            .into_iter()
            .map(|reason| reason.text.replace(KIND, "K"))
            .collect()
    }

    #[test]
    fn two_files_say_the_file() {
        assert_eq!(
            told(&[("a.rs", "load", "load"), ("b.rs", "load", "load")]),
            ["K: load in a.rs", "K: load in b.rs"]
        );
    }

    #[test]
    fn two_owners_of_one_file_say_the_owner() {
        assert_eq!(
            told(&[("a.rs", "save", "Kit.save"), ("a.rs", "save", "Sub.save")]),
            ["K: Kit.save", "K: Sub.save"]
        );
    }

    #[test]
    fn two_owners_and_another_file_say_both() {
        assert_eq!(
            told(&[
                ("a.rs", "save", "Kit.save"),
                ("a.rs", "save", "Sub.save"),
                ("b.rs", "save", "Box.save"),
            ]),
            [
                "K: Kit.save in a.rs",
                "K: Sub.save in a.rs",
                "K: save in b.rs"
            ]
        );
    }

    #[test]
    fn three_files_say_the_file() {
        assert_eq!(
            told(&[("a.rs", "f", "f"), ("b.rs", "f", "f"), ("c.rs", "f", "f")]),
            ["K: f in a.rs", "K: f in b.rs", "K: f in c.rs"]
        );
    }

    #[test]
    fn a_text_that_is_there_once_stays() {
        assert_eq!(
            told(&[("a.rs", "save", "Kit.save"), ("b.rs", "load", "load")]),
            ["K: save", "K: load"]
        );
    }

    #[test]
    fn one_qualified_name_twice_in_one_file_stays_twice() {
        assert_eq!(
            told(&[("a.rs", "f", "f"), ("a.rs", "f", "f")]),
            ["K: f", "K: f"]
        );
    }

    #[test]
    fn a_text_that_does_not_end_with_the_name_takes_the_file_at_the_end() {
        let text = "Signature changed: Function:load: (_) -> u8 → (_, _) -> u8";
        let mut reasons: Vec<RiskReason> = ["a.rs", "b.rs"]
            .iter()
            .map(|path| {
                RiskReason::medium(text)
                    .with_plain("signature of load changed")
                    .about(path, "load", None)
            })
            .collect();
        say_where(&mut reasons);
        assert_eq!(reasons[0].text, format!("{text} in a.rs"));
        assert_eq!(
            reasons[1].plain.as_deref(),
            Some("signature of load in b.rs changed")
        );
    }

    #[test]
    fn plain_texts_are_told_apart_only_when_they_read_the_same() {
        let reason = |path: &str, qualified: &str, user: &str| {
            RiskReason::high("Public symbol removed: load")
                .with_plain(format!("load was removed, {user} still calls it"))
                .about(path, "load", Some(qualified))
        };
        let mut reasons = [
            reason("a.rs", "Kit.load", "run"),
            reason("a.rs", "Sub.load", "run"),
            reason("b.rs", "load", "main"),
        ];
        say_where(&mut reasons);
        let plains: Vec<_> = reasons.iter().filter_map(|r| r.plain.as_deref()).collect();
        assert_eq!(
            plains,
            [
                "Kit.load was removed, run still calls it",
                "Sub.load was removed, run still calls it",
                "load was removed, main still calls it",
            ]
        );
        assert_eq!(reasons[2].text, "Public symbol removed: load in b.rs");
    }

    #[test]
    fn the_symbol_is_not_serialized() {
        let reason = RiskReason::medium("x").about("a.rs", "x", None);
        let value = serde_json::to_value(&reason).expect("serialize");
        assert!(value.get("symbol").is_none(), "{value}");
    }
}
