//! The raw namespace summary against recorded Python summaries (HF-938 Q1).
//!
//! `tests/fixtures/molt_discovery/namespace_summaries.jsonl` holds one case
//! per line after a header: a source text, its target minor, package and
//! native support roots, and the summary the deleted Python producer
//! (`python_namespace_summary`, recorded at the header's revision) gave it,
//! encoded as `O`/`R`/`N`/`W` lines. The corpus is every Ruff parser case and
//! the standard-library sources that cover each construct and row field.
//! A vector changes only with a stated reason in its commit.

use std::io::{BufRead, BufReader};
use std::path::PathBuf;

use crate::namespace_summary::{NamespaceSummary, WriteRow, namespace_summary};
use crate::{SourceKey, TargetMinor, canonical, lower, parse_module, support_slice};
use serde_json::Value;

fn hex(value: &str) -> String {
    value.bytes().map(|byte| format!("{byte:02x}")).collect()
}

fn text(value: &Option<Box<str>>) -> String {
    value
        .as_deref()
        .map_or_else(|| "-".into(), |value| format!("s{}", hex(value)))
}

fn key(key: &Option<SourceKey>) -> String {
    key.map_or_else(
        || "-".into(),
        |key| {
            format!(
                "{},{},{},{},{}",
                key.line, key.col, key.end_line, key.end_col, key.kind
            )
        },
    )
}

fn row(row: &WriteRow) -> String {
    let bound = row.key_bound.as_ref().map_or_else(
        || "-".into(),
        |bound| {
            format!(
                "s{}:s{}:{}",
                hex(&bound.prefix),
                hex(&bound.suffix),
                bound.minimum
            )
        },
    );
    let initialized: Vec<String> = row
        .initialized
        .iter()
        .map(|name| format!("s{}", hex(name)))
        .collect();
    let borrows: Vec<String> = row
        .borrowed_if
        .iter()
        .map(|(call, position)| format!("{}@{position}", key(&Some(*call))))
        .collect();
    format!(
        "W {}|{}|{}|{}|{}|{}|{}|[{}]|{}|[{}]",
        text(&row.module),
        text(&row.name),
        row.construct.name(),
        row.line,
        key(&row.source_owner),
        key(&row.source_site),
        bound,
        initialized.join(","),
        key(&row.key_source),
        borrows.join(";"),
    )
}

fn lines(summary: &NamespaceSummary) -> Vec<String> {
    let mut out = vec![match &summary.own_names {
        None => "O -".to_string(),
        Some(names) => {
            let names: Vec<String> = names.iter().map(|name| format!("s{}", hex(name))).collect();
            format!("O [{}]", names.join(","))
        }
    }];
    out.push(format!("R {}", summary.own_reflection_line));
    out.push(format!("N {}", summary.own_namespace_line));
    out.extend(summary.foreign_writes.iter().map(row));
    out
}

fn fixture() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/molt_discovery/namespace_summaries.jsonl")
}

#[test]
fn rust_summaries_equal_recorded_python_summaries() {
    let file = std::fs::File::open(fixture()).expect("the namespace vector fixture exists");
    let mut reader = BufReader::new(file).lines();
    let header: Value =
        serde_json::from_str(&reader.next().expect("a header").expect("utf-8")).expect("json");
    assert_eq!(
        header["schema"],
        "molt.discovery-vectors.namespace-summary.v1"
    );
    let mut cases = 0;
    let mut mismatched = Vec::new();
    for line in reader {
        let case: Value = serde_json::from_str(&line.expect("utf-8")).expect("json");
        let name = case["name"].as_str().expect("name");
        let minor = u8::try_from(case["minor"].as_u64().expect("minor")).expect("a small minor");
        let target = TargetMinor::from_minor(minor).expect("a supported minor");
        let source = case["text"].as_str().expect("text");
        let package = case["package"].as_str();
        let roots: Vec<Box<str>> = case["roots"]
            .as_array()
            .expect("roots")
            .iter()
            .map(|root| root.as_str().expect("root").into())
            .collect();
        let expected: Vec<String> = case["expected"]
            .as_array()
            .expect("expected")
            .iter()
            .map(|line| line.as_str().expect("line").to_string())
            .collect();
        // A recorded case the producer cannot answer fails: no case returns early.
        let parsed =
            parse_module(source, target).unwrap_or_else(|refusal| panic!("{name}: {refusal:?}"));
        let mut tree = lower::lower_module(parsed.parsed.syntax(), source, parsed.target);
        canonical::canonicalize(&mut tree);
        if !roots.is_empty() {
            support_slice::prune_support_slice(&mut tree, &roots)
                .unwrap_or_else(|missing| panic!("{name}: missing roots {missing:?}"));
        }
        let actual = lines(&namespace_summary(&tree, package, target));
        if actual != expected {
            mismatched.push(name.to_string());
        }
        cases += 1;
    }
    assert!(
        cases > 400,
        "the fixture holds the recorded corpus ({cases} cases)"
    );
    assert!(
        mismatched.is_empty(),
        "{} of {cases} cases differ: {mismatched:?}",
        mismatched.len()
    );
}
