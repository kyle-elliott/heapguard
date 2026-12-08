//! The SARIF 2.1.0 form of a workspace report.

use crate::diagnostic::LintCategory;
use crate::report::WorkspaceReport;
use serde_json::{Value, json};

/// Serialize a `WorkspaceReport` into SARIF 2.1.0 JSON for CI / static-analysis pipelines.
#[must_use]
pub fn to_sarif(report: &WorkspaceReport) -> Value {
    let rules = vec![
        rule_desc(
            LintCategory::HeapAllocation,
            "Direct heap allocation",
            "Expression performs a direct heap allocation.",
        ),
        rule_desc(
            LintCategory::HeapReallocation,
            "Heap reallocation",
            "Expression may reallocate heap memory.",
        ),
        rule_desc(
            LintCategory::HeapDeallocation,
            "Heap deallocation",
            "Expression or drop deallocates heap memory.",
        ),
        rule_desc(
            LintCategory::HeapConditionalAllocation,
            "Conditional heap allocation",
            "Expression may conditionally allocate heap memory.",
        ),
        rule_desc(
            LintCategory::HeapTransitiveAllocation,
            "Transitive heap allocation",
            "Expression transitively allocates heap memory through callees.",
        ),
        rule_desc(
            LintCategory::HeapUnknownEffect,
            "Unknown heap allocation effect",
            "Expression calls an unresolved dynamic dispatch, function pointer, or opaque callee.",
        ),
    ];

    let mut results = Vec::new();
    for crate_rep in &report.crates {
        for diag in &crate_rep.diagnostics {
            let mut full_msg = diag.headline.clone();
            if !diag.witness_tree.is_empty() {
                full_msg.push_str("\n\nAllocation witness:\n");
                full_msg.push_str(&diag.witness_tree);
            }
            if let Some(cond) = &diag.condition {
                full_msg.push('\n');
                full_msg.push_str(cond);
            }
            if let Some(size) = &diag.size {
                full_msg.push('\n');
                full_msg.push_str(size);
            }

            let level = match diag.category {
                LintCategory::HeapDeallocation => "note",
                _ => "warning",
            };

            let uri = diag.span.file.replace('\\', "/");
            results.push(json!({
                "ruleId": diag.category.lint_name(),
                "level": level,
                "message": { "text": full_msg },
                "locations": [{
                    "physicalLocation": {
                        "artifactLocation": { "uri": uri },
                        "region": {
                            "startLine": diag.span.line.max(1),
                            "startColumn": diag.span.col.max(1)
                        }
                    },
                    "logicalLocations": [{
                        "fullyQualifiedName": format!("{}::{}", crate_rep.crate_name, diag.function),
                        "kind": "function"
                    }]
                }],
                "properties": {
                    "crate": crate_rep.crate_name,
                    "callEdges": diag.call_edges,
                    "witness": diag.witness,
                    "witnessLocations": diag.witness_locations,
                    "cold": diag.cold
                }
            }));
        }
    }

    json!({
        "$schema": "https://json.schemastore.org/sarif-2.1.0.json",
        "version": "2.1.0",
        "runs": [{
            "tool": {
                "driver": {
                    "name": "HeapGuard",
                    "version": env!("CARGO_PKG_VERSION"),
                    "informationUri": "https://github.com/heapguard/heapguard",
                    "rules": rules
                }
            },
            "results": results
        }]
    })
}

fn rule_desc(cat: LintCategory, short: &str, full: &str) -> Value {
    json!({
        "id": cat.lint_name(),
        "name": cat.lint_name(),
        "shortDescription": { "text": short },
        "fullDescription": { "text": full }
    })
}
