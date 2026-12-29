use crate::index::env_patterns::*;
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeUsage {
    pub env_vars: Vec<String>,
    pub config_keys: Vec<String>,
}

pub fn extract_runtime_usage(path: &Path, content: &str) -> Option<RuntimeUsage> {
    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default();
    let found = match extension {
        "rs" => rust_env_vars(content),
        "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" | "mts" | "cts" => script_env_vars(content),
        "py" => python_env_vars(content),
        _ => return None,
    };
    let found = found
        .into_iter()
        .map(|(name, _, at)| (name.to_string(), at))
        .collect();

    let mut env_vars: Vec<String> = in_code(path, content, found)
        .into_iter()
        .map(|(name, _)| name)
        .collect();

    let mut config_keys = Vec::new();
    for hint in CONFIG_HINTS.iter() {
        if hint.is_match(content) {
            config_keys.push(hint.as_str().trim_matches('\\').to_string());
        }
    }

    env_vars.sort_unstable();
    env_vars.dedup();
    config_keys.sort_unstable();
    config_keys.dedup();

    if env_vars.is_empty() && config_keys.is_empty() {
        None
    } else {
        Some(RuntimeUsage {
            env_vars,
            config_keys,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_in_a_comment_or_a_text_is_no_runtime_usage() {
        for (path, content) in [
            (
                "a.ts",
                "// process.env.NO\nf(\"process.env.TEXT\", process.env.YES);\n",
            ),
            ("a.py", "# os.getenv(\"NO\")\nos.getenv(\"YES\")\n"),
            (
                "a.rs",
                "// env::var(\"NO\")\nfn f() { env::var(\"YES\"); }\n",
            ),
        ] {
            let usage = extract_runtime_usage(Path::new(path), content).unwrap();
            assert_eq!(usage.env_vars, ["YES"], "{path}");
        }
    }

    #[test]
    fn runtime_usage_sees_the_names_behind_an_import() {
        for (path, content) in [
            ("a.py", "from os import getenv\ngetenv(\"YES\")\n"),
            ("a.rs", "use std::env::var;\nfn f() { var(\"YES\"); }\n"),
        ] {
            let usage = extract_runtime_usage(Path::new(path), content).unwrap();
            assert_eq!(usage.env_vars, ["YES"], "{path}");
        }
    }

    #[test]
    fn test_extract_runtime_usage_rust() {
        let content = r#"
let _ = std::env::var("DATABASE_URL");
let _ = env!("API_TOKEN");
"#;
        let usage = extract_runtime_usage(Path::new("src/main.rs"), content).unwrap();
        assert!(usage.env_vars.contains(&"DATABASE_URL".to_string()));
        assert!(usage.env_vars.contains(&"API_TOKEN".to_string()));
    }

    #[test]
    fn test_extract_runtime_usage_typescript() {
        let content = r#"
dotenv.config();
const token = process.env.API_TOKEN;
const mode = process.env["NODE_ENV"];
"#;
        let usage = extract_runtime_usage(Path::new("src/app.ts"), content).unwrap();
        assert!(usage.env_vars.contains(&"API_TOKEN".to_string()));
        assert!(usage.env_vars.contains(&"NODE_ENV".to_string()));
        assert!(usage.config_keys.iter().any(|key| key.contains("dotenv")));
    }

    #[test]
    fn test_extract_runtime_usage_python() {
        let content = r#"
import os
value = os.getenv("DATABASE_URL")
mode = os.environ["APP_MODE"]
"#;
        let usage = extract_runtime_usage(Path::new("app.py"), content).unwrap();
        assert!(usage.env_vars.contains(&"DATABASE_URL".to_string()));
        assert!(usage.env_vars.contains(&"APP_MODE".to_string()));
    }
}
