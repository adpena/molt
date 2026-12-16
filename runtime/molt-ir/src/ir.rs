use serde::{Deserialize, Deserializer};

use crate::ir_schema;
use crate::json_boundary::{
    expect_object, optional_bool, optional_bytes, optional_i64, optional_string,
    optional_string_list, required_field, required_string, required_string_list,
};
use crate::tir::cfg::CFG;
use crate::tir::op_kinds_generated::{
    SimpleIrCallTargetRole, SimpleIrRuntimeRequirementBits, SimpleIrRuntimeRequirements,
    simpleir_call_target_role, simpleir_runtime_requirements_table,
    simpleir_runtime_symbol_requirements_table,
};
use crate::tir::simple_def_use::{
    SimpleIrReadField, visit_simple_ir_defined_names, visit_simple_ir_reads,
};
use serde_json::Value as JsonValue;
use std::collections::{BTreeMap, BTreeSet};

mod float_transport;
mod ndjson;
pub mod registry_catalog;

/// Check the same reader used by the decoder, including its buffered suffix.
pub fn ir_frame_at_eof(reader: &mut impl std::io::Read) -> std::io::Result<bool> {
    loop {
        match reader.read(&mut [0_u8; 1]) {
            Ok(count) => return Ok(count == 0),
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}

#[cfg(test)]
mod ndjson_tests;

#[derive(Debug, Default, Clone, Deserialize, serde::Serialize)]
#[serde(default)]
pub struct PgoProfileIR {
    pub version: Option<String>,
    pub hash: Option<String>,
    pub hot_functions: Vec<String>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct SimpleIR {
    pub functions: Vec<FunctionIR>,
    pub profile: Option<PgoProfileIR>,
}

/// The ordinal assigned by an admitted program's module registry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ModuleId(u32);

impl ModuleId {
    fn from_index(index: usize) -> Self {
        Self(u32::try_from(index).expect("validated module registry index"))
    }

    pub const fn index(self) -> usize {
        self.0 as usize
    }

    /// The word carried by an emitted module-slot binding.
    pub const fn slot_word(self) -> u64 {
        self.0 as u64
    }
}

/// One canonical registry row; its vector index is its dense ModuleId.
#[derive(Debug, Default, Clone, Deserialize, serde::Serialize)]
pub struct ModuleRegistryRowIR {
    pub name: String,
    pub init_symbol: Option<String>,
    /// The relocated body uses the linked extension ABI with spec and module operands.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub extension: bool,
    /// The word count of the module's static cell block when it is
    /// cell-eligible (call_anatomy.md 4.5a): its layout's length.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub static_cells: Option<u32>,
    /// `IdentityMask` words: the builtins the module's global loads always
    /// find. Read through `builtins()`.
    #[serde(default, skip_serializing_if = "no_builtins")]
    pub builtins: [u64; 4],
}

fn no_builtins(words: &[u64; 4]) -> bool {
    words.iter().all(|word| *word == 0)
}

impl ModuleRegistryRowIR {
    /// The builtins every global load of the module finds.
    pub fn builtins(&self) -> molt_python_identity::IdentityMask {
        molt_python_identity::Bits(self.builtins)
    }
}

/// Per-build module registry projection (import bedrock, design doc 69 §3).
///
/// Packed by the compiler's module registry owner and emitted by codegen
/// into the application object as the
/// exported `molt_module_registry_blob` data symbol.  The backend applies one
/// native function-address relocation per `relocs` entry, so it needs no
/// layout knowledge: `blob` already carries the serialized header/rows/names
/// with zeroed init-pointer slots.  The runtime-side reader is
/// `runtime/molt-runtime/src/builtins/module_table.rs`.
/// Both the packed rows and compiler descriptors come from the same catalogue.
#[derive(Debug, Default, Clone, Deserialize, serde::Serialize)]
pub struct ModuleRegistryIR {
    pub schema: u32,
    pub registry_digest: String,
    pub blob: Vec<u8>,
    /// `[byte_offset_into_blob, init_symbol]` function-address relocations.
    pub relocs: Vec<(u64, String)>,
    /// Every canonical module name in strict sorted order. The row index is
    /// its ModuleId, including aliases and rows without an initializer.
    pub rows: Vec<ModuleRegistryRowIR>,
    /// The release observers named by the functions compiled outside the
    /// application module (the shared stdlib partition). The backend records
    /// it once it holds the whole program, before the partition splits off
    /// (design 79, fact 1); `None`: not recorded, so code outside the module
    /// may name any observer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub partition_release_scan: Option<PartitionReleaseScan>,
}

/// The release-observer scan of the shared stdlib document and the
/// application rows it covers.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, serde::Serialize)]
pub struct PartitionReleaseScan {
    /// Quantifies over every body of the shared stdlib document, which is
    /// closed under static callees (`validate_shared_stdlib_partition`).
    pub observers: PartitionReleaseObservers,
    /// The application document's extern rows that declare a body of that
    /// document, as rows of the application table at the split.
    pub covered: crate::FunctionSet,
    /// The covered rows' ids and linker symbols at the split, so a reader
    /// whose table moved fails loud instead of trusting a stale id.
    digest: [u8; 32],
}

impl PartitionReleaseScan {
    pub fn new(
        observers: PartitionReleaseObservers,
        covered: crate::FunctionSet,
        application: &[FunctionIR],
    ) -> Self {
        let digest = Self::digest(&covered, |id| application[id.index()].name.as_str());
        Self {
            observers,
            covered,
            digest,
        }
    }

    /// Panics unless `table` holds each covered row where the split put it:
    /// a pass that reorders application rows would make the ids stale.
    pub fn verify(&self, table: &crate::FunctionTable) {
        assert_eq!(
            Self::digest(&self.covered, |id| table.symbol(id)),
            self.digest,
            "partition release scan: covered rows moved since the split"
        );
    }

    fn digest<'a>(
        covered: &crate::FunctionSet,
        symbol: impl Fn(crate::FunctionId) -> &'a str,
    ) -> [u8; 32] {
        let mut key = crate::content_digest::CompilationCacheKey::new(b"partition-release-scan-v1");
        for id in covered.iter() {
            key.field(b"id", &id.0.to_le_bytes());
            key.field(b"symbol", symbol(id).as_bytes());
        }
        key.finish_bytes()
    }
}

/// What the functions compiled outside the application module can observe of
/// object releases (design 79, fact 1).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, serde::Serialize)]
pub enum PartitionReleaseObservers {
    /// No partition function names a release observer.
    Unobserved,
    /// `function` names the observer entry `runtime`.
    Named {
        function: String,
        runtime: crate::runtime_fn_generated::RuntimeFn,
    },
}

/// The exported data symbol holding the registry blob, which the launch
/// passes to `molt_module_registry_install`.
pub const MODULE_REGISTRY_BLOB_SYMBOL: &str = "molt_module_registry_blob";

/// The application's ready block (bedrock §13 D2, IC2): one zeroed, writable,
/// 8-aligned word per registry row, emitted beside the registry blob and
/// passed with it to `molt_module_registry_install`. The runtime alone writes
/// it; compiled imports of Fixed rows read it.
pub const MODULE_READY_SYMBOL: &str = "molt_module_ready";

#[derive(Debug)]
pub enum ModuleRegistryValidationError {
    EmptyBlob,
    RelocationOverflow(u64),
    RelocationOutOfBounds {
        offset: u64,
        symbol: String,
        length: usize,
    },
    EmptyRelocationSymbol(u64),
    TooManyRows,
    RowNameOrder,
    EmptyInitializer,
    InvalidExtension(String),
    InvalidStaticCells(String),
    DispatchRootMismatch,
}

impl std::fmt::Display for ModuleRegistryValidationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::EmptyBlob => f.write_str("module_registry.blob is empty"),
            Self::RelocationOverflow(offset) => {
                write!(f, "module_registry reloc offset {offset} overflows")
            }
            Self::RelocationOutOfBounds {
                offset,
                symbol,
                length,
            } => write!(
                f,
                "module_registry reloc for '{symbol}' at offset {offset} exceeds blob length {length}"
            ),
            Self::EmptyRelocationSymbol(offset) => {
                write!(
                    f,
                    "module_registry reloc at offset {offset} has an empty symbol"
                )
            }
            Self::TooManyRows => {
                f.write_str("module_registry row count exceeds the u32 ModuleId domain")
            }
            Self::RowNameOrder => {
                f.write_str("module_registry rows require nonempty, strictly sorted names")
            }
            Self::EmptyInitializer => {
                f.write_str("module_registry rows contain an empty init symbol")
            }
            Self::InvalidExtension(name) => write!(
                f,
                "module_registry extension row {name} requires an extension body and no source cells"
            ),
            Self::InvalidStaticCells(name) => write!(
                f,
                "module_registry row {name} has static cells without a body or layout"
            ),
            Self::DispatchRootMismatch => {
                f.write_str("module_registry rows and relocations disagree on dispatch roots")
            }
        }
    }
}

impl ModuleRegistryIR {
    pub fn validate(&self) -> Result<(), ModuleRegistryValidationError> {
        use ModuleRegistryValidationError as Invalid;
        if self.blob.is_empty() {
            return Err(Invalid::EmptyBlob);
        }
        for (offset, symbol) in &self.relocs {
            let end = offset
                .checked_add(std::mem::size_of::<u64>() as u64)
                .ok_or(Invalid::RelocationOverflow(*offset))?;
            if end > self.blob.len() as u64 {
                return Err(Invalid::RelocationOutOfBounds {
                    offset: *offset,
                    symbol: symbol.clone(),
                    length: self.blob.len(),
                });
            }
            if symbol.is_empty() {
                return Err(Invalid::EmptyRelocationSymbol(*offset));
            }
        }
        if u32::try_from(self.rows.len()).is_err() {
            return Err(Invalid::TooManyRows);
        }
        let mut previous_name: Option<&str> = None;
        for row in &self.rows {
            if row.name.is_empty()
                || previous_name.is_some_and(|previous| previous >= row.name.as_str())
            {
                return Err(Invalid::RowNameOrder);
            }
            if row.init_symbol.as_deref().is_some_and(str::is_empty) {
                return Err(Invalid::EmptyInitializer);
            }
            if row.extension && (row.init_symbol.is_none() || row.static_cells.is_some()) {
                return Err(Invalid::InvalidExtension(row.name.clone()));
            }
            if row.static_cells == Some(0)
                || row.static_cells.is_some() && row.init_symbol.is_none()
            {
                return Err(Invalid::InvalidStaticCells(row.name.clone()));
            }
            previous_name = Some(&row.name);
        }
        // These are wire spellings at the registry boundary. Compare the two
        // canonicalized symbol streams before either supplies dispatch roots.
        let mut row_symbols: Vec<_> = self
            .init_rows()
            .map(|(_, symbol)| symbol.as_bytes())
            .collect();
        row_symbols.sort_unstable();
        row_symbols.dedup();
        let mut symbols: Vec<_> = self.relocation_roots().map(str::as_bytes).collect();
        symbols.sort_unstable();
        symbols.dedup();
        if row_symbols != symbols {
            return Err(Invalid::DispatchRootMismatch);
        }
        Ok(())
    }

    /// Bind a module name at the document boundary. Later consumers use the ID.
    pub fn module_id(&self, name: &str) -> Option<ModuleId> {
        self.rows
            .binary_search_by_key(&name, |row| row.name.as_str())
            .ok()
            .map(ModuleId::from_index)
    }

    pub fn row(&self, id: ModuleId) -> &ModuleRegistryRowIR {
        &self.rows[id.index()]
    }

    pub fn rows_with_ids(&self) -> impl Iterator<Item = (ModuleId, &ModuleRegistryRowIR)> {
        self.rows
            .iter()
            .enumerate()
            .map(|(index, row)| (ModuleId::from_index(index), row))
    }

    pub fn static_cells(&self, module: ModuleId) -> Option<u32> {
        self.row(module).static_cells
    }

    pub fn set_static_cell_count(&mut self, module: ModuleId, words: u32) {
        self.rows[module.index()].static_cells = Some(words);
    }

    /// Every cell-eligible module and its block's word count.
    pub fn static_cell_blocks(&self) -> impl Iterator<Item = (ModuleId, u32)> {
        self.rows_with_ids()
            .filter_map(|(id, row)| Some((id, row.static_cells?)))
    }

    /// Initializers reached by the installed registry's function-address relocations.
    /// Bind the registry's relocation symbols to the receiving document.
    pub fn initializer_roots(
        &self,
        mut bind: impl FnMut(&str) -> Option<crate::FunctionId>,
    ) -> crate::FunctionSet {
        self.relocation_roots().filter_map(&mut bind).collect()
    }

    pub fn relocation_roots(&self) -> impl Iterator<Item = &str> {
        self.relocs.iter().map(|(_, symbol)| symbol.as_str())
    }

    pub fn init_rows(&self) -> impl Iterator<Item = (ModuleId, &str)> {
        self.rows_with_ids()
            .filter_map(|(id, row)| Some((id, row.init_symbol.as_deref()?)))
    }

    fn from_json_value(value: &JsonValue, ctx: &str) -> Result<Self, String> {
        let obj = expect_object(value, ctx)?;
        let schema =
            optional_i64(obj, "schema", ctx)?.ok_or_else(|| format!("{ctx}.schema is required"))?;
        let schema = u32::try_from(schema).map_err(|_| format!("{ctx}.schema is out of range"))?;
        let registry_digest = optional_string(obj, "registry_digest", ctx)?
            .ok_or_else(|| format!("{ctx}.registry_digest is required"))?;
        let blob =
            optional_bytes(obj, "blob", ctx)?.ok_or_else(|| format!("{ctx}.blob is required"))?;
        let relocs_value = required_field(obj, "relocs", ctx)?;
        let reloc_values = relocs_value
            .as_array()
            .ok_or_else(|| format!("{ctx}.relocs must be an array"))?;
        let mut relocs = Vec::with_capacity(reloc_values.len());
        for (idx, entry) in reloc_values.iter().enumerate() {
            let pair = entry
                .as_array()
                .filter(|pair| pair.len() == 2)
                .ok_or_else(|| format!("{ctx}.relocs[{idx}] must be [offset, symbol]"))?;
            let offset = pair[0]
                .as_u64()
                .ok_or_else(|| format!("{ctx}.relocs[{idx}][0] must be an offset"))?;
            let symbol = pair[1]
                .as_str()
                .ok_or_else(|| format!("{ctx}.relocs[{idx}][1] must be a symbol"))?;
            relocs.push((offset, symbol.to_string()));
        }
        let rows = serde_json::from_value(required_field(obj, "rows", ctx)?.clone())
            .map_err(|error| format!("{ctx}.rows: {error}"))?;
        let registry = Self {
            schema,
            registry_digest,
            blob,
            relocs,
            rows,
            partition_release_scan: None,
        };
        Ok(registry)
    }
}

/// Full-program admission shared by transports and direct backend entrypoints.
/// Reusable object jobs import bindings and are admitted against the enclosing
/// program before partitioning; they do not carry another registry.
pub fn validate_module_slots(
    registry: Option<&ModuleRegistryIR>,
    functions: &[FunctionIR],
) -> Result<(), ir_schema::FunctionOpShapeDiagnostic> {
    validate_module_registry(registry)?;
    for function in functions {
        for (index, op) in function.ops.iter().enumerate() {
            if let Some(requirement) = ModuleSlotUse::of(index, op) {
                requirement.validate(registry, &function.name)?;
            }
        }
    }
    Ok(())
}

pub(crate) fn validate_module_registry(
    registry: Option<&ModuleRegistryIR>,
) -> Result<(), ir_schema::FunctionOpShapeDiagnostic> {
    if let Some(registry) = registry {
        registry
            .validate()
            .map_err(|reason| ir_schema::FunctionOpShapeDiagnostic {
                function: "<program>".into(),
                op_index: 0,
                shape: ir_schema::OpShapeDiagnostic {
                    family: "module_registry",
                    kind: "module_registry".into(),
                    violation: ir_schema::OpShapeViolation::InvalidModuleRegistry {
                        reason: reason.to_string(),
                    },
                },
            })?;
    }
    Ok(())
}

#[derive(Clone, Debug)]
pub(crate) struct ModuleSlotUse {
    index: usize,
    kind: crate::OpKind,
    cell: Option<(Option<String>, u32)>,
    slot: Option<Option<String>>,
}

impl ModuleSlotUse {
    pub(crate) fn of(index: usize, op: &OpIR) -> Option<Self> {
        let cell = match (op.kind, &op.cold().global_slot) {
            (crate::OpKind::StaticCellBase, _) => Some((op.s_value.clone(), 0)),
            (_, Some(slot)) if slot.cell => Some((Some(slot.module.clone()), slot.index)),
            _ => None,
        };
        let slot = (op.kind == crate::OpKind::ModuleSlot).then(|| op.s_value.clone());
        (cell.is_some() || slot.is_some()).then_some(Self {
            index,
            kind: op.kind,
            cell,
            slot,
        })
    }

    pub(crate) fn retained_bytes(&self) -> usize {
        self.cell
            .as_ref()
            .and_then(|(symbol, _)| symbol.as_ref())
            .map_or(0, String::capacity)
            + self
                .slot
                .as_ref()
                .and_then(Option::as_ref)
                .map_or(0, String::capacity)
    }

    pub(crate) fn validate(
        &self,
        registry: Option<&ModuleRegistryIR>,
        function: &str,
    ) -> Result<(), ir_schema::FunctionOpShapeDiagnostic> {
        // A static cell names a block the registry sizes (call_anatomy.md
        // 4.5a): its module is cell-eligible and the cell is in bounds.
        let unbound_cell = self.cell.as_ref().is_some_and(|(module, index)| {
            module.as_deref().is_none_or(|module| {
                registry
                    .and_then(|registry| {
                        registry
                            .module_id(module)
                            .and_then(|id| registry.static_cells(id))
                    })
                    .is_none_or(|count| {
                        *index >= count && self.kind != crate::OpKind::StaticCellBase
                    })
            })
        });
        let unbound_module = self.slot.as_ref().is_some_and(|slot| {
            slot.as_deref().is_none_or(|name| {
                registry.is_none_or(|registry| registry.module_id(name).is_none())
            })
        });
        if !unbound_cell && !unbound_module {
            return Ok(());
        }
        Err(ir_schema::FunctionOpShapeDiagnostic {
            function: function.to_owned(),
            op_index: self.index,
            shape: ir_schema::OpShapeDiagnostic {
                family: "module_registry",
                kind: self.kind.to_string(),
                violation: ir_schema::OpShapeViolation::UnboundModuleSlot,
            },
        })
    }
}

/// The full backend IR document: the function stream plus the per-build
/// sections that ride the same wire (module registry and dense code bindings).
/// `SimpleIR` stays the function-stream transport used by every pass; program
/// metadata is threaded explicitly to emission and root-selection consumers.
#[derive(Debug, Clone)]
pub struct BackendIrDocument {
    pub ir: SimpleIR,
    pub module_registry: Option<ModuleRegistryIR>,
    pub code_slots: crate::code_slots::CodeSlotBindings,
}

impl BackendIrDocument {
    /// Decode one content-addressed MessagePack lease that ships every body
    /// (`crate::addressed_program`), and require that the reader holds nothing
    /// after it. The backend daemon assembles partial leases itself.
    pub fn from_msgpack_reader(reader: &mut impl std::io::Read) -> Result<Self, String> {
        crate::addressed_program::AddressedProgram::from_msgpack_reader(reader)?
            .into_complete_document()
    }

    /// [`Self::from_msgpack_reader`] over a lease already in memory.
    pub fn from_msgpack_bytes(bytes: &[u8]) -> Result<Self, String> {
        crate::addressed_program::AddressedProgram::from_msgpack_bytes(bytes)?
            .into_complete_document()
    }

    pub fn from_json_str(input: &str) -> Result<Self, String> {
        let value: JsonValue =
            serde_json::from_str(input).map_err(|err| format!("invalid IR JSON: {err}"))?;
        Self::from_json_value(&value)
    }

    pub fn from_json_value(value: &JsonValue) -> Result<Self, String> {
        let ir = SimpleIR::from_json_value(value)?;
        let obj = expect_object(value, "ir")?;
        let code_slots: crate::code_slots::CodeSlotBindings = obj
            .get("code_slots")
            .map(|value| serde_json::from_value(value.clone()))
            .transpose()
            .map_err(|error| format!("ir.code_slots: {error}"))?
            .unwrap_or_default();
        code_slots
            .validate_functions(&ir.functions)
            .map_err(|error| error.to_string())?;
        if obj
            .get("module_catalog")
            .is_some_and(|value| !value.is_null())
        {
            return Err("logical module registry requires admission by the compiler".into());
        }
        let module_registry = match obj.get("module_registry") {
            None | Some(JsonValue::Null) => None,
            Some(registry_value) => Some(ModuleRegistryIR::from_json_value(
                registry_value,
                "ir.module_registry",
            )?),
        };
        validate_module_slots(module_registry.as_ref(), &ir.functions)
            .map_err(|error| error.to_string())?;
        Ok(Self {
            ir,
            module_registry,
            code_slots,
        })
    }

    pub fn from_ndjson_reader<R: std::io::BufRead>(reader: R) -> Result<Self, String> {
        Self::from_ndjson_reader_with_registry::<registry_catalog::NoRegistryPacker, R>(reader)
    }

    pub fn from_ndjson_reader_with_registry<P, R>(reader: R) -> Result<Self, String>
    where
        P: registry_catalog::RegistryCatalogPacker,
        R: std::io::BufRead,
    {
        let mut functions = Vec::new();
        let mut profile = None;
        let mut module_registry = None;
        let mut code_slots = crate::code_slots::CodeSlotBindings::default();
        ndjson::read_frame(reader, |value| {
            match value.get("kind").and_then(|v| v.as_str()) {
                Some("ir_stream_start") => {
                    if let Some(bindings) = value.get("code_slots") {
                        code_slots = serde_json::from_value(bindings.clone())
                            .map_err(|error| format!("stream.code_slots: {error}"))?;
                    }
                    if let Some(p) = value.get("profile")
                        && !p.is_null()
                    {
                        profile = Some(PgoProfileIR::from_json_value(p, "stream.profile")?);
                    }
                    let packed = value.get("module_registry").filter(|row| !row.is_null());
                    let catalog = value.get("module_catalog").filter(|row| !row.is_null());
                    let packed = packed
                        .map(|row| ModuleRegistryIR::from_json_value(row, "stream.module_registry"))
                        .transpose()?;
                    let catalog = catalog
                        .map(registry_catalog::ReadCatalog::<P>::deserialize)
                        .transpose()
                        .map_err(|error| format!("stream.module_catalog: {error}"))?;
                    module_registry = registry_catalog::admit_single_registry(packed, catalog)
                        .map_err(|error| error.to_string())?;
                }
                Some("function") => {
                    functions.push(FunctionIR::from_json_value(value, "stream.function")?);
                }
                _ => {} // Ignore unknown body kinds for forward compatibility.
            }
            Ok(())
        })?;
        let ir = SimpleIR::new_validated(functions, profile)?;
        code_slots
            .validate_functions(&ir.functions)
            .map_err(|error| error.to_string())?;
        validate_module_slots(module_registry.as_ref(), &ir.functions)
            .map_err(|error| error.to_string())?;
        Ok(Self {
            ir,
            module_registry,
            code_slots,
        })
    }
}

