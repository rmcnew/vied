//! Spike S8 of the implementation plan, kept as a test: guru's line diff (`imara-diff`) gives
//! the same hunks as Vim's internal diff (xdiff) on fixture files and on generated texts, for
//! each algorithm and ignore item of 'diffopt' (design §13, D22).
//!
//! Vim's `diff()` function runs the same xdiff code as diff mode, with the same options, so
//! one Vim run compares every case. Where `vim` is not installed, local runs skip the
//! comparison with a notice; in CI (`CI` set) they fail.
//!
//! The fixture files in `tests/diff/` (source code and prose) must give exactly Vim's hunks.
//! The generated texts are made of a few short lines that repeat, where many diffs of the same
//! size exist and the two libraries sometimes place a change differently (about one diff in
//! thirty when this test was written, mostly with the histogram algorithm, whose `imara-diff`
//! version differs from Git's); for them the test requires agreement in at least nine diffs in
//! ten, so that a change in either library shows.

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use guru::core::diff::{Algorithm, DiffOptions, diff_lines};
use serde::Deserialize;

const VIM_TIMEOUT: Duration = Duration::from_secs(60);

/// The 'diffopt' items each case is compared with.
const OPTION_SETS: &[&[&str]] = &[
    &["algorithm:histogram"],
    &["algorithm:myers"],
    &["algorithm:histogram", "indent-heuristic"],
    &["algorithm:myers", "indent-heuristic"],
    &["algorithm:histogram", "iwhite"],
    &["algorithm:histogram", "iwhiteall"],
    &["algorithm:histogram", "iwhiteeol"],
    &["algorithm:histogram", "icase"],
    &["algorithm:histogram", "iblank"],
];

struct Case {
    name: String,
    a: Vec<String>,
    b: Vec<String>,
}

fn fixture_cases() -> std::io::Result<Vec<Case>> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("diff");
    let mut names: Vec<String> = std::fs::read_dir(&dir)?
        .filter_map(|e| {
            let path = e.ok()?.path();
            (path.extension()? == "a").then(|| path.file_stem()?.to_str().map(str::to_string))?
        })
        .collect();
    names.sort();
    let read = |name: &str, ext: &str| -> std::io::Result<Vec<String>> {
        let text = std::fs::read_to_string(dir.join(format!("{name}.{ext}")))?;
        Ok(text.lines().map(str::to_string).collect())
    };
    names
        .into_iter()
        .map(|name| {
            Ok(Case {
                a: read(&name, "a")?,
                b: read(&name, "b")?,
                name,
            })
        })
        .collect()
}

/// Texts made of a few short lines from a small set, so that lines repeat and the
/// algorithms must choose between equally short diffs; a fixed seed keeps them the same.
fn generated_cases() -> Vec<Case> {
    let mut seed: u64 = 0x5eed_d1ff;
    let mut next = move |n: u64| {
        seed = seed
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (seed >> 33) % n
    };
    let words = ["a", "b", "c", "", "  a", "A", "a ", "{", "}", "\tx"];
    let mut cases = Vec::new();
    for i in 0..300 {
        let a: Vec<String> = (0..next(16))
            .map(|_| words[usize::try_from(next(10)).unwrap_or(0)].to_string())
            .collect();
        // Mostly the same text, with some lines changed, removed, or added.
        let mut b = Vec::new();
        for line in &a {
            match next(6) {
                0 => {}
                1 => b.push(words[usize::try_from(next(10)).unwrap_or(0)].to_string()),
                2 => {
                    b.push(line.clone());
                    b.push(words[usize::try_from(next(10)).unwrap_or(0)].to_string());
                }
                _ => b.push(line.clone()),
            }
        }
        cases.push(Case {
            name: format!("generated{i}"),
            a,
            b,
        });
    }
    cases
}

fn vim_available() -> bool {
    Command::new("vim")
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .output()
        .is_ok_and(|o| o.status.success())
}

/// Vim's `diff()` options for a set of 'diffopt' items.
fn vim_options(items: &[&str]) -> serde_json::Value {
    let mut options = serde_json::Map::new();
    options.insert("output".into(), "indices".into());
    for item in items {
        match *item {
            "algorithm:histogram" => {
                options.insert("algorithm".into(), serde_json::json!({"histogram": true}));
            }
            "algorithm:myers" => {}
            other => {
                options.insert(other.into(), true.into());
            }
        }
    }
    serde_json::Value::Object(options)
}

