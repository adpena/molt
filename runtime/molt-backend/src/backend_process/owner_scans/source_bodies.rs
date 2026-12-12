use super::{OwnerSession, initializers, wire};
use crate::backend_process::syntax_facts::{content_digest, write_record_bytes};
use crate::backend_process::syntax_facts::{is_sha256, source_key, text_key};
use molt_backend::source_bodies::ModuleImportPolicy;
use molt_backend::source_bodies::{
    BodyRefusal, CallableBodies, RefusedBody, SourceFrameBody, SourceOp, lower_callable_bodies,
};
use molt_discovery::TargetMinor;
use molt_discovery::closed_world::program::ProgramSource;
use molt_discovery::{Node, SourceKey};
use serde::Serialize;
use std::io;
use std::path::Path;

type Key = (u32, u32, u32, u32, &'static str);
type EncodedCapture<'a> = (Key, usize, &'a [(usize, usize)]);

fn encode_key(key: &SourceKey) -> Key {
    (key.line, key.col, key.end_line, key.end_col, key.kind)
}

#[derive(Serialize)]
struct Body<'a> {
    owner: Key,
    parameters: &'a [String],
    reads: Vec<Key>,
    ops: Option<&'a [SourceOp]>,
    locals: &'a [String],
    captures: Vec<EncodedCapture<'a>>,
    frame_without_optional_captures: Option<SourceFrameBody>,
}

#[derive(Serialize)]
struct Record<'a> {
    source_key: &'a str,
    target_minor: u8,
    bodies: Vec<Body<'a>>,
}

fn companion_path(store: &Path, digest: &str) -> std::path::PathBuf {
    store
        .join("callable-bodies")
        .join(&digest[..2])
        .join(format!("{digest}.msgpack"))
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
        let mut modules = std::collections::BTreeSet::new();
        request
            .modules
            .iter()
            .map(|row| {
                let module = row.module.as_str();
                let input = &row.source;
                if module.is_empty()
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
                    hook: selected.import_hook(row.import_hook),
                };
                let bodies = lower_callable_bodies(program, imports);
                let record =
                    store_body_record(store, &input.key, program, &bodies).map_err(|error| {
                        format!("cannot publish callable bodies for {module}: {error}")
                    })?;
                Ok(wire::ProgramCallableResult {
                    module: row.module.clone(),
                    source_key: input.key.clone(),
                    record,
                    refusals: body_refusals(program, &bodies.refused),
                })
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
    if answer.admitted.is_empty() {
        return Ok(None);
    }
    let record = Record {
        source_key,
        target_minor: program.target().minor(),
        bodies: answer
            .admitted
            .iter()
            .map(|body| {
                let frame = body.frame_without_optional_captures();
                Body {
                    owner: encode_key(&body.owner),
                    parameters: &body.parameters,
                    reads: body.reads.iter().map(encode_key).collect(),
                    ops: frame.is_none().then_some(body.ops.as_slice()),
                    locals: &body.locals,
                    captures: body
                        .captures
                        .iter()
                        .map(|site| (encode_key(&site.read), site.alias, site.uses.as_slice()))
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
            node: row.node.map(|id| tree.node(id).into()),
        })
        .collect()
}

fn refusal_kind(cause: BodyRefusal) -> wire::BodyRefusalKind {
    use wire::BodyRefusalKind as Kind;
    match cause {
        BodyRefusal::ExecutionKind => Kind::ExecutionKind,
        BodyRefusal::StatefulCells => Kind::StatefulCells,
        BodyRefusal::StatefulDelegation => Kind::StatefulDelegation,
        BodyRefusal::StatefulProtectedControl => Kind::StatefulProtectedControl,
        BodyRefusal::StatefulCleanupSuspension => Kind::StatefulCleanupSuspension,
        BodyRefusal::StatefulAsyncIteration => Kind::StatefulAsyncIteration,
        BodyRefusal::DeclarationLayout => Kind::DeclarationLayout,
        BodyRefusal::Statement => Kind::Statement,
        BodyRefusal::Expression => Kind::Expression,
        BodyRefusal::NonParameterRead => Kind::NonParameterRead,
        BodyRefusal::CallBinding => Kind::CallBinding,
        BodyRefusal::ImportDecision => Kind::ImportDecision,
        BodyRefusal::CallableImportIntegration => Kind::CallableImportIntegration,
        BodyRefusal::LiteralRepresentation => Kind::LiteralRepresentation,
        BodyRefusal::AmbiguousOwner => Kind::AmbiguousOwner,
        BodyRefusal::ReservedNameWrite => Kind::ReservedNameWrite,
    }
}

/// Serde's snake_case transform must spell CPython's `withitem` as one word.
macro_rules! wire_class {
    (WithItem) => {
        wire::SyntaxNodeKind::Withitem
    };
    ($class:ident) => {
        wire::SyntaxNodeKind::$class
    };
}

macro_rules! wire_classes {
    ($($pattern:pat => $class:ident, $name:expr, $family:ident;)+) => {
        impl From<&Node> for wire::SyntaxNodeKind {
            fn from(node: &Node) -> Self {
                match node { $($pattern => wire_class!($class),)+ }
            }
        }

        impl wire::SyntaxNodeKind {
            pub(super) fn python_name(self) -> &'static str {
                match self { $(wire_class!($class) => $name,)+ }
            }
        }
    };
}
molt_discovery::syntax_node_classes!(wire_classes);
