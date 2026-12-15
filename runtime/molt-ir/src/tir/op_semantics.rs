//! Operand-dependent semantic and effect facts for TIR operations.
//!
//! Coarse opcode effects are deliberately conservative for operations that may
//! dispatch Python callbacks. Exact builtin scalar provenance can recover a
//! stronger instance fact here. Semantic result type is independent of physical
//! representation and never licenses raw storage by itself.

use super::op_kinds_generated::{
    CheckedDemotionRule, FastPathExpansionRule, opcode_checked_demotion_rule_table,
    opcode_fast_path_expansion_rule_table,
};
use crate::deterministic_hash::HashMap;
use crate::tir::op_kinds_generated::{
    MethodLookupRule, ProofKind, opcode_method_lookup_rule_table,
};
pub use molt_scalar::comparison::RichCompareOp;
pub use molt_scalar::{Arithmetic, Bitwise};

use super::op_kinds_generated::{
    OPCODE_EFFECTS_IMPURE, OPCODE_EFFECTS_PURE, OpcodeEffects, PredicateSemantics,
    TypeRefineOperandTypeRule, comparison_scalar_domain, comparison_scalar_pair_effects,
    opcode_accepts_operand_count, opcode_predicate_semantics, opcode_primitive_effects_table,
    opcode_type_refine_operand_type_rule_table,
};
use super::ops::{OpCode, TirOp};
use super::types::{IteratorClass, TirType};
use super::values::ValueId;

impl crate::OpKind {
    pub fn rich_comparison(self) -> Option<RichCompareOp> {
        match self {
            Self::Eq => Some(RichCompareOp::Eq),
            Self::Ne => Some(RichCompareOp::Ne),
            Self::Lt => Some(RichCompareOp::Lt),
            Self::Le => Some(RichCompareOp::Le),
            Self::Gt => Some(RichCompareOp::Gt),
            Self::Ge => Some(RichCompareOp::Ge),
            _ => None,
        }
    }

    pub fn bitwise(self) -> Option<Bitwise> {
        match self {
            Self::BitAnd => Some(Bitwise::And),
            Self::BitOr => Some(Bitwise::Or),
            Self::BitXor => Some(Bitwise::Xor),
            _ => None,
        }
    }
}

impl From<Arithmetic> for OpCode {
    fn from(operation: Arithmetic) -> Self {
        match operation {
            Arithmetic::Add => Self::Add,
            Arithmetic::Sub => Self::Sub,
            Arithmetic::Mul => Self::Mul,
        }
    }
}

/// Machine operations with a second signed overflow result. Subtraction
/// uses checked addition only after proving that the right operand negates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckedBinary {
    Add,
    Mul,
}

impl From<CheckedBinary> for Arithmetic {
    fn from(op: CheckedBinary) -> Self {
        match op {
            CheckedBinary::Add => Self::Add,
            CheckedBinary::Mul => Self::Mul,
        }
    }
}

impl OpCode {
    pub fn checked_binary(self) -> Option<CheckedBinary> {
        match opcode_checked_demotion_rule_table(self) {
            CheckedDemotionRule::Add => Some(CheckedBinary::Add),
            CheckedDemotionRule::Mul => Some(CheckedBinary::Mul),
            CheckedDemotionRule::None => None,
        }
    }

    /// Boxed demotion computes the exact result of this operation.
    pub fn checked_operation(self) -> Option<Self> {
        self.checked_binary().map(Arithmetic::from).map(Self::from)
    }

    /// The exact scalar operation shared by regular and augmented assignments.
    /// The original operation retains its own boxed protocol on a guard miss.
    pub fn arithmetic(self) -> Option<Arithmetic> {
        match opcode_fast_path_expansion_rule_table(self) {
            FastPathExpansionRule::NumericAdd => Some(Arithmetic::Add),
            FastPathExpansionRule::NumericSub => Some(Arithmetic::Sub),
            FastPathExpansionRule::NumericMul => Some(Arithmetic::Mul),
            _ => None,
        }
    }
}

/// Semantic container result for the canonical SimpleIR constructor kind.
/// Copy-carried constructors produce a container, never operand zero's element
/// type. This fact is shared by refinement and allocator provenance; it grants
/// neither an exact class from annotations nor a physical storage layout.
/// Element/key types and tuple arity stay unknown until separately proved.
pub fn container_constructor_result_type(kind: crate::OpKind) -> Option<TirType> {
    let dynbox = || Box::new(TirType::DynBox);
    match kind {
        // List builders (variadic elements, typed-int list, runtime fill, range
        // materialization, `.copy()`) — all produce `list`; the element type is
        // not tracked here. NOTE: `list_index_range` is deliberately absent — it
        // is `list.index(value, start, end)`, which returns the int index, not a
        // list (frontend `type_hint=crate::OpKind::Int`).
        crate::OpKind::ListNew
        | crate::OpKind::ListIntNew
        | crate::OpKind::ListFillNew
        | crate::OpKind::ListFromRange
        | crate::OpKind::ListCopy => Some(TirType::List(dynbox())),
        // Dict builders. Keys/values not tracked here.
        crate::OpKind::DictNew | crate::OpKind::DictFromObj => {
            Some(TirType::Dict(dynbox(), dynbox()))
        }
        // Set / frozenset builders. molt has no distinct frozenset container
        // kind; both probe through the shared set hash layout, so both type
        // `Set` for dispatch (`molt_set_contains` handles set + frozenset).
        crate::OpKind::SetNew | crate::OpKind::FrozensetNew => Some(TirType::Set(dynbox())),
        // Tuple builders. The element types/arity are not needed for container
        // dispatch, so an unknown-arity tuple is the canonical "is a tuple" fact.
        crate::OpKind::TupleNew | crate::OpKind::TupleFromList => Some(TirType::Tuple(Vec::new())),
        _ => None,
    }
}

static DYNAMIC_OPERAND_TYPE: TirType = TirType::DynBox;

trait OperandTypes {
    fn len(&self) -> usize;
    fn get(&self, index: usize) -> Option<&TirType>;
}

impl OperandTypes for [TirType] {
    fn len(&self) -> usize {
        <[TirType]>::len(self)
    }

