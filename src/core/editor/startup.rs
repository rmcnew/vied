//! What the editor shows first (`vied [options] [file ...]`): the files of the command line in
//! their order, arranged in windows or tab pages (`-o`, `-O`, `-p`), compared (`-d`), and the
//! `+{command}` arguments run on the first.
//!
//! A remote name in an environment's home or default directory (`ssh://host/~/file`,
//! `ssh://host`, `container://name`) has no location until the environment has connected and
//! told its directories. Startup then waits for the connection, holding typed keys as while a
//! file is read, so that every name keeps its place: the windows, tab pages, and diff show the
//! files in the order given, and the commands run on the first (review M7 H-3). A name whose
//! environment cannot connect is left out, with the error the connection gave. `CTRL-C` stops
//! the wait, leaving out the names still waiting.

use super::Editor;
use super::remote::Unlocated;
use super::windows::Arrangement;
use crate::core::event::Effect;
use crate::core::location::{EnvId, Location, RemoteName};

/// A file named on the command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartupFile {
    /// A file whose location is known: a local file, or an absolute remote name.
    Located(Location),
    /// A remote name in its environment's home or default directory, located once the
    /// environment has connected.
    Remote(RemoteName),
}

impl From<Location> for StartupFile {
    fn from(location: Location) -> Self {
        Self::Located(location)
    }
}

/// What the editor shows first: the files of the command line, how to arrange them, and the
/// `+{command}` arguments.
///
/// # Examples
///
/// ```
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use std::sync::Arc;
/// use vied::core::clock::ManualClock;
/// use vied::core::editor::{Arrangement, Editor, EditorConfig, Startup, StartupFile};
/// use vied::core::event::Effect;
/// use vied::core::location::{EnvPath, Location, RemoteName};
///
/// let mut editor = Editor::new(EditorConfig::default(), Arc::new(ManualClock::default()));
/// let remote = RemoteName::parse("ssh://build/~/notes.md")?.ok_or("a remote name")?;
/// let startup = Startup {
///     files: vec![
///         StartupFile::Located(Location::local(EnvPath::new("/src/a.txt")?)),
///         StartupFile::Remote(remote),
///     ],
///     arrangement: Some((Arrangement::SideBySide, None)),
///     diff: true,
///     commands: vec!["42".to_string()],
/// };
/// // The home directory of `build` is not known yet: startup waits for the connection.
/// let effects = editor.start(startup);
/// assert!(effects.iter().any(|e| matches!(e, Effect::Remote(_))));
/// assert!(!effects.iter().any(|e| matches!(e, Effect::LoadFile { .. })));
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Startup {
    /// The files, in the order of the command line.
    pub files: Vec<StartupFile>,
    /// How to show them (`-o[N]`, `-O[N]`, `-p[N]`), with the count given, if any.
    pub arrangement: Option<(Arrangement, Option<usize>)>,
    /// Start in diff mode (`-d`).
    pub diff: bool,
    /// The ex commands of the `+{command}` arguments, in order.
    pub commands: Vec<String>,
}

impl Editor {
    /// Opens the files of the command line, shows them as `startup` says, and runs its
    /// commands, as [`Editor::open`], [`Editor::arrange`], [`Editor::diff_windows_of_tab`],
    /// and [`Editor::run_startup_commands`] do one after another; returns the effects to carry
    /// out. If a remote name needs its environment's home or default directory, all of it
    /// waits until that environment has connected or failed to.
    ///
    /// # Panics
    ///
    /// In debug and test builds, panics if a command leaves the cursor off a character of its
    /// buffer (contract violation).
    pub fn start(&mut self, startup: Startup) -> Vec<Effect> {
        let mut waiting: Vec<EnvId> = Vec::new();
        for file in &startup.files {
            if let StartupFile::Remote(name) = file
                && let Err(Unlocated::Connect(env)) = self.locate_remote(name)
                && !waiting.contains(&env)
            {
                waiting.push(env);
            }
        }
        if waiting.is_empty() {
            let mut effects = std::mem::take(&mut self.effects);
            effects.extend(self.start_now(startup));
            return effects;
        }
        self.wait_to_start(startup, waiting);
        std::mem::take(&mut self.effects)
    }

