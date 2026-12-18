//! Keyword counting for the log scanner. `scan::count_keywords` runs on every log line.

pub mod scan {
    /// The keywords that the scanner counts.
    pub const KEYWORDS: &[&str] = &["error", "warn", "panic", "timeout"];

    /// The words of `line`, lowercased.
    #[must_use]
    pub fn tokens(line: &str) -> Vec<String> {
        line.split_whitespace().map(str::to_lowercase).collect()
    }

    /// The number of words of `line` that are keywords, ignoring case.
    #[must_use]
    pub fn count_keywords(line: &str) -> usize {
        tokens(line)
            .iter()
            .filter(|word| KEYWORDS.contains(&word.as_str()))
            .count()
    }

    /// The keyword count of each line of `lines`, one per output line.
    #[must_use]
    pub fn report(lines: &[&str]) -> String {
        let mut out = String::new();
        for line in lines {
            out += &format!("{}\n", count_keywords(line));
        }
        out
    }

    /// Parses a level field (`level=3`).
    ///
    /// # Errors
    ///
    /// A message that names the field when its value is not a number.
    pub fn parse_level(field: &str) -> Result<u8, String> {
        let digits = field.strip_prefix("level=").unwrap_or(field);
        digits
            .parse()
            .map_err(|err| format!("bad level `{field}`: {err}"))
    }
}