impl<'de> Deserialize<'de> for BackendIrDocument {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Self::deserialize_with_registry::<registry_catalog::NoRegistryPacker, D>(deserializer)
    }
}

impl BackendIrDocument {
    pub fn deserialize_with_registry<'de, P, D>(deserializer: D) -> Result<Self, D::Error>
    where
        P: registry_catalog::RegistryCatalogPacker,
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(bound = "P: registry_catalog::RegistryCatalogPacker")]
        struct BackendIrDocumentWire<P> {
            functions: Vec<FunctionIR>,
            #[serde(default)]
            profile: Option<PgoProfileIR>,
            #[serde(default)]
            module_registry: Option<ModuleRegistryIR>,
            #[serde(default)]
            module_catalog: Option<registry_catalog::ReadCatalog<P>>,
            #[serde(default)]
            code_slots: crate::code_slots::CodeSlotBindings,
        }

        let wire = BackendIrDocumentWire::<P>::deserialize(deserializer)?;
        let ir = SimpleIR::new_validated(wire.functions, wire.profile)
            .map_err(serde::de::Error::custom)?;
        wire.code_slots
            .validate_functions(&ir.functions)
            .map_err(serde::de::Error::custom)?;
        let module_registry =
            registry_catalog::admit_single_registry(wire.module_registry, wire.module_catalog)
                .map_err(serde::de::Error::custom)?;
        validate_module_slots(module_registry.as_ref(), &ir.functions)
            .map_err(serde::de::Error::custom)?;
        Ok(Self {
            ir,
            module_registry,
            code_slots: wire.code_slots,
        })
    }
}

#[derive(Debug, Default, Deserialize, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionContextPolicy {
    #[default]
    None,
    Local,
    Inherited,
}

/// Immutable callable result contract, independent of the surviving body and
/// the refined type of any returned Python value.
#[derive(Debug, Default, Deserialize, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FunctionReturnAbi {
    #[default]
    Void,
    Value,
}

impl FunctionReturnAbi {
    pub const fn returns_value(self) -> bool {
        matches!(self, Self::Value)
    }
}

/// Who holds the reference behind a callable's parameter, and behind a call
/// operand. Custody is declared, never inferred from names, hints or a lookup
/// of the callee.
#[derive(Debug, Default, Deserialize, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ParameterCustody {
    /// The holder keeps its reference and the callee borrows it (`+0`).
    #[default]
    Borrowed = 0,
    /// The reference moves. A parameter's belongs to its activation, which
    /// releases it at the binding's boundaries. An operand's belongs to its
    /// call instruction on both continuations, whether or not a callee runs.
    /// The invocation moves an adopted argument into a `Transferred`
    /// parameter, or releases it once a borrowing callee returns, and it
    /// releases an adopted callable, a bound method before its callee runs.
    Transferred = 1,
}

/// How much machine code a function's body is worth: one policy that every
/// backend reads, so no backend keeps a private notion of cold code.
///
/// A module-body chunk runs once, at import, and the frontend marks it cold
/// when it creates it. Its default is to optimize for size, and the native and
/// WASM representation plans keep every value in it boxed. The shared late TIR
/// stage can inline fast paths in its repeated natural-loop regions. The stdlib
/// startup closure is mostly such chunks (an LLVM wasm32 split app for a
/// 9-line program was 2.07 MB with them inline, 0.82 MB on the Cranelift-family
/// lanes that already skipped them). A megafunction split's chunks inherit
/// their owner's temperature.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CodeTemperature {
    /// Ordinary code: take every proven inline fast path.
    #[default]
    Hot,
    /// Run-once code: prefer compact runtime calls and size optimization.
    Cold,
}

/// How a body executes relative to Python's eval loop (HF-1035).
///
/// A body compiled from C-module glue (a Molt stdlib module standing in for a
/// module CPython implements in C, `molt._python_release_generated
/// .CPYTHON_C_MODULES`) is C-level code. A CPython C function has no
/// eval-breaker check inside it: its caller observes pending work after it
/// returns. So a native body gets no call-return polls; its caller's own
/// call-return poll observes the work. Loop backedges still poll, so a long
/// glue loop keeps servicing signals and the GIL hand-over.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ExecutionKind {
    /// Python code: CPython checks the eval breaker after calls.
    #[default]
    Python,
    /// C-module glue: no eval-breaker check at its call returns.
    Native,
}

impl ExecutionKind {
    pub const fn is_python(&self) -> bool {
        matches!(self, Self::Python)
    }

    /// Whether the body observes pending asynchronous work at call returns.
    pub const fn polls_call_returns(self) -> bool {
        matches!(self, Self::Python)
    }
}

impl CodeTemperature {
    pub const fn is_hot(&self) -> bool {
        matches!(self, Self::Hot)
    }

    /// Whether the body runs once (a module-body chunk or one of its pieces).
    pub const fn runs_once(self) -> bool {
        matches!(self, Self::Cold)
    }

    /// Whether lowering may expand an operation's value-level fast path
    /// (scalar arms, inline refcount transitions) instead of calling its
    /// runtime entry.
    pub const fn inline_fast_paths(self) -> bool {
        matches!(self, Self::Hot)
    }

    /// Whether code generation optimizes the body for size over speed.
    pub const fn optimize_for_size(self) -> bool {
        matches!(self, Self::Cold)
    }
}

#[derive(Debug, Default, Deserialize, Clone, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct FunctionIR {
    pub name: String,
    /// The Python module whose source owns this function, set by the frontend
    /// that produced it; `None` marks a program entry. Ownership is read here:
    /// a symbol is never parsed back into its module (`molt.compiled_symbols`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub module: Option<String>,
    /// Required on the wire; optimization must never re-infer this from ops.
    pub return_abi: FunctionReturnAbi,
    pub params: Vec<String>,
    pub ops: Vec<OpIR>,
    pub param_types: Option<Vec<String>>,
    /// Source file path for traceback formatting.
    #[serde(default)]
    pub source_file: Option<String>,
    /// When true, this function is a declaration with an empty `ops` body.
    /// Signature metadata remains on the function; declaration-capable backends
    /// resolve the symbol from a linked/imported provider.
    #[serde(default)]
    pub is_extern: bool,
    /// Target-neutral execution-context ABI policy.
    #[serde(default)]
    pub execution_context: ExecutionContextPolicy,
    /// Physical compiler partition. Inlining preserves this boundary even if
    /// optimization shrinks the body; symbol spelling carries no authority.
    #[serde(default)]
    pub codegen_partition: bool,
    /// Whether Python code can mutate this activation through an observed frame.
    /// On 3.13+ a PEP 667 writer can rebind locals (HF-901). Before 3.13
    /// clearing a suspended generator's frame closes its continuation (HF-905).
    /// An observable splice must keep the ordinary activation in either case.
    #[serde(default)]
    pub frame_locals_exposed: bool,
    /// Only resolved call sites enter this body: the frontend proved every
    /// entry (`PythonSourceDemands.resolved_initializers`), so no unseen
    /// caller runs it and whole-program facts need not join its generic body.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub entries_resolved: bool,
    /// How much machine code the body is worth (cold: runs once).
    #[serde(default, skip_serializing_if = "CodeTemperature::is_hot")]
    pub code_temperature: CodeTemperature,
    /// Python code or C-module glue (HF-1035).
    #[serde(default, skip_serializing_if = "ExecutionKind::is_python")]
    pub execution_kind: ExecutionKind,
    /// Reference custody of each entry parameter, aligned with `params`
    /// (design 20 §1.6). Empty means every parameter is borrowed. Otherwise it
    /// names every parameter and at least one `Transferred`: the activation
    /// owns that argument and releases it at its Python boundaries. Direct
    /// calls, inlining admission and every rebuild of this entry (extern
    /// declarations, megafunction stubs, native linkage rows) read this one
    /// fact.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parameter_custody: Vec<ParameterCustody>,
}

/// Digest of the complete versioned FunctionIR contract. A pure FunctionId
/// remap preserves it because references are encoded as resolved symbols.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FunctionIrContractDigest([u8; 32]);

impl FunctionIrContractDigest {
    pub fn of(function: &FunctionIR, table: &crate::FunctionTable) -> Result<Self, String> {
        crate::content_digest::stream_digest(|writer| {
            write_function_ir_contract(function, table, writer)
        })
        .map(Self)
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

/// A portable source contract plus its admitted function-reference sites.
/// An optional reference to a runtime symbol and a bound call to a document
/// row can have the same wire spelling, but their lowered bodies differ.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResolvedFunctionIrContract {
    portable: FunctionIrContractDigest,
    resolved_sites: Option<[u8; 32]>,
    builtin_loads: crate::addressed_program::BuiltinLoadProof,
}

impl ResolvedFunctionIrContract {
    pub fn of(function: &FunctionIR, table: &crate::FunctionTable) -> Result<Self, String> {
        use sha2::{Digest, Sha256};

        let mut resolved_sites = None;
        let portable = crate::content_digest::stream_digest(|writer| {
            write_function_ir_contract_with_sites(function, table, writer, |site| {
                resolved_sites
                    .get_or_insert_with(Sha256::new)
                    .update((site as u64).to_be_bytes());
            })
        })?;
        Ok(Self {
            portable: FunctionIrContractDigest(portable),
            resolved_sites: resolved_sites.map(|sites| sites.finalize().into()),
            builtin_loads: crate::addressed_program::BuiltinLoadProof::from_ops(&function.ops),
        })
    }

    pub fn portable(self) -> FunctionIrContractDigest {
        self.portable
    }

    pub fn add_to_key(self, key: &mut crate::content_digest::CompilationCacheKey) {
        key.precomputed_digest_field(b"function-ir-contract", self.portable.as_bytes());
        if let Some(sites) = self.resolved_sites {
            key.precomputed_digest_field(b"resolved-function-reference-sites", &sites);
        }
        self.builtin_loads.add_to_key(key);
    }
}

/// Stream the complete versioned FunctionIR contract into a cache digest or
/// artifact writer without materializing a duplicate O(IR) buffer.
///
/// A typed callee is written as the symbol its `table` row names, as the wire
/// spelled it (HF-847 slice 1, I5): the digest of a body does not depend on
/// the order of the document it sits in.
pub fn write_function_ir_contract(
    function: &FunctionIR,
    table: &crate::FunctionTable,
    writer: &mut dyn std::io::Write,
) -> Result<(), String> {
    write_function_ir_contract_with_sites(function, table, writer, |_| {})
}

fn write_function_ir_contract_with_sites(
    function: &FunctionIR,
    table: &crate::FunctionTable,
    writer: &mut dyn std::io::Write,
    resolved_site: impl FnMut(usize),
) -> Result<(), String> {
    const FUNCTION_IR_CONTRACT_VERSION: &[u8] = b"molt-function-ir-contract-v7\0";
    let function = symbolic_function_body(
        function,
        |id| (id.index() < table.len()).then(|| table.symbol(id)),
        resolved_site,
    )?;
    // MessagePack's f64 carrier is total and bit-preserving for every legal IR
    // value, including NaN payloads, infinities, and signed zero. JSON is not:
    // JSON cannot represent their complete bit patterns. Named struct
    // encoding retains automatic whole-FunctionIR field coverage.
    writer
        .write_all(FUNCTION_IR_CONTRACT_VERSION)
        .map_err(|error| format!("FunctionIR contract prefix write failed: {error}"))?;
    let mut serializer = rmp_serde::Serializer::new(writer).with_struct_map();
    serde::Serialize::serialize(function.as_ref(), &mut serializer)
        .map_err(|error| format!("FunctionIR contract serialization failed: {error}"))
}

/// Project document-local callees to the symbols carried by portable bodies.
/// A body that already uses symbols can be serialized directly.
pub(crate) fn symbolic_function_body<'body, 'symbols>(
    function: &'body FunctionIR,
    symbol_of: impl Fn(crate::FunctionId) -> Option<&'symbols str>,
    mut resolved_site: impl FnMut(usize),
) -> Result<std::borrow::Cow<'body, FunctionIR>, String> {
    use std::borrow::Cow;
    let Some(first) = function.ops.iter().position(|op| op.callee.is_some()) else {
        return Ok(Cow::Borrowed(function));
    };
    let mut symbolic = function.clone();
    for (site, op) in symbolic.ops.iter_mut().enumerate().skip(first) {
        if let Some(callee) = op.callee.take() {
            let symbol = symbol_of(callee).ok_or_else(|| {
                format!(
                    "function `{}` op#{site} has callee {} outside its document",
                    function.name, callee.0
                )
            })?;
            op.s_value = Some(symbol.to_owned());
            resolved_site(site);
        }
    }
    Ok(Cow::Owned(symbolic))
}

// `OpIR` and `OpCold` are generated from `runtime/molt-ir/op_fields.toml`
// (`tools/gen_op_fields.py`).
mod op_fields_generated;
pub use op_fields_generated::{OpCold, OpIR};

/// One module global slot: the owning module's registry name and the slot's
/// index in that module's layout. Module identity stays symbolic until final
/// emission, as `module_slot` does, so reusable objects carry no dense id.
/// `cell` names the storage: the k-th word of the module's static cell block
/// (a cell-eligible module, call_anatomy.md 4.5a) or slot k of its namespace
/// dictionary's slot table. On a static cell set, `init_once` certifies the
/// program's sole run-once publication. On a read, it marks a cell whose one
/// store, at initialization, dominates the read (HF-846): the cell is bound
/// and never written again, so the read is one load (`StaticCellLoad`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct GlobalSlotRef<N = String> {
    pub module: N,
    pub index: u32,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cell: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub init_once: bool,
}
impl<N> GlobalSlotRef<N> {
    pub fn map_module<M>(&self, map: impl FnOnce(&N) -> M) -> GlobalSlotRef<M> {
        GlobalSlotRef {
            module: map(&self.module),
            index: self.index,
            cell: self.cell,
            init_once: self.init_once,
        }
    }
}

/// Parse only at transport admission, preserving actionable retirement hints.
fn deserialize_wire_kind<'de, D: serde::Deserializer<'de>>(
    decoder: D,
) -> Result<crate::OpKind, D::Error> {
    struct KindVisitor;
    impl<'de> serde::de::Visitor<'de> for KindVisitor {
        type Value = crate::OpKind;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a registered SimpleIR operation kind")
        }
        fn visit_str<E: serde::de::Error>(self, input: &str) -> Result<Self::Value, E> {
            input.parse().map_err(|error: String| {
                let hint = match input {
                    "store_init" => "; retired compiler operation `store_init`; emit `store`; initialization requires typed-slot ownership facts",
                    "guarded_field_init" => "; retired compiler operation `guarded_field_init`; emit `guarded_field_set`; initialization cannot be asserted by wire spelling",
                    "object_new_bound_stack" => "; retired compiler operation `object_new_bound_stack`; frame placement requires an owner-lifetime proof",
                    "list_repeat_range" => "; retired compiler operation `list_repeat_range`; use canonical list construction",
                    _ => "",
                };
                E::custom(format!("unknown variant {input:?}: {error}{hint}"))
            })
        }
    }
    decoder.deserialize_str(KindVisitor)
}

impl OpIR {
    /// The serialized form of an exceptional TIR exit. At the wire boundary
    /// the physical operation is still a value-less ABI return.
    pub fn is_unwind_return(&self) -> bool {
        self.kind == crate::OpKind::RetVoid && self.unwind
    }

    pub fn new(kind: crate::OpKind) -> Self {
        let mut op = Self::with_defaults(kind);
        op.exception_edge = kind
            .is_exception_check()
            .then_some(crate::tir::op_kinds_generated::ExceptionEdgeKind::Origin);
        op
    }
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq, serde::Serialize)]
pub struct ExternFunctionSignature {
    pub arity: usize,
    pub has_closure: bool,
    pub returns_value: bool,
    pub execution_context: ExecutionContextPolicy,
}

impl FunctionIR {
    fn signature_metadata(&self) -> ExternFunctionSignature {
        ExternFunctionSignature {
            arity: self.params.len(),
            has_closure: self
                .params
                .first()
                .is_some_and(|param| param == crate::MOLT_CLOSURE_PARAM_NAME),
            returns_value: self.return_abi.returns_value(),
            execution_context: self.execution_context,
        }
    }

    /// Return the target-neutral call ABI for either a body owner or a
    /// canonical extern declaration. Backends freeze this projection before
    /// partitioning and must compare declarations against it at ingest.
    pub fn function_signature(&self) -> Result<ExternFunctionSignature, String> {
        if self.is_extern {
            self.extern_signature()
        } else {
            Ok(self.signature_metadata())
        }
    }

    pub fn extern_signature(&self) -> Result<ExternFunctionSignature, String> {
        if !self.is_extern {
            return Err(format!(
                "function `{}` is not an extern declaration",
                self.name
            ));
        }
        if !self.ops.is_empty() {
            return Err(format!(
                "extern function `{}` must have an empty body; return ABI belongs to function metadata",
                self.name
            ));
        }
        Ok(self.signature_metadata())
    }

    pub fn returns_value(&self) -> Result<bool, String> {
        if self.is_extern {
            return Ok(self.extern_signature()?.returns_value);
        }
        Ok(self.return_abi.returns_value())
    }

    pub fn externalize_with_signature(&mut self) -> Result<(), String> {
        self.function_signature()?;
        self.is_extern = true;
        self.ops.clear();
        Ok(())
    }

    pub fn extern_declaration(&self) -> Result<Self, String> {
        self.function_signature()?;
        let mut declaration = self.declaration();
        declaration.is_extern = true;
        Ok(declaration)
    }

    /// Copy the declaration without opening or copying any operations.
    pub(crate) fn declaration(&self) -> Self {
        Self {
            name: self.name.clone(),
            module: self.module.clone(),
            return_abi: self.return_abi,
            params: self.params.clone(),
            ops: Vec::new(),
            param_types: self.param_types.clone(),
            source_file: self.source_file.clone(),
            is_extern: self.is_extern,
            execution_context: self.execution_context,
            codegen_partition: self.codegen_partition,
            frame_locals_exposed: self.frame_locals_exposed,
            entries_resolved: self.entries_resolved,
            code_temperature: self.code_temperature,
            execution_kind: self.execution_kind,
            parameter_custody: self.parameter_custody.clone(),
        }
    }
}

/// Return the statically named user-function target whose ABI is declared by
/// another `FunctionIR`. Dynamic callable, method, FFI, and string-bearing
/// operations are deliberately excluded even when they participate in the
/// broader call graph.
/// A guarded call's target is a speculative code candidate: retaining its
/// declaration does not turn the supplied Python arguments into a raw ABI call.
#[inline]
pub fn extern_direct_callee(op: &OpIR) -> Option<crate::FunctionId> {
    matches!(
        op.kind,
        crate::OpKind::Call | crate::OpKind::CallInternal | crate::OpKind::CallGuarded
    )
    .then_some(op.callee)
    .flatten()
}

impl OpIR {
    pub fn function_reference_role(&self) -> crate::FunctionReferenceRole {
        self.kind
            .function_reference_role()
            .with_python_signature(|| self.cold().python_signature.is_some())
    }

    /// The linker symbol a function reference names (HF-847 slice 1, I7): its
    /// typed callee's row in `table`, else the runtime or external symbol an
    /// optional reference kept at decode (HF-821 B1). None for any other op.
    pub fn reference_symbol<'a>(&'a self, table: &'a crate::FunctionTable) -> Option<&'a str> {
        if self.function_reference_role() == crate::FunctionReferenceRole::None {
            return None;
        }
        match self.callee {
            Some(id) => Some(table.symbol(id)),
            None => self.s_value.as_deref().filter(|symbol| !symbol.is_empty()),
        }
    }

    /// Whether this reference names a function with a body in `table`'s
    /// document: the caller links it locally, not by import.
    pub fn references_body(&self, table: &crate::FunctionTable) -> bool {
        self.callee.is_some_and(|id| table.defines(id))
    }
}

/// The row a callee id names in its own document (I3).
fn function_row<'a>(
    functions: &'a [FunctionIR],
    callee: crate::FunctionId,
    caller: &str,
) -> Result<&'a FunctionIR, String> {
    functions.get(callee.index()).ok_or_else(|| {
        format!(
            "function `{caller}` names callee {} outside its document of {} functions",
            callee.0,
            functions.len()
        )
    })
}

/// The dispatch contract for a call that carries the captured callable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GuardedDispatch {
    /// Python binding can follow the captured object or admit the candidate.
    Speculative,
    /// The captured object proves the compiled declaration and its binding.
    Required,
}

impl GuardedDispatch {
    pub fn from_proof(proven: bool) -> Self {
        if proven {
            Self::Required
        } else {
            Self::Speculative
        }
    }
}

/// The operand layout at a call with a compiled declaration.
pub enum CompiledCallArguments {
    /// Python source arguments. A closure receives its implicit environment.
    Positional(usize),
    /// Final, physical parameters, including any lexical environment.
    Parameters(usize),
    /// Captured callable followed by Python arguments, before legalization.
    Captured(usize, GuardedDispatch),
    /// Captured callable followed by the complete argument list after legalization.
    Direct(usize),
}

impl CompiledCallArguments {
    /// Count machine parameters, or defer argument binding to Python for a
    /// speculative call. The captured callable is carried separately.
    pub fn parameter_count(self, has_closure: bool) -> Result<Option<usize>, &'static str> {
        let closure = usize::from(has_closure);
        let count = match self {
            Self::Positional(n) => n + closure,
            Self::Parameters(n) => n,
            Self::Captured(0, _) => return Err("has no callable operand"),
            Self::Captured(_, GuardedDispatch::Speculative) => return Ok(None),
            Self::Captured(n, GuardedDispatch::Required) => n - 1 + closure,
            Self::Direct(n) if n > closure => n - 1,
            Self::Direct(_) => {
                return Err("requires a callable operand and any closure environment");
            }
        };
        Ok(Some(count))
    }

    fn validate(
        self,
        signature: ExternFunctionSignature,
        caller: &str,
        target: &str,
        boundary: &str,
    ) -> Result<(), String> {
        let count = self.parameter_count(signature.has_closure).map_err(|reason| {
            format!("{boundary} call ABI mismatch: caller `{caller}` {reason} for declaration `{target}`")
        })?;
        if let Some(count) = count
            && count != signature.arity
        {
            return Err(format!(
                "{boundary} call ABI mismatch: caller `{caller}` supplies {count} parameter(s) to declaration `{target}`, which requires {}",
                signature.arity
            ));
        }
        Ok(())
    }
}

