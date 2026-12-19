//! The rules of `--assume-alloc-free`: functions, generic instances and call sites that the user
//! trusts not to allocate (kyle-elliott/heapguard#6).
//!
//! A rule is a callee ([`RulePath`]) with an optional site after `@`:
//!
//! - `path::to::function` trusts every instance of the function: its canonical path, or another
//!   path of it ([`crate::rules`]), ends with the rule after a `::`.
//! - A callee with generic arguments, such as
//!   `<std::slice::Iter<u8> as std::iter::Iterator>::collect::<std::vec::Vec<u8>>`, trusts that
//!   one instance: it matches the canonical path of the instance, or a suffix of it that starts
//!   after `::`.
//! - `callee@caller::path` trusts the calls of `callee` that `caller::path` makes itself.
//! - `callee@file.rs:LINE` trusts the calls of `callee` whose expression spans line `LINE` of a
//!   file whose path ends with `file.rs`.
//!
//! Each rule counts its matches in the crate: the callees and the call sites that it trusts.

use crate::identity::CanonicalPrinter;
use crate::rules::{CalleeNames, RuleBuckets, RuleCallee, RulePath, path_ends_with};
use heapguard_report::{RuleFlag, RuleMatches, normalize_path_text};
use rustc_hir::def_id::DefId;
use rustc_middle::ty::TyCtxt;
use std::cell::Cell;

/// The rules of one analysis.
#[derive(Debug, Default)]
pub(crate) struct AssumeRules {
    /// Every rule, in the order of the configuration.
    rules: Vec<Rule>,
    /// The rules without a site, by the name of their callee.
    callees: RuleBuckets,
    /// The rules of call sites, by the name of their callee.
    sites: RuleBuckets,
    /// Some site rule names a line.
    has_line_rules: bool,
}

/// One rule.
#[derive(Debug)]
struct Rule {
    /// The rule as the user wrote it.
    text: String,
    /// The callee that it trusts.
    callee: RulePath,
    /// Where it trusts the calls, when it names a site.
    site: Option<SiteFilter>,
    /// The callees and call sites that it trusted.
    matches: Cell<u32>,
}

/// Where a site rule applies.
#[derive(Debug, Clone, PartialEq, Eq)]
enum SiteFilter {
    /// The calls that a function makes, by its path without whitespace.
    Caller(String),
    /// The calls that span a line of a file.
    Line {
        /// The end of the path of the file, with `/` separators.
        file: String,
        /// The line, from 1.
        line: u32,
    },
}

/// A call site that site rules match.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Site<'a> {
    /// The item of the calling function.
    pub(crate) caller: DefId,
    /// The file of the call.
    pub(crate) file: &'a str,
    /// The first and the last line of the call expression.
    pub(crate) lines: (u32, u32),
}

