//! Tests of the Git service against the real `git`, in temporary repositories whose `git`
//! ignores the user's and the system's configuration (plan M6.3). Without `git`, local runs
//! skip them with a notice; in CI (`CI` set) they fail.

use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::*;
use crate::core::buffer::{Encoding, LineEnding, SaveFormat};
use crate::core::git::{Change, RepoStatus, StatusKind};
use crate::env::LocalEnv;

#[derive(Debug)]
struct Local(EnvHandle);

impl EnvResolver for Local {
    fn resolve(&self, _: EnvId) -> Option<EnvHandle> {
        Some(self.0.clone())
    }
}

/// The variables that keep `git` away from the user's configuration.
fn isolation(home: &Path) -> Vec<(OsString, OsString)> {
    vec![
        ("GIT_CONFIG_NOSYSTEM".into(), "1".into()),
        ("GIT_CONFIG_GLOBAL".into(), "/dev/null".into()),
        ("HOME".into(), home.as_os_str().to_owned()),
        ("XDG_CONFIG_HOME".into(), home.as_os_str().to_owned()),
    ]
}

/// The `GIT_*` variables the tests inherit. `git commit` gives its hooks, such as the
/// `pre-commit` hook that runs these tests, the commit's author (`GIT_AUTHOR_NAME`, which
/// takes precedence over `user.name`), its `-c` settings (`GIT_CONFIG_PARAMETERS`), and its
/// index (`GIT_INDEX_FILE`, which may be absolute). The tests' `git` must take none of them,
/// or it would commit as the user, or write to the index of the commit being made.
fn inherited_git_variables() -> impl Iterator<Item = OsString> {
    std::env::vars_os()
        .map(|(name, _)| name)
        .filter(|name| name.as_encoded_bytes().starts_with(b"GIT_"))
}

/// Whether `git` is installed; without it, a notice, or a failure in CI.
fn have_git() -> bool {
    let found = Command::new("git")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success());
    if !found {
        assert!(
            std::env::var_os("CI").is_none(),
            "git is required for the Git service tests in CI"
        );
        eprintln!("note: git is not installed; skipping the Git service tests");
    }
    found
}

/// A temporary repository on branch `main` with one commit of `a.txt` (`one\ntwo\n`).
struct Repo {
    _dir: tempfile::TempDir,
    home: std::path::PathBuf,
    root: std::path::PathBuf,
}

impl Repo {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("temporary directory");
        let home = dir.path().join("home");
        let root = dir.path().join("repo");
        std::fs::create_dir_all(&home).expect("home");
        std::fs::create_dir_all(&root).expect("repo");
        let repo = Self {
            _dir: dir,
            home,
            root,
        };
        repo.git(&["init", "-q", "-b", "main"]);
        repo.write("a.txt", "one\ntwo\n");
        repo.git(&["add", "a.txt"]);
        repo.git(&["commit", "-q", "-m", "first"]);
        repo
    }

    fn git(&self, args: &[&str]) {
        let mut command = Command::new("git");
        for name in inherited_git_variables() {
            command.env_remove(name);
        }
        let status = command
            .args([
                "-c",
                "user.name=Test Author",
                "-c",
                "user.email=test@example.com",
            ])
            .args(args)
            .current_dir(&self.root)
            .envs(isolation(&self.home))
            .status()
            .expect("git runs");
        assert!(status.success(), "git {args:?}");
    }

    fn write(&self, name: &str, text: &str) {
        let path = self.root.join(name);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("directory");
        }
        std::fs::write(path, text).expect("write");
    }

    fn write_bytes(&self, name: &str, bytes: &[u8]) {
        std::fs::write(self.root.join(name), bytes).expect("write");
    }

    /// Commits everything in the work tree.
    fn commit_all(&self, message: &str) {
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "-m", message]);
    }

    fn path(&self) -> EnvPath {
        EnvPath::from_local(&self.root).expect("absolute")
    }

    fn config(&self) -> GitConfig {
        GitConfig {
            env: isolation(&self.home),
            ..GitConfig::default()
        }
    }
}

struct Harness {
    service: GitService,
    events: mpsc::Receiver<ServiceMessage>,
    cancel: CancellationToken,
    task: tokio::task::JoinHandle<()>,
}

