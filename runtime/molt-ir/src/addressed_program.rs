//! Content-addressed backend IR transport (HF-516).
//!
//! A lease names its program as an ordered list of function digests and ships
//! the bodies its receiver lacks. A digest is SHA-256 over
//! [`FUNCTION_DIGEST_DOMAIN`] and the exact MessagePack encoding of one body.
//! A compiler-held body computes this address directly from typed IR. The
//! CLI's `molt.cli.function_records.function_body_digest` addresses wire bodies.
//! The receiver hashes every shipped body, so a body can only fill the slot its
//! own bytes name. One-shot receivers require every body; the backend daemon
//! supplies the rest from its resident store and asks again for the bodies it
//! no longer holds. A compiler-held fragment fills listed positions from its
//! owned symbolic bodies, and final assembly binds the shared symbol table.
//!
//! Validation splits along the same line: each admitted body passes
//! [`crate::ir::validate_function_transport_contract`] once, and every program
//! passes the one program resolution ([`AddressedProgram::resolve`]), whether a
//! daemon keeps it addressed or a one-shot receiver opens every body
//! ([`AddressedProgram::assemble`]).

use crate::deterministic_hash::{HashMap, HashSet};
use std::collections::BTreeSet;
use std::fmt;
use std::io::BufReader;
use std::marker::PhantomData;
use std::sync::Arc;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest as _, Sha256};

use crate::FunctionId;
use crate::code_slots::{CodeSlotBindings, CodeSlotUse};
use crate::content_digest::bytes_to_lower_hex;
use crate::ir::registry_catalog::{
    NoRegistryPacker, ReadCatalog, RegistryCatalogPacker, admit_single_registry,
};
use crate::ir::{
    BackendIrDocument, FunctionIR, ModuleRegistryIR, PgoProfileIR, SimpleIR,
    symbolic_function_body, validate_function_transport_execution,
};
use crate::runtime_callable_abi_generated::CompiledExecutionEntry;

mod app_callable;
mod builtin_loads;
pub use builtin_loads::BuiltinLoadProof;
mod facts;
mod link;
pub use app_callable::{
    AppCallableKind, AppCallableManifest, AppCallableRequirements, FunctionCallableFacts,
    admit_app_callable_requirements, collect_app_callable_requirements,
    compute_app_callable_manifest, compute_app_callable_manifest_checked,
};
use facts::{FunctionAdmissionFacts, FunctionBinding};
pub use link::{
    FunctionLinkFacts, LinkSite, builtin_callable_symbol, visit_gpu_descriptor_body_symbols,
};

/// Domain tag of a function body digest. The CLI's
/// `molt.cli.function_records._FUNCTION_DIGEST_DOMAIN` spells the same bytes;
/// both sides pin the digest of an empty body to one literal in their tests.
pub const FUNCTION_DIGEST_DOMAIN: &[u8] = b"molt.function-body.msgpack.v1\0";

const DIGEST_BYTES: usize = 32;

/// The identity of one function body: SHA-256 over the domain tag and the
/// exact transported bytes.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FunctionDigest([u8; DIGEST_BYTES]);

impl FunctionDigest {
    pub fn of_body(body: &[u8]) -> Self {
        let mut hasher = Sha256::new();
        hasher.update(FUNCTION_DIGEST_DOMAIN);
        hasher.update(body);
        Self(hasher.finalize().into())
    }

    fn of_function(function: &FunctionIR) -> Result<Self, String> {
        crate::content_digest::stream_digest(|writer| {
            writer
                .write_all(FUNCTION_DIGEST_DOMAIN)
                .map_err(|error| error.to_string())?;
            rmp_serde::encode::write_named(writer, function).map_err(|error| error.to_string())
        })
        .map(Self)
    }

    pub fn as_bytes(&self) -> &[u8; DIGEST_BYTES] {
        &self.0
    }

    /// Split `32·N` concatenated digest bytes, in order.
    pub fn split_concatenated(bytes: &[u8]) -> Result<Vec<Self>, String> {
        if !bytes.len().is_multiple_of(DIGEST_BYTES) {
            return Err(format!(
                "function digest list has {} bytes, not a multiple of {DIGEST_BYTES}",
                bytes.len()
            ));
        }
        Ok(bytes
            .as_chunks::<DIGEST_BYTES>()
            .0
            .iter()
            .map(|chunk| Self(*chunk))
            .collect())
    }

    /// Parse `64·N` concatenated lowercase hex digits, in order.
    pub fn parse_concatenated_hex(text: &str) -> Result<Vec<Self>, String> {
        let hex = text.as_bytes();
        if !hex.len().is_multiple_of(2 * DIGEST_BYTES) {
            return Err(format!(
                "function digest hex has {} digits, not a multiple of {}",
                hex.len(),
                2 * DIGEST_BYTES
            ));
        }
        fn nibble(digit: u8) -> Result<u8, String> {
            match digit {
                b'0'..=b'9' => Ok(digit - b'0'),
                b'a'..=b'f' => Ok(digit - b'a' + 10),
                _ => Err(format!(
                    "function digest hex contains {:?}; lowercase hex is required",
                    char::from(digit)
                )),
            }
        }
        let mut bytes = Vec::with_capacity(hex.len() / 2);
        for [high, low] in hex.as_chunks::<2>().0 {
            bytes.push((nibble(*high)? << 4) | nibble(*low)?);
        }
        Self::split_concatenated(&bytes)
    }
}

impl fmt::Debug for FunctionDigest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "FunctionDigest({self})")
    }
}

impl fmt::Display for FunctionDigest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&bytes_to_lower_hex(&self.0))
    }
}

