//! The final TIR of one program: its digest, and the file that carries it to
//! a reader in another process.
//!
//! The digest binds each body, each declaration without a body, each compiled
//! entry role and the program facts outside the bodies. Equal digests mean
//! equal final TIR (design 25, "Program digest and early cutoff"). The file
//! holds all of that, so its reader computes the digest again from the bytes
//! that it runs and needs no trust in the writer.
//!
//! Layout: the magic, the bodies in row order, the footer, and the length of
//! the footer as a little-endian `u64`. The footer follows the bodies because
//! only then does the writer know their lengths.

use std::io::Write;
use std::ops::Range;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::function::TirFunction;
use super::serialize::{deserialize_tir_function, write_tir_function};
use crate::code_slots::CodeSlotBindings;
use crate::content_digest::CompilationCacheKey;
use crate::deterministic_hash::HashMap;
use crate::runtime_callable_abi_generated::CompiledExecutionEntry;
use crate::{FunctionIR, FunctionId, FunctionTable, ModuleRegistryIR};

const MAGIC: &[u8] = b"molt-final-program-v1\n";

/// The facts of a program outside its bodies: the target plan, the module
/// registry (initialization order and slot tables) and the slot bindings.
/// Runtime functions are typed ids in the bodies, and the revision of the
/// runtime ABI is a link input.
#[derive(Clone, Copy)]
pub struct ProgramFacts<'a> {
    pub target_plan: &'a str,
    pub module_registry: Option<&'a ModuleRegistryIR>,
    pub code_slots: Option<&'a CodeSlotBindings>,
}

/// One row of the program, beside its declaration.
pub struct FinalRow<'a> {
    pub entry: Option<CompiledExecutionEntry>,
    pub body: FinalBody<'a>,
}