impl FunctionIR {
    pub fn validate_extern_call(
        &self,
        caller: &str,
        arguments: CompiledCallArguments,
        passes_execution_context: bool,
    ) -> Result<(), String> {
        let signature = self.extern_signature()?;
        let target = self.name.as_str();
        if signature.execution_context == ExecutionContextPolicy::Inherited
            && !passes_execution_context
        {
            return Err(format!(
                "extern call ABI mismatch: caller `{caller}` does not thread the inherited execution context required by declaration `{target}`"
            ));
        }
        if signature.execution_context != ExecutionContextPolicy::Inherited
            && passes_execution_context
        {
            return Err(format!(
                "extern call ABI mismatch: caller `{caller}` threads an execution context to non-inherited declaration `{target}`"
            ));
        }

        arguments.validate(signature, caller, target, "extern")
    }
}

pub fn validate_extern_call_abis(ir: &SimpleIR) -> Result<(), String> {
    validate_declared_function_names(&ir.functions)?;
    for caller in ir.functions.iter().filter(|function| !function.is_extern) {
        for (index, op) in caller.ops.iter().enumerate() {
            if let Some(site) = CrossFunctionUse::of(index, op) {
                site.validate_abi(&ir.functions, caller, op.callee)?;
            }
        }
    }
    Ok(())
}

pub(crate) fn validate_declared_function_names(functions: &[FunctionIR]) -> Result<(), String> {
    let mut names = BTreeSet::new();
    for function in functions {
        if !names.insert(function.name.as_str()) {
            return Err(format!(
                "duplicate FunctionIR name `{}` would merge definition and declaration ownership",
                function.name
            ));
        }
    }
    Ok(())
}

/// A function's entry custody names each parameter. The lexical closure
/// parameter is a transport that its callee never owns.
fn validate_parameter_custody(func: &FunctionIR) -> Result<(), String> {
    if func.parameter_custody.is_empty() {
        return Ok(());
    }
    ir_schema::validate_custody_projection(
        &func.parameter_custody,
        func.params.len(),
        &format!("function `{}` parameter_custody", func.name),
    )?;
    if func
        .params
        .iter()
        .zip(&func.parameter_custody)
        .any(|(param, &custody)| {
            custody == ParameterCustody::Transferred && param == crate::MOLT_CLOSURE_PARAM_NAME
        })
    {
        return Err(format!(
            "function `{}` cannot transfer its closure parameter",
            func.name
        ));
    }
    Ok(())
}

/// A raw direct call enters its target's machine entry, which owns exactly the
/// parameters its declaration transfers. Its operand custody therefore equals
/// the target's parameter custody position by position; the callee supplies a
/// leading closure parameter itself. A runtime entry in the boxed runtime ABI
/// never adopts. A proven guarded call enters the same machine entry with
/// the captured callable removed. A speculative call binds at runtime.
#[derive(Debug)]
pub(crate) struct CrossFunctionUse<'a> {
    index: usize,
    kind: crate::OpKind,
    passes_context: bool,
    arguments: usize,
    guarded: Option<GuardedDispatch>,
    custody: Option<std::borrow::Cow<'a, [ParameterCustody]>>,
    symbol: Option<std::borrow::Cow<'a, str>>,
}

impl<'a> CrossFunctionUse<'a> {
    pub(crate) fn of(index: usize, op: &'a OpIR) -> Option<Self> {
        let guarded = (op.kind == crate::OpKind::CallGuarded)
            .then(|| GuardedDispatch::from_proof(op.proven_target));
        if op.kind.function_reference_role() == crate::FunctionReferenceRole::None
            && op.callee.is_none()
            && !op.passes_execution_context
            && !Self::checks_custody(op.kind, guarded)
        {
            return None;
        }
        Some(Self {
            index,
            kind: op.kind,
            passes_context: op.passes_execution_context,
            arguments: op.args.as_ref().map_or(0, Vec::len),
            guarded,
            custody: op
                .cold()
                .argument_custody
                .as_deref()
                .map(std::borrow::Cow::Borrowed),
            symbol: op.s_value.as_deref().map(std::borrow::Cow::Borrowed),
        })
    }

    pub(crate) fn into_owned(self) -> CrossFunctionUse<'static> {
        CrossFunctionUse {
            custody: self
                .custody
                .map(|value| std::borrow::Cow::Owned(value.into_owned())),
            symbol: self
                .symbol
                .map(|value| std::borrow::Cow::Owned(value.into_owned())),
            ..self
        }
    }

    pub(crate) fn retained_bytes(&self) -> usize {
        self.custody
            .as_ref()
            .map_or(0, |items| std::mem::size_of_val(items.as_ref()))
            + self.symbol.as_ref().map_or(0, |symbol| symbol.len())
    }

    pub(crate) fn index(&self) -> usize {
        self.index
    }

    fn is_direct(&self) -> bool {
        matches!(
            self.kind,
            crate::OpKind::Call | crate::OpKind::CallInternal | crate::OpKind::CallGuarded
        )
    }

    fn checks_custody(kind: crate::OpKind, guarded: Option<GuardedDispatch>) -> bool {
        guarded == Some(GuardedDispatch::Required)
            || matches!(
                simpleir_call_target_role(kind),
                Some(
                    SimpleIrCallTargetRole::InternalRequired
                        | SimpleIrCallTargetRole::ExternalOrRuntime
                )
            )
    }

    pub(crate) fn validate_context(
        &self,
        functions: &[FunctionIR],
        caller: &FunctionIR,
        callee: Option<crate::FunctionId>,
    ) -> Result<(), String> {
        let target = callee
            .map(|id| function_row(functions, id, &caller.name))
            .transpose()?;
        let inherited =
            target.filter(|row| row.execution_context == ExecutionContextPolicy::Inherited);
        if self.passes_context {
            let Some(target) = target else {
                return Err(format!(
                    "execution-context call metadata in `{}` names no compiled function",
                    caller.name
                ));
            };
            if inherited.is_none() {
                return Err(format!(
                    "execution-context call metadata targets non-inherited function `{}`",
                    target.name
                ));
            }
        }
        if let Some(target) = inherited {
            if self.is_direct() && !self.passes_context {
                return Err(format!(
                    "inherited execution-context function `{}` requires direct threaded call metadata",
                    target.name
                ));
            }
            if self.kind.has_function_reference_s_value() {
                return Err(format!(
                    "inherited execution-context function `{}` cannot escape as an indirect callable",
                    target.name
                ));
            }
        }
        Ok(())
    }

    pub(crate) fn validate_abi(
        &self,
        functions: &[FunctionIR],
        caller: &FunctionIR,
        callee: Option<crate::FunctionId>,
    ) -> Result<(), String> {
        let Some(callee) = callee.filter(|_| self.is_direct() && !caller.is_extern) else {
            return Ok(());
        };
        let target = function_row(functions, callee, &caller.name)?;
        let arguments = self.guarded.map_or(
            CompiledCallArguments::Positional(self.arguments),
            |dispatch| CompiledCallArguments::Captured(self.arguments, dispatch),
        );
        if target.is_extern {
            target.validate_extern_call(&caller.name, arguments, self.passes_context)?;
        } else if self.guarded == Some(GuardedDispatch::Required) {
            arguments.validate(
                target.signature_metadata(),
                &caller.name,
                &target.name,
                "required compiled",
            )?;
        }
        Ok(())
    }

    /// Raw direct calls agree with the callee's ownership of each argument.
    /// A runtime entry borrows its words, and a speculative call binds at runtime.
    pub(crate) fn validate_custody(
        &self,
        functions: &[FunctionIR],
        caller: &FunctionIR,
        callee: Option<crate::FunctionId>,
    ) -> Result<(), String> {
        if caller.is_extern || !Self::checks_custody(self.kind, self.guarded) {
            return Ok(());
        }
        let index = self.index;
        let Some(callee) = callee else {
            if let Some(symbol) = self.symbol.as_deref()
                && self.custody.is_some()
                && crate::runtime_fn_generated::runtime_boxed_abi(symbol, self.arguments).is_some()
            {
                return Err(format!(
                    "function `{}` op#{index}: runtime entry `{symbol}` borrows its operands; argument_custody names a source call",
                    caller.name
                ));
            }
            return Ok(());
        };
        let target = function_row(functions, callee, &caller.name)?;
        let closure = usize::from(target.signature_metadata().has_closure);
        let first = usize::from(self.guarded == Some(GuardedDispatch::Required));
        for position in first..self.arguments {
            let operand = self
                .custody
                .as_deref()
                .and_then(|items| items.get(position))
                .copied()
                .unwrap_or_default();
            let parameter = target
                .parameter_custody
                .get(position - first + closure)
                .copied()
                .unwrap_or_default();
            if operand != parameter {
                return Err(format!(
                    "function `{}` op#{index}: operand {position} custody {operand:?} disagrees with parameter custody {parameter:?} of `{}`",
                    caller.name, target.name
                ));
            }
        }
        Ok(())
    }
}