/// One MessagePack `bin` value, owned.
struct WireBytes(Vec<u8>);

impl<'de> Deserialize<'de> for WireBytes {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl serde::de::Visitor<'_> for Visitor {
            type Value = WireBytes;
            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a MessagePack bin value")
            }
            fn visit_bytes<E: serde::de::Error>(self, bytes: &[u8]) -> Result<WireBytes, E> {
                Ok(WireBytes(bytes.to_vec()))
            }
            fn visit_byte_buf<E: serde::de::Error>(self, bytes: Vec<u8>) -> Result<WireBytes, E> {
                Ok(WireBytes(bytes))
            }
        }
        deserializer.deserialize_byte_buf(Visitor)
    }
}

/// One MessagePack `bin` value, borrowed.
struct WireBytesRef<'a>(&'a [u8]);

impl Serialize for WireBytesRef<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_bytes(self.0)
    }
}

/// Two words of `Arc` reference counts in front of each shared allocation.
const ARC_HEADER_BYTES: usize = 2 * std::mem::size_of::<usize>();

/// The exact bytes of one function body that passed admission (I1): they
/// hash to the digest that names them, decode, and pass
/// [`crate::ir::validate_function_transport_contract`]. Only lease admission constructs
/// one, so a resident store holds nothing else. Cheap to clone.
#[derive(Clone)]
pub struct AdmittedWireBody {
    bytes: Arc<[u8]>,
    facts: Arc<FunctionAdmissionFacts>,
}

impl AdmittedWireBody {
    /// Decode the body again (I2). Decoding is deterministic, so the value
    /// equals the one admission validated; this skips the per-function check.
    /// An error means the decoder itself broke its invariant.
    pub fn decode(&self) -> Result<FunctionIR, String> {
        rmp_serde::from_slice(&self.bytes).map_err(|error| {
            format!(
                "admitted function body {} no longer decodes: {error}",
                FunctionDigest::of_body(&self.bytes)
            )
        })
    }

    /// The bytes a store charges for keeping this body: its length plus the
    /// `Arc` header.
    pub fn retained_bytes(&self) -> usize {
        self.bytes
            .len()
            .saturating_add(2 * ARC_HEADER_BYTES)
            .saturating_add(self.facts.retained_bytes())
    }
}

/// Whether lease admission keeps each shipped body's bytes beside its decoded
/// value. Only a receiver with a resident store (the backend daemon) keeps
/// them; one-shot receivers drop each buffer once it is decoded.
trait WireRetention {
    const KEEP: bool;
}

/// One-shot receivers: the decoded value only.
struct DropWire;

impl WireRetention for DropWire {
    const KEEP: bool = false;
}

/// The backend daemon: the bytes go to the store, the value to the program.
struct KeepWire;

impl WireRetention for KeepWire {
    const KEEP: bool = true;
}

/// One admitted shipped body: its decoded value for this program, and its
/// bytes when the receiver keeps them.
#[derive(Clone)]
struct ShippedBody {
    function: Arc<FunctionIR>,
    wire: Option<AdmittedWireBody>,
    facts: Option<Arc<FunctionAdmissionFacts>>,
    origin: BodyOrigin,
}

fn require_symbolic_body(function: &FunctionIR) -> Result<(), String> {
    for (site, op) in function.ops.iter().enumerate() {
        // Both facts depend on this program. A new registry can withdraw
        // a builtin even if the body contains no document-local callee.
        let fact = if op.callee.is_some() {
            "document-local callee"
        } else if op.cold().builtin_load.is_some() {
            "builtin load from a prior resolution"
        } else {
            continue;
        };
        return Err(format!(
            "addressed function `{}` op#{site} carries a {fact}",
            function.name
        ));
    }
    Ok(())
}

/// Decode and admit one body while the lease is read. The decoder can reuse
/// its wire buffer for the next body once the typed function owns its data.
struct AdmittedBody<R>(FunctionDigest, ShippedBody, PhantomData<R>);

impl<'de, R: WireRetention> Deserialize<'de> for AdmittedBody<R> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor<R>(PhantomData<R>);

        impl<'de, R: WireRetention> serde::de::Visitor<'de> for Visitor<R> {
            type Value = AdmittedBody<R>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("one MessagePack binary function body")
            }

            fn visit_bytes<E: serde::de::Error>(self, bytes: &[u8]) -> Result<AdmittedBody<R>, E> {
                let digest = FunctionDigest::of_body(bytes);
                let function = rmp_serde::from_slice(bytes)
                    .map_err(|error| E::custom(format!("function body {digest}: {error}")))?;
                require_symbolic_body(&function).map_err(E::custom)?;
                let execution = validate_function_transport_execution(&function)
                    .map_err(|error| E::custom(format!("invalid SimpleIR contract: {error}")))?;
                let facts = R::KEEP
                    .then(|| Arc::new(FunctionAdmissionFacts::of(&function, execution.as_ref())));
                let wire = facts.as_ref().map(|facts| AdmittedWireBody {
                    bytes: Arc::from(bytes),
                    facts: Arc::clone(facts),
                });
                Ok(AdmittedBody(
                    digest,
                    ShippedBody {
                        function: Arc::new(function),
                        wire,
                        facts,
                        origin: BodyOrigin::ShippedWire,
                    },
                    PhantomData,
                ))
            }

            fn visit_byte_buf<E: serde::de::Error>(
                self,
                bytes: Vec<u8>,
            ) -> Result<AdmittedBody<R>, E> {
                self.visit_bytes(&bytes)
            }
        }

        deserializer.deserialize_byte_buf(Visitor(PhantomData))
    }
}

