//! Git in the editor, with the Git service's answers scripted (plan M6.3, M6.4): no `git`
//! for an untrusted project, the status line and the tree's marks, change signs, `]h` and
//! `[h`, `:Git hunk preview`, `:Git hunk reset`, `:Git blame`, and `:Git diff`.

use std::sync::Arc;

use super::super::Editor;
use super::super::tests::{classify, files_config, keys, message_text};
use super::{GIT_BLAME_TIMER, GIT_SIGNS_TIMER};
use crate::core::buffer::{BufferId, BufferKind, Encoding, FileMetadata, LineEnding, SaveFormat};
use crate::core::clock::ManualClock;
use crate::core::diff::{self, DiffKey};
use crate::core::event::{Effect, Event, LoadedFile, ServiceMessage};
use crate::core::git::{
    Blame, Branch, Change, FileStatus, GitCommand, GitError, GitEvent, GitSettings, RepoStatus,
    Repository, StatusKind,
};
use crate::core::location::{EnvId, EnvPath, Location};
use crate::core::state::SavedState;
use crate::core::text::{LineIdx, Text};
use crate::core::theme::Group;
use crate::core::trust::{SavedTrust, TrustDecision};

const FILE: &str = "one\nTWO\nthree\nfour\n";
const INDEX: &str = "one\ntwo\nthree";

fn path(p: &str) -> EnvPath {
    EnvPath::new(p).expect("absolute path")
}

/// An editor and the Git commands it gave that the test has not looked at yet.
struct World {
    editor: Editor,
    git: Vec<GitCommand>,
    /// The index version the scripted service gives for `a.txt`.
    index: Option<&'static str>,
    /// What the scripted service gives instead of the index version.
    index_error: Option<GitError>,
    /// The path the scripted service says `git` knows the file by, if not the one asked for.
    git_path: Option<&'static str>,
    /// How the file was read.
    metadata: FileMetadata,
}

impl World {
    /// Opens `/test/a.txt` holding [`FILE`], in a project trusted or not.
    fn new(trusted: bool) -> Self {
        Self::with_settings(trusted, GitSettings::default())
    }

    fn with_settings(trusted: bool, git: GitSettings) -> Self {
        Self::build(
            trusted,
            git,
            FileMetadata {
                end_of_line: true,
                ..FileMetadata::default()
            },
        )
    }

    fn build(trusted: bool, git: GitSettings, metadata: FileMetadata) -> Self {
        let config = crate::core::editor::EditorConfig {
            git,
            ..files_config()
        };
        let mut world = Self {
            editor: Editor::new(config, Arc::new(ManualClock::default())),
            git: Vec::new(),
            index: Some(INDEX),
            index_error: None,
            git_path: None,
            metadata,
        };
        let trust = if trusted {
            vec![SavedTrust {
                env: "local".into(),
                root: "file:///test".into(),
                decision: TrustDecision::Trusted,
                config_hash: None,
                time: 1,
            }]
        } else {
            Vec::new()
        };
        let effects = world
            .editor
            .handle(Event::Service(ServiceMessage::StateLoaded {
                state: Box::new(SavedState {
                    trust,
                    ..SavedState::default()
                }),
                notice: None,
            }));
        world.settle(effects);
        let effects = world
            .editor
            .open(vec![Location::local(path("/test/a.txt"))]);
        world.settle(effects);
        world
    }

    /// Carries out effects: reads files, runs comparisons, fires the signs and blame timers,
    /// and keeps the Git commands.
    fn settle(&mut self, effects: Vec<Effect>) {
        let mut pending = effects;
        while !pending.is_empty() {
            let mut next = Vec::new();
            for effect in pending {
                match effect {
                    Effect::LoadFile { buffer, .. } => {
                        classify(&mut self.editor, buffer);
                        let text = FILE.strip_suffix('\n').unwrap_or(FILE);
                        next.extend(self.editor.handle(Event::Service(
                            ServiceMessage::FileLoaded {
                                buffer,
                                result: Ok(LoadedFile {
                                    text: Text::from(text),
                                    metadata: self.metadata,
                                    bytes: 0,
                                }),
                            },
                        )));
                    }
                    Effect::Diff(job) => {
                        let done = diff::run_job(&job);
                        next.extend(
                            self.editor
                                .handle(Event::Service(ServiceMessage::DiffDone(Box::new(done)))),
                        );
                    }
                    Effect::SetTimer { id, .. }
                        if id == GIT_SIGNS_TIMER || id == GIT_BLAME_TIMER =>
                    {
                        next.extend(self.editor.handle(Event::Timer(id)));
                    }
                    Effect::Git(command) => self.git.push(*command),
                    _ => {}
                }
            }
            pending = next;
        }
    }

