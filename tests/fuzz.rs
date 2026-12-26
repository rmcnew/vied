//! Fuzz targets (plan M9.5, design §23): every parser of input from outside guru, fed with
//! arbitrary bytes and with valid inputs damaged at random. None may panic, hang, or accept
//! what its checks promise to reject.
//!
//! The targets are property tests, so they run in the default suite with proptest's 256 cases
//! each. The scheduled `fuzz` CI job runs them with many more cases:
//!
//! ```text
//! PROPTEST_CASES=50000 cargo test --release --locked --all-features --test fuzz
//! ```
//!
//! Each target names the input it reads: the ex parser (command lines), the pattern validator
//! (search patterns), key notation (mappings and the configuration), the file decoders (file
//! contents), Git's porcelain output, error formats (`:grep` and `:make` output), undo files,
//! recovery journals and snapshots, the state file, JSON-RPC messages (language servers and
//! agents), and the configuration file (a trusted project's `.guru/config.toml`).

use std::time::Duration;

use proptest::prelude::*;
use proptest::sample::Index;

use guru::core::buffer::Encoding;
use guru::core::event::JournalRecord;
use guru::core::git::{conflict_marker, parse_blame, parse_status};
use guru::core::keymap::{NotationContext, format_keys, parse_keys, parse_map_keys};
use guru::core::location::{EnvPath, Location};
use guru::core::quickfix::format::{ErrorFormat, OutputParser, builtin_names};
use guru::core::search::{CaseRule, Pattern, validate};
use guru::core::state::SavedState;
use guru::core::text::{ByteIdx, Edit, Position, Text, Transaction};
use guru::core::undo::{UndoSeq, UndoTree};
use guru::files::{DecodeOptions, Decoder};
use guru::persist::format::{decode_record, encode_record, read_snapshot, replay};
use guru::persist::undo::{decode as decode_undo, encode as encode_undo};

/// Tokens that damage structured input in interesting ways: delimiters, quotes, escapes, the
/// largest numbers, negative and fractional numbers, and multi-byte and invalid UTF-8.
const TOKENS: &[&[u8]] = &[
    b"\"",
    b"\\",
    b"{",
    b"}",
    b"[",
    b"]",
    b",",
    b":",
    b"\0",
    b"\n",
    b"\r",
    b"\t",
    b" ",
    b"0",
    b"-1",
    b"1e999",
    b"18446744073709551615",
    b"18446744073709551616",
    b"4294967295",
    b"-9223372036854775808",
    b"0.5",
    b"null",
    b"true",
    b"\"\\u0000\"",
    b"\"\\ud800\"",
    "é€😀".as_bytes(),
    b"\xff\xfe",
    b"\xc3",
];

/// One change to an input: replace, insert, or remove a byte, insert a token, or cut the
/// input short.
#[derive(Debug, Clone)]
enum Mutation {
    Replace(Index, u8),
    Insert(Index, u8),
    Remove(Index),
    Token(Index, Index),
    Truncate(Index),
}

fn mutation() -> impl Strategy<Value = Mutation> {
    prop_oneof![
        4 => (any::<Index>(), any::<u8>()).prop_map(|(at, byte)| Mutation::Replace(at, byte)),
        3 => (any::<Index>(), any::<u8>()).prop_map(|(at, byte)| Mutation::Insert(at, byte)),
        3 => any::<Index>().prop_map(Mutation::Remove),
        4 => (any::<Index>(), any::<Index>()).prop_map(|(at, token)| Mutation::Token(at, token)),
        1 => any::<Index>().prop_map(Mutation::Truncate),
    ]
}

