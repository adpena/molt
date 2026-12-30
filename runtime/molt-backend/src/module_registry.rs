//! Canonical registry image for a settled application catalog.
//!
//! The layout codec is shared with the interpreter. Registry entries are
//! ordered before this step and still own their semantic identity, including
//! the full digest supplied with the catalog. Packing does not re-resolve an
//! import or infer a module's provider from its linker symbol.

use molt_codegen_abi::module_registry::{
    MODULE_REGISTRY_MAGIC, MODULE_REGISTRY_PHF_BUCKET_SIZE, MODULE_REGISTRY_SCHEMA_VERSION,
    NO_MODULE_ID, NO_RUNTIME_ROOT, RegistryFlag, RegistryFlags, RegistryImage,
    RegistryInitializerWord, RegistryKind, RegistryLayoutError, RegistryWireDisplacement,
    RegistryWireHeader, RegistryWireNameLength, RegistryWireRow, RegistryWireSlot, name_hash,
    phf_hashes_from_hash,
};

use molt_ir::ir::registry_catalog::{ModuleRegistryCatalog, RegistryCatalogPacker};
use molt_ir::ir::{ModuleRegistryIR, ModuleRegistryRowIR, ModuleRegistryValidationError};

#[derive(Debug)]
pub enum RegistryPackError {
    NoHashSeed,
    SpanOverflow,
    Layout(RegistryLayoutError),
    Structure(ModuleRegistryValidationError),
    Schema(u32),
    Digest,
    RowNameOrder,
    Kind { name: String, kind: u8 },
    Flags { name: String, flags: u8 },
    Ownership(String),
    AliasCycle(String),
    AliasTarget(String),
}

impl std::fmt::Display for RegistryPackError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoHashSeed => f.write_str("module registry perfect hash found no seed"),
            Self::SpanOverflow => f.write_str("module registry span exceeds the u32 ABI"),
            Self::Layout(error) => error.fmt(f),
            Self::Structure(error) => error.fmt(f),
            Self::Schema(schema) => write!(f, "unsupported module registry schema {schema}"),
            Self::Digest => f.write_str("registry digest must have 64 lowercase hex digits"),
            Self::RowNameOrder => {
                f.write_str("registry rows require strictly sorted nonempty names")
            }
            Self::Kind { name, kind } => write!(f, "registry row {name} has invalid kind {kind}"),
            Self::Flags { name, flags } => {
                write!(f, "registry row {name} has invalid flags 0x{flags:02x}")
            }
            Self::Ownership(name) => write!(f, "registry row {name} has invalid ownership"),
            Self::AliasCycle(name) => write!(f, "registry row {name} has an alias cycle"),
            Self::AliasTarget(name) => {
                write!(f, "registry row {name} has an unadmitted alias target")
            }
        }
    }
}

/// One logical row, already admitted against the source/extension catalog.
struct RegistryRow<'a> {
    name: &'a str,
    init_symbol: Option<&'a str>,
    parent: Option<u32>,
    alias_target: Option<u32>,
    kind: RegistryKind,
    flags: RegistryFlags,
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