struct AdmittedBodies<R>(HashMap<FunctionDigest, ShippedBody>, PhantomData<R>);

impl<'de, R: WireRetention> Deserialize<'de> for AdmittedBodies<R> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor<R>(PhantomData<R>);

        impl<'de, R: WireRetention> serde::de::Visitor<'de> for Visitor<R> {
            type Value = AdmittedBodies<R>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a sequence of MessagePack function bodies")
            }

            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut sequence: A,
            ) -> Result<AdmittedBodies<R>, A::Error> {
                let mut bodies = HashMap::default();
                while let Some(AdmittedBody::<R>(digest, body, _)) = sequence.next_element()? {
                    if bodies.insert(digest, body).is_some() {
                        return Err(serde::de::Error::custom(format!(
                            "function body {digest} is shipped twice"
                        )));
                    }
                }
                Ok(AdmittedBodies(bodies, PhantomData))
            }
        }

        deserializer.deserialize_seq(Visitor(PhantomData))
    }
}

/// Application leases publish a logical catalogue before the body array.
#[derive(Deserialize)]
#[serde(
    deny_unknown_fields,
    bound = "R: WireRetention, P: RegistryCatalogPacker"
)]
struct LeaseWire<R, P> {
    #[serde(default)]
    code_slots: CodeSlotBindings,
    function_bodies: AdmittedBodies<R>,
    function_digests: WireBytes,
    #[serde(default)]
    module_registry: Option<ModuleRegistryIR>,
    #[serde(default)]
    module_catalog: Option<ReadCatalog<P>>,
    #[serde(default)]
    profile: Option<PgoProfileIR>,
}

#[derive(Serialize)]
struct LeaseWireRef<'a, Bodies, Digests> {
    code_slots: &'a CodeSlotBindings,
    function_bodies: Bodies,
    function_digests: Digests,
    module_registry: &'a Option<ModuleRegistryIR>,
    profile: &'a Option<PgoProfileIR>,
}

/// Why a lease could not become a program.
#[derive(Debug, PartialEq, Eq)]
pub enum ProgramAssemblyError {
    /// Program positions whose digest has neither a shipped body nor a
    /// resident one; the sender ships them and asks again.
    MissingFunctions(Vec<usize>),
    /// The assembled program fails the cross-function transport contract.
    Invalid(String),
}

impl fmt::Display for ProgramAssemblyError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingFunctions(positions) => write!(
                formatter,
                "IR lease lacks {} function bodies (first at program position {})",
                positions.len(),
                positions.first().copied().unwrap_or_default()
            ),
            Self::Invalid(reason) => formatter.write_str(reason),
        }
    }
}

/// A decoded lease: the program order, the admitted shipped bodies and the
/// program header. Every shipped body matches its digest and passed
/// [`validate_function_transport_contract`].
pub struct AddressedProgram {
    digests: Vec<FunctionDigest>,
    shipped: HashMap<FunctionDigest, ShippedBody>,
    profile: Option<PgoProfileIR>,
    module_registry: Option<ModuleRegistryIR>,
    code_slots: CodeSlotBindings,
    compiler_owned: bool,
}

/// A closed addressed generation. Bindings belong to this generation, while
/// its original bodies retain their wire or compiler-owned representation.
pub struct ResolvedProgram {
    declarations: Vec<FunctionDeclaration>,
    rows: Vec<ResolvedRow>,
    pub profile: Option<PgoProfileIR>,
    pub module_registry: Option<ModuleRegistryIR>,
    pub code_slots: CodeSlotBindings,
}

/// Metadata for an addressed row. Body admission is explicit even if the
/// original definition has no operations.
#[derive(Clone)]
pub struct FunctionDeclaration(FunctionIR);

impl FunctionDeclaration {
    pub fn from_body(function: &FunctionIR) -> Self {
        Self(function.declaration())
    }

    pub fn symbol(&self) -> &str {
        &self.0.name
    }

    pub fn module(&self) -> Option<&str> {
        self.0.module.as_deref()
    }

    pub fn is_extern(&self) -> bool {
        self.0.is_extern
    }

    /// Carry this row's declaration beside an independently owned body.
    pub fn header(&self) -> FunctionIR {
        self.0.clone()
    }

    /// Introduce a declaration for a provider owned outside the current
    /// executable partition.
    pub fn external_provider(&self) -> Result<FunctionIR, String> {
        self.0.extern_declaration()
    }

    pub fn retained_bytes(&self) -> usize {
        let header = &self.0;
        let names = |items: &Vec<String>| {
            items.capacity() * std::mem::size_of::<String>()
                + items.iter().map(String::capacity).sum::<usize>()
        };
        header.name.capacity()
            + header.module.as_ref().map_or(0, String::capacity)
            + header.source_file.as_ref().map_or(0, String::capacity)
            + names(&header.params)
            + header.param_types.as_ref().map_or(0, names)
            + header.parameter_custody.capacity() * std::mem::size_of::<crate::ParameterCustody>()
    }
}

struct ResolvedRow {
    digest: FunctionDigest,
    source: Option<ProgramBodySource>,
    facts: Arc<FunctionAdmissionFacts>,
    bindings: BodyBindings,
}

