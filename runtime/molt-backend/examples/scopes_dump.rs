//! Compare executable storage and every implicit evaluator against CPython.
#![allow(clippy::disallowed_methods)] // A probe of a developer. No build runs it.

use molt_discovery::closed_world::program::ProgramSource;
use std::io::{self, BufRead, Write};

use molt_backend::source_bodies::NameOperation;
use molt_discovery::closed_world::program::ProgramSyntax;
use molt_discovery::symtable::{Block, Scope, Storage, SymbolTable};
use molt_discovery::{Node, ParseRefusal, TargetMinor};

fn category(storage: Storage<usize>, id: usize) -> &'static str {
    match storage {
        Storage::Global => "global",
        Storage::Fast => "fast",
        Storage::ClassNamespace => "class",
        Storage::Cell(owner) | Storage::TypeParameterCell(owner) if owner == id => "cell",
        Storage::Cell(_) | Storage::TypeParameterCell(_) => "free",
        Storage::UnresolvedOwner => "unclassified",
    }
}

fn frame(out: &mut impl Write, source: &ProgramSource, id: usize) -> io::Result<()> {
    let table = source.lexical_scopes().symbols();
    let entry = table.entry(id);
    let implicit;
    let code_name = match entry.block() {
        Block::Module => "<module>".to_owned(),
        Block::TypeParameters => format!("<generic parameters of {}>", entry.name()),
        _ => entry.name().to_owned(),
    };
    // Do not substitute the unordered symbol-table projection when a
    // body or evaluator is missing its physical layout.
    let (cells, free, variables) = if let Some(node) = table.code_owner(id) {
        let Some(layout) = source.code_name_layout(node) else {
            return writeln!(out, "NO_FRAME\t{id}\t{code_name}");
        };
        (layout.cellvars, layout.freevars, layout.variables)
    } else if let Some(node) = table.evaluator_owner(id) {
        let Some(info) = source.type_evaluator(node) else {
            return writeln!(out, "NO_FRAME\t{id}\t{code_name}");
        };
        (
            info.cellvars.iter().map(AsRef::as_ref).collect(),
            info.freevars.iter().map(AsRef::as_ref).collect(),
            (source.target().minor() >= 14)
                .then_some(if entry.block() == Block::Annotation {
                    "format"
                } else {
                    molt_discovery::symtable::TYPE_FORMAT
                })
                .into_iter()
                .chain(info.variables.iter().map(AsRef::as_ref))
                .collect(),
        )
    } else if entry.block() == Block::TypeParameters {
        let Some(layout) = source
            .type_parameter_owners()
            .find(|&owner| table.type_parameter_block(owner) == Some(id))
            .and_then(|owner| source.type_parameter_scope(owner))
            .map(|plan| plan.code)
        else {
            return writeln!(out, "NO_FRAME\t{id}\t{code_name}");
        };
        (layout.cellvars, layout.freevars, layout.variables)
    } else {
        implicit = table.closure_names(id);
        (
            implicit.0.iter().map(AsRef::as_ref).collect(),
            implicit.1.iter().map(AsRef::as_ref).collect(),
            table
                .symbol_scopes(id)
                .filter_map(|(name, scope)| (scope == Some(Scope::Local)).then_some(name))
                .collect(),
        )
    };
    writeln!(
        out,
        "F\t{id}\t{}\t{}\t{}\t{}",
        code_name,
        cells.join(","),
        free.join(","),
        variables.join(",")
    )?;

    Ok(())
}

fn blocks(out: &mut impl Write, source: &ProgramSource, id: usize, depth: usize) -> io::Result<()> {
    let table = source.lexical_scopes().symbols();
    let entry = table.entry(id);
    frame(out, source, id)?;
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
    let mut rows: Vec<_> = table.bindings(id).collect();
    rows.sort_by_key(|(name, _)| *name);
    for (name, access) in rows {
        let kind = category(access.storage, id);
        writeln!(out, "Y\t{name}\t{kind}")?;
    }
    for &child in table.children(id) {
        blocks(out, source, child, depth + 1)?;
    }
    Ok(())
}

fn write_bindings(out: &mut impl Write, source: &ProgramSource) -> io::Result<()> {
    let scopes = source.lexical_scopes();
    let table = scopes.symbols();
    let tree = source.tree();
    let sites = table
        .occurrences()
        .filter(|&(node, _, _)| matches!(tree.node(node), Node::Name { .. }))
        .count();
    writeln!(out, "S\t{sites}")?;
    blocks(out, source, SymbolTable::TOP, 0)?;
    for id in table.detached_evaluators() {
        frame(out, source, id)?;
    }
    for (node, block, _) in table.occurrences() {
        let pos = tree.position(node).ok_or(io::ErrorKind::InvalidData)?;
        let access = table.resolve(node);
        let inactive =
            table.evaluation(node) == Some(molt_discovery::symtable::Evaluation::DeclarationOnly);
        let storage = access.storage;
        if !matches!(tree.node(node), Node::Name { .. }) {
            let kind = category(storage, block);
            writeln!(
                out,
                "D\t{}\t{}\t{}\t{}\t{kind}",
                pos.line, pos.col, pos.end_line, pos.end_col
            )?;
            continue;
        }
        writeln!(
            out,
            "Z\t{}\t{}\t{}\t{}\t{}",
            pos.line,
            pos.col,
            pos.end_line,
            pos.end_col,
            table.owner_block(block).unwrap()
        )?;
        let Node::Name { ctx, .. } = tree.node(node) else {
            unreachable!()
        };
        let opcode = if inactive {
            "DECLARATION"
        } else {
            match NameOperation::lower(access, *ctx) {
                NameOperation::Fast => "FAST",
                NameOperation::Deref => "DEREF",
                NameOperation::FromDictOrDeref => "FROM_DICT_OR_DEREF",
                NameOperation::Name => "NAME",
                NameOperation::FromDictOrGlobals => "FROM_DICT_OR_GLOBALS",
                NameOperation::Global => "GLOBAL",
                NameOperation::Unresolved => "UNRESOLVED",
            }
        };
        if let Some(depth) = table.cell_depth(node) {
            writeln!(
                out,
                "C\t{}\t{}\t{}\t{}\t{}",
                pos.line, pos.col, pos.end_line, pos.end_col, depth
            )?;
        }
        writeln!(
            out,
            "N\t{}\t{}\t{}\t{}\t{}",
            pos.line, pos.col, pos.end_line, pos.end_col, opcode
        )?;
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
        let source = std::fs::read_to_string(path)?;
        let syntax = match ProgramSyntax::parse(&source, target) {
            Ok(syntax) => syntax,
            Err(error) => {
                let message = match error {
                    ParseRefusal::Syntax { message, .. }
                    | ParseRefusal::UnsupportedForTarget { message, .. } => message,
                    ParseRefusal::Rule(refusal) => format!("{:?}", refusal.rule),
                };
                writeln!(out, "PARSE\t{}", message.replace('\n', "\\n"))?;
                continue;
            }
        };
        match syntax.into_canonical().into_program() {
            Err(error) => writeln!(out, "NONE\t{}", error.1.message)?,
            Ok(source) => write_bindings(&mut out, &source)?,
        }
    }
    Ok(())
}
