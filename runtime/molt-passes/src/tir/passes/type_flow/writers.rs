//! Special-method writers (design 78, section 5.14): for a class family `F`
//! and an operator method `m`, the ops that can write `m` into the namespace
//! of a class in `F`, or `__class__` on an instance of one.
//!
//! The lattice has three points, joined by union: `None` (no writer outside
//! the class bodies), `Known(ops)` and `Open(op)`, which absorbs the rest.
//! A writer set depends on no other writer set, so the fact is one fold over
//! the program's ops, beside `FieldFacts::solve`; it needs no fixpoint.
//!
//! No proof names a class object yet (`TirType::Class` is an instance), so a
//! constant-name store of `m` on any receiver writes every family. That is
//! sound and coarse. It is acceptable only while no consumer reads `None`:
//! the guarded operator site keeps its layout-version check whatever this
//! fact says. `ClassObject(ClassId)` on the exact proof makes it precise.
//!
//! The openers are the Python callback sites of `call_sites::visit_sites`,
//! the one authority for them, whose target is not a body of this module:
//! - a store or delete whose name is computed (`setattr` / `delattr`, or a
//!   name that is not constant, lowered to `SetAttrName` / `DelAttrName`);
//! - a native call;
//! - every other callback with no proven body: an unproven call, a dynamic
//!   builtin, an implicit special-method dispatch or a truth test. Any of them
//!   can reach a callable stored on a class, `setattr` included
//!   (`__setitem__ = setattr`), or `type.__setattr__` through a metaclass.
//!
//! Compiled bodies a callback site names are folded themselves, so their
//! writes count where they occur.

use std::collections::BTreeSet;

use molt_ir::python_builtin_callables_generated::python_builtin_callable;
use molt_ir::runtime_fn_generated::RuntimeFn;
use molt_ir::tir::blocks::BlockId;
use molt_ir::tir::names::TirNameInterner;
use molt_ir::tir::op_kinds_generated::OperatorSiteMethod;
use molt_ir::tir::ops::BuiltinCallTarget;
use molt_ir::{ClassId, FunctionSet, OpKind};

use crate::tir::call_sites::{CallEvent, CallSiteTarget, visit_sites};
use crate::tir::function::{TirFunction, TirModule};
use crate::tir::ops::{OpCode, TirOp};

use super::super::exact_receiver_fields::ExactMembers;
use super::fields::site;

/// The attribute whose store moves an instance to another class.
const CLASS_ATTRIBUTE: &str = "__class__";

/// One writer op: its body (an index into `TirModule::functions`), block and
/// position; position `ops.len()` is the block's terminator. The proven tier
/// names writers by this identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct WriterSite {
    body: usize,
    block: BlockId,
    op: usize,
}

/// Why a writer leaves the set open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum OpenReason {
    ComputedName,
    NativeCall,
    UnprovenCallback,
}

impl OpenReason {
    const ALL: &[Self] = &[Self::ComputedName, Self::NativeCall, Self::UnprovenCallback];

    fn describe(self) -> &'static str {
        match self {
            Self::ComputedName => "computed attribute name",
            Self::NativeCall => "native call",
            Self::UnprovenCallback => "callback with no proven body",
        }
    }

    /// Why the callback site `op` opens the set. The caller has already
    /// found that no body of this module is its target.
    fn of(op: &TirOp, names: &TirNameInterner) -> Self {
        let computed = matches!(op.origin, Some(OpKind::SetAttrName | OpKind::DelAttrName))
            || op
                .builtin_call(names)
                .is_some_and(|call| match call.target {
                    BuiltinCallTarget::Named(name) => {
                        python_builtin_callable(name).is_some_and(|spec| {
                            matches!(
                                spec.runtime,
                                RuntimeFn::SetAttrName | RuntimeFn::DelAttrName
                            )
                        })
                    }
                    BuiltinCallTarget::Dynamic(_) => false,
                });
        if computed {
            Self::ComputedName
        } else if op.opcode == OpCode::CallNative {
            Self::NativeCall
        } else {
            Self::UnprovenCallback
        }
    }
}

/// The writers of one (family, method) slot.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) enum Writers {
    #[default]
    None,
    Known(BTreeSet<WriterSite>),
    Open(WriterSite, OpenReason),
}

impl Writers {
    fn join_known(&mut self, site: WriterSite) {
        match self {
            Self::None => *self = Self::Known(BTreeSet::from([site])),
            Self::Known(sites) => {
                sites.insert(site);
            }
            Self::Open(..) => {}
        }
    }

    fn join_open(&mut self, site: WriterSite, reason: OpenReason) {
        if !matches!(self, Self::Open(..)) {
            *self = Self::Open(site, reason);
        }
    }
}