    fn event(&mut self, event: GitEvent) {
        let effects = self
            .editor
            .handle(Event::Service(ServiceMessage::Git(Box::new(event))));
        self.settle(effects);
    }

    fn keys(&mut self, notation: &str) {
        let effects = keys(&mut self.editor, notation);
        self.settle(effects);
    }

    /// Takes the Git commands given so far.
    fn take(&mut self) -> Vec<GitCommand> {
        std::mem::take(&mut self.git)
    }

    /// Answers every command given so far as the service would, with `status`; requests
    /// for blame stay for the test to answer.
    fn answer(&mut self, status: &RepoStatus) {
        let mut kept = Vec::new();
        for command in self.take() {
            let event = match command {
                GitCommand::Discover { request, dir, .. } => GitEvent::Discovered {
                    request,
                    result: Ok(dir.as_bytes().starts_with(b"/test").then(|| path("/test"))),
                },
                GitCommand::Open { env, root } => {
                    let opened = GitEvent::Opened {
                        env: env.clone(),
                        root: root.clone(),
                        result: Ok(Repository {
                            root: root.clone(),
                            git_dir: Some(path("/test/.git")),
                            common_dir: Some(path("/test/.git")),
                        }),
                    };
                    self.event(opened);
                    GitEvent::Status {
                        env,
                        root,
                        result: Ok(status.clone()),
                    }
                }
                GitCommand::Status { env, root } => GitEvent::Status {
                    env,
                    root,
                    result: Ok(status.clone()),
                },
                GitCommand::IndexText {
                    buffer,
                    serial,
                    path,
                    ..
                } => GitEvent::IndexText {
                    buffer,
                    serial,
                    path: self.git_path.map_or(path, |p| p.as_bytes().to_vec()),
                    result: match &self.index_error {
                        Some(error) => Err(error.clone()),
                        None => Ok(self.index.map(Text::from)),
                    },
                },
                GitCommand::Blame { .. } => {
                    kept.push(command);
                    continue;
                }
                GitCommand::Close { .. } => continue,
            };
            self.event(event);
        }
        kept.append(&mut self.git);
        self.git = kept;
    }

    /// Answers until the editor asks for nothing more but blame.
    fn answer_all(&mut self, status: &RepoStatus) {
        for _ in 0..10 {
            if self
                .git
                .iter()
                .all(|c| matches!(c, GitCommand::Blame { .. }))
            {
                return;
            }
            self.answer(status);
        }
    }

    fn buffer(&self) -> BufferId {
        self.editor.window().buffer()
    }

    fn text(&self) -> String {
        self.editor
            .current_buffer()
            .map(|b| b.text().contents())
            .unwrap_or_default()
    }

    fn signs(&self) -> Vec<(usize, String)> {
        self.editor
            .signs(self.buffer(), LineIdx::ZERO, LineIdx::new(100))
            .into_iter()
            .map(|(line, sign)| (line.get(), sign))
            .collect()
    }
}

fn status(files: &[(&str, StatusKind)]) -> RepoStatus {
    RepoStatus {
        branch: Branch {
            oid: Some("0123456789abcdef".into()),
            head: Some("main".into()),
            upstream: Some("origin/main".into()),
            ahead: 1,
            behind: 0,
        },
        files: files
            .iter()
            .map(|(p, kind)| FileStatus {
                path: p.as_bytes().to_vec(),
                kind: kind.clone(),
                index_oid: None,
            })
            .collect(),
    }
}

fn modified() -> StatusKind {
    StatusKind::Changed {
        index: Change::Unmodified,
        worktree: Change::Modified,
    }
}

/// A trusted world whose repository is open, with signs for `a.txt`.
fn open_world() -> World {
    let mut world = World::new(true);
    world.answer_all(&status(&[("a.txt", modified())]));
    world
}

