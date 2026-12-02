//! Verify a correspondence between source generations without trusting a
//! timestamp, a spelling match or a heuristic diff. Identical retained
//! module statements have the same parser shape and physical bytes.
use super::{TargetMinor, is_sha256, wire};
use crate::backend_process::syntax_facts::{content_digest, source_key};
use molt_discovery::closed_world::program::match_module_statements;
use molt_discovery::{Tree, lower, parse_module};
use std::fs;

pub(super) fn admit(
    request: &wire::ProgramRevisionRequest,
    target: TargetMinor,
) -> Vec<wire::ProgramSplice> {
    request
        .splices
        .iter()
        .flat_map(|input| &input.files)
        .filter_map(|file| splice(file, target))
        .collect()
}

fn tree(bytes: &[u8], target: TargetMinor) -> Option<Tree> {
    let text = std::str::from_utf8(bytes).ok()?;
    let parsed = parse_module(text, target).ok()?;
    Some(lower::lower_module(parsed.parsed.syntax(), text))
}

fn splice(input: &wire::ProgramSpliceInput, target: TargetMinor) -> Option<wire::ProgramSplice> {
    if !is_sha256(&input.prior) || !is_sha256(&input.source) {
        return None;
    }
    const HASH_BUDGET: usize = 64 * 1024 * 1024;
    let meta = fs::metadata(&input.path).ok()?;
    if !meta.is_file() || meta.len() > HASH_BUDGET as u64 {
        return None;
    }
    let bytes = fs::read(&input.path).ok()?;
    let added = bytes
        .len()
        .checked_sub(usize::try_from(input.prior_size).ok()?)?;
    if added == 0
        || bytes.contains(&b'\r')
        || bytes.starts_with(b"\xef\xbb\xbf")
        || content_digest(&bytes) != input.source
    {
        return None;
    }
    let current = tree(&bytes, target)?;
    let mut starts = vec![0usize];
    starts.extend(
        bytes
            .iter()
            .enumerate()
            .filter_map(|(i, b)| (*b == b'\n').then_some(i + 1)),
    );
    let mut answer: Option<(wire::ProgramSplice, Vec<u32>)> = None;
    let mut hashed = 0usize;
    for (index, &start) in starts.iter().enumerate() {
        let end = start.checked_add(added)?;
        let Ok(next) = starts.binary_search(&end) else {
            continue;
        };
        hashed = hashed.checked_add(bytes.len())?;
        if hashed > HASH_BUDGET {
            return None;
        }
        let old = [&bytes[..start], &bytes[end..]].concat();
        if content_digest(&old) != input.prior {
            continue;
        }
        let old = tree(&old, target)?;
        let before = u32::try_from(index + 1).ok()?;
        let after = u32::try_from(next + 1).ok()?;
        let matched = match_module_statements(&old, &current, before, after)?;
        let mapping = matched.retained_lines;
        let releases = matched
            .added_call_statements
            .into_iter()
            .map(source_key)
            .collect::<Vec<_>>();
        if let Some((prior, other)) = &answer {
            if mapping != *other || prior.release_sites != releases {
                return None;
            }
        } else {
            answer = Some((
                wire::ProgramSplice {
                    source: input.source.clone(),
                    prior: input.prior.clone(),
                    prior_suffix: before,
                    current_suffix: after,
                    release_sites: releases,
                },
                mapping,
            ));
        }
    }
    answer.map(|(splice, _)| splice)
}
