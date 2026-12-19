/// Fast, zero-external-parser Python import scanner.
///
/// Strips comments and string literals (including triple-quoted and raw strings), tracks
/// parenthesis/bracket nesting for multiline `from ... import (...)`, and extracts both absolute
/// and relative imported module names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportStatement {
    /// Leading dot count (`0` for absolute imports, `1` for `.`, `2` for `..`, etc.).
    pub relative_level: usize,
    /// Module name after `import` or between `from` and `import` (may be empty for `from . import foo`).
    pub module: String,
    /// Imported symbol names in `from x import a, b` (empty for plain `import x`).
    pub names: Vec<String>,
}

/// Extract import statements from Python source text.
pub fn parse_imports(source: &str) -> Vec<ImportStatement> {
    let tokens = tokenize_python_minimal(source);
    let mut out = Vec::new();
    let mut i = 0;

    while i < tokens.len() {
        match tokens[i].as_str() {
            "import" => {
                // Only treat `import` as statement start when at newline/semicolon/colon or start.
                if i > 0 && !matches!(tokens[i - 1].as_str(), "\n" | ";" | ":") {
                    i += 1;
                    continue;
                }
                i += 1;
                while i < tokens.len() && !matches!(tokens[i].as_str(), "\n" | ";") {
                    let mut mod_parts = Vec::new();
                    while i < tokens.len() {
                        let tok = tokens[i].as_str();
                        if tok == "." {
                            i += 1;
                            continue;
                        }
                        if is_ident(tok) {
                            mod_parts.push(tok);
                            i += 1;
                            if i < tokens.len() && tokens[i] == "." {
                                i += 1;
                                continue;
                            }
                        }
                        break;
                    }
                    if !mod_parts.is_empty() {
                        out.push(ImportStatement {
                            relative_level: 0,
                            module: mod_parts.join("."),
                            names: Vec::new(),
                        });
                    }
                    // Skip optional `as alias` up to comma or end of statement.
                    while i < tokens.len() && !matches!(tokens[i].as_str(), "," | "\n" | ";") {
                        i += 1;
                    }
                    if i < tokens.len() && tokens[i] == "," {
                        i += 1;
                    }
                }
            }
            "from" => {
                if i > 0 && !matches!(tokens[i - 1].as_str(), "\n" | ";" | ":") {
                    i += 1;
                    continue;
                }
                i += 1;
                let mut rel = 0;
                while i < tokens.len() && tokens[i] == "." {
                    rel += 1;
                    i += 1;
                }
                let mut mod_parts = Vec::new();
                while i < tokens.len()
                    && tokens[i] != "import"
                    && !matches!(tokens[i].as_str(), "\n" | ";")
                {
                    let tok = tokens[i].as_str();
                    if tok == "." {
                        i += 1;
                        continue;
                    }
                    if is_ident(tok) {
                        mod_parts.push(tok);
                    }
                    i += 1;
                }
                if i >= tokens.len() || tokens[i] != "import" {
                    continue;
                }
                i += 1; // consume `import`
                let mut in_parens = false;
                if i < tokens.len() && tokens[i] == "(" {
                    in_parens = true;
                    i += 1;
                }
                let mut names = Vec::new();
                while i < tokens.len() {
                    let tok = tokens[i].as_str();
                    if in_parens && tok == ")" {
                        i += 1;
                        break;
                    }
                    if !in_parens && matches!(tok, "\n" | ";") {
                        break;
                    }
                    if tok == "*" {
                        names.push("*".to_string());
                        i += 1;
                    } else if is_ident(tok) {
                        names.push(tok.to_string());
                        i += 1;
                        // Skip `as alias` if present.
                        if i < tokens.len() && tokens[i] == "as" {
                            i += 1;
                            if i < tokens.len() && is_ident(&tokens[i]) {
                                i += 1;
                            }
                        }
                    } else {
                        i += 1;
                    }
                }
                let module = mod_parts.join(".");
                if rel > 0 || !module.is_empty() {
                    out.push(ImportStatement {
                        relative_level: rel,
                        module,
                        names,
                    });
                }
            }
            _ => i += 1,
        }
    }

    out
}

