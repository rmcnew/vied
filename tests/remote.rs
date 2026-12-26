//! Remote environments against real programs (plan M7.2, M7.4, M7.6, A8): an `sshd` started
//! by the test on a free local port, with its own host key, user key, `known_hosts`, and
//! `ssh_config`, and containers run with Podman.
//!
//! These tests need `sshd`, `ssh`, `ssh-keygen`, and `podman` (with the `alpine` and
//! `registry.k8s.io/pause` images, pulled when missing), so they are ignored by default; the
//! `remote` CI job and the devcontainer run them with
//! `cargo test --all-features --test remote -- --ignored`.

use std::error::Error;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use guru::app::askpass::AskpassServer;
use guru::core::event::ServiceMessage;
use guru::core::location::{ContainerName, EnvId, SshHost};
use guru::core::remote::{EnvState, RemoteEvent, Secret};
use guru::env::{
    CommandSpec, ContainerEnv, ContainerOptions, EnvErrorKind, EnvHandle, EnvPath, SshEnv,
    SshOptions, StatusSink, StdioSpec,
};
use guru::testing::conformance::{self, FixtureWriter};

type TestResult = Result<(), Box<dyn Error>>;

fn run(cmd: &mut Command) -> Result<String, Box<dyn Error>> {
    let out = cmd.stderr(Stdio::piped()).output()?;
    if !out.status.success() {
        return Err(format!(
            "{cmd:?} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )
        .into());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Writes fixtures with the local file system: the SSH server runs on this machine, and a
/// container's bind mount is a local folder.
struct LocalFixtures;

impl FixtureWriter for LocalFixtures {
    fn write_file(&self, path: &EnvPath, data: &[u8]) -> Result<(), String> {
        let local = path.to_local();
        if let Some(parent) = local.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        std::fs::write(&local, data).map_err(|e| e.to_string())
    }

    fn symlink(&self, link: &EnvPath, target: &[u8]) -> Result<(), String> {
        use std::os::unix::ffi::OsStrExt;
        std::os::unix::fs::symlink(std::ffi::OsStr::from_bytes(target), link.to_local())
            .map_err(|e| e.to_string())
    }

    fn hard_link(&self, existing: &EnvPath, link: &EnvPath) -> Result<(), String> {
        std::fs::hard_link(existing.to_local(), link.to_local()).map_err(|e| e.to_string())
    }

    fn set_mode(&self, path: &EnvPath, mode: u32) -> Result<(), String> {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path.to_local(), std::fs::Permissions::from_mode(mode))
            .map_err(|e| e.to_string())
    }
}

/// Fixtures mapped from container paths to a bind mount's host folder.
struct MountFixtures {
    destination: String,
    source: PathBuf,
}

impl MountFixtures {
    fn host(&self, path: &EnvPath) -> Result<EnvPath, String> {
        let text = std::str::from_utf8(path.as_bytes()).map_err(|e| e.to_string())?;
        let rest = text
            .strip_prefix(&self.destination)
            .ok_or("outside the mount")?;
        EnvPath::from_local(&self.source.join(rest.trim_start_matches('/')))
            .map_err(|e| e.to_string())
    }
}

impl FixtureWriter for MountFixtures {
    fn write_file(&self, path: &EnvPath, data: &[u8]) -> Result<(), String> {
        LocalFixtures.write_file(&self.host(path)?, data)
    }

    fn symlink(&self, link: &EnvPath, target: &[u8]) -> Result<(), String> {
        // Relative targets resolve the same in the container and on the host.
        LocalFixtures.symlink(&self.host(link)?, target)
    }

    fn hard_link(&self, existing: &EnvPath, link: &EnvPath) -> Result<(), String> {
        LocalFixtures.hard_link(&self.host(existing)?, &self.host(link)?)
    }

    fn set_mode(&self, path: &EnvPath, mode: u32) -> Result<(), String> {
        LocalFixtures.set_mode(&self.host(path)?, mode)
    }
}

/// Fixtures written inside a container with `podman exec`.
struct ExecFixtures {
    container: String,
}

impl ExecFixtures {
    fn exec(&self, script: &str, args: &[&str], input: Option<&[u8]>) -> Result<(), String> {
        use std::io::Write;
        let mut child = Command::new("podman")
            .args([
                "exec",
                "-i",
                "--",
                &self.container,
                "sh",
                "-c",
                script,
                "sh",
            ])
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| e.to_string())?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(input.unwrap_or_default())
                .map_err(|e| e.to_string())?;
        }
        let out = child.wait_with_output().map_err(|e| e.to_string())?;
        if out.status.success() {
            Ok(())
        } else {
            Err(String::from_utf8_lossy(&out.stderr).into_owned())
        }
    }
}

