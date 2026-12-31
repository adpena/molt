//! The final TIR of one program: its digest, and the file that carries it to
//! a reader in another process.
//!
//! The digest binds each body, each declaration without a body, each compiled
//! entry role and the program facts outside the bodies. Equal digests mean
//! equal final TIR (design 25, "Program digest and early cutoff"). The file
//! holds all of that, so its reader computes the digest again and needs no
//! trust in the writer.
//!
//! Layout: the magic, the bodies in row order, the footer, and the length of
//! the footer as a little-endian `u64`. The footer follows the bodies because
//! only then does the writer know their lengths. It has the SHA-256 of each
//! body, so a reader checks the footer first and a body when it decodes it.
//!
//! A program that links the compiled library names the final file of that
//! library and does not hold its bodies. The digest binds the digest of that
//! file and never its path.

use std::io::Write;
use std::ops::Range;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::function::TirFunction;
use super::serialize::{deserialize_tir_function, write_tir_function};
use crate::code_slots::CodeSlotBindings;
use crate::content_digest::CompilationCacheKey;
use crate::runtime_callable_abi_generated::CompiledExecutionEntry;
use crate::{FunctionIR, FunctionId, FunctionTable, ModuleRegistryIR};

const MAGIC: &[u8] = b"molt-final-program-v2\n";

/// The facts of a program outside its bodies: the target plan, the module
/// registry (initialization order and slot tables) and the slot bindings.
/// Runtime functions are typed ids in the bodies, and the revision of the
/// runtime ABI is a link input.
#[derive(Clone, Copy)]
pub struct ProgramFacts<'a> {
    pub target_plan: &'a str,
    pub module_registry: Option<&'a ModuleRegistryIR>,
    pub code_slots: Option<&'a CodeSlotBindings>,
    /// The library that the program links.
    pub library: Option<&'a FinalLibrary>,
}

/// The final file of a compiled library, and its digest.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FinalLibrary {
    pub path: String,
    pub digest: [u8; 32],
}