#[test]
fn an_untrusted_repository_runs_no_git() {
    let mut world = World::new(false);
    let commands = world.take();
    assert!(
        matches!(commands.as_slice(), [GitCommand::Discover { dir, .. }] if *dir == path("/test")),
        "{commands:?}"
    );
    world.git = commands;
    world.answer(&status(&[]));
    world.keys("x");
    world.keys(":w<CR>");
    let _ = world.editor.handle(Event::Terminal(
        crate::core::event::TerminalEvent::FocusGained,
    ));
    assert_eq!(
        world.take(),
        Vec::new(),
        "nothing runs for an untrusted project"
    );
    assert_eq!(
        world.editor.git_status_line(world.buffer()).as_deref(),
        Some("Git off: untrusted")
    );
    assert_eq!(world.signs(), Vec::new());
    world.keys(":Git blame<CR>");
    assert!(message_text(&world.editor).contains("until the project is trusted"));
}

#[test]
fn a_trusted_repository_shows_its_branch_signs_and_marks() {
    let mut world = World::new(true);
    let commands = world.take();
    assert!(matches!(commands.as_slice(), [GitCommand::Discover { .. }]));
    world.git = commands;
    world.answer(&status(&[("a.txt", modified())]));
    let commands = world.take();
    assert!(
        matches!(commands.as_slice(), [GitCommand::Open { root, .. }] if *root == path("/test")),
        "{commands:?}"
    );
    world.git = commands;
    world.answer_all(&status(&[("a.txt", modified()), ("src/b.rs", modified())]));
    assert_eq!(
        world.editor.git_status_line(world.buffer()).as_deref(),
        Some("main ↑1 M")
    );
    assert_eq!(world.signs(), vec![(1, "~".into()), (3, "+".into())]);
    assert_eq!(
        world.editor.git_sign_group(world.buffer(), LineIdx::new(3)),
        Some(Group::GitSignAdd)
    );
    assert_eq!(
        world.editor.git_mark(EnvId::Local, &path("/test/a.txt")),
        Some(('M', Group::GitSignChange))
    );
    assert_eq!(
        world.editor.git_mark(EnvId::Local, &path("/test/src")),
        Some(('•', Group::GitSignChange))
    );
    assert_eq!(world.editor.git_mark(EnvId::Local, &path("/test")), None);
}

#[test]
fn a_deletion_is_signed_on_the_line_above() {
    let mut world = World::new(true);
    world.index = Some("one\nTWO\ngone\nthree\nfour");
    world.answer_all(&status(&[("a.txt", modified())]));
    assert_eq!(world.signs(), vec![(1, "_".into())]);
    let mut world = World::new(true);
    world.index = Some("zero\none\nTWO\nthree\nfour");
    world.answer_all(&status(&[("a.txt", modified())]));
    assert_eq!(world.signs(), vec![(0, "‾".into())]);
}

#[test]
fn edits_update_the_signs_after_a_pause() {
    let mut world = open_world();
    world.keys("ggcwONE<Esc>");
    assert_eq!(
        world.signs(),
        vec![(0, "~".into()), (1, "~".into()), (3, "+".into())]
    );
    world.keys("u");
    assert_eq!(world.signs(), vec![(1, "~".into()), (3, "+".into())]);
}

#[test]
fn a_new_file_has_no_signs() {
    let mut world = World::new(true);
    world.index = None;
    world.answer_all(&status(&[("a.txt", StatusKind::Untracked)]));
    assert_eq!(world.signs(), Vec::new());
    assert_eq!(
        world.editor.git_status_line(world.buffer()).as_deref(),
        Some("main ↑1 ?")
    );
}

#[test]
fn bracket_h_moves_between_hunks() {
    let mut world = open_world();
    world.keys("gg]h");
    assert_eq!(world.editor.window().cursor().line.get(), 1);
    world.keys("]h");
    assert_eq!(world.editor.window().cursor().line.get(), 3);
    // There is no hunk after the last; the cursor stays.
    world.keys("]h");
    assert_eq!(world.editor.window().cursor().line.get(), 3);
    world.keys("2[h");
    assert_eq!(world.editor.window().cursor().line.get(), 1);
    world.keys("G2[h");
    assert_eq!(world.editor.window().cursor().line.get(), 1);
}