#[derive(Clone)]
enum ProgramBodySource {
    Admitted(Arc<FunctionIR>, BodyOrigin),
    Resident(AdmittedWireBody),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BodyOrigin {
    ShippedWire,
    CompilerOwned,
    ResidentWire,
}

/// A selected function and the binding recipe of its exact program. Opening
/// selected functions is independent and can use the request's compiler pool.
#[derive(Clone)]
pub struct ResolvedBody {
    source: ProgramBodySource,
    bindings: BodyBindings,
}

impl ResolvedBody {
    pub fn operation_count(&self) -> usize {
        match &self.source {
            ProgramBodySource::Admitted(function, _) => function.ops.len(),
            ProgramBodySource::Resident(body) => body.facts.operation_count,
        }
    }

    pub fn remap_callees(&mut self, mut remap: impl FnMut(FunctionId) -> FunctionId) {
        for binding in &mut self.bindings.callees {
            binding.target = remap(binding.target);
        }
    }

    pub fn materialize(self) -> Result<(FunctionIR, BodyOrigin), String> {
        let (mut function, origin) = match self.source {
            ProgramBodySource::Admitted(function, origin) => {
                (Arc::unwrap_or_clone(function), origin)
            }
            ProgramBodySource::Resident(body) => (body.decode()?, BodyOrigin::ResidentWire),
        };
        self.bindings.apply(&mut function);
        Ok((function, origin))
    }
}

#[derive(Clone, Default)]
struct BodyBindings {
    callees: Vec<FunctionBinding>,
    builtin_loads: Vec<builtin_loads::BuiltinLoad>,
}

impl BodyBindings {
    fn apply(self, function: &mut FunctionIR) {
        for load in &self.builtin_loads {
            load.stamp(&mut function.ops[load.index]);
        }
        for binding in self.callees {
            let op = &mut function.ops[binding.index];
            op.callee = Some(binding.target);
            if let Some(signature) = binding.publication {
                op.set_cold(|cold| cold.python_signature = Some(signature));
            } else {
                op.s_value = None;
            }
        }
    }
}

impl ResolvedProgram {
    pub fn declarations(&self) -> &[FunctionDeclaration] {
        &self.declarations
    }

    /// Application-owned entry roles, in the same order as the function table.
    pub fn compiled_entries(
        &self,
    ) -> impl ExactSizeIterator<Item = Option<CompiledExecutionEntry>> + '_ {
        self.rows.iter().map(|row| row.facts.compiled_entry)
    }

    pub fn compiled_entry(&self, id: FunctionId) -> Option<CompiledExecutionEntry> {
        self.rows[id.index()].facts.compiled_entry
    }

    pub fn digest(&self, id: FunctionId) -> FunctionDigest {
        self.rows[id.index()].digest
    }

    pub fn builtin_load_proof(&self, id: FunctionId) -> BuiltinLoadProof {
        BuiltinLoadProof::resolved(&self.rows[id.index()].bindings.builtin_loads)
    }

    pub fn operation_count(&self, id: FunctionId) -> usize {
        self.rows[id.index()].facts.operation_count
    }

    pub fn body_origin(&self, id: FunctionId) -> Option<BodyOrigin> {
        self.rows[id.index()]
            .source
            .as_ref()
            .map(|source| match source {
                ProgramBodySource::Admitted(_, origin) => *origin,
                ProgramBodySource::Resident(_) => BodyOrigin::ResidentWire,
            })
    }

    pub fn link_facts(&self, id: FunctionId) -> &FunctionLinkFacts {
        &self.rows[id.index()].facts.link
    }

    pub fn callable_facts(&self, id: FunctionId) -> &FunctionCallableFacts {
        &self.rows[id.index()].facts.callables
    }

    pub fn callees(&self, id: FunctionId) -> impl Iterator<Item = FunctionId> + '_ {
        self.rows[id.index()]
            .bindings
            .callees
            .iter()
            .map(|entry| entry.target)
    }

    pub fn bindings(
        &self,
        id: FunctionId,
    ) -> impl Iterator<
        Item = (
            usize,
            FunctionId,
            Option<&crate::call_binding::PythonSignature>,
        ),
    > {
        self.rows[id.index()]
            .bindings
            .callees
            .iter()
            .map(|binding| (binding.index, binding.target, binding.publication.as_ref()))
    }

    /// Move a selected original body with this generation's decisions. The
    /// caller opens the result only if it needs to lower the body.
    pub fn take_body(&mut self, id: FunctionId) -> Result<ResolvedBody, String> {
        let row = &mut self.rows[id.index()];
        let source = row.source.take().ok_or_else(|| {
            format!(
                "compiled function `{}` was already materialized",
                self.declarations[id.index()].symbol()
            )
        })?;
        Ok(ResolvedBody {
            source,
            bindings: std::mem::take(&mut row.bindings),
        })
    }

    pub fn into_document(
        mut self,
        materialize: impl FnOnce(Vec<ResolvedBody>) -> Result<Vec<FunctionIR>, String>,
    ) -> Result<BackendIrDocument, String> {
        let bodies = (0..self.rows.len())
            .map(|index| self.take_body(FunctionId::from_index(index)))
            .collect::<Result<_, _>>()?;
        Ok(BackendIrDocument {
            ir: SimpleIR {
                functions: materialize(bodies)?,
                profile: self.profile,
            },
            module_registry: self.module_registry,
            code_slots: self.code_slots,
        })
    }
}

fn admit_compiler_body(
    function: &FunctionIR,
) -> Result<Option<crate::tir::dominators::SimpleExecutionDominance>, String> {
    require_symbolic_body(function)?;
    validate_function_transport_execution(function)
        .map_err(|error| format!("invalid SimpleIR contract: {error}"))
}

