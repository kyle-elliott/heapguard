//! The counts of the scanner.

use lexer::scan::{count_keywords, parse_level, report, tokens};

#[test]
fn counts_keywords_in_any_case() {
    let cases = [
        ("plain words", "all good here", 0),
        ("one keyword", "disk error on sda", 1),
        ("mixed case", "WARN: Timeout after ERROR", 2),
        ("punctuation is part of a word", "error, panic!", 0),
        ("repeated keyword", "panic panic panic", 3),
    ];
    for (name, line, expected) in cases {
        assert_eq!(count_keywords(line), expected, "{name}");
    }
}

#[test]
fn reports_one_count_per_line_and_parses_levels() {
    assert_eq!(report(&["error", "warn timeout", ""]), "1\n2\n0\n");
    assert_eq!(tokens("Error  X"), ["error", "x"]);
    assert_eq!(parse_level("level=3"), Ok(3));
    assert!(parse_level("level=x").is_err());
}
