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

    fn path(&self) -> EnvPath {
        EnvPath::from_local(&self.root).expect("absolute")
    }

    /// How the service runs `git` here. The service can add variables but not remove
    /// inherited ones, so a commit hook's index and `-c` settings are replaced instead.
    fn config(&self) -> GitConfig {
        let mut env = isolation(&self.home);
        env.push((
            "GIT_INDEX_FILE".into(),
            self.root.join(".git").join("index").into_os_string(),
        ));
        env.push(("GIT_CONFIG_PARAMETERS".into(), OsString::new()));
        GitConfig {
            env,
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
        match self.next_any().await {
            GitEvent::Changed { env, root } => {
                assert_eq!(env, EnvId::Local);
                assert_eq!(root, repo.path());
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
                    result.expect("opened");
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
    let marker = repo.home.join("ran");
    let hook = repo.home.join("hook.sh");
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
    let hook = hook.to_string_lossy().into_owned();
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
    repo.write("a.txt", "staged\n");
    repo.git(&["add", "a.txt"]);
    harness.expect_changed(&repo).await;
    // A burst of changes is sent once, and a change after the service sent one is sent
    // again.
    tokio::time::sleep(Duration::from_millis(200)).await;
    while harness.events.try_recv().is_ok() {}
    repo.git(&["reset", "-q"]);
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

/// The `pre-commit` hook runs these tests with the variables `git commit` gives its hooks.
/// The Git service's tests run again in a child process with such variables, an absolute
/// index among them, and must pass without writing to that index.
#[test]
fn the_variables_a_commit_hook_gives_change_nothing() {
    if std::env::var_os(HOOK_CHILD).is_some() || !have_git() {
        return;
    }
    let dir = tempfile::tempdir().expect("temporary directory");
    let outer_index = dir.path().join("outer-index");
    let output = Command::new(std::env::current_exe().expect("the test binary"))
        .args(["git::tests::", "--test-threads=4"])
        .env(HOOK_CHILD, "1")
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
}
