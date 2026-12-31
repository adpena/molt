//! The texts that `eval` and `exec` calls run, compiled into the image with
//! the table that finds them.
//!
//! A text with no row is a refusal when the call runs, never a wrong result.
//! The report names the cause at build time.
use std::collections::{BTreeMap, BTreeSet};

use molt_backend::source_bodies::{
    TextBody, TextInput, TextRow, emit_text_table, lower_text, reserve_code_symbols,
};
use molt_codegen_abi::module_registry::{RegistryFlag, RegistryKind};
use molt_discovery::closed_world::evaluated_text::{
    EvaluatedTexts, InitialNames, Miss as EvaluationMiss, MissCause, TextMode, evaluated_texts,
};
use molt_discovery::closed_world::program::{ProgramSource, ProgramSyntax};
use molt_discovery::closed_world::program_texts::{TextCaller, call_arguments};
use molt_discovery::closed_world::transfer::SourceOrigin;
use molt_discovery::facts::result::Results;
use molt_discovery::{Node, NodeId, PythonString, SourceKey, TargetMinor, Tree};
use serde::Serialize;

use super::{Lowered, Refusal, Row, Unit, isolated, lowering_sites, wire};
use crate::backend_process::syntax_facts::{bind_image_source, source_key, text_key};

/// Why a call may refuse a text when it runs.
#[derive(Clone, Serialize)]
#[serde(rename_all = "snake_case", tag = "kind", content = "detail")]
pub(super) enum Cause {
    /// The build does not know the text. The site is where it stopped.
    Unknown {
        cause: String,
        module: String,
        site: wire::SourceKey,
    },
    /// The text holds a surrogate, so it has no UTF-8 form.
    Encoding,
    /// CPython's compiler refuses the text too.
    Source(String),
    /// The text imports a name that this image may not answer as the file
    /// system does. The solve does not read texts.
    Import(String),
    Lowering(Vec<wire::LoweringSite>),
}

/// One cause at one call.
#[derive(Serialize)]
pub(super) struct Miss {
    module: String,
    site: wire::SourceKey,
    #[serde(flatten)]
    cause: Cause,
}

/// One `eval` or `exec` call, and each text that the build gives it.
pub(super) struct Site {
    /// The place of its module in the plan.
    unit: usize,
    call: SourceKey,
    mode: TextMode,
    texts: BTreeSet<PythonString>,
    /// The module of each cause, by its place in the plan.
    misses: BTreeSet<(usize, EvaluationMiss)>,
}

