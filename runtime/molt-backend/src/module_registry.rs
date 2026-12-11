//! Canonical registry image for a settled application catalog.
//!
//! The layout codec is shared with the interpreter. Registry entries are
//! ordered before this step and still own their semantic identity, including
//! the full digest supplied with the catalog. Packing does not re-resolve an
//! import or infer a module's provider from its linker symbol.

use molt_codegen_abi::module_registry::{
    MODULE_FLAG_HAS_BODY, MODULE_KIND_ALIAS, MODULE_KIND_EXTENSION, MODULE_KIND_NAMESPACE_PARENT,
    MODULE_KIND_RUNTIME_BUILTIN, MODULE_KIND_SOURCE, MODULE_REGISTRY_HEADER_BYTES,
    MODULE_REGISTRY_MAGIC, MODULE_REGISTRY_PHF_BUCKET_SIZE, MODULE_REGISTRY_ROW_BYTES,
    MODULE_REGISTRY_ROW_INIT_PTR_OFFSET, MODULE_REGISTRY_SCHEMA_VERSION, RegistryImage, name_hash,
    phf_hashes_from_hash,
};

use molt_ir::ir::registry_catalog::{ModuleRegistryCatalog, RegistryCatalogPacker};
use molt_ir::ir::{ModuleRegistryIR, ModuleRegistryRowIR};

use molt_codegen_abi::module_registry::RegistryKind;

/// One logical row, already admitted against the source/extension catalog.
struct RegistryRow<'a> {
    name: &'a str,
    init_symbol: Option<&'a str>,
    parent: Option<u32>,
    alias_target: Option<u32>,
    kind: RegistryKind,
    flags: u8,
    runtime_root: Option<u8>,
    origin: &'a str,
    portions: &'a [String],
    globals: &'a [String],
}

struct RegistrySeal {
    /// The same digest prefix installed and checked by the interpreter.
    digest_prefix: [u8; 16],
    roots_fingerprint: u64,
    manifest_fingerprint: u64,
}

struct PackedRegistry {
    blob: Vec<u8>,
    relocations: Vec<(u64, String)>,
}

struct PerfectHash {
    seed: u64,
    displacements: Vec<(u32, u32)>,
    slots: Vec<u32>,
}

const NO_ROW: u32 = u32::MAX;

