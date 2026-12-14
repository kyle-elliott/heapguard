//! The SARIF 2.1.0 form of a workspace report.

use crate::diagnostic::LintCategory;
use crate::report::WorkspaceReport;
use serde_json::{Value, json};

/// Serialize a `WorkspaceReport` into SARIF 2.1.0 JSON for CI / static-analysis pipelines.
#[must_use]
pub fn to_sarif(report: &WorkspaceReport) -> Value {
    let rules: Vec<Value> = LintCategory::ALL
        .into_iter()
        .map(|cat| {
            json!({
                "id": cat.lint_name(),
                "name": cat.lint_name(),
                "shortDescription": { "text": cat.short_description() },
                "fullDescription": { "text": cat.full_description() }
            })
        })
        .collect();

    let mut results = Vec::new();
    for crate_rep in &report.crates {
        for entry in &crate_rep.diagnostics {
            let diag = &entry.diagnostic;
            // The headline, a blank line, and each note on lines of its own.
            let mut full_msg = diag.headline.clone();
            for (idx, note) in diag.notes().enumerate() {
                full_msg.push_str(if idx == 0 { "\n\n" } else { "\n" });
                full_msg.push_str(&note);
            }

            let uri = entry.span.file.replace('\\', "/");
            results.push(json!({
                "ruleId": diag.category.lint_name(),
                "level": diag.category.sarif_level(),
                "message": { "text": full_msg },
                "locations": [{
                    "physicalLocation": {
                        "artifactLocation": { "uri": uri },
                        "region": {
                            "startLine": entry.span.line.max(1),
                            "startColumn": entry.span.col.max(1)
                        }
                    },
                    "logicalLocations": [{
                        "fullyQualifiedName": format!("{}::{}", crate_rep.crate_name, entry.function),
                        "kind": "function"
                    }]
                }],
                "properties": {
                    "crate": crate_rep.crate_name,
                    "callEdges": diag.call_edges,
                    "witness": entry.witness,
                    "witnessLocations": entry.witness_locations,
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
                    "informationUri": env!("CARGO_PKG_REPOSITORY"),
                    "rules": rules
                }
            },
            "results": results
        }]
    })
}
