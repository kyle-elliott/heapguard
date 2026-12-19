//! The rules of `--assume-alloc-free`: functions, generic instances and call sites that the user
//! trusts not to allocate (kyle-elliott/heapguard#6).
//!
//! A rule is a callee with an optional site after `@`:
//!
//! - `path::to::function` trusts every instance of the function. The path matches the full path
//!   or a suffix of it that starts after `::`; generic arguments do not take part.
//! - A callee with generic arguments, such as
//!   `<std::slice::Iter<u8> as std::iter::Iterator>::collect::<std::vec::Vec<u8>>`, trusts that
//!   one instance: it matches the name of the instance in witnesses, or a suffix of it that starts
//!   after `::`, both without whitespace; lifetimes in the rule do not take part
//!   ([`normalize_path_text`]).
//! - `callee@caller::path` trusts the calls of `callee` that `caller::path` makes itself.
//! - `callee@file.rs:LINE` trusts the calls of `callee` whose expression spans line `LINE` of a
//!   file whose path ends with `file.rs`.

use heapguard_models::{normalize_def_path, normalize_def_path_cow, path_ends_with};
use heapguard_report::normalize_path_text;
use std::borrow::Cow;

/// The rules of one analysis.
#[derive(Debug, Default)]
pub(crate) struct AssumeRules {
    /// The rules without a site.
    callees: Vec<Callee>,
    /// The rules of call sites.
    sites: Vec<SiteRule>,
}

/// The names of a callee that rules match.
#[derive(Debug, Clone, Copy)]
pub(crate) struct CalleeNames<'a> {
    /// The path of the function, as the models name it.
    pub(crate) def_path: &'a str,
    /// The crate-qualified definition path of the function.
    pub(crate) cache_key: &'a str,
    /// The name of the instance in witnesses, with its generic arguments.
    pub(crate) display: &'a str,
    /// The link symbol, for a foreign function.
    pub(crate) link_symbol: Option<&'a str>,
}

/// A call site that site rules match.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Site<'a> {
    /// The path of the calling function.
    pub(crate) caller_path: &'a str,
    /// The name of the calling instance in witnesses.
    pub(crate) caller_display: &'a str,
    /// The file of the call.
    pub(crate) file: &'a str,
    /// The first and the last line of the call expression.
    pub(crate) lines: (u32, u32),
}

/// What a rule trusts.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Callee {
    /// Every instance of a function, by its normalized path.
    Path(String),
    /// One instance, by its name without whitespace.
    Instance(String),
}

/// Where a site rule applies.
#[derive(Debug, Clone, PartialEq, Eq)]
enum SiteFilter {
    /// The calls that a function makes, by its normalized path.
    Caller(String),
    /// The calls that span a line of a file.
    Line {
        /// The end of the path of the file, with `/` separators.
        file: String,
        /// The line, from 1.
        line: u32,
    },
}

/// A rule of call sites.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SiteRule {
    callee: Callee,
    site: SiteFilter,
    /// The rule as the user wrote it, for the reason of the refinement.
    text: String,
}

