//! Field facts: a field's type is the join of every store the program makes
//! to it (design 78, section 3.3; hotcode design 2, section 3).
//!
//! `FieldFact(C, offset)` joins, over every writer in the closed world, the
//! exact type of the value stored into that field of an instance of exactly
//! class `C`. A field read on an exact receiver of `C` then carries the fact
//! as its exact result proof, which the exact solver and every scalar
//! consumer read (`exact_result_proof`).
//!
//! The writers and what each contributes:
//!
//! - a fixed-offset store on a receiver the exact solver proves is `C`
//!   contributes the exact type of its value (`DynBox` when none);
//! - a fixed-offset store on any other receiver may write that offset of any
//!   class, so the offset keeps no fact;
//! - a named attribute store or delete (`set_attr_generic_*`,
//!   `guarded_field_set`, `del_attr*`) writes that name of the receiver's
//!   class when the solver proves it, else of any class;
//! - every writer the backend cannot attribute to a field (a computed name, a
//!   `setattr` or `object.__setattr__` call, a `__dict__` or `__class__`
//!   replacement, `copy` or `pickle` state, native code, a class or instance
//!   reaching code the analysis cannot follow) refuses the class's
//!   initializer row in the frontend (`PythonSourceDemands.resolved_initializers`),
//!   so its `__init__` carries no `entries_resolved` and the class keeps no
//!   fact.
//!
//! A body whose `entries_resolved` holds and that no call names runs for no
//! caller: the frontend proved every construction enters the initializer
//! directly, and type flow retargeted or inlined each one. Its generic
//! stores join nothing. Every other body joins, the generic origin of a
//! specialized clone included.
//!
//! A field that keeps no fact says why in the type-flow report (call_anatomy
//! 4.5a: a lost fact names the writer or entry that refused it).

use std::collections::BTreeSet;

use molt_ir::deterministic_hash::{HashMap, HashSet};
use molt_ir::tir::names::TirNameId;
use molt_ir::{ClassId, FunctionId, OpKind};

use crate::tir::function::{TirFunction, TirModule};
use crate::tir::ops::{OpCode, TirOp};
use crate::tir::type_refine::{ExactSeeds, solve_exact_scalars};
use crate::tir::types::TirType;
use crate::tir::values::ValueId;

use super::super::exact_receiver_fields::ExactMembers;

type Field = (ClassId, i64);

/// Per class, the exact types of values its fields hold and the first refusal
/// that prevents a class-wide proof. A field with no writer holds None here.
pub type ClassFields = HashMap<ClassId, Result<Vec<Option<TirType>>, FieldRefusal>>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FieldRefusal {
    UnattributedStore { site: String },
    NamedWriter { site: String },
    UnattributedNamedWriter { site: String, name: String },
    ConflictingStoreType { site: String },
    DifferentInitializers,
    ConstructionWithoutInitializer,
    MissingInitializer,
    ExternalInitializer,
    UnresolvedInitializerEntries,
    MissingField,
    MissingSlots,
    InexactStore,
    NoWriter,
}

impl std::fmt::Display for FieldRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnattributedStore { site } => write!(
                f, "{site} stores at this offset of an instance of no proven class"
            ),
            Self::NamedWriter { site } => write!(f, "{site} writes the attribute by name"),
            Self::UnattributedNamedWriter { site, name } => write!(
                f, "{site} writes `{name}` on an instance of no proven class"
            ),
            Self::ConflictingStoreType { site } => {
                write!(f, "{site} stores a value of another type")
            }
            Self::DifferentInitializers => f.write_str("the class's constructions name different initializers"),
            Self::ConstructionWithoutInitializer => f.write_str("a construction of the class names no initializer"),
            Self::MissingInitializer => f.write_str("no `__init__` an exact instance selects records its entries"),
            Self::ExternalInitializer => f.write_str("the initializer links from another object"),
            Self::UnresolvedInitializerEntries => f.write_str(
                "a writer or entry the backend cannot see refused the initializer (see the constructor diagnostics)"
            ),
            Self::MissingField => f.write_str("the class statement records no such field"),
            Self::MissingSlots => f.write_str("the class statement records no field slots"),
            Self::InexactStore => f.write_str("a writer stores a value of no exact type"),
            Self::NoWriter => f.write_str("no store writes the field"),
        }
    }
}

