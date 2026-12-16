//! Dump the storage the lowering scope tree gives each name of each scope.
//!
//! Input lines: `<minor>\t<path>`. For each, a header `#\t<path>` and then
//! `REFUSED` (no admitted program source), or one `B\t<type>\t<name>\t<line>`
//! line per scope in depth-first order, each followed by sorted
//! `N\t<name>\t<storage>` lines. Storage is `fast`, `class`, `global`, `cell`
//! (owned by this scope) or `free` (a cell another scope owns), the classes
//! `tests/test_molt_discovery_syntax.py` maps CPython's symtable scopes onto.
//! An inline list, set or dict comprehension (PEP 709) has no block: its names
//! join its host's block, as in CPython's merged symbol table.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, BufRead, Write};

use molt_discovery::closed_world::program::ProgramSource;
use molt_discovery::closed_world::scope::{ScopeId, ScopeKind, ScopeTree, Storage};
use molt_discovery::{Node, TargetMinor, Tree};

/// One block's names and their storage classes.
type Names = BTreeMap<Box<str>, &'static str>;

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
        other => other.kind().to_string(),
    };
    (kind, name)
}

/// `own` holds the scope and, for an inline comprehension, the scopes its
/// code reads directly up to its host. A read that resolves to one of them
/// takes that scope's own storage of the name: the merged block lists it once.
fn storage(scopes: &ScopeTree, id: ScopeId, name: &str, own: &[ScopeId]) -> &'static str {
    match scopes.storage(id, name) {
        Storage::Fast => "fast",
        Storage::ClassNamespace => "class",
        Storage::Global => "global",
        Storage::Cell(owner) if owner == id => "cell",
        Storage::Cell(owner) if own.contains(&owner) => storage(scopes, owner, name, own),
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
        let inline = |id: ScopeId| {
            matches!(
                tree.node(scopes.scope(id).node),
                Node::ListComp { .. } | Node::SetComp { .. } | Node::DictComp { .. }
            )
        };
        // CPython 3.12+ inlines list, set and dict comprehensions (PEP 709):
        // their names join the host's symbol table, which has no block for
        // them. Each scope maps to the block that lists its names.
        let mut blocks: Vec<(String, ScopeId, Names)> = Vec::new();
        let mut block_of: Vec<usize> = Vec::with_capacity(scopes.scopes.len());
        for index in 0..scopes.scopes.len() {
            let id = ScopeId(u32::try_from(index).expect("fewer than 2**32 scopes"));
            let scope = scopes.scope(id);
            let declarations = &scope.declarations;
            let mut names: BTreeSet<Box<str>> = scopes.names_used(tree, id);
            names.extend(declarations.bound.iter().cloned());
            names.extend(declarations.globals.iter().cloned());
            if let Some(regions) = &scope.regions {
                names.extend(regions.parameters.iter().cloned());
            }
            let host = scope
                .parent
                .filter(|_| inline(id))
                .map(|parent| block_of[parent.index()]);
            let Some(host) = host else {
                let (kind, name) = block(tree, scopes, id);
                let line = match scope.kind {
                    ScopeKind::Module => 0,
                    _ => tree
                        .position(scope.node)
                        .map_or(0, |position| position.line),
                };
                let own = [id];
                let names = names
                    .into_iter()
                    .map(|name| {
                        let class = storage(scopes, id, &name, &own);
                        (name, class)
                    })
                    .collect();
                block_of.push(blocks.len());
                blocks.push((format!("B\t{kind}\t{name}\t{line}"), id, names));
                continue;
            };
            block_of.push(host);
            let host_scope = blocks[host].1;
            let mut own = vec![id];
            let mut current = scope.parent;
            while let Some(parent) = current {
                own.push(parent);
                if parent == host_scope {
                    break;
                }
                current = scopes.scope(parent).parent;
            }
            let module_host = scopes.scope(host_scope).kind == ScopeKind::Module;
            for name in names {
                // A module block lists bound names only (see the test), and
                // every module name is a global.
                if module_host && !declarations.bound.contains(&name) {
                    continue;
                }
                let class = if module_host {
                    "global"
                } else {
                    storage(scopes, id, &name, &own)
                };
                // CPython keeps one slot per name in the merged block, saved and
                // restored around the comprehension: a cell the comprehension
                // owns makes the host's name a cell.
                let entry = blocks[host].2.entry(name).or_insert(class);
                if class == "cell" {
                    *entry = class;
                }
            }
        }
        for (header, _, names) in blocks {
            writeln!(out, "{header}")?;
            for (name, class) in names {
                writeln!(out, "N\t{name}\t{class}")?;
            }
        }
    }
    Ok(())
}
