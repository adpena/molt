//! The linkage ABI of a compiled function: one row per defined function,
//! frozen from its FunctionIR before the function set is partitioned into
//! independently compiled objects. Providers and consumers read the same row;
//! neither reconstructs a machine signature from its local body subset. The
//! late lowering stage of TIR reads it to admit a guarded direct call
//! (HF-821 D4).

use crate::tir::types::TirType;

/// Whether a machine return value can be consumed before checking pending
/// exception state. A success-only slot carries an inert value on unwind.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub enum ReturnAvailability {
    #[default]
    EveryExit,
    SuccessOnly,
    /// Minted after this object validates a digest-bound private entry. Serialized
    /// jobs can request validation but cannot supply the resulting capability.
    #[serde(skip)]
    CertifiedProgramEntry,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct NativeFunctionLinkageAbi {
    /// Target-neutral source ABI frozen from the owning FunctionIR before
    /// partitioning. Consumer declarations must match it exactly.
    pub source_signature: crate::ir::ExternFunctionSignature,
    /// Entry parameter custody frozen with the source signature (design 20
    /// §1.6). A consumer declaration must carry it exactly, so a caller in one
    /// object adopts precisely what the entry in another takes over.
    pub parameter_custody: Vec<crate::ir::ParameterCustody>,
    /// Exact machine-carrier types frozen before the function set is split
    /// into independently compiled objects.
    pub param_types: Vec<TirType>,
    /// `None` is a true native-void ABI. `Some` is the exact return carrier.
    pub return_type: Option<TirType>,
    #[serde(default)]
    pub return_availability: ReturnAvailability,
}

/// The machine carriers of a compiled entry. A declaration of it needs no more,
/// so each back end makes its signature from these.
#[derive(Clone, Copy, Debug)]
pub struct EntryCarriers<'a> {
    pub params: &'a [TirType],
    /// `None` is a true native-void ABI.
    pub result: Option<&'a TirType>,
}

impl EntryCarriers<'static> {
    /// The entry that `row` relocates. The registry calls it through this
    /// contract, so an object that holds no body of it still declares it
    /// exactly: a module body has no operand and no result, and an extension
    /// takes its spec and its module and gives a module, all boxed.
    pub fn of_initializer(row: &crate::ir::ModuleRegistryRowIR) -> Self {
        static EXTENSION: [TirType; 2] = [TirType::DynBox, TirType::DynBox];
        if row.extension {
            Self {
                params: &EXTENSION,
                result: Some(&EXTENSION[0]),
            }
        } else {
            Self {
                params: &[],
                result: None,
            }
        }
    }
}

impl NativeFunctionLinkageAbi {
    pub fn carriers(&self) -> EntryCarriers<'_> {
        EntryCarriers {
            params: &self.param_types,
            result: self.return_type.as_ref(),
        }
    }

    /// The ABI that a declaration alone proves. A carrier is the choice of the
    /// body that provides a parameter or a result. A function with neither, as
    /// a module initializer, leaves its provider no choice. The declaration of
    /// any other one has no ABI, so its provider must freeze it.
    pub fn of_declaration(function: &crate::FunctionIR) -> Option<Self> {
        let source_signature = function.extern_signature().ok()?;
        (source_signature.arity == 0 && !source_signature.returns_value).then(|| Self {
            source_signature,
            parameter_custody: function.parameter_custody.clone(),
            param_types: Vec::new(),
            return_type: None,
            return_availability: ReturnAvailability::EveryExit,
        })
    }

    pub fn checked_raw_return(&self) -> bool {
        self.return_availability != ReturnAvailability::EveryExit
    }

    pub fn certified_program_entry(&self) -> bool {
        self.return_availability == ReturnAvailability::CertifiedProgramEntry
    }

    pub fn set_checked_raw_return(&mut self, carrier: TirType) {
        assert!(self.source_signature.returns_value && carrier.is_numeric());
        self.return_type = Some(carrier);
        self.return_availability = ReturnAvailability::SuccessOnly;
    }
}

/// The source signature of every function a document defines or declares,
/// indexed by its `FunctionId` (HF-847 slice 1). The late lowering stage reads
/// a guarded call target's arity and closure from it; the backend driver
/// computes it from the document before the TIR pipeline runs.
pub type FunctionSignatures = Vec<crate::ir::ExternFunctionSignature>;

/// The signature of every row of `functions`, in id order.
pub fn document_signatures(functions: &[crate::FunctionIR]) -> FunctionSignatures {
    functions
        .iter()
        .map(|function| {
            function
                .function_signature()
                .unwrap_or_else(|error| panic!("invalid function signature: {error}"))
        })
        .collect()
}