#[test]
fn hunk_preview_shows_the_index_and_buffer_lines() {
    let mut world = open_world();
    world.keys("2G:Git hunk preview<CR>");
    let popup = world.editor.popup().expect("a popup");
    assert_eq!(popup.lines, vec!["@@ -2,1 +2,1 @@", "-two", "+TWO"]);
    world.keys("<Esc>gg:Git hunk preview<CR>");
    assert!(message_text(&world.editor).contains("no hunk at the cursor"));
}

#[test]
fn hunk_reset_puts_back_the_index_lines_as_one_change() {
    let mut world = open_world();
    world.keys("2G:Git hunk reset<CR>");
    assert_eq!(world.text(), "one\ntwo\nthree\nfour");
    assert_eq!(world.signs(), vec![(3, "+".into())]);
    world.keys("4G\\hr");
    assert_eq!(world.text(), "one\ntwo\nthree");
    world.keys("u");
    assert_eq!(world.text(), "one\ntwo\nthree\nfour");
    world.keys("u");
    assert_eq!(world.text(), "one\nTWO\nthree\nfour");
}

#[test]
fn blame_sends_the_unsaved_text_and_shows_the_answer() {
    let mut world = open_world();
    world.keys("3Gccedited<Esc>:Git blame<CR>");
    let commands = world.take();
    let [
        GitCommand::Blame {
            request,
            path: file,
            line,
            contents,
            ..
        },
    ] = commands.as_slice()
    else {
        panic!("{commands:?}");
    };
    assert_eq!(file, b"a.txt");
    assert_eq!(*line, 3);
    assert_eq!(contents.contents(), "one\nTWO\nedited\nfour");
    world.event(GitEvent::Blame {
        request: *request,
        result: Ok(Blame::default()),
    });
    assert_eq!(message_text(&world.editor), "Not committed yet");
    world.keys(":Git blame<CR>");
    let request = match world.take().as_slice() {
        [GitCommand::Blame { request, .. }] => *request,
        other => panic!("{other:?}"),
    };
    world.event(GitEvent::Blame {
        request,
        result: Err(GitError::Failed {
            command: "blame".into(),
            message: "fatal: no such path".into(),
        }),
    });
    assert_eq!(
        message_text(&world.editor),
        "guru: git: blame failed: fatal: no such path"
    );
}

#[test]
fn the_blame_option_shows_the_cursor_lines_blame() {
    let mut world = World::with_settings(
        true,
        GitSettings {
            blame: true,
            ..GitSettings::default()
        },
    );
    world.answer_all(&status(&[]));
    // The cursor stayed on line 1: its blame is asked for.
    let request = match world.take().as_slice() {
        [
            GitCommand::Blame {
                request, line: 1, ..
            },
        ] => *request,
        other => panic!("{other:?}"),
    };
    let blame = Blame {
        commit: Some("abc".into()),
        author: "Ada".into(),
        time: 0,
        summary: "Start".into(),
    };
    world.event(GitEvent::Blame {
        request,
        result: Ok(blame),
    });
    let buffer = world.buffer();
    assert_eq!(
        world.editor.line_blame(buffer, LineIdx::ZERO),
        Some("Ada, 1970-01-01 · Start")
    );
    assert_eq!(world.editor.line_blame(buffer, LineIdx::new(1)), None);
    // An edit makes it out of date.
    world.keys("x");
    assert_eq!(world.editor.line_blame(buffer, LineIdx::ZERO), None);
}

fn blame_by(author: &str) -> Blame {
    Blame {
        commit: Some("abc".into()),
        author: author.into(),
        time: 0,
        summary: "Start".into(),
    }
}

fn blame_world() -> World {
    let mut world = World::with_settings(
        true,
        GitSettings {
            blame: true,
            ..GitSettings::default()
        },
    );
    world.answer_all(&status(&[]));
    let request = match world.take().as_slice() {
        [GitCommand::Blame { request, .. }] => *request,
        other => panic!("{other:?}"),
    };
    world.event(GitEvent::Blame {
        request,
        result: Ok(blame_by("Ada")),
    });
    world
}