/// `SpecialWriters(F, m)` over the closed world. Attribution is global until
/// a class-object proof exists, so every family of a method holds the same
/// set; the key is still the family.
pub(super) struct SpecialWriters {
    families: Vec<ClassId>,
    /// Per method, in `OperatorSiteMethod::ALL` order.
    by_method: Vec<Writers>,
    /// Openers per reason, in `OpenReason::ALL` order.
    openers: Vec<usize>,
}

impl SpecialWriters {
    pub(super) fn solve(module: &TirModule, members: &ExactMembers) -> Self {
        let mut families: Vec<ClassId> = members.classes().collect();
        families.sort_unstable();
        let mut writers = Self {
            families,
            by_method: vec![Writers::None; OperatorSiteMethod::ALL.len()],
            openers: vec![0; OpenReason::ALL.len()],
        };
        let mut bodies = FunctionSet::with_capacity(module.table.len());
        for &id in &module.ids {
            bodies.insert(id);
        }
        for (body, func) in module.functions.iter().enumerate() {
            writers.fold_body(body, func, &bodies);
        }
        writers
    }

    fn open(&mut self, at: WriterSite, reason: OpenReason) {
        let slot = OpenReason::ALL
            .iter()
            .position(|&known| known == reason)
            .expect("every reason is listed");
        self.openers[slot] += 1;
        for writers in &mut self.by_method {
            writers.join_open(at, reason);
        }
    }

    fn fold_body(&mut self, body: usize, func: &TirFunction, bodies: &FunctionSet) {
        let names = func.names();
        visit_sites(func, |event| {
            match event {
                CallEvent::Operation {
                    position: (block, op),
                    op: tir_op,
                    site,
                } => {
                    let folded = match site.target {
                        CallSiteTarget::RuntimePrimitive => true,
                        CallSiteTarget::Direct(callee) => bodies.contains(callee),
                        CallSiteTarget::Opaque => false,
                    };
                    if !folded {
                        self.open(
                            WriterSite { body, block, op },
                            OpenReason::of(tir_op, names),
                        );
                    }
                }
                CallEvent::Terminator { block, .. } => {
                    let op = func.block(block).ops.len();
                    self.open(WriterSite { body, block, op }, OpenReason::UnprovenCallback);
                }
                CallEvent::PollReference(_) => {}
            }
            false
        });
        // The method names, interned once per body; a body that never
        // interned a name has no constant store of it.
        let methods: Vec<_> = OperatorSiteMethod::ALL
            .iter()
            .map(|method| method.special_name().and_then(|name| names.find(name)))
            .collect();
        let class_attribute = names.find(CLASS_ATTRIBUTE);
        let mut blocks: Vec<_> = func.block_ids().collect();
        blocks.sort_unstable();
        for block in blocks {
            for (index, op) in func.block(block).ops.iter().enumerate() {
                let at = WriterSite {
                    body,
                    block,
                    op: index,
                };
                if !matches!(op.opcode, OpCode::StoreAttr | OpCode::DelAttr) {
                    continue;
                }
                let Some(name) = op.name_id() else {
                    continue;
                };
                if Some(name) == class_attribute {
                    for writers in &mut self.by_method {
                        writers.join_known(at);
                    }
                    continue;
                }
                for (writers, method) in self.by_method.iter_mut().zip(&methods) {
                    if *method == Some(name) {
                        writers.join_known(at);
                    }
                }
            }
        }
    }

    /// The diagnostic view: per method, the state its families hold and the
    /// writer that decided it (call_anatomy 4.5a), with the openers counted
    /// by reason.
    pub(super) fn report(
        &self,
        module: &TirModule,
        members: &ExactMembers,
        report: &mut Vec<String>,
    ) {
        let name_of = |at: WriterSite| {
            let func = &module.functions[at.body];
            func.block(at.block).ops.get(at.op).map_or_else(
                || format!("{} block {} terminator", func.name, at.block.0),
                |op| format!("{} block {} op {}", site(func, op), at.block.0, at.op),
            )
        };
        let counts = OpenReason::ALL
            .iter()
            .zip(&self.openers)
            .map(|(reason, count)| format!("{} {count}", reason.describe()))
            .collect::<Vec<_>>()
            .join(", ");
        let families = self.families.len();
        let first = self
            .families
            .first()
            .map_or("none", |&class| members.definition(class));
        for (method, writers) in OperatorSiteMethod::ALL.iter().zip(&self.by_method) {
            let name = method.special_name().unwrap_or("?");
            let state = match writers {
                Writers::None => "none: no writer outside the class bodies".to_owned(),
                Writers::Known(sites) => format!(
                    "known: {} writer(s), first {}",
                    sites.len(),
                    sites.first().map_or_else(String::new, |&at| name_of(at)),
                ),
                Writers::Open(at, reason) => {
                    format!("open: {} at {}", reason.describe(), name_of(*at))
                }
            };
            report.push(format!(
                "[type-flow-guard] {name}: {families} family(ies) the frontend closes (first {first}) are {state}; a builtin type has no writer (immutable), so its site record carries no version; openers: {counts}",
            ));
        }
    }
}