    fn get(&self, index: usize) -> Option<&TirType> {
        <[TirType]>::get(self, index)
    }
}

struct OpOperandTypes<'a> {
    operands: &'a [ValueId],
    value_types: &'a HashMap<ValueId, TirType>,
}

impl OperandTypes for OpOperandTypes<'_> {
    fn len(&self) -> usize {
        self.operands.len()
    }

    fn get(&self, index: usize) -> Option<&TirType> {
        self.operands
            .get(index)
            .map(|value| self.value_types.get(value).unwrap_or(&DYNAMIC_OPERAND_TYPE))
    }
}

#[derive(Clone, Debug)]
pub struct OpInstanceFacts {
    pub result_type: Option<TirType>,
    pub effects: OpcodeEffects,
}

fn impure(result_type: Option<TirType>) -> OpInstanceFacts {
    OpInstanceFacts {
        result_type,
        effects: OPCODE_EFFECTS_IMPURE,
    }
}

fn facts(result_type: Option<TirType>, effects: OpcodeEffects) -> OpInstanceFacts {
    OpInstanceFacts {
        result_type,
        effects,
    }
}

fn binary_operands<T: OperandTypes + ?Sized>(operand_types: &T) -> Option<(&TirType, &TirType)> {
    if operand_types.len() != 2 {
        return None;
    }
    Some((operand_types.get(0)?, operand_types.get(1)?))
}

fn unary_operand<T: OperandTypes + ?Sized>(operand_types: &T) -> Option<&TirType> {
    if operand_types.len() != 1 {
        return None;
    }
    operand_types.get(0)
}

/// Domain of an exact numeric operand after integral promotion. This is
/// independent of its machine carrier. A boxed bigint still denotes an
/// integer even when it fails the inline guard.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NumericDomain {
    Int,
    Float,
}

impl NumericDomain {
    /// First-match order of the staged binary dispatch.
    pub const PAIRS: [[Self; 2]; 4] = [
        [Self::Int, Self::Int],
        [Self::Float, Self::Float],
        [Self::Float, Self::Int],
        [Self::Int, Self::Float],
    ];

    pub fn of(ty: &TirType) -> Option<Self> {
        match ty.semantic_type() {
            TirType::Bool | TirType::I64 | TirType::BigInt => Some(Self::Int),
            TirType::F64 => Some(Self::Float),
            _ => None,
        }
    }

    pub fn promote([left, right]: [Self; 2]) -> Self {
        match (left, right) {
            (Self::Int, Self::Int) => Self::Int,
            (Self::Float, _) | (_, Self::Float) => Self::Float,
        }
    }

    pub fn result_type(self) -> TirType {
        match self {
            Self::Int => TirType::I64,
            Self::Float => TirType::F64,
        }
    }
}

fn infer_numeric_arithmetic<T: OperandTypes + ?Sized>(operand_types: &T) -> Option<TirType> {
    let (left, right) = binary_operands(operand_types)?;
    Some(
        NumericDomain::promote([NumericDomain::of(left)?, NumericDomain::of(right)?]).result_type(),
    )
}

fn numeric_result_type(ty: &TirType) -> Option<TirType> {
    NumericDomain::of(ty).map(NumericDomain::result_type)
}

fn sequence_repetition_type(sequence: &TirType, count: &TirType) -> Option<TirType> {
    if numeric_result_type(count) != Some(TirType::I64) {
        return None;
    }
    match sequence.semantic_type() {
        TirType::Str => Some(TirType::Str),
        TirType::Bytes => Some(TirType::Bytes),
        _ => None,
    }
}

fn operator_result_type<T: OperandTypes + ?Sized>(
    rule: TypeRefineOperandTypeRule,
    operand_types: &T,
) -> Option<TirType> {
    // Bottom is an unresolved SSA input, not evidence of a dynamic callback.
    // Preserve it until the producer is visited, regardless of block numbering.
    // Effects remain conservative while any operand is unresolved.
    if (0..operand_types.len()).any(|index| {
        operand_types
            .get(index)
            .is_some_and(|ty| ty.semantic_type() == &TirType::Never)
    }) {
        return Some(TirType::Never);
    }
    match rule {
        TypeRefineOperandTypeRule::Add => {
            let (left, right) = binary_operands(operand_types)?;
            match (left.semantic_type(), right.semantic_type()) {
                (TirType::Str, TirType::Str) => Some(TirType::Str),
                (TirType::Bytes, TirType::Bytes) => Some(TirType::Bytes),
                _ => infer_numeric_arithmetic(operand_types),
            }
        }
        TypeRefineOperandTypeRule::Mul => {
            let (left, right) = binary_operands(operand_types)?;
            sequence_repetition_type(left, right)
                .or_else(|| sequence_repetition_type(right, left))
                .or_else(|| infer_numeric_arithmetic(operand_types))
        }
        TypeRefineOperandTypeRule::NumericArithmetic => infer_numeric_arithmetic(operand_types),
        TypeRefineOperandTypeRule::TrueDivision => {
            infer_numeric_arithmetic(operand_types).map(|_| TirType::F64)
        }
        // Python powers can change result family with operand values (negative
        // exponent -> float; negative base and fractional exponent -> complex).
        TypeRefineOperandTypeRule::Power => None,
        TypeRefineOperandTypeRule::UnaryNumeric => {
            numeric_result_type(unary_operand(operand_types)?)
        }
        TypeRefineOperandTypeRule::IntegerBitwise | TypeRefineOperandTypeRule::IntegerShift => {
            let (left, right) = binary_operands(operand_types)?;
            if rule == TypeRefineOperandTypeRule::IntegerBitwise
                && Bitwise::preserves_bool(
                    left.semantic_type() == &TirType::Bool,
                    right.semantic_type() == &TirType::Bool,
                )
            {
                Some(TirType::Bool)
            } else {
                infer_numeric_arithmetic(operand_types).filter(|ty| ty == &TirType::I64)
            }
        }
        TypeRefineOperandTypeRule::IntegerInvert => {
            numeric_result_type(unary_operand(operand_types)?).filter(|ty| ty == &TirType::I64)
        }
        _ => None,
    }
}