/// Whether `ty` names one exact Python type a field read may carry: an
/// exact scalar, a class statement's instance, or the outer kind of an exact
/// builtin list, tuple, dict or set (never a subclass).
fn exact_field_type(ty: &TirType) -> bool {
    matches!(
        ty,
        TirType::I64
            | TirType::BigInt
            | TirType::Bool
            | TirType::F64
            | TirType::Str
            | TirType::None
            | TirType::Class(_)
    ) || ty.exact_container_outer().as_ref() == Some(ty)
}

fn exact_facts(func: &TirFunction) -> HashMap<ValueId, TirType> {
    solve_exact_scalars(
        func,
        ExactSeeds {
            params: &func.exact_param_types,
            call_results: None,
        },
    )
}

pub(super) fn site(func: &TirFunction, op: &TirOp) -> String {
    op.source_site().map_or_else(
        || func.name.clone(),
        |site| format!("{}:{}", func.name, site.line),
    )
}

/// The join of every attributable writer, and the first writer that lost
/// each field, offset or name its fact.
#[derive(Default)]
struct Joins {
    facts: HashMap<Field, TirType>,
    lost: HashMap<Field, FieldRefusal>,
    lost_offsets: HashMap<i64, FieldRefusal>,
    lost_names: HashMap<TirNameId, FieldRefusal>,
}

impl Joins {
    fn store(&mut self, field: Field, ty: TirType, writer: impl FnOnce() -> String) {
        let ty = if exact_field_type(&ty) {
            ty
        } else {
            TirType::DynBox
        };
        let joined = match self.facts.get(&field) {
            Some(previous) => previous.meet(&ty),
            None => ty,
        };
        if !exact_field_type(&joined) {
            self.lost
                .entry(field)
                .or_insert_with(|| FieldRefusal::ConflictingStoreType { site: writer() });
        }
        self.facts.insert(field, joined);
    }

    fn join_body(&mut self, func: &TirFunction, members: &ExactMembers) {
        let writes = |op: &TirOp| matches!(op.opcode, OpCode::StoreAttr | OpCode::DelAttr);
        if !func.blocks().flat_map(|b| &b.ops).any(writes) {
            return;
        }
        let exact = exact_facts(func);
        let class_of = |value: &ValueId| match exact.get(value) {
            Some(TirType::Class(class)) => Some(*class),
            _ => None,
        };
        let mut blocks: Vec<_> = func.block_ids().collect();
        blocks.sort_unstable();
        for block in blocks {
            for op in func.block(block).ops.iter().filter(|op| writes(op)) {
                if op.opcode == OpCode::StoreAttr && op.origin == Some(OpKind::Store) {
                    let (Some(offset), [receiver, value]) =
                        (op.field_offset(), op.operands.as_slice())
                    else {
                        continue;
                    };
                    match class_of(receiver) {
                        Some(class) => {
                            let ty = exact.get(value).cloned().unwrap_or(TirType::DynBox);
                            if ty != TirType::Never {
                                self.store((class, offset), ty, || site(func, op));
                            }
                        }
                        None => {
                            self.lost_offsets.entry(offset).or_insert_with(|| {
                                FieldRefusal::UnattributedStore {
                                    site: site(func, op),
                                }
                            });
                        }
                    }
                    continue;
                }
                if matches!(op.origin, Some(OpKind::SetAttrName | OpKind::DelAttrName)) {
                    // A computed name: the frontend refuses every class whose
                    // instance it may reach (module docs).
                    continue;
                }
                let Some(name) = op
                    .name_id()
                    .and_then(|name| members.scope_name(name, func.names()))
                else {
                    continue;
                };
                let receiver = op.operands.first().and_then(class_of);
                match receiver.and_then(|class| {
                    Some((class, *members.field_slots().get(&class)?.get(&name)?))
                }) {
                    Some(field) => {
                        self.lost
                            .entry(field)
                            .or_insert_with(|| FieldRefusal::NamedWriter {
                                site: site(func, op),
                            });
                    }
                    None if receiver.is_none() => {
                        self.lost_names.entry(name).or_insert_with(|| {
                            FieldRefusal::UnattributedNamedWriter {
                                site: site(func, op),
                                name: members.names().resolve(name).to_owned(),
                            }
                        });
                    }
                    None => {}
                }
            }
        }
    }
}

