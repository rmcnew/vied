//! Enforces the layer rules of design §4.2 on the source tree.
//!
//! The core is pure: it may not reach the async runtime, the terminal, the file system, the
//! process environment, or the clock (time comes through `core::clock::Clock`). The UI may not
//! reach services, and services may not reach the UI or the application layer.
//!
//! The check works on source text with comments and string literals removed, and expands `use`
//! trees (`use std::{env, fs};`) into full paths, so a forbidden name inside a comment or a
//! string never counts and a grouped import is still caught.

use std::fs;
use std::path::{Path, PathBuf};

/// Modules that belong to the services layer (design §4.2).
const SERVICE_MODULES: &[&str] = &[
    "env",
    "files",
    "config",
    "clipboard",
    "persist",
    "picker",
    "lsp",
    "git",
    "acp",
    "testing",
];

/// One layer rule: files under `dir` may not use any path that starts with a forbidden prefix.
struct Rule {
    dir: &'static str,
    forbidden: Vec<String>,
}

fn rules() -> Vec<Rule> {
    let services = |prefixes: &mut Vec<String>| {
        prefixes.extend(SERVICE_MODULES.iter().map(|m| format!("crate::{m}")));
    };

    let mut core: Vec<String> = [
        "tokio",
        "ratatui",
        "crossterm",
        "std::fs",
        "std::process",
        "std::net",
        "std::env",
        "std::time::Instant",
        "std::time::SystemTime",
        "crate::ui",
        "crate::app",
    ]
    .iter()
    .map(|s| (*s).to_string())
    .collect();
    services(&mut core);

    let mut ui: Vec<String> = vec!["crate::app".to_string()];
    services(&mut ui);

    let service_forbidden: Vec<String> = ["crate::ui", "crate::app", "ratatui", "crossterm"]
        .iter()
        .map(|s| (*s).to_string())
        .collect();

    let mut rules = vec![
        Rule {
            dir: "src/core",
            forbidden: core,
        },
        Rule {
            dir: "src/ui",
            forbidden: ui,
        },
    ];
    for module in SERVICE_MODULES {
        rules.push(Rule {
            dir: match *module {
                "env" => "src/env",
                "files" => "src/files",
                "config" => "src/config",
                "clipboard" => "src/clipboard",
                "persist" => "src/persist",
                "picker" => "src/picker",
                "lsp" => "src/lsp",
                "git" => "src/git",
                "acp" => "src/acp",
                _ => "src/testing",
            },
            forbidden: service_forbidden.clone(),
        });
    }
    rules
}

/// Removes comments, string literals, and character literals, keeping line structure.
fn strip_comments_and_strings(source: &str) -> String {
    let chars: Vec<char> = source.chars().collect();
    let mut out = String::with_capacity(source.len());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        if c == '/' && next == Some('/') {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if c == '/' && next == Some('*') {
            let mut depth = 0usize;
            while i < chars.len() {
                if chars[i] == '/' && chars.get(i + 1) == Some(&'*') {
                    depth += 1;
                    i += 2;
                } else if chars[i] == '*' && chars.get(i + 1) == Some(&'/') {
                    depth -= 1;
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    if chars[i] == '\n' {
                        out.push('\n');
                    }
                    i += 1;
                }
            }
            out.push(' ');
            continue;
        }
        // Raw strings: r"..." and r#"..."# (also br"...").
        if c == 'r' && matches!(next, Some('"') | Some('#')) && !prev_is_ident(&chars, i) {
            let mut j = i + 1;
            let mut hashes = 0;
            while chars.get(j) == Some(&'#') {
                hashes += 1;
                j += 1;
            }
            if chars.get(j) == Some(&'"') {
                j += 1;
                loop {
                    match chars.get(j) {
                        None => break,
                        Some('"') => {
                            let closing = (1..=hashes).all(|k| chars.get(j + k) == Some(&'#'));
                            if closing {
                                j += 1 + hashes;
                                break;
                            }
                            j += 1;
                        }
                        Some('\n') => {
                            out.push('\n');
                            j += 1;
                        }
                        Some(_) => j += 1,
                    }
                }
                out.push_str("\"\"");
                i = j;
                continue;
            }
        }
        if c == '"' {
            let mut j = i + 1;
            while let Some(&d) = chars.get(j) {
                if d == '\\' {
                    j += 2;
                    continue;
                }
                if d == '\n' {
                    out.push('\n');
                }
                j += 1;
                if d == '"' {
                    break;
                }
            }
            out.push_str("\"\"");
            i = j;
            continue;
        }
        if c == '\'' {
            // A character literal ('x', '\n', '\u{1F600}'); a lifetime ('a) has no closing quote.
            if next == Some('\\') {
                let mut j = i + 2;
                while let Some(&d) = chars.get(j) {
                    j += 1;
                    if d == '\'' {
                        break;
                    }
                }
                out.push_str("' '");
                i = j;
                continue;
            }
            if chars.get(i + 2) == Some(&'\'') {
                out.push_str("' '");
                i += 3;
                continue;
            }
        }
        out.push(c);
        i += 1;
    }
    out
}

fn prev_is_ident(chars: &[char], i: usize) -> bool {
    i > 0 && (chars[i - 1].is_alphanumeric() || chars[i - 1] == '_')
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Token {
    Ident(String),
    PathSep,
    Open,
    Close,
    Comma,
    Semi,
    Other,
}

fn tokenize(source: &str) -> Vec<Token> {
    let chars: Vec<char> = source.chars().collect();
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c.is_alphabetic() || c == '_' {
            let start = i;
            while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            tokens.push(Token::Ident(chars[start..i].iter().collect()));
            continue;
        }
        if c == ':' && chars.get(i + 1) == Some(&':') {
            tokens.push(Token::PathSep);
            i += 2;
            continue;
        }
        match c {
            '{' => tokens.push(Token::Open),
            '}' => tokens.push(Token::Close),
            ',' => tokens.push(Token::Comma),
            ';' => tokens.push(Token::Semi),
            c if c.is_whitespace() => {}
            _ => tokens.push(Token::Other),
        }
        i += 1;
    }
    tokens
}

