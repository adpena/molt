use super::*;
use crate::backend_process::syntax_facts::{content_digest, write_record_bytes};
use molt_backend::source_bodies::{SourceFrameBody, SourceOp, lower_callable_bodies};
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
    target: TargetMinor,
) -> io::Result<Option<wire::StoredSourceBody>> {
    let answer = lower_callable_bodies(prepared.program.tree(), target);
    if answer.admitted.is_empty() {
        return Ok(None);
    }
    let record = Record {
        source_key,
        target_minor: target.minor(),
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