fn utf8(path: &EnvPath) -> Result<&str, String> {
    std::str::from_utf8(path.as_bytes()).map_err(|e| e.to_string())
}

impl FixtureWriter for ExecFixtures {
    fn write_file(&self, path: &EnvPath, data: &[u8]) -> Result<(), String> {
        let script = r#"mkdir -p "$(dirname "$1")" && cat > "$1""#;
        self.exec(script, &[utf8(path)?], Some(data))
    }

    fn symlink(&self, link: &EnvPath, target: &[u8]) -> Result<(), String> {
        let target = std::str::from_utf8(target).map_err(|e| e.to_string())?;
        self.exec(r#"ln -s "$1" "$2""#, &[target, utf8(link)?], None)
    }

    fn hard_link(&self, existing: &EnvPath, link: &EnvPath) -> Result<(), String> {
        self.exec(r#"ln "$1" "$2""#, &[utf8(existing)?, utf8(link)?], None)
    }

    fn set_mode(&self, path: &EnvPath, mode: u32) -> Result<(), String> {
        self.exec(
            r#"chmod "$1" "$2""#,
            &[&format!("{mode:o}"), utf8(path)?],
            None,
        )
    }
}

// -------------------------------------------------------------------------------------------
// SSH.
// -------------------------------------------------------------------------------------------

/// An `sshd` of the test's own, and the files that reach it.
struct Server {
    dir: tempfile::TempDir,
    sshd: Child,
    config: PathBuf,
    control: PathBuf,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.sshd.kill();
        let _ = self.sshd.wait();
        let _ = std::fs::remove_dir_all(&self.control);
    }
}

impl Server {
    /// Starts `sshd`; `passphrase` protects the user's key, so that `ssh` asks for it.
    fn start(passphrase: Option<&str>) -> Result<Self, Box<dyn Error>> {
        Self::start_for_user(passphrase, None)
    }