    /// Opens and shows the files of `startup` whose locations are known now, leaving out
    /// those still waiting for their environment, and runs its commands.
    pub(super) fn start_now(&mut self, startup: Startup) -> Vec<Effect> {
        let Startup {
            files,
            arrangement,
            diff,
            commands,
        } = startup;
        let mut locations = Vec::with_capacity(files.len());
        for file in files {
            match file {
                StartupFile::Located(location) => locations.push(location),
                StartupFile::Remote(name) => match self.locate_remote(&name) {
                    Ok(location) => locations.push(location),
                    Err(Unlocated::Message(message)) => self.error(message),
                    // Its environment failed to connect, which was reported, or the wait was
                    // interrupted.
                    Err(Unlocated::Connect(_)) => {}
                },
            }
        }
        let mut effects = self.open(locations);
        if let Some((arrangement, count)) = arrangement {
            effects.extend(self.arrange(arrangement, count));
        }
        if diff {
            effects.extend(self.diff_windows_of_tab());
        }
        effects.extend(self.run_startup_commands(commands));
        effects
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::super::tests::{classify, files_config, keys};
    use super::*;
    use crate::core::buffer::FileMetadata;
    use crate::core::clock::ManualClock;
    use crate::core::event::{Event, LoadedFile, ServiceMessage};
    use crate::core::location::EnvPath;
    use crate::core::remote::{EnvInfo, EnvState, RemoteCommand, RemoteEvent};
    use crate::core::text::Text;

    fn path(text: &str) -> EnvPath {
        EnvPath::new(text).expect("an absolute path")
    }

    fn cursor(editor: &Editor) -> (usize, usize) {
        let cursor = editor.window().cursor();
        (cursor.line.get(), cursor.col.get())
    }

    fn local(text: &str) -> StartupFile {
        StartupFile::Located(Location::local(path(text)))
    }

    fn remote(text: &str) -> StartupFile {
        StartupFile::Remote(
            RemoteName::parse(text)
                .expect("a valid name")
                .expect("a remote name"),
        )
    }

    fn host() -> EnvId {
        "ssh://build".parse().expect("an ssh id")
    }

    fn status(editor: &mut Editor, env: &EnvId, state: EnvState) -> Vec<Effect> {
        editor.handle(Event::Service(ServiceMessage::Remote(Box::new(
            RemoteEvent::Status {
                env: env.clone(),
                state,
            },
        ))))
    }

    fn connected(editor: &mut Editor, env: &EnvId) -> Vec<Effect> {
        let info = EnvInfo {
            home: Some(path("/home/b")),
            workdir: Some(path("/srv")),
        };
        status(editor, env, EnvState::Connected(info))
    }

    /// Reads the files `effects` ask for, each holding `one` to `five` and its name, and the
    /// files those reads lead to.
    fn read(editor: &mut Editor, effects: Vec<Effect>) -> Vec<Location> {
        let mut read = Vec::new();
        let mut pending = effects;
        while !pending.is_empty() {
            let mut next = Vec::new();
            for effect in pending {
                let Effect::LoadFile {
                    buffer, location, ..
                } = effect
                else {
                    continue;
                };
                classify(editor, buffer);
                let text = format!("one\ntwo\nthree\nfour\n{location}");
                next.extend(editor.handle(Event::Service(ServiceMessage::FileLoaded {
                    buffer,
                    result: Ok(LoadedFile {
                        text: Text::from(text.as_str()),
                        metadata: FileMetadata {
                            end_of_line: true,
                            ..FileMetadata::default()
                        },
                        bytes: 0,
                    }),
                })));
                read.push(location);
            }
            pending = next;
        }
        read
    }

    fn connects(effects: &[Effect]) -> Vec<EnvId> {
        effects
            .iter()
            .filter_map(|e| match e {
                Effect::Remote(command) => match &**command {
                    RemoteCommand::Connect(env) => Some(env.clone()),
                    _ => None,
                },
                _ => None,
            })
            .collect()
    }

    fn window_names(editor: &Editor) -> Vec<String> {
        editor
            .screen_windows()
            .iter()
            .map(|w| {
                editor
                    .buffer(w.window.buffer())
                    .and_then(|b| b.location())
                    .map_or_else(|| "[No Name]".to_owned(), ToString::to_string)
            })
            .collect()
    }

    fn editor() -> Editor {
        Editor::new(files_config(), Arc::new(ManualClock::default()))
    }

    #[test]
    fn a_command_argument_runs_on_a_remote_file_in_the_home_once_it_is_read() {
        // `vied +3 ssh://build/~/main.rs` ran `+3` on the empty buffer before connecting.
        let mut editor = editor();
        let effects = editor.start(Startup {
            files: vec![remote("ssh://build/~/main.rs")],
            commands: vec!["3".into()],
            ..Startup::default()
        });
        assert_eq!(connects(&effects), [host()]);
        assert!(read(&mut editor, effects).is_empty());
        let effects = connected(&mut editor, &host());
        let read = read(&mut editor, effects);
        assert_eq!(
            read,
            [Location::new(host(), path("/home/b/main.rs"))],
            "the file is read once the home is known"
        );
        assert_eq!(cursor(&editor), (2, 0));
    }

    #[test]
    fn diff_mode_compares_a_local_file_with_a_remote_one_in_the_home() {
        // `vied -d a.txt ssh://build/~/b.txt` compared `a.txt` with an empty buffer.
        let mut editor = editor();
        let effects = editor.start(Startup {
            files: vec![local("/test/a.txt"), remote("ssh://build/~/b.txt")],
            arrangement: Some((Arrangement::SideBySide, None)),
            diff: true,
            commands: Vec::new(),
        });
        let _ = read(&mut editor, effects);
        assert_eq!(window_names(&editor), ["[No Name]"], "nothing is shown yet");
        let effects = connected(&mut editor, &host());
        let _ = read(&mut editor, effects);
        assert_eq!(
            window_names(&editor),
            ["/test/a.txt", "ssh://build/home/b/b.txt"]
        );
        let windows = editor.screen_windows();
        assert!(windows.iter().all(|w| editor.in_diff(w.window.buffer())));
    }

    #[test]
    fn windows_and_tab_pages_keep_the_order_of_the_command_line() {
        let mut editor = editor();
        let container: EnvId = "container://dev".parse().expect("a container id");
        let effects = editor.start(Startup {
            files: vec![
                remote("container://dev"),
                local("/test/a.txt"),
                remote("ssh://build/~/b.txt"),
            ],
            arrangement: Some((Arrangement::Stacked, None)),
            ..Startup::default()
        });
        assert_eq!(connects(&effects), [container.clone(), host()]);
        // One environment is not enough.
        let effects = connected(&mut editor, &host());
        assert!(read(&mut editor, effects).is_empty());
        let effects = connected(&mut editor, &container);
        let _ = read(&mut editor, effects);
        assert_eq!(
            window_names(&editor),
            [
                "container://dev/srv",
                "/test/a.txt",
                "ssh://build/home/b/b.txt"
            ]
        );
    }

    #[test]
    fn a_name_whose_environment_fails_is_left_out() {
        let mut editor = editor();
        let effects = editor.start(Startup {
            files: vec![remote("ssh://build/~/b.txt"), local("/test/a.txt")],
            commands: vec!["2".into()],
            ..Startup::default()
        });
        let _ = read(&mut editor, effects);
        let effects = status(
            &mut editor,
            &host(),
            EnvState::Failed {
                message: "Permission denied".into(),
            },
        );
        let read = read(&mut editor, effects);
        assert_eq!(read, [Location::local(path("/test/a.txt"))]);
        assert_eq!(cursor(&editor), (1, 0));
        assert!(
            editor
                .message()
                .is_some_and(|m| m.text().contains("cannot connect to ssh://build")),
            "{:?}",
            editor.message()
        );
    }

    #[test]
    fn keys_typed_while_startup_waits_are_held_and_ctrl_c_stops_the_wait() {
        let mut editor = editor();
        let effects = editor.start(Startup {
            files: vec![remote("ssh://build/~/b.txt"), local("/test/a.txt")],
            ..Startup::default()
        });
        let _ = read(&mut editor, effects);
        let _ = keys(&mut editor, "ix<Esc>");
        assert_eq!(
            editor.current_buffer().map(|b| b.text().contents()),
            Some(String::new()),
            "the keys wait"
        );
        let effects = keys(&mut editor, "<C-c>");
        assert!(editor.message().is_some_and(|m| m.text() == "Interrupted"));
        let read = read(&mut editor, effects);
        assert_eq!(read, [Location::local(path("/test/a.txt"))]);
        let _ = keys(&mut editor, "x");
        assert_eq!(
            editor
                .current_buffer()
                .map(|b| b.text().contents().starts_with("ne\n")),
            Some(true),
            "keys are taken again, and the ones typed before were dropped"
        );
        // The connection that comes later opens nothing.
        let effects = connected(&mut editor, &host());
        assert!(!effects.iter().any(|e| matches!(e, Effect::LoadFile { .. })));
        assert_eq!(window_names(&editor), ["/test/a.txt"]);
    }

    #[test]
    fn startup_does_not_wait_for_names_it_can_locate() {
        let mut editor = editor();
        let effects = editor.start(Startup {
            files: vec![remote("ssh://build/etc/hosts"), local("/test/a.txt")],
            commands: vec!["2".into()],
            ..Startup::default()
        });
        assert!(connects(&effects).is_empty());
        let read = read(&mut editor, effects);
        assert_eq!(read, [Location::new(host(), path("/etc/hosts"))]);
        assert_eq!(cursor(&editor), (1, 0));
    }

    #[test]
    fn commands_after_one_that_waits_for_a_connection_wait_too() {
        // `vied '+e ssh://build/~/x.txt' +3`: `+3` ran at once, on the empty buffer.
        let mut editor = editor();
        let effects = editor.start(Startup {
            commands: vec![
                "e ssh://build/~/x.txt".into(),
                "3".into(),
                "s/three/3/".into(),
            ],
            ..Startup::default()
        });
        assert_eq!(connects(&effects), [host()]);
        assert_eq!(cursor(&editor), (0, 0));
        let effects = connected(&mut editor, &host());
        let _ = read(&mut editor, effects);
        assert_eq!(cursor(&editor), (2, 0));
        assert_eq!(
            editor
                .current_buffer()
                .and_then(|b| b.text().contents().lines().nth(2).map(str::to_owned))
                .as_deref(),
            Some("3")
        );
    }

    #[test]
    fn commands_after_one_that_reads_a_file_wait_for_it() {
        // `vied a.txt '+e b.txt' +3`: as Vim reads `b.txt` before `+3`.
        let mut editor = editor();
        let effects = editor.start(Startup {
            files: vec![local("/test/a.txt")],
            commands: vec!["e /test/b.txt".into(), "3".into()],
            ..Startup::default()
        });
        let _ = read(&mut editor, effects);
        assert_eq!(
            editor
                .current_buffer()
                .and_then(|b| b.location())
                .map(ToString::to_string)
                .as_deref(),
            Some("/test/b.txt")
        );
        assert_eq!(cursor(&editor), (2, 0));
    }
}