/// Bodies of the compiler, each admitted alone, with the facts that bind them
/// to a program. Admission reads one body and no other, so the worker that
/// lowers a module admits it. Binding then reads the facts and no operation.
#[derive(Default)]
pub struct CompilerBodies {
    functions: Vec<FunctionIR>,
    uses: Vec<facts::ProgramUses>,
    callables: Vec<FunctionCallableFacts>,
}

impl CompilerBodies {
    pub fn admit(functions: Vec<FunctionIR>) -> Result<Self, String> {
        let uses = functions
            .iter()
            .map(|function| {
                let execution = admit_compiler_body(function)?;
                Ok(facts::ProgramUses::of(function, execution.as_ref()))
            })
            .collect::<Result<_, String>>()?;
        let callables = functions.iter().map(FunctionCallableFacts::of).collect();
        Ok(Self {
            functions,
            uses,
            callables,
        })
    }

    pub fn functions(&self) -> &[FunctionIR] {
        &self.functions
    }

    pub fn append(&mut self, mut other: Self) {
        self.functions.append(&mut other.functions);
        self.uses.append(&mut other.uses);
        self.callables.append(&mut other.callables);
    }

    /// Which runtime callables each body can reach, in the order of the bodies.
    /// Binding does not read them, and it keeps the order.
    pub fn take_callables(&mut self) -> Vec<FunctionCallableFacts> {
        std::mem::take(&mut self.callables)
    }

    /// The other modules whose registry slot a body of the module `own` reads.
    /// Only a program gives a module its slot, so a module that is bound alone
    /// leaves these to each program that links it. Binding then does not check
    /// them, and the program must have a row for each.
    pub fn take_module_imports(&mut self, own: &str) -> BTreeSet<String> {
        let mut imports = BTreeSet::new();
        for uses in &mut self.uses {
            uses.take_module_imports(own, &mut imports);
        }
        imports
    }

    /// Number the symbols that own a slot of the program's code table, in the
    /// order of their text. A body names a slot by its symbol, and only the
    /// whole program gives it a number. `linked` owns slots in bodies that the
    /// program links and does not hold.
    pub fn code_slots<'a>(
        &'a self,
        linked: impl Iterator<Item = &'a str>,
    ) -> Result<CodeSlotBindings, String> {
        let uses = self.uses.iter().flat_map(facts::ProgramUses::code_slots);
        CodeSlotBindings::number(uses.flat_map(CodeSlotUse::owners).chain(linked))
    }

    /// Bind the complete program in its original allocation. No consumer
    /// addresses individual bodies. Use the functions themselves as
    /// declarations, with the same binding and stamping as a lease. The symbol
    /// table rejects duplicate owners, including repeated bodies.
    pub fn bind(
        self,
        module_registry: Option<ModuleRegistryIR>,
        code_slots: CodeSlotBindings,
    ) -> Result<BackendIrDocument, String> {
        let Self {
            mut functions,
            uses,
            callables: _,
        } = self;
        let bindings = facts::resolve(
            &uses.iter().collect::<Vec<_>>(),
            &functions,
            module_registry.as_ref(),
            &code_slots,
        )
        .map_err(|error| format!("invalid SimpleIR contract: {error}"))?;
        for (function, binding) in functions.iter_mut().zip(bindings) {
            binding.apply(function);
        }
        Ok(BackendIrDocument {
            ir: SimpleIR {
                functions,
                profile: None,
            },
            module_registry,
            code_slots,
        })
    }
}

impl AddressedProgram {
    /// Admit bodies already held by the compiler. The body address is the
    /// same as a native lease, while assembly takes ownership of the original
    /// typed value. Compilers that persist bodies use `encode_lease` separately.
    pub fn from_compiler_document(document: BackendIrDocument) -> Result<Self, String> {
        Self::from_compiler_document_projected(document, |_, _, _, _| Ok(()))
            .map(|(program, _)| program)
    }

    /// Publish consumer facts while the original compiler body and its
    /// transport validation are both available. Its declaration is the same
    /// one retained by linkage, so a projection need not construct it again.
    pub fn from_compiler_document_projected<R>(
        document: BackendIrDocument,
        mut project: impl FnMut(
            &FunctionIR,
            &FunctionIR,
            FunctionDigest,
            Option<&crate::tir::dominators::SimpleExecutionDominance>,
        ) -> Result<R, String>,
    ) -> Result<(Self, Vec<R>), String> {
        let BackendIrDocument {
            ir: SimpleIR { functions, profile },
            module_registry,
            code_slots,
        } = document;
        let mut digests = Vec::with_capacity(functions.len());
        let mut shipped = HashMap::with_capacity_and_hasher(functions.len(), Default::default());
        let mut observations = Vec::with_capacity(functions.len());
        for function in functions {
            let execution = admit_compiler_body(&function)?;
            let digest = FunctionDigest::of_function(&function)?;
            let facts = Arc::new(FunctionAdmissionFacts::of(&function, execution.as_ref()));
            observations.push(project(
                &function,
                &facts.declaration,
                digest,
                execution.as_ref(),
            )?);
            if shipped
                .insert(
                    digest,
                    ShippedBody {
                        function: Arc::new(function),
                        wire: None,
                        facts: Some(facts),
                        origin: BodyOrigin::CompilerOwned,
                    },
                )
                .is_some()
            {
                return Err(format!(
                    "function digest {digest} appears twice in the program"
                ));
            }
            digests.push(digest);
        }
        Ok((
            Self {
                digests,
                shipped,
                profile,
                module_registry,
                code_slots,
                compiler_owned: true,
            },
            observations,
        ))
    }