/// Every field's fact over the closed world: the join of its writers, or the
/// first writer or entry that lost it.
pub(in crate::tir) struct FieldFacts {
    closed: HashMap<ClassId, Result<(), FieldRefusal>>,
    joins: Joins,
    names: HashMap<Field, TirNameId>,
}

impl FieldFacts {
    /// Join every attributable writer of `module` (module docs).
    pub(super) fn solve(module: &TirModule, members: &ExactMembers) -> Self {
        let slots = members.field_slots();
        let body_index = module.body_index();
        // A function object's creation is no entry: only a call runs the body.
        // Neither is an allocation naming the initializer its site inlined.
        let mut entered: HashSet<FunctionId> = HashSet::default();
        for op in module
            .functions
            .iter()
            .flat_map(|func| func.blocks().flat_map(|b| &b.ops))
        {
            if let Some(callee) = op.callee
                && !matches!(op.origin, Some(OpKind::FuncNew | OpKind::FuncNewClosure))
                && !matches!(
                    op.opcode,
                    OpCode::ObjectNewBound | OpCode::ObjectAllocPlanned
                )
            {
                entered.insert(callee);
            }
        }
        // A class whose methods publish no exact `__init__` entry still names
        // its initializer at every inline construction (the allocation's
        // callee); the sites must agree.
        let mut constructed: HashMap<ClassId, Result<FunctionId, FieldRefusal>> =
            HashMap::default();
        for op in module
            .functions
            .iter()
            .flat_map(|func| func.blocks().flat_map(|b| &b.ops))
            .filter(|op| {
                matches!(
                    op.opcode,
                    OpCode::ObjectNewBound | OpCode::ObjectAllocPlanned
                )
            })
        {
            let Some(definition) = &op.routing().class_definition else {
                continue;
            };
            let site = op
                .callee
                .ok_or(FieldRefusal::ConstructionWithoutInitializer);
            constructed
                .entry(definition.id())
                .and_modify(|agreed| {
                    if *agreed != site {
                        *agreed = Err(FieldRefusal::DifferentInitializers);
                    }
                })
                .or_insert(site);
        }
        let closed = |class: ClassId| -> Result<(), FieldRefusal> {
            let initializer = match members.initializer(class) {
                Some(initializer) => initializer,
                None => constructed
                    .get(&class)
                    .cloned()
                    .unwrap_or(Err(FieldRefusal::MissingInitializer))?,
            };
            let body = body_index
                .get(initializer.index())
                .copied()
                .flatten()
                .ok_or(FieldRefusal::ExternalInitializer)?;
            if module.functions[body].entries_resolved() {
                Ok(())
            } else {
                Err(FieldRefusal::UnresolvedInitializerEntries)
            }
        };
        let closed: HashMap<ClassId, Result<(), FieldRefusal>> =
            slots.keys().map(|&class| (class, closed(class))).collect();
        let mut joins = Joins::default();
        if !slots.is_empty() {
            for (func, id) in module.functions.iter().zip(&module.ids) {
                if func.entries_resolved() && !entered.contains(id) {
                    continue;
                }
                joins.join_body(func, members);
            }
        }
        let names = slots
            .iter()
            .flat_map(|(&class, fields)| {
                fields
                    .iter()
                    .map(move |(&name, &offset)| ((class, offset), name))
            })
            .collect();
        Self {
            closed,
            joins,
            names,
        }
    }

