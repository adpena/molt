//! Dump each admitted module's namespace declarations.
//!
//! Input lines: `<minor>\t<path>`. For each, a header `#\t<path>` and then
//! `REFUSED` (no parse), `NONE` (the symbol table refuses it), or sorted
//! lines `U <name>` (universe), `I <name>` (initializer bindings),
//! `S <line>` (isolate spawn line) and `C <key> <name>` (callables).
//! With `--bindings`, each scope is emitted in preorder with its depth, kind,
//! name, and the resolved scope of each symbol.

use std::io::{self, BufRead, Write};

use molt_discovery::symtable::{self, Block, Scope, SymbolTable};
use molt_discovery::{TargetMinor, lower, module_names, parse_module};

fn write_bindings(
    out: &mut impl Write,
    table: &SymbolTable,
    id: usize,
    depth: usize,
) -> io::Result<()> {
    let entry = table.entry(id);
    let block = match entry.block() {
        Block::Module => "module",
        Block::Function => "function",
        Block::Class => "class",
        Block::Annotation => "annotation",
        Block::TypeVariable => "type variable",
        Block::TypeAlias => "type alias",
        Block::TypeParameters => "type parameters",
    };
    writeln!(out, "B\t{depth}\t{block}\t{}", entry.name())?;
    let mut names: Vec<_> = entry.names().collect();
    names.sort_unstable();
    for name in names {
        let scope = match entry.scope(name) {
            Some(Scope::Local) => "local",
            Some(Scope::GlobalExplicit) => "global explicit",
            Some(Scope::GlobalImplicit) => "global implicit",
            Some(Scope::Free) => "free",
            Some(Scope::Cell) => "cell",
            None => "unclassified",
        };
        writeln!(out, "N\t{name}\t{scope}")?;
    }
    for &child in table.children(id) {
        write_bindings(out, table, child, depth + 1)?;
    }
    Ok(())
}

fn main() -> io::Result<()> {
    let bindings = std::env::args().nth(1).as_deref() == Some("--bindings");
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
        if bindings {
            match symtable::build(&tree, target) {
                Ok(table) => write_bindings(&mut out, &table, SymbolTable::TOP, 0)?,
                Err(_) => writeln!(out, "NONE")?,
            }
            continue;
        }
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
