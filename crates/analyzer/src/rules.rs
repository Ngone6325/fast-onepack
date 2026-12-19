use std::fs;
use std::path::Path;

use serde::Deserialize;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum RuleError {
    #[error("I/O error reading rule {path}: {source}")]
    Io {
        path: String,
        source: std::io::Error,
    },
    #[error("TOML parse error in rule {name}: {source}")]
    Toml {
        name: String,
        source: toml::de::Error,
    },
}

/// Declarative TOML rule describing hidden imports, whole packages, and metadata to bundle.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct PackageRule {
    pub name: String,
    /// Top-level modules that activate this rule when imported.
    #[serde(default)]
    pub triggers: Vec<String>,
    /// Whole packages (all `.py`, native extensions, and data files) to include when triggered.
    #[serde(default)]
    pub include_packages: Vec<String>,
    /// Hidden modules or dotted imports to force into the import graph when triggered.
    #[serde(default)]
    pub hidden_imports: Vec<String>,
    /// Distribution metadata prefixes (`*.dist-info`) to preserve.
    #[serde(default)]
    pub include_dist_info: Vec<String>,
    /// Modules/prefixes to prune unless explicitly requested.
    #[serde(default)]
    pub exclude_modules: Vec<String>,
    /// Slash-normalized package asset path prefixes to omit (e.g. dev headers/metatypes).
    #[serde(default)]
    pub exclude_asset_prefixes: Vec<String>,
}

const BUILTIN_RULES: &[(&str, &str)] = &[
    ("fastapi.toml", include_str!("../../../rules/fastapi.toml")),
    (
        "starlette.toml",
        include_str!("../../../rules/starlette.toml"),
    ),
    (
        "pydantic.toml",
        include_str!("../../../rules/pydantic.toml"),
    ),
    ("uvicorn.toml", include_str!("../../../rules/uvicorn.toml")),
    ("anyio.toml", include_str!("../../../rules/anyio.toml")),
    (
        "httptools.toml",
        include_str!("../../../rules/httptools.toml"),
    ),
    (
        "fast_logd.toml",
        include_str!("../../../rules/fast_logd.toml"),
    ),
    (
        "fast_gmssld.toml",
        include_str!("../../../rules/fast_gmssld.toml"),
    ),
    ("tkinter.toml", include_str!("../../../rules/tkinter.toml")),
    (
        "customtkinter.toml",
        include_str!("../../../rules/customtkinter.toml"),
    ),
    ("pyside6.toml", include_str!("../../../rules/pyside6.toml")),
    ("pyqt6.toml", include_str!("../../../rules/pyqt6.toml")),
];

/// Load all built-in declarative rules compiled into the binary.
pub fn load_builtin_rules() -> Result<Vec<PackageRule>, RuleError> {
    let mut rules = Vec::with_capacity(BUILTIN_RULES.len());
    for (name, text) in BUILTIN_RULES {
        let rule: PackageRule = toml::from_str(text).map_err(|source| RuleError::Toml {
            name: (*name).to_string(),
            source,
        })?;
        rules.push(rule);
    }
    Ok(rules)
}

/// Load a custom rule file from disk.
pub fn load_rule_file(path: &Path) -> Result<PackageRule, RuleError> {
    let content = fs::read_to_string(path).map_err(|source| RuleError::Io {
        path: path.display().to_string(),
        source,
    })?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("custom.toml")
        .to_string();
    toml::from_str(&content).map_err(|source| RuleError::Toml { name, source })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_rules_parse_cleanly() {
        let rules = load_builtin_rules().unwrap();
        assert!(rules.iter().any(|r| r.name == "fastapi"));
        assert!(rules.iter().any(|r| r.name == "pydantic"));
        assert!(rules.iter().any(|r| r.name == "uvicorn"));
        assert!(rules.iter().any(|r| r.name == "fast_logd"));
        assert!(rules.iter().any(|r| r.name == "fast_gmssld"));
        assert!(rules.iter().any(|r| r.name == "tkinter"));
        assert!(rules.iter().any(|r| r.name == "customtkinter"));
        assert!(rules.iter().any(|r| r.name == "pyside6"));
        assert!(rules.iter().any(|r| r.name == "pyqt6"));
    }

    #[test]
    fn load_rule_file_parses_custom_toml_and_reports_errors() {
        let tmp =
            std::env::temp_dir().join(format!("fast-onepack-rule-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();

        let good = tmp.join("custom.toml");
        fs::write(
            &good,
            r#"
name = "custom"
triggers = ["my_pkg"]
include_packages = ["my_pkg"]
hidden_imports = ["my_pkg.plugin"]
include_dist_info = ["my-pkg"]
exclude_modules = ["my_pkg.tests"]
"#,
        )
        .unwrap();
        let rule = load_rule_file(&good).unwrap();
        assert_eq!(rule.name, "custom");
        assert_eq!(rule.hidden_imports, vec!["my_pkg.plugin"]);

        let bad = tmp.join("bad.toml");
        fs::write(&bad, "name = [not a string").unwrap();
        assert!(matches!(load_rule_file(&bad), Err(RuleError::Toml { .. })));

        assert!(matches!(
            load_rule_file(&tmp.join("missing.toml")),
            Err(RuleError::Io { .. })
        ));
        let _ = fs::remove_dir_all(&tmp);
    }
}
