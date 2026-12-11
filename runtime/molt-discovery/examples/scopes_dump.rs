//! Dump the storage the lowering scope tree gives each name of each scope.
//!
//! Input lines: `<minor>\t<path>`. For each, a header `#\t<path>` and then
//! `REFUSED` (no admitted program source), or one `B\t<type>\t<name>\t<line>`
//! line per scope in depth-first order, each followed by sorted
//! `N\t<name>\t<storage>` lines. Storage is `fast`, `class`, `global`, `cell`
//! (owned by this scope) or `free` (a cell another scope owns), the classes
//! `tests/test_molt_discovery_syntax.py` maps CPython's symtable scopes onto.

use std::collections::BTreeSet;
use std::io::{self, BufRead, Write};

use molt_discovery::closed_world::program::ProgramSource;
use molt_discovery::closed_world::scope::{ScopeId, ScopeKind, ScopeTree, Storage};
use molt_discovery::{Node, TargetMinor, Tree};

fn block(tree: &Tree, scopes: &ScopeTree, id: ScopeId) -> (&'static str, String) {
    let scope = scopes.scope(id);
    let kind = match scope.kind {
        ScopeKind::Module => "module",
        ScopeKind::Function | ScopeKind::Comprehension => "function",
        ScopeKind::Class => "class",
        ScopeKind::Annotation => "annotation",
    };
    let name = match tree.node(scope.node) {
        Node::Module { .. } => "top".to_owned(),
        Node::FunctionDef { name, .. } | Node::ClassDef { name, .. } => name.to_string(),
        Node::Lambda { .. } => "lambda".to_owned(),
        Node::ListComp { .. } => "listcomp".to_owned(),
        Node::SetComp { .. } => "setcomp".to_owned(),
        Node::DictComp { .. } => "dictcomp".to_owned(),
        Node::GeneratorExp { .. } => "genexpr".to_owned(),
        other => other.kind().to_owned(),
    };
    (kind, name)
}

fn storage(scopes: &ScopeTree, id: ScopeId, name: &str) -> &'static str {
    match scopes.storage(id, name) {
        Storage::Fast => "fast",
        Storage::ClassNamespace => "class",
        Storage::Global => "global",
        Storage::Cell(owner) if owner == id => "cell",
        Storage::Cell(_) => "free",
    }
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
        let Some(source) = std::fs::read_to_string(path)
            .ok()
            .and_then(|text| ProgramSource::parse(&text, target).ok())
        else {
            writeln!(out, "REFUSED")?;
            continue;
        };
        let tree = source.tree();
        let scopes = source.lexical_scopes();
        for index in 0..scopes.scopes.len() {
            let id = ScopeId(u32::try_from(index).expect("fewer than 2**32 scopes"));
            let scope = scopes.scope(id);
            let (kind, name) = block(tree, scopes, id);
            let line = match scope.kind {
                ScopeKind::Module => 0,
                _ => tree
                    .position(scope.node)
                    .map_or(0, |position| position.line),
            };
            writeln!(out, "B\t{kind}\t{name}\t{line}")?;
            let declarations = &scope.declarations;
            let mut names: BTreeSet<Box<str>> = scopes.names_used(tree, id);
            names.extend(declarations.bound.iter().cloned());
            names.extend(declarations.globals.iter().cloned());
            if let Some(regions) = &scope.regions {
                names.extend(regions.parameters.iter().cloned());
            }
            for name in names {
                writeln!(out, "N\t{name}\t{}", storage(scopes, id, &name))?;
            }
        }
    }
    Ok(())
}
