//! Dump `static_expression_result` (no binding facts) for every expression.
//!
//! Input lines: `<minor>\t<path>`. For each, a header `#\t<path>`, then
//! `REFUSED` or one line per expression, in walk order:
//! `<key> <encoded result>` (encoding shared with
//! `tests/test_molt_discovery_facts.py`).

#![allow(clippy::disallowed_methods)] // A probe of a developer. No build runs it.

use std::io::{self, BufRead, Write};

use molt_discovery::facts::result::{ResultId, Results};
use molt_discovery::value::Scalar;
use molt_discovery::{SourceKey, TargetMinor, Tree, lower, parse_module};

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn key(key: &SourceKey) -> String {
    format!(
        "{},{},{},{},{}",
        key.line, key.col, key.end_line, key.end_col, key.kind
    )
}

fn scalar(value: &Scalar) -> String {
    match value {
        Scalar::None => "None".into(),
        Scalar::Bool(value) => format!("bool:{}", if *value { "True" } else { "False" }),
        Scalar::Int(value) => format!("int:{value:?}"),
        Scalar::Float(value) => format!("float:{:016x}", value.to_bits()),
        Scalar::Complex(real, imag) => {
            format!("complex:{:016x}:{:016x}", real.to_bits(), imag.to_bits())
        }
        Scalar::Str(value) => format!("str:{}", hex(value.as_surrogatepass_bytes())),
        Scalar::Bytes(value) => format!("bytes:{}", hex(value)),
    }
}

fn keys(results: &Results, set: molt_discovery::facts::result::KeySet) -> String {
    let mut out: Vec<String> = results.keys(set).iter().map(key).collect();
    out.sort();
    format!("[{}]", out.join(";"))
}

fn deferred(results: &Results, set: molt_discovery::facts::result::DeferredSet) -> String {
    let mut out: Vec<String> = results
        .deferred_set(set)
        .iter()
        .map(|item| {
            format!(
                "{}@{}@{}",
                key(&item.source),
                item.phase.name(),
                item.argument_call
                    .as_ref()
                    .map_or_else(|| "-".to_string(), key)
            )
        })
        .collect();
    out.sort();
    format!("[{}]", out.join(";"))
}

fn encode(results: &Results, result: ResultId) -> String {
    let data = results.get(result);
    let truth = match data.truth {
        None => "?",
        Some(true) => "T",
        Some(false) => "F",
    };
    let value = data
        .value
        .as_ref()
        .map_or_else(|| "-".into(), |value| scalar(&value.0));
    let mut kinds: Vec<&str> = data.scalar_kinds.iter().map(|kind| kind.name()).collect();
    kinds.sort();
    let items = data.items.map_or_else(
        || "-".into(),
        |items| {
            let list = results.item_list(items);
            let parts: Vec<String> = list
                .iter()
                .map(|item| {
                    format!(
                        "{}{}",
                        if item.expanded { "*" } else { "" },
                        encode(results, item.result)
                    )
                })
                .collect();
            format!("[{}]", parts.join(","))
        },
    );
    let element = data
        .element
        .map_or_else(|| "-".into(), |element| encode(results, element));
    let hooks = |set: Option<_>| set.map_or_else(|| "-".into(), |set| deferred(results, set));
    format!(
        "R({truth}|{value}|{}|{}|{}|{items}|{}|{}|{}|{element}|{:?}|{}|{}|{}|{}|{}|{}|{}|{}|{}|{}|{})",
        data.kind.name(),
        kinds.join("+"),
        u8::from(data.evaluation_required),
        u8::from(data.release_may_call),
        u8::from(data.fresh_container),
        data.length
            .map_or_else(|| "-".into(), |length| length.to_string()),
        data.identities,
        u8::from(data.exposes_module_globals),
        keys(results, data.source_origins),
        keys(results, data.exposed_source_origins),
        deferred(results, data.deferred),
        deferred(results, data.exposed_deferred),
        u8::from(data.deferred_complete),
        hooks(data.attribute_hooks),
        hooks(data.instance_attribute_hooks),
        data.class_call_proofs,
        u8::from(data.publication_release_stable),
        u8::from(data.recursively_stable),
    )
}

fn main() -> io::Result<()> {
    let stdin = io::stdin();
    let mut out = io::BufWriter::new(io::stdout().lock());
    for line in stdin.lock().lines() {
        let line = line?;
        let Some((minor, path)) = line.split_once('\t') else {
            continue;
        };
        let target = minor
            .parse::<u8>()
            .ok()
            .and_then(TargetMinor::from_minor)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, line.clone()))?;
        writeln!(out, "#\t{path}")?;
        let Ok(source) = std::fs::read_to_string(path) else {
            writeln!(out, "REFUSED")?;
            continue;
        };
        let Ok(parsed) = parse_module(&source, target) else {
            writeln!(out, "REFUSED")?;
            continue;
        };
        let tree = lower::lower_module(parsed.parsed.syntax(), &source, parsed.target);
        let mut results = Results::new();
        for node in tree.walk(Tree::ROOT) {
            if !tree.node(node).is_expr() {
                continue;
            }
            let result = results.expression(&tree, node, None);
            writeln!(
                out,
                "{} {}",
                key(&tree.source_key(node)),
                encode(&results, result)
            )?;
        }
    }
    out.flush()
}