/// Runs every job of the input file through `diff()` and writes the hunks of each.
const VIM_SCRIPT: &str = r#"let jobs = json_decode(join(readfile('{input}'), "\n"))
let out = []
for job in jobs
  try
    call add(out, diff(job[0], job[1], job[2]))
  catch /E731/
    " Some Vim versions take the algorithm's name, not a Dict of flags.
    let o = copy(job[2])
    let o.algorithm = keys(job[2].algorithm)[0]
    call add(out, diff(job[0], job[1], o))
  endtry
endfor
call writefile([json_encode(out)], '{output}')
qa!
"#;

#[derive(Debug, Deserialize, PartialEq, Eq)]
struct VimHunk {
    from_idx: usize,
    from_count: usize,
    to_idx: usize,
    to_count: usize,
}

#[test]
fn guru_and_vim_find_the_same_hunks() {
    if !vim_available() {
        assert!(
            std::env::var_os("CI").is_none(),
            "vim is required in CI for the Vim differential tests"
        );
        eprintln!("NOTICE: vim not found; skipping the diff comparison with Vim");
        return;
    }
    let cases: Vec<Case> = fixture_cases()
        .expect("the fixtures in tests/diff are readable")
        .into_iter()
        .chain(generated_cases())
        .collect();
    let dir = tempfile::tempdir().expect("temporary directory");
    let input = dir.path().join("input.json");
    let output = dir.path().join("output.json");
    let script = dir.path().join("script.vim");
    let jobs: Vec<serde_json::Value> = cases
        .iter()
        .flat_map(|case| {
            OPTION_SETS
                .iter()
                .map(|items| serde_json::json!([case.a, case.b, vim_options(items)]))
        })
        .collect();
    std::fs::write(&input, serde_json::to_string(&jobs).expect("json")).expect("input");
    let script_text = VIM_SCRIPT
        .replace("{input}", &input.display().to_string())
        .replace("{output}", &output.display().to_string());
    std::fs::write(&script, script_text).expect("script");
    let mut child = Command::new("vim")
        .args(["-Nu", "NONE", "-i", "NONE", "-n", "-es"])
        .args(["--cmd", "set encoding=utf-8", "-S"])
        .arg(&script)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("vim runs");
    let deadline = Instant::now() + VIM_TIMEOUT;
    while child.try_wait().expect("wait").is_none() {
        assert!(Instant::now() < deadline, "vim timed out");
        std::thread::sleep(Duration::from_millis(10));
    }
    let json = std::fs::read_to_string(&output).expect("vim's output");
    let results: Vec<Vec<VimHunk>> = serde_json::from_str(&json).expect("vim's hunks");
    assert_eq!(results.len(), jobs.len());
    let mut report = String::new();
    let mut compared = 0usize;
    let mut generated = (0usize, 0usize);
    for (i, vim) in results.iter().enumerate() {
        let (Some(case), Some(items)) = (
            cases.get(i / OPTION_SETS.len()),
            OPTION_SETS.get(i % OPTION_SETS.len()),
        ) else {
            continue;
        };
        let options = DiffOptions::parse(items).expect("valid items");
        let ours: Vec<VimHunk> = diff_lines(&case.a, &case.b, &options)
            .expect("small inputs")
            .into_iter()
            .map(|h| VimHunk {
                from_idx: h.before.start,
                from_count: h.before.len(),
                to_idx: h.after.start,
                to_count: h.after.len(),
            })
            .collect();
        compared += 1;
        let is_generated = case.name.starts_with("generated");
        if is_generated {
            generated.0 += 1;
            if ours != *vim {
                generated.1 += 1;
            }
            continue;
        }
        if ours != *vim {
            report.push_str(&format!(
                "{} with {:?} ({}):\n  guru: {ours:?}\n  vim:  {vim:?}\n",
                case.name,
                items,
                if options.algorithm == Algorithm::Myers {
                    "myers"
                } else {
                    "histogram"
                }
            ));
        }
    }
    assert!(report.is_empty(), "{compared} diffs compared\n{report}");
    let (total, differ) = generated;
    eprintln!("generated texts: {differ} of {total} diffs placed changes differently from Vim");
    assert!(
        differ * 10 <= total,
        "{differ} of {total} generated diffs differ from Vim's"
    );
}
