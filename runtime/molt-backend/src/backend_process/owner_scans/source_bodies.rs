use super::{OwnerSession, initializers, wire};
use crate::backend_process::syntax_facts::{content_digest, write_record_bytes};
use crate::backend_process::syntax_facts::{is_sha256, source_key, text_key};
use molt_backend::source_bodies::ModuleImportPolicy;
use molt_backend::source_bodies::{
    AllocationRows, BodyRefusal, CallableBodies, FieldRows, RefusedBody, SourceFrameBody, SourceOp,
    lower_callable_bodies, valid_global_layout,
};
use molt_discovery::TargetMinor;
use molt_discovery::closed_world::program::ProgramSource;
use molt_discovery::{Node, SourceKey};
use serde::Serialize;
use std::io::{self, Read};
use std::path::Path;
use std::sync::Arc;

type Key = (u32, u32, u32, u32, &'static str);
type EncodedCall<'a> = (
    usize,
    Key,
    Key,
    &'a str,
    Option<usize>,
    Option<AllocationRows<'a>>,
);
type EncodedField<'a> = (usize, Option<Key>, &'a str, FieldRows<'a>);
type EncodedCapture<'a> = (Key, usize, &'a [(usize, usize)]);

#[derive(Serialize)]
struct Body<'a> {
    owner: Key,
    parameters: &'a [String],
    reads: Vec<Key>,
    ops: Option<&'a [SourceOp]>,
    locals: &'a [String],
    captures: Vec<EncodedCapture<'a>>,
    frame_without_optional_captures: Option<SourceFrameBody>,
    nested: Option<&'a molt_backend::source_bodies::NestedBody>,
    calls: Vec<EncodedCall<'a>>,
    fields: Vec<EncodedField<'a>>,
}

#[derive(Serialize)]
struct Record<'a> {
    source_key: &'a str,
    target_minor: u8,
    live_frame: bool,
    bodies: Vec<Body<'a>>,
    tuples: Vec<(Key, u32)>,
}

fn companion_path(store: &Path, digest: &str) -> std::path::PathBuf {
    store
        .join("callable-bodies")
        .join(&digest[..2])
        .join(format!("{digest}.msgpack"))
}

pub(super) struct PublishedCallables {
    context: wire::ProgramInitializerContext,
    imports: initializers::ImportInputs,
    result: wire::ProgramCallableResult,
}

impl PublishedCallables {
    // A publication includes refusals, which have no positive dependency
    // proof. Require identical import inputs and verify the record at the
    // requesting store, even if the source has not changed.
    fn available(&self, store: &Path) -> bool {
        let Some(record) = &self.result.record else {
            return true;
        };
        let mut bytes = Vec::new();
        std::fs::File::open(companion_path(store, &record.digest))
            .and_then(|file| {
                file.take(record.size.saturating_add(1))
                    .read_to_end(&mut bytes)
            })
            .is_ok_and(|n| n as u64 == record.size && content_digest(&bytes) == record.digest)
    }
}

impl OwnerSession {
    /// Called after the initializer batch. A held initializer already owns
    /// all of its declarations. Lower only the remaining source revisions.
    pub(super) fn publish_callables(
        &mut self,
        target: TargetMinor,
        request: Option<&wire::ProgramCallables>,
    ) -> Result<Vec<wire::ProgramCallableResult>, String> {
        let Some(request) = request else {
            return Ok(Vec::new());
        };
        let store = Path::new(&request.store);
        if !store.is_absolute() {
            return Err("callable bodies require an absolute store".into());
        }
        let fixed_rows = initializers::fixed_imports(&request.fixed_imports)?;
        let fixed: Arc<[_]> = request.fixed_imports.clone().into();
        let mut modules = std::collections::BTreeSet::new();
        request
            .modules
            .iter()
            .map(|row| {
                let module = row.context.module.as_str();
                let input = &row.source;
                if module.is_empty()
                    || !valid_global_layout(&row.context.global_layout)
                    || !modules.insert(module)
                    || !is_sha256(&input.key)
                    || input
                        .text
                        .as_ref()
                        .is_some_and(|text| text_key(text) != input.key)
                {
                    return Err(format!("invalid callable source for {module}"));
                }
                let selected = self.lowering_source(module, input, target)?;
                let program = &selected.source;
                let imports = ModuleImportPolicy {
                    fixed_rows: &fixed_rows,
                    hook: selected.import_hook(row.context.import_hook),
                };
                let prior = selected
                    .products
                    .callables
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone();
                if let Some(prior) = prior
                    && prior.context == row.context
                    && prior.result.source_key == input.key
                    && prior.imports.matches(imports.hook, &fixed)
                    && prior.available(store)
                {
                    return Ok(prior.result.clone());
                }
                // A declaration issued here may sit beside symbols allocated by
                // the ordinary module owner. Use a separate local name space
                // that no identifier in source can occupy.
                let prefix = format!("{}$", row.context.function_prefix);
                let symbols = initializers::reserve(program, &prefix)
                    .ok_or_else(|| format!("cannot reserve source symbols for {module}"))?;
                let code_symbols = symbols
                    .iter()
                    .map(|(site, symbol)| (*site, symbol.as_str()))
                    .collect();
                let input_context =
                    initializers::lowering_input(&row.context, &code_symbols, imports);
                let bodies = lower_callable_bodies(program, &input_context);
                let record =
                    store_body_record(store, &input.key, program, &bodies).map_err(|error| {
                        format!("cannot publish callable bodies for {module}: {error}")
                    })?;
                let result = wire::ProgramCallableResult {
                    module: row.context.module.clone(),
                    source_key: input.key.clone(),
                    record,
                    refusals: body_refusals(program, &bodies.refused),
                };
                *selected
                    .products
                    .callables
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) =
                    Some(Arc::new(PublishedCallables {
                        context: row.context.clone(),
                        imports: initializers::ImportInputs {
                            hook: imports.hook,
                            fixed: Arc::clone(&fixed),
                        },
                        result: result.clone(),
                    }));
                Ok(result)
            })
            .collect()
    }
}