/// Preserve the existing hash seed, bucket order and first admissible pair.
fn perfect_hash(rows: &[RegistryRow<'_>], count: u32) -> Result<PerfectHash, String> {
    if rows.is_empty() {
        return Ok(PerfectHash {
            seed: 0,
            displacements: vec![(0, 0)],
            slots: Vec::new(),
        });
    }
    let bucket_count = rows.len().div_ceil(MODULE_REGISTRY_PHF_BUCKET_SIZE);
    let hashes: Vec<_> = rows
        .iter()
        .map(|row| name_hash(row.name.as_bytes()))
        .collect();
    let modulus = u64::from(count);
    for seed in 1..(1 << 16) {
        let entries: Vec<_> = hashes
            .iter()
            .map(|hash| phf_hashes_from_hash(*hash, seed, count))
            .collect();
        let mut buckets = vec![Vec::new(); bucket_count];
        for (i, &(group, _, _)) in entries.iter().enumerate() {
            buckets[(group % bucket_count as u64) as usize].push(i);
        }
        let mut order: Vec<_> = (0..bucket_count).collect();
        order.sort_unstable_by_key(|&index| (std::cmp::Reverse(buckets[index].len()), index));
        let mut slots = vec![NO_ROW; rows.len()];
        let mut displacements = vec![(0, 0); bucket_count];
        let mut cursor = 0;
        let mut placed = true;
        for bucket in order {
            let keys = &buckets[bucket];
            match keys.as_slice() {
                [] => continue,
                &[key] => {
                    while slots[cursor] != NO_ROW {
                        cursor += 1;
                    }
                    slots[cursor] = key as u32;
                    displacements[bucket] = (
                        0,
                        ((cursor as u64 + modulus - entries[key].2) % modulus) as u32,
                    );
                }
                keys => {
                    let mut bases = Vec::with_capacity(keys.len());
                    let mut choice = None;
                    for d1 in 0..modulus {
                        bases.clear();
                        for &key in keys {
                            let (_, h1, h2) = entries[key];
                            let base = (h2 + h1 * d1) % modulus;
                            if bases.contains(&base) {
                                break;
                            }
                            bases.push(base);
                        }
                        if bases.len() != keys.len() {
                            continue;
                        }
                        for (first, slot) in slots.iter().enumerate() {
                            if *slot != NO_ROW {
                                continue;
                            }
                            let d2 = (first as u64 + modulus - bases[0]) % modulus;
                            if bases
                                .iter()
                                .all(|base| slots[((base + d2) % modulus) as usize] == NO_ROW)
                            {
                                choice = Some((d1, d2));
                                break;
                            }
                        }
                        if choice.is_some() {
                            break;
                        }
                    }
                    let Some((d1, d2)) = choice else {
                        placed = false;
                        break;
                    };
                    for (&key, base) in keys.iter().zip(bases) {
                        slots[((base + d2) % modulus) as usize] = key as u32;
                    }
                    displacements[bucket] = (d1 as u32, d2 as u32);
                }
            }
        }
        if placed {
            return Ok(PerfectHash {
                seed,
                displacements,
                slots,
            });
        }
    }
    Err("module registry perfect hash found no seed".into())
}

fn u32_size(n: usize) -> Result<u32, String> {
    u32::try_from(n).map_err(|_| "module registry span exceeds the u32 ABI".into())
}

fn append_text(buffer: &mut Vec<u8>, text: &str) -> Result<(u32, u32), String> {
    let span = (u32_size(buffer.len())?, u32_size(text.len())?);
    buffer.extend_from_slice(text.as_bytes());
    Ok(span)
}

fn append_names(buffer: &mut Vec<u8>, names: &[String]) -> Result<(u32, u32), String> {
    let start = buffer.len();
    for name in names {
        buffer.extend(u32_size(name.len())?.to_le_bytes());
        buffer.extend_from_slice(name.as_bytes());
    }
    Ok((u32_size(start)?, u32_size(buffer.len() - start)?))
}

fn pack_registry(rows: &[RegistryRow<'_>], seal: &RegistrySeal) -> Result<PackedRegistry, String> {
    let count = u32_size(rows.len())?;
    if rows.iter().any(|row| row.name.is_empty())
        || rows.windows(2).any(|rows| rows[0].name >= rows[1].name)
    {
        return Err("registry rows require strictly sorted nonempty names".into());
    }
    let hash = perfect_hash(rows, count)?;
    let mut names = Vec::new();
    let mut origins = Vec::new();
    let mut portions = Vec::new();
    let mut globals = Vec::new();
    let mut packed_rows = Vec::new();
    let mut relocations = Vec::new();
    for row in rows {
        if let Some(symbol) = row.init_symbol {
            let offset = MODULE_REGISTRY_HEADER_BYTES
                + packed_rows.len()
                + MODULE_REGISTRY_ROW_INIT_PTR_OFFSET;
            relocations.push((offset as u64, symbol.to_owned()));
        }
        let (name, name_len) = append_text(&mut names, row.name)?;
        let (origin, origin_len) = append_text(&mut origins, row.origin)?;
        let (portion, portion_len) = append_names(&mut portions, row.portions)?;
        let (global, global_len) = append_names(&mut globals, row.globals)?;
        packed_rows.extend(name.to_le_bytes());
        packed_rows.extend(name_len.to_le_bytes());
        packed_rows.extend(0u64.to_le_bytes());
        packed_rows.extend(row.parent.unwrap_or(NO_ROW).to_le_bytes());
        packed_rows.extend(row.alias_target.unwrap_or(NO_ROW).to_le_bytes());
        packed_rows.extend([
            row.kind as u8,
            row.flags,
            row.runtime_root.unwrap_or(u8::MAX),
            0,
        ]);
        for word in [
            origin,
            origin_len,
            portion,
            portion_len,
            0,
            global,
            global_len,
        ] {
            packed_rows.extend(word.to_le_bytes());
        }
    }
    debug_assert_eq!(packed_rows.len() % MODULE_REGISTRY_ROW_BYTES, 0);
    let mut blob = Vec::new();
    blob.extend(MODULE_REGISTRY_MAGIC.to_le_bytes());
    blob.extend(MODULE_REGISTRY_SCHEMA_VERSION.to_le_bytes());
    blob.extend(count.to_le_bytes());
    blob.extend(seal.digest_prefix);
    for word in [
        names.len() as u64,
        origins.len() as u64,
        portions.len() as u64,
        globals.len() as u64,
        seal.roots_fingerprint,
        seal.manifest_fingerprint,
        hash.seed,
    ] {
        blob.extend(word.to_le_bytes());
    }
    blob.extend(u32_size(hash.displacements.len())?.to_le_bytes());
    blob.extend(0u32.to_le_bytes());
    debug_assert_eq!(blob.len(), MODULE_REGISTRY_HEADER_BYTES);
    blob.extend(packed_rows);
    for (d1, d2) in hash.displacements {
        blob.extend(d1.to_le_bytes());
        blob.extend(d2.to_le_bytes());
    }
    for row in hash.slots {
        blob.extend(row.to_le_bytes());
    }
    blob.extend(names);
    blob.extend(origins);
    blob.extend(portions);
    blob.extend(globals);
    RegistryImage::parse(&blob).map_err(|error| error.to_string())?;
    Ok(PackedRegistry { blob, relocations })
}

pub struct ApplicationRegistryPacker;

impl RegistryCatalogPacker for ApplicationRegistryPacker {
    fn pack(catalog: ModuleRegistryCatalog) -> Result<ModuleRegistryIR, String> {
        admit_catalog(catalog)
    }
}

/// Admit the logical rows from the application program header, deriving the
/// packed image, relocation roots and backend row descriptors together.
fn admit_catalog(catalog: ModuleRegistryCatalog) -> Result<ModuleRegistryIR, String> {
    let ModuleRegistryCatalog {
        schema,
        registry_digest,
        roots_fingerprint,
        manifest_fingerprint,
        catalog_rows,
    } = catalog;
    if schema != MODULE_REGISTRY_SCHEMA_VERSION {
        return Err(format!("unsupported module registry schema {schema}"));
    }
    if registry_digest.len() != 64
        || !registry_digest
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err("registry digest must have 64 lowercase hex digits".into());
    }
    let mut digest_prefix = [0; 16];
    for (index, byte) in digest_prefix.iter_mut().enumerate() {
        let offset = index * 2;
        *byte = u8::from_str_radix(&registry_digest[offset..offset + 2], 16)
            .expect("validated ASCII hex digest");
    }

    let mut packed_rows = Vec::with_capacity(catalog_rows.len());
    for row in &catalog_rows {
        let kind = match row.kind {
            MODULE_KIND_SOURCE => RegistryKind::Source,
            MODULE_KIND_EXTENSION => RegistryKind::Extension,
            MODULE_KIND_ALIAS => RegistryKind::Alias,
            MODULE_KIND_NAMESPACE_PARENT => RegistryKind::NamespaceParent,
            MODULE_KIND_RUNTIME_BUILTIN => RegistryKind::RuntimeBuiltin,
            other => {
                return Err(format!(
                    "registry row {} has invalid kind {other}",
                    row.name
                ));
            }
        };
        let parent = row.name.rsplit_once('.').and_then(|(name, _)| {
            catalog_rows
                .binary_search_by(|parent| parent.name.as_str().cmp(name))
                .ok()
                .map(|index| index as u32)
        });
        let has_body = row.init_symbol.is_some();
        let is_alias = matches!(kind, RegistryKind::Alias);
        if parent != row.parent
            || (row.flags & MODULE_FLAG_HAS_BODY != 0) != has_body
            || is_alias != row.alias_target.is_some()
            || is_alias && has_body
            || matches!(kind, RegistryKind::NamespaceParent) && has_body
            || matches!(kind, RegistryKind::RuntimeBuiltin) && !has_body
        {
            return Err(format!("registry row {} has invalid ownership", row.name));
        }

        let mut alias = row.alias_target;
        let mut remaining = catalog_rows.len();
        while let Some(target) = alias {
            if remaining == 0 {
                return Err(format!("registry row {} has an alias cycle", row.name));
            }
            let Some(target) = catalog_rows.get(target as usize) else {
                return Err(format!(
                    "registry row {} has an unadmitted alias target",
                    row.name
                ));
            };
            alias = target.alias_target;
            remaining -= 1;
        }

        packed_rows.push(RegistryRow {
            name: &row.name,
            init_symbol: row.init_symbol.as_deref(),
            parent: row.parent,
            alias_target: row.alias_target,
            kind,
            flags: row.flags,
            runtime_root: row.runtime_root,
            origin: &row.origin,
            portions: &row.portions,
            globals: &row.globals,
        });
    }
    let packed = pack_registry(
        &packed_rows,
        &RegistrySeal {
            digest_prefix,
            roots_fingerprint,
            manifest_fingerprint,
        },
    )?;
    let registry = ModuleRegistryIR {
        schema,
        registry_digest,
        blob: packed.blob,
        relocs: packed.relocations,
        rows: catalog_rows
            .into_iter()
            .map(|row| ModuleRegistryRowIR {
                name: row.name,
                init_symbol: row.init_symbol,
                extension: row.kind == MODULE_KIND_EXTENSION,
                static_cells: row.static_cells,
                builtins: row.builtins,
            })
            .collect(),
        partition_release_scan: None,
    };
    registry.validate()?;
    Ok(registry)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;
    use std::collections::BTreeMap;

    #[derive(Deserialize)]
    struct Row {
        name: String,
        init_symbol: Option<String>,
        parent: Option<u32>,
        alias_target: Option<u32>,
        kind: u8,
        flags: u8,
        runtime_root: Option<u8>,
        origin: String,
        portions: Vec<String>,
        globals: Vec<String>,
    }

    #[derive(Deserialize)]
    struct Golden {
        digest: String,
        roots: u64,
        manifest: u64,
        blob: String,
        relocs: Vec<(u64, String)>,
        rows: Vec<Row>,
    }

    fn goldens() -> BTreeMap<String, Golden> {
        serde_json::from_str(include_str!(
            "../../../tests/fixtures/module_registry_legacy_pack.json"
        ))
        .unwrap()
    }

    fn decode_hex(hex: &str) -> Vec<u8> {
        let (pairs, remainder) = hex.as_bytes().as_chunks::<2>();
        assert!(
            remainder.is_empty(),
            "registry golden hex has an odd length"
        );
        pairs
            .iter()
            .map(|pair| u8::from_str_radix(core::str::from_utf8(pair).unwrap(), 16).unwrap())
            .collect()
    }

    #[test]
    fn registry_image_matches_legacy_bytes_and_relocation_order() {
        for (key, golden) in goldens() {
            let rows: Vec<_> = golden
                .rows
                .iter()
                .map(|row| RegistryRow {
                    name: &row.name,
                    init_symbol: row.init_symbol.as_deref(),
                    parent: row.parent,
                    alias_target: row.alias_target,
                    kind: match row.kind {
                        0 => RegistryKind::Source,
                        1 => RegistryKind::Extension,
                        2 => RegistryKind::Alias,
                        3 => RegistryKind::NamespaceParent,
                        4 => RegistryKind::RuntimeBuiltin,
                        _ => panic!("unknown fixture row kind"),
                    },
                    flags: row.flags,
                    runtime_root: row.runtime_root,
                    origin: &row.origin,
                    portions: &row.portions,
                    globals: &row.globals,
                })
                .collect();
            let packed = pack_registry(
                &rows,
                &RegistrySeal {
                    digest_prefix: decode_hex(&golden.digest).try_into().unwrap(),
                    roots_fingerprint: golden.roots,
                    manifest_fingerprint: golden.manifest,
                },
            )
            .unwrap();
            assert_eq!(packed.blob, decode_hex(&golden.blob), "registry {key}");
            assert_eq!(packed.relocations, golden.relocs, "registry {key}");
            let image = RegistryImage::parse(&packed.blob).unwrap();
            for (id, row) in rows.iter().enumerate() {
                let names = image.global_names(id as u32).unwrap();
                assert_eq!(
                    names.iter().collect::<Vec<_>>(),
                    row.globals
                        .iter()
                        .map(|name| name.as_bytes())
                        .collect::<Vec<_>>()
                );
                for (slot, symbol) in row.globals.iter().enumerate() {
                    assert_eq!(names.index(symbol), Some(slot as u32));
                }
            }
        }
    }
}