    /// Materialize a compiler-owned function only for a consumer that needs
    /// its wire bytes. The unchanged linked path moves the admitted value.
    pub fn encode_compiler_body(&self, digest: &FunctionDigest) -> Result<Vec<u8>, String> {
        if !self.compiler_owned {
            return Err("function does not have a compiler-owned body".into());
        }
        let body = self.shipped.get(digest).ok_or("unknown compiler body")?;
        rmp_serde::to_vec_named(body.function.as_ref()).map_err(|error| error.to_string())
    }

    fn require_compiler_fragment(&self) -> Result<(), String> {
        if !self.compiler_owned
            || self.profile.is_some()
            || self.module_registry.is_some()
            || !self.code_slots.is_empty()
        {
            return Err("an addressed fragment requires compiler-owned symbolic bodies".into());
        }
        Ok(())
    }

    /// Issue a new operation its own selection of an immutable fragment.
    /// The source keeps the symbolic rows. Final bindings live only on
    /// the receiving program, which opens a body on demand.
    pub fn share_compiler_fragment(&self) -> Result<Self, String> {
        self.require_compiler_fragment()?;
        Ok(Self {
            digests: self.digests.clone(),
            shipped: self.shipped.clone(),
            profile: None,
            module_registry: None,
            code_slots: CodeSlotBindings::default(),
            compiler_owned: true,
        })
    }

    /// Move a requested subset of an owned source fragment into a final
    /// program. An unrequested body can remain in its original source owner.
    /// Check the full request before any body moves.
    pub fn take_compiler_fragment(
        &mut self,
        requested: &BTreeSet<FunctionDigest>,
    ) -> Result<Self, String> {
        self.require_compiler_fragment()?;
        if let Some(digest) = requested.iter().find(|digest| !self.ships(digest)) {
            return Err(format!("unavailable compiler body {digest}"));
        }
        let mut digests = Vec::with_capacity(requested.len());
        let mut shipped = HashMap::with_capacity_and_hasher(requested.len(), Default::default());
        self.digests.retain(|digest| {
            if !requested.contains(digest) {
                return true;
            }
            let body = self.shipped.remove(digest).expect("checked compiler body");
            digests.push(*digest);
            shipped.insert(*digest, body);
            false
        });
        Ok(Self {
            digests,
            shipped,
            profile: None,
            module_registry: None,
            code_slots: CodeSlotBindings::default(),
            compiler_owned: true,
        })
    }

    /// Fill positions named by this program with already admitted local bodies.
    /// The destination owns program order and all program-wide metadata.
    /// Validate the batch against one index before publishing any of it.
    pub fn supply_fragments(
        &mut self,
        fragments: impl IntoIterator<Item = Self>,
    ) -> Result<(), String> {
        let mut fragments = fragments.into_iter();
        let Some(first) = fragments.next() else {
            return Ok(());
        };
        let expected: HashSet<_> = self.digests.iter().copied().collect();
        let mut additions = HashMap::default();
        for mut fragment in std::iter::once(first).chain(fragments) {
            if !fragment.compiler_owned {
                return Err("an addressed fragment requires compiler-owned symbolic bodies".into());
            }
            if fragment.profile.is_some()
                || fragment.module_registry.is_some()
                || !fragment.code_slots.is_empty()
            {
                return Err("an addressed fragment carries program-wide metadata".into());
            }
            for digest in fragment.digests {
                let body = fragment
                    .shipped
                    .remove(&digest)
                    .ok_or_else(|| format!("fragment is missing function body {digest}"))?;
                if !expected.contains(&digest) {
                    return Err(format!(
                        "fragment function body {digest} is not in the program"
                    ));
                }
                if self.ships(&digest) || additions.insert(digest, body).is_some() {
                    return Err(format!(
                        "function body {digest} already belongs to the program"
                    ));
                }
            }
        }
        self.shipped.extend(additions);
        Ok(())
    }

    /// Decode one lease from a bounded reader and require EOF after it. Each
    /// shipped body's buffer is dropped once it is decoded.
    pub fn from_msgpack_reader(reader: &mut impl std::io::Read) -> Result<Self, String> {
        Self::read::<DropWire, NoRegistryPacker>(reader)
    }

    /// Decode one lease and keep each shipped body's admitted bytes for a
    /// resident store ([`Self::shipped_wire`]).
    pub fn from_msgpack_reader_keeping_wire(
        reader: &mut impl std::io::Read,
    ) -> Result<Self, String> {
        Self::read::<KeepWire, NoRegistryPacker>(reader)
    }

    pub fn from_msgpack_reader_with_registry<P: RegistryCatalogPacker>(
        reader: &mut impl std::io::Read,
        keep_wire: bool,
    ) -> Result<Self, String> {
        if keep_wire {
            Self::read::<KeepWire, P>(reader)
        } else {
            Self::read::<DropWire, P>(reader)
        }
    }

    fn read<R: WireRetention, P: RegistryCatalogPacker>(
        reader: &mut impl std::io::Read,
    ) -> Result<Self, String> {
        let mut reader = BufReader::with_capacity(64 * 1024, reader);
        let mut deserializer = rmp_serde::Deserializer::new(&mut reader);
        let wire =
            LeaseWire::<R, P>::deserialize(&mut deserializer).map_err(|error| error.to_string())?;
        if !crate::ir::ir_frame_at_eof(&mut reader).map_err(|error| error.to_string())? {
            return Err("trailing bytes after the IR value".to_string());
        }
        Self::admit(wire)
    }

    /// Decode one lease that is exactly `bytes`.
    pub fn from_msgpack_bytes(mut bytes: &[u8]) -> Result<Self, String> {
        Self::from_msgpack_reader(&mut bytes)
    }

