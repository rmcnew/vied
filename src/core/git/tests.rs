//! Tests of the Git parsers (plan M6.3): `git status --porcelain=v2 --branch -z`, `git blame
//! --porcelain`, and conflict markers.

use proptest::prelude::*;

use super::*;

#[test]
fn branch_headers_give_the_branch_and_ahead_and_behind() {
    let output = b"# branch.oid 0123456789abcdef0123456789abcdef01234567\0\
# branch.head main\0# branch.upstream origin/main\0# branch.ab +2 -3\0";
    let status = parse_status(output).expect("valid");
    assert_eq!(status.branch.head.as_deref(), Some("main"));
    assert_eq!(status.branch.upstream.as_deref(), Some("origin/main"));
    assert_eq!((status.branch.ahead, status.branch.behind), (2, 3));
    assert_eq!(status.branch.to_string(), "main ↑2 ↓3");
    assert!(status.files.is_empty());
}

#[test]
fn a_detached_head_and_an_initial_commit_have_no_names() {
    let output = b"# branch.oid (initial)\0# branch.head (detached)\0";
    let status = parse_status(output).expect("valid");
    assert_eq!(status.branch.oid, None);
    assert_eq!(status.branch.head, None);
    assert_eq!(status.branch.to_string(), "(detached)");
    let output = b"# branch.oid 0123456789abcdef\0# branch.head (detached)\0";
    let status = parse_status(output).expect("valid");
    assert_eq!(status.branch.to_string(), "(detached 0123456)");
}

#[test]
fn every_record_type_is_read() {
    let output = b"1 .M N... 100644 100644 100644 aaaa bbbb src/main.rs\0\
1 A. N... 000000 100644 100644 0000 cccc with space.txt\0\
2 R. N... 100644 100644 100644 dddd eeee R100 new.rs\0old.rs\0\
u UU N... 100644 100644 100644 100644 a1 b2 c3 conflict.rs\0\
? untracked.txt\0! target/\0";
    let status = parse_status(output).expect("valid");
    let letters: Vec<(String, char)> = status
        .files
        .iter()
        .map(|f| (String::from_utf8_lossy(&f.path).into_owned(), f.letter()))
        .collect();
    assert_eq!(
        letters,
        [
            ("src/main.rs".to_string(), 'M'),
            ("with space.txt".to_string(), 'A'),
            ("new.rs".to_string(), 'R'),
            ("conflict.rs".to_string(), 'U'),
            ("untracked.txt".to_string(), '?'),
            ("target/".to_string(), '!'),
        ]
    );
    assert_eq!(
        status.files.get(2).map(|f| &f.kind),
        Some(&StatusKind::Renamed {
            index: Change::Renamed,
            worktree: Change::Unmodified,
            from: b"old.rs".to_vec()
        })
    );
    // The index's object names, which tell when the index changed (review M6 M-2).
    let oids: Vec<Option<&str>> = status
        .files
        .iter()
        .map(|f| f.index_oid.as_deref())
        .collect();
    assert_eq!(
        oids,
        [Some("bbbb"), Some("cccc"), Some("eeee"), None, None, None]
    );
}

#[test]
fn unknown_and_short_records_are_errors() {
    assert!(matches!(
        parse_status(b"x what\0"),
        Err(GitParseError::Status { .. })
    ));
    assert!(matches!(
        parse_status(b"1 .M N... 100644\0"),
        Err(GitParseError::Status { .. })
    ));
    assert!(matches!(
        parse_status(b"2 R. N... 100644 100644 100644 d e R100 new.rs\0"),
        Err(GitParseError::MissingOrigin { .. })
    ));
}

#[test]
fn unknown_headers_are_skipped() {
    let status = parse_status(b"# stash 3\0# branch.head dev\0").expect("valid");
    assert_eq!(status.branch.head.as_deref(), Some("dev"));
}

#[test]
fn blame_of_an_uncommitted_line_says_so() {
    let output = b"0000000000000000000000000000000000000000 1 1 1\nauthor Not Committed Yet\n\
author-time 1766448000\nsummary Version of a.rs from a.rs\n\tx\n";
    let blame = parse_blame(output).expect("valid");
    assert_eq!(blame.commit, None);
    assert_eq!(blame.to_string(), "Not committed yet");
}

#[test]
fn blame_without_a_commit_line_is_an_error() {
    assert_eq!(
        parse_blame(b"fatal: no such path\n"),
        Err(GitParseError::Blame)
    );
    assert_eq!(parse_blame(b""), Err(GitParseError::Blame));
}

#[test]
fn dates_are_shown_in_utc() {
    assert_eq!(civil_date(0), (1970, 1, 1));
    assert_eq!(civil_date(951_782_400), (2000, 2, 29));
    assert_eq!(civil_date(-86_400), (1969, 12, 31));
}