fn store_body_record(
    path: &Path,
    source_key: &str,
    program: &ProgramSource,
    answer: &CallableBodies,
) -> io::Result<Option<wire::StoredSourceBody>> {
    let constants = program.tuple_constants();
    if answer.admitted.is_empty() && constants.rows().is_empty() {
        return Ok(None);
    }
    let record = Record {
        source_key,
        target_minor: program.target().minor(),
        live_frame: answer.live_frame,
        // Argument lists have no independent source coordinates. Their
        // owning declaration identifies a constant defaults tuple.
        tuples: program
            .tree()
            .walk(molt_discovery::Tree::ROOT)
            .into_iter()
            .filter_map(|owner| {
                let site = match program.tree().node(owner) {
                    Node::FunctionDef { args, .. } | Node::Lambda { args, .. } => *args,
                    Node::Tuple { .. } | Node::ImportFrom { .. } => owner,
                    _ => return None,
                };
                Some((
                    program.tree().source_key(owner).coordinates(),
                    constants.at(site)?.index(),
                ))
            })
            .collect(),
        bodies: answer
            .admitted
            .iter()
            .map(|body| {
                let frame = body.frame_without_optional_captures();
                Body {
                    owner: body.owner.coordinates(),
                    parameters: &body.parameters,
                    reads: body
                        .reads
                        .iter()
                        .copied()
                        .map(SourceKey::coordinates)
                        .collect(),
                    ops: (frame.is_none() && body.nested.is_none()).then_some(body.ops.as_slice()),
                    nested: body.nested.as_deref(),
                    calls: body
                        .calls
                        .iter()
                        .map(|site| {
                            (
                                site.row,
                                site.call.coordinates(),
                                site.read.coordinates(),
                                site.binding.as_str(),
                                site.positional,
                                site.positional
                                    .map(|_| AllocationRows(site, &body.ops[site.row])),
                            )
                        })
                        .collect(),
                    fields: body
                        .fields
                        .iter()
                        .map(|site| {
                            (
                                site.row,
                                site.constructor.map(SourceKey::coordinates),
                                site.attribute.as_str(),
                                FieldRows(site, &body.ops[site.row]),
                            )
                        })
                        .collect(),
                    locals: &body.locals,
                    captures: body
                        .captures
                        .iter()
                        .map(|site| (site.read.coordinates(), site.alias, site.uses.as_slice()))
                        .collect(),
                    frame_without_optional_captures: frame,
                }
            })
            .collect(),
    };
    let bytes = rmp_serde::to_vec(&record).map_err(io::Error::other)?;
    let digest = content_digest(&bytes);
    let path = companion_path(path, &digest);
    write_record_bytes(&path, &bytes)?;
    Ok(Some(wire::StoredSourceBody {
        source_key: source_key.into(),
        size: bytes.len() as u64,
        digest,
    }))
}

fn body_refusals(program: &ProgramSource, refused: &[RefusedBody]) -> Vec<wire::SourceBodyRefusal> {
    let tree = program.tree();
    refused
        .iter()
        .map(|row| wire::SourceBodyRefusal {
            owner: source_key(row.owner),
            cause: refusal_kind(row.cause),
            node: row.node.map(|id| node_kind(tree.node(id))),
        })
        .collect()
}

fn refusal_kind(cause: BodyRefusal) -> wire::BodyRefusalKind {
    use wire::BodyRefusalKind as Kind;
    match cause {
        BodyRefusal::ExecutionKind => Kind::ExecutionKind,
        BodyRefusal::DeclarationLayout => Kind::DeclarationLayout,
        BodyRefusal::Statement => Kind::Statement,
        BodyRefusal::Expression => Kind::Expression,
        BodyRefusal::NonParameterRead => Kind::NonParameterRead,
        BodyRefusal::CallBinding => Kind::CallBinding,
        BodyRefusal::ImportDecision => Kind::ImportDecision,
        BodyRefusal::Closure => Kind::Closure,
        BodyRefusal::AmbiguousOwner => Kind::AmbiguousOwner,
        BodyRefusal::ReservedNameWrite => Kind::ReservedNameWrite,
    }
}

/// The typed wire projection of the discovery tree's CPython class.
fn node_kind(node: &Node) -> wire::SyntaxNodeKind {
    macro_rules! variant {
        ($($class:ident = $name:literal $(=> $family:ident $pattern:pat)?,)+) => {
            match node { $($($pattern => wire::SyntaxNodeKind::$class,)?) + }
        };
    }
    molt_discovery::source_classes!(variant)
}
