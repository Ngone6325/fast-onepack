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
    /// Optional target OS filter (e.g. `["windows"]`, `["linux", "macos"]`). Empty matches all.
    #[serde(default)]
    pub target_os: Vec<String>,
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
    /// Slash-normalized `.py` path prefixes to also copy onto disk as raw data assets
    /// (for loaders such as `cv2/__init__.py` that `open()` config `.py` files directly).
    #[serde(default)]
    pub include_source_assets: Vec<String>,
    /// Sibling shared-library directories inside `site-packages` (e.g. `numpy.libs`, `pillow.libs`),
    /// matched case-insensitively and collected recursively as assets.
    #[serde(default)]
    pub include_libs_dirs: Vec<String>,
}

impl PackageRule {
    /// Return true if this rule applies to `target_os` (`"windows"`, `"linux"`, `"macos"`).
    pub fn matches_target_os(&self, target_os: &str) -> bool {
        self.target_os.is_empty()
            || self
                .target_os
                .iter()
                .any(|os| os.eq_ignore_ascii_case(target_os))
    }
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
    ("pandas.toml", include_str!("../../../rules/pandas.toml")),
    ("scipy.toml", include_str!("../../../rules/scipy.toml")),
    (
        "matplotlib.toml",
        include_str!("../../../rules/matplotlib.toml"),
    ),
    ("opencv.toml", include_str!("../../../rules/opencv.toml")),
    ("boto3.toml", include_str!("../../../rules/boto3.toml")),
    ("flask.toml", include_str!("../../../rules/flask.toml")),
    ("django.toml", include_str!("../../../rules/django.toml")),
    ("psycopg.toml", include_str!("../../../rules/psycopg.toml")),
    ("asyncpg.toml", include_str!("../../../rules/asyncpg.toml")),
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
        assert_eq!(rules.len(), 30);
        assert!(rules.iter().any(|r| r.name == "fastapi"));
        assert!(rules.iter().any(|r| r.name == "pydantic"));
        let pydantic = rules.iter().find(|r| r.name == "pydantic").unwrap();
        assert_eq!(
            pydantic.triggers,
            vec!["pydantic", "pydantic_core", "fastapi"]
        );
        assert_eq!(pydantic.include_libs_dirs, vec!["pydantic_core.libs"]);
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
        assert!(
            numpy
                .exclude_modules
                .iter()
                .any(|m| m == "numpy.testing.tests")
        );
        assert!(!numpy.exclude_modules.iter().any(|m| m == "numpy.testing"));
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
        assert_eq!(pywin32.target_os, vec!["windows"]);
        assert!(pywin32.matches_target_os("windows"));
        assert!(pywin32.matches_target_os("Windows"));
        assert!(!pywin32.matches_target_os("linux"));
        assert!(!pywin32.matches_target_os("macos"));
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

        let pandas = rules.iter().find(|r| r.name == "pandas").unwrap();
        assert_eq!(pandas.triggers, vec!["pandas"]);
        assert_eq!(pandas.include_packages, vec!["pandas"]);
        assert_eq!(pandas.include_libs_dirs, vec!["pandas.libs"]);
        assert_eq!(pandas.hidden_imports, vec!["_strptime"]);
        assert_eq!(pandas.include_dist_info, vec!["pandas"]);
        assert!(pandas.exclude_modules.iter().any(|m| m == "pandas.tests"));
        assert!(
            pandas
                .exclude_asset_prefixes
                .iter()
                .any(|p| p == "pandas/tests/")
        );
        assert!(
            pandas
                .exclude_asset_prefixes
                .iter()
                .any(|p| p == "pandas/_libs/include/")
        );

        let scipy = rules.iter().find(|r| r.name == "scipy").unwrap();
        assert_eq!(scipy.triggers, vec!["scipy"]);
        assert_eq!(scipy.include_packages, vec!["scipy"]);
        assert_eq!(scipy.include_libs_dirs, vec!["scipy.libs"]);
        assert_eq!(scipy.include_dist_info, vec!["scipy"]);
        assert_eq!(scipy.exclude_modules.len(), 35);
        assert_eq!(scipy.exclude_asset_prefixes.len(), 35);
        assert!(scipy.exclude_modules.iter().any(|m| m == "scipy.datasets"));
        assert!(
            scipy
                .exclude_asset_prefixes
                .iter()
                .any(|p| p == "scipy/linalg/tests/")
        );
        assert!(
            scipy
                .exclude_asset_prefixes
                .iter()
                .any(|p| p == "scipy/sparse/linalg/tests/")
        );