/// Applies `mutations` to a copy of `seed`.
fn mutate(seed: &[u8], mutations: &[Mutation]) -> Vec<u8> {
    let mut bytes = seed.to_vec();
    for mutation in mutations {
        let len = bytes.len();
        match mutation {
            Mutation::Replace(at, byte) if len > 0 => bytes[at.index(len)] = *byte,
            Mutation::Insert(at, byte) => bytes.insert(at.index(len + 1), *byte),
            Mutation::Remove(at) if len > 0 => {
                bytes.remove(at.index(len));
            }
            Mutation::Token(at, token) => {
                let at = at.index(len + 1);
                let token = TOKENS[token.index(TOKENS.len())];
                bytes.splice(at..at, token.iter().copied());
            }
            Mutation::Truncate(at) if len > 0 => bytes.truncate(at.index(len)),
            _ => {}
        }
    }
    bytes
}

/// A valid input damaged by up to `max` mutations.
fn damaged(seed: Vec<u8>, max: usize) -> impl Strategy<Value = Vec<u8>> {
    proptest::collection::vec(mutation(), 0..=max).prop_map(move |m| mutate(&seed, &m))
}

/// Arbitrary bytes.
fn bytes(max: usize) -> impl Strategy<Value = Vec<u8>> {
    proptest::collection::vec(any::<u8>(), 0..max)
}

/// Text made mostly of the characters a parser treats specially, so that arbitrary input
/// reaches past its first check.
fn text_of(alphabet: &'static str, max: usize) -> impl Strategy<Value = String> {
    let chars: Vec<char> = alphabet.chars().collect();
    let pick = prop_oneof![
        9 => proptest::sample::select(chars),
        1 => any::<char>(),
    ];
    proptest::collection::vec(pick, 0..max).prop_map(|chars| chars.into_iter().collect())
}

// ------------------------------------------------------------------------------------------
// Seeds: valid inputs for the targets that damage them.
// ------------------------------------------------------------------------------------------

const PORCELAIN: &[u8] = b"# branch.oid 0123456789abcdef0123456789abcdef01234567\0\
# branch.head main\0# branch.upstream origin/main\0# branch.ab +2 -3\0\
1 .M N... 100644 100644 100644 aaaa bbbb src/main.rs\0\
1 A. N... 000000 100644 100644 0000 cccc with space.txt\0\
2 R. N... 100644 100644 100644 dddd eeee R100 new.rs\0old.rs\0\
u UU N... 100644 100644 100644 100644 a1 b2 c3 conflict.rs\0\
? untracked.txt\0! target/\0";

const BLAME: &[u8] = b"0123456789abcdef0123456789abcdef01234567 3 3 1\n\
author A U Thor\nauthor-mail <a@example.com>\nauthor-time 1766448000\n\
author-tz +0000\nsummary Fix the parser\nfilename src/a.rs\n\tlet x = 1;\n";

const STATE: &[u8] = br#"{"command_history":[{"text":"w","time":3}],"search_history":[],"recent_files":[],"registers":[{"name":"a","kind":"blockwise","width":3,"lines":["abc"],"time":5}],"marks":[{"name":"A","file":"/a.rs","line":3,"col":1,"time":6}],"exits":[{"file":"/a.rs","line":4,"col":0,"time":7}],"jumps":[{"file":"ssh://host/b.rs","line":9,"col":0,"time":8}],"files":[{"file":"/a.rs","time":9,"last":{"line":2,"col":0},"marks":{"q":{"line":1,"col":2}},"changes":[{"line":5,"col":0}]}]}"#;

const RPC: &[u8] = br#"{"jsonrpc":"2.0","id":7,"method":"textDocument/publishDiagnostics","params":{"uri":"file:///a.rs","diagnostics":[{"range":{"start":{"line":0,"character":4},"end":{"line":0,"character":9}},"severity":1,"message":"x"}]}}"#;

const CONFIG: &[u8] = br#"
[files]
max_file_size_mib = 64
[persist]
registers = false
skip = ["/tmp"]
[search]
cache_limit_mib = 64
[keymap.normal]
"<Leader>w" = ":w<CR>"
[languages.rust]
tabstop = 4
language_servers = ["rust-analyzer"]
[language_servers.rust-analyzer]
command = "rust-analyzer"
args = []
[agents.claude]
command = "claude-agent-acp"
[grep]
error_formats = ["gcc"]
"#;

