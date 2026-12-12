use super::*;
use crate::backend_process::syntax_facts::source_key;
use crate::backend_process::syntax_facts::{content_digest, write_record_bytes};
use molt_backend::source_bodies::{
    BodyRefusal, CallableBodies, RefusedBody, SourceFrameBody, SourceOp, lower_callable_bodies,
};
use molt_discovery::Node;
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
    dynamic_receivers: &'a [usize],
    max_call_stack: usize,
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

pub(in crate::backend_process) fn usable_receipt(
    store: &Path,
    source_key: &str,
    body: &wire::StoredSourceBody,
) -> bool {
    body.source_key == source_key
        && body.size > 0
        && is_sha256(&body.digest)
        && !companion_path(store, &body.digest)
            .with_extension("repair")
            .is_file()
}

pub(in crate::backend_process) fn store_body_record(
    path: &Path,
    source_key: &str,
    prepared: &PreparedSource,
    answer: &CallableBodies,
) -> io::Result<Option<wire::StoredSourceBody>> {
    if answer.admitted.is_empty() {
        return Ok(None);
    }
    let record = Record {
        source_key,
        target_minor: prepared.program.target().minor(),
        bodies: answer
            .admitted
            .iter()
            .map(|body| {
                let frame = body.frame_without_optional_captures();
                Body {
                    owner: encode_key(&body.owner),
                    parameters: &body.parameters,
                    reads: body.reads.iter().map(encode_key).collect(),
                    dynamic_receivers: &body.dynamic_receivers,
                    max_call_stack: body.max_call_stack,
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
    let _ = std::fs::remove_file(path.with_extension("repair"));
    Ok(Some(wire::StoredSourceBody {
        source_key: source_key.into(),
        size: bytes.len() as u64,
        digest,
    }))
}

/// Lower every callable body of one prepared source once.
pub(in crate::backend_process) fn lower_bodies(prepared: &PreparedSource) -> CallableBodies {
    lower_callable_bodies(&prepared.program)
}

/// The wire rows for the bodies lowering refused: the census in the build diagnostics.
pub(in crate::backend_process) fn body_refusals(
    prepared: &PreparedSource,
    refused: &[RefusedBody],
) -> Vec<wire::SourceBodyRefusal> {
    let tree = prepared.program.tree();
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