/// The texts of each call: the literal that it spells, or what a function of
/// the library builds from the constant arguments of a live call. The program
/// compares the whole text, so an answer here needs no proof.
pub(super) fn predict(units: &[Unit<'_>], callers: &[TextCaller]) -> Vec<Site> {
    let mut results = Results::default();
    let mut sites = Vec::new();
    for (at, unit) in units.iter().enumerate() {
        let tree = unit.source.tree();
        let calls = unit.source.text_sites();
        if calls.is_empty() {
            continue;
        }
        let origin = if unit.stdlib {
            SourceOrigin::PinnedLibrary
        } else {
            SourceOrigin::Program
        };
        let names = InitialNames::of(tree);
        let mut evaluated: BTreeMap<NodeId, Vec<(usize, EvaluatedTexts)>> = BTreeMap::new();
        for site in calls {
            let call = tree.source_key(site.call);
            let miss = |cause| (at, EvaluationMiss { span: call, cause });
            let mut row = Site {
                unit: at,
                call,
                mode: site.mode,
                texts: BTreeSet::new(),
                misses: BTreeSet::new(),
            };
            if unit.source.future_annotations() {
                // The runtime has no body with the flag of the caller.
                row.misses.insert(miss(MissCause::InheritedFuture));
            } else if let Some(text) = site.literal(&mut results, tree) {
                row.texts.insert(text);
            } else if let Some(cause) = site.unevaluated(origin) {
                row.misses.insert(miss(cause));
            } else if let Some(function) = site.function() {
                let found = evaluated.entry(function).or_insert_with(|| {
                    evaluate(&mut results, units, (at, &names, function), callers)
                });
                for (owner, found) in &*found {
                    row.misses
                        .extend(found.misses.iter().map(|&miss| (*owner, miss)));
                    row.texts.extend(
                        (found.texts.iter())
                            .filter(|(id, ..)| *id == site.call)
                            .map(|(_, _, text)| text.clone()),
                    );
                }
                if found.is_empty() {
                    row.misses.insert(miss(MissCause::NoCall));
                }
            }
            sites.push(row);
        }
    }
    sites
}

/// What each caller of `function` gives, with the module of its causes.
fn evaluate(
    results: &mut Results,
    units: &[Unit<'_>],
    (at, names, function): (usize, &InitialNames, NodeId),
    callers: &[TextCaller],
) -> Vec<(usize, EvaluatedTexts)> {
    let callee = (units[at].id, function);
    (callers.iter().filter(|row| row.function == callee))
        .filter_map(|row| {
            let (source, call) = row.call;
            // The plan has a refusal for a module that it left out.
            let caller = units.iter().position(|unit| unit.id == source)?;
            let tree = units[caller].source.tree();
            Some(match call_arguments(results, tree, call) {
                Some(arguments) => {
                    let tree = units[at].source.tree();
                    let found = evaluated_texts(results, tree, names, function, &arguments);
                    (at, found)
                }
                None => {
                    let span = tree.source_key(call);
                    let cause = MissCause::UnknownValue;
                    let misses = BTreeSet::from([EvaluationMiss { span, cause }]);
                    let texts = BTreeSet::new();
                    (caller, EvaluatedTexts { texts, misses })
                }
            })
        })
        .collect()
}

/// The facts of the solve that reach a body, for the identity of the image.
/// A text without a UTF-8 form never has one.
pub(super) fn key(sites: &[Site]) -> Vec<(usize, wire::SourceKey, &str, Vec<&str>)> {
    (sites.iter())
        .map(|site| {
            let texts = site.texts.iter().filter_map(PythonString::as_utf8);
            let call = source_key(site.call);
            (site.unit, call, site.mode.name(), texts.collect())
        })
        .collect()
}

/// Compile each text once and give each call its rows. The rows of the
/// registry are complete here, so they answer the imports of a text.
pub(super) fn install(
    units: &[Unit<'_>],
    sites: &[Site],
    target: TargetMinor,
    lowered: &mut Lowered,
) -> Result<(), Refusal> {
    let mut bodies = Vec::new();
    let mut compiled: BTreeMap<(TextMode, &PythonString), Result<usize, Cause>> = BTreeMap::new();
    let mut rows = Vec::new();
    for site in sites {
        let unit = &units[site.unit];
        let mut causes: Vec<Cause> = (site.misses.iter())
            .map(|&(module, miss)| Cause::Unknown {
                cause: format!("{:?}", miss.cause),
                module: units[module].name.to_owned(),
                site: source_key(miss.span),
            })
            .collect();
        for text in &site.texts {
            let key = (site.mode, text);
            if !compiled.contains_key(&key) {
                let body = isolated(unit.name, || {
                    Ok(lower(site.mode, text, target, &lowered.rows))
                })?;
                let body = body.map(|body| {
                    bodies.push(body);
                    bodies.len() - 1
                });
                compiled.insert(key, body);
            }
            match &compiled[&key] {
                Ok(body) => rows.push(TextRow {
                    file: unit.filename,
                    site: site.call,
                    mode: site.mode,
                    text,
                    body: *body,
                }),
                Err(cause) => causes.push(cause.clone()),
            }
        }
        (lowered.text_misses).extend(causes.into_iter().map(|cause| Miss {
            module: unit.name.to_owned(),
            site: source_key(site.call),
            cause,
        }));
    }
    if let Some(unit) = units.first() {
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