    /// Starts `sshd` allowing `target_user` (or the current user when `None`) to sign in.
    fn start_for_user(
        passphrase: Option<&str>,
        target_user: Option<&str>,
    ) -> Result<Self, Box<dyn Error>> {
        let dir = tempfile::tempdir()?;
        let path = |name: &str| dir.path().join(name);
        run(Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-f"])
            .arg(path("host")))?;
        run(Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", passphrase.unwrap_or(""), "-f"])
            .arg(path("id")))?;
        std::fs::copy(path("id.pub"), path("authorized_keys"))?;
        let port = std::net::TcpListener::bind("127.0.0.1:0")?
            .local_addr()?
            .port();
        let current_user = run(Command::new("id").arg("-un"))?.trim().to_owned();
        let user = target_user.unwrap_or(&current_user);
        if target_user.is_some() {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755))?;
            std::fs::set_permissions(
                path("authorized_keys"),
                std::fs::Permissions::from_mode(0o644),
            )?;
        }
        // Locked accounts (password `!` in /etc/shadow, such as `ubuntu`) can only sign in
        // with public keys when PAM handles the account check.
        let use_pam = if target_user.is_some() { "yes" } else { "no" };
        std::fs::write(
            path("sshd_config"),
            format!(
                "Port {port}\nListenAddress 127.0.0.1\nHostKey {}\nAuthorizedKeysFile {}\n\
                 PidFile {}\nStrictModes no\nUsePAM {use_pam}\nPasswordAuthentication no\n\
                 KbdInteractiveAuthentication no\nPermitRootLogin prohibit-password\n\
                 Subsystem sftp internal-sftp\nLogLevel ERROR\n",
                path("host").display(),
                path("authorized_keys").display(),
                path("sshd.pid").display(),
            ),
        )?;
        let host_key = std::fs::read_to_string(path("host.pub"))?;
        std::fs::write(
            path("known_hosts"),
            format!("[127.0.0.1]:{port} {host_key}"),
        )?;
        std::fs::write(
            path("ssh_config"),
            format!(
                "Host guru-test\n  HostName 127.0.0.1\n  Port {port}\n  User {user}\n  \
                 IdentityFile {}\n  IdentitiesOnly yes\n  IdentityAgent none\n  \
                 UserKnownHostsFile {}\n  GlobalKnownHostsFile /dev/null\n",
                path("id").display(),
                path("known_hosts").display(),
            ),
        )?;
        let sshd = Command::new("/usr/sbin/sshd")
            .args(["-D", "-e", "-f"])
            .arg(path("sshd_config"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        // A short private directory for the control sockets.
        let control = PathBuf::from(format!("/tmp/guru-test-{}-{port}", std::process::id()));
        std::fs::create_dir_all(&control)?;
        std::fs::set_permissions(
            &control,
            std::os::unix::fs::PermissionsExt::from_mode(0o700),
        )?;
        let server = Self {
            config: path("ssh_config"),
            dir,
            sshd,
            control,
        };
        // Waits for the port to accept connections.
        for _ in 0..100 {
            if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
                return Ok(server);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Err("sshd did not start".into())
    }

    fn options(&self) -> SshOptions {
        let mut options = SshOptions::new(self.control.clone());
        options.config_file = Some(self.config.clone());
        options
    }

    fn host() -> Result<SshHost, Box<dyn Error>> {
        Ok(SshHost::new(None, "guru-test", None)?)
    }

    /// An empty directory for a test, on the server (which is this machine).
    fn workdir(&self, name: &str) -> Result<EnvPath, Box<dyn Error>> {
        let dir = self.dir.path().join(name);
        std::fs::create_dir_all(&dir)?;
        Ok(EnvPath::from_local(&dir.canonicalize()?)?)
    }
}

/// Records the states an environment reports.
fn recorder() -> (StatusSink, Arc<Mutex<Vec<EnvState>>>) {
    let states = Arc::new(Mutex::new(Vec::new()));
    let sink_states = Arc::clone(&states);
    let sink: StatusSink = Arc::new(move |state| {
        if let Ok(mut states) = sink_states.lock() {
            states.push(state);
        }
    });
    (sink, states)
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires sshd and ssh"]
async fn an_ssh_host_conforms() -> TestResult {
    let server = Server::start(None)?;
    let env = EnvHandle::new(Arc::new(SshEnv::new(Server::host()?, server.options())));
    let info = env.connect().await?;
    assert!(info.home.is_some(), "the home directory is known");
    conformance::check_files(&env, &server.workdir("files")?, &LocalFixtures).await?;
    conformance::check_writes(&env, &server.workdir("writes")?, &LocalFixtures).await?;
    conformance::check_processes(&env).await?;
    env.disconnect().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires sshd and ssh"]
async fn a_closed_ssh_connection_reconnects_on_the_next_operation() -> TestResult {
    let server = Server::start(None)?;
    let (sink, states) = recorder();
    let mut options = server.options();
    options.status = Some(sink);
    let env = EnvHandle::new(Arc::new(SshEnv::new(Server::host()?, options)));
    let dir = server.workdir("reconnect")?;
    env.stat(&dir).await?;
    env.disconnect().await;
    env.stat(&dir).await?;
    let states = states.lock().map_err(|e| e.to_string())?.clone();
    let names: Vec<&str> = states
        .iter()
        .map(|s| match s {
            EnvState::Connecting => "connecting",
            EnvState::Connected(_) => "connected",
            EnvState::Disconnected { .. } => "disconnected",
            EnvState::Failed { .. } => "failed",
        })
        .collect();
    assert_eq!(
        names,
        [
            "connecting",
            "connected",
            "disconnected",
            "connecting",
            "connected"
        ]
    );
    env.disconnect().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires sshd and ssh"]
async fn an_unknown_host_key_is_refused_with_how_to_check_it() -> TestResult {
    let server = Server::start(None)?;
    std::fs::write(server.dir.path().join("known_hosts"), "")?;
    let env = EnvHandle::new(Arc::new(SshEnv::new(Server::host()?, server.options())));
    let error = env
        .connect()
        .await
        .err()
        .ok_or("connected to an unknown host")?;
    assert_eq!(error.kind(), EnvErrorKind::Disconnected);
    assert!(error.to_string().contains("ssh"), "{error}");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires sshd and ssh"]
async fn a_key_passphrase_is_asked_through_the_askpass_helper() -> TestResult {
    let server = Server::start(Some("open sesame"))?;
    let (events_tx, mut events) = tokio::sync::mpsc::channel(8);
    let cancel = tokio_util::sync::CancellationToken::new();
    let socket = server.control.join("askpass.sock");
    let (askpass, _task) = AskpassServer::start(
        socket,
        PathBuf::from(env!("CARGO_BIN_EXE_guru")),
        events_tx,
        cancel.clone(),
    )?;
    let answering = askpass.clone();
    // The answering side holds a sender of the events itself, so it is told when to stop.
    let (stop, mut stopped) = tokio::sync::oneshot::channel::<()>();
    let asked = tokio::spawn(async move {
        let mut prompts = Vec::new();
        loop {
            let event = tokio::select! {
                _ = &mut stopped => break,
                event = events.recv() => event,
            };
            let event = match event {
                Some(ServiceMessage::Remote(event)) => event,
                Some(_) => continue,
                None => break,
            };
            if let RemoteEvent::Askpass(prompt) = *event {
                prompts.push((prompt.env.to_string(), prompt.text.clone()));
                let answer = zeroize::Zeroizing::new("open sesame".to_owned());
                answering.answer(prompt.id, Some(Secret::new(answer)));
            }
        }
        prompts
    });
    let mut options = server.options();
    options.askpass = Some(Arc::new(askpass));
    let env = EnvHandle::new(Arc::new(SshEnv::new(Server::host()?, options)));
    env.connect().await?;
    env.disconnect().await;
    cancel.cancel();
    drop(env);
    let _ = stop.send(());
    let prompts = tokio::time::timeout(Duration::from_secs(10), asked).await??;
    let (env_name, text) = prompts.first().ok_or("no prompt was relayed")?;
    assert_eq!(env_name, "ssh://guru-test");
    assert!(text.contains("passphrase"), "{text}");
    Ok(())
}

// -------------------------------------------------------------------------------------------
// Containers.
// -------------------------------------------------------------------------------------------

/// A container run with Podman, removed when dropped.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires sshd and ssh"]
async fn a_connection_lost_while_a_file_is_read_is_reported() -> TestResult {
    // Review M7 H-5: the read failed, but the connection was not marked lost.
    use futures::StreamExt;
    let server = Server::start(None)?;
    let (sink, states) = recorder();
    let mut options = server.options();
    options.status = Some(sink);
    let env = EnvHandle::new(Arc::new(SshEnv::new(Server::host()?, options)));
    let dir = server.workdir("lost")?;
    let file = dir.join(b"big")?;
    std::fs::write(file.to_local(), vec![b'x'; 64 << 20])?;
    let mut stream = env.read_stream(&file).await?;
    let first = stream.next().await.ok_or("a first piece")??;
    assert!(!first.is_empty());
    // The master ends, as when the network goes away.
    let socket = std::fs::read_dir(&server.control)?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| {
            path.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("c-"))
        })
        .ok_or("the control socket")?;
    run(Command::new("ssh")
        .arg("-F")
        .arg(&server.config)
        .arg("-S")
        .arg(&socket)
        .args(["-O", "exit", "guru-test"]))?;
    let mut failed = false;
    while let Some(piece) = stream.next().await {
        if piece.is_err() {
            failed = true;
            break;
        }
    }
    assert!(failed, "the read fails");
    let lost = states
        .lock()
        .map_err(|e| e.to_string())?
        .iter()
        .any(|s| matches!(s, EnvState::Disconnected { .. }));
    assert!(lost, "the connection is reported lost");
    env.disconnect().await;
    Ok(())
}

/// Whether the process `pid` of this machine has ended (a zombie has).
fn ended(pid: u32) -> bool {
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Err(_) => true,
        Ok(stat) => stat
            .rsplit_once(") ")
            .is_some_and(|(_, rest)| rest.starts_with('Z')),
    }
}

/// A process that runs until it is killed.
fn sleeper() -> CommandSpec {
    CommandSpec::new("sleep")
        .arg("600")
        .stdout(StdioSpec::Piped)
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires sshd and ssh"]
async fn a_dropped_ssh_process_is_killed_on_the_host() -> TestResult {
    // Review M7 H-4: closing the channel left the program running.
    let server = Server::start(None)?;
    let env = EnvHandle::new(Arc::new(SshEnv::new(Server::host()?, server.options())));
    let child = env.spawn(&sleeper()).await?;
    let pid = child.id().ok_or("the wrapper reports the id")?;
    assert!(!ended(pid), "the program runs");
    drop(child);
    for _ in 0..100 {
        if ended(pid) {
            env.disconnect().await;
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Err(format!("the program {pid} still runs").into())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires sshd and ssh"]
async fn an_ssh_file_in_a_folder_the_user_cannot_write_is_backed_up_in_the_home() -> TestResult {
    // Review M7 H-4: the in-place write after a refused temporary file put its backup in the
    // same folder, which failed.
    if run(Command::new("id").arg("-u"))?.trim() == "0" {
        eprintln!("notice: skipped: root writes in any folder");
        return Ok(());
    }
    let server = Server::start(None)?;
    let env = EnvHandle::new(Arc::new(SshEnv::new(Server::host()?, server.options())));
    let dir = server.workdir("locked")?;
    let file = dir.join(b"notes.txt")?;
    std::fs::write(file.to_local(), "old\n")?;
    let mode = |m: u32| std::os::unix::fs::PermissionsExt::from_mode(m);
    std::fs::set_permissions(dir.to_local(), mode(0o555))?;
    let options = guru::env::WriteOptions {
        backup_dir: Some(dir.clone()),
    };
    let result = env
        .write_bytes(&file, bytes::Bytes::from_static(b"new\n"), &options)
        .await;
    std::fs::set_permissions(dir.to_local(), mode(0o755))?;
    let report = result?;
    assert_eq!(report.method, guru::env::WriteMethod::InPlace);
    assert_eq!(std::fs::read_to_string(file.to_local())?, "new\n");
    env.disconnect().await;
    Ok(())
}

/// An unprivileged user from `/etc/passwd`.
struct UnprivilegedUser {
    name: String,
    gid: u32,
}

/// Finds an unprivileged user in `/etc/passwd`.
fn unprivileged_user() -> Result<Option<UnprivilegedUser>, Box<dyn Error>> {
    let passwd = std::fs::read_to_string("/etc/passwd")?;
    for line in passwd.lines() {
        let mut fields = line.split(':');
        let (Some(name), Some(_), Some(uid), Some(gid)) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        if let (Ok(uid), Ok(gid)) = (uid.parse::<u32>(), gid.parse::<u32>())
            && (1000..65000).contains(&uid)
        {
            return Ok(Some(UnprivilegedUser {
                name: name.to_owned(),
                gid,
            }));
        }
    }
    Ok(None)
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires sshd, ssh, root, and an unprivileged account"]
async fn saving_another_users_ssh_file_keeps_its_owner_and_group() -> TestResult {
    use std::os::unix::fs::MetadataExt;
    if run(Command::new("id").arg("-u"))?.trim() != "0" {
        eprintln!("notice: skipped: requires root");
        return Ok(());
    }
    let Some(UnprivilegedUser { name, gid }) = unprivileged_user()? else {
        eprintln!("notice: skipped: no unprivileged account in /etc/passwd");
        return Ok(());
    };
    let server = Server::start_for_user(None, Some(&name))?;
    let env = EnvHandle::new(Arc::new(SshEnv::new(Server::host()?, server.options())));
    let dir = server.workdir("shared")?;
    let dir_local = dir.to_local();
    let mode = |m: u32| std::os::unix::fs::PermissionsExt::from_mode(m);
    std::os::unix::fs::chown(&dir_local, Some(0), Some(gid))?;
    std::fs::set_permissions(&dir_local, mode(0o775))?;
    let file = dir.join(b"f.txt")?;
    let file_local = file.to_local();
    std::fs::write(&file_local, "shared\n")?;
    std::os::unix::fs::chown(&file_local, Some(0), Some(gid))?;
    std::fs::set_permissions(&file_local, mode(0o664))?;
    let before = std::fs::metadata(&file_local)?;

    let options = guru::env::WriteOptions {
        backup_dir: Some(dir.clone()),
    };
    let report = env
        .write_bytes(&file, bytes::Bytes::from_static(b"edited\n"), &options)
        .await?;
    let after = std::fs::metadata(&file_local)?;
    assert_eq!(report.method, guru::env::WriteMethod::InPlace);
    assert_eq!(std::fs::read_to_string(&file_local)?, "edited\n");
    assert_eq!(after.uid(), 0);
    assert_eq!(after.gid(), gid);
    assert_eq!(after.mode() & 0o7777, 0o664);
    assert_eq!(after.ino(), before.ino());
    env.disconnect().await;
    Ok(())
}

struct Container {
    name: String,
    mount: tempfile::TempDir,
}

impl Drop for Container {
    fn drop(&mut self) {
        let _ = Command::new("podman")
            .args(["rm", "-f", "-t", "0", "--", &self.name])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

impl Container {
    /// Runs `image` with `command`, and a host folder mounted at `/work`.
    fn run(image: &str, command: &[&str]) -> Result<Self, Box<dyn Error>> {
        Self::run_with(image, &[], command)
    }

    /// Runs `image` with `command`, a host folder mounted at `/work`, and `options` for
    /// `podman run`.
    fn run_with(image: &str, options: &[String], command: &[&str]) -> Result<Self, Box<dyn Error>> {
        let mount = tempfile::tempdir()?;
        let name = format!(
            "guru-test-{}-{}",
            std::process::id(),
            mount
                .path()
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("x")
                .trim_start_matches('.')
                .replace(|c: char| !c.is_ascii_alphanumeric(), "")
        );
        let source = mount.path().canonicalize()?;
        run(Command::new("podman")
            .args(["run", "-d", "--rm", "--name", &name, "-v"])
            .arg(format!("{}:/work:z", source.display()))
            .args(options)
            .arg(image)
            .args(command)
            .stdout(Stdio::null()))?;
        Ok(Self { name, mount })
    }

    fn env(&self) -> Result<EnvHandle, Box<dyn Error>> {
        let name = ContainerName::new(&self.name)?;
        Ok(EnvHandle::new(Arc::new(ContainerEnv::new(
            name,
            ContainerOptions::default(),
        ))))
    }

    fn source(&self) -> Result<PathBuf, Box<dyn Error>> {
        Ok(self.mount.path().canonicalize()?)
    }
}

fn container_path(text: &str) -> Result<EnvPath, Box<dyn Error>> {
    Ok(EnvPath::new(text)?)
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires podman"]
async fn an_alpine_container_conforms_inside_and_in_its_bind_mount() -> TestResult {
    let container = Container::run("docker.io/library/alpine:3.20", &["sleep", "600"])?;
    let env = container.env()?;
    env.connect().await?;
    // Outside the mount: BusyBox tools inside the container.
    let inside = ExecFixtures {
        container: container.name.clone(),
    };
    let files = container_path("/tmp/files")?;
    inside.write_file(&files.join(b"keep")?, b"")?;
    env.remove(&files.join(b"keep")?, guru::env::RemoveKind::File)
        .await?;
    conformance::check_files(&env, &files, &inside).await?;
    let writes = container_path("/tmp/writes")?;
    inside.write_file(&writes.join(b"keep")?, b"")?;
    env.remove(&writes.join(b"keep")?, guru::env::RemoveKind::File)
        .await?;
    conformance::check_writes(&env, &writes, &inside).await?;
    conformance::check_processes(&env).await?;
    // In the mount: host paths.
    let mounted = MountFixtures {
        destination: "/work".to_owned(),
        source: container.source()?,
    };
    std::fs::create_dir_all(container.source()?.join("files"))?;
    std::fs::create_dir_all(container.source()?.join("writes"))?;
    conformance::check_files(&env, &container_path("/work/files")?, &mounted).await?;
    conformance::check_writes(&env, &container_path("/work/writes")?, &mounted).await?;
    // The mount is verified, so its files are read through the host, which tells their
    // modification times; the container's own files have none (review M7 H-1).
    std::fs::write(container.source()?.join("dated"), "x")?;
    let dated = env.stat(&container_path("/work/dated")?).await?;
    assert!(dated.modified.is_some(), "the host path is used");
    inside.write_file(&container_path("/tmp/undated")?, b"x")?;
    let undated = env.stat(&container_path("/tmp/undated")?).await?;
    assert!(undated.modified.is_none());
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires podman"]
async fn a_single_file_bind_mount_is_read_and_written_in_the_container() -> TestResult {
    // Review M7 H-1: a mount of one file failed with "Is a directory".
    let file = tempfile::NamedTempFile::new()?;
    std::fs::write(file.path(), "settings\n")?;
    let mount = format!(
        "{}:/app/settings.toml:z",
        file.path().canonicalize()?.display()
    );
    let container = Container::run_with(
        "docker.io/library/alpine:3.20",
        &["-v".to_owned(), mount],
        &["sleep", "600"],
    )?;
    let env = container.env()?;
    let path = container_path("/app/settings.toml")?;
    assert_eq!(env.read_to_end(&path, 1 << 20).await?, b"settings\n");
    // A mount point cannot be renamed over: it is written in place, after a backup.
    let options = guru::env::WriteOptions {
        backup_dir: Some(container_path("/tmp")?),
    };
    env.write_bytes(&path, bytes::Bytes::from_static(b"changed\n"), &options)
        .await?;
    assert_eq!(std::fs::read_to_string(file.path())?, "changed\n");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires podman"]
async fn a_new_file_in_a_bind_mount_belongs_to_the_container_user() -> TestResult {
    // Review M7 H-1: a container user other than guru's own (a rootless engine's subordinate
    // id, or another user) found new files owned by guru's user.
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let container = Container::run_with(
        "docker.io/library/alpine:3.20",
        &["--user".to_owned(), "1234:1234".to_owned()],
        &["sleep", "600"],
    )?;
    std::fs::set_permissions(container.source()?, std::fs::Permissions::from_mode(0o777))?;
    let env = container.env()?;
    let path = container_path("/work/new.txt")?;
    env.write_bytes(
        &path,
        bytes::Bytes::from_static(b"new\n"),
        &guru::env::WriteOptions::default(),
    )
    .await?;
    let host = container.source()?.join("new.txt");
    assert_eq!(std::fs::read_to_string(&host)?, "new\n");
    let own: u32 = run(Command::new("id").arg("-u"))?.trim().parse()?;
    assert_ne!(
        std::fs::metadata(&host)?.uid(),
        own,
        "the container wrote it"
    );
    // Made in the container, it is the container user's to change.
    env.write_bytes(
        &path,
        bytes::Bytes::from_static(b"again\n"),
        &guru::env::WriteOptions::default(),
    )
    .await?;
    assert_eq!(std::fs::read_to_string(&host)?, "again\n");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires podman"]
async fn a_container_without_a_shell_changes_files_in_its_bind_mount() -> TestResult {
    // Review M7 H-1: making, renaming, and removing files, and canonical names, needed a
    // shell even in the mount.
    use guru::env::RemoveKind;
    let container = Container::run_with(
        "registry.k8s.io/pause:3.9",
        &["--user".to_owned(), "0:0".to_owned()],
        &[],
    )?;
    let env = container.env()?;
    let source = container.source()?;
    env.create_dir(&container_path("/work/d")?).await?;
    assert!(source.join("d").is_dir());
    std::fs::write(source.join("d/a"), "x")?;
    env.rename(&container_path("/work/d/a")?, &container_path("/work/b")?)
        .await?;
    assert!(source.join("b").is_file());
    assert_eq!(
        env.canonicalize(&container_path("/work//b")?).await?,
        container_path("/work/b")?
    );
    env.remove(&container_path("/work/b")?, RemoveKind::File)
        .await?;
    std::fs::create_dir_all(source.join("d/e/f"))?;
    env.remove(&container_path("/work/d")?, RemoveKind::Tree)
        .await?;
    assert_eq!(std::fs::read_dir(&source)?.count(), 0);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires podman"]
async fn links_in_a_bind_mount_never_reach_host_files_outside_it() -> TestResult {
    let container = Container::run("docker.io/library/alpine:3.20", &["sleep", "600"])?;
    let outside = tempfile::tempdir()?;
    let secret = outside.path().canonicalize()?.join("secret");
    std::fs::write(&secret, "host secret\n")?;
    let source = container.source()?;
    std::os::unix::fs::symlink(&secret, source.join("link"))?;
    std::fs::create_dir(source.join("dir"))?;
    std::os::unix::fs::symlink(
        outside.path().canonicalize()?,
        source.join("dir").join("up"),
    )?;
    let env = container.env()?;
    // The link resolves inside the container, where the host's file is not.
    let read = env
        .read_to_end(&container_path("/work/link")?, 1 << 20)
        .await;
    assert_eq!(read.err().map(|e| e.kind()), Some(EnvErrorKind::NotFound));
    let through_dir = env
        .read_to_end(&container_path("/work/dir/up/secret")?, 1 << 20)
        .await;
    assert!(through_dir.is_err(), "read through a linked directory");
    let _ = env
        .write_bytes(
            &container_path("/work/link")?,
            bytes::Bytes::from_static(b"changed\n"),
            &guru::env::WriteOptions::default(),
        )
        .await;
    assert_eq!(std::fs::read_to_string(&secret)?, "host secret\n");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires podman"]
async fn a_container_without_a_shell_serves_its_bind_mount_only() -> TestResult {
    let container = Container::run("registry.k8s.io/pause:3.9", &[])?;
    std::fs::write(container.source()?.join("a.txt"), "mounted\n")?;
    let env = container.env()?;
    let read = env
        .read_to_end(&container_path("/work/a.txt")?, 1 << 20)
        .await?;
    assert_eq!(read, b"mounted\n");
    let error = env
        .read_to_end(&container_path("/etc/hostname")?, 1 << 20)
        .await
        .err()
        .ok_or("read a file outside the mount without a shell")?;
    assert!(error.to_string().contains("no shell"), "{error}");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires podman"]
async fn a_dropped_container_process_is_killed_in_the_container() -> TestResult {
    // Review M7 H-4: killing the engine's `exec` left the program running.
    let container = Container::run("docker.io/library/alpine:3.20", &["sleep", "600"])?;
    let env = container.env()?;
    let child = env.spawn(&sleeper()).await?;
    let pid = child.id().ok_or("the wrapper reports the id")?;
    let alive = || {
        Command::new("podman")
            .args([
                "exec",
                "--",
                &container.name,
                "kill",
                "-0",
                &pid.to_string(),
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    };
    assert!(alive(), "the program runs");
    drop(child);
    for _ in 0..100 {
        if !alive() {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Err(format!("the program {pid} still runs in the container").into())
}

/// Removes the container `devcontainer up` made.
struct Removed(String);

impl Drop for Removed {
    fn drop(&mut self) {
        let _ = Command::new("podman")
            .args(["rm", "-f", "-t", "0", "--", &self.0])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires podman and the Dev Containers CLI"]
async fn container_up_starts_a_devcontainer_and_reports_its_workspace() -> TestResult {
    use guru::app::registry::EnvRegistry;
    use guru::app::remote::{self, RemoteSettings};
    use guru::core::remote::RemoteCommand;
    use guru::env::{EnvResolver, LocalEnv};

    let workspace = tempfile::tempdir()?;
    let config_dir = workspace.path().join(".devcontainer");
    std::fs::create_dir(&config_dir)?;
    std::fs::write(
        config_dir.join("devcontainer.json"),
        r#"{ "image": "docker.io/library/alpine:3.20", "overrideCommand": true }"#,
    )?;
    let control = tempfile::tempdir()?;
    let settings = RemoteSettings {
        ssh: SshOptions::new(control.path().to_path_buf()),
        container: ContainerOptions::default(),
        devcontainer: PathBuf::from("devcontainer"),
        idle_disconnect: None,
        ssh_config: None,
    };
    let statuses = tokio::sync::mpsc::unbounded_channel();
    let registry = EnvRegistry::new(EnvHandle::new(Arc::new(LocalEnv::new())))
        .with_factory(remote::factory(&settings, statuses.0.clone()));
    let (events_tx, mut events) = tokio::sync::mpsc::channel(256);
    let cancel = tokio_util::sync::CancellationToken::new();
    let (service, _task) = remote::start(
        settings,
        registry.clone(),
        None,
        statuses,
        events_tx,
        cancel.clone(),
    );
    service
        .send(RemoteCommand::ContainerUp {
            workspace: EnvPath::from_local(&workspace.path().canonicalize()?)?,
            config: None,
        })
        .map_err(|_| "the remote service is busy")?;
    let mut log = 0;
    let up = loop {
        let event = tokio::time::timeout(Duration::from_secs(900), events.recv())
            .await?
            .ok_or("the remote service stopped")?;
        if let ServiceMessage::Remote(event) = event {
            match *event {
                RemoteEvent::ContainerUpLog(_) => log += 1,
                RemoteEvent::ContainerUpDone(result) => break result?,
                _ => {}
            }
        }
    };
    let _removed = Removed(up.container.clone());
    assert!(log > 0, "the CLI's log was passed on");
    let folder = up.workspace.clone().ok_or("no workspace folder")?;
    let env = registry
        .resolve(EnvId::Container(ContainerName::new(&up.container)?))
        .ok_or("no environment for the container")?;
    let stat = env.stat(&EnvPath::new(folder.as_str())?).await?;
    assert_eq!(stat.kind, guru::env::FileKind::Directory);
    cancel.cancel();
    Ok(())
}