        let matplotlib = rules.iter().find(|r| r.name == "matplotlib").unwrap();
        assert_eq!(matplotlib.triggers, vec!["matplotlib"]);
        assert_eq!(matplotlib.include_packages, vec!["matplotlib"]);
        for di in [
            "matplotlib",
            "contourpy",
            "kiwisolver",
            "cycler",
            "pyparsing",
            "fonttools",
        ] {
            assert!(matplotlib.include_dist_info.iter().any(|x| x == di));
        }
        assert_eq!(matplotlib.exclude_modules, vec!["matplotlib.tests"]);
        assert!(
            matplotlib
                .exclude_asset_prefixes
                .iter()
                .any(|p| p == "matplotlib/tests/")
        );
        assert!(
            matplotlib
                .exclude_asset_prefixes
                .iter()
                .any(|p| p == "matplotlib/mpl-data/sample_data/")
        );

        let opencv = rules.iter().find(|r| r.name == "opencv").unwrap();
        assert_eq!(opencv.triggers, vec!["cv2"]);
        assert_eq!(opencv.include_packages, vec!["cv2"]);
        assert_eq!(
            opencv.include_source_assets,
            vec!["cv2/config.py", "cv2/config-"]
        );
        for d in [
            "opencv_python.libs",
            "opencv_python_headless.libs",
            "opencv_contrib_python.libs",
        ] {
            assert!(opencv.include_libs_dirs.iter().any(|x| x == d));
        }
        for di in [
            "opencv-python",
            "opencv-python-headless",
            "opencv-contrib-python",
        ] {
            assert!(opencv.include_dist_info.iter().any(|x| x == di));
        }

        let boto3 = rules.iter().find(|r| r.name == "boto3").unwrap();
        assert_eq!(boto3.triggers, vec!["boto3", "botocore"]);
        assert_eq!(
            boto3.include_packages,
            vec!["boto3", "botocore", "s3transfer"]
        );
        assert_eq!(
            boto3.include_dist_info,
            vec!["boto3", "botocore", "s3transfer", "jmespath"]
        );

        let flask = rules.iter().find(|r| r.name == "flask").unwrap();
        assert_eq!(flask.triggers, vec!["flask"]);
        assert_eq!(flask.include_packages, vec!["flask"]);
        for di in [
            "Flask",
            "Werkzeug",
            "Jinja2",
            "itsdangerous",
            "click",
            "blinker",
        ] {
            assert!(flask.include_dist_info.iter().any(|x| x == di));
        }

        let django = rules.iter().find(|r| r.name == "django").unwrap();
        assert_eq!(django.triggers, vec!["django"]);
        assert_eq!(django.include_packages, vec!["django"]);
        assert_eq!(
            django.include_dist_info,
            vec!["Django", "asgiref", "sqlparse"]
        );

        let psycopg = rules.iter().find(|r| r.name == "psycopg").unwrap();
        assert_eq!(psycopg.triggers, vec!["psycopg", "psycopg_binary"]);
        assert_eq!(
            psycopg.include_packages,
            vec!["psycopg", "psycopg_binary", "psycopg_pool"]
        );
        assert_eq!(psycopg.include_libs_dirs, vec!["psycopg_binary.libs"]);
        assert_eq!(
            psycopg.include_dist_info,
            vec!["psycopg", "psycopg-binary", "psycopg-pool"]
        );

        let asyncpg = rules.iter().find(|r| r.name == "asyncpg").unwrap();
        assert_eq!(asyncpg.triggers, vec!["asyncpg"]);
        assert_eq!(asyncpg.include_packages, vec!["asyncpg"]);
        assert_eq!(
            asyncpg.hidden_imports,
            vec!["asyncpg.pgproto.pgproto", "asyncpg.protocol.protocol"]
        );
        assert_eq!(asyncpg.include_dist_info, vec!["asyncpg"]);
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