/// The iterator `iter()` returns for an exact builtin operand: its class
/// (`IteratorClass`) and the type of each item.
fn get_iter_result_type(operand: &TirType) -> Option<TirType> {
    let (class, item) = match operand.semantic_type() {
        TirType::Range => (IteratorClass::Range, TirType::I64),
        TirType::List(item) => (IteratorClass::List, item.as_ref().clone()),
        TirType::Tuple(items) if !items.is_empty() => (
            IteratorClass::Tuple,
            items
                .iter()
                .fold(TirType::Never, |acc, item| acc.meet(item)),
        ),
        TirType::Str => (IteratorClass::Str, TirType::Str),
        TirType::Bytes => (IteratorClass::Bytes, TirType::I64),
        TirType::Set(item) => (IteratorClass::Other, item.as_ref().clone()),
        TirType::Dict(key, _) => (IteratorClass::Other, key.as_ref().clone()),
        _ => return None,
    };
    Some(TirType::Iterator(class, Box::new(item)))
}

fn primitive_operator_effects<T: OperandTypes + ?Sized>(
    opcode: OpCode,
    operand_types: &T,
) -> Option<OpcodeEffects> {
    match operand_types.len() {
        1 => {
            let operands = [operand_types.get(0)?];
            opcode_primitive_effects_table(opcode, &operands)
        }
        2 => {
            let operands = [operand_types.get(0)?, operand_types.get(1)?];
            opcode_primitive_effects_table(opcode, &operands)
        }
        // Generated operator admission is fail-closed for malformed arity.
        _ => opcode_primitive_effects_table(opcode, &[]),
    }
}

fn predicate_instance_facts<T: OperandTypes + ?Sized>(
    opcode: OpCode,
    operand_types: &T,
) -> Option<OpInstanceFacts> {
    if opcode_type_refine_operand_type_rule_table(opcode) == TypeRefineOperandTypeRule::BoolSelect {
        let Some((left, right)) = binary_operands(operand_types) else {
            return Some(impure(Some(TirType::DynBox)));
        };
        return Some(facts(
            Some(left.meet(right)),
            if comparison_scalar_domain(left).is_some() {
                OPCODE_EFFECTS_PURE
            } else {
                OPCODE_EFFECTS_IMPURE
            },
        ));
    }
    let category = opcode_predicate_semantics(opcode)?;
    if category == PredicateSemantics::Truth {
        return Some(match unary_operand(operand_types) {
            Some(operand) => facts(
                Some(TirType::Bool),
                if comparison_scalar_domain(operand).is_some() {
                    OPCODE_EFFECTS_PURE
                } else {
                    OPCODE_EFFECTS_IMPURE
                },
            ),
            _ => impure(Some(TirType::DynBox)),
        });
    }
    let Some((left, right)) = binary_operands(operand_types) else {
        return Some(impure(Some(TirType::DynBox)));
    };
    if category == PredicateSemantics::Containment {
        return Some(impure(Some(TirType::Bool)));
    }
    if matches!(left.semantic_type(), TirType::Never)
        || matches!(right.semantic_type(), TirType::Never)
    {
        return Some(impure(Some(TirType::Never)));
    }
    if comparison_scalar_domain(left).is_none() || comparison_scalar_domain(right).is_none() {
        return Some(impure(Some(TirType::DynBox)));
    }
    Some(facts(
        Some(TirType::Bool),
        comparison_scalar_pair_effects(category, left, right),
    ))
}

fn op_instance_facts_from_types<T: OperandTypes + ?Sized>(
    opcode: OpCode,
    operand_types: &T,
) -> Option<OpInstanceFacts> {
    if !opcode_accepts_operand_count(opcode, operand_types.len()) {
        return Some(impure(None));
    }
    if let Some(facts) = predicate_instance_facts(opcode, operand_types) {
        return Some(facts);
    }
    let rule = opcode_type_refine_operand_type_rule_table(opcode);
    if rule == TypeRefineOperandTypeRule::BoxVal {
        // A bool, float or None is an immediate word: boxing it builds bits and
        // allocates nothing. Only a full-width int can need a heap object. The
        // result type is the BoxVal rule's own, so the fact refines effects only.
        let operand = operand_types.get(0)?;
        return matches!(operand, TirType::Bool | TirType::F64 | TirType::None).then(|| {
            facts(
                Some(TirType::Box(Box::new(operand.clone()))),
                OPCODE_EFFECTS_PURE,
            )
        });
    }
    let primitive_effects = primitive_operator_effects(opcode, operand_types);
    if rule == TypeRefineOperandTypeRule::GetIter {
        // The iterator's class and item type follow from the exact operand;
        // its effects are the class row's or the opcode floor.
        let iterator = get_iter_result_type(unary_operand(operand_types)?)?;
        return Some(facts(
            Some(iterator),
            primitive_effects.unwrap_or(opcode.definition().effects),
        ));
    }
    if !matches!(
        rule,
        TypeRefineOperandTypeRule::Add
            | TypeRefineOperandTypeRule::Mul
            | TypeRefineOperandTypeRule::NumericArithmetic
            | TypeRefineOperandTypeRule::TrueDivision
            | TypeRefineOperandTypeRule::Power
            | TypeRefineOperandTypeRule::UnaryNumeric
            | TypeRefineOperandTypeRule::IntegerBitwise
            | TypeRefineOperandTypeRule::IntegerShift
            | TypeRefineOperandTypeRule::IntegerInvert
    ) {
        // Multi-result checked operations share primitive effect cases without
        // inventing a single-result type. Unknown combinations use the opcode floor.
        return primitive_effects.map(|effects| facts(None, effects));
    }
    Some(facts(
        operator_result_type(rule, operand_types),
        primitive_effects.unwrap_or(OPCODE_EFFECTS_IMPURE),
    ))
}

/// Compute builtin operation semantics under exact operand provenance.
/// An annotation or an isinstance-style guard can admit overriding subclasses
/// and must never supply facts used to elide callbacks or exceptions here.
pub fn op_instance_facts(opcode: OpCode, operand_types: &[TirType]) -> Option<OpInstanceFacts> {
    op_instance_facts_from_types(opcode, operand_types)
}

