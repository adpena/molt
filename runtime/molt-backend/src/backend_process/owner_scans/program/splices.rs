//! Verify a correspondence between source generations without trusting a
//! timestamp, a spelling match or a heuristic diff. Identical retained
//! source regions have the same parser shape and physical bytes.
use super::{TargetMinor, is_sha256, wire};
use crate::backend_process::syntax_facts::{content_digest, source_key};
use molt_discovery::closed_world::program::{match_function_body_edit, match_module_statements};
use molt_discovery::{Tree, lower, parse_module};
use std::fs;
use std::io::Read;

const HASH_BUDGET: usize = 64 * 1024 * 1024;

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
    Some(lower::lower_module(
        parsed.parsed.syntax(),
        text,
        parsed.target,
    ))
}

fn read_source(path: &str, limit: usize, digest: &str) -> Option<Vec<u8>> {
    let metadata = fs::metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() > limit as u64 {
        return None;
    }
    let file = fs::File::open(path).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() > limit
        || bytes.contains(&b'\r')
        || bytes.starts_with(b"\xef\xbb\xbf")
        || content_digest(&bytes) != digest
    {
        return None;
    }
    Some(bytes)
}

fn owner_edit(
    input: &wire::ProgramSpliceInput,
    prior: &[u8],
    bytes: &[u8],
    target: TargetMinor,
) -> Option<wire::ProgramSplice> {
    let prior_text = std::str::from_utf8(prior).ok()?;
    let current_text = std::str::from_utf8(bytes).ok()?;
    let old = prior_text.split_inclusive('\n');
    let new = current_text.split_inclusive('\n');
    let prior_count = old.clone().count();
    let current_count = new.clone().count();
    let prefix = old
        .clone()
        .zip(new.clone())
        .take_while(|(a, b)| a == b)
        .count();
    let suffix = old
        .rev()
        .zip(new.rev())
        .take(prior_count.min(current_count) - prefix)
        .take_while(|(a, b)| a == b)
        .count();
    let start = u32::try_from(prefix + 1).ok()?;
    let prior_suffix = u32::try_from(prior_count - suffix + 1).ok()?;
    let current_suffix = u32::try_from(current_count - suffix + 1).ok()?;
    let old = tree(prior, target)?;
    let current = tree(bytes, target)?;
    let matched = match_function_body_edit(
        (&old, prior_text),
        (&current, current_text),
        start,
        prior_suffix,
        current_suffix,
    )?;
    let coordinates = |(before, after)| wire::ProgramSourceCoordinates {
        prior: source_key(before),
        current: source_key(after),
    };
    Some(wire::ProgramSplice {
        source: input.source.clone(),
        prior: input.prior.clone(),
        start,
        prior_suffix,
        current_suffix,
        owner: Some(coordinates(matched.owner)),
        subexpressions: matched
            .subexpressions
            .into_iter()
            .map(coordinates)
            .collect(),
        release_sites: Vec::new(),
    })
}

fn splice(input: &wire::ProgramSpliceInput, target: TargetMinor) -> Option<wire::ProgramSplice> {
    if !is_sha256(&input.prior) || !is_sha256(&input.source) || input.prior == input.source {
        return None;
    }
    let bytes = read_source(&input.path, HASH_BUDGET, &input.source)?;
    let prior_size = usize::try_from(input.prior_size).ok()?;
    if let Some(path) = input.prior_path.as_deref()
        && let Some(prior) = read_source(path, prior_size.min(HASH_BUDGET), &input.prior)
        && prior.len() == prior_size
        && let Some(edit) = owner_edit(input, &prior, &bytes, target)
    {
        return Some(edit);
    }
    let added = bytes.len().checked_sub(prior_size)?;
    if added == 0 {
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
                    start: before,
                    prior_suffix: before,
                    current_suffix: after,
                    owner: None,
                    subexpressions: Vec::new(),
                    release_sites: releases,
                },
                mapping,
            ));
        }
    }
    answer.map(|(splice, _)| splice)
}