    fn admit<R, P>(wire: LeaseWire<R, P>) -> Result<Self, String> {
        let LeaseWire {
            code_slots,
            function_bodies: AdmittedBodies(shipped, _),
            function_digests,
            module_registry,
            module_catalog,
            profile,
        } = wire;
        let digests = FunctionDigest::split_concatenated(&function_digests.0)?;
        drop(function_digests);
        let mut listed = HashSet::with_capacity_and_hasher(digests.len(), Default::default());
        for digest in &digests {
            if !listed.insert(*digest) {
                return Err(format!(
                    "function digest {digest} appears twice in the program"
                ));
            }
        }
        for digest in shipped.keys() {
            if !listed.contains(digest) {
                return Err(format!(
                    "shipped function body {digest} is not in the program's digest list"
                ));
            }
        }
        Ok(Self {
            digests,
            shipped,
            profile,
            module_registry: admit_single_registry(module_registry, module_catalog)
                .map_err(|error| error.to_string())?,
            code_slots,
            compiler_owned: false,
        })
    }

    /// The program's functions, in order.
    pub fn digests(&self) -> &[FunctionDigest] {
        &self.digests
    }

    /// Borrow an admitted, still symbolic body for a read-only observation.
    /// It stays available for the link's independent choice of fragments.
    pub fn symbolic_body(&self, digest: &FunctionDigest) -> Option<&FunctionIR> {
        self.shipped.get(digest).map(|body| body.function.as_ref())
    }

    pub fn ships(&self, digest: &FunctionDigest) -> bool {
        self.shipped.contains_key(digest)
    }

    /// The admitted bytes of the shipped bodies, for a resident store, before
    /// [`Self::assemble`]. Empty unless the lease was read with
    /// [`Self::from_msgpack_reader_keeping_wire`].
    pub fn shipped_wire(&self) -> impl Iterator<Item = (FunctionDigest, &AdmittedWireBody)> {
        self.shipped
            .iter()
            .filter_map(|(digest, body)| body.wire.as_ref().map(|wire| (*digest, wire)))
    }

    /// Admit current declarations and symbolic dependencies without decoding
    /// the resident bodies that back them.
    pub fn resolve(
        self,
        mut resident: impl FnMut(usize, &FunctionDigest) -> Option<AdmittedWireBody>,
    ) -> Result<ResolvedProgram, ProgramAssemblyError> {
        let Self {
            digests,
            mut shipped,
            profile,
            module_registry,
            code_slots,
            ..
        } = self;
        let mut rows = Vec::with_capacity(digests.len());
        let mut declarations = Vec::with_capacity(digests.len());
        let mut missing = Vec::new();
        for (position, digest) in digests.into_iter().enumerate() {
            let (source, facts) = if let Some(body) = shipped.remove(&digest) {
                let facts = body
                    .facts
                    .unwrap_or_else(|| Arc::new(FunctionAdmissionFacts::of(&body.function, None)));
                (
                    ProgramBodySource::Admitted(body.function, body.origin),
                    facts,
                )
            } else if let Some(body) = resident(position, &digest) {
                let facts = Arc::clone(&body.facts);
                (ProgramBodySource::Resident(body), facts)
            } else {
                missing.push(position);
                continue;
            };
            declarations.push(facts.declaration.clone());
            rows.push(ResolvedRow {
                digest,
                source: Some(source),
                facts,
                bindings: BodyBindings::default(),
            });
        }
        if !missing.is_empty() {
            return Err(ProgramAssemblyError::MissingFunctions(missing));
        }
        let projection = rows.iter().map(|row| &row.facts.uses).collect::<Vec<_>>();
        let bindings = facts::resolve(
            &projection,
            &declarations,
            module_registry.as_ref(),
            &code_slots,
        )
        .map_err(|error| {
            ProgramAssemblyError::Invalid(format!("invalid SimpleIR contract: {error}"))
        })?;
        for (row, bindings) in rows.iter_mut().zip(bindings) {
            row.bindings = bindings;
        }
        Ok(ResolvedProgram {
            declarations: declarations.into_iter().map(FunctionDeclaration).collect(),
            rows,
            profile,
            module_registry,
            code_slots,
        })
    }

    /// Compose the program in order and open every body. The program passes
    /// the one resolution [`Self::resolve`] owns (callee bindings, builtin-load
    /// identities, program validation), so a one-shot receiver lowers exactly
    /// what the daemon lowers. `resident(position, digest)` supplies a function
    /// the lease does not ship.
    pub fn assemble(
        self,
        resident: impl FnMut(usize, &FunctionDigest) -> Option<AdmittedWireBody>,
    ) -> Result<BackendIrDocument, ProgramAssemblyError> {
        self.resolve(resident)?
            .into_document(|bodies| {
                bodies
                    .into_iter()
                    .map(|body| body.materialize().map(|(function, _)| function))
                    .collect()
            })
            .map_err(ProgramAssemblyError::Invalid)
    }

    /// Consume a complete body fragment before it has a program's slots or
    /// local function IDs. The final program still validates those bindings.
    pub fn into_symbolic_bodies(self) -> Result<Vec<FunctionIR>, String> {
        if self.profile.is_some() || self.module_registry.is_some() || !self.code_slots.is_empty() {
            return Err("an addressed fragment carries program-wide metadata".into());
        }
        self.unresolved_document(|_, _| None)
            .map(|document| document.ir.functions)
            .map_err(|error| error.to_string())
    }

