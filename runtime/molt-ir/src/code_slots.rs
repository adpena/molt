//! Program-owned bindings for stable compiled-code symbols.
//!
//! Function bodies carry symbols; only the final program assigns dense runtime
//! indices. Cached object jobs import these bindings without carrying their
//! application-specific values. Class statement symbols (HF-220) share this
//! index space: a statement's slot is the identity its classes carry.

use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer, Serialize};

use crate::FunctionIR;
use crate::ir_schema::{FunctionOpShapeDiagnostic, OpShapeDiagnostic, OpShapeViolation};

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct CodeSlotBindings(BTreeMap<String, u64>);

/// The program-owned slots used by one operation. The declaration and count
/// checks can be composed without reopening the body that produced them.
#[derive(Clone, Debug)]
pub(crate) struct CodeSlotUse {
    index: usize,
    kind: crate::OpKind,
    class: Option<String>,
    code: Option<Option<String>>,
    count: Option<Option<i64>>,
}

impl CodeSlotUse {
    pub(crate) fn of(index: usize, op: &crate::OpIR) -> Option<Self> {
        let class = op.cold().class_definition.as_ref();
        let code = op.kind.program_slot_kind() == Some(ProgramSlotKind::Code);
        let count =
            crate::runtime_fn_generated::code_slot_prefix(op.kind) == Some(CodeSlotPrefix::Count);
        if class.is_none() && !code && !count {
            return None;
        }
        Some(Self {
            index,
            kind: op.kind,
            class: class.cloned(),
            code: code.then(|| op.s_value.clone()),
            count: count.then_some(op.value),
        })
    }

    pub(crate) fn retained_bytes(&self) -> usize {
        self.class.as_ref().map_or(0, String::capacity)
            + self
                .code
                .as_ref()
                .and_then(Option::as_ref)
                .map_or(0, String::capacity)
    }
}

impl TryFrom<BTreeMap<String, u64>> for CodeSlotBindings {
    type Error = String;

    fn try_from(bindings: BTreeMap<String, u64>) -> Result<Self, Self::Error> {
        let mut occupied = vec![false; bindings.len()];
        for (symbol, index) in &bindings {
            if symbol.is_empty() {
                return Err("compiled code slot requires a nonempty owner symbol".into());
            }
            let slot = usize::try_from(*index)
                .ok()
                .and_then(|index| occupied.get_mut(index))
                .ok_or_else(|| {
                    format!("compiled code slot `{symbol}` index {index} is not dense")
                })?;
            if std::mem::replace(slot, true) {
                return Err(format!(
                    "compiled code slot index {index} has multiple owners"
                ));
            }
        }
        Ok(Self(bindings))
    }
}

impl<'de> Deserialize<'de> for CodeSlotBindings {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Self::try_from(BTreeMap::<String, u64>::deserialize(deserializer)?)
            .map_err(serde::de::Error::custom)
    }
}

