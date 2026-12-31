//! The literal texts that `eval` and `exec` calls hold, compiled into the
//! image with the table that finds them.
//!
//! A text with no row is a refusal when the call runs, never a wrong result.
//! The report names the cause at build time.
use std::collections::BTreeMap;

use molt_backend::source_bodies::{
    TextBody, TextInput, TextRow, emit_text_table, lower_text, reserve_code_symbols,
};
use molt_codegen_abi::module_registry::{RegistryFlag, RegistryKind};
use molt_discovery::closed_world::evaluated_text::TextMode;
use molt_discovery::closed_world::program::{ProgramSource, ProgramSyntax};
use molt_discovery::facts::result::Results;
use molt_discovery::{Node, PythonString, TargetMinor, Tree};
use serde::Serialize;

use super::{Lowered, Refusal, Row, Unit, isolated, lowering_sites, wire};
use crate::backend_process::syntax_facts::{bind_image_source, source_key, text_key};

/// Why one call has no compiled text.
#[derive(Clone, Serialize)]
#[serde(rename_all = "snake_case", tag = "kind", content = "detail")]
pub(super) enum Cause {
    /// The program computes the text.
    Computed,
    /// The text inherits the annotation flag of its caller.
    InheritedFuture,
    /// The text holds a surrogate, so it has no UTF-8 form.
    Encoding,
    /// CPython's compiler refuses the text too.
    Source(String),
    /// The text imports a name that this image may not answer as the file
    /// system does. The solve does not read texts.
    Import(String),
    Lowering(Vec<wire::LoweringSite>),
}

/// One call whose text the image does not hold.
#[derive(Serialize)]
pub(super) struct Miss {
    module: String,
    site: wire::SourceKey,
    #[serde(flatten)]
    cause: Cause,
}

/// Compile each literal text once and give each call its row. The rows of
/// the registry are complete here, so they answer the imports of a text.
pub(super) fn install(
    units: &[Unit<'_>],
    target: TargetMinor,
    lowered: &mut Lowered,
) -> Result<(), Refusal> {
    let mut results = Results::default();
    let mut sites = Vec::new();
    for unit in units {
        let tree = unit.source.tree();
        for site in unit.source.text_sites() {
            let text = if unit.source.future_annotations() {
                Err(Cause::InheritedFuture)
            } else {
                site.literal(&mut results, tree).ok_or(Cause::Computed)
            };
            sites.push((unit, tree.source_key(site.call), site.mode, text));
        }
    }
    let mut bodies = Vec::new();
    let mut compiled: BTreeMap<(TextMode, &PythonString), Result<usize, Cause>> = BTreeMap::new();
    let mut rows = Vec::new();
    for (unit, site, mode, text) in &sites {
        let body = match text {
            Err(cause) => Err(cause.clone()),
            Ok(text) => match compiled.get(&(*mode, text)) {
                Some(body) => body.clone(),
                None => {
                    let body =
                        isolated(unit.name, || Ok(lower(*mode, text, target, &lowered.rows)))?.map(
                            |body| {
                                bodies.push(body);
                                bodies.len() - 1
                            },
                        );
                    compiled.insert((*mode, text), body.clone());
                    body
                }
            }
            .map(|body| (text, body)),
        };
        match body {
            Ok((text, body)) => rows.push(TextRow {
                file: unit.filename,
                site: *site,
                mode: *mode,
                text,
                body,
            }),
            Err(cause) => lowered.text_misses.push(Miss {
                module: unit.name.to_owned(),
                site: source_key(*site),
                cause,
            }),
        }
    }
    if let Some((unit, ..)) = sites.first() {
        emit_text_table(
            unit.source,
            &bodies,
            &rows,
            &mut lowered.next_constant,
            &mut lowered.constants,
        );
    }
    lowered
        .bodies
        .extend(bodies.into_iter().flat_map(|body| body.functions));
    Ok(())
}

fn lower(
    mode: TextMode,
    text: &PythonString,
    target: TargetMinor,
    rows: &[Row],
) -> Result<TextBody, Cause> {
    let text = text.as_utf8().ok_or(Cause::Encoding)?;
    let source = ProgramSyntax::admit_text(text, mode, target)
        .and_then(|syntax| bind_image_source(syntax, &[]))
        .map_err(|refusal| Cause::Source(format!("{refusal:?}")))?;
    if let Some(name) = unanswered_import(&source, rows) {
        return Err(Cause::Import(name));
    }
    let symbol = format!("pytext.{}.{}", mode.name(), text_key(text));
    let reserved = reserve_code_symbols(&source, &format!("{symbol}."))
        .expect("a source is a module with one symbol for each code object");
    let code_symbols = reserved
        .iter()
        .map(|(site, symbol)| (*site, symbol.as_str()))
        .collect();
    lower_text(
        &source,
        mode,
        TextInput {
            symbol: &symbol,
            code_symbols: &code_symbols,
            frame_locals_may_be_written: true,
        },
    )
    .map_err(|refusal| Cause::Lowering(lowering_sites(&source, &refusal)))
}

/// The first import of a text whose answer the rows do not prove. A package
/// may have a submodule on disk that the image left out.
fn unanswered_import(source: &ProgramSource, rows: &[Row]) -> Option<String> {
    let tree = source.tree();
    let row = |name: &str| {
        rows.iter().find(|row| {
            row.name == name
                && (row.init_symbol.is_some() || row.kind == RegistryKind::NamespaceParent)
        })
    };
    let alias = |id| match tree.node(id) {
        Node::Alias { name, .. } => &**name,
        _ => unreachable!("an import lists aliases"),
    };
    tree.walk(Tree::ROOT)
        .into_iter()
        .find_map(|id| match tree.node(id) {
            Node::Import { names, .. } => names
                .iter()
                .map(|&id| alias(id))
                .find(|name| row(name).is_none())
                .map(str::to_owned),
            Node::ImportFrom {
                module,
                names,
                level,
                ..
            } => {
                let module = module.as_deref().unwrap_or_default();
                let Some(owner) = row(module).filter(|_| *level == 0) else {
                    return Some(format!("{}{module}", ".".repeat(*level as usize)));
                };
                if owner.flags & RegistryFlag::Package.mask() == 0 {
                    return None;
                }
                names
                    .iter()
                    .map(|&id| alias(id))
                    .find(|name| {
                        !owner.globals.iter().any(|global| global == name)
                            && row(&format!("{module}.{name}")).is_none()
                    })
                    .map(|name| format!("{module}.{name}"))
            }
            _ => None,
        })
}
