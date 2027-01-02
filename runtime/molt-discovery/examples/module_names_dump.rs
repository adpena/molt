//! Dump each admitted module's namespace declarations.
//!
//! Input lines: `<minor>\t<path>`. For each, a header `#\t<path>` and then
//! `REFUSED` (no parse), `NONE` and the symbol-table diagnostic, or sorted
//! lines `U <name>` (universe), `I <name>` (initializer bindings),
//! `S <line>` (isolate spawn line) and `C <key> <name>` (callables).
//! Each scope also contributes its depth, kind, name and symbol scopes.

#![allow(clippy::disallowed_methods)] // A probe of a developer. No build runs it.

use std::io::{self, BufRead, Write};

use molt_discovery::TargetMinor;
use molt_discovery::closed_world::program::ProgramSyntax;
use molt_discovery::symtable::{Block, Scope, SymbolTable};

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
    let mut names: Vec<_> = table.symbol_scopes(id).collect();
    names.sort_unstable_by_key(|(name, _)| *name);
    for (name, row) in names {
        let scope = match row {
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
        let Ok(syntax) = ProgramSyntax::parse(&source, target) else {
            writeln!(out, "REFUSED")?;
            continue;
        };
        let table = match syntax.symbol_table() {
            Ok(table) => table,
            Err(error) => {
                writeln!(out, "NONE\t{}", error.message)?;
                continue;
            }
        };
        let names = syntax
            .declarations()
            .expect("the source admitted its symbols");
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
        write_bindings(&mut out, table, SymbolTable::TOP, 0)?;
    }
    out.flush()
}