/// Review M6 L-1: with `[git] blame`, moving the cursor while `:Git blame` runs neither
/// drops its answer nor puts it at the end of the line the cursor moved to.
#[test]
fn moving_the_cursor_keeps_the_answer_to_git_blame() {
    let mut world = blame_world();
    world.keys(":Git blame<CR>");
    let command = match world.take().as_slice() {
        [
            GitCommand::Blame {
                request, line: 1, ..
            },
        ] => *request,
        other => panic!("{other:?}"),
    };
    world.keys("j");
    let automatic = match world.take().as_slice() {
        [
            GitCommand::Blame {
                request, line: 2, ..
            },
        ] => *request,
        other => panic!("{other:?}"),
    };
    world.event(GitEvent::Blame {
        request: automatic,
        result: Ok(blame_by("Bea")),
    });
    world.event(GitEvent::Blame {
        request: command,
        result: Ok(blame_by("Cy")),
    });
    assert_eq!(message_text(&world.editor), "Cy, 1970-01-01 · Start");
    let buffer = world.buffer();
    assert_eq!(
        world.editor.line_blame(buffer, LineIdx::new(1)),
        Some("Bea, 1970-01-01 · Start")
    );
    assert_eq!(world.editor.line_blame(buffer, LineIdx::ZERO), None);
}

/// Review M6 L-1: `[git] blame` does not ask again for the line `:Git blame` asked about.
#[test]
fn git_blame_and_the_blame_option_ask_about_a_line_once() {
    let mut world = blame_world();
    world.keys("j:Git blame<CR>");
    let request = match world.take().as_slice() {
        [
            GitCommand::Blame {
                request, line: 2, ..
            },
        ] => *request,
        other => panic!("{other:?}"),
    };
    world.event(GitEvent::Blame {
        request,
        result: Ok(blame_by("Bea")),
    });
    assert_eq!(message_text(&world.editor), "Bea, 1970-01-01 · Start");
    assert_eq!(
        world.editor.line_blame(world.buffer(), LineIdx::new(1)),
        Some("Bea, 1970-01-01 · Start")
    );
    world.keys("<C-l>");
    assert_eq!(world.take(), Vec::new(), "the line's blame is shown");
}

#[test]
fn git_diff_compares_the_buffer_with_its_index_version() {
    let mut world = open_world();
    let file = world.buffer();
    world.keys(":Git diff<CR>");
    assert_eq!(world.buffer(), file, "the file's window stays current");
    world.keys("<C-w>h");
    let base = world.editor.current_buffer().expect("the base");
    assert_eq!(base.kind(), BufferKind::DiffBase);
    assert_eq!(base.text().contents(), INDEX);
    assert_eq!(world.editor.buffer_name(base), "[index] a.txt");
    assert!(world.editor.in_diff(base.id()));
    assert!(world.editor.in_diff(file));
    // The base cannot be changed.
    world.keys("x");
    assert_eq!(
        world
            .editor
            .current_buffer()
            .map(|b| b.text().contents())
            .as_deref(),
        Some(INDEX)
    );
}

#[test]
fn changes_to_the_repository_ask_for_the_status_and_the_index_again() {
    let mut world = open_world();
    world.event(GitEvent::Changed {
        env: EnvId::Local,
        root: path("/test"),
    });
    let commands = world.take();
    assert!(
        commands
            .iter()
            .any(|c| matches!(c, GitCommand::Status { .. }))
    );
    assert!(
        commands
            .iter()
            .any(|c| matches!(c, GitCommand::IndexText { .. }))
    );
    // A write, focus, and a shell command ask for the status.
    world.git = commands;
    world.answer_all(&status(&[]));
    let _ = world.editor.handle(Event::Terminal(
        crate::core::event::TerminalEvent::FocusGained,
    ));
    let effects = world.editor.handle(Event::Terminal(
        crate::core::event::TerminalEvent::FocusGained,
    ));
    world.settle(effects);
    let statuses = world
        .take()
        .into_iter()
        .filter(|c| matches!(c, GitCommand::Status { .. }))
        .count();
    assert_eq!(
        statuses, 0,
        "a status already asked for is not asked for twice"
    );
}

#[test]
fn a_missing_git_is_reported_once() {
    let mut world = World::new(true);
    world.answer(&status(&[]));
    for command in world.take() {
        if let GitCommand::Open { env, root } = command {
            world.event(GitEvent::Opened {
                env,
                root,
                result: Err(GitError::Missing),
            });
        }
    }
    assert_eq!(
        message_text(&world.editor),
        "guru: git is not installed; Git features are off"
    );
    assert_eq!(world.editor.git_status_line(world.buffer()), None);
}