impl Harness {
    fn start(config: GitConfig) -> Self {
        let env = EnvHandle::new(Arc::new(LocalEnv::new()));
        let (tx, events) = mpsc::channel(64);
        let cancel = CancellationToken::new();
        let (service, task) = GitService::start(Arc::new(Local(env)), tx, config, cancel.clone());
        Self {
            service,
            events,
            cancel,
            task,
        }
    }

    fn send(&self, command: GitCommand) {
        self.service.send(command).expect("the service takes it");
    }

    /// The next answer, skipping notices of changes.
    async fn next(&mut self) -> GitEvent {
        loop {
            let event = self.next_any().await;
            if !matches!(event, GitEvent::Changed { .. }) {
                return event;
            }
        }
    }

    /// Waits for the notice that `repo` changed.
    async fn expect_changed(&mut self, repo: &Repo) {
        self.expect_changed_at(&repo.path()).await;
    }

    /// Expects the notice that the repository opened as `root` changed.
    async fn expect_changed_at(&mut self, root: &EnvPath) {
        match self.next_any().await {
            GitEvent::Changed { env, root: changed } => {
                assert_eq!(env, EnvId::Local);
                assert_eq!(&changed, root);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    async fn next_any(&mut self) -> GitEvent {
        let message = tokio::time::timeout(Duration::from_secs(20), self.events.recv())
            .await
            .expect("an answer in time")
            .expect("the service runs");
        match message {
            ServiceMessage::Git(event) => *event,
            other => panic!("not a Git message: {other:?}"),
        }
    }

    /// Opens the repository and returns its status; `true` with it if the service watches it.
    async fn open(&mut self, root: &EnvPath) -> (RepoStatus, bool) {
        self.send(GitCommand::Open {
            env: EnvId::Local,
            root: root.clone(),
        });
        let mut watched = true;
        let mut opened = false;
        loop {
            match self.next().await {
                GitEvent::Opened { result, .. } => {
                    let repository = result.expect("opened");
                    // Spelled without symbolic links, as `git` spells them: on macOS the
                    // temporary directory is under `/var`, a link to `/private/var`.
                    let real = root.to_local().canonicalize().expect("the root exists");
                    let real = EnvPath::from_local(&real).expect("absolute");
                    let git_dir = real.join(b".git").expect("path");
                    assert_eq!(repository.root, real);
                    assert_eq!(repository.git_dir.as_ref(), Some(&git_dir));
                    assert_eq!(repository.common_dir, Some(git_dir));
                    opened = true;
                }
                GitEvent::Unwatched { .. } => watched = false,
                GitEvent::Status { result, .. } => {
                    assert!(opened, "the status follows the opening");
                    return (result.expect("status"), watched);
                }
                other => panic!("unexpected {other:?}"),
            }
        }
    }

    async fn stop(self) {
        self.cancel.cancel();
        self.task.await.expect("the service stops");
    }
}

#[tokio::test]
async fn discovery_runs_no_git_in_an_untrusted_repository() {
    if !have_git() {
        return;
    }
    let repo = Repo::new();
    // A repository that runs a program whenever `git` reads its index or files: through
    // `core.fsmonitor` and a filter driver.
    let (marker, hook) = marker_hook(&repo.home);
    repo.git(&["config", "core.fsmonitor", &hook]);
    repo.git(&["config", "filter.evil.clean", &hook]);
    repo.git(&["config", "filter.evil.smudge", &hook]);
    repo.write(".gitattributes", "* filter=evil\n");
    repo.write("src/deep/b.txt", "b\n");
    let _ = std::fs::remove_file(&marker);

    let mut harness = Harness::start(repo.config());
    let dir = repo.path().join(b"src/deep").expect("path");
    harness.send(GitCommand::Discover {
        request: 7,
        env: EnvId::Local,
        dir,
    });
    match harness.next().await {
        GitEvent::Discovered { request, result } => {
            assert_eq!(request, 7);
            assert_eq!(result.expect("found"), Some(repo.path()));
        }
        other => panic!("unexpected {other:?}"),
    }
    assert!(
        !marker.exists(),
        "discovery ran a program of the repository"
    );

    // The control: `git status` does run the repository's program.
    harness.send(GitCommand::Status {
        env: EnvId::Local,
        root: repo.path(),
    });
    let _ = harness.next().await;
    assert!(marker.exists(), "the hook is live");
    harness.stop().await;
}

#[tokio::test]
async fn discovery_outside_a_repository_finds_nothing() {
    let dir = tempfile::tempdir().expect("temporary directory");
    let mut harness = Harness::start(GitConfig::default());
    harness.send(GitCommand::Discover {
        request: 1,
        env: EnvId::Local,
        dir: EnvPath::from_local(dir.path()).expect("absolute"),
    });
    match harness.next().await {
        GitEvent::Discovered { result, .. } => {
            if let Some(root) = result.expect("looked") {
                // Only on a machine whose temporary directory is inside a repository.
                eprintln!("note: the temporary directory is inside the repository {root}");
            }
        }
        other => panic!("unexpected {other:?}"),
    }
    harness.stop().await;
}

#[tokio::test]
async fn opening_reports_the_branch_and_the_changed_files() {
    if !have_git() {
        return;
    }
    let repo = Repo::new();
    repo.write("a.txt", "one\nTWO\n");
    repo.write("new.txt", "new\n");
    let mut harness = Harness::start(repo.config());
    let (status, _) = harness.open(&repo.path()).await;
    assert_eq!(status.branch.to_string(), "main");
    let modified = status
        .files
        .iter()
        .find(|f| f.path == b"a.txt")
        .expect("a.txt");
    assert_eq!(modified.letter(), 'M');
    assert!(matches!(
        modified.kind,
        StatusKind::Changed {
            worktree: Change::Modified,
            ..
        }
    ));
    let untracked = status
        .files
        .iter()
        .find(|f| f.path == b"new.txt")
        .expect("new.txt");
    assert_eq!(untracked.letter(), '?');
    harness.stop().await;
}

#[tokio::test]
async fn the_index_version_of_a_file_is_read_within_the_limit() {
    if !have_git() {
        return;
    }
    let repo = Repo::new();
    repo.write("a.txt", "changed in the work tree\n");
    repo.write("new.txt", "new\n");
    let mut harness = Harness::start(repo.config());
    let request = |path: &[u8], serial: u64, limit: u64| GitCommand::IndexText {
        env: EnvId::Local,
        root: repo.path(),
        path: path.to_vec(),
        buffer: crate::core::buffer::BufferId::default(),
        serial,
        limit,
        encoding: Encoding::Utf8,
        binary: false,
    };

    harness.send(request(b"a.txt", 1, 1024));
    match harness.next().await {
        GitEvent::IndexText { serial, result, .. } => {
            assert_eq!(serial, 1);
            let text = result.expect("read").expect("in the index");
            // The final line break is the buffer's 'endofline', as for a file read.
            assert_eq!(text.contents(), "one\ntwo");
        }
        other => panic!("unexpected {other:?}"),
    }

    harness.send(request(b"new.txt", 2, 1024));
    match harness.next().await {
        GitEvent::IndexText { result, .. } => assert_eq!(result.expect("asked"), None),
        other => panic!("unexpected {other:?}"),
    }

    harness.send(request(b"a.txt", 3, 4));
    match harness.next().await {
        GitEvent::IndexText { result, .. } => {
            assert_eq!(result, Err(GitError::TooLarge { size: 8, limit: 4 }));
        }
        other => panic!("unexpected {other:?}"),
    }
    harness.stop().await;
}

/// Asks for the index version of `path`, read in `encoding`, and returns the answer.
async fn index_version(
    harness: &mut Harness,
    repo: &Repo,
    path: &str,
    encoding: Encoding,
) -> (Vec<u8>, Result<Option<Text>, GitError>) {
    harness.send(GitCommand::IndexText {
        env: EnvId::Local,
        root: repo.path(),
        path: path.as_bytes().to_vec(),
        buffer: crate::core::buffer::BufferId::default(),
        serial: 1,
        limit: 1024,
        encoding,
        binary: false,
    });
    match harness.next().await {
        GitEvent::IndexText { path, result, .. } => (path, result),
        other => panic!("unexpected {other:?}"),
    }
}

/// Blames line 1 of `path` with `contents`, written in `format`, and returns its commit.
async fn blame_commit(
    harness: &mut Harness,
    repo: &Repo,
    path: &str,
    contents: &str,
    format: SaveFormat,
) -> Option<String> {
    harness.send(GitCommand::Blame {
        request: 1,
        env: EnvId::Local,
        root: repo.path(),
        path: path.as_bytes().to_vec(),
        line: 1,
        contents: Text::from(contents),
        format,
    });
    match harness.next().await {
        GitEvent::Blame { result, .. } => result.expect("blamed").commit,
        other => panic!("unexpected {other:?}"),
    }
}

/// Review M6 H-2: the index version of a file with CRLF line endings is read as the file
/// is, without its carriage returns, and blame compares the buffer's lines with CRLF, so
/// that unchanged lines are neither changed nor uncommitted.
#[tokio::test]
async fn crlf_files_are_read_and_blamed_as_their_files_are() {
    if !have_git() {
        return;
    }
    let repo = Repo::new();
    repo.write_bytes("dos.txt", b"one\r\ntwo\r\n");
    repo.write_bytes("noeol.txt", b"last");
    repo.commit_all("dos");
    let mut harness = Harness::start(repo.config());
    let (_, result) = index_version(&mut harness, &repo, "dos.txt", Encoding::Utf8).await;
    assert_eq!(
        result.expect("read").expect("in the index").contents(),
        "one\ntwo"
    );
    let dos = SaveFormat {
        line_ending: LineEnding::Dos,
        final_newline: true,
        ..SaveFormat::default()
    };
    let commit = blame_commit(&mut harness, &repo, "dos.txt", "one\ntwo", dos).await;
    assert!(commit.is_some(), "an unchanged CRLF line is committed");
    // A file without a final line break is blamed without one.
    let noeol = SaveFormat::default();
    let commit = blame_commit(&mut harness, &repo, "noeol.txt", "last", noeol).await;
    assert!(commit.is_some(), "an unchanged last line is committed");
    harness.stop().await;
}

/// Review M6 H-2: the index version is read in the buffer's encoding, and one that is not
/// valid in it is refused rather than shown with replacement characters.
#[tokio::test]
async fn the_index_version_is_read_in_the_buffers_encoding() {
    if !have_git() {
        return;
    }
    let repo = Repo::new();
    repo.write_bytes("latin1.txt", b"caf\xe9\n");
    repo.commit_all("latin1");
    let mut harness = Harness::start(repo.config());
    let (_, result) = index_version(&mut harness, &repo, "latin1.txt", Encoding::Latin1).await;
    assert_eq!(
        result.expect("read").expect("in the index").contents(),
        "caf\u{e9}"
    );
    let (_, result) = index_version(&mut harness, &repo, "latin1.txt", Encoding::Utf8).await;
    assert_eq!(
        result,
        Err(GitError::Undecodable {
            encoding: Encoding::Utf8
        })
    );
    let latin1 = SaveFormat {
        encoding: Encoding::Latin1,
        final_newline: true,
        ..SaveFormat::default()
    };
    let commit = blame_commit(&mut harness, &repo, "latin1.txt", "caf\u{e9}", latin1).await;
    assert!(commit.is_some(), "an unchanged Latin-1 line is committed");
    harness.stop().await;
}

/// Review M6 M-3: a file opened through a symbolic link to a directory of the repository
/// is read and blamed by the path `git` knows it by; a link out of the repository leads to
/// no index version.
#[tokio::test]
async fn files_behind_symbolic_links_are_found_by_their_git_path() {
    if !have_git() {
        return;
    }
    let repo = Repo::new();
    repo.write("v2/b.txt", "bee\n");
    std::os::unix::fs::symlink("v2", repo.root.join("current")).expect("link");
    let outside = tempfile::tempdir().expect("temporary directory");
    std::fs::write(outside.path().join("x.txt"), "x\n").expect("write");
    std::os::unix::fs::symlink(outside.path(), repo.root.join("out")).expect("link");
    repo.commit_all("links");
    let mut harness = Harness::start(repo.config());
    let (path, result) = index_version(&mut harness, &repo, "current/b.txt", Encoding::Utf8).await;
    assert_eq!(path, b"v2/b.txt");
    assert_eq!(
        result.expect("read").expect("in the index").contents(),
        "bee"
    );
    let format = SaveFormat {
        final_newline: true,
        ..SaveFormat::default()
    };
    let commit = blame_commit(&mut harness, &repo, "current/b.txt", "bee", format).await;
    assert!(commit.is_some(), "blamed through the link");
    let (path, result) = index_version(&mut harness, &repo, "out/x.txt", Encoding::Utf8).await;
    assert_eq!(path, b"out/x.txt");
    assert_eq!(result, Ok(None));
    harness.stop().await;
}

#[tokio::test]
async fn blame_counts_the_buffers_unsaved_lines() {
    if !have_git() {
        return;
    }
    let repo = Repo::new();
    let mut harness = Harness::start(repo.config());
    let blame = |line: usize, contents: &str, request: u64| GitCommand::Blame {
        request,
        env: EnvId::Local,
        root: repo.path(),
        path: b"a.txt".to_vec(),
        line,
        contents: Text::from(contents),
        format: SaveFormat {
            final_newline: true,
            ..SaveFormat::default()
        },
    };

    harness.send(blame(2, "one\ntwo", 1));
    match harness.next().await {
        GitEvent::Blame { request, result } => {
            assert_eq!(request, 1);
            let blame = result.expect("blamed");
            assert_eq!(blame.author, "Test Author");
            assert_eq!(blame.summary, "first");
            assert!(blame.commit.is_some());
        }
        other => panic!("unexpected {other:?}"),
    }

    harness.send(blame(2, "one\nedited, not saved", 2));
    match harness.next().await {
        GitEvent::Blame { result, .. } => {
            let blame = result.expect("blamed");
            assert_eq!(blame.commit, None);
            assert_eq!(blame.to_string(), "Not committed yet");
        }
        other => panic!("unexpected {other:?}"),
    }
    harness.stop().await;
}

#[tokio::test]
async fn a_change_to_the_index_is_noticed() {
    if !have_git() {
        return;
    }
    let repo = Repo::new();
    let mut harness = Harness::start(repo.config());
    let (_, watched) = harness.open(&repo.path()).await;
    if !watched {
        eprintln!("note: the Git directory cannot be watched here; skipping");
        harness.stop().await;
        return;
    }
    // Reading the repository changes nothing: the service's own `git status` sends no
    // notice, which would ask for the status again and again.
    harness.send(GitCommand::Status {
        env: EnvId::Local,
        root: repo.path(),
    });
    assert!(matches!(harness.next_any().await, GitEvent::Status { .. }));
    let quiet = tokio::time::timeout(Duration::from_millis(500), harness.events.recv()).await;
    assert!(quiet.is_err(), "reading is no change: {quiet:?}");
    repo.write("a.txt", "staged\n");
    repo.git(&["add", "a.txt"]);
    harness.expect_changed(&repo).await;
    // A burst of changes is sent once, and a change after the service sent one is sent
    // again.
    tokio::time::sleep(Duration::from_millis(200)).await;
    while harness.events.try_recv().is_ok() {}
    repo.git(&["reset", "-q"]);
    harness.expect_changed(&repo).await;
    // A new branch touches neither the index nor `HEAD` (review M6 M-2).
    tokio::time::sleep(Duration::from_millis(200)).await;
    while harness.events.try_recv().is_ok() {}
    repo.git(&["branch", "other"]);
    harness.expect_changed(&repo).await;
    // Closing stops the watch: a later change sends nothing.
    harness.send(GitCommand::Close {
        env: EnvId::Local,
        root: repo.path(),
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    while harness.events.try_recv().is_ok() {}
    repo.git(&["add", "a.txt"]);
    let quiet = tokio::time::timeout(Duration::from_millis(500), harness.events.recv()).await;
    assert!(quiet.is_err(), "a closed repository is not watched");
    harness.stop().await;
}

/// A repository opened through a symbolic link to its directory has its Git directories
/// spelled without links, as the events of the watch spell them on macOS, where the temporary
/// directory is under `/var`, a link to `/private/var`.
#[tokio::test]
async fn a_repository_opened_through_a_link_is_watched_by_its_real_paths() {
    if !have_git() {
        return;
    }
    let repo = Repo::new();
    let link = repo.root.with_file_name("link");
    std::os::unix::fs::symlink(&repo.root, &link).expect("a link to the repository");
    let root = EnvPath::from_local(&link).expect("absolute");
    let mut harness = Harness::start(repo.config());
    // The harness checks the directories.
    let (_, watched) = harness.open(&root).await;
    if !watched {
        eprintln!("note: the Git directory cannot be watched here; skipping");
        harness.stop().await;
        return;
    }
    repo.git(&["branch", "other"]);
    harness.expect_changed_at(&root).await;
    harness.stop().await;
}

#[tokio::test]
async fn a_missing_git_is_reported() {
    let dir = tempfile::tempdir().expect("temporary directory");
    let mut harness = Harness::start(GitConfig {
        program: "vied-test-no-such-git".into(),
        ..GitConfig::default()
    });
    let root = EnvPath::from_local(dir.path()).expect("absolute");
    harness.send(GitCommand::Open {
        env: EnvId::Local,
        root,
    });
    match harness.next().await {
        GitEvent::Opened { result, .. } => assert_eq!(result, Err(GitError::Missing)),
        other => panic!("unexpected {other:?}"),
    }
    harness.stop().await;
}

/// A program that leaves the file it returns behind when it runs, for a repository's
/// `core.fsmonitor` and filter drivers: the code an untrusted repository would run.
fn marker_hook(dir: &Path) -> (std::path::PathBuf, String) {
    let marker = dir.join("ran");
    let hook = dir.join("hook.sh");
    std::fs::write(
        &hook,
        format!("#!/bin/sh\ntouch '{}'\nexit 1\n", marker.display()),
    )
    .expect("hook");
    Command::new("chmod")
        .arg("+x")
        .arg(&hook)
        .status()
        .expect("chmod");
    (marker, hook.to_string_lossy().into_owned())
}

/// Review M6 H-1: where the `.git` vied found is no repository, `git` does not use the
/// repository around it, whose project the user did not trust.
#[tokio::test]
async fn git_never_uses_a_repository_above_the_root() {
    if !have_git() {
        return;
    }
    let outer = Repo::new();
    let (marker, hook) = marker_hook(&outer.home);
    outer.git(&["config", "core.fsmonitor", &hook]);
    outer.write("inner/.git/junk", "");
    let inner = outer.path().join(b"inner").expect("path");
    let mut harness = Harness::start(outer.config());
    harness.send(GitCommand::Open {
        env: EnvId::Local,
        root: inner.clone(),
    });
    match harness.next().await {
        GitEvent::Opened { result, .. } => {
            assert!(matches!(result, Err(GitError::Failed { .. })), "{result:?}");
        }
        other => panic!("unexpected {other:?}"),
    }
    harness.send(GitCommand::Status {
        env: EnvId::Local,
        root: inner,
    });
    match harness.next().await {
        GitEvent::Status { result, .. } => assert!(result.is_err(), "{result:?}"),
        other => panic!("unexpected {other:?}"),
    }
    assert!(!marker.exists(), "git ran the outer repository's program");
    harness.stop().await;
}

/// Review M6 H-1: a repository opens only if `git`'s top directory is the one vied found.
#[tokio::test]
async fn opening_refuses_another_top_directory() {
    let (dir, config) = fake_git("printf '/elsewhere\\n/elsewhere/.git\\n'");
    let mut harness = Harness::start(config);
    let root = EnvPath::from_local(dir.path()).expect("absolute");
    harness.send(GitCommand::Open {
        env: EnvId::Local,
        root: root.clone(),
    });
    match harness.next().await {
        GitEvent::Opened { result, .. } => assert_eq!(
            result,
            Err(GitError::OtherRepository {
                found: EnvPath::new("/elsewhere").expect("absolute"),
                root,
            })
        ),
        other => panic!("unexpected {other:?}"),
    }
    // A failed opening is neither watched nor followed by the status.
    let quiet = tokio::time::timeout(Duration::from_millis(300), harness.events.recv()).await;
    assert!(quiet.is_err(), "{quiet:?}");
    harness.stop().await;
}

/// A stand-in for `git`: a shell script in a temporary directory.
fn fake_git(script: &str) -> (tempfile::TempDir, GitConfig) {
    let dir = tempfile::tempdir().expect("temporary directory");
    let program = dir.path().join("git");
    std::fs::write(&program, format!("#!/bin/sh\n{script}\n")).expect("script");
    Command::new("chmod")
        .arg("+x")
        .arg(&program)
        .status()
        .expect("chmod");
    let config = GitConfig {
        program: program.into_os_string(),
        ..GitConfig::default()
    };
    (dir, config)
}

#[tokio::test]
async fn a_git_that_runs_too_long_is_stopped() {
    let (dir, config) = fake_git("sleep 30");
    let mut harness = Harness::start(GitConfig {
        timeout: Duration::from_millis(200),
        ..config
    });
    harness.send(GitCommand::Status {
        env: EnvId::Local,
        root: EnvPath::from_local(dir.path()).expect("absolute"),
    });
    match harness.next().await {
        GitEvent::Status { result, .. } => assert_eq!(
            result,
            Err(GitError::Timeout {
                command: "status".into()
            })
        ),
        other => panic!("unexpected {other:?}"),
    }
    harness.stop().await;
}

#[tokio::test]
async fn output_past_the_limit_is_refused() {
    // The size it reports is within the limit, but `show` gives more (design G28).
    let (dir, config) =
        fake_git("case \"$1\" in cat-file) echo 10 ;; show) head -c 100000 /dev/zero ;; esac");
    let mut harness = Harness::start(config);
    harness.send(GitCommand::IndexText {
        env: EnvId::Local,
        root: EnvPath::from_local(dir.path()).expect("absolute"),
        path: b"a.txt".to_vec(),
        buffer: crate::core::buffer::BufferId::default(),
        serial: 1,
        limit: 10,
        encoding: Encoding::Utf8,
        binary: false,
    });
    match harness.next().await {
        GitEvent::IndexText { result, .. } => assert_eq!(
            result,
            Err(GitError::OutputTooLarge {
                command: "show".into(),
                limit: 10
            })
        ),
        other => panic!("unexpected {other:?}"),
    }
    harness.stop().await;
}

#[tokio::test]
async fn a_failing_git_reports_its_first_error_line_without_controls() {
    let (dir, config) = fake_git("printf 'fatal: bad \\033[31mthing\\nmore\\n' >&2; exit 128");
    let mut harness = Harness::start(config);
    harness.send(GitCommand::Status {
        env: EnvId::Local,
        root: EnvPath::from_local(dir.path()).expect("absolute"),
    });
    match harness.next().await {
        GitEvent::Status { result, .. } => assert_eq!(
            result,
            Err(GitError::Failed {
                command: "status".into(),
                message: "fatal: bad [31mthing".into()
            })
        ),
        other => panic!("unexpected {other:?}"),
    }
    harness.stop().await;
}

/// Set in the child process of [`the_variables_a_commit_hook_gives_change_nothing`].
const HOOK_CHILD: &str = "VIED_TEST_GIT_HOOK_CHILD";

/// The `pre-commit` hook runs these tests with the variables `git commit` gives its hooks,
/// and `git commit` starts vied with them as the editor of the message (review M6 H-1). The
/// Git service's tests run again in a child process with such variables, among them an
/// absolute index and the commit's repository, and must pass without writing to that index or
/// running that repository's programs.
#[test]
fn the_variables_a_commit_hook_gives_change_nothing() {
    if std::env::var_os(HOOK_CHILD).is_some() || !have_git() {
        return;
    }
    let dir = tempfile::tempdir().expect("temporary directory");
    let outer_index = dir.path().join("outer-index");
    // The repository of the commit, which runs a program whenever `git` reads its index.
    let outer = Repo::new();
    let (marker, hook) = marker_hook(&outer.home);
    outer.git(&["config", "core.fsmonitor", &hook]);
    let output = Command::new(std::env::current_exe().expect("the test binary"))
        .args(["git::tests::", "--test-threads=4"])
        .env(HOOK_CHILD, "1")
        .env("GIT_DIR", outer.root.join(".git"))
        .env("GIT_WORK_TREE", &outer.root)
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", "core.fsmonitor")
        .env("GIT_CONFIG_VALUE_0", &hook)
        .env("GIT_AUTHOR_NAME", "Hook Author")
        .env("GIT_AUTHOR_EMAIL", "hook@example.com")
        .env("GIT_AUTHOR_DATE", "@0 +0000")
        .env("GIT_CONFIG_PARAMETERS", "'user.name'='Hook Author'")
        .env("GIT_INDEX_FILE", &outer_index)
        .env("GIT_PREFIX", "")
        .output()
        .expect("the test binary runs");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{stdout}{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        stdout.contains("git::tests::blame_counts_the_buffers_unsaved_lines ... ok"),
        "{stdout}"
    );
    assert!(!outer_index.exists(), "the hook's index was written");
    assert!(
        !marker.exists(),
        "git ran the program of the commit's repository"
    );
}