/// A branched undo tree, encoded as an undo file, and the text of its current state.
fn undo_seed() -> Result<(Vec<u8>, Text), Box<dyn std::error::Error>> {
    let mut text = Text::from("one\ntwo\nthree\n");
    let mut tree = UndoTree::new(Duration::from_secs(1));
    let change = |text: &mut Text, tree: &mut UndoTree, at: usize, end: usize, s: &str| {
        let transaction = Transaction::new(vec![Edit::new(ByteIdx::new(at)..ByteIdx::new(end), s)]);
        let applied = text.apply(&transaction)?;
        tree.record(&applied, Position::default(), Duration::from_secs(2));
        tree.commit(1000);
        Ok::<(), guru::core::text::TextError>(())
    };
    change(&mut text, &mut tree, 0, 3, "ONE")?;
    change(&mut text, &mut tree, 4, 4, "and ")?;
    for step in tree.undo(1).steps {
        for transaction in &step.transactions {
            text.apply(transaction)?;
        }
    }
    change(&mut text, &mut tree, 8, 14, "")?;
    change(&mut text, &mut tree, 0, 0, "é\n")?;
    let location = Location::local(EnvPath::new("/home/u/a.txt")?);
    let bytes = encode_undo(&location, &[9; 32], &tree, u64::MAX)?;
    Ok((bytes, text))
}

/// A recovery journal of three records.
fn journal_seed() -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let mut out = Vec::new();
    let edits = [
        Edit::insert(ByteIdx::new(0), "abc\n"),
        Edit::new(ByteIdx::new(1)..ByteIdx::new(2), "é"),
        Edit::insert(ByteIdx::new(0), "\n"),
    ];
    for (seq, edit) in (1u64..).zip(edits) {
        let record = JournalRecord {
            seq,
            transaction: Transaction::new(vec![edit]),
        };
        encode_record(&mut out, &record)?;
    }
    Ok(out)
}

/// The seeds are what they stand for, so that the targets that damage them start from valid
/// input.
#[test]
fn the_seeds_are_valid() -> Result<(), Box<dyn std::error::Error>> {
    let (undo, text) = undo_seed()?;
    decode_undo(&undo)?.tree.validate(&text)?;
    let replayed = replay(Text::new(), 0, &journal_seed()?);
    assert_eq!((replayed.seq, replayed.lost), (3, None));
    parse_status(PORCELAIN)?;
    parse_blame(BLAME)?;
    serde_json::from_slice::<SavedState>(STATE)?;
    guru::lsp::jsonrpc::Message::parse(RPC)?;
    let (_, errors) = guru::config::parse(std::str::from_utf8(CONFIG)?, "config.toml");
    assert_eq!(errors, []);
    Ok(())
}

/// Moves `tree` to `target` and applies the plan to `text`. Every transaction of a tree that
/// passed validation applies.
fn travel(tree: &mut UndoTree, text: &mut Text, target: UndoSeq) -> Result<(), TestCaseError> {
    if let Some(plan) = tree.goto(target) {
        for step in plan.steps {
            for transaction in &step.transactions {
                prop_assert!(transaction.validate(text).is_ok(), "state {target:?}");
                prop_assert!(text.apply(transaction).is_ok());
            }
        }
    }
    Ok(())
}

