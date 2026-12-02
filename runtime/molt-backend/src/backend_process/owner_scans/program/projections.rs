//! The source part of a settled import result is pure at one admitted raw
//! record, encoder, target and source layout. The resolver still computes its
//! filesystem, star-export and runtime-custody answer for this publication.
use super::{is_sha256, wire};
use crate::backend_process::syntax_facts::{content_digest, write_record_bytes};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

type Records = BTreeMap<String, String>;

#[derive(Default)]
pub(super) struct SourceProjections {
    groups: BTreeMap<String, Records>,
    layouts: BTreeMap<String, Option<wire::ProgramSourceLayout>>,
}

pub(super) fn validate(request: &wire::ProgramRevisionRequest) -> Result<(), String> {
    let Some(batch) = &request.projections else {
        return Ok(());
    };
    if !is_sha256(&batch.producer)
        || batch.groups.iter().any(|g| {
            !is_sha256(&g.source)
                || g.layout
                    .as_ref()
                    .is_some_and(|layout| layout != "physical" && !is_sha256(layout))
                || !g.digests.is_empty() && g.layout.is_none()
                || g.locations
                    .as_ref()
                    .is_some_and(|loc| !valid_layout(loc) || g.layout.as_ref() != Some(&loc.shape))
                || !g.digests.is_empty() && g.records.len() != g.digests.len()
                || g.records
                    .iter()
                    .chain(&g.digests)
                    .any(|key| !is_sha256(key))
        })
    {
        return Err("invalid source projection coordinate".into());
    }
    Ok(())
}

impl SourceProjections {
    pub(super) fn apply(
        &mut self,
        request: &wire::ProgramRevisionRequest,
    ) -> (Vec<wire::ProgramProjectionHit>, Vec<wire::ProgramLayoutHit>) {
        let mut layout_hits = Vec::new();
        let mut hits = Vec::new();
        let Some(batch) = &request.projections else {
            return (hits, layout_hits);
        };
        for (group, input) in batch.groups.iter().enumerate() {
            let namespace = serde_json::to_vec(&(
                "source-projections-v2",
                &batch.producer,
                request.target_minor,
                &request.target_sys_platform,
                &input.source,
            ))
            .expect("projection coordinate");
            let key = content_digest(&namespace);
            let directory = batch.store.as_ref().map(|root| {
                Path::new(root)
                    .join("source-projections")
                    .join(&key[..2])
                    .join(&key)
            });
            let location_dir = directory.as_ref().map(|dir| dir.join("locations"));
            let layout = self.layouts.entry(key.clone()).or_insert_with(|| {
                location_dir
                    .as_deref()
                    .and_then(|dir| read_layout(dir, &key))
            });
            if let Some(locations) = &input.locations {
                if layout.is_none() {
                    if let Some(dir) = &location_dir {
                        write_segment(dir, &key, locations);
                    }
                    *layout = Some(locations.clone());
                }
            } else if input.layout.is_none()
                && let Some(locations) = layout.as_ref()
            {
                layout_hits.push(wire::ProgramLayoutHit {
                    group: group as u32,
                    locations: locations.clone(),
                });
            }
            let Some(shape) = input
                .layout
                .as_deref()
                .or_else(|| layout.as_ref().map(|l| l.shape.as_str()))
            else {
                continue;
            };
            let directory = directory.as_ref().map(|dir| dir.join(shape));
            let key =
                content_digest(&serde_json::to_vec(&(&key, shape)).expect("layout coordinate"));
            let records = self.groups.entry(key.clone()).or_insert_with(|| {
                directory
                    .as_deref()
                    .map(|dir| load(dir, &key))
                    .unwrap_or_default()
            });
            if input.digests.is_empty() {
                for (row, record) in input.records.iter().enumerate() {
                    if let Some(digest) = records.get(record).filter(|v| !v.is_empty()) {
                        hits.push(wire::ProgramProjectionHit {
                            group: group as u32,
                            row: row as u32,
                            digest: digest.clone(),
                        });
                    }
                }
            } else {
                let mut added = Records::new();
                for (record, digest) in input.records.iter().zip(&input.digests) {
                    if records.get(record) != Some(digest) {
                        added.insert(record.clone(), digest.clone());
                        install(records, record.clone(), digest.clone());
                    }
                }
                if !added.is_empty()
                    && let Some(dir) = &directory
                {
                    // Concurrent publishers add independent immutable segments.
                    write_segment(dir, &key, &added);
                }
            }
        }
        (hits, layout_hits)
    }
}

fn install(records: &mut Records, record: String, digest: String) {
    records
        .entry(record)
        .and_modify(|prior| {
            if prior != &digest {
                prior.clear();
            }
        })
        .or_insert(digest);
}

fn valid_layout(layout: &wire::ProgramSourceLayout) -> bool {
    is_sha256(&layout.digest)
        && is_sha256(&layout.shape)
        && !layout.packed.is_empty()
        && layout.packed.len() <= (16 << 20)
}

fn write_segment<T: serde::Serialize>(dir: &Path, key: &str, value: &T) {
    let bytes = serde_json::to_vec(&(key, value)).expect("typed source result");
    let _ = write_record_bytes(&dir.join(content_digest(&bytes)), &bytes);
}

fn segments<T: serde::de::DeserializeOwned>(
    directory: &Path,
    key: &str,
    mut accept: impl FnMut(T),
) {
    let Ok(files) = fs::read_dir(directory) else {
        return;
    };
    for file in files.flatten() {
        let name = file.file_name();
        let Some(name) = name.to_str().filter(|n| is_sha256(n)) else {
            continue;
        };
        if !file
            .metadata()
            .is_ok_and(|meta| meta.is_file() && meta.len() <= 32 << 20)
        {
            continue;
        }
        let Ok(bytes) = fs::read(file.path()) else {
            continue;
        };
        if content_digest(&bytes) != name {
            continue;
        }
        if let Ok((saved, data)) = serde_json::from_slice::<(String, T)>(&bytes)
            && saved == key
        {
            accept(data);
        }
    }
}

fn read_layout(directory: &Path, key: &str) -> Option<wire::ProgramSourceLayout> {
    let mut saved = None;
    let mut conflict = false;
    segments(directory, key, |layout: wire::ProgramSourceLayout| {
        if valid_layout(&layout) {
            conflict |= saved.as_ref().is_some_and(|prior| prior != &layout);
            saved = Some(layout);
        }
    });
    if conflict { None } else { saved }
}

fn load(directory: &Path, key: &str) -> Records {
    let mut records = Records::new();
    segments(directory, key, |segment: Records| {
        if segment.iter().all(|(r, d)| is_sha256(r) && is_sha256(d)) {
            for (record, digest) in segment {
                install(&mut records, record, digest);
            }
        }
    });
    records
}