#[test]
fn conflict_markers_are_seven_characters_and_a_space_or_the_end() {
    assert_eq!(conflict_marker("<<<<<<< HEAD"), Some(ConflictMarker::Ours));
    assert_eq!(conflict_marker("||||||| base"), Some(ConflictMarker::Base));
    assert_eq!(conflict_marker("======="), Some(ConflictMarker::Separator));
    assert_eq!(
        conflict_marker(">>>>>>> topic"),
        Some(ConflictMarker::Theirs)
    );
    assert_eq!(conflict_marker(">>>>>>>"), Some(ConflictMarker::Theirs));
    assert_eq!(conflict_marker("======= x"), None);
    assert_eq!(conflict_marker("<<<<<<<<"), None);
    assert_eq!(conflict_marker("<<<<<< x"), None);
    assert_eq!(conflict_marker("<<<<<<<x"), None);
    assert_eq!(conflict_marker(""), None);
}

/// A path as Git writes it: any bytes but NUL, at least one.
fn path() -> impl Strategy<Value = Vec<u8>> {
    proptest::collection::vec(1u8..=255, 1..20)
}

fn change() -> impl Strategy<Value = Change> {
    prop_oneof![
        Just(Change::Unmodified),
        Just(Change::Modified),
        Just(Change::TypeChanged),
        Just(Change::Added),
        Just(Change::Deleted),
        Just(Change::Renamed),
        Just(Change::Copied),
    ]
}

fn file() -> impl Strategy<Value = FileStatus> {
    let kind = prop_oneof![
        (change(), change()).prop_map(|(index, worktree)| StatusKind::Changed { index, worktree }),
        (change(), path()).prop_map(|(worktree, from)| StatusKind::Renamed {
            index: Change::Renamed,
            worktree,
            from
        }),
        Just(StatusKind::Conflicted),
        Just(StatusKind::Untracked),
        Just(StatusKind::Ignored),
    ];
    (path(), kind).prop_map(|(path, kind)| {
        let index_oid = matches!(
            kind,
            StatusKind::Changed { .. } | StatusKind::Renamed { .. }
        )
        .then(|| "bbbb".to_string());
        FileStatus {
            path,
            kind,
            index_oid,
        }
    })
}

/// Writes a status as `git status --porcelain=v2 --branch -z` would.
fn render(status: &RepoStatus) -> Vec<u8> {
    let mut out = Vec::new();
    let branch = &status.branch;
    let oid = branch.oid.clone().unwrap_or_else(|| "(initial)".into());
    let head = branch.head.clone().unwrap_or_else(|| "(detached)".into());
    out.extend_from_slice(format!("# branch.oid {oid}\0# branch.head {head}\0").as_bytes());
    if let Some(upstream) = &branch.upstream {
        out.extend_from_slice(format!("# branch.upstream {upstream}\0").as_bytes());
        out.extend_from_slice(
            format!("# branch.ab +{} -{}\0", branch.ahead, branch.behind).as_bytes(),
        );
    }
    for file in &status.files {
        match &file.kind {
            StatusKind::Changed { index, worktree } => {
                out.extend_from_slice(
                    format!(
                        "1 {}{} N... 100644 100644 100644 aaaa bbbb ",
                        index.letter(),
                        worktree.letter()
                    )
                    .as_bytes(),
                );
                out.extend_from_slice(&file.path);
            }
            StatusKind::Renamed {
                index,
                worktree,
                from,
            } => {
                out.extend_from_slice(
                    format!(
                        "2 {}{} N... 100644 100644 100644 aaaa bbbb R90 ",
                        index.letter(),
                        worktree.letter()
                    )
                    .as_bytes(),
                );
                out.extend_from_slice(&file.path);
                out.push(0);
                out.extend_from_slice(from);
            }
            StatusKind::Conflicted => {
                out.extend_from_slice(b"u UU N... 100644 100644 100644 100644 a b c ");
                out.extend_from_slice(&file.path);
            }
            StatusKind::Untracked => {
                out.extend_from_slice(b"? ");
                out.extend_from_slice(&file.path);
            }
            StatusKind::Ignored => {
                out.extend_from_slice(b"! ");
                out.extend_from_slice(&file.path);
            }
        }
        out.push(0);
    }
    out
}

proptest! {
    #[test]
    fn statuses_read_back_as_written(
        head in proptest::option::of("[a-z/._-]{1,12}"),
        oid in proptest::option::of("[0-9a-f]{40}"),
        upstream in proptest::option::of(("[a-z/]{1,12}", 0u64..1000, 0u64..1000)),
        files in proptest::collection::vec(file(), 0..8),
    ) {
        let (upstream, ahead, behind) = match upstream {
            Some((name, ahead, behind)) => (Some(name), ahead, behind),
            None => (None, 0, 0),
        };
        let status = RepoStatus {
            branch: Branch { oid, head, upstream, ahead, behind },
            files,
        };
        prop_assert_eq!(parse_status(&render(&status)), Ok(status));
    }

    #[test]
    fn the_status_parser_never_panics(bytes in proptest::collection::vec(any::<u8>(), 0..200)) {
        let _ = parse_status(&bytes);
    }

    #[test]
    fn the_blame_parser_never_panics(bytes in proptest::collection::vec(any::<u8>(), 0..200)) {
        let _ = parse_blame(&bytes);
    }
}