impl AssumeRules {
    /// The rules of `patterns`; blank patterns are left out.
    pub(crate) fn new<'a>(patterns: impl IntoIterator<Item = &'a str>) -> Self {
        let mut rules = Self::default();
        for pattern in patterns.into_iter().map(str::trim) {
            if pattern.is_empty() {
                continue;
            }
            let (callee, site) = match pattern.rsplit_once('@') {
                Some((callee, site)) if !callee.trim().is_empty() && !site.trim().is_empty() => {
                    (callee, Some(SiteFilter::parse(site.trim())))
                }
                _ => (pattern, None),
            };
            let callee = RulePath::parse(callee);
            let index = rules.rules.len();
            if let Some(site) = &site {
                rules.has_line_rules |= matches!(site, SiteFilter::Line { .. });
                rules.sites.insert(callee.name(), index);
            } else {
                rules.callees.insert(callee.name(), index);
            }
            rules.rules.push(Rule::new(pattern, callee, site));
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
        self.has_line_rules
    }

    /// Whether a rule without a site trusts every call of `callee`; each such rule counts it.
    pub(crate) fn trusts_callee<'tcx>(
        &self,
        tcx: TyCtxt<'tcx>,
        printer: &CanonicalPrinter<'tcx>,
        callee: RuleCallee<'tcx>,
    ) -> bool {
        let mut names: Option<CalleeNames<'_, 'tcx>> = None;
        let mut trusted = false;
        for index in self.callees.of(tcx, callee.def_id, callee.link_symbol) {
            let names = names.get_or_insert_with(|| CalleeNames::new(tcx, printer, callee));
            let rule = &self.rules[index];
            if rule.callee.matches(names) {
                rule.count();
                trusted = true;
            }
        }
        trusted
    }

    /// The first site rule that trusts the call of one of `callees` (the callee of the call by
    /// each of its names) at `site`; it counts the call.
    pub(crate) fn site_rule<'tcx>(
        &self,
        tcx: TyCtxt<'tcx>,
        printer: &CanonicalPrinter<'tcx>,
        callees: &[RuleCallee<'tcx>],
        site: &Site<'_>,
    ) -> Option<&str> {
        let mut caller: Option<CalleeNames<'_, 'tcx>> = None;
        for &callee in callees {
            let mut names: Option<CalleeNames<'_, 'tcx>> = None;
            for index in self.sites.of(tcx, callee.def_id, callee.link_symbol) {
                let rule = &self.rules[index];
                let names = names.get_or_insert_with(|| CalleeNames::new(tcx, printer, callee));
                if !rule.callee.matches(names) {
                    continue;
                }
                let at_site = match rule.site.as_ref() {
                    Some(SiteFilter::Caller(path)) => {
                        let caller = caller.get_or_insert_with(|| {
                            CalleeNames::new(
                                tcx,
                                printer,
                                RuleCallee {
                                    def_id: site.caller,
                                    instance: None,
                                    link_symbol: None,
                                },
                            )
                        });
                        caller.paths().iter().any(|name| path_ends_with(name, path))
                    }
                    Some(SiteFilter::Line { file, line }) => {
                        (site.lines.0..=site.lines.1).contains(line)
                            && ends_with_file(site.file, file)
                    }
                    None => false,
                };
                if at_site {
                    rule.count();
                    return Some(&rule.text);
                }
            }
        }
        None
    }

    /// How often each rule matched, in the order of the configuration.
    pub(crate) fn match_counts(&self) -> impl Iterator<Item = RuleMatches> {
        self.rules.iter().map(|rule| RuleMatches {
            flag: RuleFlag::AssumeAllocFree,
            rule: rule.text.clone(),
            matches: rule.matches.get(),
        })
    }
}

impl Rule {
    /// The rule `text`, which trusts `callee` at `site`, without a match yet.
    fn new(text: &str, callee: RulePath, site: Option<SiteFilter>) -> Self {
        Self {
            text: text.to_owned(),
            callee,
            site,
            matches: Cell::new(0),
        }
    }

    /// Counts a match.
    fn count(&self) {
        self.matches.set(self.matches.get().saturating_add(1));
    }
}

impl SiteFilter {
    /// The site of `text`: `file.rs:LINE`, else the path of a caller.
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
        Self::Caller(normalize_path_text(text))
    }
}

/// Whether `path`, with `/` or `\` separators, is `suffix` or ends with `/suffix`.
fn ends_with_file(path: &str, suffix: &str) -> bool {
    let path = path.replace('\\', "/");
    path.strip_suffix(suffix)
        .is_some_and(|rest| rest.is_empty() || rest.ends_with('/'))
}

#[cfg(test)]
mod tests {
    use super::{AssumeRules, SiteFilter, ends_with_file};

    #[test]
    fn rules_split_into_callees_and_sites() {
        rustc_span::create_default_session_globals_then(rules_split);
    }

    /// The body of [`rules_split_into_callees_and_sites`], which interns the names of the rules.
    fn rules_split() {
        let rules = AssumeRules::new([
            "Iterator::collect",
            "collect@src/decode.rs:41",
            "push@decode::error_arm",
            "  ",
        ]);
        assert!(rules.has_callee_rules() && rules.has_site_rules() && rules.has_line_rules());
        assert_eq!(
            rules
                .rules
                .iter()
                .map(|rule| rule.site.clone())
                .collect::<Vec<_>>(),
            [
                None,
                Some(SiteFilter::Line {
                    file: "src/decode.rs".into(),
                    line: 41
                }),
                Some(SiteFilter::Caller("decode::error_arm".into())),
            ]
        );
        assert_eq!(
            rules.match_counts().map(|m| m.rule).collect::<Vec<_>>(),
            [
                "Iterator::collect",
                "collect@src/decode.rs:41",
                "push@decode::error_arm"
            ]
        );
    }

    #[test]
    fn a_line_site_names_the_end_of_a_file_path() {
        assert!(ends_with_file(
            r"C:\work\my_crate\src\decode.rs",
            "src/decode.rs"
        ));
        assert!(ends_with_file("src/decode.rs", "src/decode.rs"));
        assert!(!ends_with_file("src/xdecode.rs", "decode.rs"));
    }
}