/// What a build does with its final TIR beside the object.
#[derive(Debug, Default)]
pub struct FinalOutput {
    /// The library that the object is linked with.
    pub library: Option<FinalLibrary>,
    /// Takes the program for a reader outside this process.
    pub sink: Option<std::fs::File>,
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
    library: Option<&'a FinalLibrary>,
    declarations: &'a [FunctionIR],
    rows: Vec<FooterRow>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Footer {
    target_plan: String,
    module_registry: Option<ModuleRegistryIR>,
    code_slots: Option<CodeSlotBindings>,
    library: Option<FinalLibrary>,
    declarations: Vec<FunctionIR>,
    rows: Vec<FooterRow>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FooterRow {
    entry: Option<String>,
    /// None: another object defines the function.
    body: Option<FooterBody>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FooterBody {
    bytes: u64,
    sha256: [u8; 32],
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
        if let Some(library) = facts.library {
            key.precomputed_digest_field(b"library", &library.digest);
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
                Some(FooterBody {
                    bytes: bytes.len() as u64,
                    sha256,
                })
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
                let sha256 = tee.digest.finalize().into();
                digest.body(&sha256);
                Some(FooterBody {
                    bytes: tee.bytes,
                    sha256,
                })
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
            library: facts.library,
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

/// The file of one program or of one library. Its bodies are still encoded.
pub struct FinalProgram {
    bytes: Box<dyn AsRef<[u8]> + Send + Sync>,
    digest: [u8; 32],
    pub target_plan: String,
    pub declarations: Vec<FunctionIR>,
    pub module_registry: Option<ModuleRegistryIR>,
    pub code_slots: CodeSlotBindings,
    /// The library that the program links. Its bodies are in that file.
    pub library: Option<FinalLibrary>,
    entries: Vec<Option<CompiledExecutionEntry>>,
    bodies: Vec<Option<EncodedBody>>,
    /// The rows in the order of their symbols, each of which is there once.
    by_symbol: Vec<u32>,
}

struct EncodedBody {
    place: Range<usize>,
    sha256: [u8; 32],
    /// A reader found the bytes and the form of the body good. The programs
    /// that link one library read one [`FinalProgram`], so they check it once.
    admitted: AtomicBool,
}

impl FinalProgram {
    /// Admit a file whose digest is `expected`: the one that the build reply
    /// gives with the object, or the one of a [`FinalLibrary`]. This reads the
    /// footer. A body is checked when it is decoded.
    pub fn read(
        bytes: impl AsRef<[u8]> + Send + Sync + 'static,
        expected: &[u8; 32],
    ) -> Result<Self, String> {
        let malformed = || "malformed final program".to_owned();
        let file = bytes.as_ref();
        let (rest, length) = file.split_last_chunk::<8>().ok_or_else(malformed)?;
        let end = usize::try_from(u64::from_le_bytes(*length))
            .ok()
            .and_then(|length| rest.len().checked_sub(length))
            .filter(|&end| end >= MAGIC.len() && rest.starts_with(MAGIC))
            .ok_or_else(malformed)?;
        let Footer {
            target_plan,
            module_registry,
            code_slots,
            library,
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
            library: library.as_ref(),
        });
        let mut next = MAGIC.len();
        let mut entries = Vec::with_capacity(rows.len());
        let mut bodies = Vec::with_capacity(rows.len());
        for (row, declaration) in rows.into_iter().zip(&declarations) {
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
            entries.push(entry);
            bodies.push(match row.body {
                None => {
                    digest.external(declaration)?;
                    None
                }
                Some(FooterBody { bytes, sha256 }) => {
                    let place = usize::try_from(bytes)
                        .ok()
                        .and_then(|length| next.checked_add(length))
                        .filter(|&stop| stop <= end)
                        .map(|stop| next..stop)
                        .ok_or_else(malformed)?;
                    next = place.end;
                    digest.body(&sha256);
                    Some(EncodedBody {
                        place,
                        sha256,
                        admitted: AtomicBool::new(false),
                    })
                }
            });
        }
        if next != end {
            return Err(malformed());
        }
        if digest.0.finish_bytes() != *expected {
            return Err("the final program is not the one that the object holds".into());
        }
        let symbol = |&row: &u32| declarations[row as usize].name.as_str();
        let mut by_symbol: Vec<u32> = (0..).take(declarations.len()).collect();
        by_symbol.sort_unstable_by(|left, right| symbol(left).cmp(symbol(right)));
        if by_symbol
            .windows(2)
            .any(|pair| symbol(&pair[0]) == symbol(&pair[1]))
        {
            return Err("the final program has duplicate symbols".into());
        }
        Ok(Self {
            bytes: Box::new(bytes),
            digest: *expected,
            target_plan,
            declarations,
            module_registry,
            code_slots: code_slots.unwrap_or_default(),
            library,
            entries,
            bodies,
            by_symbol,
        })
    }

    pub fn digest(&self) -> &[u8; 32] {
        &self.digest
    }

    /// Each row as [`write_final_program`] takes it, with no body decoded. The
    /// bytes of a body are not checked against their digest. The reader of the
    /// file that they go to does that.
    pub fn rows(&self) -> impl Iterator<Item = (&FunctionIR, FinalRow<'_>)> {
        let bytes = (*self.bytes).as_ref();
        self.declarations
            .iter()
            .zip(self.entries.iter().zip(&self.bodies))
            .map(move |(declaration, (&entry, body))| {
                let body = body.as_ref().map_or(FinalBody::Extern, |body| {
                    FinalBody::Wire(&bytes[body.place.clone()], body.sha256)
                });
                (declaration, FinalRow { entry, body })
            })
    }

    fn position(&self, symbol: &str) -> Option<usize> {
        let found = self
            .by_symbol
            .binary_search_by(|&row| self.declarations[row as usize].name.as_str().cmp(symbol));
        found.ok().map(|at| self.by_symbol[at] as usize)
    }

    /// The row that holds the body of `symbol`.
    fn local(&self, symbol: &str) -> Option<usize> {
        self.position(symbol)
            .filter(|&row| self.bodies[row].is_some())
    }
}

/// The bodies that one program can enter, each decoded once, when a reader
/// first asks for it. The rows of the library come first, so the program does
/// not change the number of a library function.
pub struct FinalBodies<'a> {
    program: &'a FinalProgram,
    library: Option<&'a FinalProgram>,
    decoded: Vec<OnceLock<Result<TirFunction, String>>>,
}

impl<'a> FinalBodies<'a> {
    /// `library` is the file that `program` names.
    pub fn of(
        program: &'a FinalProgram,
        library: Option<&'a FinalProgram>,
    ) -> Result<Self, String> {
        let named = program.library.as_ref().map(|library| &library.digest);
        if named != library.map(FinalProgram::digest) {
            return Err("the library is not the one that the program links".into());
        }
        let rows = library.map_or(0, |library| library.bodies.len()) + program.bodies.len();
        Ok(Self {
            program,
            library,
            decoded: (0..rows).map(|_| OnceLock::new()).collect(),
        })
    }

    pub fn program(&self) -> &'a FinalProgram {
        self.program
    }

    fn first_own(&self) -> usize {
        self.library.map_or(0, |library| library.bodies.len())
    }

    /// What a body of the program means by `symbol`: a body of the program,
    /// then a body of the library.
    pub fn id(&self, symbol: &str) -> Option<FunctionId> {
        let own = |row| self.first_own() + row;
        let row = (self.program.local(symbol).map(own))
            .or_else(|| self.library?.local(symbol))
            .or_else(|| self.program.position(symbol).map(own));
        row.map(FunctionId::from_index)
    }

    /// Each row in order, and whether it has its body.
    pub fn rows(&self) -> impl Iterator<Item = bool> {
        let files = self.library.into_iter().chain([self.program]);
        files.flat_map(|file| file.bodies.iter().map(Option::is_some))
    }

    fn encoded(
        &self,
        id: FunctionId,
    ) -> Result<(&'a FinalProgram, usize, &'a EncodedBody), String> {
        let (file, row) = match (id.index().checked_sub(self.first_own()), self.library) {
            (None, Some(library)) => (library, id.index()),
            (row, _) => (self.program, row.unwrap_or(id.index())),
        };
        let body = file.bodies.get(row).and_then(Option::as_ref);
        body.map(|body| (file, row, body))
            .ok_or_else(|| format!("missing compiled body {id:?}"))
    }

    pub fn body(&self, id: FunctionId) -> Result<&TirFunction, String> {
        let (file, row, encoded) = self.encoded(id)?;
        self.decoded[id.index()]
            .get_or_init(|| {
                let declaration = &file.declarations[row];
                let bytes = &(*file.bytes).as_ref()[encoded.place.clone()];
                let good = encoded.admitted.load(Ordering::Relaxed)
                    || <[u8; 32]>::from(Sha256::digest(bytes)) == encoded.sha256;
                // A library body names only bodies of the library.
                let resolve = |name: &str| match self.library {
                    Some(library) if std::ptr::eq(file, library) => {
                        library.local(name).map(FunctionId::from_index)
                    }
                    _ => self.id(name),
                };
                good.then(|| deserialize_tir_function(bytes, &resolve))
                    .flatten()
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

    /// The body, after `check` found its form good. A body that one program
    /// admitted is good for each program that reads the same file.
    pub fn admitted(
        &self,
        id: FunctionId,
        check: impl FnOnce(&TirFunction) -> Result<(), String>,
    ) -> Result<&TirFunction, String> {
        let (_, _, encoded) = self.encoded(id)?;
        let body = self.body(id)?;
        if !encoded.admitted.load(Ordering::Relaxed) {
            check(body)?;
            encoded.admitted.store(true, Ordering::Relaxed);
        }
        Ok(body)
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
            library: None,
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

        let program = FinalProgram::read(file.clone(), &digest).unwrap();
        let bodies = FinalBodies::of(&program, None).unwrap();
        let id = bodies.id("main").unwrap();
        assert_eq!(bodies.body(id).unwrap().name, "main");

        // The digest binds the footer, and the footer binds the body.
        let mut other = file.clone();
        other[MAGIC.len()] ^= 1;
        let program = FinalProgram::read(other, &digest).unwrap();
        let bodies = FinalBodies::of(&program, None).unwrap();
        assert!(bodies.body(id).is_err());
        assert!(FinalProgram::read(file, &[0; 32]).is_err());
    }
}
