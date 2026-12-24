use proptest::prelude::*;

use super::*;

/// A list of one range.
fn one(range: Range<usize>) -> Vec<Range<usize>> {
    vec![range]
}

fn lines(text: &str) -> Vec<&str> {
    if text.is_empty() {
        Vec::new()
    } else {
        text.split('\n').collect()
    }
}

fn hunks(a: &str, b: &str, options: &DiffOptions) -> Vec<(Range<usize>, Range<usize>)> {
    diff_lines(&lines(a), &lines(b), options)
        .expect("small inputs")
        .into_iter()
        .map(|h| (h.before, h.after))
        .collect()
}

/// Applies hunks to `before`, taking the new lines from `after`.
fn apply<'a>(before: &[&'a str], after: &[&'a str], hunks: &[Hunk]) -> Vec<&'a str> {
    let mut out = Vec::new();
    let mut at = 0;
    for h in hunks {
        out.extend_from_slice(before.get(at..h.before.start).unwrap_or_default());
        out.extend_from_slice(after.get(h.after.clone()).unwrap_or_default());
        at = h.before.end;
    }
    out.extend_from_slice(before.get(at..).unwrap_or_default());
    out
}

#[test]
fn equal_texts_have_no_hunks() {
    assert!(hunks("a\nb", "a\nb", &DiffOptions::default()).is_empty());
    assert!(hunks("", "", &DiffOptions::default()).is_empty());
}

#[test]
fn an_empty_text_has_no_lines() {
    assert_eq!(line_count(&Text::from("")), 0);
    assert_eq!(line_count(&Text::from("\n")), 2);
    assert_eq!(hunks("", "a", &DiffOptions::default()), [(0..0, 0..1)]);
}

#[test]
fn hunks_give_the_replaced_lines_of_each_side() {
    let options = DiffOptions::default();
    assert_eq!(hunks("a\nb\nc", "a\nc", &options), [(1..2, 1..1)]);
    assert_eq!(hunks("a\nc", "a\nb\nc", &options), [(1..1, 1..2)]);
    assert_eq!(hunks("a\nb\nc", "a\nx\nc", &options), [(1..2, 1..2)]);
}

#[test]
fn both_algorithms_can_be_chosen() {
    let myers = DiffOptions {
        algorithm: Algorithm::Myers,
        ..DiffOptions::default()
    };
    assert_eq!(hunks("a\nb\nc", "a\nx\nc", &myers), [(1..2, 1..2)]);
}

#[test]
fn the_ignore_items_make_lines_equal() {
    let with = |items: &[&str]| DiffOptions::parse(items).expect("valid");
    assert!(hunks("a  b", "a b", &with(&["iwhite"])).is_empty());
    assert!(hunks("a b  ", "a b", &with(&["iwhite"])).is_empty());
    assert_eq!(hunks(" a", "a", &with(&["iwhite"])).len(), 1);
    assert!(hunks(" a b", "ab", &with(&["iwhiteall"])).is_empty());
    assert!(hunks("a \t", "a", &with(&["iwhiteeol"])).is_empty());
    assert_eq!(hunks("a  b", "a b", &with(&["iwhiteeol"])).len(), 1);
    assert!(hunks("ABC", "abc", &with(&["icase"])).is_empty());
    assert_eq!(hunks("ABC", "abc", &with(&[])).len(), 1);
}

#[test]
fn iblank_ignores_changes_of_only_blank_lines() {
    let options = DiffOptions::parse(&["iblank"]).expect("valid");
    assert!(hunks("a\n\nb", "a\nb", &options).is_empty());
    assert_eq!(hunks("a\n\nb", "a\nc", &options).len(), 1);
}

#[test]
fn inline_changes_find_the_changed_characters() {
    let options = DiffOptions::default();
    assert_eq!(
        inline_changes("abc", "abc", &options),
        Vec::<Range<usize>>::new()
    );
    assert_eq!(inline_changes("abXc", "abc", &options), one(2..3));
    assert_eq!(inline_changes("aXbYc", "abc", &options), [1..2, 3..4]);
    // Whole characters, never a byte inside one.
    assert_eq!(inline_changes("aéc", "aüc", &options), one(1..3));
}

#[test]
fn inline_changes_follow_the_ignore_items() {
    let with = |items: &[&str]| DiffOptions::parse(items).expect("valid");
    assert!(inline_changes("a  b", "a b", &with(&["iwhite"])).is_empty());
    assert!(inline_changes("A", "a", &with(&["icase"])).is_empty());
    assert!(inline_changes("ab", "xy", &with(&["inline:none"])).is_empty());
}

#[test]
fn icase_compares_characters_as_it_compares_lines() {
    // `İ` lowercases to two characters, `i` and a combining dot above.
    let options = DiffOptions::parse(&["icase"]).expect("valid");
    assert_ne!(normalize("İ", &options), normalize("i", &options));
    assert_eq!(inline_changes("İ", "i", &options), one(0..2));
    let simple = DiffOptions::parse(&["icase", "inline:simple"]).expect("valid");
    assert_eq!(inline_changes("İx", "ix", &simple), one(0..2));
    // Lines that compare equal have no changed characters.
    assert_eq!(normalize("İ", &options), normalize("i\u{307}", &options));
    assert!(inline_changes("İx", "i\u{307}x", &options).is_empty());
    assert!(inline_changes("İx", "i\u{307}x", &simple).is_empty());
}

#[test]
fn a_very_long_line_gets_one_span_from_the_first_difference_to_the_last() {
    let a = format!("x{}y{}z", "a".repeat(INLINE_LIMIT), "b".repeat(10));
    let b = format!("X{}y{}Z", "a".repeat(INLINE_LIMIT), "b".repeat(10));
    assert_eq!(
        inline_changes(&a, &b, &DiffOptions::default()),
        one(0..a.len())
    );
}

#[test]
fn a_comparison_marks_changed_and_added_lines() {
    let a = vec!["one", "two", "three"];
    let b = vec!["one", "TWO", "2b", "three", "four"];
    let c = compare_lines(&[a, b], &DiffOptions::default()).expect("compares");
    assert_eq!(c.blocks().len(), 2);
    assert_eq!(c.status(0, 0), LineStatus::Same);
    assert_eq!(c.status(0, 1), LineStatus::Changed(&one(0..3)));
    // The second line of the change has nothing beside it in the first buffer.
    assert_eq!(c.status(1, 2), LineStatus::Added);
    assert_eq!(c.status(1, 4), LineStatus::Added);
    // One filler line below "two" in the first buffer, and one at its end for "four".
    assert_eq!(c.filler_above(0, 2), 1);
    assert_eq!(c.filler_above(0, 3), 1);
    assert_eq!(c.filler_above(1, 3), 0);
    assert_eq!(c.filler_above(0, 1), 0);
}

#[test]
fn without_filler_there_are_no_filler_lines() {
    let options = DiffOptions {
        filler: false,
        ..DiffOptions::default()
    };
    let c = compare_lines(&[vec!["a"], vec!["a", "b"]], &options).expect("compares");
    assert_eq!(c.filler_above(0, 1), 0);
}

#[test]
fn three_buffers_merge_overlapping_changes_into_one_block() {
    let a = vec!["1", "2", "3", "4", "5"];
    let b = vec!["1", "X", "3", "4", "5"];
    let c = vec!["1", "2", "Y", "Z", "4", "5"];
    let comparison = compare_lines(&[a, b, c], &DiffOptions::default()).expect("compares");
    assert!(comparison.is_consistent());
    assert_eq!(comparison.blocks().len(), 1);
    let block = &comparison.blocks()[0];
    assert_eq!(block.side(0).map(Side::lines), Some(1..3));
    assert_eq!(block.side(1).map(Side::lines), Some(1..3));
    assert_eq!(block.side(2).map(Side::lines), Some(1..4));
    assert_eq!(block.rows(), 3);
}

#[test]
fn a_third_buffer_equal_to_the_first_shows_its_lines_as_changed() {
    let a = vec!["1", "2", "3"];
    let b = vec!["1", "X", "3"];
    let c = vec!["1", "2", "3"];
    let comparison = compare_lines(&[a, b, c], &DiffOptions::default()).expect("compares");
    // Vim's diff_check(): the line differs from the second buffer's.
    assert!(matches!(comparison.status(2, 1), LineStatus::Changed(_)));
}

#[test]
fn a_line_added_in_one_of_three_buffers_is_added_where_the_others_agree() {
    let a = vec!["1", "3"];
    let b = vec!["1", "2", "3"];
    let c = vec!["1", "2", "3"];
    let comparison = compare_lines(&[a, b, c], &DiffOptions::default()).expect("compares");
    assert_eq!(comparison.status(1, 1), LineStatus::Added);
    assert_eq!(comparison.status(2, 1), LineStatus::Added);
    assert_eq!(comparison.filler_above(0, 1), 1);
}

#[test]
fn regions_far_from_changes_collapse() {
    let a: Vec<String> = (0..30).map(|i| i.to_string()).collect();
    let mut b = a.clone();
    if let Some(line) = b.get_mut(15) {
        *line = "changed".to_string();
    }
    let options = DiffOptions {
        context: 3,
        ..DiffOptions::default()
    };
    let c = compare_lines(&[a, b], &options).expect("compares");
    assert_eq!(
        c.regions(0),
        [
            Region {
                key: 0,
                lines: 0..12
            },
            Region {
                key: 19,
                lines: 19..30
            }
        ]
    );
}

#[test]
fn equal_buffers_collapse_into_one_region_and_one_buffer_into_none() {
    let a = vec!["a", "b", "c"];
    let c = compare_lines(&[a.clone(), a.clone()], &DiffOptions::default()).expect("compares");
    assert_eq!(
        c.regions(1),
        [Region {
            key: 0,
            lines: 0..3
        }]
    );
    let alone = compare_lines(&[a], &DiffOptions::default()).expect("compares");
    assert!(alone.regions(0).is_empty());
}

#[test]
fn a_region_of_one_line_does_not_collapse() {
    let a = vec!["1", "2", "3", "x"];
    let b = vec!["1", "2", "3", "y"];
    let options = DiffOptions {
        context: 2,
        ..DiffOptions::default()
    };
    let c = compare_lines(&[a, b], &options).expect("compares");
    assert!(c.regions(0).is_empty());
}

#[test]
fn corresponding_lines_and_tops_follow_the_alignment() {
    // Buffer 1 lacks lines 2 to 4 of buffer 0.
    let a = vec!["1", "2", "3", "4", "5", "6"];
    let b = vec!["1", "5", "6"];
    let c = compare_lines(&[a, b], &DiffOptions::default()).expect("compares");
    assert_eq!(c.corresponding(0, 0, 1), 0);
    assert_eq!(c.corresponding(0, 2, 1), 1);
    assert_eq!(c.corresponding(0, 4, 1), 1);
    assert_eq!(c.corresponding(1, 2, 0), 5);
    // With line "3" at the top of the first window, the second shows the last two of its
    // three filler lines above "5".
    assert_eq!(c.align_top(0, 2, 0, 1), (1, 2));
    assert_eq!(c.align_top(0, 4, 0, 1), (1, 0));
    // And back: two filler lines shown above "5" are the rows of "3" and "4".
    assert_eq!(c.align_top(1, 1, 2, 0), (2, 0));
    assert_eq!(c.align_top(1, 1, 3, 0), (1, 0));
}

/// Characters with the forms `icase` takes as equal: `İ` lowercases to `i` and a combining
/// dot above.
const FOLDS: [&[&str]; 4] = [
    &["i", "I"],
    &["İ", "i\u{307}", "I\u{307}"],
    &["ß", "ẞ"],
    &["x", "X"],
];

fn text_strategy() -> impl Strategy<Value = Vec<String>> {
    proptest::collection::vec("[abc]{0,2}", 0..14)
}

proptest! {
    #[test]
    fn applying_the_hunks_turns_the_first_text_into_the_second(
        a in text_strategy(),
        b in text_strategy(),
        myers in any::<bool>(),
        heuristic in any::<bool>(),
    ) {
        let options = DiffOptions {
            algorithm: if myers { Algorithm::Myers } else { Algorithm::Histogram },
            indent_heuristic: heuristic,
            ..DiffOptions::default()
        };
        let a: Vec<&str> = a.iter().map(String::as_str).collect();
        let b: Vec<&str> = b.iter().map(String::as_str).collect();
        let hunks = diff_lines(&a, &b, &options).expect("small inputs");
        prop_assert!(hunks_fit(&hunks, a.len(), b.len()));
        prop_assert_eq!(apply(&a, &b, &hunks), b);
    }

    #[test]
    fn comparisons_of_up_to_four_texts_align_every_buffer(
        texts in proptest::collection::vec(text_strategy(), 2..=MAX_BUFFERS),
    ) {
        let c = compare_lines(&texts, &DiffOptions::default()).expect("small inputs");
        prop_assert!(c.is_consistent());
        // Lines outside the blocks are equal to their corresponding lines, and every buffer
        // takes the same number of rows with its filler lines.
        let rows = |i: usize| {
            let lines = texts.get(i).map_or(0, Vec::len);
            lines + (0..=lines).map(|l| c.filler_above(i, l)).sum::<usize>()
        };
        for i in 1..texts.len() {
            prop_assert_eq!(rows(i), rows(0));
            for line in 0..texts.get(i).map_or(0, Vec::len) {
                if c.block_at(i, line).is_none() {
                    let other = c.corresponding(i, line, 0);
                    prop_assert_eq!(texts.get(i).and_then(|t| t.get(line)),
                        texts.first().and_then(|t| t.get(other)));
                }
            }
        }
    }

    #[test]
    fn inline_changes_are_whole_characters(a in "[aé b]{0,8}", b in "[aé b]{0,8}") {
        for inline in [Inline::Simple, Inline::Char] {
            let options = DiffOptions { inline, ..DiffOptions::default() };
            for r in inline_changes(&a, &b, &options) {
                prop_assert!(a.is_char_boundary(r.start) && a.is_char_boundary(r.end));
                prop_assert!(r.start < r.end && r.end <= a.len());
            }
        }
    }

    #[test]
    fn with_icase_lines_that_compare_equal_have_no_changed_characters(
        units in proptest::collection::vec((0..FOLDS.len(), 0..3_usize, 0..3_usize), 0..6),
    ) {
        // Both lines are made of the same characters, each written in any of its forms.
        let line = |pick: fn(&(usize, usize, usize)) -> usize| -> String {
            units
                .iter()
                .filter_map(|u| FOLDS.get(u.0).and_then(|forms| forms.get(pick(u) % forms.len())))
                .copied()
                .collect()
        };
        let (a, b) = (line(|u| u.1), line(|u| u.2));
        for inline in [Inline::Simple, Inline::Char] {
            let options = DiffOptions { inline, ignore_case: true, ..DiffOptions::default() };
            prop_assert_eq!(normalize(&a, &options), normalize(&b, &options));
            prop_assert!(inline_changes(&a, &b, &options).is_empty(), "{:?} and {:?}", a, b);
        }
    }
}

fn two_buffers() -> Comparison {
    compare_lines(&[vec!["a", "b"], vec!["a", "c"]], &DiffOptions::default()).expect("compares")
}

#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "contracts are checked only with debug assertions"
)]
#[should_panic(expected = "both buffers are compared")]
fn corresponding_rejects_a_buffer_not_compared() {
    let _ = two_buffers().corresponding(0, 1, 2);
}

#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "contracts are checked only with debug assertions"
)]
#[should_panic(expected = "both buffers are compared")]
fn align_top_rejects_a_buffer_not_compared() {
    let _ = two_buffers().align_top(3, 0, 0, 1);
}

#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "contracts are checked only with debug assertions"
)]
#[should_panic(expected = "the buffer is compared")]
fn a_view_of_a_buffer_not_compared_is_rejected() {
    let comparison = two_buffers();
    let _ = DiffView::new(&comparison, 2, Vec::new());
}