proptest! {
    /// Command lines: the parser, completion, and file-name arguments.
    #[test]
    fn fuzz_ex_parser(line in text_of(":%,;.$+-/?'<>|!\"\\#&*=0123456789 abcdeghiklmnpqrstuvwxyGS\t", 40)) {
        let _ = guru::core::ex::parse_command(&line);
        let _ = guru::core::ex::completion_context(&line);
        let _ = guru::core::ex::file_name(&line);
    }

    /// Search patterns: a pattern that compiles was accepted by validation, and searching
    /// with it ends with a match, no match, or an error.
    #[test]
    fn fuzz_pattern_validator(
        pattern in text_of("[](){}?*+|^$.:<>=!&~,#-PpgkNRQEhvuUxXcobBAzZGKwWdDsS0123456789\\", 30),
        subject in text_of("ab01 \n\r_é😀", 40),
    ) {
        let validated = validate(&pattern);
        if let Ok(compiled) = Pattern::new(&pattern, CaseRule::default()) {
            prop_assert!(validated.is_ok(), "{pattern:?} compiled without passing validation");
            let _ = compiled.find_at(&subject, 0);
        }
    }

    /// Key notation, as mappings and the configuration write it: what parses formats back
    /// to the same keys.
    #[test]
    fn fuzz_key_notation(notation in text_of("<>-CSMADTlteaderspcLRUFkfunmBSEIrhoxNOP0123456789\u{16}\\ ", 30)) {
        let context = NotationContext::default();
        if let Ok(keys) = parse_keys(&notation, context) {
            let again = parse_keys(&format_keys(&keys), context);
            prop_assert_eq!(again.as_ref(), Ok(&keys), "{:?}", notation);
        }
        let _ = parse_map_keys(&notation, context, true);
        let _ = parse_map_keys(&notation, context, false);
    }

    /// File contents in every encoding mode, in chunks of any size: chunking makes no
    /// difference.
    #[test]
    fn fuzz_file_decoders(
        data in prop_oneof![
            bytes(300),
            damaged(b"\xef\xbb\xbfline\r\none\r\n".to_vec(), 6),
            damaged(b"\xff\xfel\0i\0\n\0\r\0".to_vec(), 6),
            damaged(b"\xfe\xff\0l\0i\0\n".to_vec(), 6),
        ],
        cut in any::<Index>(),
        mode in 0usize..6,
    ) {
        let options = DecodeOptions {
            binary: mode == 1,
            encoding: match mode {
                2 => Some(Encoding::Utf16Le),
                3 => Some(Encoding::Utf16Be),
                4 => Some(Encoding::Latin1),
                5 => Encoding::from_name("cp1252"),
                _ => None,
            },
            ignore_bom: mode == 0 && cut.index(2) == 1,
        };
        let mut whole = Decoder::with_options(options);
        whole.push(&data);
        let whole = whole.finish();
        let (first, second) = data.split_at(cut.index(data.len() + 1));
        let mut chunked = Decoder::with_options(options);
        chunked.push(first);
        chunked.push(second);
        prop_assert_eq!(chunked.finish(), whole);
    }

    /// `git status --porcelain=v2 -z`, `git blame --porcelain`, and conflict markers.
    #[test]
    fn fuzz_porcelain_parser(
        status in prop_oneof![bytes(200), damaged(PORCELAIN.to_vec(), 8)],
        blame in prop_oneof![bytes(200), damaged(BLAME.to_vec(), 8)],
    ) {
        let _ = parse_status(&status);
        let _ = parse_blame(&blame);
        for line in status.split(|&b| b == b'\0').chain(blame.split(|&b| b == b'\n')) {
            let _ = conflict_marker(line);
        }
    }

    /// `:grep` and `:make` output read with every built-in format, and formats written in
    /// the configuration.
    #[test]
    fn fuzz_error_formats(
        lines in proptest::collection::vec(
            text_of("abc/.:0123456789 ()[]-|\twarning error note File \"line\", In ", 60),
            0..8,
        ),
        pattern in text_of("(?<>)filelinecolumnmessagetype[^:]+\\d.*$^ |", 40),
    ) {
        let formats: Vec<ErrorFormat> = builtin_names().filter_map(ErrorFormat::builtin).collect();
        let mut parser = OutputParser::new(formats.into());
        for line in &lines {
            let _ = parser.line(line);
        }
        let _ = parser.finish();
        if let Ok(custom) = ErrorFormat::new("fuzz", &pattern, Some(&pattern)) {
            let mut parser = OutputParser::new(vec![custom].into());
            for line in &lines {
                let _ = parser.line(line);
            }
            let _ = parser.finish();
        }
    }

    /// Undo files: a damaged file is rejected or decodes to a tree; a tree that passes
    /// validation against the text reaches every one of its states with transactions that
    /// apply.
    #[test]
    fn fuzz_undo_files(mutations in proptest::collection::vec(mutation(), 0..6), arbitrary in bytes(64)) {
        let _ = decode_undo(&arbitrary);
        let (seed, text) = undo_seed().map_err(|e| TestCaseError::fail(e.to_string()))?;
        let Ok(decoded) = decode_undo(&mutate(&seed, &mutations)) else {
            return Ok(());
        };
        let mut tree = decoded.tree;
        if tree.validate(&text).is_err() {
            return Ok(());
        }
        tree.mark_restored();
        let mut text = text;
        let (start, original) = (tree.current(), text.clone());
        let last = tree.last_seq().get();
        for seq in (0..=last.min(64)).rev().chain([last.saturating_add(1), u64::MAX]) {
            travel(&mut tree, &mut text, UndoSeq::new(seq))?;
        }
        // Each state's text is the same whichever way it is reached (review M9 H-2).
        travel(&mut tree, &mut text, start)?;
        prop_assert!(text == original, "back at the file's state, the text is the file's");
        let _ = tree.leaves();
        for plan in [tree.undo(usize::MAX), tree.redo(usize::MAX)] {
            for step in plan.steps {
                for transaction in &step.transactions {
                    prop_assert!(text.apply(transaction).is_ok());
                }
            }
        }
        // A change made after restoring never makes a state its own parent (review M9 H-1).
        let change = text
            .apply(&Transaction::single(Edit::insert(ByteIdx::ZERO, "x")))
            .map_err(|e| TestCaseError::fail(e.to_string()))?;
        tree.record(&change, Position::default(), Duration::from_secs(3));
        tree.commit(1000);
        let _ = tree.leaves();
        travel(&mut tree, &mut text, UndoSeq::ORIGIN)?;
    }

    /// Recovery journals and snapshots: damaged records are lost edits, never a panic.
    #[test]
    fn fuzz_recovery_journal(
        journal in prop_oneof![bytes(200), damaged(journal_seed().unwrap_or_default(), 8)],
        snapshot in bytes(200),
    ) {
        for line in journal.split(|&b| b == b'\n') {
            let _ = decode_record(line);
        }
        let _ = replay(Text::from("x\n"), 0, &journal);
        let _ = read_snapshot(&snapshot);
        let _ = replay(Text::new(), u64::MAX, &journal);
    }

    /// The state file: whatever it holds, merging it gives a state within its limits.
    #[test]
    fn fuzz_state_file(file in prop_oneof![bytes(100), damaged(STATE.to_vec(), 10)]) {
        let Ok(read) = serde_json::from_slice::<SavedState>(&file) else {
            return Ok(());
        };
        let mut state = SavedState::default();
        state.merge(&read, 100);
        prop_assert!(state.command_history.len() <= 100);
        prop_assert!(state.files.len() <= guru::core::state::FILES_LIMIT);
        prop_assert!(state.registers.iter().all(|r| r.is_valid()));
        let mut again = state.clone();
        again.merge(&read, 100);
        let _ = serde_json::to_vec(&again);
    }

    /// JSON-RPC messages from language servers and agents.
    #[test]
    fn fuzz_jsonrpc_messages(body in prop_oneof![bytes(100), damaged(RPC.to_vec(), 10)]) {
        let _ = guru::lsp::jsonrpc::Message::parse(&body);
    }

    /// The configuration file, which a trusted project can also supply.
    #[test]
    fn fuzz_configuration(file in damaged(CONFIG.to_vec(), 10)) {
        let text = String::from_utf8_lossy(&file);
        let _ = guru::config::parse(&text, "config.toml");
    }
}
