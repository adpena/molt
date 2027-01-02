//! Report source admission for each (path, minor) line on stdin.
//!
//! Input lines: `<minor>\t<path>`. Output lines: `<minor>\t<path>\t<verdict>`,
//! where the verdict is `accept`, `syntax` or `unsupported`. The CPython
//! parse-acceptance differential (tests/test_molt_discovery_parse_acceptance.py)
//! compares these verdicts with each target minor's own `ast` parser.

#![allow(clippy::disallowed_methods)] // A probe of a developer. No build runs it.

use std::io::{self, BufRead, Write};

use molt_discovery::{ParseRefusal, TargetMinor, parse_module};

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
        let verdict = match std::fs::read_to_string(path) {
            Err(_) => "unreadable",
            Ok(source) => match parse_module(&source, target) {
                Ok(_) => "accept",
                Err(ParseRefusal::Syntax { .. }) => "syntax",
                Err(ParseRefusal::UnsupportedForTarget { .. }) => "unsupported",
                Err(ParseRefusal::Rule(_)) => "rule",
            },
        };
        writeln!(out, "{minor}\t{path}\t{verdict}")?;
    }
    out.flush()
}