#[test]
fn revoking_trust_stops_git_and_clears_the_signs() {
    let mut world = open_world();
    assert!(!world.signs().is_empty());
    world.keys(":Trust revoke /test<CR>");
    let commands = world.take();
    assert!(
        commands
            .iter()
            .any(|c| matches!(c, GitCommand::Close { .. })),
        "{commands:?}"
    );
    assert_eq!(world.signs(), Vec::new());
    assert_eq!(
        world.editor.git_status_line(world.buffer()).as_deref(),
        Some("Git off: untrusted")
    );
}

#[test]
fn conflicted_files_are_known() {
    let mut world = World::new(true);
    world.answer_all(&status(&[
        ("a.txt", StatusKind::Conflicted),
        ("src/b.rs", modified()),
    ]));
    assert!(world.editor.has_conflicts(world.buffer()));
    assert_eq!(
        world.editor.git_mark(EnvId::Local, &path("/test/a.txt")),
        Some(('U', Group::ConflictMarker))
    );
}

#[test]
fn git_off_in_the_configuration_runs_nothing() {
    let mut world = World::with_settings(
        true,
        GitSettings {
            enabled: false,
            ..GitSettings::default()
        },
    );
    assert_eq!(world.take(), Vec::new());
    assert_eq!(world.editor.git_status_line(world.buffer()), None);
}

#[test]
fn signs_off_hides_the_signs_but_keeps_the_hunks() {
    let mut world = World::with_settings(
        true,
        GitSettings {
            signs: false,
            ..GitSettings::default()
        },
    );
    world.answer_all(&status(&[("a.txt", modified())]));
    assert_eq!(world.signs(), Vec::new());
    assert_eq!(
        world.editor.git_sign_group(world.buffer(), LineIdx::new(3)),
        None
    );
    world.keys("gg]h");
    assert_eq!(world.editor.window().cursor().line.get(), 1);
    let file = world.buffer();
    world.keys(":Git diff<CR>");
    assert_eq!(world.buffer(), file);
    assert!(world.editor.in_diff(file), "the index version was read");
}

#[test]
fn git_command_errors_name_the_subcommands() {
    let mut world = open_world();
    world.keys(":Git stage<CR>");
    assert_eq!(
        message_text(&world.editor),
        "guru: :Git stage: use hunk preview, hunk reset, blame, or diff"
    );
}

#[test]
fn signs_come_from_a_background_comparison_keyed_by_buffer() {
    let mut world = World::new(true);
    world.answer(&status(&[]));
    world.answer(&status(&[]));
    let commands = world.take();
    let index = commands.iter().find_map(|c| match c {
        GitCommand::IndexText { buffer, serial, .. } => Some((*buffer, *serial)),
        _ => None,
    });
    let (buffer, serial) = index.expect("the index version is asked for");
    assert_eq!(buffer, world.buffer());
    let effects = world
        .editor
        .handle(Event::Service(ServiceMessage::Git(Box::new(
            GitEvent::IndexText {
                buffer,
                serial,
                path: b"a.txt".to_vec(),
                result: Ok(Some(Text::from(INDEX))),
            },
        ))));
    let timer = effects
        .iter()
        .any(|e| matches!(e, Effect::SetTimer { id, .. } if *id == GIT_SIGNS_TIMER));
    assert!(timer, "{effects:?}");
    let effects = world.editor.handle(Event::Timer(GIT_SIGNS_TIMER));
    let job = effects.iter().find_map(|e| match e {
        Effect::Diff(job) => Some(job),
        _ => None,
    });
    assert_eq!(job.map(|j| j.key), Some(DiffKey::Signs(buffer)));
}