pub enum FinalBody<'a> {
    Tir(&'a TirFunction),
    /// A body that a cache holds in its wire form, with the SHA-256 of it.
    Wire(&'a [u8], [u8; 32]),
    Extern,
}

#[derive(Serialize)]
struct FooterRef<'a> {
    target_plan: &'a str,
    module_registry: Option<&'a ModuleRegistryIR>,
    code_slots: Option<&'a CodeSlotBindings>,
    declarations: &'a [FunctionIR],
    rows: Vec<FooterRow>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Footer {
    target_plan: String,
    module_registry: Option<ModuleRegistryIR>,
    code_slots: Option<CodeSlotBindings>,
    declarations: Vec<FunctionIR>,
    rows: Vec<FooterRow>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FooterRow {
    entry: Option<String>,
    /// The bytes of the body. None: another object defines the function.
    body: Option<u64>,
}

struct ProgramDigest(CompilationCacheKey);

impl ProgramDigest {
    fn new(facts: &ProgramFacts<'_>) -> Self {
        let mut key = CompilationCacheKey::new(b"molt-late-tir-v1");
        key.field(b"target-plan", facts.target_plan.as_bytes());
        let registry = facts.module_registry.map(serde_json::to_vec);
        let slots = facts.code_slots.map(serde_json::to_vec);
        for (label, facts) in [
            (&b"module-registry"[..], registry),
            (&b"code-slots"[..], slots),
        ] {
            if let Some(facts) = facts {
                key.field(label, &facts.expect("serializable program facts"));
            }
        }
        Self(key)
    }

    fn entry(&mut self, entry: Option<CompiledExecutionEntry>) {
        if let Some(entry) = entry {
            self.0
                .field(b"compiled-entry", entry.logical_symbol().as_bytes());
        }
    }

    fn body(&mut self, digest: &[u8; 32]) {
        self.0.precomputed_digest_field(b"body", digest);
    }

    fn external(&mut self, declaration: &FunctionIR) -> Result<(), String> {
        self.0.field(b"extern", declaration.name.as_bytes());
        let signature = declaration
            .function_signature()
            .map_err(|error| error.to_string())?;
        self.0.digest_field(b"extern-signature", |out| {
            serde_json::to_writer(out, &signature).map_err(|error| error.to_string())
        })
    }
}

/// The digest of the program. With `sink`, also write its file, so that the
/// digest and the file read one encoding of each body. The caller owns the
/// place of the file and drops it on an error.
///
/// Requires: `rows` has one row for each declaration, in order, and no
/// declaration has source operations.
pub fn write_final_program<'a>(
    facts: ProgramFacts<'_>,
    declarations: &[FunctionIR],
    rows: impl Iterator<Item = FinalRow<'a>>,
    sink: Option<&mut dyn Write>,
) -> Result<[u8; 32], String> {
    let table = FunctionTable::of(declarations);
    let mut digest = ProgramDigest::new(&facts);
    let mut sink = sink.map(std::io::BufWriter::new);
    if let Some(sink) = &mut sink {
        sink.write_all(MAGIC).map_err(|error| error.to_string())?;
    }
    let mut footer = Vec::new();
    let mut rows = rows;
    for declaration in declarations {
        let row = rows.next().ok_or("a declaration has no final row")?;
        digest.entry(row.entry);
        let body = match row.body {
            FinalBody::Extern => {
                digest.external(declaration)?;
                None
            }
            FinalBody::Wire(bytes, sha256) => {
                digest.body(&sha256);
                if let Some(sink) = &mut sink {
                    sink.write_all(bytes).map_err(|error| error.to_string())?;
                }
                Some(bytes.len() as u64)
            }
            FinalBody::Tir(body) => {
                let mut tee = Tee {
                    sink: sink.as_mut().map(|sink| sink as &mut dyn Write),
                    bytes: 0,
                    digest: Sha256::new(),
                };
                // The encoder makes many writes of a few bytes.
                let mut buffered = std::io::BufWriter::new(&mut tee);
                write_tir_function(body, &table, &mut buffered)
                    .map_err(|error| error.to_string())
                    .and_then(|()| buffered.flush().map_err(|error| error.to_string()))
                    .map_err(|error| format!("final body `{}`: {error}", body.name))?;
                drop(buffered);
                digest.body(&tee.digest.finalize().into());
                Some(tee.bytes)
            }
        };
        footer.push(FooterRow {
            entry: row.entry.map(|entry| entry.logical_symbol().to_owned()),
            body,
        });
    }
    if rows.next().is_some() {
        return Err("a final row has no declaration".into());
    }
    if let Some(mut sink) = sink {
        let footer = rmp_serde::to_vec_named(&FooterRef {
            target_plan: facts.target_plan,
            module_registry: facts.module_registry,
            code_slots: facts.code_slots,
            declarations,
            rows: footer,
        })
        .map_err(|error| error.to_string())?;
        sink.write_all(&footer)
            .and_then(|()| sink.write_all(&(footer.len() as u64).to_le_bytes()))
            .and_then(|()| sink.flush())
            .map_err(|error| error.to_string())?;
    }
    Ok(digest.0.finish_bytes())
}

/// One encoding of a body for its digest and its file.
struct Tee<'a> {
    sink: Option<&'a mut dyn Write>,
    bytes: u64,
    digest: Sha256,
}

impl Write for Tee<'_> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if let Some(sink) = &mut self.sink {
            sink.write_all(bytes)?;
        }
        self.digest.update(bytes);
        self.bytes += bytes.len() as u64;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The file of one program. Its bodies are still encoded.
pub struct FinalProgram {
    bytes: Vec<u8>,
    pub declarations: Vec<FunctionIR>,
    pub module_registry: Option<ModuleRegistryIR>,
    pub code_slots: CodeSlotBindings,
    bodies: Vec<Option<Range<usize>>>,
}