/// Preserve the existing hash seed, bucket order and first admissible pair.
fn perfect_hash(rows: &[RegistryRow<'_>], count: u32) -> Result<PerfectHash, RegistryPackError> {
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
        let mut slots = vec![NO_MODULE_ID; rows.len()];
        let mut displacements = vec![(0, 0); bucket_count];
        let mut cursor = 0;
        let mut placed = true;
        for bucket in order {
            let keys = &buckets[bucket];
            match keys.as_slice() {
                [] => continue,
                &[key] => {
                    while slots[cursor] != NO_MODULE_ID {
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
                            if *slot != NO_MODULE_ID {
                                continue;
                            }
                            let d2 = (first as u64 + modulus - bases[0]) % modulus;
                            if bases
                                .iter()
                                .all(|base| slots[((base + d2) % modulus) as usize] == NO_MODULE_ID)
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
    Err(RegistryPackError::NoHashSeed)
}

fn u32_size(n: usize) -> Result<u32, RegistryPackError> {
    u32::try_from(n).map_err(|_| RegistryPackError::SpanOverflow)
}

fn append_text(buffer: &mut Vec<u8>, text: &str) -> Result<(u32, u32), RegistryPackError> {
    let span = (u32_size(buffer.len())?, u32_size(text.len())?);
    buffer.extend_from_slice(text.as_bytes());
    Ok(span)
}

fn append_names(buffer: &mut Vec<u8>, names: &[String]) -> Result<(u32, u32), RegistryPackError> {
    let start = buffer.len();
    for name in names {
        buffer.extend(
            RegistryWireNameLength {
                length: u32_size(name.len())?,
            }
            .encode(),
        );
        buffer.extend_from_slice(name.as_bytes());
    }
    Ok((u32_size(start)?, u32_size(buffer.len() - start)?))
}

fn pack_registry(
    rows: &[RegistryRow<'_>],
    seal: &RegistrySeal,
) -> Result<PackedRegistry, RegistryPackError> {
    let count = u32_size(rows.len())?;
    if rows.iter().any(|row| row.name.is_empty())
        || rows.windows(2).any(|rows| rows[0].name >= rows[1].name)
    {
        return Err(RegistryPackError::RowNameOrder);
    }
    let hash = perfect_hash(rows, count)?;
    let mut names = Vec::new();
    let mut origins = Vec::new();
    let mut portions = Vec::new();
    let mut globals = Vec::new();
    let mut packed_rows = Vec::new();
    let mut relocations = Vec::new();
    for (row_index, row) in rows.iter().enumerate() {
        if let Some(symbol) = row.init_symbol {
            relocations.push((
                RegistryWireRow::init_ptr_relocation(row_index),
                symbol.to_owned(),
            ));
        }
        let (name, name_len) = append_text(&mut names, row.name)?;
        let (origin, origin_len) = append_text(&mut origins, row.origin)?;
        let (portion, portion_len) = append_names(&mut portions, row.portions)?;
        let (global, global_len) = append_names(&mut globals, row.globals)?;
        packed_rows.extend(
            RegistryWireRow {
                name_offset: name,
                name_length: name_len,
                init_ptr: RegistryInitializerWord::EMPTY_BITS,
                parent: row.parent.unwrap_or(NO_MODULE_ID),
                alias_target: row.alias_target.unwrap_or(NO_MODULE_ID),
                kind: row.kind.code(),
                flags: row.flags.code(),
                runtime_root: row.runtime_root.unwrap_or(NO_RUNTIME_ROOT),
                reserved_tag: 0,
                origin_offset: origin,
                origin_length: origin_len,
                portions_offset: portion,
                portions_length: portion_len,
                reserved: 0,
                globals_offset: global,
                globals_length: global_len,
            }
            .encode(),
        );
    }
    let mut blob = RegistryWireHeader {
        magic: MODULE_REGISTRY_MAGIC,
        schema: MODULE_REGISTRY_SCHEMA_VERSION,
        count,
        digest: seal.digest_prefix,
        names_length: names.len() as u64,
        origins_length: origins.len() as u64,
        portions_length: portions.len() as u64,
        globals_length: globals.len() as u64,
        roots_fingerprint: seal.roots_fingerprint,
        manifest_fingerprint: seal.manifest_fingerprint,
        phf_seed: hash.seed,
        phf_buckets: u32_size(hash.displacements.len())?,
        reserved: 0,
    }
    .encode()
    .to_vec();
    blob.extend(packed_rows);
    for (first, second) in hash.displacements {
        blob.extend(RegistryWireDisplacement { first, second }.encode());
    }
    for row in hash.slots {
        blob.extend(RegistryWireSlot { row }.encode());
    }
    blob.extend(names);
    blob.extend(origins);
    blob.extend(portions);
    blob.extend(globals);
    RegistryImage::parse(&blob).map_err(RegistryPackError::Layout)?;
    Ok(PackedRegistry { blob, relocations })
}

pub struct ApplicationRegistryPacker;

impl RegistryCatalogPacker for ApplicationRegistryPacker {
    type Error = RegistryPackError;

    fn pack(catalog: ModuleRegistryCatalog) -> Result<ModuleRegistryIR, Self::Error> {
        admit_catalog(catalog)
    }
}

/// Admit the logical rows from the application program header, deriving the
/// packed image, relocation roots and backend row descriptors together.
fn admit_catalog(catalog: ModuleRegistryCatalog) -> Result<ModuleRegistryIR, RegistryPackError> {
    let ModuleRegistryCatalog {
        schema,
        registry_digest,
        roots_fingerprint,
        manifest_fingerprint,
        catalog_rows,
    } = catalog;
    if schema != MODULE_REGISTRY_SCHEMA_VERSION {
        return Err(RegistryPackError::Schema(schema));
    }
    if registry_digest.len() != 64
        || !registry_digest
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(RegistryPackError::Digest);
    }
    let mut digest_prefix = [0; 16];
    for (index, byte) in digest_prefix.iter_mut().enumerate() {
        let offset = index * 2;
        *byte = u8::from_str_radix(&registry_digest[offset..offset + 2], 16)
            .expect("validated ASCII hex digest");
    }

    let mut packed_rows = Vec::with_capacity(catalog_rows.len());
    for row in &catalog_rows {
        let kind = RegistryKind::from_abi(row.kind).ok_or_else(|| RegistryPackError::Kind {
            name: row.name.clone(),
            kind: row.kind,
        })?;
        let flags = RegistryFlags::from_abi(row.flags).ok_or_else(|| RegistryPackError::Flags {
            name: row.name.clone(),
            flags: row.flags,
        })?;
        let parent = row.name.rsplit_once('.').and_then(|(name, _)| {
            catalog_rows
                .binary_search_by(|parent| parent.name.as_str().cmp(name))
                .ok()
                .map(|index| index as u32)
        });
        let has_body = row.init_symbol.is_some();
        let is_alias = matches!(kind, RegistryKind::Alias);
        // `-m` gives the entry a target: the module that it runs by name.
        let is_program_entry = matches!(kind, RegistryKind::Source)
            && row.name == molt_codegen_abi::NameId::DunderMain.as_str();
        if parent != row.parent
            || flags.contains(RegistryFlag::HasBody) != has_body
            || is_alias && row.alias_target.is_none()
            || !is_alias && row.alias_target.is_some() && !is_program_entry
            || is_alias && has_body
            || matches!(kind, RegistryKind::NamespaceParent) && has_body
            || matches!(kind, RegistryKind::RuntimeBuiltin) && !has_body
        {
            return Err(RegistryPackError::Ownership(row.name.clone()));
        }

        let mut alias = row.alias_target;
        let mut remaining = catalog_rows.len();
        while let Some(target) = alias {
            if remaining == 0 {
                return Err(RegistryPackError::AliasCycle(row.name.clone()));
            }
            let Some(target) = catalog_rows.get(target as usize) else {
                return Err(RegistryPackError::AliasTarget(row.name.clone()));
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
            flags,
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
    let kinds: Vec<_> = packed_rows.into_iter().map(|row| row.kind).collect();
    let registry = ModuleRegistryIR {
        schema,
        registry_digest,
        blob: packed.blob,
        relocs: packed.relocations,
        rows: catalog_rows
            .into_iter()
            .zip(kinds)
            .map(|(row, kind)| ModuleRegistryRowIR {
                name: row.name,
                init_symbol: row.init_symbol,
                extension: kind == RegistryKind::Extension,
                static_cells: row.static_cells,
                builtins: row.builtins,
            })
            .collect(),
        partition_release_scan: None,
    };
    registry.validate().map_err(RegistryPackError::Structure)?;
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
                    flags: RegistryFlags::from_abi(row.flags).unwrap(),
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
            assert_eq!(
                image.unbound_words(),
                rows.iter()
                    .map(|row| row.globals.len())
                    .max()
                    .unwrap_or(0)
                    .max(1),
                "foreign global reads must have a word for every slot in {key}"
            );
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