/// Collects every path in the source: plain paths (`a::b::c`) and expanded `use` trees.
fn collect_paths(source: &str) -> Vec<String> {
    let tokens = tokenize(&strip_comments_and_strings(source));
    let mut paths = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        if tokens[i] == Token::Ident("use".to_string()) {
            let mut j = i + 1;
            let mut prefix: Vec<Vec<String>> = vec![Vec::new()];
            let mut current: Vec<String> = Vec::new();
            while j < tokens.len() && tokens[j] != Token::Semi {
                match &tokens[j] {
                    Token::Ident(name) => current.push(name.clone()),
                    Token::PathSep => {}
                    Token::Open => {
                        let mut base = prefix.last().cloned().unwrap_or_default();
                        base.append(&mut current);
                        prefix.push(base);
                    }
                    Token::Comma => {
                        push_use_path(&mut paths, prefix.last(), &mut current);
                    }
                    Token::Close => {
                        push_use_path(&mut paths, prefix.last(), &mut current);
                        prefix.pop();
                    }
                    _ => {}
                }
                j += 1;
            }
            push_use_path(&mut paths, prefix.last(), &mut current);
            i = j;
            continue;
        }
        if let Token::Ident(first) = &tokens[i] {
            let mut path = vec![first.clone()];
            let mut j = i + 1;
            while tokens.get(j) == Some(&Token::PathSep) {
                if let Some(Token::Ident(next)) = tokens.get(j + 1) {
                    path.push(next.clone());
                    j += 2;
                } else {
                    break;
                }
            }
            if path.len() > 1 {
                paths.push(path.join("::"));
            }
            i = j;
            continue;
        }
        i += 1;
    }
    paths
}

fn push_use_path(paths: &mut Vec<String>, prefix: Option<&Vec<String>>, current: &mut Vec<String>) {
    if current.is_empty() {
        return;
    }
    // `use a::b as c` arrives as idents [a, b, as, c]; drop the alias.
    if let Some(pos) = current.iter().position(|s| s == "as") {
        current.truncate(pos);
    }
    let mut full = prefix.cloned().unwrap_or_default();
    full.append(current);
    paths.push(full.join("::"));
}

fn violations(source: &str, forbidden: &[String]) -> Vec<String> {
    collect_paths(source)
        .into_iter()
        .filter(|path| {
            forbidden
                .iter()
                .any(|f| path == f || path.starts_with(&format!("{f}::")))
        })
        .collect()
}

fn rust_files(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let Ok(entries) = fs::read_dir(dir) else {
        return files;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            files.extend(rust_files(&path));
        } else if path.extension().is_some_and(|e| e == "rs") {
            files.push(path);
        }
    }
    files
}

#[test]
fn source_tree_respects_layer_rules() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut failures = Vec::new();
    for rule in rules() {
        for file in rust_files(&root.join(rule.dir)) {
            let source = fs::read_to_string(&file).expect("source files are readable UTF-8");
            for path in violations(&source, &rule.forbidden) {
                failures.push(format!("{}: uses `{path}`", file.display()));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "layer violations:\n{}",
        failures.join("\n")
    );
}

#[cfg(test)]
mod scanner {
    use super::*;

    fn core_forbidden() -> Vec<String> {
        rules()
            .into_iter()
            .find(|r| r.dir == "src/core")
            .map(|r| r.forbidden)
            .expect("core rule exists")
    }

    #[test]
    fn plain_paths_are_caught() {
        let src = "fn f() { let t = std::time::Instant::now(); tokio::spawn(x); }";
        assert_eq!(
            violations(src, &core_forbidden()),
            vec!["std::time::Instant::now", "tokio::spawn"]
        );
    }

    #[test]
    fn grouped_use_trees_are_expanded() {
        let src = "use std::{env, fmt::Write, fs as filesystem};";
        assert_eq!(
            violations(src, &core_forbidden()),
            vec!["std::env", "std::fs"]
        );
    }

    #[test]
    fn nested_use_trees_are_expanded() {
        let src = "use crate::{core::text, env::{EnvPath, LocalEnv}};";
        assert_eq!(
            violations(src, &core_forbidden()),
            vec!["crate::env::EnvPath", "crate::env::LocalEnv"]
        );
    }

    #[test]
    fn names_in_comments_and_strings_do_not_count() {
        let src = r##"
            // uses tokio::spawn in a comment
            /* and std::fs::read in a /* nested */ block comment */
            /// doc comment mentioning crate::ui::draw
            fn f() -> &'static str {
                let _c = '"';
                let _raw = r#"std::env::var and "quotes""#;
                "std::process::Command"
            }
        "##;
        assert!(violations(src, &core_forbidden()).is_empty());
    }

    #[test]
    fn allowed_paths_pass() {
        let src = "use std::fmt; use crate::core::text::Text; fn f(d: std::time::Duration) {}";
        assert!(violations(src, &core_forbidden()).is_empty());
    }

    #[test]
    fn lifetimes_are_not_character_literals() {
        let src = "fn f<'a>(x: &'a str) -> &'a str { std::env::args(); x }";
        assert_eq!(violations(src, &core_forbidden()), vec!["std::env::args"]);
    }
}