impl FinalProgram {
    /// Admit a file whose digest is `expected`, the one that the build reply
    /// gives with the object, in hexadecimal.
    pub fn read(bytes: Vec<u8>, expected: &str) -> Result<Self, String> {
        let malformed = || "malformed final program".to_owned();
        let (rest, length) = bytes.split_last_chunk::<8>().ok_or_else(malformed)?;
        let end = usize::try_from(u64::from_le_bytes(*length))
            .ok()
            .and_then(|length| rest.len().checked_sub(length))
            .filter(|&end| end >= MAGIC.len() && rest.starts_with(MAGIC))
            .ok_or_else(malformed)?;
        let Footer {
            target_plan,
            module_registry,
            code_slots,
            declarations,
            rows,
        } = rmp_serde::from_slice(&rest[end..]).map_err(|error| error.to_string())?;
        if rows.len() != declarations.len() {
            return Err(malformed());
        }
        let mut digest = ProgramDigest::new(&ProgramFacts {
            target_plan: &target_plan,
            module_registry: module_registry.as_ref(),
            code_slots: code_slots.as_ref(),
        });
        let mut next = MAGIC.len();
        let mut bodies = Vec::with_capacity(rows.len());
        for (row, declaration) in rows.iter().zip(&declarations) {
            if row.body.is_none() != declaration.is_extern || !declaration.ops.is_empty() {
                return Err(malformed());
            }
            let entry = match &row.entry {
                Some(name) => {
                    Some(CompiledExecutionEntry::from_logical(name).ok_or_else(malformed)?)
                }
                None => None,
            };
            digest.entry(entry);
            bodies.push(match row.body {
                None => {
                    digest.external(declaration)?;
                    None
                }
                Some(length) => {
                    let range = usize::try_from(length)
                        .ok()
                        .and_then(|length| next.checked_add(length))
                        .filter(|&stop| stop <= end)
                        .map(|stop| next..stop)
                        .ok_or_else(malformed)?;
                    next = range.end;
                    digest.body(&Sha256::digest(&rest[range.clone()]).into());
                    Some(range)
                }
            });
        }
        if next != end {
            return Err(malformed());
        }
        if digest.0.finish_hex() != expected {
            return Err("the final program is not the one that the object holds".into());
        }
        Ok(Self {
            bytes,
            declarations,
            module_registry,
            code_slots: code_slots.unwrap_or_default(),
            bodies,
        })
    }
}

/// The bodies of a [`FinalProgram`], each decoded once, when a reader first
/// asks for it.
pub struct FinalBodies<'a> {
    program: &'a FinalProgram,
    ids: HashMap<&'a str, FunctionId>,
    decoded: Vec<OnceLock<Result<TirFunction, String>>>,
}

impl<'a> FinalBodies<'a> {
    pub fn of(program: &'a FinalProgram) -> Result<Self, String> {
        let ids = crate::function_table::function_ids_by_symbol(&program.declarations);
        if ids.len() != program.declarations.len() {
            return Err("the final program has duplicate symbols".into());
        }
        Ok(Self {
            program,
            ids,
            decoded: program.bodies.iter().map(|_| OnceLock::new()).collect(),
        })
    }

    pub fn id(&self, symbol: &str) -> Option<FunctionId> {
        self.ids.get(symbol).copied()
    }

    /// Each row in order, and whether the program has its body.
    pub fn rows(&self) -> impl Iterator<Item = bool> {
        self.program.bodies.iter().map(Option::is_some)
    }

    pub fn body(&self, id: FunctionId) -> Result<&TirFunction, String> {
        let range = self
            .program
            .bodies
            .get(id.index())
            .and_then(Option::as_ref)
            .ok_or_else(|| format!("missing compiled body {id:?}"))?;
        self.decoded[id.index()]
            .get_or_init(|| {
                let declaration = &self.program.declarations[id.index()];
                deserialize_tir_function(&self.program.bytes[range.clone()], &|name| self.id(name))
                    .filter(|body| {
                        body.name == declaration.name
                            && body.return_abi == declaration.return_abi
                            && body.param_names == declaration.params
                    })
                    .ok_or_else(|| format!("invalid final body for `{}`", declaration.name))
            })
            .as_ref()
            .map_err(Clone::clone)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tir::types::TirType;

    /// The judge must never run a body that is not in the object.
    #[test]
    fn a_file_that_is_not_the_program_of_the_object_is_refused() {
        let body = TirFunction::new(
            "main".into(),
            vec![],
            TirType::None,
            crate::FunctionReturnAbi::Void,
        );
        let declaration = FunctionIR {
            name: body.name.clone(),
            return_abi: body.return_abi,
            ..Default::default()
        };
        let facts = ProgramFacts {
            target_plan: "target",
            module_registry: None,
            code_slots: None,
        };
        let write = |sink| {
            let row = FinalRow {
                entry: None,
                body: FinalBody::Tir(&body),
            };
            let declarations = std::slice::from_ref(&declaration);
            write_final_program(facts, declarations, std::iter::once(row), sink).unwrap()
        };
        let mut file = Vec::new();
        let digest = write(Some(&mut file as &mut dyn Write));
        assert_eq!(digest, write(None));
        let expected: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();

        let program = FinalProgram::read(file.clone(), &expected).unwrap();
        let bodies = FinalBodies::of(&program).unwrap();
        let id = bodies.id("main").unwrap();
        assert_eq!(bodies.body(id).unwrap().name, "main");

        file[MAGIC.len()] ^= 1;
        assert!(FinalProgram::read(file, &expected).is_err());
    }
}