/// Resolve an `ImportStatement` relative to `current_module` (e.g. `"pkg.sub.mod"`).
pub fn resolve_import_targets(
    stmt: &ImportStatement,
    current_module: &str,
    current_is_package: bool,
) -> Vec<String> {
    if stmt.relative_level == 0 {
        let mut targets = vec![stmt.module.clone()];
        for name in &stmt.names {
            if name != "*" {
                targets.push(format!("{}.{}", stmt.module, name));
            }
        }
        return targets;
    }

    let base_parts: Vec<&str> = if current_module.is_empty() {
        Vec::new()
    } else if current_is_package {
        current_module.split('.').collect()
    } else {
        let mut p: Vec<&str> = current_module.split('.').collect();
        p.pop();
        p
    };

    let up = stmt.relative_level.saturating_sub(1);
    if up > base_parts.len() {
        return Vec::new();
    }
    let mut prefix: Vec<String> = base_parts[..base_parts.len() - up]
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    if !stmt.module.is_empty() {
        for part in stmt.module.split('.') {
            prefix.push(part.to_string());
        }
    }
    let mut targets = Vec::new();
    if !prefix.is_empty() {
        let joined = prefix.join(".");
        targets.push(joined.clone());
        for name in &stmt.names {
            if name != "*" {
                targets.push(format!("{joined}.{name}"));
            }
        }
    } else {
        for name in &stmt.names {
            if name != "*" {
                targets.push(name.clone());
            }
        }
    }
    targets
}

