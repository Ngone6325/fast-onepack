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
    /// Sibling shared-library directories inside `site-packages` (e.g. `numpy.libs`, `pillow.libs`),
    /// matched case-insensitively and collected recursively as assets.
    #[serde(default)]
    pub include_libs_dirs: Vec<String>,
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
    ("pillow.toml", include_str!("../../../rules/pillow.toml")),
    (
        "requests.toml",
        include_str!("../../../rules/requests.toml"),
    ),
    ("certifi.toml", include_str!("../../../rules/certifi.toml")),
    ("numpy.toml", include_str!("../../../rules/numpy.toml")),
    (
        "cryptography.toml",
        include_str!("../../../rules/cryptography.toml"),
    ),
    (
        "greenlet.toml",
        include_str!("../../../rules/greenlet.toml"),
    ),
    ("tzdata.toml", include_str!("../../../rules/tzdata.toml")),
    (
        "sqlalchemy.toml",
        include_str!("../../../rules/sqlalchemy.toml"),
    ),
    ("pywin32.toml", include_str!("../../../rules/pywin32.toml")),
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

        let pillow = rules.iter().find(|r| r.name == "pillow").unwrap();
        assert_eq!(pillow.triggers, vec!["PIL"]);
        assert_eq!(pillow.include_packages, vec!["PIL"]);
        assert_eq!(pillow.include_libs_dirs, vec!["pillow.libs"]);
        assert_eq!(pillow.include_dist_info, vec!["pillow"]);

        let requests = rules.iter().find(|r| r.name == "requests").unwrap();
        assert!(requests.include_packages.iter().any(|p| p == "urllib3"));
        assert!(
            requests
                .include_packages
                .iter()
                .any(|p| p == "charset_normalizer")
        );
        assert!(requests.include_packages.iter().any(|p| p == "idna"));
        assert!(requests.include_packages.iter().any(|p| p == "certifi"));

        let certifi = rules.iter().find(|r| r.name == "certifi").unwrap();
        assert!(certifi.triggers.iter().any(|t| t == "certifi"));
        assert_eq!(certifi.include_packages, vec!["certifi"]);

        let numpy = rules.iter().find(|r| r.name == "numpy").unwrap();
        assert_eq!(numpy.include_libs_dirs, vec!["numpy.libs"]);
        assert!(numpy.exclude_modules.iter().any(|m| m == "numpy.testing"));
        assert!(numpy.exclude_modules.iter().any(|m| m == "numpy.distutils"));
        assert!(
            numpy
                .exclude_asset_prefixes
                .iter()
                .any(|p| p == "numpy/_core/include/")
        );
        assert!(
            numpy
                .exclude_asset_prefixes
                .iter()
                .any(|p| p == "numpy/_core/lib/")
        );

        let crypto = rules.iter().find(|r| r.name == "cryptography").unwrap();
        assert!(crypto.include_packages.iter().any(|p| p == "cryptography"));
        assert!(crypto.hidden_imports.iter().any(|h| h == "_cffi_backend"));
        assert!(
            crypto
                .include_libs_dirs
                .iter()
                .any(|d| d == "cryptography.libs")
        );

        let greenlet = rules.iter().find(|r| r.name == "greenlet").unwrap();
        assert_eq!(greenlet.triggers, vec!["greenlet"]);
        assert_eq!(greenlet.exclude_modules, vec!["greenlet.tests"]);
        assert_eq!(greenlet.exclude_asset_prefixes, vec!["greenlet/tests/"]);

        let tzdata = rules.iter().find(|r| r.name == "tzdata").unwrap();
        for t in ["tzdata", "tzlocal", "apscheduler", "zoneinfo"] {
            assert!(tzdata.triggers.iter().any(|x| x == t));
        }
        assert_eq!(tzdata.include_packages, vec!["tzdata"]);
        assert_eq!(tzdata.include_dist_info, vec!["tzdata"]);

        let sqlalchemy = rules.iter().find(|r| r.name == "sqlalchemy").unwrap();
        assert_eq!(sqlalchemy.triggers, vec!["sqlalchemy"]);
        for h in [
            "sqlalchemy.dialects.sqlite",
            "sqlalchemy.dialects.sqlite.pysqlite",
            "sqlalchemy.dialects.sqlite.aiosqlite",
            "aiosqlite",
            "greenlet",
        ] {
            assert!(sqlalchemy.hidden_imports.iter().any(|x| x == h));
        }
        for di in ["SQLAlchemy", "aiosqlite", "greenlet"] {
            assert!(sqlalchemy.include_dist_info.iter().any(|x| x == di));
        }

        let pywin32 = rules.iter().find(|r| r.name == "pywin32").unwrap();
        for t in [
            "docker",
            "win32api",
            "win32file",
            "win32pipe",
            "win32con",
            "win32event",
            "win32security",
            "win32process",
            "pywintypes",
            "pythoncom",
            "win32com",
        ] {
            assert!(pywin32.triggers.iter().any(|x| x == t));
        }
        for h in [
            "win32api",
            "win32file",
            "win32pipe",
            "win32event",
            "win32con",
            "pywintypes",
            "_win32sysloader",
        ] {
            assert!(pywin32.hidden_imports.iter().any(|x| x == h));
        }
        for di in ["pywin32", "docker"] {
            assert!(pywin32.include_dist_info.iter().any(|x| x == di));
        }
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
include_libs_dirs = ["my_pkg.libs"]
"#,
        )
        .unwrap();
        let rule = load_rule_file(&good).unwrap();
        assert_eq!(rule.name, "custom");
        assert_eq!(rule.hidden_imports, vec!["my_pkg.plugin"]);
        assert_eq!(rule.include_libs_dirs, vec!["my_pkg.libs"]);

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