/// Borrow exact SSA operand facts without allocating an operand-type vector.
/// The map must exclude annotation-only or subclass-admitting type hints.
pub fn op_instance_facts_for_op(
    op: &TirOp,
    value_types: &HashMap<ValueId, TirType>,
) -> Option<OpInstanceFacts> {
    // Validate before optional classifier dispatch: even an otherwise pure
    // opcode outside the primitive family must not hide malformed operations.
    if !op.has_valid_shape() {
        return Some(impure(None));
    }
    if op.opcode == OpCode::CallRuntime {
        return Some(op.runtime.map_or(impure(None), call_runtime_facts));
    }
    if matches!(op.opcode, OpCode::CodeIs | OpCode::RecursionAdmits) {
        // CodeIs reads the function's code pointer (`__code__` is mutable);
        // RecursionAdmits reads this thread's depth and the runtime's limit,
        // which every count, release and `sys.setrecursionlimit` writes. No
        // raise, no write, but two reads are never one.
        return Some(facts(
            Some(TirType::Bool),
            OpcodeEffects {
                consistent: false,
                effect_free: true,
                nothrow: true,
                may_access_arbitrary_heap: true,
                may_call_python: false,
            },
        ));
    }
    if matches!(op.opcode, OpCode::RecursionCount | OpCode::RecursionRelease) {
        // They write this thread's depth word and cannot raise or run Python.
        return Some(facts(
            None,
            OpcodeEffects {
                consistent: false,
                effect_free: false,
                nothrow: true,
                may_access_arbitrary_heap: true,
                may_call_python: false,
            },
        ));
    }
    let operand_types = OpOperandTypes {
        operands: &op.operands,
        value_types,
    };
    op_instance_facts_from_types(op.opcode, &operand_types)
}

/// A `CallRuntime`'s facts come from its entry's manifest row: the result
/// carrier from the return contract and the effects from the `effects` key. An
/// entry without that key keeps the impure floor.
fn call_runtime_facts(runtime: crate::runtime_fn_generated::RuntimeFn) -> OpInstanceFacts {
    use crate::runtime_fn_generated::{RuntimeEffects, RuntimeReturnContract};
    let result_type = match runtime.result() {
        RuntimeReturnContract::Void => None,
        RuntimeReturnContract::RawBits
        | RuntimeReturnContract::ExecutionToken
        | RuntimeReturnContract::ScratchAllocation => Some(TirType::I64),
        RuntimeReturnContract::OwnedObject
        | RuntimeReturnContract::BorrowedObject
        | RuntimeReturnContract::UnpublishedObject
        | RuntimeReturnContract::PollResult => Some(TirType::DynBox),
    };
    let nothrow = |effect_free| OpcodeEffects {
        consistent: false,
        effect_free,
        nothrow: true,
        may_access_arbitrary_heap: true,
        may_call_python: false,
    };
    let effects = match runtime.effects() {
        RuntimeEffects::Impure => OPCODE_EFFECTS_IMPURE,
        RuntimeEffects::MayRaise => OpcodeEffects {
            may_call_python: false,
            ..OPCODE_EFFECTS_IMPURE
        },
        RuntimeEffects::NothrowRead => nothrow(true),
        RuntimeEffects::NothrowWrite => nothrow(false),
    };
    facts(result_type, effects)
}

pub fn op_instance_effects_for_op(
    op: &TirOp,
    value_types: &HashMap<ValueId, TirType>,
) -> OpcodeEffects {
    let mut effects = op_instance_facts_for_op(op, value_types)
        .map_or_else(|| op.opcode.definition().effects, |facts| facts.effects);
    // The late lowering stage replaced an op that could not raise.
    effects.nothrow |= op.has_proof(ProofKind::Nothrow);
    // Its only callback was a release that runs no code (design 79, part 3).
    effects.may_call_python &= !op.has_proof(ProofKind::CallbackFree);
    refine_fresh_hash_aggregate(op, value_types, &mut effects);
    if opcode_method_lookup_rule_table(op.opcode) != MethodLookupRule::None && op.proven_target() {
        // The frontend proved the selection (design 78, 3.8; `super()`: 5.9 B):
        // the exact receiver's namespace-closed class resolves the name to a
        // plain function no code rebinds or shadows. Resolving it runs no Python
        // code and raises nothing a program can observe, so a load nothing
        // reads is dead. Each load returns new references, so two loads are
        // not one value.
        effects.effect_free = true;
        effects.nothrow = true;
        effects.may_call_python = false;
        effects.may_access_arbitrary_heap = false;
    }
    effects
}

/// Exact scalar types whose hashing and equality run no code and raise
/// nothing, against each other too. Bytes is out: comparing bytes with str
/// warns under `-b` and raises under `-bb`.
pub fn hashes_without_code(ty: &TirType) -> bool {
    matches!(
        ty,
        TirType::I64
            | TirType::BigInt
            | TirType::Bool
            | TirType::F64
            | TirType::Str
            | TirType::None
    )
}

/// A fresh dict or set literal (`BuildDict`/`BuildSet` or the preserved
/// `dict_new`/`set_new` carrier) whose every key is an exact scalar that
/// hashes without code: inserting the keys runs no Python and raises nothing.
/// What remains is the allocation (the op's or carrier's allocation-failure
/// class) and, for a repeated dict key, the release of the value it replaces,
/// which runs no code when every value is such a scalar too.
pub fn refine_fresh_hash_aggregate(
    op: &TirOp,
    exact: &HashMap<ValueId, TirType>,
    effects: &mut OpcodeEffects,
) {
    use super::op_kinds_generated::{
        AllocationFailure, copy_kind_allocation_failure_table, opcode_allocation_failure_table,
    };
    use super::ops::FreshContainer;
    let scalar = |value: &ValueId| exact.get(value).is_some_and(hashes_without_code);
    let keys_quiet = match op.fresh_container() {
        Some(FreshContainer::Dict(pairs)) => pairs.iter().step_by(2).all(scalar),
        Some(FreshContainer::Set(members)) => members.iter().all(scalar),
        Some(FreshContainer::Tuple(_)) | None => return,
    };
    let allocation = match op.origin.filter(|_| op.opcode == OpCode::Copy) {
        Some(kind) => copy_kind_allocation_failure_table(kind),
        None => opcode_allocation_failure_table(op.opcode),
    };
    if !keys_quiet {
        return;
    }
    if allocation != AllocationFailure::Sized {
        effects.nothrow = true;
    }
    if op.operands.iter().all(scalar) {
        effects.may_call_python = false;
        effects.may_access_arbitrary_heap = false;
    }
}