/// An ordinary source call (CPython's CALL) adopts its callable, so the
/// invocation can release a temporary bound method before its callee runs. An
/// expanded call (CALL_FUNCTION_EX) keeps its callable through the invocation.
/// A builder call's form is its builder's `CallArgumentForm`, so its callable
/// custody must match the `callargs_new` that made the builder. A split chunk
/// that receives its builder through the split frame was checked before the
/// split.
fn validate_source_call_forms(func: &FunctionIR) -> Result<(), String> {
    use crate::tir::op_kinds_generated::{
        kind_consumed_operand_table, kind_source_call_callable_operand,
    };
    if !func.is_extern {
        let mut forms: BTreeMap<&str, Option<crate::CallArgumentForm>> = BTreeMap::new();
        for op in func
            .ops
            .iter()
            .filter(|op| op.kind == crate::OpKind::CallargsNew)
        {
            let Some(builder) = op.out.as_deref() else {
                continue;
            };
            let form = op
                .call_argument_form()
                .map_err(|error| format!("function `{}`: {error}", func.name))?;
            forms
                .entry(builder)
                .and_modify(|known| {
                    if *known != Some(form) {
                        *known = None;
                    }
                })
                .or_insert(Some(form));
        }
        for (op_index, op) in func.ops.iter().enumerate() {
            let (Some(custody), Some(callable)) = (
                op.cold().argument_custody.as_deref(),
                kind_source_call_callable_operand(op.kind),
            ) else {
                continue;
            };
            let Some(builder) = kind_consumed_operand_table(op.kind, custody.len()) else {
                continue;
            };
            let Some(&Some(form)) = op
                .args
                .as_ref()
                .and_then(|args| args.get(builder))
                .and_then(|name| forms.get(name.as_str()))
            else {
                continue;
            };
            let expected = match form {
                crate::CallArgumentForm::Stack => ParameterCustody::Transferred,
                crate::CallArgumentForm::Expanded => ParameterCustody::Borrowed,
            };
            if custody.get(callable) != Some(&expected) {
                return Err(format!(
                    "function `{}` op#{op_index} `{}`: {form:?} call form requires callable custody {expected:?}",
                    func.name, op.kind
                ));
            }
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OpSourceSite {
    /// Stable operation provenance transported across TIR round trips.
    pub source_op_idx: Option<i64>,
    pub source_line: Option<i64>,
    pub col_offset: Option<i64>,
    pub end_col_offset: Option<i64>,
}

impl OpSourceSite {
    pub fn from_op(op: &OpIR) -> Self {
        Self {
            source_op_idx: op.source_op_idx,
            source_line: op.source_line,
            col_offset: op.col_offset,
            end_col_offset: op.end_col_offset,
        }
    }

    pub fn apply_to_op(self, op: &mut OpIR) {
        op.source_op_idx = self.source_op_idx;
        op.source_line = self.source_line;
        op.col_offset = self.col_offset;
        op.end_col_offset = self.end_col_offset;
    }
}

impl OpIR {
    /// Requirements of executing this operation, excluding acquired-callable
    /// provenance. Direct runtime calls execute their symbol immediately;
    /// merely obtaining a callable must not require an already-active frame.
    fn execution_runtime_requirements(&self) -> Option<SimpleIrRuntimeRequirements> {
        let mut requirements = simpleir_runtime_requirements_table(self.kind)?;
        if self.async_work_poll {
            requirements =
                requirements.union(SimpleIrRuntimeRequirements::PENDING_CALL_EVAL_BREAKER);
        }
        if self.passes_execution_context {
            requirements = requirements.union(SimpleIrRuntimeRequirements::EXECUTION_FRAME);
        }
        if matches!(
            simpleir_call_target_role(self.kind),
            Some(
                SimpleIrCallTargetRole::ExternalOrRuntime
                    | SimpleIrCallTargetRole::InternalRequired
            )
        ) && let Some(symbol) = self.s_value.as_deref()
        {
            requirements = requirements.union(simpleir_runtime_symbol_requirements_table(symbol));
        }
        Some(requirements)
    }

    /// Whether executing this operation creates, consumes, or releases the
    /// execution frame. Lifecycle owners must validate creation separately
    /// from operations that need the frame to have already been entered.
    pub fn uses_execution_frame(&self) -> bool {
        self.execution_runtime_requirements()
            .is_some_and(|requirements| {
                requirements.contains(SimpleIrRuntimeRequirements::EXECUTION_FRAME)
            })
    }

    /// Compose generated execution semantics with canonical callable metadata.
    /// Target support is required at acquisition itself, without use-sensitive
    /// heap/CFG taint analysis. Returns None for an unclassified operation or
    /// invalid explicit requirement bits; admission must fail closed.
    pub fn runtime_requirements(&self) -> Option<SimpleIrRuntimeRequirements> {
        let mut requirements = self.execution_runtime_requirements()?;
        requirements = requirements.union(SimpleIrRuntimeRequirements::from_bits(
            self.runtime_requirement_bits,
        )?);
        for symbol in [
            self.cold()
                .runtime_symbol
                .map(crate::runtime_fn_generated::RuntimeFn::symbol),
            self.cold().builtin_name.as_deref(),
        ]
        .into_iter()
        .flatten()
        {
            requirements = requirements.union(simpleir_runtime_symbol_requirements_table(symbol));
        }
        if (self.kind == crate::OpKind::BuiltinFunc || self.kind.has_function_reference_s_value())
            && let Some(symbol) = self.s_value.as_deref()
        {
            requirements = requirements.union(simpleir_runtime_symbol_requirements_table(symbol));
        }
        Some(requirements)
    }

    pub fn source_site(&self) -> OpSourceSite {
        OpSourceSite::from_op(self)
    }

    pub fn inherit_source_site_from(&mut self, other: &OpIR) {
        other.source_site().apply_to_op(self);
    }

    /// Resolve durable source provenance, using the current stream position
    /// only when this operation has never crossed a TIR round trip.
    pub fn source_op_index_or(&self, current_index: usize) -> usize {
        self.source_op_idx.map_or(current_index, |value| {
            usize::try_from(value).unwrap_or_else(|_| {
                panic!("invalid negative source_op_idx {value} at op {current_index}")
            })
        })
    }
}

impl PgoProfileIR {
    fn from_json_value(value: &JsonValue, ctx: &str) -> Result<Self, String> {
        let obj = expect_object(value, ctx)?;
        Ok(Self {
            version: optional_string(obj, "version", ctx)?,
            hash: optional_string(obj, "hash", ctx)?,
            hot_functions: optional_string_list(obj, "hot_functions", ctx)?.unwrap_or_default(),
        })
    }
}

impl SimpleIR {
    pub fn from_json_str(input: &str) -> Result<Self, String> {
        let value: JsonValue =
            serde_json::from_str(input).map_err(|err| format!("invalid IR JSON: {err}"))?;
        Self::from_json_value(&value)
    }

    pub fn from_json_value(value: &JsonValue) -> Result<Self, String> {
        let obj = expect_object(value, "ir")?;
        let functions_value = required_field(obj, "functions", "ir")?;
        let function_values = functions_value
            .as_array()
            .ok_or_else(|| "ir.functions must be an array".to_string())?;
        let mut functions = Vec::with_capacity(function_values.len());
        for (idx, function_value) in function_values.iter().enumerate() {
            functions.push(FunctionIR::from_json_value(
                function_value,
                &format!("ir.functions[{idx}]"),
            )?);
        }
        let profile = match obj.get("profile") {
            None | Some(JsonValue::Null) => None,
            Some(profile_value) => {
                Some(PgoProfileIR::from_json_value(profile_value, "ir.profile")?)
            }
        };
        Self::new_validated(functions, profile)
    }

    pub fn from_ndjson_reader<R: std::io::BufRead>(reader: R) -> Result<Self, String> {
        let mut functions = Vec::new();
        let mut profile = None;
        ndjson::read_frame(reader, |value| {
            match value.get("kind").and_then(|v| v.as_str()) {
                Some("ir_stream_start") => {
                    if let Some(p) = value.get("profile")
                        && !p.is_null()
                    {
                        profile = Some(PgoProfileIR::from_json_value(p, "stream.profile")?);
                    }
                }
                Some("function") => {
                    functions.push(FunctionIR::from_json_value(value, "stream.function")?);
                }
                _ => {} // Ignore unknown body kinds for forward compatibility.
            }
            Ok(())
        })?;
        Self::new_validated(functions, profile)
    }

    fn new_validated(
        functions: Vec<FunctionIR>,
        profile: Option<PgoProfileIR>,
    ) -> Result<Self, String> {
        Self::new_validated_with(
            functions,
            profile,
            crate::function_table::resolve_function_references,
        )
    }

    fn new_validated_with(
        mut functions: Vec<FunctionIR>,
        profile: Option<PgoProfileIR>,
        resolve: impl FnOnce(
            &mut [FunctionIR],
        ) -> Result<(), crate::function_table::FunctionReferenceError>,
    ) -> Result<Self, String> {
        // As a function store admits each body before assembly: per-function
        // contracts read the wire form, then decode resolves callees, then
        // the program contract reads ids (HF-847 slice 1, D2).
        functions
            .iter()
            .try_for_each(validate_function_transport_contract)
            .map_err(|err| format!("invalid SimpleIR contract: {err}"))?;
        resolve(&mut functions).map_err(|err| format!("invalid SimpleIR contract: {err}"))?;
        let ir = Self { functions, profile };
        validate_program_transport_contract(&ir)
            .map_err(|err| format!("invalid SimpleIR contract: {err}"))?;
        Ok(ir)
    }

    /// Resolve wire symbols and publish dominated cell reads from the complete
    /// program. A document projected from it keeps these publication decisions.
    pub fn resolve_function_references(
        &mut self,
    ) -> Result<(), crate::function_table::FunctionReferenceError> {
        crate::function_table::resolve_function_references(&mut self.functions)
    }

    /// Decode the native producer's projected source document. Its positive
    /// cell publications came from the whole program; an unmarked read may
    /// have a conflicting writer outside this object.
    pub fn deserialize_projected<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Self, D::Error> {
        Self::deserialize_with(deserializer, |functions, profile| {
            Self::new_validated_with(functions, profile, |functions| {
                crate::function_table::resolve_function_references_in(
                    functions,
                    crate::function_table::OutsideSymbols::Reject,
                )
            })
        })
    }

    fn deserialize_with<'de, D: Deserializer<'de>>(
        deserializer: D,
        admit: impl FnOnce(Vec<FunctionIR>, Option<PgoProfileIR>) -> Result<Self, String>,
    ) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct SimpleIRWire {
            functions: Vec<FunctionIR>,
            #[serde(default)]
            profile: Option<PgoProfileIR>,
        }

        let wire = SimpleIRWire::deserialize(deserializer)?;
        admit(wire.functions, wire.profile).map_err(serde::de::Error::custom)
    }
}

impl<'de> Deserialize<'de> for SimpleIR {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        Self::deserialize_with(deserializer, Self::new_validated)
    }
}

impl FunctionIR {
    fn from_json_value(value: &JsonValue, ctx: &str) -> Result<Self, String> {
        let obj = expect_object(value, ctx)?;
        let ops_value = required_field(obj, "ops", ctx)?;
        let op_values = ops_value
            .as_array()
            .ok_or_else(|| format!("{ctx}.ops must be an array"))?;
        let mut ops = Vec::with_capacity(op_values.len());
        for (idx, op_value) in op_values.iter().enumerate() {
            ops.push(OpIR::from_json_value(
                op_value,
                &format!("{ctx}.ops[{idx}]"),
            )?);
        }
        Ok(Self {
            name: required_string(obj, "name", ctx)?,
            module: match obj.get("module") {
                None | Some(JsonValue::Null) => None,
                Some(JsonValue::String(module)) if !module.is_empty() => Some(module.clone()),
                Some(_) => return Err(format!("{ctx}.module must be a non-empty string")),
            },
            return_abi: match required_string(obj, "return_abi", ctx)?.as_str() {
                "void" => FunctionReturnAbi::Void,
                "value" => FunctionReturnAbi::Value,
                value => return Err(format!("{ctx}.return_abi has invalid ABI `{value}`")),
            },
            params: required_string_list(obj, "params", ctx)?,
            ops,
            param_types: optional_string_list(obj, "param_types", ctx)?,
            source_file: obj
                .get("source_file")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
            is_extern: optional_bool(obj, "is_extern", ctx)?.unwrap_or(false),
            codegen_partition: optional_bool(obj, "codegen_partition", ctx)?.unwrap_or(false),
            frame_locals_exposed: optional_bool(obj, "frame_locals_exposed", ctx)?.unwrap_or(false),
            entries_resolved: optional_bool(obj, "entries_resolved", ctx)?.unwrap_or(false),
            code_temperature: match obj.get("code_temperature") {
                None | Some(JsonValue::Null) => CodeTemperature::Hot,
                Some(value) => CodeTemperature::deserialize(value)
                    .map_err(|error| format!("{ctx}.code_temperature: {error}"))?,
            },
            execution_kind: match obj.get("execution_kind") {
                None | Some(JsonValue::Null) => ExecutionKind::Python,
                Some(value) => ExecutionKind::deserialize(value)
                    .map_err(|error| format!("{ctx}.execution_kind: {error}"))?,
            },
            parameter_custody: match obj.get("parameter_custody") {
                None | Some(JsonValue::Null) => Vec::new(),
                Some(custody) => Vec::<ParameterCustody>::deserialize(custody)
                    .map_err(|error| format!("{ctx}.parameter_custody: {error}"))?,
            },
            execution_context: obj
                .get("execution_context")
                .and_then(|value| value.as_str())
                .map(|value| match value {
                    "none" => Ok(ExecutionContextPolicy::None),
                    "local" => Ok(ExecutionContextPolicy::Local),
                    "inherited" => Ok(ExecutionContextPolicy::Inherited),
                    _ => Err(format!(
                        "{ctx}.execution_context has invalid policy `{value}`"
                    )),
                })
                .transpose()?
                .unwrap_or_default(),
        })
    }
}

impl OpIR {
    /// Whether this operation services the canonical asynchronous-work
    /// boundary, either through the established CheckException wire alias or
    /// through the role-preserving observer marker.
    pub fn is_async_work_poll(&self) -> bool {
        self.async_work_poll || self.kind.is_async_work_poll()
    }

    /// Whether lowering this operation reads the thread's pending-work word:
    /// a poll, or the `async_work_pending` test.
    pub fn reads_pending_work_word(&self) -> bool {
        self.is_async_work_poll() || self.kind == crate::OpKind::AsyncWorkPending
    }

    fn from_json_value(value: &JsonValue, ctx: &str) -> Result<Self, String> {
        // Borrow the JSON input; the same typed field authority decodes binary
        // transport without a lossy JSON intermediate or a mirrored wire struct.
        Self::deserialize(value).map_err(|error| format!("{ctx}: {error}"))
    }
}

fn is_defined_value_name(name: &str) -> bool {
    !name.is_empty() && name != "none"
}

fn allows_undefined_value(op: &OpIR, name: &str, field: SimpleIrReadField) -> bool {
    if !name.starts_with('v') {
        return false;
    }
    field == SimpleIrReadField::Arg(0)
        && matches!(op.kind, crate::OpKind::DictSet | crate::OpKind::Index)
}

pub fn validate_simple_ir(ir: &SimpleIR) -> Result<(), String> {
    validate_simple_ir_transport_contract(ir)?;
    for func in &ir.functions {
        let mut defined: BTreeSet<String> = func.params.iter().cloned().collect();
        for (op_index, op) in func.ops.iter().enumerate() {
            let mut undefined = None;
            visit_simple_ir_reads(op, |source| {
                let name = source.name;
                if undefined.is_none()
                    && is_defined_value_name(name)
                    && !defined.contains(name)
                    && !allows_undefined_value(op, name, source.field)
                {
                    undefined = Some(name.to_string());
                }
            });
            if let Some(name) = undefined {
                return Err(format!(
                    "function `{}` op#{op_index} `{}` uses undefined value `{name}`",
                    func.name, op.kind
                ));
            }
            visit_simple_ir_defined_names(op, |name| {
                if is_defined_value_name(name) {
                    defined.insert(name.to_string());
                }
            });
        }
    }
    Ok(())
}

/// Whole-program transport admission: each function's own contract, then the
/// facts that cross function boundaries.
fn validate_simple_ir_transport_contract(ir: &SimpleIR) -> Result<(), String> {
    ir.functions
        .iter()
        .try_for_each(validate_function_transport_contract)?;
    validate_program_transport_contract(ir)
}

/// The transport contract of one function, which reads no other function. A
/// content-addressed function store runs it once per body (HF-516); every
/// assembled program still runs [`validate_program_transport_contract`].
pub fn validate_function_transport_contract(func: &FunctionIR) -> Result<(), String> {
    validate_function_transport_execution(func).map(|_| ())
}

/// Validate a function and return its executable dominance when Local frame
/// validation computed it. Subsequent publication queries use the same body.
pub fn validate_function_transport_execution(
    func: &FunctionIR,
) -> Result<Option<crate::tir::dominators::SimpleExecutionDominance>, String> {
    let mut execution_points = None;
    ir_schema::validate_function_admission_op_shapes(func).map_err(|error| error.to_string())?;
    ir_schema::validate_function_param_types(
        &func.name,
        &func.params,
        func.param_types.as_deref(),
    )?;
    validate_parameter_custody(func)?;
    ir_schema::validate_state_dispatch(&func.ops)
        .map_err(|error| format!("function `{}`: {error}", func.name))?;
    // Externs retain signature and execution-context ABI metadata but no
    // executable body. Callers still obey the declared context policy.
    if func.is_extern {
        func.extern_signature()?;
    } else {
        if !func.return_abi.returns_value()
            && func.ops.iter().any(|op| {
                crate::tir::op_kinds_generated::simpleir_return_shape(op.kind)
                    == crate::tir::op_kinds_generated::SimpleIrReturnShape::Value
            })
        {
            return Err(format!(
                "function `{}` returns a value through a void return ABI",
                func.name
            ));
        }
        let frame_ops = func
            .ops
            .iter()
            .filter(|op| op.uses_execution_frame())
            .collect::<Vec<_>>();
        let trace_enters = frame_ops
            .iter()
            .filter(|op| op.kind == crate::OpKind::TraceEnterSlot)
            .count();
        match func.execution_context {
            ExecutionContextPolicy::Local if trace_enters != 1 => {
                return Err(format!(
                    "function `{}` with local execution context requires exactly one trace_enter_slot",
                    func.name
                ));
            }
            ExecutionContextPolicy::Inherited if trace_enters != 0 => {
                return Err(format!(
                    "function `{}` cannot both inherit and create an execution context",
                    func.name
                ));
            }
            ExecutionContextPolicy::None if trace_enters != 0 => {
                return Err(format!(
                    "function `{}` with trace_enter_slot must declare local execution context",
                    func.name
                ));
            }
            _ => {}
        }
        match func.execution_context {
            ExecutionContextPolicy::Local => {
                let enter_index = func
                    .ops
                    .iter()
                    .position(|op| op.kind == crate::OpKind::TraceEnterSlot)
                    .expect("Local trace-enter count was validated above");
                let cfg = CFG::build(&func.ops);
                let execution = cfg.execution_points(&func.ops);
                for (op_index, op) in func.ops.iter().enumerate() {
                    if op.uses_execution_frame()
                        && op.kind != crate::OpKind::TraceEnterSlot
                        && execution.operation_is_reachable(op_index)
                        && !execution.operation_dominates(enter_index, op_index)
                    {
                        let handler_label = func.ops[..=op_index]
                            .iter()
                            .rev()
                            .find(|candidate| candidate.kind == crate::OpKind::Label)
                            .and_then(|candidate| candidate.value);
                        let transfer_sources = handler_label.map_or_else(Vec::new, |label| {
                            func.ops
                                    .iter()
                                    .enumerate()
                                    .filter(|(_, candidate)| {
                                        candidate.value == Some(label)
                                    && crate::tir::dominators::is_simple_exception_transfer_kind(
                                        candidate.kind,
                                    )
                                    })
                                    .map(|(index, _)| {
                                        (index, execution.operation_immediate_dominator(index))
                                    })
                                    .collect::<Vec<_>>()
                        });
                        return Err(format!(
                            "function `{}` frame op#{op_index} `{}` is reachable before trace_enter_slot op#{enter_index}; target immediate dominator is {:?}, handler label is {:?}, transfer source dominators are {:?}",
                            func.name,
                            op.kind,
                            execution.operation_immediate_dominator(op_index),
                            handler_label,
                            transfer_sources,
                        ));
                    }
                    if op.kind == crate::OpKind::TraceExit
                        && func
                            .ops
                            .get(op_index + 1)
                            .is_none_or(|next| !next.kind.is_return_terminator())
                    {
                        return Err(format!(
                            "function `{}` has stray trace_exit at op#{op_index}; lifecycle exits must occur exactly once immediately before normal return terminators",
                            func.name
                        ));
                    }
                    if op.kind.is_return_terminator()
                        && execution.operation_is_reachable(op_index)
                        && execution.operation_dominates(enter_index, op_index)
                        && func
                            .ops
                            .get(op_index.wrapping_sub(1))
                            .is_none_or(|previous| previous.kind != crate::OpKind::TraceExit)
                    {
                        return Err(format!(
                            "function `{}` normal return op#{op_index} `{}` requires exactly one immediately preceding trace_exit",
                            func.name, op.kind
                        ));
                    }
                }
                execution_points = Some(execution);
            }
            ExecutionContextPolicy::Inherited => {
                if let Some(lifecycle) = frame_ops.iter().find(|op| {
                    matches!(
                        op.kind,
                        crate::OpKind::TraceEnterSlot | crate::OpKind::TraceExit
                    )
                }) {
                    return Err(format!(
                        "function `{}` with inherited execution context cannot own lifecycle op `{}`",
                        func.name, lifecycle.kind
                    ));
                }
            }
            ExecutionContextPolicy::None => {
                if let Some(frame_op) = frame_ops.first() {
                    if frame_op.passes_execution_context {
                        return Err(format!(
                            "function `{}` without an execution context cannot thread one to `{}`",
                            func.name,
                            frame_op
                                .s_value
                                .clone()
                                .or_else(|| frame_op.callee.map(|id| format!("function #{}", id.0)))
                                .unwrap_or_else(|| "<missing target>".into())
                        ));
                    }
                    return Err(format!(
                        "function `{}` without an execution context cannot contain generated frame op `{}`",
                        func.name, frame_op.kind
                    ));
                }
            }
        }
    }
    for (op_index, op) in func.ops.iter().enumerate() {
        ir_schema::validate_required_fields(op)
            .map_err(|error| format!("function `{}` op#{op_index}: {error}", func.name))?;
        if op.passes_execution_context {
            // A body is checked on admission (its wire symbol) and in its
            // program (its decoded callee).
            if op.s_value.is_none() && op.callee.is_none() {
                return Err("execution-context call metadata requires a direct target".into());
            }
            if op.kind != crate::OpKind::CallInternal {
                return Err(format!(
                    "execution-context call metadata requires call_internal, found `{}`",
                    op.kind
                ));
            }
        }
    }
    validate_source_call_forms(func)?;
    Ok(execution_points)
}

/// The transport facts that read more than one function: inherited execution
/// contexts, extern call ABIs and direct-call custody. Every assembled program
/// runs it, after each function passed [`validate_function_transport_contract`].
pub fn validate_program_transport_contract(ir: &SimpleIR) -> Result<(), String> {
    for (caller, op) in ir
        .functions
        .iter()
        .flat_map(|function| function.ops.iter().map(move |op| (function, op)))
    {
        if let Some(site) = CrossFunctionUse::of(0, op) {
            site.validate_context(&ir.functions, caller, op.callee)?;
        }
    }
    validate_extern_call_abis(ir)?;
    for caller in ir.functions.iter().filter(|function| !function.is_extern) {
        for (index, op) in caller.ops.iter().enumerate() {
            if let Some(site) = CrossFunctionUse::of(index, op) {
                site.validate_custody(&ir.functions, caller, op.callee)?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod code_temperature_tests {
    use super::CodeTemperature;

    #[test]
    fn cold_code_is_run_once_size_optimized_code_for_every_backend() {
        let cold = CodeTemperature::Cold;
        assert!(!cold.inline_fast_paths() && cold.optimize_for_size() && cold.runs_once());
        let hot = CodeTemperature::default();
        assert_eq!(hot, CodeTemperature::Hot);
        assert!(hot.inline_fast_paths() && !hot.optimize_for_size() && !hot.runs_once());
    }

    #[test]
    fn the_wire_names_cold_code_and_omits_the_hot_default() {
        let hot: super::FunctionIR = serde_json::from_value(serde_json::json!({
            "name": "work", "return_abi": "void", "params": [], "ops": [], "param_types": null
        }))
        .unwrap();
        assert_eq!(hot.code_temperature, CodeTemperature::Hot);
        assert!(
            serde_json::to_value(&hot)
                .unwrap()
                .get("code_temperature")
                .is_none()
        );
        let mut cold = hot.clone();
        cold.code_temperature = CodeTemperature::Cold;
        assert_eq!(
            serde_json::to_value(&cold).unwrap()["code_temperature"],
            "cold"
        );
        let table = crate::FunctionTable::default();
        assert_ne!(
            super::FunctionIrContractDigest::of(&hot, &table).unwrap(),
            super::FunctionIrContractDigest::of(&cold, &table).unwrap(),
            "temperature changes code generation, so it names a different contract"
        );
    }

    /// HF-1035: the wire names C-module glue and omits the Python default, and
    /// the kind is part of the compile contract (polls differ).
    #[test]
    fn the_wire_names_native_glue_and_omits_the_python_default() {
        let python: super::FunctionIR = serde_json::from_value(serde_json::json!({
            "name": "work", "return_abi": "void", "params": [], "ops": [], "param_types": null
        }))
        .unwrap();
        assert_eq!(python.execution_kind, super::ExecutionKind::Python);
        assert!(
            serde_json::to_value(&python)
                .unwrap()
                .get("execution_kind")
                .is_none()
        );
        let native: super::FunctionIR = serde_json::from_value(serde_json::json!({
            "name": "work", "return_abi": "void", "params": [], "ops": [], "param_types": null,
            "execution_kind": "native"
        }))
        .unwrap();
        assert_eq!(native.execution_kind, super::ExecutionKind::Native);
        assert!(!native.execution_kind.polls_call_returns());
        let table = crate::FunctionTable::default();
        assert_ne!(
            super::FunctionIrContractDigest::of(&python, &table).unwrap(),
            super::FunctionIrContractDigest::of(&native, &table).unwrap(),
        );
    }
}

#[cfg(test)]
mod json_parse_tests {
    use super::{BackendIrDocument, FunctionIR, OpIR, SimpleIR, write_function_ir_contract};

    #[test]
    fn return_abi_is_required_and_survives_empty_bodies_and_extern_projection() {
        let missing = serde_json::json!({"name": "missing_abi", "params": [], "ops": []});
        assert!(serde_json::from_value::<FunctionIR>(missing.clone()).is_err());
        assert!(FunctionIR::from_json_value(&missing, "function").is_err());
        let missing_msgpack = rmp_serde::to_vec_named(&missing).unwrap();
        assert!(rmp_serde::from_slice::<FunctionIR>(&missing_msgpack).is_err());

        for kind in [crate::OpKind::RetVoid, crate::OpKind::Unreachable] {
            let function = FunctionIR {
                name: "value_without_payload".into(),
                return_abi: super::FunctionReturnAbi::Value,
                ops: vec![OpIR {
                    kind,
                    ..crate::OpIR::new(kind)
                }],
                ..FunctionIR::default()
            };
            let signature = function.function_signature().unwrap();
            assert!(signature.returns_value);
            for restored in [
                serde_json::from_slice::<FunctionIR>(&serde_json::to_vec(&function).unwrap())
                    .unwrap(),
                rmp_serde::from_slice::<FunctionIR>(&rmp_serde::to_vec_named(&function).unwrap())
                    .unwrap(),
            ] {
                assert_eq!(restored.function_signature().unwrap(), signature);
                let declaration = restored.extern_declaration().unwrap();
                assert!(declaration.ops.is_empty());
                assert_eq!(declaration.extern_signature().unwrap(), signature);
            }
            let mut void = function.clone();
            void.return_abi = super::FunctionReturnAbi::Void;
            assert_ne!(contract_bytes(&function), contract_bytes(&void));
        }
    }

    #[test]
    fn explicit_void_abi_rejects_value_payloads() {
        let function = FunctionIR {
            name: "bad_void".into(),
            return_abi: super::FunctionReturnAbi::Void,
            params: vec!["value".into()],
            ops: vec![OpIR {
                kind: crate::OpKind::Ret,
                args: Some(vec!["value".into()]),
                ..crate::OpIR::new(crate::OpKind::Ret)
            }],
            ..FunctionIR::default()
        };
        let error = super::validate_simple_ir(&SimpleIR {
            functions: vec![function],
            profile: None,
        })
        .unwrap_err();
        assert!(error.contains("value through a void return ABI"), "{error}");
    }

    fn contract_bytes(function: &FunctionIR) -> Vec<u8> {
        let mut bytes = Vec::new();
        write_function_ir_contract(function, &crate::FunctionTable::default(), &mut bytes)
            .expect("Vec-backed test writer cannot fail");
        bytes
    }

    #[test]
    fn function_ir_contract_transport_is_total_bit_exact_and_deterministic() {
        let function_with_float = |value: f64| FunctionIR {
            module: None,
            return_abi: crate::FunctionReturnAbi::Void,
            name: "float_contract".to_string(),
            params: vec!["x".to_string()],
            ops: vec![
                OpIR {
                    kind: crate::OpKind::ConstFloat,
                    bytes: Some(vec![0, 1, 127, 128, 255]),
                    out: Some("value".to_string()),
                    ..crate::OpIR::new(crate::OpKind::ConstFloat)
                }
                .with_cold(|cold| {
                    cold.f_value = Some(value);
                }),
            ],
            param_types: Some(vec!["float".to_string()]),
            source_file: Some("float_contract.py".to_string()),
            is_extern: false,
            codegen_partition: false,
            frame_locals_exposed: false,
            entries_resolved: false,
            code_temperature: Default::default(),
            execution_kind: Default::default(),
            parameter_custody: Vec::new(),
            execution_context: super::ExecutionContextPolicy::None,
        };
        let cases = [
            f64::from_bits(0x7ff8_0000_0000_0001),
            f64::from_bits(0xfff8_0000_0000_0042),
            f64::from_bits(0x7ff0_0000_0000_0001),
            f64::from_bits(0xfff0_0000_0000_0042),
            f64::INFINITY,
            f64::NEG_INFINITY,
            -0.0,
            0.0,
            f64::from_bits(1),
            f64::from_bits(0x8000_0000_0000_0001),
            f64::MIN_POSITIVE,
            f64::MAX,
            0.9999999999999999,
        ];
        let encoded = cases
            .into_iter()
            .map(|value| {
                let function = function_with_float(value);
                let first = contract_bytes(&function);
                assert_eq!(first, contract_bytes(&function));
                let payload = first
                    .strip_prefix(b"molt-function-ir-contract-v7\0")
                    .expect("versioned contract");
                let decoded: FunctionIR = rmp_serde::from_slice(payload).expect("decode contract");
                assert_eq!(
                    decoded.ops[0].cold().f_value.unwrap().to_bits(),
                    value.to_bits()
                );
                assert_eq!(contract_bytes(&decoded), first);

                let ir = SimpleIR {
                    functions: vec![function],
                    profile: None,
                };
                let wire =
                    crate::addressed_program::encode_complete_lease(&super::BackendIrDocument {
                        ir,
                        module_registry: None,
                        code_slots: Default::default(),
                    })
                    .expect("encode backend lease");
                let document = super::BackendIrDocument::from_msgpack_reader(&mut wire.as_slice())
                    .expect("real binary document boundary");
                assert_eq!(
                    document.ir.functions[0].ops[0]
                        .cold()
                        .f_value
                        .unwrap()
                        .to_bits(),
                    value.to_bits()
                );
                first
            })
            .collect::<Vec<_>>();
        for left in 0..encoded.len() {
            for right in left + 1..encoded.len() {
                assert_ne!(
                    encoded[left], encoded[right],
                    "the contract must preserve every distinct f64 bit pattern"
                );
            }
        }

        let with_bytes = function_with_float(1.0);
        let mut different_bytes = with_bytes.clone();
        different_bytes.ops[0].bytes = Some(vec![0, 1, 127, 128, 254]);
        assert_ne!(
            contract_bytes(&with_bytes),
            contract_bytes(&different_bytes)
        );

        let mut absent = with_bytes.clone();
        absent.ops[0].type_hint = None;
        let mut present = absent.clone();
        present.ops[0].type_hint = Some(String::new());
        assert_ne!(
            contract_bytes(&absent),
            contract_bytes(&present),
            "absent optional metadata and a present default-like value are distinct contracts"
        );
    }

    #[test]
    fn simple_ir_from_json_str_applies_optional_defaults() {
        let ir = SimpleIR::from_json_str(
            r#"{
                "functions": [
                    {"return_abi": "void",
                        "name": "__main__",
                        "params": [],
                        "ops": [{"kind": "ret_void"}]
                    }
                ]
            }"#,
        )
        .expect("ir parse");

        assert_eq!(ir.functions.len(), 1);
        assert!(ir.profile.is_none());
        assert!(ir.functions[0].param_types.is_none());
        assert!(ir.functions[0].ops[0].args.is_none());
    }

    #[test]
    fn simple_ir_from_json_str_rejects_retired_scalar_hints() {
        // fast_int / fast_float were frontend transport hints that no backend
        // read; scalar facts live on typed SSA values. A producer that still
        // emits them fails closed instead of being silently ignored.
        for field in ["fast_int", "fast_float"] {
            let document = format!(
                r#"{{"functions": [{{"return_abi": "void", "name": "__main__",
                    "params": [], "ops": [{{"kind": "ret_void", "{field}": true}}]}}]}}"#
            );
            let error =
                SimpleIR::from_json_str(&document).expect_err("retired scalar hint must not parse");
            assert!(error.to_string().contains(field), "{field}: {error}");
        }
    }

    #[test]
    fn program_slot_bindings_survive_transport_without_changing_reusable_functions() {
        let parse = |document: &serde_json::Value| {
            let json = document.to_string();
            let binary = rmp_serde::to_vec_named(document).unwrap();
            let mut stream = serde_json::json!({
                "kind": "ir_stream_start", "code_slots": document["code_slots"],
                "module_registry": document["module_registry"]
            })
            .to_string();
            for function in document["functions"].as_array().unwrap() {
                let mut function = function.clone();
                function["kind"] = serde_json::json!("function");
                stream.push('\n');
                stream.push_str(&function.to_string());
            }
            stream.push_str("\n{\"kind\":\"ir_stream_end\"}\n");
            [
                BackendIrDocument::from_json_str(&json),
                serde_json::from_str::<BackendIrDocument>(&json).map_err(|e| e.to_string()),
                rmp_serde::from_slice::<BackendIrDocument>(&binary).map_err(|e| e.to_string()),
                BackendIrDocument::from_ndjson_reader(stream.as_bytes()),
            ]
        };
        let mut document = serde_json::json!({
            "code_slots": {"f": 1, "unused": 0},
            "functions": [
                {
                    "return_abi": "void", "name": "molt_main", "params": ["code", "globals"],
                    "ops": [
                        {"kind": "code_slots_init", "value": 2},
                        {"kind": "code_slot_set", "s_value": "f", "args": ["code", "globals"]},
                        {"kind": "module_slot", "s_value": "pkg", "out": "v0"},
                        {"kind": "ret_void"}
                    ]
                },
                {
                    "return_abi": "void", "name": "f", "params": [], "execution_context": "local",
                    "ops": [
                        {"kind": "trace_enter_slot", "s_value": "f"},
                        {"kind": "trace_exit"},
                        {"kind": "ret_void"}
                    ]
                }
            ]
        });
        let mut function_bytes = None;
        for f_slot in [1, 0] {
            document["code_slots"] = serde_json::json!({"f": f_slot, "unused": 1 - f_slot});
            // These transport fixtures exercise the typed projection boundary.
            // Blob serialization coherence is owned by Python ModuleRegistry.
            let names = if f_slot == 1 {
                ["a", "pkg"]
            } else {
                ["pkg", "z"]
            };
            document["module_registry"] = serde_json::json!({
                "schema": 2, "registry_digest": "fixture", "blob": [0],
                "relocs": [], "init_symbols": [],
                "rows": names.map(|name| serde_json::json!({"name": name, "init_symbol": null}))
            });
            for parsed in parse(&document) {
                let parsed = parsed.expect("every document transport preserves program bindings");
                assert_eq!(parsed.code_slots.resolve("f"), Ok(f_slot));
                assert_eq!(parsed.code_slots.len(), 2);
                assert_eq!(
                    parsed
                        .module_registry
                        .as_ref()
                        .unwrap()
                        .module_id("pkg")
                        .map(crate::ModuleId::slot_word),
                    Some(f_slot)
                );
                assert_eq!(parsed.ir.functions[0].ops[1].s_value.as_deref(), Some("f"));
                assert!(parsed.ir.functions[0].ops[1].value.is_none());
                assert_eq!(parsed.ir.functions[1].ops[0].s_value.as_deref(), Some("f"));
                assert!(parsed.ir.functions[1].ops[0].value.is_none());
                let bytes = serde_json::to_vec(&parsed.ir).unwrap();
                if let Some(expected) = &function_bytes {
                    assert_eq!(
                        &bytes, expected,
                        "dense rebinding must not rewrite function bodies"
                    );
                } else {
                    function_bytes = Some(bytes);
                }
            }
        }
        for (function, op, field, payload, expected) in [
            (
                0,
                0,
                "value",
                serde_json::json!(1),
                "program binding count 2",
            ),
            (
                0,
                1,
                "s_value",
                serde_json::json!("absent"),
                "without a program binding",
            ),
            (
                1,
                0,
                "s_value",
                serde_json::json!("absent"),
                "without a program binding",
            ),
            (0, 1, "value", serde_json::json!(0), "forbids numeric"),
            // A frame entry's value is its frame shape, never an identity.
            (1, 0, "value", serde_json::json!(-1), "nonnegative integer"),
            (0, 2, "value", serde_json::json!(0), "forbids numeric"),
            (
                0,
                2,
                "s_value",
                serde_json::json!("absent"),
                "without a program registry binding",
            ),
            (
                0,
                2,
                "s_value",
                serde_json::json!(""),
                "nonempty canonical module name",
            ),
            (
                0,
                2,
                "out",
                serde_json::Value::Null,
                "requires a nonempty result",
            ),
        ] {
            let mut malformed = document.clone();
            malformed["functions"][function]["ops"][op][field] = payload;
            for parsed in parse(&malformed) {
                let error = parsed.expect_err("malformed slot bindings must fail before batching");
                assert!(error.contains(expected), "{error}");
            }
        }
        for registry in [
            serde_json::Value::Null,
            serde_json::json!({
                "schema": 2, "registry_digest": "fixture", "blob": [0],
                "relocs": [], "init_symbols": [], "rows": []
            }),
        ] {
            let mut malformed = document.clone();
            malformed["module_registry"] = registry;
            for parsed in parse(&malformed) {
                assert!(
                    parsed
                        .unwrap_err()
                        .contains("without a program registry binding")
                );
            }
        }
        for rows in [
            serde_json::json!([{"name": "pkg"}, {"name": "pkg"}]),
            serde_json::json!([{"name": "z"}, {"name": "pkg"}]),
            serde_json::json!([{"name": ""}]),
            serde_json::json!([{"name": "pkg", "init_symbol": ""}]),
            serde_json::json!([{"name": "pkg", "init_symbol": "missing_dispatch_root"}]),
        ] {
            let mut malformed = document.clone();
            malformed["module_registry"]["rows"] = rows;
            for parsed in parse(&malformed) {
                assert!(
                    parsed.is_err(),
                    "malformed row projection must fail admission"
                );
            }
        }
        let mut empty = document.clone();
        empty["module_registry"]["rows"] = serde_json::json!([]);
        empty["functions"] = serde_json::json!([]);
        for parsed in parse(&empty) {
            let registry = parsed.unwrap().module_registry.unwrap();
            assert_eq!(registry.rows_with_ids().count(), 0);
            assert_eq!(registry.init_rows().count(), 0);
        }
    }

    #[test]
    fn simple_ir_rejects_unregistered_op_kinds_on_every_transport() {
        for kind in [
            "CONST_MISSING",
            "const_missing",
            "future_unregistered_op",
            "",
        ] {
            for out in [None, Some("unused_result")] {
                let function = serde_json::json!({
                    "name": "unreachable_function",
                    "params": [],
                    "return_abi": "void",
                    "ops": [{"kind": "ret_void"}, {"kind": kind, "out": out}]
                });
                let document = serde_json::json!({"functions": [function.clone()]});
                let json = document.to_string();
                let binary = rmp_serde::to_vec_named(&document).unwrap();
                let mut streamed = function;
                streamed["kind"] = serde_json::json!("function");
                let ndjson = format!(
                    "{{\"kind\":\"ir_stream_start\"}}\n{streamed}\n{{\"kind\":\"ir_stream_end\"}}\n"
                );
                let errors = [
                    SimpleIR::from_json_str(&json).unwrap_err(),
                    serde_json::from_str::<SimpleIR>(&json)
                        .unwrap_err()
                        .to_string(),
                    rmp_serde::from_slice::<SimpleIR>(&binary)
                        .unwrap_err()
                        .to_string(),
                    SimpleIR::from_ndjson_reader(ndjson.as_bytes()).unwrap_err(),
                    BackendIrDocument::from_json_str(&json).unwrap_err(),
                    serde_json::from_str::<BackendIrDocument>(&json)
                        .unwrap_err()
                        .to_string(),
                    rmp_serde::from_slice::<BackendIrDocument>(&binary)
                        .unwrap_err()
                        .to_string(),
                    BackendIrDocument::from_ndjson_reader(ndjson.as_bytes()).unwrap_err(),
                ];
                for error in errors {
                    assert!(error.contains("unknown variant"), "{error}");
                    assert!(error.contains(kind), "{error}");
                }
            }
        }
    }

    #[test]
    fn closed_wire_kind_domain_rejects_unknown_spelling() {
        let error =
            serde_json::from_str::<OpIR>(r#"{"kind":"future_unregistered_op"}"#).unwrap_err();
        assert!(error.to_string().contains("future_unregistered_op"));
        assert_eq!(std::mem::size_of::<crate::OpKind>(), 2);
        for kind in crate::OpKind::ALL {
            assert_eq!(
                serde_json::from_str::<crate::OpKind>(&serde_json::to_string(kind).unwrap())
                    .unwrap(),
                *kind
            );
            let binary = rmp_serde::to_vec(kind).unwrap();
            assert_eq!(
                rmp_serde::from_slice::<String>(&binary).unwrap(),
                kind.as_str()
            );
            assert_eq!(
                rmp_serde::from_slice::<crate::OpKind>(&binary).unwrap(),
                *kind
            );
        }
        for index in [0u16, 2, 535] {
            // Enum declaration order is not a wire identity, even in formats
            // whose generic serde enum visitor accepts numeric variant indices.
            let binary = rmp_serde::to_vec(&index).unwrap();
            assert!(rmp_serde::from_slice::<crate::OpKind>(&binary).is_err());
            assert!(serde_json::from_str::<crate::OpKind>(&index.to_string()).is_err());
        }
    }

    #[test]
    fn op_ir_serde_json_roundtrip_uses_canonical_field_parser() {
        let op = OpIR {
            kind: crate::OpKind::Nop,
            exception_edge: None,
            unwind: false,
            value: Some(7),
            s_value: Some("symbol".to_string()),
            bytes: Some(vec![0, 127, 255]),
            var: Some("source".to_string()),
            args: Some(vec!["left".to_string(), "right".to_string()]),
            out: Some("result".to_string()),
            arena_eligible: Some(false),
            defines_del: Some(true),
            bound_local: Some(false),
            frame_slot_release: Some(true),
            stable_instance_class: false,
            runtime_requirement_bits: 3,
            passes_execution_context: true,
            proven_target: true,
            direct_shape: true,
            callee: Some(crate::FunctionId(3)),
            runtime: None,
            async_work_poll: true,
            type_hint: Some("int".to_string()),
            source_op_idx: Some(12),
            col_offset: Some(13),
            end_col_offset: Some(14),
            source_line: Some(15),
            bce_safe: Some(true),
            cold: None,
        }
        .with_cold(|cold| {
            cold.exception_source = None;
            cold.frame_location = None;
            cold.f_value = Some(1.25);
            cold.await_slot = Some(16);
            cold.task_kind = Some("coroutine".to_string());
            cold.task_closure_size = Some(48);
            cold.task_vararg_slot = Some(0);
            cold.state_targets = Some(vec![(0, 17), (3, 23)]);
            cold.container_type = Some("list".to_string());
            cold.native_callable_export = Some("export".to_string());
            cold.native_callable_binding =
                Some(crate::tir::op_routing::NativeCallableBinding::ModuleAttr);
            cold.native_callable_symbol = Some("symbol".to_string());
            cold.native_callable_abi =
                Some(crate::native_callable_abi::NativeCallableAbi::ObjectCallV1);
            cold.builtin_name = Some("len".to_string());
            cold.runtime_symbol = Some(crate::runtime_fn_generated::RuntimeFn::Len);
            cold.class_definition = Some("class:module:Owner".to_string());
            cold.exact_field_slots = None;
            cold.runtime_candidate = None;
            cold.exact_method = None;
            cold.python_signature = None;
            cold.keyword_names = None;
            cold.release_plan = Some(2);
            cold.argument_custody = Some(vec![
                super::ParameterCustody::Borrowed,
                super::ParameterCustody::Transferred,
            ]);
            cold.global_slot = Some(super::GlobalSlotRef {
                module: "demo".to_string(),
                index: 4,
                cell: false,
                init_once: false,
            });
            cold.method_site = Some(crate::tir::op_routing::MethodSiteId::from_index(6));
        });

        let encoded = serde_json::to_value(&op).expect("serialize OpIR transport");
        let decoded: OpIR =
            serde_json::from_value(encoded).expect("canonical parser accepts every OpIR field");
        assert_eq!(decoded, op);
        let encoded = rmp_serde::to_vec_named(&op).expect("serialize typed binary transport");
        let decoded: OpIR = rmp_serde::from_slice(&encoded).expect("decode every binary field");
        assert_eq!(decoded, op);
    }

    #[test]
    fn op_ir_rejects_unknown_fields_in_json_and_binary_documents() {
        for (kind, field, value) in [
            (
                crate::OpKind::GetAttrGenericPtr,
                "ic_index",
                serde_json::json!(7),
            ),
            (
                crate::OpKind::ModuleCacheGet,
                "effect_proof",
                serde_json::json!("static_module_class_binding"),
            ),
            (
                crate::OpKind::GetAttrGenericPtr,
                "metadata",
                serde_json::json!({"ic_index": 7}),
            ),
            (
                crate::OpKind::GetAttrGenericPtr,
                "ic_indxe",
                serde_json::json!(7),
            ),
        ] {
            let mut op = serde_json::json!({"kind": kind});
            op[field] = value;
            let expected = format!("unknown field `{field}`");
            let direct = serde_json::from_value::<OpIR>(op.clone()).unwrap_err();
            assert!(direct.to_string().contains(&expected));
            let document = serde_json::json!({"functions": [{"return_abi": "void",
                "name": "wire", "params": [], "ops": [op]
            }]});
            let manual = super::BackendIrDocument::from_json_value(&document).unwrap_err();
            assert!(manual.contains(&expected), "{manual}");
            let typed =
                serde_json::from_value::<super::BackendIrDocument>(document.clone()).unwrap_err();
            assert!(typed.to_string().contains(&expected));
            let binary = rmp_serde::to_vec_named(&document).unwrap();
            let binary = rmp_serde::from_slice::<super::BackendIrDocument>(&binary).unwrap_err();
            assert!(binary.to_string().contains(&expected));
        }
    }

    #[test]
    fn simple_ir_parses_typed_callable_task_constructor_facts() {
        let ir = SimpleIR::from_json_str(
            r#"{"functions":[{"return_abi": "value", "name":"f","params":[],"ops":[{"kind":"func_new","s_value":"worker_poll","value":0,"out":"callable","task_kind":"async_generator","task_closure_size":48},{"kind":"ret","args":["callable"]}]},{"return_abi": "void", "name":"worker_poll","params":[],"ops":[{"kind":"ret_void"}]}]}"#,
        )
        .expect("typed callable task metadata must parse");
        let constructor = &ir.functions[0].ops[0];
        assert_eq!(
            constructor.cold().task_kind.as_deref(),
            Some("async_generator")
        );
        assert_eq!(constructor.cold().task_closure_size, Some(48));
    }

    #[test]
    fn task_vararg_slot_is_the_last_parameter_of_an_unbound_task() {
        for (kind, arity, extra, valid) in [
            ("generator", 2, "", true),
            ("generator", 1, "", false),
            ("coroutine", 2, "", true),
            ("async_generator", 2, "", true),
            ("generator", 2, r#","direct_shape":true"#, false),
        ] {
            let source = format!(
                r#"{{"functions":[{{"return_abi":"void","name":"f","params":[],"ops":[{{"kind":"func_new","s_value":"poll","value":{arity},"out":"f","task_kind":"{kind}","task_closure_size":64,"task_vararg_slot":1{extra}}},{{"kind":"ret_void"}}]}},{{"return_abi":"void","name":"poll","params":[],"ops":[{{"kind":"ret_void"}}]}}]}}"#
            );
            let result = SimpleIR::from_json_str(&source);
            if valid {
                assert_eq!(
                    result.unwrap().functions[0].ops[0].cold().task_vararg_slot,
                    Some(1)
                );
            } else {
                assert!(result.unwrap_err().contains("invalid task vararg slot"));
            }
        }
    }

    #[test]
    fn simple_ir_rejects_partial_unknown_or_negative_callable_task_facts() {
        for fields in [
            r#""task_kind":"generator""#,
            r#""task_closure_size":48"#,
            r#""task_kind":"future","task_closure_size":48"#,
            r#""task_kind":"coroutine","task_closure_size":-1"#,
        ] {
            let source = format!(
                r#"{{"functions":[{{"return_abi": "void", "name":"f","params":[],"ops":[{{"kind":"func_new","s_value":"worker_poll","value":0,{fields}}},{{"kind":"ret_void"}}]}},{{"return_abi": "void", "name":"worker_poll","params":[],"ops":[{{"kind":"ret_void"}}]}}]}}"#
            );
            let error = SimpleIR::from_json_str(&source)
                .expect_err("malformed callable task metadata must be rejected");
            assert!(
                error.contains("task_kind") || error.contains("task_closure_size"),
                "unexpected diagnostic: {error}"
            );
        }
    }

    #[test]
    fn simple_ir_rejects_retired_field_initialization_spellings() {
        for (kind, replacement) in [
            ("store_init", "store"),
            ("guarded_field_init", "guarded_field_set"),
        ] {
            let source = format!(
                r#"{{"functions":[{{"return_abi": "void", "name":"f","params":[],"ops":[{{"kind":"{kind}"}},{{"kind":"ret_void"}}]}}]}}"#
            );
            let error = SimpleIR::from_json_str(&source)
                .expect_err("retired field initialization spelling must fail closed");
            assert!(
                error.contains("unknown variant") && error.contains(kind),
                "{error}"
            );
            assert!(error.contains(&format!("emit `{replacement}`")));
        }
    }

    #[test]
    fn simple_ir_async_work_marker_is_typed_and_observer_scoped() {
        let ir = SimpleIR::from_json_str(
            r#"{"functions":[{"return_abi": "void", "name":"f","params":[],"ops":[{"kind":"exception_finally_pending_observer","async_work_poll":true,"out":"pending"},{"kind":"ret_void"}]}]}"#,
        )
        .expect("finally observer may carry the async-work marker");
        let observer = &ir.functions[0].ops[0];
        assert!(observer.async_work_poll);
        assert!(observer.is_async_work_poll());
        assert_eq!(
            observer.kind,
            crate::OpKind::ExceptionFinallyPendingObserver
        );

        let error = SimpleIR::from_json_str(
            r#"{"functions":[{"return_abi": "void", "name":"f","params":[],"ops":[{"kind":"const_none","async_work_poll":true,"out":"value"},{"kind":"ret_void"}]}]}"#,
        )
        .expect_err("unrelated operations must reject the async-work marker");
        assert!(error.contains("op `const_none` cannot carry async_work_poll"));
    }

    #[test]
    fn execution_context_validation_uses_typed_call_roles_not_string_collisions() {
        let ir = SimpleIR::from_json_str(
            r#"{
                "functions": [
                    {"return_abi": "void",
                        "name": "module_chunk",
                        "params": [],
                        "execution_context": "inherited",
                        "ops": [{"kind": "ret_void"}]
                    },
                    {"return_abi": "void",
                        "name": "caller",
                        "params": ["module_chunk"],
                        "execution_context": "inherited",
                        "ops": [
                            {"kind": "const_str", "s_value": "module_chunk", "out": "same_text"},
                            {"kind": "call_internal", "s_value": "module_chunk", "passes_execution_context": true},
                            {"kind": "ret_void"}
                        ]
                    }
                ]
            }"#,
        )
        .expect("non-call strings and SSA names must not be mistaken for function references");

        assert_eq!(ir.functions.len(), 2);
        assert!(ir.functions[1].ops[1].passes_execution_context);
    }

    #[test]
    fn extern_execution_context_policy_is_abi_metadata_not_body_ownership() {
        let external_local = FunctionIR {
            module: None,
            return_abi: crate::FunctionReturnAbi::Void,
            name: "molt_init_sys".to_string(),
            params: Vec::new(),
            ops: Vec::new(),
            param_types: None,
            source_file: Some("sys.py".to_string()),
            is_extern: true,
            codegen_partition: false,
            frame_locals_exposed: false,
            entries_resolved: false,
            code_temperature: Default::default(),
            execution_kind: Default::default(),
            parameter_custody: Vec::new(),
            execution_context: super::ExecutionContextPolicy::Local,
        };
        let inherited_declaration = FunctionIR {
            module: None,
            return_abi: crate::FunctionReturnAbi::Void,
            name: "sys__molt_module_chunk_1".to_string(),
            params: Vec::new(),
            ops: Vec::new(),
            param_types: Some(Vec::new()),
            source_file: Some("sys.py".to_string()),
            is_extern: true,
            codegen_partition: false,
            frame_locals_exposed: false,
            entries_resolved: false,
            code_temperature: Default::default(),
            execution_kind: Default::default(),
            parameter_custody: Vec::new(),
            execution_context: super::ExecutionContextPolicy::Inherited,
        };
        let local_caller = FunctionIR {
            module: None,
            return_abi: crate::FunctionReturnAbi::Void,
            name: "molt_init_app".to_string(),
            params: Vec::new(),
            ops: vec![
                OpIR {
                    kind: crate::OpKind::TraceEnterSlot,
                    s_value: Some("molt_init_app".into()),
                    ..crate::OpIR::new(crate::OpKind::TraceEnterSlot)
                },
                OpIR {
                    kind: crate::OpKind::CallInternal,
                    s_value: Some(inherited_declaration.name.clone()),
                    passes_execution_context: true,
                    ..crate::OpIR::new(crate::OpKind::CallInternal)
                },
                OpIR {
                    kind: crate::OpKind::TraceExit,
                    ..crate::OpIR::new(crate::OpKind::TraceExit)
                },
                OpIR {
                    kind: crate::OpKind::RetVoid,
                    ..crate::OpIR::new(crate::OpKind::RetVoid)
                },
            ],
            param_types: None,
            source_file: Some("app.py".to_string()),
            is_extern: false,
            codegen_partition: false,
            frame_locals_exposed: false,
            entries_resolved: false,
            code_temperature: Default::default(),
            execution_kind: Default::default(),
            parameter_custody: Vec::new(),
            execution_context: super::ExecutionContextPolicy::Local,
        };
        let ir = SimpleIR {
            functions: vec![external_local.clone(), inherited_declaration, local_caller],
            profile: None,
        };
        let encoded = serde_json::to_vec(&ir).expect("serialize internal extern declarations");
        let mut decoded: SimpleIR = serde_json::from_slice(&encoded)
            .expect("extern declarations preserve ABI policy without owning lifecycle ops");
        assert_eq!(decoded.functions.len(), 3);
        assert_eq!(
            decoded.functions[0]
                .extern_signature()
                .expect("canonical local extern signature"),
            super::ExternFunctionSignature {
                arity: 0,
                has_closure: false,
                returns_value: false,
                execution_context: super::ExecutionContextPolicy::Local,
            }
        );

        let mut value_declaration = FunctionIR {
            module: None,
            return_abi: crate::FunctionReturnAbi::Value,
            name: "value_external".to_string(),
            params: vec!["arg".to_string()],
            ops: vec![
                OpIR {
                    kind: crate::OpKind::ConstNone,
                    out: Some("scratch".to_string()),
                    ..crate::OpIR::new(crate::OpKind::ConstNone)
                },
                OpIR {
                    kind: crate::OpKind::Missing,
                    out: Some("value".to_string()),
                    ..crate::OpIR::new(crate::OpKind::Missing)
                },
                OpIR {
                    kind: crate::OpKind::Ret,
                    args: Some(vec!["value".to_string()]),
                    ..crate::OpIR::new(crate::OpKind::Ret)
                },
            ],
            param_types: Some(vec!["i64".to_string()]),
            source_file: None,
            is_extern: false,
            codegen_partition: false,
            frame_locals_exposed: false,
            entries_resolved: false,
            code_temperature: Default::default(),
            execution_kind: Default::default(),
            parameter_custody: Vec::new(),
            execution_context: super::ExecutionContextPolicy::None,
        };
        value_declaration
            .externalize_with_signature()
            .expect("externalize value-returning body");
        assert!(value_declaration.ops.is_empty());
        assert_eq!(
            value_declaration
                .extern_signature()
                .expect("canonical value extern signature"),
            super::ExternFunctionSignature {
                arity: 1,
                has_closure: false,
                returns_value: true,
                execution_context: super::ExecutionContextPolicy::None,
            }
        );
        let canonical_ops = value_declaration.ops.clone();
        value_declaration
            .externalize_with_signature()
            .expect("externalization is idempotent for canonical declarations");
        assert_eq!(value_declaration.ops, canonical_ops);

        decoded.functions[2].ops[1].passes_execution_context = false;
        let encoded = serde_json::to_vec(&decoded).expect("serialize unthreaded extern call");
        let error = serde_json::from_slice::<SimpleIR>(&encoded)
            .expect_err("inherited extern declarations still require caller threading metadata");
        assert!(
            error
                .to_string()
                .contains("requires direct threaded call metadata")
        );

        let mut noncanonical_declaration = external_local.clone();
        noncanonical_declaration.ops.insert(
            0,
            OpIR {
                kind: crate::OpKind::TraceEnterSlot,
                s_value: Some(external_local.name.clone()),
                ..crate::OpIR::new(crate::OpKind::TraceEnterSlot)
            },
        );
        let encoded = serde_json::to_vec(&SimpleIR {
            functions: vec![noncanonical_declaration],
            profile: None,
        })
        .expect("serialize noncanonical extern declaration");
        let error = serde_json::from_slice::<SimpleIR>(&encoded)
            .expect_err("extern declarations cannot smuggle executable lifecycle bodies");
        assert!(error.to_string().contains("must have an empty body"));

        let duplicate_extern_error = super::validate_extern_call_abis(&SimpleIR {
            functions: vec![external_local.clone(), external_local.clone()],
            profile: None,
        })
        .expect_err("duplicate extern declarations must fail before backend emission");
        assert!(duplicate_extern_error.contains("duplicate FunctionIR name"));

        let duplicate_definition_error = super::validate_extern_call_abis(&SimpleIR {
            functions: vec![
                external_local.clone(),
                FunctionIR {
                    return_abi: crate::FunctionReturnAbi::Void,
                    name: external_local.name.clone(),
                    ops: vec![OpIR {
                        kind: crate::OpKind::RetVoid,
                        ..crate::OpIR::new(crate::OpKind::RetVoid)
                    }],
                    ..FunctionIR::default()
                },
            ],
            profile: None,
        })
        .expect_err("extern and body ownership cannot share one function name");
        assert!(duplicate_definition_error.contains("duplicate FunctionIR name"));

        let mut invalid_body = external_local;
        invalid_body.is_extern = false;
        let encoded = serde_json::to_vec(&SimpleIR {
            functions: vec![invalid_body],
            profile: None,
        })
        .expect("serialize invalid local body");
        let error = serde_json::from_slice::<SimpleIR>(&encoded)
            .expect_err("a body-owning Local function still requires lifecycle ownership");
        assert!(error.to_string().contains("exactly one trace_enter_slot"));
    }

    fn extern_call_contract_ir(
        kind: crate::OpKind,
        has_closure: bool,
        supplied: usize,
    ) -> SimpleIR {
        let mut params: Vec<String> = (0..3).map(|index| format!("param{index}")).collect();
        if has_closure {
            params.insert(0, crate::MOLT_CLOSURE_PARAM_NAME.to_string());
        }
        let declaration = FunctionIR {
            return_abi: crate::FunctionReturnAbi::Value,
            name: "defaulted_function".to_string(),
            params,
            ops: vec![OpIR {
                kind: crate::OpKind::Ret,
                args: Some(vec!["param0".to_string()]),
                ..crate::OpIR::new(crate::OpKind::Ret)
            }],
            ..FunctionIR::default()
        }
        .extern_declaration()
        .expect("canonical external signature");
        let mut args: Vec<String> = (0..supplied).map(|index| format!("arg{index}")).collect();
        if kind == crate::OpKind::CallGuarded {
            args.insert(0, "callable".to_string());
        }
        let mut ir = SimpleIR {
            functions: vec![
                FunctionIR {
                    return_abi: crate::FunctionReturnAbi::Value,
                    name: "caller".to_string(),
                    params: args.clone(),
                    ops: vec![
                        OpIR {
                            kind,
                            args: Some(args),
                            s_value: Some(declaration.name.clone()),
                            out: Some("result".to_string()),
                            ..crate::OpIR::new(kind)
                        },
                        OpIR {
                            kind: crate::OpKind::Ret,
                            args: Some(vec!["result".to_string()]),
                            ..crate::OpIR::new(crate::OpKind::Ret)
                        },
                    ],
                    ..FunctionIR::default()
                },
                declaration,
            ],
            profile: None,
        };
        ir.resolve_function_references()
            .expect("the fixture names its declaration");
        ir
    }

    #[test]
    fn guarded_extern_calls_preserve_supplied_python_arguments_across_transport() {
        for has_closure in [false, true] {
            for supplied in [0, 1, 2, 3, 4, 5] {
                let ir = extern_call_contract_ir(crate::OpKind::CallGuarded, has_closure, supplied);
                let call = &ir.functions[0].ops[0];
                assert_eq!(
                    super::extern_direct_callee(call),
                    Some(crate::FunctionId(1)),
                    "batch partitioning must retain guarded candidate declarations"
                );
                super::validate_extern_call_abis(&ir)
                    .expect("guarded argument binding is independent of raw declaration arity");
                let encoded = serde_json::to_vec(&ir).expect("serialize guarded extern call");
                let decoded: SimpleIR = serde_json::from_slice(&encoded)
                    .expect("extern transport must admit guarded defaults and argument errors");
                assert_eq!(decoded.functions[0].ops[0].args, call.args);
                assert_eq!(
                    decoded.functions[1].extern_signature().unwrap().arity,
                    3 + usize::from(has_closure),
                    "binding must not rewrite the callee's raw ABI"
                );
            }
        }
    }

    #[test]
    fn proven_guarded_calls_require_the_exact_compiled_arguments_at_admission() {
        for extern_target in [false, true] {
            for has_closure in [false, true] {
                let mut ir = extern_call_contract_ir(crate::OpKind::CallGuarded, has_closure, 3);
                ir.functions[0].ops[0].proven_target = true;
                ir.functions[1].is_extern = extern_target;
                super::validate_extern_call_abis(&ir).expect("exact physical binding");
                ir.functions[0].ops[0].args.as_mut().unwrap().pop();
                let message = super::validate_extern_call_abis(&ir)
                    .expect_err("a proven call cannot defer missing arguments to Python");
                assert!(message.contains(&format!(
                    "supplies {} parameter(s)",
                    2 + usize::from(has_closure)
                )));
            }
        }
    }

    #[test]
    fn raw_extern_calls_still_require_exact_abi_including_closure() {
        for kind in [crate::OpKind::Call, crate::OpKind::CallInternal] {
            for has_closure in [false, true] {
                for supplied in [0, 1, 2, 3, 4, 5] {
                    let ir = extern_call_contract_ir(kind, has_closure, supplied);
                    let result = super::validate_extern_call_abis(&ir);
                    let encoded = serde_json::to_vec(&ir).expect("serialize raw extern call");
                    let transported = serde_json::from_slice::<SimpleIR>(&encoded);
                    if supplied == 3 {
                        result.expect("exact raw ABI remains valid");
                        transported.expect("exact raw ABI survives transport");
                    } else {
                        assert!(result.unwrap_err().contains("supplies"));
                        assert!(transported.unwrap_err().to_string().contains("supplies"));
                    }
                }
            }
        }
    }

    #[test]
    fn guarded_extern_calls_still_require_a_callable_operand() {
        for args in [None, Some(Vec::new())] {
            let mut ir = extern_call_contract_ir(crate::OpKind::CallGuarded, false, 0);
            ir.functions[0].ops[0].args = args;
            let error = super::validate_extern_call_abis(&ir)
                .expect_err("a guarded target hint cannot substitute for a live callable");
            assert!(error.contains("has no callable operand"));
        }
    }

    #[test]
    fn guarded_extern_binding_does_not_relax_execution_context_contracts() {
        let mut ir = extern_call_contract_ir(crate::OpKind::CallGuarded, false, 1);
        ir.functions[1].execution_context = super::ExecutionContextPolicy::Inherited;
        let error = super::validate_extern_call_abis(&ir)
            .expect_err("a guarded call cannot bind an inherited execution context");
        assert!(error.contains("does not thread the inherited execution context"));
        let encoded = serde_json::to_vec(&ir).unwrap();
        assert!(
            serde_json::from_slice::<SimpleIR>(&encoded)
                .unwrap_err()
                .to_string()
                .contains("requires direct threaded call metadata")
        );

        ir.functions[1].execution_context = super::ExecutionContextPolicy::None;
        ir.functions[0].ops[0].passes_execution_context = true;
        let error = super::validate_extern_call_abis(&ir)
            .expect_err("guarded binding cannot inject a context into a non-inherited target");
        assert!(error.contains("threads an execution context to non-inherited declaration"));
    }

    #[test]
    fn execution_context_validation_rejects_threading_from_a_frameless_caller() {
        let err = SimpleIR::from_json_str(
            r#"{
                "functions": [
                    {"return_abi": "void",
                        "name": "module_chunk",
                        "params": [],
                        "execution_context": "inherited",
                        "ops": [{"kind": "ret_void"}]
                    },
                    {"return_abi": "void",
                        "name": "frameless_caller",
                        "params": [],
                        "ops": [
                            {"kind": "call_internal", "s_value": "module_chunk", "passes_execution_context": true},
                            {"kind": "ret_void"}
                        ]
                    }
                ]
            }"#,
        )
        .expect_err("a frameless caller has no execution context to thread");

        assert!(
            err.contains(
                "function `frameless_caller` without an execution context cannot thread one to `module_chunk`"
            ),
            "{err}"
        );
    }

    #[test]
    fn execution_context_validation_rejects_first_class_inherited_function_escape() {
        let err = SimpleIR::from_json_str(
            r#"{
                "functions": [
                    {"return_abi": "void",
                        "name": "module_chunk",
                        "params": [],
                        "execution_context": "inherited",
                        "ops": [{"kind": "ret_void"}]
                    },
                    {"return_abi": "void",
                        "name": "caller",
                        "params": [],
                        "ops": [
                            {"kind": "func_new", "s_value": "module_chunk", "out": "escaped"},
                            {"kind": "ret_void"}
                        ]
                    }
                ]
            }"#,
        )
        .expect_err("inherited execution contexts require a direct threaded call edge");

        assert!(
            err.contains("cannot escape as an indirect callable"),
            "{err}"
        );
    }

    #[test]
    fn execution_context_validation_rejects_ambiguous_call_metadata() {
        let err = SimpleIR::from_json_str(
            r#"{
                "functions": [
                    {"return_abi": "void",
                        "name": "module_chunk",
                        "params": [],
                        "execution_context": "inherited",
                        "ops": [{"kind": "ret_void"}]
                    },
                    {"return_abi": "void",
                        "name": "caller",
                        "params": [],
                        "execution_context": "inherited",
                        "ops": [
                            {"kind": "call", "s_value": "module_chunk", "passes_execution_context": true},
                            {"kind": "ret_void"}
                        ]
                    }
                ]
            }"#,
        )
        .expect_err("only canonical direct-local calls may thread an execution context");

        assert!(
            err.contains("execution-context call metadata requires call_internal, found `call`"),
            "{err}"
        );
    }

    #[test]
    fn execution_context_policy_validates_the_complete_generated_frame_op_family() {
        let parse = |policy: &str, return_abi: &str, ops: &str| {
            SimpleIR::from_json_str(&format!(
                r#"{{"functions":[{{"return_abi":"{return_abi}","name":"frame_policy","params":["locals"],"execution_context":"{policy}","ops":[{ops}]}}]}}"#
            ))
        };
        let enter = r#"{"kind":"trace_enter_slot","s_value":"frame_policy"}"#;
        let line = r#"{"kind":"line","value":2}"#;
        let locals = r#"{"kind":"frame_locals_set","args":["locals"]}"#;
        let exit = r#"{"kind":"trace_exit"}"#;

        parse(
            "local",
            "void",
            &format!("{enter},{line},{locals},{exit},{{\"kind\":\"ret_void\"}}"),
        )
        .expect("a Local frame owns one enter, frame state, and lifecycle exits");
        parse(
            "local",
            "void",
            &format!(
                r#"{{"kind":"const_none","out":"setup"}},{{"kind":"check_exception","exception_edge":"origin","value":1}},{enter},{locals},{exit},{{"kind":"ret_void"}},{{"kind":"label","value":1}},{{"kind":"ret_void"}}"#
            ),
        )
        .expect(
            "a staged Local prologue may fail before frame entry while every post-entry exit owns the frame",
        );
        let pre_entry_frame_op = parse(
            "local",
            "void",
            &format!(r#"{locals},{enter},{exit},{{"kind":"ret_void"}}"#),
        )
        .expect_err("frame state reachable before entry must fail closed");
        assert!(pre_entry_frame_op.contains("reachable before trace_enter_slot"));
        parse(
            "local",
            "void",
            &format!(
                r#"{enter},{{"kind":"check_exception","exception_edge":"origin","value":1}},{exit},{{"kind":"ret_void"}},{{"kind":"label","value":1}},{exit},{{"kind":"ret_void"}}"#
            ),
        )
        .expect("entry-owned frames must dominate and exit implicit exception handlers");
        parse(
            "local",
            "void",
            &format!(r#"{enter},{exit},{{"kind":"ret_void"}},{exit},{{"kind":"ret_void"}}"#),
        )
        .expect("well-formed unreachable lifecycle tails do not execute before entry");
        let missing_handler_exit = parse(
            "local",
            "void",
            &format!(
                r#"{enter},{{"kind":"check_exception","exception_edge":"origin","value":1}},{exit},{{"kind":"ret_void"}},{{"kind":"label","value":1}},{{"kind":"ret_void"}}"#
            ),
        )
        .expect_err("an entered exception path cannot return without frame exit");
        assert!(missing_handler_exit.contains("immediately preceding trace_exit"));
        parse("inherited", "void", &format!("{line},{locals}"))
            .expect("Inherited consumes only the bound context's non-lifecycle frame state");

        for lifecycle in [enter, exit] {
            let error = parse("inherited", "void", lifecycle)
                .expect_err("Inherited must not create or destroy its caller's frame");
            assert!(
                error.contains("inherit") || error.contains("lifecycle"),
                "{error}"
            );
        }
        for frame_op in [enter, line, locals, exit] {
            let error = parse("none", "void", frame_op)
                .expect_err("None must reject every generated execution-frame operation");
            assert!(
                error.contains("execution context") || error.contains("trace_enter_slot"),
                "{error}"
            );
        }
        for ops in [line.to_string(), format!("{enter},{enter}")] {
            let error = parse("local", "void", &ops)
                .expect_err("Local requires exactly one generated trace_enter_slot");
            assert!(error.contains("exactly one trace_enter_slot"), "{error}");
        }

        for (ops, expected) in [
            (
                format!(r#"{enter},{{"kind":"ret_void"}}"#),
                "immediately preceding trace_exit",
            ),
            (
                format!(
                    r#"{enter},{exit},{{"kind":"const_none","out":"v"}},{{"kind":"ret_void"}}"#
                ),
                "stray trace_exit",
            ),
            (
                format!(r#"{enter},{exit},{exit},{{"kind":"ret_void"}}"#),
                "stray trace_exit",
            ),
        ] {
            let error =
                parse("local", "void", &ops).expect_err("invalid Local lifecycle must fail");
            assert!(error.contains(expected), "{error}");
        }

        parse(
            "local",
            "value",
            &format!(
                r#"{enter},{{"kind":"if","args":["condition"]}},{exit},{{"kind":"ret_void"}},{{"kind":"else"}},{exit},{{"kind":"ret","args":["condition"]}},{{"kind":"end_if"}}"#
            ),
        )
        .expect("each normal return in a multi-return Local function owns one exit");
    }

    #[test]
    fn direct_runtime_frame_symbols_require_owned_or_inherited_execution_context() {
        let parse = |policy: &str, ops: &str| {
            SimpleIR::from_json_str(&format!(
                r#"{{"functions":[{{"return_abi": "void", "name":"frame_call","params":[],"execution_context":"{policy}","ops":[{ops}]}}]}}"#
            ))
        };
        let enter = r#"{"kind":"trace_enter_slot","s_value":"frame_call"}"#;
        let exit = r#"{"kind":"trace_exit"}"#;
        let ret = r#"{"kind":"ret_void"}"#;
        for (symbol, call) in [
            (
                "frame_context_set",
                r#"{"kind":"frame_context_set","args":["arg0","kind","class_cell"]}"#,
            ),
            (
                "molt_super_from_frame",
                r#"{"kind":"call","s_value":"molt_super_from_frame"}"#,
            ),
        ] {
            let error = parse("none", &format!("{call},{ret}"))
                .expect_err("executing a frame intrinsic needs a live execution context");
            assert!(
                error.contains("without an execution context"),
                "{symbol}: {error}"
            );
            let error = parse("local", &format!("{call},{enter},{exit},{ret}"))
                .expect_err("frame entry must dominate direct runtime frame calls");
            assert!(
                error.contains("reachable before trace_enter_slot"),
                "{symbol}: {error}"
            );
            let error = parse(
                "local",
                &format!(
                    r#"{{"kind":"check_exception","exception_edge":"origin","value":2}},{enter},{exit},{ret},{{"kind":"label","value":2}},{call},{ret}"#
                ),
            )
            .expect_err("implicit exception transfers must not bypass frame ownership");
            assert!(
                error.contains("reachable before trace_enter_slot"),
                "{symbol}: {error}"
            );
            let local = parse("local", &format!("{enter},{call},{exit},{ret}"))
                .expect("an entered Local frame admits direct frame intrinsics");
            assert!(local.functions[0].ops[1].uses_execution_frame());
            parse("inherited", &format!("{call},{ret}"))
                .expect("Inherited frame intrinsics consume the caller's context");
            parse(
                "none",
                &format!(r#"{{"kind":"const_str","s_value":"{symbol}","out":"name"}},{ret}"#),
            )
            .expect("a string equal to a runtime symbol does not execute the symbol");
        }
    }

    #[test]
    fn backend_frame_publication_rejects_generic_callable_transport() {
        use crate::tir::op_kinds_generated::SIMPLEIR_RUNTIME_SYMBOL_CARRIER_KINDS;
        let symbol = "molt_frame_context_set";
        let mut carriers: Vec<_> = [
            crate::OpKind::Call,
            crate::OpKind::CallInternal,
            crate::OpKind::CallGuarded,
            crate::OpKind::CallBuiltin,
            crate::OpKind::FuncNew,
            crate::OpKind::FuncNewClosure,
            crate::OpKind::BuiltinFunc,
        ]
        .into_iter()
        .map(|kind| OpIR {
            kind,
            s_value: Some(symbol.into()),
            ..crate::OpIR::new(kind)
        })
        .collect();
        carriers.extend(SIMPLEIR_RUNTIME_SYMBOL_CARRIER_KINDS.iter().map(|kind| {
            OpIR {
                kind: (*kind),
                ..crate::OpIR::new(*kind)
            }
            .with_cold(|cold| {
                cold.runtime_symbol = Some(crate::runtime_fn_generated::RuntimeFn::FrameContextSet);
            })
        }));
        carriers.push(
            OpIR {
                kind: crate::OpKind::BuiltinFunc,
                ..crate::OpIR::new(crate::OpKind::BuiltinFunc)
            }
            .with_cold(|cold| {
                cold.builtin_name = Some(symbol.into());
            }),
        );
        carriers.push(
            OpIR {
                kind: crate::OpKind::InvokeFfi,
                ..crate::OpIR::new(crate::OpKind::InvokeFfi)
            }
            .with_cold(|cold| {
                cold.native_callable_binding =
                    Some(crate::tir::op_routing::NativeCallableBinding::DirectSymbol);
                cold.native_callable_symbol = Some(symbol.into());
            }),
        );
        for op in carriers {
            let error = super::ir_schema::validate_required_fields(&op)
                .expect_err("backend publication must use its typed service");
            assert!(
                error.contains("use `frame_context_set` operation"),
                "{error}"
            );
        }
        super::ir_schema::validate_required_fields(&OpIR {
            kind: crate::OpKind::ConstStr,
            s_value: Some(symbol.into()),
            out: Some("literal".into()),
            ..crate::OpIR::new(crate::OpKind::ConstStr)
        })
        .expect("ordinary string data does not execute a backend service");
    }

    #[test]
    fn threaded_inherited_calls_require_frame_entry_dominance() {
        let parse = |ops: &str| {
            SimpleIR::from_json_str(&format!(
                r#"{{"functions":[{{"return_abi": "void", "name":"caller","params":[],"execution_context":"local","ops":[{ops}]}},{{"return_abi": "void", "name":"chunk","params":[],"execution_context":"inherited","ops":[{{"kind":"ret_void"}}]}}]}}"#
            ))
        };
        let call = r#"{"kind":"call_internal","s_value":"chunk","passes_execution_context":true}"#;
        let enter = r#"{"kind":"trace_enter_slot","s_value":"caller"}"#;
        let tail = r#"{"kind":"trace_exit"},{"kind":"ret_void"}"#;
        let error = parse(&format!("{call},{enter},{tail}"))
            .expect_err("a threaded call cannot consume a context before its creation");
        assert!(
            error.contains("reachable before trace_enter_slot"),
            "{error}"
        );
        let ir = parse(&format!("{enter},{call},{tail}"))
            .expect("frame entry dominates the inherited direct call");
        let op = &ir.functions[0].ops[1];
        assert!(op.uses_execution_frame());
        assert!(
            op.runtime_requirements()
                .unwrap()
                .contains(super::SimpleIrRuntimeRequirements::EXECUTION_FRAME)
        );
    }

    fn candidate_initializer_declaration() -> serde_json::Value {
        serde_json::json!({
            "name": "py.m.C.__init__", "return_abi": "value", "params": ["self"],
            "ops": [{"kind": "const_none", "out": "result"}, {"kind": "ret", "args": ["result"]}]
        })
    }

    fn runtime_requirement_op(kind: crate::OpKind, bits: u32) -> serde_json::Value {
        let mut op = serde_json::json!({
            "kind": kind, "runtime_requirement_bits": bits, "out": "callable"
        });
        if kind == crate::OpKind::CallClassCandidate {
            op["args"] = serde_json::json!(["callee"]);
            op["s_value"] = "py.m.C.__init__".into();
            op["class_definition"] = "class:m:C".into();
        }
        op
    }

    #[test]
    fn acquired_frame_requirements_do_not_execute_the_acquired_callable() {
        use crate::tir::op_kinds_generated::{
            SIMPLEIR_RUNTIME_REQUIREMENT_CARRIER_KINDS, SIMPLEIR_RUNTIME_SYMBOL_CARRIER_KINDS,
            SimpleIrRuntimeRequirements,
        };
        let parse = |op: serde_json::Value| {
            SimpleIR::from_json_value(&serde_json::json!({
                "functions": [{"return_abi": "void",
                    "name": "acquire",
                    "params": ["name", "callee"],
                    "execution_context": "none",
                    "ops": [op, {"kind": "ret_void"}]
                }, candidate_initializer_declaration()]
            }))
            .expect("callable acquisition must not require an active execution frame")
        };
        let assert_acquisition = |ir: SimpleIR| {
            let op = &ir.functions[0].ops[0];
            assert!(!op.uses_execution_frame(), "{}", op.kind);
            assert!(
                op.runtime_requirements()
                    .unwrap()
                    .contains(SimpleIrRuntimeRequirements::EXECUTION_FRAME),
                "{} must still require target support at acquisition",
                op.kind
            );
        };
        for symbol in ["molt_super_from_frame"] {
            for kind in SIMPLEIR_RUNTIME_SYMBOL_CARRIER_KINDS {
                assert_acquisition(parse(serde_json::json!({
                    "kind": kind, "runtime_symbol": symbol, "out": "callable"
                })));
            }
            assert_acquisition(parse(serde_json::json!({
                "kind": "builtin_func", "s_value": symbol, "out": "callable"
            })));
            assert_acquisition(parse(serde_json::json!({
                "kind": "builtin_func", "builtin_name": symbol,
                "args": ["name"], "out": "callable"
            })));
        }
        for kind in SIMPLEIR_RUNTIME_REQUIREMENT_CARRIER_KINDS {
            assert_acquisition(parse(runtime_requirement_op(
                *kind,
                SimpleIrRuntimeRequirements::EXECUTION_FRAME.bits(),
            )));
        }
        {
            let op = OpIR {
                kind: crate::OpKind::ModuleGetAttr,
                runtime_requirement_bits: u32::MAX,
                ..crate::OpIR::new(crate::OpKind::ModuleGetAttr)
            };
            assert!(
                op.runtime_requirements().is_none(),
                "admission must fail closed"
            );
        }
    }

    #[test]
    fn simple_ir_from_json_str_parses_profile_without_hot_functions() {
        let ir = SimpleIR::from_json_str(
            r#"{
                "functions": [
                    {"return_abi": "void",
                        "name": "__main__",
                        "params": [],
                        "ops": [{"kind": "ret_void"}]
                    }
                ],
                "profile": {
                    "version": "v1"
                }
            }"#,
        )
        .expect("ir parse");

        let profile = ir.profile.expect("profile");
        assert_eq!(profile.version.as_deref(), Some("v1"));
        assert!(profile.hot_functions.is_empty());
    }

    #[test]
    fn simple_ir_from_json_str_rejects_contract_violations() {
        let err = SimpleIR::from_json_str(
            r#"{
                "functions": [
                    {"return_abi": "void",
                        "name": "__main__",
                        "params": ["seq", "idx"],
                        "ops": [
                            {
                                "kind": "index",
                                "args": ["seq", "idx"],
                                "out": "item",
                                "container_type": "list_int",
                                "bce_safe": true
                            }
                        ]
                    }
                ]
            }"#,
        )
        .expect_err("contract-invalid JSON should fail at parse boundary");

        assert!(err.contains("invalid SimpleIR contract"));
        assert!(err.contains("unsupported container_type `list_int`"));
    }

    #[test]
    fn method_site_is_typed_kind_scoped_and_survives_the_tir_round_trip() {
        let accepted = SimpleIR::from_json_str(
            r#"{"functions":[{"return_abi": "void", "name":"f","params":["o"],"ops":[{"kind":"load_method","args":["o"],"s_value":"m","var":"c","out":"s","method_site":2},{"kind":"call_loaded_method","args":["c","s"],"argument_custody":["transferred","transferred"],"out":"r","method_site":2},{"kind":"ret_void"}]}]}"#,
        )
        .expect("a method site's load and call parse");
        let site = crate::tir::op_routing::MethodSiteId::from_index(2);
        let sites: Vec<_> = accepted.functions[0].ops[..2]
            .iter()
            .map(|op| op.cold().method_site)
            .collect();
        assert_eq!(sites, [Some(site), Some(site)]);
        let mut tir = crate::tir::ops::TirOp::new(
            crate::tir::ops::OpCode::LoadMethod,
            Vec::new(),
            Vec::new(),
        );
        tir.set_method_site(Some(site));
        assert_eq!(tir.method_site(), Some(site));
        tir.set_method_site(None);
        assert_eq!(tir.method_site(), None);
        let wrong_op = SimpleIR::from_json_str(
            r#"{"functions":[{"return_abi": "void", "name":"f","params":[],"ops":[{"kind":"const_none","method_site":0,"out":"value"}]}]}"#,
        )
        .expect_err("a method site must not leak onto other op families");
        assert!(wrong_op.contains("cannot carry method_site"), "{wrong_op}");
    }

    #[test]
    fn global_slot_is_typed_kind_scoped_and_survives_the_tir_round_trip() {
        let accepted = SimpleIR::from_json_str(
            r#"{"functions":[{"return_abi": "void", "name":"f","params":["m","n"],"ops":[{"kind":"module_get_global","args":["m","n"],"out":"v","global_slot":{"module":"demo","index":3}},{"kind":"ret_void"}]}]}"#,
        )
        .expect("a slotted read parses");
        let op = &accepted.functions[0].ops[0];
        assert_eq!(
            op.cold().global_slot,
            Some(super::GlobalSlotRef {
                module: "demo".into(),
                index: 3,
                cell: false,
                init_once: false,
            })
        );
        let mut tir = crate::tir::ops::TirOp::new(
            crate::tir::ops::OpCode::ModuleGetGlobal,
            Vec::new(),
            Vec::new(),
        );
        let mut names = crate::tir::names::TirNameInterner::default();
        let slot = op
            .cold()
            .global_slot
            .as_ref()
            .map(|slot| slot.map_module(|name| names.intern(name)));
        tir.set_global_slot(slot);
        assert_eq!(tir.global_slot(), slot);
        tir.set_global_slot(None);
        assert_eq!(tir.global_slot(), None);

        let wrong_op = SimpleIR::from_json_str(
            r#"{"functions":[{"return_abi": "void", "name":"f","params":[],"ops":[{"kind":"const_none","global_slot":{"module":"demo","index":0},"out":"value"}]}]}"#,
        )
        .expect_err("a global slot must not leak onto other op families");
        assert!(wrong_op.contains("cannot carry global_slot"), "{wrong_op}");
        let malformed = SimpleIR::from_json_str(
            r#"{"functions":[{"return_abi": "void", "name":"f","params":["m","n"],"ops":[{"kind":"module_get_global","args":["m","n"],"out":"v","global_slot":{"module":"demo"}}]}]}"#,
        );
        assert!(malformed.is_err(), "a slot without an index is rejected");
    }

    #[test]
    fn simple_ir_runtime_requirement_bits_are_typed_and_op_scoped() {
        use super::{SimpleIrRuntimeRequirementBits, SimpleIrRuntimeRequirements};

        let all_bits = SimpleIrRuntimeRequirements::ALL.bits();
        for kind in crate::tir::op_kinds_generated::SIMPLEIR_RUNTIME_REQUIREMENT_CARRIER_KINDS {
            let source = serde_json::json!({
                "functions": [{"return_abi": "void", "name": "f", "params": ["callee"],
                    "ops": [runtime_requirement_op(*kind, all_bits)]
                }, candidate_initializer_declaration()]
            });
            let accepted = SimpleIR::from_json_value(&source)
                .unwrap_or_else(|error| panic!("generated carrier {kind} must parse: {error}"));
            assert_eq!(
                accepted.functions[0].ops[0].runtime_requirement_bits,
                all_bits
            );
        }

        let wrong_op = SimpleIR::from_json_str(
            r#"{"functions":[{"return_abi": "void", "name":"f","params":[],"ops":[{"kind":"const_none","runtime_requirement_bits":1,"out":"value"}]}]}"#,
        )
        .expect_err("requirement bits must not leak onto unrelated op families");
        assert!(wrong_op.contains("cannot carry runtime_requirement_bits"));

        for bit in 0..SimpleIrRuntimeRequirementBits::BITS {
            let bits: SimpleIrRuntimeRequirementBits = 1 << bit;
            let source = format!(
                r#"{{"functions":[{{"return_abi": "void", "name":"f","params":[],"ops":[{{"kind":"module_get_attr","runtime_requirement_bits":{bits},"out":"value"}}]}}]}}"#,
            );
            let parsed = SimpleIR::from_json_str(&source);
            if all_bits & bits != 0 {
                let accepted = parsed.expect("every generated requirement bit must parse");
                assert_eq!(accepted.functions[0].ops[0].runtime_requirement_bits, bits);
            } else {
                let error = parsed.expect_err("every unassigned requirement bit must fail closed");
                assert!(
                    error.contains("unknown runtime_requirement_bits"),
                    "{error}"
                );
            }
        }

        for invalid in [
            "-1".to_string(),
            (u64::from(SimpleIrRuntimeRequirementBits::MAX) + 1).to_string(),
        ] {
            let source = format!(
                r#"{{"functions":[{{"return_abi": "void", "name":"f","params":[],"ops":[{{"kind":"module_get_attr","runtime_requirement_bits":{invalid},"out":"value"}}]}}]}}"#,
            );
            let error = SimpleIR::from_json_str(&source)
                .expect_err("signed or oversized requirement storage must fail at parsing");
            assert!(
                error.contains("invalid value") && error.contains("expected u32"),
                "{error}"
            );
        }
    }

    #[test]
    fn simple_ir_runtime_symbols_are_typed_and_op_scoped() {
        use crate::runtime_fn_generated::RuntimeFn;
        let sample = |kind: crate::OpKind, symbol: &str| {
            serde_json::json!({"functions": [{
                "return_abi": "void", "name":"f", "params":[],
                "ops":[{"kind":kind.as_str(), "runtime_symbol":symbol, "out":"value"}]
            }]})
            .to_string()
        };
        let entry = RuntimeFn::Getframe;
        for kind in crate::tir::op_kinds_generated::SIMPLEIR_RUNTIME_SYMBOL_CARRIER_KINDS {
            let source = sample(*kind, entry.symbol());
            let accepted = SimpleIR::from_json_str(&source).unwrap_or_else(|error| {
                panic!("generated symbol carrier {kind} must parse: {error}")
            });
            assert_eq!(
                accepted.functions[0].ops[0].cold().runtime_symbol,
                Some(entry)
            );
        }
        let wrong_op = SimpleIR::from_json_str(&sample(crate::OpKind::ConstNone, entry.symbol()))
            .expect_err("runtime symbols must not leak onto unrelated op families");
        assert!(wrong_op.contains("cannot carry runtime_symbol"));

        let missing = format!("{}_missing", entry.symbol());
        let unknown = SimpleIR::from_json_str(&sample(crate::OpKind::ModuleGetAttr, &missing))
            .expect_err("qualified acquisitions require a registered runtime entry");
        assert!(unknown.contains(&format!("unknown runtime entry `{missing}`")));
    }

    #[test]
    fn simple_ir_return_family_accepts_only_canonical_args_carriers() {
        SimpleIR::from_json_str(
            r#"{"functions":[{"return_abi": "value", "name":"f","params":["value"],"ops":[{"kind":"ret","args":["value"]}]}]}"#,
        )
        .expect("ret args carrier must validate");
        for invalid in [
            r#"{"functions":[{"return_abi": "value", "name":"f","params":["value"],"ops":[{"kind":"ret","var":"value"}]}]}"#,
            r#"{"functions":[{"return_abi": "value", "name":"f","params":[],"ops":[{"kind":"ret"}]}]}"#,
            r#"{"functions":[{"return_abi": "void", "name":"f","params":["value"],"ops":[{"kind":"ret_void","args":["value"]}]}]}"#,
        ] {
            let error = SimpleIR::from_json_str(invalid)
                .expect_err("noncanonical return carrier must fail at the schema boundary");
            assert!(
                error.contains("return") || error.contains("ret_void"),
                "{error}"
            );
        }
    }

    #[test]
    fn simple_ir_from_json_str_accepts_builtin_name_with_name_operand() {
        let ir = SimpleIR::from_json_str(
            r#"{
                "functions": [
                    {"return_abi": "void",
                        "name": "__main__",
                        "params": [],
                        "ops": [
                            {"kind": "const_str", "s_value": "open", "out": "v0"},
                            {
                                "kind": "builtin_func",
                                "s_value": "molt_open_builtin",
                                "value": 2,
                                "args": ["v0"],
                                "out": "v1",
                                "builtin_name": "open"
                            }
                        ]
                    }
                ]
            }"#,
        )
        .expect("named builtin_func should validate with executable name operand");

        let op = &ir.functions[0].ops[1];
        assert_eq!(op.cold().builtin_name.as_deref(), Some("open"));
        assert_eq!(op.args.as_deref(), Some(&["v0".to_string()][..]));
    }

    #[test]
    fn simple_ir_from_json_str_rejects_builtin_name_without_name_operand() {
        let err = SimpleIR::from_json_str(
            r#"{
                "functions": [
                    {"return_abi": "void",
                        "name": "__main__",
                        "params": [],
                        "ops": [
                            {
                                "kind": "builtin_func",
                                "s_value": "molt_open_builtin",
                                "value": 2,
                                "out": "v1",
                                "builtin_name": "open"
                            }
                        ]
                    }
                ]
            }"#,
        )
        .expect_err("builtin_name must not silently fall back to the raw constructor");

        assert!(err.contains("builtin_name requires exactly one name operand"));
    }

    #[test]
    fn simple_ir_from_json_str_rejects_builtin_name_operand_without_metadata() {
        let err = SimpleIR::from_json_str(
            r#"{
                "functions": [
                    {"return_abi": "void",
                        "name": "__main__",
                        "params": [],
                        "ops": [
                            {"kind": "const_str", "s_value": "open", "out": "v0"},
                            {
                                "kind": "builtin_func",
                                "s_value": "molt_open_builtin",
                                "value": 2,
                                "args": ["v0"],
                                "out": "v1"
                            }
                        ]
                    }
                ]
            }"#,
        )
        .expect_err("name operand must not become hidden constructor authority");

        assert!(err.contains("name operand requires builtin_name metadata"));
    }

    #[test]
    fn simple_ir_from_json_str_accepts_native_callable_invoke_ffi_metadata() {
        let ir = SimpleIR::from_json_str(
            r#"{
                "functions": [
                    {"return_abi": "void",
                        "name": "__main__",
                        "params": ["arg0"],
                        "ops": [
                            {
                                "kind": "invoke_ffi",
                                "args": ["arg0"],
                                "out": "result",
                                "native_callable_export": "scipy.ndimage.distance_transform_edt",
                                "native_callable_binding": "direct_symbol",
                                "native_callable_symbol": "molt_scipy_ndimage_distance_transform_edt",
                                "native_callable_abi": "molt.forward_f32_v1"
                            }
                        ]
                    }
                ]
            }"#,
        )
        .expect("native callable invoke_ffi metadata should validate");

        let op = &ir.functions[0].ops[0];
        assert_eq!(
            op.cold().native_callable_export.as_deref(),
            Some("scipy.ndimage.distance_transform_edt")
        );
        assert_eq!(
            op.cold().native_callable_binding,
            Some(crate::tir::op_routing::NativeCallableBinding::DirectSymbol)
        );
        assert_eq!(
            op.cold().native_callable_symbol.as_deref(),
            Some("molt_scipy_ndimage_distance_transform_edt")
        );
        assert_eq!(
            op.cold().native_callable_abi,
            Some(crate::native_callable_abi::NativeCallableAbi::ForwardF32V1)
        );
    }

    #[test]
    fn simple_ir_from_json_str_rejects_native_callable_metadata_on_non_invoke_ffi() {
        let err = SimpleIR::from_json_str(
            r#"{
                "functions": [
                    {"return_abi": "void",
                        "name": "__main__",
                        "params": ["x"],
                        "ops": [
                            {
                                "kind": "call",
                                "s_value": "scipy__ndimage__distance_transform_edt",
                                "args": ["x"],
                                "out": "result",
                                "native_callable_export": "scipy.ndimage.distance_transform_edt",
                                "native_callable_binding": "module_attr",
                                "native_callable_abi": "molt.forward_f32_v1"
                            }
                        ]
                    }
                ]
            }"#,
        )
        .expect_err("native callable metadata belongs only on invoke_ffi");

        assert!(err.contains("op `call` cannot carry native callable export metadata"));
    }

    #[test]
    fn simple_ir_from_json_str_rejects_unknown_native_callable_binding() {
        // The typed field decodes the token once; no later stage re-parses it.
        let err = SimpleIR::from_json_str(
            r#"{
                "functions": [
                    {"return_abi": "void",
                        "name": "__main__",
                        "params": ["arg0"],
                        "ops": [
                            {
                                "kind": "invoke_ffi",
                                "args": ["arg0"],
                                "out": "result",
                                "native_callable_export": "scipy.ndimage.distance_transform_edt",
                                "native_callable_binding": "dynamic",
                                "native_callable_abi": "molt.object_call_v1"
                            }
                        ]
                    }
                ]
            }"#,
        )
        .expect_err("an unknown binding token fails the decode");

        assert!(err.contains("unknown variant `dynamic`"), "{err}");
    }

    #[test]
    fn simple_ir_from_json_str_rejects_unknown_native_callable_abi() {
        let err = SimpleIR::from_json_str(
            r#"{
                "functions": [
                    {"return_abi": "void",
                        "name": "__main__",
                        "params": ["arg0"],
                        "ops": [
                            {
                                "kind": "invoke_ffi",
                                "args": ["arg0"],
                                "out": "result",
                                "native_callable_export": "scipy.ndimage.distance_transform_edt",
                                "native_callable_binding": "direct_symbol",
                                "native_callable_symbol": "molt_scipy_ndimage_distance_transform_edt",
                                "native_callable_abi": "molt.forward_f33_v1"
                            }
                        ]
                    }
                ]
            }"#,
        )
        .expect_err("an unknown ABI token fails the decode");

        assert!(
            err.contains("unknown variant `molt.forward_f33_v1`"),
            "{err}"
        );
    }

    #[test]
    fn simple_ir_from_json_str_rejects_direct_symbol_without_native_symbol() {
        let err = SimpleIR::from_json_str(
            r#"{
                "functions": [
                    {"return_abi": "void",
                        "name": "__main__",
                        "params": ["arg0"],
                        "ops": [
                            {
                                "kind": "invoke_ffi",
                                "args": ["arg0"],
                                "out": "result",
                                "native_callable_export": "scipy.ndimage.distance_transform_edt",
                                "native_callable_binding": "direct_symbol",
                                "native_callable_abi": "molt.forward_f32_v1"
                            }
                        ]
                    }
                ]
            }"#,
        )
        .expect_err("direct_symbol callable exports require a native symbol");

        assert!(err.contains("direct_symbol requires native_callable_symbol"));
    }

    #[test]
    fn simple_ir_from_json_str_rejects_module_attr_direct_symbol_abi() {
        let err = SimpleIR::from_json_str(
            r#"{
                "functions": [
                    {"return_abi": "void",
                        "name": "__main__",
                        "params": ["arg0"],
                        "ops": [
                            {
                                "kind": "invoke_ffi",
                                "args": ["func", "arg0"],
                                "out": "result",
                                "native_callable_export": "scipy.ndimage.distance_transform_edt",
                                "native_callable_binding": "module_attr",
                                "native_callable_abi": "molt.forward_f32_v1"
                            }
                        ]
                    }
                ]
            }"#,
        )
        .expect_err("module_attr cannot carry pointer/typed direct-symbol ABIs");

        assert!(err.contains("uses module_attr direct-symbol ABI `molt.forward_f32_v1`"));
    }

    #[test]
    fn simple_ir_from_json_str_rejects_native_callable_fixed_arity_drift() {
        let err = SimpleIR::from_json_str(
            r#"{
                "functions": [
                    {"return_abi": "void",
                        "name": "__main__",
                        "params": ["arg0", "arg1"],
                        "ops": [
                            {
                                "kind": "invoke_ffi",
                                "args": ["arg0", "arg1"],
                                "out": "result",
                                "native_callable_export": "scipy.ndimage.distance_transform_edt",
                                "native_callable_binding": "direct_symbol",
                                "native_callable_symbol": "molt_scipy_ndimage_distance_transform_edt",
                                "native_callable_abi": "molt.forward_f32_v1"
                            }
                        ]
                    }
                ]
            }"#,
        )
        .expect_err("fixed native-callable arity must fail at the SimpleIR boundary");

        assert!(err.contains("with ABI `molt.forward_f32_v1` has 2 argument(s), expected 1"));
    }

    #[test]
    fn simple_ir_from_json_str_counts_module_attr_receiver_outside_payload_arity() {
        let accepted = SimpleIR::from_json_str(
            r#"{
                "functions": [
                    {"return_abi": "void",
                        "name": "__main__",
                        "params": ["callable", "callargs"],
                        "ops": [
                            {
                                "kind": "invoke_ffi",
                                "args": ["callable", "callargs"],
                                "out": "result",
                                "native_callable_export": "scipy.ndimage.gaussian_filter",
                                "native_callable_binding": "module_attr",
                                "native_callable_abi": "molt.object_callargs_v1"
                            }
                        ]
                    }
                ]
            }"#,
        );
        assert!(
            accepted.is_ok(),
            "module receiver plus one payload must validate"
        );

        let err = SimpleIR::from_json_str(
            r#"{
                "functions": [
                    {"return_abi": "void",
                        "name": "__main__",
                        "params": ["callargs"],
                        "ops": [
                            {
                                "kind": "invoke_ffi",
                                "args": ["callargs"],
                                "out": "result",
                                "native_callable_export": "scipy.ndimage.gaussian_filter",
                                "native_callable_binding": "module_attr",
                                "native_callable_abi": "molt.object_callargs_v1"
                            }
                        ]
                    }
                ]
            }"#,
        )
        .expect_err("module_attr receiver participates in transport arity");
        assert!(err.contains("with ABI `molt.object_callargs_v1` has 1 argument(s), expected 2"));
    }

    #[test]
    fn simple_ir_from_json_str_requires_explicit_pyinit_name_payload() {
        let err = SimpleIR::from_json_str(
            r#"{
                "functions": [
                    {"return_abi": "void",
                        "name": "__main__",
                        "params": [],
                        "ops": [
                            {
                                "kind": "invoke_ffi",
                                "out": "result",
                                "native_callable_export": "__molt_static_pyinit__.nativepkg._native",
                                "native_callable_binding": "direct_symbol",
                                "native_callable_symbol": "PyInit__native",
                                "native_callable_abi": "molt.pyinit_module_v1"
                            }
                        ]
                    }
                ]
            }"#,
        )
        .expect_err("native callable transport must carry the module-name payload");

        assert!(err.contains("requires an args payload"));
    }

    #[test]
    fn simple_ir_from_json_str_accepts_legacy_var_names_at_transport_boundary() {
        let ir = SimpleIR::from_json_str(
            r#"{
                "functions": [
                    {"return_abi": "void",
                        "name": "__main__",
                        "params": [],
                        "ops": [
                            {"kind": "const", "value": 1, "out": "v0"},
                            {"kind": "store_var", "var": "future_features", "args": ["v0"]},
                            {"kind": "ret_void"}
                        ]
                    }
                ]
            }"#,
        )
        .expect("transport boundary should accept legacy variable identifiers");

        assert_eq!(ir.functions.len(), 1);
    }

    #[test]
    fn serde_deserialize_rejects_contract_violations() {
        let err = serde_json::from_str::<SimpleIR>(
            r#"{
                "functions": [
                    {"return_abi": "void",
                        "name": "__main__",
                        "params": ["x"],
                        "param_types": ["int", "bool"],
                        "ops": [{"kind": "ret_void"}]
                    }
                ]
            }"#,
        )
        .expect_err("serde SimpleIR boundary should validate contracts");

        assert!(err.to_string().contains("invalid SimpleIR contract"));
        assert!(err.to_string().contains("has 1 params but 2 param_types"));
    }

    #[test]
    fn ndjson_reader_parses_stream() {
        let input = r#"{"kind":"ir_stream_start","profile":null}
{"return_abi": "void", "kind":"function","name":"molt_main","params":[],"ops":[{"kind":"ret_void"}]}
{"return_abi": "value", "kind":"function","name":"helper","params":["a"],"ops":[{"kind":"ret","args":["a"]}]}
{"kind":"ir_stream_end"}
"#;
        let reader = std::io::BufReader::new(input.as_bytes());
        let ir = SimpleIR::from_ndjson_reader(reader).expect("ndjson parse");
        assert_eq!(ir.functions.len(), 2);
        assert_eq!(ir.functions[0].name, "molt_main");
        assert_eq!(ir.functions[1].name, "helper");
        assert!(ir.profile.is_none());
    }

    #[test]
    fn extern_identity_is_preserved_across_every_json_transport_boundary() {
        let json = r#"{
            "functions": [{"return_abi": "void",
                "name": "external",
                "params": [],
                "ops": [],
                "is_extern": true
            }]
        }"#;
        let ndjson = r#"{"kind":"ir_stream_start","profile":null}
{"return_abi": "void", "kind":"function","name":"external","params":[],"ops":[],"is_extern":true}
{"kind":"ir_stream_end"}
"#;

        let simple_manual = SimpleIR::from_json_str(json).expect("manual SimpleIR JSON");
        let simple_serde =
            serde_json::from_str::<SimpleIR>(json).expect("serde SimpleIR JSON boundary");
        let simple_ndjson =
            SimpleIR::from_ndjson_reader(std::io::BufReader::new(ndjson.as_bytes()))
                .expect("SimpleIR NDJSON boundary");
        let document_manual =
            super::BackendIrDocument::from_json_str(json).expect("manual BackendIrDocument JSON");
        let document_serde = serde_json::from_str::<super::BackendIrDocument>(json)
            .expect("serde BackendIrDocument JSON boundary");
        let document_ndjson = super::BackendIrDocument::from_ndjson_reader(
            std::io::BufReader::new(ndjson.as_bytes()),
        )
        .expect("BackendIrDocument NDJSON boundary");

        for function in [
            &simple_manual.functions[0],
            &simple_serde.functions[0],
            &simple_ndjson.functions[0],
            &document_manual.ir.functions[0],
            &document_serde.ir.functions[0],
            &document_ndjson.ir.functions[0],
        ] {
            assert!(function.is_extern);
            assert!(!function.extern_signature().unwrap().returns_value);
        }
    }

    #[test]
    fn ndjson_reader_parses_profile() {
        let input = r#"{"kind":"ir_stream_start","profile":{"version":"v1","hot_functions":["f"]}}
{"return_abi": "void", "kind":"function","name":"f","params":[],"ops":[{"kind":"ret_void"}]}
{"kind":"ir_stream_end"}
"#;
        let reader = std::io::BufReader::new(input.as_bytes());
        let ir = SimpleIR::from_ndjson_reader(reader).expect("ndjson parse");
        assert_eq!(ir.functions.len(), 1);
        let profile = ir.profile.expect("profile");
        assert_eq!(profile.version.as_deref(), Some("v1"));
        assert_eq!(profile.hot_functions, vec!["f"]);
    }

    #[test]
    fn ndjson_reader_skips_blank_lines_and_unknown_kinds() {
        let input = r#"{"kind":"ir_stream_start","profile":null}

{"kind":"unknown_future_thing","data":123}
{"return_abi": "void", "kind":"function","name":"main","params":[],"ops":[{"kind":"ret_void"}]}
{"kind":"ir_stream_end"}
"#;
        let reader = std::io::BufReader::new(input.as_bytes());
        let ir = SimpleIR::from_ndjson_reader(reader).expect("ndjson parse");
        assert_eq!(ir.functions.len(), 1);
    }

    #[test]
    fn ndjson_reader_handles_empty_stream() {
        let input = r#"{"kind":"ir_stream_start","profile":null}
{"kind":"ir_stream_end"}
"#;
        let reader = std::io::BufReader::new(input.as_bytes());
        let ir = SimpleIR::from_ndjson_reader(reader).expect("ndjson parse");
        assert_eq!(ir.functions.len(), 0);
        assert!(ir.profile.is_none());
    }

    #[test]
    fn ndjson_reader_rejects_contract_violations() {
        let input = r#"{"kind":"ir_stream_start","profile":null}
{"return_abi": "void", "kind":"function","name":"__main__","params":["x"],"param_types":["int","bool"],"ops":[{"kind":"ret_void"}]}
{"kind":"ir_stream_end"}
"#;
        let reader = std::io::BufReader::new(input.as_bytes());
        let err =
            SimpleIR::from_ndjson_reader(reader).expect_err("NDJSON boundary should validate");

        assert!(err.contains("invalid SimpleIR contract"));
        assert!(err.contains("has 1 params but 2 param_types"));
    }
    #[test]
    fn function_flags_survive_all_transports_and_change_contract() {
        for (partitioned, exposed) in [(false, false), (true, false), (false, true)] {
            let function = FunctionIR {
                return_abi: crate::FunctionReturnAbi::Void,
                name: "__molt_chunk_v1_ordinary_name".into(),
                codegen_partition: partitioned,
                frame_locals_exposed: exposed,
                entries_resolved: false,
                code_temperature: Default::default(),
                execution_kind: Default::default(),
                ops: vec![OpIR {
                    kind: crate::OpKind::RetVoid,
                    ..crate::OpIR::new(crate::OpKind::RetVoid)
                }],
                ..FunctionIR::default()
            };
            let json = serde_json::to_string(&SimpleIR {
                functions: vec![function.clone()],
                profile: None,
            })
            .unwrap();
            let mut record = serde_json::to_value(&function).unwrap();
            record["kind"] = serde_json::json!("function");
            let ndjson = format!(
                "{{\"kind\":\"ir_stream_start\"}}\n{}\n{{\"kind\":\"ir_stream_end\"}}\n",
                record,
            );
            let manual = SimpleIR::from_json_str(&json).unwrap();
            let serde: SimpleIR = serde_json::from_str(&json).unwrap();
            let stream = SimpleIR::from_ndjson_reader(ndjson.as_bytes()).unwrap();
            let document_manual = super::BackendIrDocument::from_json_str(&json).unwrap();
            let document_serde: super::BackendIrDocument = serde_json::from_str(&json).unwrap();
            let document_stream =
                super::BackendIrDocument::from_ndjson_reader(ndjson.as_bytes()).unwrap();
            for restored in [
                &manual.functions[0],
                &serde.functions[0],
                &stream.functions[0],
                &document_manual.ir.functions[0],
                &document_serde.ir.functions[0],
                &document_stream.ir.functions[0],
            ] {
                assert_eq!(restored.codegen_partition, partitioned);
                assert_eq!(restored.frame_locals_exposed, exposed);
                assert_eq!(contract_bytes(restored), contract_bytes(&function));
                let declaration = restored.extern_declaration().unwrap();
                assert_eq!(declaration.codegen_partition, partitioned);
                assert_eq!(declaration.frame_locals_exposed, exposed);
            }
            let mut opposite = function.clone();
            opposite.codegen_partition = !partitioned;
            assert_ne!(contract_bytes(&function), contract_bytes(&opposite));
            let mut opposite = function.clone();
            opposite.frame_locals_exposed = !exposed;
            assert_ne!(contract_bytes(&function), contract_bytes(&opposite));
        }
        let defaulted = SimpleIR::from_json_str(
            r#"{"functions":[{"return_abi": "void", "name":"plain","params":[],"ops":[{"kind":"ret_void"}]}]}"#,
        )
        .unwrap();
        assert!(!defaulted.functions[0].codegen_partition);
        assert!(!defaulted.functions[0].frame_locals_exposed);
    }

    #[test]
    fn parameter_custody_survives_all_transports_and_changes_contract() {
        use super::ParameterCustody::{Borrowed, Transferred};
        let function = FunctionIR {
            return_abi: crate::FunctionReturnAbi::Void,
            name: "owns_second".into(),
            params: vec!["first".into(), "second".into()],
            parameter_custody: vec![Borrowed, Transferred],
            ops: vec![OpIR {
                kind: crate::OpKind::RetVoid,
                ..crate::OpIR::new(crate::OpKind::RetVoid)
            }],
            ..FunctionIR::default()
        };
        let ir = SimpleIR {
            functions: vec![function.clone()],
            profile: None,
        };
        let json = serde_json::to_string(&ir).unwrap();
        assert!(
            json.contains(r#""parameter_custody":["borrowed","transferred"]"#),
            "{json}"
        );
        let mut record = serde_json::to_value(&function).unwrap();
        record["kind"] = serde_json::json!("function");
        let ndjson = format!(
            "{{\"kind\":\"ir_stream_start\"}}\n{}\n{{\"kind\":\"ir_stream_end\"}}\n",
            record,
        );
        let manual = SimpleIR::from_json_str(&json).unwrap();
        let serde: SimpleIR = serde_json::from_str(&json).unwrap();
        let stream = SimpleIR::from_ndjson_reader(ndjson.as_bytes()).unwrap();
        let binary: SimpleIR =
            rmp_serde::from_slice(&rmp_serde::to_vec_named(&ir).unwrap()).unwrap();
        for restored in [
            &manual.functions[0],
            &serde.functions[0],
            &stream.functions[0],
            &binary.functions[0],
        ] {
            assert_eq!(restored.parameter_custody, function.parameter_custody);
            assert_eq!(contract_bytes(restored), contract_bytes(&function));
            assert_eq!(
                restored.extern_declaration().unwrap().parameter_custody,
                function.parameter_custody
            );
        }
        let mut borrowed = function.clone();
        borrowed.parameter_custody.clear();
        assert_ne!(contract_bytes(&function), contract_bytes(&borrowed));
        assert!(
            !serde_json::to_string(&borrowed)
                .unwrap()
                .contains("parameter_custody"),
            "all-borrowed custody is the absent field"
        );
    }

    #[test]
    fn custody_projections_reject_malformed_or_non_canonical_vectors() {
        use super::ParameterCustody::{Borrowed, Transferred};
        let entry = |params: &[&str], custody: Vec<super::ParameterCustody>| SimpleIR {
            functions: vec![FunctionIR {
                return_abi: crate::FunctionReturnAbi::Void,
                name: "entry".into(),
                params: params.iter().map(|param| param.to_string()).collect(),
                parameter_custody: custody,
                ops: vec![OpIR {
                    kind: crate::OpKind::RetVoid,
                    ..crate::OpIR::new(crate::OpKind::RetVoid)
                }],
                ..FunctionIR::default()
            }],
            profile: None,
        };
        let closure = crate::MOLT_CLOSURE_PARAM_NAME;
        for (params, custody, expected) in [
            (
                &["a", "b"][..],
                vec![Transferred],
                "names 1 entries for 2 positions",
            ),
            (&["a"][..], vec![Borrowed], "transfers nothing"),
            (
                &[closure, "a"][..],
                vec![Transferred, Transferred],
                "cannot transfer its closure parameter",
            ),
        ] {
            let error = super::validate_simple_ir(&entry(params, custody)).unwrap_err();
            assert!(error.contains(expected), "{error}");
        }
        super::validate_simple_ir(&entry(&[closure, "a"], vec![Borrowed, Transferred]))
            .expect("a Python binding beside the closure transport may transfer");

        let call = |kind: crate::OpKind, custody: Vec<super::ParameterCustody>| SimpleIR {
            functions: vec![FunctionIR {
                return_abi: crate::FunctionReturnAbi::Void,
                name: "caller".into(),
                params: vec!["callable".into(), "value".into()],
                ops: vec![
                    OpIR {
                        kind,
                        args: Some(vec!["callable".into(), "value".into()]),
                        out: Some("result".into()), // A guarded call names its target (HF-874).
                        s_value: (kind == crate::OpKind::CallGuarded).then(|| "caller".into()),
                        ..crate::OpIR::new(kind)
                    }
                    .with_cold(|cold| {
                        cold.argument_custody = Some(custody);
                    }),
                    OpIR {
                        kind: crate::OpKind::RetVoid,
                        ..crate::OpIR::new(crate::OpKind::RetVoid)
                    },
                ],
                ..FunctionIR::default()
            }],
            profile: None,
        };
        for kind in [
            crate::OpKind::CallFunc,
            crate::OpKind::CallGuarded,
            crate::OpKind::CallMethod,
        ] {
            super::validate_simple_ir(&call(kind, vec![Transferred, Transferred]))
                .expect("an ordinary source call adopts its callable and its argument");
        }
        for (kind, custody, expected) in [
            (
                crate::OpKind::CallFunc,
                vec![Borrowed, Transferred],
                "operand 0 custody Borrowed disagrees with its source call, which adopts it",
            ),
            (
                crate::OpKind::CallMethod,
                vec![Transferred, Borrowed],
                "operand 1 custody Borrowed disagrees with its source call, which adopts it",
            ),
            (
                crate::OpKind::CallLoadedMethod,
                vec![Transferred, Borrowed],
                "operand 1 custody Borrowed disagrees with its source call, which adopts it",
            ),
            (
                crate::OpKind::CallFunc,
                vec![Transferred],
                "names 1 entries for 2 positions",
            ),
            (
                crate::OpKind::CallFunc,
                vec![Borrowed, Borrowed],
                "transfers nothing",
            ),
            (
                crate::OpKind::InvokeFfi,
                vec![Borrowed, Transferred],
                "cannot carry argument_custody",
            ),
            (
                crate::OpKind::CallFunction,
                vec![Borrowed, Transferred],
                "cannot carry argument_custody",
            ),
        ] {
            let error = super::validate_simple_ir(&call(kind, custody)).unwrap_err();
            assert!(error.contains(expected), "{kind}: {error}");
        }
    }

    /// CALL adopts its callable, so a temporary bound method can go before its
    /// callee runs; CALL_FUNCTION_EX keeps its callable through the call. A
    /// builder call's callable custody follows its builder's call form.
    #[test]
    fn builder_call_callable_custody_follows_its_call_form() {
        use super::ParameterCustody::{Borrowed, Transferred};
        let bind = |form: Option<&str>, custody: Vec<super::ParameterCustody>| SimpleIR {
            functions: vec![FunctionIR {
                return_abi: crate::FunctionReturnAbi::Void,
                name: "caller".into(),
                params: vec!["callable".into()],
                ops: vec![
                    OpIR {
                        kind: crate::OpKind::CallargsNew,
                        s_value: form.map(str::to_string),
                        out: Some("builder".into()),
                        ..crate::OpIR::new(crate::OpKind::CallargsNew)
                    },
                    OpIR {
                        kind: crate::OpKind::CallBind,
                        args: Some(vec!["callable".into(), "builder".into()]),
                        out: Some("result".into()),
                        ..crate::OpIR::new(crate::OpKind::CallBind)
                    }
                    .with_cold(|cold| {
                        cold.argument_custody = Some(custody);
                    }),
                    OpIR {
                        kind: crate::OpKind::RetVoid,
                        ..crate::OpIR::new(crate::OpKind::RetVoid)
                    },
                ],
                ..FunctionIR::default()
            }],
            profile: None,
        };
        super::validate_simple_ir(&bind(None, vec![Transferred, Transferred]))
            .expect("an ordinary call adopts its callable");
        super::validate_simple_ir(&bind(Some("expanded"), vec![Borrowed, Transferred]))
            .expect("an expanded call borrows its callable");
        for (form, custody, expected) in [
            (
                None,
                vec![Borrowed, Transferred],
                "Stack call form requires callable custody Transferred",
            ),
            (
                Some("expanded"),
                vec![Transferred, Transferred],
                "Expanded call form requires callable custody Borrowed",
            ),
            (
                None,
                vec![Transferred, Borrowed],
                "operand 1 custody Borrowed disagrees with its source call, which adopts it",
            ),
        ] {
            let error = super::validate_simple_ir(&bind(form, custody)).unwrap_err();
            assert!(error.contains(expected), "{form:?}: {error}");
        }
    }

    #[test]
    fn direct_call_custody_equals_the_declared_parameter_custody() {
        use super::ParameterCustody::{Borrowed, Transferred};
        for kind in [crate::OpKind::Call, crate::OpKind::CallInternal] {
            let mut ir = extern_call_contract_ir(kind, true, 3);
            // The declaration takes over its second Python parameter. The
            // leading closure parameter is supplied by the callee itself.
            ir.functions[1].parameter_custody = vec![Borrowed, Borrowed, Transferred, Borrowed];
            let error = super::validate_program_transport_contract(&ir).unwrap_err();
            assert!(
                error.contains("operand 1 custody Borrowed disagrees"),
                "{kind}: {error}"
            );
            ir.functions[0].ops[0].cold_mut().argument_custody =
                Some(vec![Borrowed, Transferred, Borrowed]);
            super::validate_program_transport_contract(&ir)
                .expect("exact custody enters the raw entry");
            let encoded = serde_json::to_vec(&ir).unwrap();
            let decoded: SimpleIR =
                serde_json::from_slice(&encoded).expect("exact custody survives transport");
            assert_eq!(
                decoded.functions[0].ops[0].cold().argument_custody,
                ir.functions[0].ops[0].cold().argument_custody
            );
            ir.functions[0].ops[0].cold_mut().argument_custody =
                Some(vec![Transferred, Transferred, Borrowed]);
            let error = super::validate_program_transport_contract(&ir).unwrap_err();
            assert!(
                error.contains("operand 0 custody Transferred disagrees"),
                "{kind}: {error}"
            );
        }
        let mut guarded = extern_call_contract_ir(crate::OpKind::CallGuarded, false, 2);
        guarded.functions[1].parameter_custody = vec![Transferred, Borrowed, Borrowed];
        guarded.functions[0].ops[0].cold_mut().argument_custody =
            Some(vec![Transferred, Transferred, Transferred]);
        super::validate_program_transport_contract(&guarded)
            .expect("a guarded call's adoption is its own instruction fact");

        for has_closure in [false, true] {
            let mut ir = extern_call_contract_ir(crate::OpKind::CallGuarded, has_closure, 3);
            ir.functions[0].ops[0].proven_target = true;
            let mut parameters = vec![Borrowed, Transferred, Borrowed];
            if has_closure {
                parameters.insert(0, Borrowed);
            }
            ir.functions[1].parameter_custody = parameters;
            ir.functions[0].ops[0].cold_mut().argument_custody =
                Some(vec![Transferred, Transferred, Borrowed, Borrowed]);
            let error = super::validate_program_transport_contract(&ir)
                .expect_err("moving a transfer to a different parameter changes ownership");
            assert!(
                error.contains("operand 1 custody Transferred disagrees"),
                "{error}"
            );
            ir.functions[0].ops[0].cold_mut().argument_custody =
                Some(vec![Transferred, Borrowed, Transferred, Borrowed]);
            super::validate_program_transport_contract(&ir)
                .expect("the callable is captured and every Python argument matches");
        }

        let runtime = SimpleIR {
            functions: vec![FunctionIR {
                return_abi: crate::FunctionReturnAbi::Void,
                name: "caller".into(),
                params: vec!["value".into()],
                ops: vec![
                    OpIR {
                        kind: crate::OpKind::Call,
                        s_value: Some("molt_typing_get_origin".into()),
                        args: Some(vec!["value".into()]),
                        out: Some("result".into()),
                        ..crate::OpIR::new(crate::OpKind::Call)
                    }
                    .with_cold(|cold| {
                        cold.argument_custody = Some(vec![Transferred]);
                    }),
                    OpIR {
                        kind: crate::OpKind::RetVoid,
                        ..crate::OpIR::new(crate::OpKind::RetVoid)
                    },
                ],
                ..FunctionIR::default()
            }],
            profile: None,
        };
        let error = super::validate_program_transport_contract(&runtime).unwrap_err();
        assert!(error.contains("borrows its operands"), "{error}");
    }
}

