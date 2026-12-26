//! Checks that every error type of the library reaches the crate-level error (AGENTS §6.1).
//!
//! Each module that can fail defines its own `thiserror` type, and `guru::Error` in
//! `src/error.rs` joins them with `#[from]` conversions. This test finds every type that
//! derives `thiserror::Error` and fails if one is neither a variant of `guru::Error` nor listed
//! below as carried inside another error. The test fakes in `src/testing/` are not part of the
//! library's API and are left out.

use std::fs;
use std::path::{Path, PathBuf};

/// Error types that reach `guru::Error` inside another error, with the error that carries
/// them.
const NESTED: &[(&str, &str)] = &[
    ("Error", "the crate-level error itself"),
    ("PathsError", "app::AppError::Paths"),
    ("LoggingError", "app::AppError::Logging"),
    ("ArgsError", "app::AppError::Args"),
    ("UnsafePath", "the io::Error of app::paths"),
    ("MarkError", "core::ex::ExError::Mark"),
    ("SetError", "core::ex::ExError::Set"),
    ("MapError", "core::ex::ExError::Map"),
    ("PatternError", "core::ex::ExError::Pattern"),
    ("ReplacementError", "core::ex::ExError::Replacement"),
    ("TagStackError", "core::ex::ExError::TagStack"),
    ("GitParseError", "core::git::GitError::Parse"),
    ("DiffOptReason", "core::diff::DiffOptError's reason"),
    ("UndoTreeError", "persist::undo::UndoFileError::Tree"),
];

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if !path.ends_with("src/testing") {
                rust_files(&path, out);
            }
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// Returns the names of the public types in `source` that derive `thiserror::Error`.
fn error_types(source: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut deriving = false;
    for line in source.lines() {
        let line = line.trim();
        if line.starts_with("#[derive(") && line.contains("thiserror::Error") {
            deriving = true;
            continue;
        }
        if !deriving || line.starts_with("#[") || line.starts_with("///") {
            continue;
        }
        deriving = false;
        let rest = line
            .strip_prefix("pub enum ")
            .or_else(|| line.strip_prefix("pub struct "));
        if let Some(rest) = rest {
            let name: String = rest
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .collect();
            names.push(name);
        }
    }
    names
}

#[test]
fn every_error_type_converts_into_the_crate_error() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let crate_error =
        fs::read_to_string(root.join("src/error.rs")).expect("src/error.rs is readable");
    let mut files = Vec::new();
    rust_files(&root.join("src"), &mut files);
    assert!(!files.is_empty(), "the source tree is found");
    let mut missing = Vec::new();
    let mut found = 0;
    for file in &files {
        let source = fs::read_to_string(file).expect("source files are readable");
        for name in error_types(&source) {
            found += 1;
            let converted = crate_error.contains(&format!("::{name})"));
            let nested = NESTED.iter().any(|(nested, _)| *nested == name);
            if !converted && !nested {
                missing.push(format!("{name} ({})", file.display()));
            }
        }
    }
    assert!(found > 10, "error types are found ({found})");
    assert!(
        missing.is_empty(),
        "add these to guru::Error in src/error.rs, or to NESTED with the error that \
         carries them:\n{}",
        missing.join("\n")
    );
}

#[test]
fn nested_error_types_exist() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    rust_files(&root.join("src"), &mut files);
    let all: Vec<String> = files
        .iter()
        .filter_map(|f| fs::read_to_string(f).ok())
        .flat_map(|s| error_types(&s))
        .collect();
    for (name, carrier) in NESTED {
        assert!(
            all.iter().any(|n| n == name),
            "{name} (carried by {carrier}) is no longer an error type; remove it from NESTED"
        );
    }
}
