//! Dump each admitted module's namespace declarations.
//!
//! Input lines: `<minor>\t<path>`. For each, a header `#\t<path>` and then
//! `REFUSED` (no parse), `NONE` (the symbol table refuses it), or sorted
//! lines `U <name>` (universe), `I <name>` (initializer bindings),
//! `S <line>` (isolate spawn line) and `C <key> <name>` (callables).

use std::io::{self, BufRead, Write};

use molt_discovery::{TargetMinor, lower, module_names, parse_module};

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
        match module_names(&tree, target) {
            None => writeln!(out, "NONE")?,
            Some(names) => {
                for name in &names.universe {
                    writeln!(out, "U {name}")?;
                }
                for name in &names.initializer_bindings {
                    writeln!(out, "I {name}")?;
                }
                if let Some(line) = names.isolate_spawn_line {
                    writeln!(out, "S {line}")?;
                }
                for (key, name) in &names.callable_candidates {
                    writeln!(
                        out,
                        "C {},{},{},{},{} {name}",
                        key.line, key.col, key.end_line, key.end_col, key.kind
                    )?;
                }
            }
        }
    }
    out.flush()
}