impl CodeSlotBindings {
    /// Give each owner that `uses` names its dense index, by the order of text.
    pub(crate) fn number<'a>(uses: impl Iterator<Item = &'a CodeSlotUse>) -> Result<Self, String> {
        let mut owners = BTreeMap::new();
        let mut installs = 0;
        for site in uses {
            installs += usize::from(site.kind == crate::OpKind::CodeSlotSet);
            for owner in site.class.iter().chain(site.code.iter().flatten()) {
                if !owners.contains_key(owner) {
                    owners.insert(owner.clone(), 0);
                }
            }
        }
        if installs > owners.len() {
            return Err("duplicate code slot definitions".into());
        }
        for (index, slot) in owners.values_mut().enumerate() {
            *slot = index as u64;
        }
        Self::try_from(owners)
    }

    pub fn resolve(&self, symbol: &str) -> Result<u64, String> {
        self.0
            .get(symbol)
            .copied()
            .ok_or_else(|| format!("compiled code slot `{symbol}` has no program binding"))
    }

    /// The program slot of the class statement a stamp or layout guard names
    /// (HF-220), for targets that resolve bindings at compile time.
    pub fn resolve_class_definition(&self, op: &crate::OpIR) -> Result<u64, String> {
        let symbol = op
            .cold()
            .class_definition
            .as_deref()
            .ok_or_else(|| format!("`{}` names no class statement", op.kind))?;
        self.resolve(symbol)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, u64)> {
        self.0
            .iter()
            .map(|(symbol, index)| (symbol.as_str(), *index))
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Validate the actual program once, before pruning, batching or emission.
    /// Unused bindings remain valid after dead-function elimination.
    pub fn validate_functions(
        &self,
        functions: &[FunctionIR],
    ) -> Result<(), FunctionOpShapeDiagnostic> {
        for function in functions {
            for (op_index, op) in function.ops.iter().enumerate() {
                if let Some(requirement) = CodeSlotUse::of(op_index, op) {
                    self.validate_use(&function.name, &requirement)?;
                }
            }
        }
        Ok(())
    }

    pub(crate) fn validate_use(
        &self,
        function: &str,
        requirement: &CodeSlotUse,
    ) -> Result<(), FunctionOpShapeDiagnostic> {
        let violation = if requirement
            .class
            .as_deref()
            .is_some_and(|symbol| !self.0.contains_key(symbol))
        {
            OpShapeViolation::UnboundClassDefinition
        } else if requirement.code.as_ref().is_some_and(|code| {
            code.as_deref()
                .is_none_or(|symbol| !self.0.contains_key(symbol))
        }) {
            OpShapeViolation::UnboundCodeSlot
        } else if let Some(actual) = requirement.count
            && actual != i64::try_from(self.len()).ok()
        {
            OpShapeViolation::CodeSlotCount {
                expected: self.len(),
                actual,
            }
        } else {
            return Ok(());
        };
        Err(FunctionOpShapeDiagnostic {
            function: function.to_owned(),
            op_index: requirement.index,
            shape: OpShapeDiagnostic {
                family: if violation == OpShapeViolation::UnboundClassDefinition {
                    "class_layout"
                } else {
                    "code_metadata"
                },
                kind: requirement.kind.to_string(),
                violation,
            },
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProgramSlotKind {
    Code,
    Module,
}

/// A raw word before the borrowed object arguments. Only the program
/// owns slot numbering. Never derive the slot from the function position.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodeSlotPrefix {
    Count,
    Slot,
}

#[derive(Clone, Copy, Debug)]
pub enum CodeSlotWord<'a> {
    Count(u64),
    Slot(&'a str),
}

impl crate::tir::ops::TirOp {
    pub fn code_slot_call<'a>(
        &self,
        names: &'a crate::tir::names::TirNameInterner,
    ) -> Option<(crate::runtime_fn_generated::RuntimeFn, CodeSlotWord<'a>)> {
        use crate::runtime_fn_generated::{code_slot_prefix, preserved_op_runtime_fn};
        use crate::tir::ops::{OpCode, OpPayload};
        if self.opcode != OpCode::Copy {
            return None;
        }
        let kind = self.origin?;
        let prefix = code_slot_prefix(kind)?;
        let function = preserved_op_runtime_fn(kind)?;
        if self.operands.len() + 1 != function.params() {
            return None;
        }
        let word = match prefix {
            CodeSlotPrefix::Count => {
                let OpPayload::CodeSlotCount(count) = self.payload else {
                    return None;
                };
                CodeSlotWord::Count(count)
            }
            CodeSlotPrefix::Slot => CodeSlotWord::Slot(self.name(names)?),
        };
        Some((function, word))
    }
}

impl crate::OpKind {
    pub const fn program_slot_kind(self) -> Option<ProgramSlotKind> {
        match self {
            Self::TraceEnterSlot => Some(ProgramSlotKind::Code),
            _ if matches!(
                crate::runtime_fn_generated::code_slot_prefix(self),
                Some(CodeSlotPrefix::Slot)
            ) =>
            {
                Some(ProgramSlotKind::Code)
            }
            Self::ModuleSlot | Self::StaticCellBase => Some(ProgramSlotKind::Module),
            _ => None,
        }
    }
}

/// The data symbol holding a stateful poll's frame byte size: one
/// target-native `i64` that the object compiling the poll defines, after the
/// coroutine frame split (`molt-passes` `frame_split`) placed every value live
/// across a suspension past the frontend's layout. Task constructors load it,
/// so no constructor needs the poll's body and separately compiled objects
/// agree through the linker. The owner is hex-encoded like a program slot's.
pub fn stateful_frame_size_symbol(poll: &str) -> String {
    format!(
        "__molt_frame_size_{}",
        crate::content_digest::bytes_to_lower_hex(poll.as_bytes())
    )
}

/// The two operands a constructor will publish together. A runtime poll has a
/// manifest key and fixed layout. A compiled poll has a code relocation and a
/// frame-size word defined by its provider, even in a different object.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskPoll<C> {
    RuntimeKey(u64),
    Compiled(C),
}

impl<C> TaskPoll<C> {
    pub fn from_targets(
        compiled: Option<C>,
        runtime: Option<crate::runtime_fn_generated::RuntimeFn>,
    ) -> Option<Self> {
        match (compiled, runtime) {
            (Some(target), None) => Some(Self::Compiled(target)),
            (None, Some(entry)) => entry.poll_key().map(Self::RuntimeKey),
            _ => None,
        }
    }

    /// The compiled arm emits both relocations at the same placement. A
    /// runtime constructor has no dependency on any provider data symbol.
    pub fn operands<B, W>(
        self,
        builder: &mut B,
        layout_bytes: i64,
        constant: impl Fn(&mut B, u64) -> W,
        compiled: impl FnOnce(&mut B, C) -> (W, W),
    ) -> (W, W) {
        match self {
            Self::RuntimeKey(key) => {
                let size = u64::try_from(layout_bytes).expect("negative task layout");
                (constant(builder, key), constant(builder, size))
            }
            Self::Compiled(target) => compiled(builder, target),
        }
    }
}

/// Collision-free, target-independent immutable binding symbols. Domains and
/// UTF-8 owners remain distinct; no hash or punctuation replacement can alias.
pub fn program_slot_symbol(kind: ProgramSlotKind, owner: &str) -> String {
    let domain = match kind {
        ProgramSlotKind::Code => "code",
        ProgramSlotKind::Module => "module",
    };
    format!(
        "__molt_{domain}_slot_{}",
        crate::content_digest::bytes_to_lower_hex(owner.as_bytes())
    )
}

/// The writable data symbol of a cell-eligible module's static cell block
/// (call_anatomy.md 4.5a): one word per layout name, initially unbound,
/// defined once in the program object and imported by every function object.
pub fn static_cell_block_symbol(module: &str) -> String {
    format!(
        "__molt_static_cells_{}",
        crate::content_digest::bytes_to_lower_hex(module.as_bytes())
    )
}

/// The writable data symbol of a literal's cell (call_anatomy.md 4.9): one
/// word per (kind, payload), private to the object that evaluates it and zero
/// until the literal's first evaluation fills it. `kind` is the cell's
/// `molt_codegen_abi::literal_cell::LiteralKind` word; the payload names the
/// cell by digest, so an object holds one cell per distinct literal.
pub fn literal_cell_symbol(kind: u64, payload: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(payload);
    format!(
        "__molt_literal_{kind}_{}",
        crate::content_digest::bytes_to_lower_hex(&digest[..16])
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binding_admission_requires_unique_dense_indices() {
        for source in [
            r#"{"a":1}"#,
            r#"{"a":0,"b":0}"#,
            r#"{"":0}"#,
            r#"{"a":-1}"#,
            r#"{"a":18446744073709551615}"#,
        ] {
            assert!(serde_json::from_str::<CodeSlotBindings>(source).is_err());
        }
        let bindings: CodeSlotBindings = serde_json::from_str(r#"{"b":0,"a":1}"#).unwrap();
        assert_eq!(bindings.resolve("a"), Ok(1));
        assert_eq!(bindings.resolve("b"), Ok(0));
        assert!(bindings.resolve("absent").is_err());
        assert_eq!(
            serde_json::to_string(&bindings).unwrap(),
            r#"{"a":1,"b":0}"#
        );
    }

    #[test]
    fn program_bindings_admit_unused_owners_and_diagnose_each_missing_reference() {
        let bindings: CodeSlotBindings = serde_json::from_str(r#"{"unused":0,"owner":1}"#).unwrap();
        for kind in [crate::OpKind::CodeSlotSet, crate::OpKind::TraceEnterSlot] {
            let mut function = FunctionIR {
                name: "owner".into(),
                ops: vec![crate::OpIR {
                    kind,
                    s_value: Some("owner".into()),
                    args: (kind == crate::OpKind::CodeSlotSet)
                        .then(|| vec!["code".into(), "globals".into()]),
                    ..crate::OpIR::new(kind)
                }],
                ..Default::default()
            };
            bindings
                .validate_functions(std::slice::from_ref(&function))
                .unwrap();
            function.ops[0].s_value = Some("absent".into());
            let error = bindings.validate_functions(&[function]).unwrap_err();
            assert_eq!(error.function, "owner");
            assert_eq!(error.op_index, 0);
            assert_eq!(error.shape.kind, kind.as_str());
            assert_eq!(error.shape.violation, OpShapeViolation::UnboundCodeSlot);
        }
        for kind in [
            crate::OpKind::ClassSetDefinition,
            crate::OpKind::GuardLayout,
        ] {
            let mut function = FunctionIR {
                name: "owner".into(),
                ops: vec![
                    crate::OpIR {
                        kind,
                        ..crate::OpIR::new(kind)
                    }
                    .with_cold(|cold| {
                        cold.class_definition = Some("owner".into());
                    }),
                ],
                ..Default::default()
            };
            bindings
                .validate_functions(std::slice::from_ref(&function))
                .unwrap();
            function.ops[0].cold_mut().class_definition = Some("class:absent:P".into());
            let error = bindings.validate_functions(&[function]).unwrap_err();
            assert_eq!(error.shape.family, "class_layout");
            assert_eq!(error.shape.kind, kind.as_str());
            assert_eq!(
                error.shape.violation,
                OpShapeViolation::UnboundClassDefinition
            );
        }
        for count in [None, Some(0), Some(1), Some(2), Some(3)] {
            let functions = [FunctionIR {
                name: "molt_main".into(),
                ops: vec![crate::OpIR {
                    kind: crate::OpKind::CodeSlotsInit,
                    value: count,
                    ..crate::OpIR::new(crate::OpKind::CodeSlotsInit)
                }],
                ..Default::default()
            }];
            let result = bindings.validate_functions(&functions);
            if count == Some(2) {
                result.unwrap();
            } else {
                assert_eq!(
                    result.unwrap_err().shape.violation,
                    OpShapeViolation::CodeSlotCount {
                        expected: 2,
                        actual: count
                    }
                );
            }
        }
    }

    #[test]
    fn linkage_names_preserve_distinct_owner_bytes() {
        assert_ne!(
            program_slot_symbol(ProgramSlotKind::Code, "pkg"),
            program_slot_symbol(ProgramSlotKind::Module, "pkg")
        );
        assert_ne!(
            program_slot_symbol(ProgramSlotKind::Code, "a.b"),
            program_slot_symbol(ProgramSlotKind::Code, "a_b")
        );
        assert_ne!(
            program_slot_symbol(ProgramSlotKind::Code, "é"),
            program_slot_symbol(ProgramSlotKind::Code, "e")
        );
        assert_eq!(
            program_slot_symbol(ProgramSlotKind::Code, "a.b"),
            "__molt_code_slot_612e62"
        );
    }

    #[test]
    fn a_task_constructor_uses_the_poll_providers_size() {
        use crate::runtime_fn_generated::RuntimeFn;
        let compiled = crate::FunctionId::from_index(4);
        let operands = |target: TaskPoll<crate::FunctionId>| {
            target.operands(
                &mut (),
                40,
                |(), bits| bits,
                |(), id| {
                    assert_eq!(id, compiled);
                    (0x3000, 72)
                },
            )
        };
        let runtime = RuntimeFn::AsyncSleepPoll;
        assert_eq!(
            operands(TaskPoll::from_targets(None, Some(runtime)).unwrap()),
            (runtime.poll_key().unwrap(), 40)
        );
        assert_eq!(
            operands(TaskPoll::from_targets(Some(compiled), None).unwrap()),
            (0x3000, 72)
        );
        assert_eq!(TaskPoll::from_targets(Some(compiled), Some(runtime)), None);
        assert_eq!(
            TaskPoll::<crate::FunctionId>::from_targets(None, Some(RuntimeFn::Add)),
            None
        );
    }
}