/// The exact result type of sequence repetition: `xs * n` or `n * xs`, where
/// `xs` is an exact `list` and `n` an exact `int` or `bool`, runs no code and
/// produces a fresh exact `list`. `None` for any other operation.
pub fn sequence_repeat_result<'a>(
    op: &TirOp,
    exact_type: impl Fn(ValueId) -> Option<&'a TirType>,
) -> Option<TirType> {
    let (OpCode::Mul, [lhs, rhs], [_]) = (op.opcode, op.operands.as_slice(), op.results.as_slice())
    else {
        return None;
    };
    let exact = |value: ValueId| exact_type(value).map(TirType::semantic_type);
    let count = |value: ValueId| {
        matches!(
            exact(value),
            Some(TirType::I64 | TirType::BigInt | TirType::Bool)
        )
    };
    match (exact(*lhs), exact(*rhs)) {
        (Some(list @ TirType::List(_)), _) if count(*rhs) => Some(list.clone()),
        (_, Some(list @ TirType::List(_))) if count(*lhs) => Some(list.clone()),
        _ => None,
    }
}

/// A container read that runs no code: `len(c)` of an exact `list`, `tuple`,
/// `str` or `bytes`, or `c[i]` of an exact `list` or `tuple` at an exact `int`
/// index. Neither dispatches `__len__` or `__getitem__`; the indexed read may
/// still raise IndexError. `exact_type` must answer only from a proof (an
/// allocation site, the exact scalar solver). An annotation admits overriding
/// subclasses and never qualifies.
pub fn code_free_container_read<'a>(
    op: &TirOp,
    exact_type: impl Fn(ValueId) -> Option<&'a TirType>,
) -> bool {
    use super::op_kinds_generated::copy_kind_is_code_free_read_table;
    let exact = |value: ValueId| exact_type(value).map(TirType::semantic_type);
    match (op.opcode, op.operands.as_slice(), op.results.as_slice()) {
        (OpCode::Copy, [container], [_]) => {
            op.origin.is_some_and(copy_kind_is_code_free_read_table)
                && matches!(
                    exact(*container),
                    Some(TirType::List(_) | TirType::Tuple(_) | TirType::Str | TirType::Bytes)
                )
        }
        (opcode, [container, index], [_]) if opcode.definition().code_free_read => {
            matches!(
                exact(*container),
                Some(TirType::List(_) | TirType::Tuple(_))
            ) && matches!(
                exact(*index),
                Some(TirType::I64 | TirType::BigInt | TirType::Bool)
            )
        }
        _ => false,
    }
}

