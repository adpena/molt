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
            node: row.node.map(|id| node_kind(tree.node(id))),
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

/// A node's CPython class on the wire; the arms follow `Node::kind`.
fn node_kind(node: &Node) -> wire::SyntaxNodeKind {
    match node {
        Node::Module { .. } => wire::SyntaxNodeKind::Module,
        Node::FunctionDef {
            is_async: false, ..
        } => wire::SyntaxNodeKind::FunctionDef,
        Node::FunctionDef { is_async: true, .. } => wire::SyntaxNodeKind::AsyncFunctionDef,
        Node::ClassDef { .. } => wire::SyntaxNodeKind::ClassDef,
        Node::Return { .. } => wire::SyntaxNodeKind::Return,
        Node::Delete { .. } => wire::SyntaxNodeKind::Delete,
        Node::Assign { .. } => wire::SyntaxNodeKind::Assign,
        Node::TypeAlias { .. } => wire::SyntaxNodeKind::TypeAlias,
        Node::AugAssign { .. } => wire::SyntaxNodeKind::AugAssign,
        Node::AnnAssign { .. } => wire::SyntaxNodeKind::AnnAssign,
        Node::For {
            is_async: false, ..
        } => wire::SyntaxNodeKind::For,
        Node::For { is_async: true, .. } => wire::SyntaxNodeKind::AsyncFor,
        Node::While { .. } => wire::SyntaxNodeKind::While,
        Node::If { .. } => wire::SyntaxNodeKind::If,
        Node::With {
            is_async: false, ..
        } => wire::SyntaxNodeKind::With,
        Node::With { is_async: true, .. } => wire::SyntaxNodeKind::AsyncWith,
        Node::Match { .. } => wire::SyntaxNodeKind::Match,
        Node::Raise { .. } => wire::SyntaxNodeKind::Raise,
        Node::Try { is_star: false, .. } => wire::SyntaxNodeKind::Try,
        Node::Try { is_star: true, .. } => wire::SyntaxNodeKind::TryStar,
        Node::Assert { .. } => wire::SyntaxNodeKind::Assert,
        Node::Import { .. } => wire::SyntaxNodeKind::Import,
        Node::ImportFrom { .. } => wire::SyntaxNodeKind::ImportFrom,
        Node::Global { .. } => wire::SyntaxNodeKind::Global,
        Node::Nonlocal { .. } => wire::SyntaxNodeKind::Nonlocal,
        Node::Expr { .. } => wire::SyntaxNodeKind::Expr,
        Node::Pass => wire::SyntaxNodeKind::Pass,
        Node::Break => wire::SyntaxNodeKind::Break,
        Node::Continue => wire::SyntaxNodeKind::Continue,
        Node::BoolOp { .. } => wire::SyntaxNodeKind::BoolOp,
        Node::NamedExpr { .. } => wire::SyntaxNodeKind::NamedExpr,
        Node::BinOp { .. } => wire::SyntaxNodeKind::BinOp,
        Node::UnaryOp { .. } => wire::SyntaxNodeKind::UnaryOp,
        Node::Lambda { .. } => wire::SyntaxNodeKind::Lambda,
        Node::IfExp { .. } => wire::SyntaxNodeKind::IfExp,
        Node::Dict { .. } => wire::SyntaxNodeKind::Dict,
        Node::Set { .. } => wire::SyntaxNodeKind::Set,
        Node::ListComp { .. } => wire::SyntaxNodeKind::ListComp,
        Node::SetComp { .. } => wire::SyntaxNodeKind::SetComp,
        Node::DictComp { .. } => wire::SyntaxNodeKind::DictComp,
        Node::GeneratorExp { .. } => wire::SyntaxNodeKind::GeneratorExp,
        Node::Await { .. } => wire::SyntaxNodeKind::Await,
        Node::Yield { .. } => wire::SyntaxNodeKind::Yield,
        Node::YieldFrom { .. } => wire::SyntaxNodeKind::YieldFrom,
        Node::Compare { .. } => wire::SyntaxNodeKind::Compare,
        Node::Call { .. } => wire::SyntaxNodeKind::Call,
        Node::FormattedValue { .. } => wire::SyntaxNodeKind::FormattedValue,
        Node::Interpolation { .. } => wire::SyntaxNodeKind::Interpolation,
        Node::JoinedStr { .. } => wire::SyntaxNodeKind::JoinedStr,
        Node::TemplateStr { .. } => wire::SyntaxNodeKind::TemplateStr,
        Node::Constant { .. } => wire::SyntaxNodeKind::Constant,
        Node::Attribute { .. } => wire::SyntaxNodeKind::Attribute,
        Node::Subscript { .. } => wire::SyntaxNodeKind::Subscript,
        Node::Starred { .. } => wire::SyntaxNodeKind::Starred,
        Node::Name { .. } => wire::SyntaxNodeKind::Name,
        Node::List { .. } => wire::SyntaxNodeKind::List,
        Node::Tuple { .. } => wire::SyntaxNodeKind::Tuple,
        Node::Slice { .. } => wire::SyntaxNodeKind::Slice,
        Node::Comprehension { .. } => wire::SyntaxNodeKind::Comprehension,
        Node::ExceptHandler { .. } => wire::SyntaxNodeKind::ExceptHandler,
        Node::Arguments { .. } => wire::SyntaxNodeKind::Arguments,
        Node::Arg { .. } => wire::SyntaxNodeKind::Arg,
        Node::Keyword { .. } => wire::SyntaxNodeKind::Keyword,
        Node::Alias { .. } => wire::SyntaxNodeKind::Alias,
        Node::WithItem { .. } => wire::SyntaxNodeKind::Withitem,
        Node::MatchCase { .. } => wire::SyntaxNodeKind::MatchCase,
        Node::MatchValue { .. } => wire::SyntaxNodeKind::MatchValue,
        Node::MatchSingleton { .. } => wire::SyntaxNodeKind::MatchSingleton,
        Node::MatchSequence { .. } => wire::SyntaxNodeKind::MatchSequence,
        Node::MatchMapping { .. } => wire::SyntaxNodeKind::MatchMapping,
        Node::MatchClass { .. } => wire::SyntaxNodeKind::MatchClass,
        Node::MatchStar { .. } => wire::SyntaxNodeKind::MatchStar,
        Node::MatchAs { .. } => wire::SyntaxNodeKind::MatchAs,
        Node::MatchOr { .. } => wire::SyntaxNodeKind::MatchOr,
        Node::TypeVar { .. } => wire::SyntaxNodeKind::TypeVar,
        Node::ParamSpec { .. } => wire::SyntaxNodeKind::ParamSpec,
        Node::TypeVarTuple { .. } => wire::SyntaxNodeKind::TypeVarTuple,
    }
}