    /// The exact type every value stored into `field` has: `Ok(None)` when no
    /// writer stores one, so the field only ever holds the missing word.
    fn stored_type(&self, field: Field) -> Result<Option<TirType>, FieldRefusal> {
        let name = self.names.get(&field).ok_or(FieldRefusal::MissingField)?;
        self.closed
            .get(&field.0)
            .cloned()
            .unwrap_or(Err(FieldRefusal::MissingSlots))?;
        if let Some(reason) = [
            self.joins.lost_names.get(name),
            self.joins.lost_offsets.get(&field.1),
            self.joins.lost.get(&field),
        ]
        .into_iter()
        .flatten()
        .next()
        {
            return Err(reason.clone());
        }
        match self.joins.facts.get(&field) {
            None => Ok(None),
            Some(ty) if exact_field_type(ty) => Ok(Some(ty.clone())),
            Some(_) => Err(FieldRefusal::InexactStore),
        }
    }

    fn fact(&self, field: Field) -> Result<TirType, FieldRefusal> {
        self.stored_type(field)?.ok_or(FieldRefusal::NoWriter)
    }

    /// Per class statement, the exact type of each field's stored values
    /// (`None`: never written), or why some field keeps no fact.
    pub(in crate::tir) fn class_fields(&self) -> ClassFields {
        let mut fields: HashMap<ClassId, Vec<i64>> = HashMap::default();
        for &(class, offset) in self.names.keys() {
            fields.entry(class).or_default().push(offset);
        }
        for &class in self.closed.keys() {
            fields.entry(class).or_default();
        }
        fields
            .into_iter()
            .map(|(class, mut offsets)| {
                offsets.sort_unstable();
                let types = offsets
                    .into_iter()
                    .map(|offset| self.stored_type((class, offset)))
                    .collect::<Result<Vec<_>, _>>();
                (class, types)
            })
            .collect()
    }
}

/// Mark each field read on an exact receiver with its field's fact, and
/// report each read field that keeps none. Returns the bodies it changed.
pub(super) fn type_field_loads(
    module: &mut TirModule,
    members: &ExactMembers,
    facts: &FieldFacts,
    changed: &mut BTreeSet<FunctionId>,
    report: &mut Vec<String>,
) {
    if members.field_slots().is_empty() {
        return;
    }
    let reads = |op: &TirOp| op.opcode == OpCode::LoadAttr && op.origin == Some(OpKind::Load);
    if !module
        .functions
        .iter()
        .flat_map(|func| func.blocks().flat_map(|b| &b.ops))
        .any(reads)
    {
        return;
    }
    let names = &facts.names;
    let mut outcomes: HashMap<Field, Result<TirType, FieldRefusal>> = HashMap::default();
    for (func, &id) in module.functions.iter_mut().zip(&module.ids) {
        if !func.blocks().flat_map(|b| &b.ops).any(reads) {
            continue;
        }
        let exact = exact_facts(func);
        let mut marked = false;
        for op in func.blocks_mut().flat_map(|b| &mut b.ops) {
            if !reads(op) {
                continue;
            }
            let (Some(offset), Some(TirType::Class(class))) = (
                op.field_offset(),
                op.operands.first().and_then(|r| exact.get(r)),
            ) else {
                continue;
            };
            let field = (*class, offset);
            if !names.contains_key(&field) {
                continue;
            }
            let outcome = outcomes.entry(field).or_insert_with(|| facts.fact(field));
            if let Ok(ty) = outcome
                && op.exact_result_proof().as_ref() != Some(ty)
            {
                marked |= op.mark_exact_result_proof(ty);
            }
        }
        if marked {
            changed.insert(id);
        }
    }
    let mut lines: Vec<String> = outcomes
        .into_iter()
        .map(|((class, offset), outcome)| {
            let field = format!(
                "{}.{}",
                members.definition(class),
                names
                    .get(&(class, offset))
                    .map_or("?", |&name| members.names().resolve(name))
            );
            match outcome {
                Ok(ty) => format!("[field_facts] {field}: {ty:?}"),
                Err(reason) => format!("[field_facts] {field}: no fact: {reason}"),
            }
        })
        .collect();
    lines.sort();
    report.extend(lines);
}