impl AssumeRules {
    /// The rules of `patterns`; blank patterns are left out.
    pub(crate) fn new<'a>(patterns: impl IntoIterator<Item = &'a str>) -> Self {
        let mut rules = Self::default();
        for pattern in patterns.into_iter().map(str::trim) {
            if pattern.is_empty() {
                continue;
            }
            match pattern.rsplit_once('@') {
                Some((callee, site)) if !callee.trim().is_empty() && !site.trim().is_empty() => {
                    rules.sites.push(SiteRule {
                        callee: Callee::parse(callee),
                        site: SiteFilter::parse(site.trim()),
                        text: pattern.to_owned(),
                    });
                }
                _ => rules.callees.push(Callee::parse(pattern)),
            }
        }
        rules
    }

    /// Some rule names a callee without a site.
    pub(crate) fn has_callee_rules(&self) -> bool {
        !self.callees.is_empty()
    }

    /// Some rule names a call site.
    pub(crate) fn has_site_rules(&self) -> bool {
        !self.sites.is_empty()
    }

    /// Some site rule names a line.
    pub(crate) fn has_line_rules(&self) -> bool {
        self.sites
            .iter()
            .any(|rule| matches!(rule.site, SiteFilter::Line { .. }))
    }

    /// A rule without a site trusts every call of the callee.
    pub(crate) fn trusts_callee(&self, callee: &CalleeNames<'_>) -> bool {
        if self.callees.is_empty() {
            return false;
        }
        let mut prepared = PreparedCallee::new(callee);
        self.callees.iter().any(|rule| rule.matches(&mut prepared))
    }

    /// The first site rule that trusts the call of `callee` at `site`.
    pub(crate) fn site_rule(&self, callee: &CalleeNames<'_>, site: &Site<'_>) -> Option<&str> {
        if self.sites.is_empty() {
            return None;
        }
        let mut prepared_callee = PreparedCallee::new(callee);
        let mut prepared_site = PreparedSite::new(site);
        self.sites
            .iter()
            .find(|rule| {
                rule.callee.matches(&mut prepared_callee) && rule.site.matches(&mut prepared_site)
            })
            .map(|rule| rule.text.as_str())
    }
}

/// Lazily normalized callee names reused across all rules for one call.
struct PreparedCallee<'a> {
    raw: &'a CalleeNames<'a>,
    norm_def_path: Option<Cow<'a, str>>,
    norm_cache_key: Option<Cow<'a, str>>,
    compact_display: Option<String>,
}

impl<'a> PreparedCallee<'a> {
    fn new(raw: &'a CalleeNames<'a>) -> Self {
        Self {
            raw,
            norm_def_path: None,
            norm_cache_key: None,
            compact_display: None,
        }
    }

    fn matches_path(&mut self, path: &str) -> bool {
        let def_path = self
            .norm_def_path
            .get_or_insert_with(|| normalize_def_path_cow(self.raw.def_path));
        if path_ends_with(def_path, path) {
            return true;
        }
        let cache_key = self
            .norm_cache_key
            .get_or_insert_with(|| normalize_def_path_cow(self.raw.cache_key));
        path_ends_with(cache_key, path) || self.raw.link_symbol == Some(path)
    }

    fn matches_instance(&mut self, name: &str) -> bool {
        let display = self
            .compact_display
            .get_or_insert_with(|| compact(self.raw.display));
        path_ends_with(display, name)
    }
}

/// Lazily normalized call-site strings reused across all site rules for one call.
struct PreparedSite<'a> {
    raw: &'a Site<'a>,
    norm_caller_path: Option<Cow<'a, str>>,
    norm_caller_display: Option<Cow<'a, str>>,
    slash_file: Option<Cow<'a, str>>,
}

impl<'a> PreparedSite<'a> {
    fn new(raw: &'a Site<'a>) -> Self {
        Self {
            raw,
            norm_caller_path: None,
            norm_caller_display: None,
            slash_file: None,
        }
    }

    fn matches_caller(&mut self, path: &str) -> bool {
        let caller_path = self
            .norm_caller_path
            .get_or_insert_with(|| normalize_def_path_cow(self.raw.caller_path));
        if path_ends_with(caller_path, path) {
            return true;
        }
        let caller_display = self
            .norm_caller_display
            .get_or_insert_with(|| normalize_def_path_cow(self.raw.caller_display));
        path_ends_with(caller_display, path)
    }

    fn matches_file(&mut self, file: &str) -> bool {
        let path = self.slash_file.get_or_insert_with(|| {
            if self.raw.file.contains('\\') {
                Cow::Owned(self.raw.file.replace('\\', "/"))
            } else {
                Cow::Borrowed(self.raw.file)
            }
        });
        ends_with_file(path, file)
    }
}

impl Callee {
    fn parse(text: &str) -> Self {
        let compact = compact(text);
        if compact.contains('<') {
            Self::Instance(normalize_path_text(text))
        } else {
            Self::Path(normalize_def_path(&compact))
        }
    }

    fn matches(&self, callee: &mut PreparedCallee<'_>) -> bool {
        match self {
            Self::Path(path) => callee.matches_path(path),
            Self::Instance(name) => callee.matches_instance(name),
        }
    }
}