#[test]
fn a_line_without_blame_is_not_asked_about_again() {
    let mut world = World::with_settings(
        true,
        GitSettings {
            blame: true,
            ..GitSettings::default()
        },
    );
    world.answer_all(&status(&[]));
    let request = match world.take().as_slice() {
        [GitCommand::Blame { request, .. }] => *request,
        other => panic!("{other:?}"),
    };
    world.event(GitEvent::Blame {
        request,
        result: Err(GitError::Failed {
            command: "blame".into(),
            message: "fatal: no such path 'a.txt' in HEAD".into(),
        }),
    });
    world.keys("<C-l>");
    assert_eq!(
        world.take(),
        Vec::new(),
        "the failed line is not asked about again"
    );
    assert_eq!(world.editor.line_blame(world.buffer(), LineIdx::ZERO), None);
    // Another line is.
    world.keys("j");
    assert!(matches!(
        world.take().as_slice(),
        [GitCommand::Blame { line: 2, .. }]
    ));
}

/// Review M6 H-5: a renamed buffer's signs start over for its new file, and leave when the
/// buffer leaves the repository or is wiped out.
#[test]
fn renaming_a_buffer_starts_its_signs_over() {
    let mut world = open_world();
    let buffer = world.buffer();
    assert_eq!(world.signs(), vec![(1, "~".into()), (3, "+".into())]);
    world.keys(":file /test/b.txt<CR>");
    assert_eq!(world.signs(), Vec::new(), "a.txt's signs are gone at once");
    let asked: Vec<Vec<u8>> = world
        .git
        .iter()
        .filter_map(|c| match c {
            GitCommand::IndexText { path, .. } => Some(path.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(asked, vec![b"b.txt".to_vec()]);
    world.index = None;
    world.answer_all(&status(&[("b.txt", StatusKind::Untracked)]));
    assert_eq!(world.signs(), Vec::new());
    world.keys("gg]h");
    assert_eq!(world.editor.window().cursor().line.get(), 0);
    world.keys(":Git hunk reset<CR>");
    assert_eq!(world.text(), FILE.trim_end());
    // Out of every repository: no signs kept at all.
    world.keys(":file /elsewhere/c.txt<CR>");
    world.answer_all(&status(&[]));
    assert!(!world.editor.git.signs.contains_key(&buffer));
    // Back in it, then wiped out.
    world.index = Some(INDEX);
    world.keys(":file /test/a.txt<CR>");
    world.answer_all(&status(&[("a.txt", modified())]));
    assert!(world.editor.git.signs.contains_key(&buffer));
    world.keys(":enew<CR>:bwipeout! 1<CR>");
    assert!(!world.editor.git.signs.contains_key(&buffer));
}

/// Review M6 M-3: the status letter of a file opened through a symbolic link is found by
/// the path `git` knows it by.
#[test]
fn the_status_of_a_file_behind_a_link_is_found_by_its_git_path() {
    let mut world = World::new(true);
    world.git_path = Some("v2/a.txt");
    world.answer_all(&status(&[("v2/a.txt", modified())]));
    assert_eq!(
        world.editor.git_status_line(world.buffer()).as_deref(),
        Some("main \u{2191}1 M")
    );
    world.keys(":Git diff<CR>");
    world.keys("<C-w>h");
    let base = world.editor.current_buffer().expect("the base");
    assert_eq!(world.editor.buffer_name(base), "[index] v2/a.txt");
}

/// Review M6 H-2: the index version is asked for in the encoding the file was read with,
/// blame gets the file's line ending and final line break, and an index version that cannot
/// be read says why.
#[test]
fn git_reads_the_file_as_it_was_read() {
    let mut world = World::build(
        true,
        GitSettings::default(),
        FileMetadata {
            encoding: Encoding::Latin1,
            line_ending: LineEnding::Dos,
            end_of_line: false,
            ..FileMetadata::default()
        },
    );
    world.index_error = Some(GitError::Undecodable {
        encoding: Encoding::Latin1,
    });
    let mut asked = None;
    for _ in 0..10 {
        if let Some(found) = world.git.iter().find_map(|c| match c {
            GitCommand::IndexText {
                encoding, binary, ..
            } => Some((*encoding, *binary)),
            _ => None,
        }) {
            asked = Some(found);
        }
        world.answer(&status(&[("a.txt", modified())]));
    }
    assert_eq!(asked, Some((Encoding::Latin1, false)));
    assert_eq!(world.signs(), Vec::new());
    world.keys(":Git diff<CR>");
    assert_eq!(
        message_text(&world.editor),
        "guru: git: the index version is not valid latin1"
    );
    world.keys(":Git blame<CR>");
    let format = world.take().into_iter().find_map(|c| match c {
        GitCommand::Blame { format, .. } => Some(format),
        _ => None,
    });
    assert_eq!(
        format,
        Some(SaveFormat {
            encoding: Encoding::Latin1,
            bom: false,
            line_ending: LineEnding::Dos,
            final_newline: false,
        })
    );
}

/// The number of buffers holding the other text of a diff.
fn diff_bases(world: &World) -> usize {
    world
        .editor
        .buffers
        .values()
        .filter(|b| b.kind() == BufferKind::DiffBase)
        .count()
}

/// Review M6 H-3: closing `:Git diff`'s window wipes out the index version's buffer, so that
/// `:Git diff` can be used again and again, and a diff that is full takes no new window.
#[test]
fn git_diff_can_be_opened_again_after_closing_it() {
    let mut world = open_world();
    let file = world.buffer();
    for _ in 0..5 {
        world.keys(":Git diff<CR>");
        assert_eq!(diff_bases(&world), 1);
        world.keys("<C-w>o");
        assert_eq!(diff_bases(&world), 0, "the closed base is wiped out");
        assert!(!world.editor.in_diff(file));
    }
    world.keys(":Git diff<CR>");
    // Two buffers: `do` knows which one to take the change from.
    world.keys("ggjdo");
    assert_eq!(world.text(), "one\ntwo\nthree\nfour");
    // Two more bases fill the diff; a fourth would not fit with them.
    world.keys(":Git diff<CR>:Git diff<CR>");
    let windows = world.editor.window_ids().len();
    world.keys(":Git diff<CR>");
    assert_eq!(
        message_text(&world.editor),
        "E96: Cannot diff more than 4 buffers"
    );
    assert_eq!(world.editor.window_ids().len(), windows);
    assert_eq!(diff_bases(&world), 3);
}

fn index_texts_asked(world: &World) -> usize {
    world
        .git
        .iter()
        .filter(|c| matches!(c, GitCommand::IndexText { .. }))
        .count()
}

/// Review M6 M-2: a repository the service cannot watch reads its files' index versions
/// again when its status says the index changed, and not when only the work tree did.
#[test]
fn a_polled_repository_reads_the_index_again_when_it_changed() {
    let mut world = open_world();
    world.event(GitEvent::Unwatched {
        env: EnvId::Local,
        root: path("/test"),
    });
    let status_event = |status: RepoStatus| GitEvent::Status {
        env: EnvId::Local,
        root: path("/test"),
        result: Ok(status),
    };
    // Another file changed in the work tree.
    world.event(status_event(status(&[
        ("a.txt", modified()),
        ("b.txt", modified()),
    ])));
    assert_eq!(index_texts_asked(&world), 0);
    // `git add a.txt` in another terminal.
    let mut staged = status(&[(
        "a.txt",
        StatusKind::Changed {
            index: Change::Modified,
            worktree: Change::Unmodified,
        },
    )]);
    if let Some(file) = staged.files.first_mut() {
        file.index_oid = Some("abc123".into());
    }
    world.event(status_event(staged.clone()));
    assert_eq!(index_texts_asked(&world), 1);
    world.answer_all(&staged);
    // A commit moves `HEAD`, which the index is compared with.
    let mut committed = status(&[]);
    committed.branch.oid = Some("fedcba9876543210".into());
    world.event(status_event(committed));
    assert_eq!(index_texts_asked(&world), 1);
}

/// Review M6 M-2: a directory found outside every repository is looked at again after a
/// shell command or when the terminal regains focus, for a `git init` since.
#[test]
fn directories_outside_a_repository_are_looked_at_again_on_refresh() {
    let mut world = open_world();
    let effects = world
        .editor
        .open(vec![Location::local(path("/elsewhere/x.txt"))]);
    world.settle(effects);
    let discovers = |world: &World| {
        world
            .git
            .iter()
            .filter(|c| matches!(c, GitCommand::Discover { .. }))
            .count()
    };
    assert_eq!(discovers(&world), 1);
    world.answer_all(&status(&[("a.txt", modified())]));
    world.keys("<C-l>");
    assert_eq!(discovers(&world), 0, "not asked again at once");
    let effects = world.editor.handle(Event::Terminal(
        crate::core::event::TerminalEvent::FocusGained,
    ));
    world.settle(effects);
    assert_eq!(discovers(&world), 1);
}