/// Conditional CFG transfer applies Python truthiness just like `Bool`.
/// Integer Switch and saved-state dispatch are structural machine operations;
/// they do not imply Python equality or poll invocation. Inputs must be exact
/// scalar facts, never annotation-derived value types.
pub fn terminator_effects(
    terminator: &super::blocks::Terminator,
    exact: &HashMap<ValueId, TirType>,
) -> OpcodeEffects {
    use super::blocks::Terminator;
    match terminator {
        Terminator::CondBranch { cond, .. } => {
            let operand = exact.get(cond).unwrap_or(&DYNAMIC_OPERAND_TYPE);
            op_instance_facts(OpCode::Bool, std::slice::from_ref(operand))
                .map_or(OPCODE_EFFECTS_IMPURE, |facts| facts.effects)
        }
        Terminator::Branch { .. }
        | Terminator::Switch { .. }
        | Terminator::StateDispatch { .. }
        | Terminator::Return { .. }
        | Terminator::Unwind
        | Terminator::Unreachable => OPCODE_EFFECTS_PURE,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tir::op_kinds_generated::{
        ALL_OPCODES, OPCODE_EFFECTS_PURE_MAY_THROW, opcode_fixed_result_count_table,
    };

    fn boxed(ty: &TirType, depth: usize) -> TirType {
        (0..depth).fold(ty.clone(), |inner, _| TirType::Box(Box::new(inner)))
    }

    #[test]
    fn numeric_result_and_effect_facts_share_all_scalar_storage_forms() {
        let numeric = [TirType::Bool, TirType::I64, TirType::BigInt, TirType::F64];
        for left in &numeric {
            for right in &numeric {
                let result = if left == &TirType::F64 || right == &TirType::F64 {
                    TirType::F64
                } else {
                    TirType::I64
                };
                let converts_unbounded_int = (left == &TirType::F64
                    && matches!(right, TirType::I64 | TirType::BigInt))
                    || (right == &TirType::F64 && matches!(left, TirType::I64 | TirType::BigInt));
                for depth_left in 0..=2 {
                    for depth_right in 0..=2 {
                        let operands = [boxed(left, depth_left), boxed(right, depth_right)];
                        for (opcode, expected_result, value_dependent) in [
                            (OpCode::Add, Some(result.clone()), false),
                            (OpCode::Sub, Some(result.clone()), false),
                            (OpCode::Mul, Some(result.clone()), false),
                            (OpCode::InplaceAdd, Some(result.clone()), false),
                            (OpCode::InplaceSub, Some(result.clone()), false),
                            (OpCode::InplaceMul, Some(result.clone()), false),
                            (OpCode::Div, Some(TirType::F64), true),
                            (OpCode::FloorDiv, Some(result.clone()), true),
                            (OpCode::Mod, Some(result.clone()), true),
                            (OpCode::Pow, None, true),
                        ] {
                            let facts = op_instance_facts(opcode, &operands).unwrap();
                            assert_eq!(
                                facts.result_type, expected_result,
                                "{opcode:?} {operands:?}"
                            );
                            assert_eq!(
                                facts.effects,
                                if converts_unbounded_int || value_dependent {
                                    OPCODE_EFFECTS_PURE_MAY_THROW
                                } else {
                                    OPCODE_EFFECTS_PURE
                                },
                                "{opcode:?} {operands:?}"
                            );
                        }
                    }
                }
            }
            for depth in 0..=2 {
                for opcode in [OpCode::Neg, OpCode::Pos] {
                    let facts = op_instance_facts(opcode, &[boxed(left, depth)]).unwrap();
                    assert_eq!(
                        facts.result_type,
                        Some(if left == &TirType::F64 {
                            TirType::F64
                        } else {
                            TirType::I64
                        })
                    );
                    assert_eq!(facts.effects, OPCODE_EFFECTS_PURE);
                }
            }
        }
    }

    #[test]
    fn unresolved_operator_inputs_keep_bottom_without_admitting_pure_effects() {
        for &opcode in ALL_OPCODES {
            let Some(count) = (1..=2).find(|&count| opcode_accepts_operand_count(opcode, count))
            else {
                continue;
            };
            if opcode_predicate_semantics(opcode).is_some()
                || opcode_type_refine_operand_type_rule_table(opcode)
                    == TypeRefineOperandTypeRule::BoolSelect
            {
                continue;
            }
            // Only operations owned by this instance oracle participate.
            let concrete = vec![TirType::I64; count];
            if op_instance_facts(opcode, &concrete).is_none() {
                continue;
            }
            for index in 0..count {
                let mut unresolved = concrete.clone();
                unresolved[index] = boxed(&TirType::Never, 2);
                let facts = op_instance_facts(opcode, &unresolved).unwrap();
                // Effects-only multi-result facts do not project one type
                // onto all result slots. Their indexed types stay in the
                // generated result authority, even with unresolved operands.
                let expected_result =
                    (opcode_fixed_result_count_table(opcode) == Some(1)).then_some(TirType::Never);
                assert_eq!(facts.result_type, expected_result, "{opcode:?}");
                assert_eq!(facts.effects, OPCODE_EFFECTS_IMPURE, "{opcode:?}");
            }
        }
    }

    #[test]
    fn checked_operators_share_effects_without_broadcasting_a_single_result() {
        let types = [
            TirType::Bool,
            TirType::I64,
            TirType::BigInt,
            TirType::F64,
            TirType::Str,
            TirType::Bytes,
            TirType::None,
            TirType::Never,
            TirType::DynBox,
            TirType::Class(crate::ClassId::of_definition("class:m:Override")),
        ];
        for (checked, ordinary) in [
            (OpCode::CheckedAdd, OpCode::Add),
            (OpCode::CheckedMul, OpCode::Mul),
        ] {
            assert_eq!(opcode_fixed_result_count_table(checked), Some(2));
            let op = TirOp::new(
                checked,
                vec![ValueId(0), ValueId(1)],
                vec![ValueId(2), ValueId(3)],
            );
            for left in &types {
                for right in &types {
                    for depth_left in 0..=2 {
                        for depth_right in 0..=2 {
                            let operands = [boxed(left, depth_left), boxed(right, depth_right)];
                            let expected = op_instance_facts(ordinary, &operands).unwrap().effects;
                            let facts = op_instance_facts(checked, &operands).unwrap();
                            assert_eq!(facts.result_type, None, "{checked:?} {operands:?}");
                            assert_eq!(facts.effects, expected, "{checked:?} {operands:?}");
                            let exact = HashMap::from_iter([
                                (ValueId(0), operands[0].clone()),
                                (ValueId(1), operands[1].clone()),
                            ]);
                            let mapped = op_instance_facts_for_op(&op, &exact).unwrap();
                            assert_eq!(mapped.result_type, None, "{checked:?} {operands:?}");
                            assert_eq!(mapped.effects, expected, "{checked:?} {operands:?}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn sequence_results_preserve_length_overflow_and_reject_callbacks() {
        for sequence in [TirType::Str, TirType::Bytes] {
            for depth in 0..=2 {
                let value = boxed(&sequence, depth);
                for opcode in [OpCode::Add, OpCode::InplaceAdd] {
                    let facts = op_instance_facts(opcode, &[value.clone(), value.clone()]).unwrap();
                    assert_eq!(facts.result_type, Some(sequence.clone()));
                    assert_eq!(facts.effects, OPCODE_EFFECTS_PURE_MAY_THROW);
                }
                for count in [
                    TirType::Bool,
                    TirType::I64,
                    TirType::BigInt,
                    TirType::F64,
                    TirType::DynBox,
                    TirType::Class(crate::ClassId::of_definition("class:m:IndexOverride")),
                ] {
                    for operands in [
                        [value.clone(), boxed(&count, depth)],
                        [boxed(&count, depth), value.clone()],
                    ] {
                        for opcode in [OpCode::Mul, OpCode::InplaceMul] {
                            let facts = op_instance_facts(opcode, &operands).unwrap();
                            let exact_count =
                                matches!(count, TirType::Bool | TirType::I64 | TirType::BigInt);
                            assert_eq!(facts.result_type, exact_count.then(|| sequence.clone()));
                            assert_eq!(
                                facts.effects,
                                if exact_count {
                                    OPCODE_EFFECTS_PURE_MAY_THROW
                                } else {
                                    OPCODE_EFFECTS_IMPURE
                                },
                                "{opcode:?} {operands:?}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn integer_operations_preserve_bool_results_only_for_boolean_bitwise_pairs() {
        for left in [TirType::Bool, TirType::I64, TirType::BigInt] {
            for right in [TirType::Bool, TirType::I64, TirType::BigInt] {
                for depth in 0..=2 {
                    for opcode in [
                        OpCode::BitAnd,
                        OpCode::BitOr,
                        OpCode::BitXor,
                        OpCode::Shl,
                        OpCode::Shr,
                    ] {
                        let shift = matches!(opcode, OpCode::Shl | OpCode::Shr);
                        let facts =
                            op_instance_facts(opcode, &[boxed(&left, depth), boxed(&right, depth)])
                                .unwrap();
                        assert_eq!(
                            facts.result_type,
                            Some(
                                if !shift && left == TirType::Bool && right == TirType::Bool {
                                    TirType::Bool
                                } else {
                                    TirType::I64
                                }
                            )
                        );
                        assert_eq!(
                            facts.effects,
                            if shift {
                                OPCODE_EFFECTS_PURE_MAY_THROW
                            } else {
                                OPCODE_EFFECTS_PURE
                            }
                        );
                    }
                }
            }
            for depth in 0..=2 {
                let facts = op_instance_facts(OpCode::BitNot, &[boxed(&left, depth)]).unwrap();
                assert_eq!(facts.result_type, Some(TirType::I64));
                assert_eq!(
                    facts.effects,
                    if left == TirType::Bool {
                        OPCODE_EFFECTS_IMPURE // CPython version-dependent warning/error.
                    } else {
                        OPCODE_EFFECTS_PURE
                    }
                );
            }
        }
    }

    #[test]
    fn dynamic_and_malformed_overloaded_operators_are_observable() {
        let binary = [
            OpCode::Add,
            OpCode::Sub,
            OpCode::Mul,
            OpCode::InplaceAdd,
            OpCode::InplaceSub,
            OpCode::InplaceMul,
            OpCode::Div,
            OpCode::FloorDiv,
            OpCode::Mod,
            OpCode::Pow,
            OpCode::BitAnd,
            OpCode::BitOr,
            OpCode::BitXor,
            OpCode::Shl,
            OpCode::Shr,
        ];
        for opcode in binary {
            for operands in [
                vec![TirType::DynBox, TirType::DynBox],
                vec![
                    TirType::Class(crate::ClassId::of_definition("class:m:Left")),
                    TirType::Class(crate::ClassId::of_definition("class:m:Right")),
                ],
                vec![TirType::I64],
                vec![TirType::I64, TirType::I64, TirType::I64],
                vec![],
            ] {
                let facts = op_instance_facts(opcode, &operands).unwrap();
                assert_eq!(
                    facts.effects, OPCODE_EFFECTS_IMPURE,
                    "{opcode:?} {operands:?}"
                );
            }
        }
        for opcode in [OpCode::Neg, OpCode::Pos, OpCode::BitNot] {
            for operands in [
                vec![TirType::DynBox],
                vec![TirType::Class(crate::ClassId::of_definition(
                    "class:m:Operand",
                ))],
                vec![TirType::I64, TirType::I64],
                vec![],
            ] {
                let facts = op_instance_facts(opcode, &operands).unwrap();
                assert_eq!(
                    facts.effects, OPCODE_EFFECTS_IMPURE,
                    "{opcode:?} {operands:?}"
                );
            }
        }

        let malformed = TirOp::new(OpCode::Add, vec![ValueId(0), ValueId(1)], vec![]);
        let exact = HashMap::from_iter([(ValueId(0), TirType::I64), (ValueId(1), TirType::I64)]);
        let malformed_facts = op_instance_facts_for_op(&malformed, &exact).unwrap();
        assert_eq!(malformed_facts.result_type, None);
        assert_eq!(malformed_facts.effects, OPCODE_EFFECTS_IMPURE);
    }

    #[test]
    fn every_malformed_declared_operation_shape_is_observable() {
        for &opcode in ALL_OPCODES {
            for operands in 0..=4 {
                for results in 0..=3 {
                    if crate::tir::op_kinds_generated::opcode_accepts_shape(
                        opcode, operands, results,
                    ) {
                        continue;
                    }
                    let op = TirOp::new(
                        opcode,
                        (0..operands).map(|index| ValueId(index as u32)).collect(),
                        (0..results)
                            .map(|index| ValueId(10 + index as u32))
                            .collect(),
                    );
                    let exact = op
                        .operands
                        .iter()
                        .map(|&value| (value, TirType::I64))
                        .collect();
                    let facts = op_instance_facts_for_op(&op, &exact)
                        .expect("malformed shape is an instance fact");
                    assert_eq!(
                        facts.result_type, None,
                        "{opcode:?}: {operands} -> {results}"
                    );
                    assert_eq!(facts.effects, OPCODE_EFFECTS_IMPURE);
                    assert_eq!(
                        op_instance_effects_for_op(&op, &exact),
                        OPCODE_EFFECTS_IMPURE
                    );
                }
            }
        }
    }

    #[test]
    fn exact_builtin_effects_keep_value_dependent_exceptions() {
        for opcode in [OpCode::Add, OpCode::Sub, OpCode::Mul] {
            assert_eq!(
                op_instance_facts(opcode, &[TirType::I64, TirType::I64])
                    .unwrap()
                    .effects,
                OPCODE_EFFECTS_PURE
            );
            assert_eq!(
                op_instance_facts(opcode, &[TirType::I64, TirType::F64])
                    .unwrap()
                    .effects,
                OPCODE_EFFECTS_PURE_MAY_THROW
            );
        }
        for opcode in [
            OpCode::Div,
            OpCode::FloorDiv,
            OpCode::Mod,
            OpCode::Pow,
            OpCode::Shl,
            OpCode::Shr,
        ] {
            assert_eq!(
                op_instance_facts(opcode, &[TirType::I64, TirType::I64])
                    .unwrap()
                    .effects,
                OPCODE_EFFECTS_PURE_MAY_THROW,
                "{opcode:?}"
            );
        }
        assert_eq!(
            op_instance_facts(OpCode::BitNot, &[TirType::Bool])
                .unwrap()
                .effects,
            OPCODE_EFFECTS_IMPURE
        );
        assert_eq!(
            op_instance_facts(OpCode::BitNot, &[TirType::I64])
                .unwrap()
                .effects,
            OPCODE_EFFECTS_PURE
        );
    }

    #[test]
    fn generated_comparisons_share_scalar_and_dynamic_contracts() {
        for &opcode in ALL_OPCODES {
            let Some(category) = opcode_predicate_semantics(opcode) else {
                continue;
            };
            if matches!(
                category,
                PredicateSemantics::Truth | PredicateSemantics::Containment
            ) {
                continue;
            }
            for left in [TirType::I64, TirType::F64, TirType::Bool, TirType::BigInt] {
                let facts = op_instance_facts(opcode, &[left, TirType::F64]).unwrap();
                assert_eq!(facts.result_type, Some(TirType::Bool));
                assert_eq!(facts.effects, OPCODE_EFFECTS_PURE);
            }
            for unknown in [
                TirType::DynBox,
                TirType::Class(crate::ClassId::of_definition("class:m:Override")),
            ] {
                let facts = op_instance_facts(opcode, &[unknown, TirType::None]).unwrap();
                assert_eq!(facts.result_type, Some(TirType::DynBox));
                assert_eq!(facts.effects, OPCODE_EFFECTS_IMPURE);
            }
            let facts = op_instance_facts(opcode, &[TirType::None, TirType::I64]).unwrap();
            assert_eq!(facts.result_type, Some(TirType::Bool));
            assert_eq!(
                facts.effects.nothrow,
                category == PredicateSemantics::Equality
            );
            assert!(facts.effects.consistent && facts.effects.effect_free);
            assert_eq!(
                op_instance_facts(opcode, &[TirType::Never, TirType::I64])
                    .unwrap()
                    .result_type,
                Some(TirType::Never)
            );
            assert_eq!(
                op_instance_facts(
                    opcode,
                    &[TirType::Box(Box::new(TirType::Str)), TirType::Str]
                )
                .unwrap()
                .effects,
                OPCODE_EFFECTS_PURE
            );
            assert_eq!(
                op_instance_facts(opcode, &[]).unwrap().effects,
                OPCODE_EFFECTS_IMPURE
            );
        }
    }

    #[test]
    fn bytes_equality_warning_pairs_remain_observable() {
        for opcode in [OpCode::Eq, OpCode::Ne] {
            for other in [TirType::Str, TirType::I64, TirType::BigInt, TirType::Bool] {
                for operands in [[TirType::Bytes, other.clone()], [other, TirType::Bytes]] {
                    let effects = op_instance_facts(opcode, &operands).unwrap().effects;
                    assert_eq!(
                        effects, OPCODE_EFFECTS_IMPURE,
                        "{opcode:?} {operands:?}: BytesWarning is observable"
                    );
                }
            }
            for other in [TirType::F64, TirType::None, TirType::Bytes] {
                let effects = op_instance_facts(opcode, &[TirType::Bytes, other])
                    .unwrap()
                    .effects;
                assert_eq!(effects, OPCODE_EFFECTS_PURE, "{opcode:?}");
            }
        }
    }

    #[test]
    fn generated_value_selects_preserve_values_and_only_test_the_left_operand() {
        let mut count = 0;
        for &opcode in ALL_OPCODES {
            if opcode_type_refine_operand_type_rule_table(opcode)
                != TypeRefineOperandTypeRule::BoolSelect
            {
                continue;
            }
            count += 1;
            for ty in [TirType::Bool, TirType::I64, TirType::F64, TirType::None] {
                let facts = op_instance_facts(opcode, &[ty.clone(), ty.clone()]).unwrap();
                assert_eq!(facts.result_type, Some(ty));
                assert_eq!(facts.effects, OPCODE_EFFECTS_PURE);
            }
            let facts = op_instance_facts(opcode, &[TirType::DynBox, TirType::Bool]).unwrap();
            assert_eq!(facts.result_type, Some(TirType::DynBox));
            assert_eq!(facts.effects, OPCODE_EFFECTS_IMPURE);
            let facts = op_instance_facts(opcode, &[TirType::Bool, TirType::DynBox]).unwrap();
            assert_eq!(facts.result_type, Some(TirType::DynBox));
            assert_eq!(
                facts.effects, OPCODE_EFFECTS_PURE,
                "right value is selected, not tested"
            );
            let facts = op_instance_facts(opcode, &[TirType::Bool, TirType::I64]).unwrap();
            assert_ne!(
                facts.result_type,
                Some(TirType::Bool),
                "selection must not coerce values"
            );
            assert_eq!(
                op_instance_facts(opcode, &[]).unwrap().effects,
                OPCODE_EFFECTS_IMPURE
            );
        }
        assert_eq!(count, 2);
    }

    #[test]
    fn boxing_an_immediate_is_pure_and_keeps_the_box_result_type() {
        for operand in [TirType::Bool, TirType::F64, TirType::None] {
            let facts = op_instance_facts(OpCode::BoxVal, std::slice::from_ref(&operand))
                .expect("an immediate operand has instance facts");
            assert_eq!(facts.effects, OPCODE_EFFECTS_PURE, "{operand:?}");
            assert_eq!(facts.result_type, Some(TirType::Box(Box::new(operand))));
        }
        // A full-width int may need a heap object: no fact, the table's floor.
        for operand in [TirType::I64, TirType::DynBox, TirType::Str] {
            assert!(
                op_instance_facts(OpCode::BoxVal, std::slice::from_ref(&operand)).is_none(),
                "{operand:?}"
            );
        }
    }

    #[test]
    fn a_runtime_call_takes_its_type_and_effects_from_the_manifest_row() {
        use crate::runtime_fn_generated::RuntimeFn;
        let call = |runtime| {
            let mut op = TirOp::new(OpCode::CallRuntime, vec![ValueId(0)], vec![ValueId(1)]);
            op.runtime = Some(runtime);
            op_instance_facts_for_op(&op, &HashMap::default()).expect("a runtime call has facts")
        };
        // An admission reader: a raw word, cannot raise, writes nothing, yet
        // its answer may change between calls (function fields are mutable).
        let eligible = call(RuntimeFn::FunctionDirectCallEligible);
        assert_eq!(eligible.result_type, Some(TirType::I64));
        assert!(eligible.effects.nothrow && eligible.effects.effect_free);
        assert!(!eligible.effects.consistent && !eligible.effects.may_call_python);
        // The inline recursion charge: the check reads mutable thread state,
        // the count writes it, and neither raises.
        let op_facts = |opcode, results: Vec<ValueId>| {
            op_instance_facts_for_op(&TirOp::new(opcode, vec![], results), &HashMap::default())
                .expect("a recursion op has facts")
        };
        let admits = op_facts(OpCode::RecursionAdmits, vec![ValueId(1)]);
        assert_eq!(admits.result_type, Some(TirType::Bool));
        assert!(admits.effects.nothrow && admits.effects.effect_free);
        assert!(!admits.effects.consistent);
        let count = op_facts(OpCode::RecursionCount, vec![]);
        assert!(count.effects.nothrow && !count.effects.effect_free);
        // A boxed call runs Python semantics: the impure floor, a boxed word.
        let add = call(RuntimeFn::Add);
        assert_eq!(add.effects, OPCODE_EFFECTS_IMPURE);
        assert_eq!(add.result_type, Some(TirType::DynBox));
    }
}