fn is_ident(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Produce minimal tokens keeping identifiers, `.`, `,`, `;`, `:`, `(`, `)`, `*`, and `\n`
/// while cleanly stripping comments and string literal contents.
fn tokenize_python_minimal(src: &str) -> Vec<String> {
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    let mut paren_depth = 0usize;
    let mut tokens = Vec::new();

    while i < len {
        let b = bytes[i];
        // Line comment
        if b == b'#' {
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        // Line continuation
        if b == b'\\' {
            i += 1;
            if i < len && bytes[i] == b'\r' {
                i += 1;
            }
            if i < len && bytes[i] == b'\n' {
                i += 1;
            }
            continue;
        }
        // Newline (only significant outside parens/brackets)
        if b == b'\n' {
            if paren_depth == 0 {
                tokens.push("\n".to_string());
            }
            i += 1;
            continue;
        }
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        // Strings (single/double/triple, with optional r/b/u/f prefix)
        if b == b'\'' || b == b'"' {
            i = skip_string(bytes, i, false);
            continue;
        }
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let word = &src[start..i];
            if i < len && (bytes[i] == b'\'' || bytes[i] == b'"') && is_string_prefix(word) {
                let raw = word.bytes().any(|c| c == b'r' || c == b'R');
                i = skip_string(bytes, i, raw);
                continue;
            }
            tokens.push(word.to_string());
            continue;
        }
        match b {
            b'(' | b'[' | b'{' => {
                paren_depth += 1;
                if b == b'(' {
                    tokens.push("(".to_string());
                }
            }
            b')' | b']' | b'}' => {
                paren_depth = paren_depth.saturating_sub(1);
                if b == b')' {
                    tokens.push(")".to_string());
                }
            }
            b'.' => tokens.push(".".to_string()),
            b',' => tokens.push(",".to_string()),
            b';' => tokens.push(";".to_string()),
            b':' => tokens.push(":".to_string()),
            b'*' => tokens.push("*".to_string()),
            _ => {}
        }
        i += 1;
    }

    tokens
}

fn is_string_prefix(word: &str) -> bool {
    matches!(
        word.to_ascii_lowercase().as_str(),
        "r" | "u" | "b" | "f" | "rb" | "br" | "rf" | "fr"
    )
}

fn skip_string(bytes: &[u8], start: usize, raw: bool) -> usize {
    let quote = bytes[start];
    let len = bytes.len();
    let triple = start + 2 < len && bytes[start + 1] == quote && bytes[start + 2] == quote;
    let mut i = if triple { start + 3 } else { start + 1 };
    while i < len {
        let b = bytes[i];
        if !raw && b == b'\\' {
            i += 2;
            continue;
        }
        if triple {
            if b == quote && i + 2 < len && bytes[i + 1] == quote && bytes[i + 2] == quote {
                return i + 3;
            }
        } else if b == quote {
            return i + 1;
        }
        i += 1;
    }
    len
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_real_python_imports() {
        let src = r#"
"""
import fake_in_docstring
"""
# from fake_comment import nope
import os, sys as s
import pkg.sub as ps
from fastapi import FastAPI, Query
from pydantic import (
    BaseModel,  # inline comment
    Field as F,
)
from . import helper
from ..core.utils import slugify
x = "import not_an_import"
def fn():
    from uvicorn.lifespan.on import LifespanOn
"#;
        let imports = parse_imports(src);
        assert!(imports.iter().any(|i| i.module == "os"));
        assert!(imports.iter().any(|i| i.module == "sys"));
        assert!(imports.iter().any(|i| i.module == "pkg.sub"));
        assert!(
            imports
                .iter()
                .any(|i| i.module == "fastapi" && i.names == ["FastAPI", "Query"])
        );
        assert!(
            imports
                .iter()
                .any(|i| i.module == "pydantic" && i.names == ["BaseModel", "Field"])
        );
        assert!(
            imports
                .iter()
                .any(|i| i.relative_level == 1 && i.names == ["helper"])
        );
        assert!(
            imports
                .iter()
                .any(|i| i.relative_level == 2 && i.module == "core.utils")
        );
        assert!(imports.iter().any(|i| i.module == "uvicorn.lifespan.on"));
        assert!(!imports.iter().any(|i| i.module.contains("fake")));
        assert!(!imports.iter().any(|i| i.module.contains("not_an_import")));
    }

    #[test]
    fn resolves_relative_imports() {
        let stmt = ImportStatement {
            relative_level: 2,
            module: "utils".into(),
            names: vec!["x".into()],
        };
        assert_eq!(
            resolve_import_targets(&stmt, "app.api.routes", false),
            vec!["app.utils", "app.utils.x"]
        );
    }

    #[test]
    fn parses_raw_fstring_and_line_continuation_imports() {
        let src = r#"
s1 = r"import fake_raw"
s2 = f"""from fake_fstr import nope"""
from pkg.sub \
    import alpha as a, beta
"#;
        let imports = parse_imports(src);
        assert!(!imports.iter().any(|i| i.module.contains("fake")));
        assert!(
            imports
                .iter()
                .any(|i| i.module == "pkg.sub" && i.names == ["alpha", "beta"])
        );
    }

    #[test]
    fn handles_semicolon_inline_and_try_except_imports() {
        let src = r#"
try: import uvloop
except ImportError: import asyncio; import selectors
def f(): return x.import_thing
"#;
        let imports = parse_imports(src);
        assert!(imports.iter().any(|i| i.module == "uvloop"));
        assert!(imports.iter().any(|i| i.module == "asyncio"));
        assert!(imports.iter().any(|i| i.module == "selectors"));
        assert!(!imports.iter().any(|i| i.module.contains("import_thing")));
    }

    #[test]
    fn resolves_package_relative_import_and_star_import() {
        let rel_pkg = ImportStatement {
            relative_level: 1,
            module: String::new(),
            names: vec!["sub".into(), "*".into()],
        };
        assert_eq!(
            resolve_import_targets(&rel_pkg, "mypkg", true),
            vec!["mypkg", "mypkg.sub"]
        );

        let too_high = ImportStatement {
            relative_level: 5,
            module: "oops".into(),
            names: vec![],
        };
        assert!(resolve_import_targets(&too_high, "a.b", false).is_empty());
    }
}
