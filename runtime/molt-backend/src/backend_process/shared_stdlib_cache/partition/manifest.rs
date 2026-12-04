use molt_ir::content_digest::bytes_to_lower_hex;
use molt_ir::ir::{FunctionIrContractDigest, PgoProfileIR};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::io::{self, Write};

const STDLIB_PARTITION_MANIFEST_SCHEMA: &str = "stdlib-partition-v3";

struct DigestWriter<'a>(&'a mut Sha256);

impl Write for DigestWriter<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.update(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(crate) fn shared_stdlib_partition_manifest(
    stdlib_funcs: &[molt_backend::FunctionIR],
    contracts: Option<&[Option<FunctionIrContractDigest>]>,
    module_context: &molt_backend::NativeBackendModuleContext,
    profile: Option<&PgoProfileIR>,
) -> io::Result<String> {
    let table = std::cell::OnceCell::new();
    let rows = stdlib_funcs
        .iter()
        .enumerate()
        .filter(|(_, func)| !func.is_extern)
        .map(|(row, func)| {
            let contract = if let Some(contracts) = contracts {
                contracts.get(row).copied().flatten().ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("missing body contract for stdlib function `{}`", func.name),
                    )
                })?
            } else {
                let table = table.get_or_init(|| molt_ir::FunctionTable::of(stdlib_funcs));
                FunctionIrContractDigest::of(func, table).map_err(io::Error::other)?
            };
            Ok((func.name.as_str(), contract))
        })
        .collect::<io::Result<Vec<_>>>()?;
    let dependencies = molt_backend::NativeBackendModuleContext::object_dependencies(stdlib_funcs);
    partition_manifest_for_sources(rows, &dependencies, module_context, profile)
}

fn partition_manifest_for_sources(
    mut rows: Vec<(&str, FunctionIrContractDigest)>,
    dependencies: &BTreeSet<String>,
    module_context: &molt_backend::NativeBackendModuleContext,
    profile: Option<&PgoProfileIR>,
) -> io::Result<String> {
    rows.sort_by_key(|(name, _)| *name);
    let mut content = Sha256::new();
    content.update(b"profile\0");
    content.update(stdlib_profile_identity(profile)?);
    let mut names = Vec::with_capacity(rows.len());
    for (name, contract) in rows {
        names.push(name);
        let linkage_abi = module_context.function_linkage_abi(name).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("missing exact native linkage ABI for stdlib function `{name}`"),
            )
        })?;
        content.update(b"function-ir\0");
        content.update(contract.as_bytes());
        content.update(b"native-linkage-abi\0");
        content.update(hash_projection(linkage_abi)?);
    }
    // Worker inputs include imported declarations and their carriers. The
    // provider may keep its symbol when its ABI changes.
    for symbol in dependencies
        .iter()
        .filter(|name| names.binary_search(&name.as_str()).is_err())
    {
        content.update(b"native-linkage-dependency\0");
        content.update(hash_projection(&(
            symbol,
            module_context.function_linkage_abi(symbol),
        ))?);
    }
    serde_json::to_string(&serde_json::json!({
        "schema": STDLIB_PARTITION_MANIFEST_SCHEMA,
        "function_count": names.len(),
        "functions": names,
        "content_sha256": bytes_to_lower_hex(content.finalize().as_ref()),
    }))
    .map_err(io::Error::other)
}

pub(in crate::backend_process::shared_stdlib_cache) fn stdlib_profile_identity(
    profile: Option<&PgoProfileIR>,
) -> io::Result<[u8; 32]> {
    hash_projection(&profile)
}

fn hash_projection(projection: &impl serde::Serialize) -> io::Result<[u8; 32]> {
    let mut digest = Sha256::new();
    let mut serializer = rmp_serde::Serializer::new(DigestWriter(&mut digest)).with_struct_map();
    projection
        .serialize(&mut serializer)
        .map_err(io::Error::other)?;
    Ok(digest.finalize().into())
}