#[cfg(test)]
mod op_layout_tests {
    use super::{OpCold, OpIR};
    use crate::OpKind;

    /// Every operation pays for its hot fields; a cold field costs one
    /// pointer until set (HF-887: 856 bytes per operation before the split
    /// of `runtime/molt-ir/op_fields.toml`, 272 after).
    #[test]
    fn an_operation_keeps_only_its_hot_fields_inline() {
        let size = std::mem::size_of::<OpIR>();
        assert!(
            size <= 272,
            "OpIR grew to {size} bytes; move rare fields cold"
        );
    }

    #[test]
    fn cold_storage_exists_only_while_a_cold_field_is_set() {
        let plain = OpIR::new(OpKind::Nop);
        assert!(plain.cold.is_none());
        let set = plain
            .clone()
            .with_cold(|cold| cold.task_kind = Some("t".into()));
        assert_eq!(set.cold().task_kind.as_deref(), Some("t"));
        assert!(set.cold.is_some());
        let cleared = set.clone().with_cold(|cold| cold.task_kind = None);
        assert!(cleared.cold.is_none(), "an emptied cold store is released");
        // An empty box and no box are the same operation.
        let mut boxed_empty = plain.clone();
        boxed_empty.cold = Some(Box::new(OpCold::EMPTY));
        assert_eq!(boxed_empty, plain);
        assert_ne!(set, plain);
    }

    #[test]
    fn a_cold_field_round_trips_through_the_flat_transport_map() {
        let op = OpIR::new(OpKind::FuncNew).with_cold(|cold| cold.task_closure_size = Some(24));
        let bytes = rmp_serde::to_vec_named(&op).unwrap();
        let back: OpIR = rmp_serde::from_slice(&bytes).unwrap();
        assert_eq!(back, op);
        let json = serde_json::to_value(&op).unwrap();
        assert_eq!(json["task_closure_size"], 24, "{json}");
        assert!(
            json.get("cold").is_none(),
            "the split never reaches the wire"
        );
        let duplicate = br#"{"kind":"nop","value":1,"value":2}"#;
        let error = serde_json::from_slice::<OpIR>(duplicate).unwrap_err();
        assert!(
            error.to_string().contains("duplicate field `value`"),
            "{error}"
        );
        let unknown = serde_json::from_slice::<OpIR>(br#"{"kind":"nop","cold":null}"#).unwrap_err();
        assert!(
            unknown.to_string().contains("unknown field `cold`"),
            "{unknown}"
        );
    }
}