impl SiteFilter {
    fn parse(text: &str) -> Self {
        if let Some((file, line)) = text.rsplit_once(':')
            && !file.is_empty()
            && !file.ends_with(':')
            && let Ok(line) = line.parse()
        {
            return Self::Line {
                file: file.replace('\\', "/"),
                line,
            };
        }
        Self::Caller(normalize_def_path(text))
    }

    fn matches(&self, site: &mut PreparedSite<'_>) -> bool {
        match self {
            Self::Caller(path) => site.matches_caller(path),
            Self::Line { file, line } => {
                (site.raw.lines.0..=site.raw.lines.1).contains(line) && site.matches_file(file)
            }
        }
    }
}

/// `text` without whitespace.
fn compact(text: &str) -> String {
    text.chars().filter(|c| !c.is_whitespace()).collect()
}

/// `path` is `suffix`, or ends with `/suffix`.
fn ends_with_file(path: &str, suffix: &str) -> bool {
    path.strip_suffix(suffix)
        .is_some_and(|rest| rest.is_empty() || rest.ends_with('/'))
}

#[cfg(test)]
mod tests {
    use super::{AssumeRules, CalleeNames, Site};

    const COLLECT: CalleeNames<'static> = CalleeNames {
        def_path: "core::iter::Iterator::collect",
        cache_key: "core::iter::traits::iterator::Iterator::collect",
        display: "<std::slice::Iter<u8> as std::iter::Iterator>::collect::<std::vec::Vec<u8>>",
        link_symbol: None,
    };

    const COLLECT_STRING: CalleeNames<'static> = CalleeNames {
        display: "<std::str::Chars as std::iter::Iterator>::collect::<std::string::String>",
        ..COLLECT
    };

    fn site(caller: &'static str, file: &'static str, lines: (u32, u32)) -> Site<'static> {
        Site {
            caller_path: caller,
            caller_display: caller,
            file,
            lines,
        }
    }

    #[test]
    fn a_path_trusts_every_instance() {
        let rules = AssumeRules::new(["Iterator::collect"]);
        assert!(rules.trusts_callee(&COLLECT));
        assert!(rules.trusts_callee(&COLLECT_STRING));
        assert!(!AssumeRules::new(["terator::collect"]).trusts_callee(&COLLECT));
    }

    #[test]
    fn generic_arguments_trust_one_instance() {
        let rules = AssumeRules::new([
            "<std::slice::Iter<'_,u8> as std::iter::Iterator>::collect::<std::vec::Vec<u8>>",
        ]);
        assert!(rules.trusts_callee(&COLLECT));
        assert!(!rules.trusts_callee(&COLLECT_STRING));
    }

    #[test]
    fn a_caller_site_trusts_only_the_calls_of_that_caller() {
        let rules = AssumeRules::new(["Iterator::collect@decode::error_arm"]);
        assert!(!rules.trusts_callee(&COLLECT));
        let error_arm = site("my_crate::decode::error_arm", "src/decode.rs", (40, 40));
        let hot = site("my_crate::decode::hot", "src/decode.rs", (12, 12));
        assert_eq!(
            rules.site_rule(&COLLECT, &error_arm),
            Some("Iterator::collect@decode::error_arm")
        );
        assert_eq!(rules.site_rule(&COLLECT, &hot), None);
    }

    #[test]
    fn a_line_site_trusts_the_calls_that_span_the_line() {
        let rules = AssumeRules::new(["collect@src/decode.rs:41"]);
        assert!(rules.has_line_rules());
        let spanning = site("my_crate::f", r"C:\work\my_crate\src\decode.rs", (40, 42));
        let before = site("my_crate::f", "src/decode.rs", (38, 40));
        let other_file = site("my_crate::f", "src/xdecode.rs", (41, 41));
        assert!(rules.site_rule(&COLLECT, &spanning).is_some());
        assert!(rules.site_rule(&COLLECT, &before).is_none());
        assert!(rules.site_rule(&COLLECT, &other_file).is_none());
    }
}