    fn unresolved_document(
        self,
        mut resident: impl FnMut(usize, &FunctionDigest) -> Option<FunctionIR>,
    ) -> Result<BackendIrDocument, ProgramAssemblyError> {
        let Self {
            digests,
            mut shipped,
            profile,
            module_registry,
            code_slots,
            ..
        } = self;
        let mut functions = Vec::with_capacity(digests.len());
        let mut missing = Vec::new();
        for (position, digest) in digests.iter().enumerate() {
            match shipped
                .remove(digest)
                .map(|body| Arc::unwrap_or_clone(body.function))
                .or_else(|| resident(position, digest))
            {
                Some(function) => functions.push(function),
                None => missing.push(position),
            }
        }
        if !missing.is_empty() {
            return Err(ProgramAssemblyError::MissingFunctions(missing));
        }
        Ok(BackendIrDocument {
            ir: SimpleIR { functions, profile },
            module_registry,
            code_slots,
        })
    }

    /// Assemble a lease that must ship every body (one-shot backends, the fact
    /// graph and `molt-jit`, which keep no store).
    pub fn into_complete_document(self) -> Result<BackendIrDocument, String> {
        self.assemble(|_, _| None)
            .map_err(|error| error.to_string())
    }
}

/// Write a complete image to a staging sink. The caller can publish only
/// after the final buffered write succeeds.
pub fn write_complete_lease(
    document: &BackendIrDocument,
    writer: &mut dyn std::io::Write,
) -> std::io::Result<()> {
    use std::io::{BufWriter, Write};
    let mut output = BufWriter::new(writer);
    write_lease(document, None, &mut output).map_err(std::io::Error::other)?;
    output.flush()
}

/// Encode a complete lease for a consumer that needs the bytes in memory.
pub fn encode_complete_lease(document: &BackendIrDocument) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    write_lease(document, None, &mut bytes)?;
    Ok(bytes)
}

/// A partial lease still names every function in program order. MessagePack
/// needs the shipped count up front, so record each selection exactly once.
pub fn encode_lease(
    document: &BackendIrDocument,
    ship: impl Fn(usize) -> bool,
) -> Result<Vec<u8>, String> {
    let selected: Vec<_> = (0..document.ir.functions.len()).map(ship).collect();
    let mut bytes = Vec::new();
    write_lease(document, Some(&selected), &mut bytes)?;
    Ok(bytes)
}

// In LeaseWireRef the bodies precede the digests. Finish the digest list
// from the very bytes we ship, without retaining or re-encoding each body.
#[derive(Default)]
struct LeaseDigests(std::cell::OnceCell<Vec<u8>>);

impl Serialize for LeaseDigests {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let bytes = self.0.get().ok_or_else(|| {
            serde::ser::Error::custom("lease digests requested before bodies completed")
        })?;
        serializer.serialize_bytes(bytes)
    }
}

struct LeaseBodies<'a> {
    functions: &'a [FunctionIR],
    selected: Option<&'a [bool]>,
    digests: &'a LeaseDigests,
}

impl Serialize for LeaseBodies<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::{Error as _, SerializeSeq as _};

        let count = self.selected.map_or(self.functions.len(), |mask| {
            mask.iter().filter(|&&ship| ship).count()
        });
        let mut bodies = serializer.serialize_seq(Some(count))?;
        let mut digests = Vec::with_capacity(self.functions.len() * DIGEST_BYTES);
        let mut bytes = Vec::new();
        for (position, function) in self.functions.iter().enumerate() {
            let symbolic =
                symbolic_lease_body(self.functions, function).map_err(S::Error::custom)?;
            let digest = if self.selected.is_none_or(|mask| mask[position]) {
                bytes.clear();
                rmp_serde::encode::write_named(&mut bytes, symbolic.as_ref())
                    .map_err(S::Error::custom)?;
                bodies.serialize_element(&WireBytesRef(&bytes))?;
                FunctionDigest::of_body(&bytes)
            } else {
                FunctionDigest::of_function(symbolic.as_ref()).map_err(S::Error::custom)?
            };
            digests.extend_from_slice(digest.as_bytes());
        }
        let result = bodies.end()?;
        self.digests
            .0
            .set(digests)
            .map_err(|_| S::Error::custom("duplicate lease bodies"))?;
        Ok(result)
    }
}

fn write_lease(
    document: &BackendIrDocument,
    selected: Option<&[bool]>,
    mut writer: &mut dyn std::io::Write,
) -> Result<(), String> {
    let digests = LeaseDigests::default();
    rmp_serde::encode::write_named(
        &mut writer,
        &LeaseWireRef {
            code_slots: &document.code_slots,
            function_bodies: LeaseBodies {
                functions: &document.ir.functions,
                selected,
                digests: &digests,
            },
            function_digests: &digests,
            module_registry: &document.module_registry,
            profile: &document.ir.profile,
        },
    )
    .map_err(|error| error.to_string())
}

/// The digest each body of `document` has in a lease from [`encode_lease`].
pub fn lease_function_digests(document: &BackendIrDocument) -> Result<Vec<FunctionDigest>, String> {
    let functions = &document.ir.functions;
    functions
        .iter()
        .map(|function| {
            let symbolic = symbolic_lease_body(functions, function)?;
            FunctionDigest::of_function(symbolic.as_ref())
        })
        .collect()
}

fn symbolic_lease_body<'a>(
    functions: &[FunctionIR],
    function: &'a FunctionIR,
) -> Result<std::borrow::Cow<'a, FunctionIR>, String> {
    symbolic_function_body(
        function,
        |id| functions.get(id.index()).map(|row| row.name.as_str()),
        |_| {},
    )
}

#[cfg(test)]
#[path = "addressed_program_tests.rs"]
mod tests;
