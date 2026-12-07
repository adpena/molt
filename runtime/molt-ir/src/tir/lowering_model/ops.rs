//! Family 2: lowering operations, one row per meaning.
//!
//! Each [`LoweringOp`] names one TIR operation: an [`OpCode`] and, when the
//! TIR carrier is the Copy-lifted runtime operation, its [`OpKind`] origin.
//! `ORIGINS_AGREE` proves at compile time that every origin maps to the same
//! opcode in the op-kind registry (`op_kinds.toml`), or to `Copy` when the
//! registry gives it no first-class opcode.
//!
//! Receiver-spelled method specializations (`str.find`, `list.pop`, ...) and
//! builtin-spelled calls (`len`, `range`, `isinstance` ...) are not lowering
//! operations: a call lowers through [`super::Plan::CallSchedule`], and a
//! proven callee identity selects any specialization later.

use crate::OpKind;
use crate::tir::op_kinds_generated::kind_to_opcode_table;
use crate::tir::ops::OpCode;

/// What the emitter produces for a [`LoweringOp`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Emit {
    Op {
        opcode: OpCode,
        origin: Option<OpKind>,
    },
    /// No TIR primitive carries this meaning yet. The emitter reports a
    /// readiness failure; S4 cutover is blocked until one exists.
    Missing(MissingPrimitive),
}

/// Meanings that have no TIR primitive on main.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MissingPrimitive {
    /// `a, *b, c = it` (CPython `UNPACK_EX`): one primitive that iterates,
    /// checks the minimum count, and splits around the starred list.
    UnpackStar,
    /// Pattern `MATCH_SEQUENCE`: the `Py_TPFLAGS_SEQUENCE` test.
    MatchSequenceTest,
    /// Pattern `MATCH_MAPPING`: the `Py_TPFLAGS_MAPPING` test.
    MatchMappingTest,
    /// Pattern `MATCH_KEYS`: look up all keys with one `get` protocol, `None`
    /// result on the first miss.
    MatchKeys,
    /// Pattern `MATCH_CLASS`: `isinstance`, `__match_args__` positional
    /// mapping and ordered attribute extraction.
    MatchClass,
    /// PEP 750 `Template` / `Interpolation` construction.
    TemplateBuild,
    /// PEP 695 `TypeAliasType` construction with a lazy value (CPython
    /// `INTRINSIC_TYPEALIAS`).
    TypeAliasNew,
    /// PEP 695/696 `TypeVar`, `ParamSpec`, `TypeVarTuple` construction with
    /// lazy bound, constraints and default, and the implicit `Generic[...]`
    /// base (CPython `INTRINSIC_TYPEVAR*`, `INTRINSIC_SUBSCRIPT_GENERIC`).
    TypeParamNew,
}

/// One lowering meaning.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LoweringOp {
    // Constants.
    ConstInt,
    ConstBigInt,
    ConstFloat,
    ConstComplex,
    ConstStr,
    ConstBytes,
    ConstBool,
    ConstNone,
    ConstEllipsis,
    // Binary operators (`ast.operator`).
    Add,
    Sub,
    Mul,
    MatMul,
    TrueDiv,
    FloorDiv,
    Mod,
    Pow,
    LShift,
    RShift,
    BitOr,
    BitXor,
    BitAnd,
    // In-place operators.
    InplaceAdd,
    InplaceSub,
    InplaceMul,
    InplaceMatMul,
    InplaceTrueDiv,
    InplaceFloorDiv,
    InplaceMod,
    InplacePow,
    InplaceLShift,
    InplaceRShift,
    InplaceBitOr,
    InplaceBitXor,
    InplaceBitAnd,
    // Unary operators and truth.
    Neg,
    Pos,
    Invert,
    Not,
    Truth,
    // Comparisons (`ast.cmpop`).
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Is,
    IsNot,
    In,
    NotIn,
    // Attributes.
    AttrLoad,
    AttrStore,
    AttrDel,
    MethodLoad,
    SpecialMethodLoad,
    SuperMethodLoad,
    // Items and slices.
    ItemLoad,
    ItemStore,
    ItemDel,
    SliceBuild,
    // Displays.
    TupleBuild,
    ListBuild,
    SetBuild,
    DictBuild,
    ListAppend,
    ListExtend,
    SetAdd,
    SetUpdate,
    DictSet,
    DictUpdate,
    TupleFromList,
    // Unpacking.
    UnpackSequence,
    UnpackStar,
    // Iteration.
    GetIter,
    IterNext,
    AsyncIter,
    AsyncNext,
    // Calls.
    Call,
    CallMethod,
    CallLoadedMethod,
    DirectCall,
    CallArgsNew,
    CallArgsPushPos,
    CallArgsPushKw,
    CallArgsExpandStar,
    CallArgsExpandKwStar,
    CallArgsPushReceiver,
    // Function and class objects.
    FunctionNew,
    ClosureFunctionNew,
    CodeSlotSet,
    ClassDef,
    ClassSetDefinition,
    NamespaceBody,
    // Cells and locals.
    ClosureLoad,
    ClosureStore,
    CellNew,
    CellLoad,
    CellStore,
    CellClear,
    LocalDelete,
    Unbound,
    // Module namespace and imports.
    GlobalLoad,
    GlobalStore,
    GlobalDel,
    GlobalDelIfPresent,
    NameLoad,
    BuiltinRef,
    ModuleAttrLoad,
    Import,
    ImportFrom,
    ImportStar,
    // Exceptions.
    Raise,
    RaiseFrom,
    Reraise,
    ExceptionNewBuiltin,
    ExceptionMatch,
    ExceptionPush,
    ExceptionPop,
    ExceptionClear,
    ExceptionSetLast,
    ExceptionCurrent,
    ExceptionContextSet,
    ExceptionGroupMatch,
    ExceptionGroupCombine,
    TryStart,
    TryEnd,
    CheckException,
    // Suspension.
    StateYield,
    StateTransition,
    StateSet,
    YieldValue,
    YieldFromDelegate,
    GenSend,
    GenThrow,
    GenClose,
    IsPending,
    TaskWait,
    // Frames.
    FrameSetLocation,
    FrameContextSet,
    TraceEnter,
    TraceExit,
    // Formatting.
    FormatStr,
    FormatRepr,
    FormatAscii,
    FormatSpec,
    StringJoin,
    TemplateBuild,
    // Type parameters and aliases.
    TypeAliasNew,
    TypeParamNew,
    // Pattern matching.
    IsInstance,
    Len,
    TypeOf,
    MatchSequenceTest,
    MatchMappingTest,
    MatchKeys,
    MatchClass,
    // Lifetimes and diagnostics.
    DelBoundary,
    WarnCompile,
}

const fn op(opcode: OpCode) -> Emit {
    Emit::Op {
        opcode,
        origin: None,
    }
}

const fn runtime(origin: OpKind) -> Emit {
    Emit::Op {
        opcode: OpCode::Copy,
        origin: Some(origin),
    }
}

impl LoweringOp {
    /// The TIR operation for this meaning.
    pub const fn emit(self) -> Emit {
        use LoweringOp as L;
        match self {
            L::ConstInt => op(OpCode::ConstInt),
            L::ConstBigInt => op(OpCode::ConstBigInt),
            L::ConstFloat => op(OpCode::ConstFloat),
            L::ConstComplex => runtime(OpKind::ComplexFromObj),
            L::ConstStr => op(OpCode::ConstStr),
            L::ConstBytes => op(OpCode::ConstBytes),
            L::ConstBool => op(OpCode::ConstBool),
            L::ConstNone => op(OpCode::ConstNone),
            L::ConstEllipsis => runtime(OpKind::ConstEllipsis),
            L::Add => op(OpCode::Add),
            L::Sub => op(OpCode::Sub),
            L::Mul => op(OpCode::Mul),
            L::MatMul => runtime(OpKind::Matmul),
            L::TrueDiv => op(OpCode::Div),
            L::FloorDiv => op(OpCode::FloorDiv),
            L::Mod => op(OpCode::Mod),
            L::Pow => op(OpCode::Pow),
            L::LShift => op(OpCode::Shl),
            L::RShift => op(OpCode::Shr),
            L::BitOr => op(OpCode::BitOr),
            L::BitXor => op(OpCode::BitXor),
            L::BitAnd => op(OpCode::BitAnd),
            L::InplaceAdd => op(OpCode::InplaceAdd),
            L::InplaceSub => op(OpCode::InplaceSub),
            L::InplaceMul => op(OpCode::InplaceMul),
            L::InplaceMatMul => runtime(OpKind::InplaceMatmul),
            L::InplaceTrueDiv => runtime(OpKind::InplaceDiv),
            L::InplaceFloorDiv => runtime(OpKind::InplaceFloordiv),
            L::InplaceMod => runtime(OpKind::InplaceMod),
            L::InplacePow => runtime(OpKind::InplacePow),
            L::InplaceLShift => runtime(OpKind::InplaceLshift),
            L::InplaceRShift => runtime(OpKind::InplaceRshift),
            L::InplaceBitOr => runtime(OpKind::InplaceBitOr),
            L::InplaceBitXor => runtime(OpKind::InplaceBitXor),
            L::InplaceBitAnd => runtime(OpKind::InplaceBitAnd),
            L::Neg => op(OpCode::Neg),
            L::Pos => op(OpCode::Pos),
            L::Invert => runtime(OpKind::Invert),
            L::Not => op(OpCode::Not),
            L::Truth => op(OpCode::Bool),
            L::Eq => op(OpCode::Eq),
            L::Ne => op(OpCode::Ne),
            L::Lt => op(OpCode::Lt),
            L::Le => op(OpCode::Le),
            L::Gt => op(OpCode::Gt),
            L::Ge => op(OpCode::Ge),
            L::Is => op(OpCode::Is),
            L::IsNot => op(OpCode::IsNot),
            L::In => op(OpCode::In),
            L::NotIn => op(OpCode::NotIn),
            L::AttrLoad => op(OpCode::LoadAttr),
            L::AttrStore => op(OpCode::StoreAttr),
            L::AttrDel => op(OpCode::DelAttr),
            L::MethodLoad => op(OpCode::LoadMethod),
            L::SpecialMethodLoad => op(OpCode::LoadSpecialMethod),
            L::SuperMethodLoad => op(OpCode::LoadSuperMethod),
            L::ItemLoad => op(OpCode::Index),
            L::ItemStore => op(OpCode::StoreIndex),
            L::ItemDel => op(OpCode::DelIndex),
            L::SliceBuild => op(OpCode::BuildSlice),
            L::TupleBuild => op(OpCode::BuildTuple),
            L::ListBuild => op(OpCode::BuildList),
            L::SetBuild => op(OpCode::BuildSet),
            L::DictBuild => op(OpCode::BuildDict),
            L::ListAppend => runtime(OpKind::ListAppend),
            L::ListExtend => runtime(OpKind::ListExtend),
            L::SetAdd => runtime(OpKind::SetAdd),
            L::SetUpdate => runtime(OpKind::SetUpdate),
            L::DictSet => runtime(OpKind::DictSet),
            L::DictUpdate => runtime(OpKind::DictUpdate),
            L::TupleFromList => runtime(OpKind::TupleFromList),
            L::UnpackSequence => op(OpCode::UnpackSequence),
            L::UnpackStar => Emit::Missing(MissingPrimitive::UnpackStar),
            L::GetIter => op(OpCode::GetIter),
            L::IterNext => op(OpCode::IterNext),
            L::AsyncIter => runtime(OpKind::Aiter),
            L::AsyncNext => runtime(OpKind::Anext),
            L::Call => op(OpCode::Call),
            L::CallMethod => op(OpCode::CallMethod),
            L::CallLoadedMethod => op(OpCode::CallLoadedMethod),
            L::DirectCall => op(OpCode::DirectCall),
            L::CallArgsNew => runtime(OpKind::CallargsNew),
            L::CallArgsPushPos => runtime(OpKind::CallargsPushPos),
            L::CallArgsPushKw => runtime(OpKind::CallargsPushKw),
            L::CallArgsExpandStar => runtime(OpKind::CallargsExpandStar),
            L::CallArgsExpandKwStar => runtime(OpKind::CallargsExpandKwstar),
            L::CallArgsPushReceiver => op(OpCode::CallargsPushMethodReceiver),
            L::FunctionNew => runtime(OpKind::FuncNew),
            L::ClosureFunctionNew => runtime(OpKind::FuncNewClosure),
            L::CodeSlotSet => runtime(OpKind::CodeSlotSet),
            L::ClassDef => runtime(OpKind::ClassDef),
            L::ClassSetDefinition => runtime(OpKind::ClassSetDefinition),
            L::NamespaceBody => runtime(OpKind::NamespaceCodeCompiled),
            L::ClosureLoad => op(OpCode::ClosureLoad),
            L::ClosureStore => op(OpCode::ClosureStore),
            L::CellNew => runtime(OpKind::FrameHomeCell),
            L::CellLoad => runtime(OpKind::FrameHomeLoad),
            L::CellStore => runtime(OpKind::FrameHomeStore),
            L::CellClear => runtime(OpKind::FrameHomeClear),
            L::LocalDelete => op(OpCode::DeleteVar),
            L::Unbound => runtime(OpKind::Missing),
            L::GlobalLoad => op(OpCode::ModuleGetGlobal),
            L::GlobalStore => op(OpCode::ModuleSetAttr),
            L::GlobalDel => op(OpCode::ModuleDelGlobal),
            L::GlobalDelIfPresent => op(OpCode::ModuleDelGlobalIfPresent),
            L::NameLoad => op(OpCode::ModuleGetName),
            L::BuiltinRef => runtime(OpKind::BuiltinFunc),
            L::ModuleAttrLoad => op(OpCode::ModuleGetAttr),
            L::Import => op(OpCode::ModuleImportClosed),
            L::ImportFrom => op(OpCode::ModuleImportFrom),
            L::ImportStar => runtime(OpKind::ModuleImportStar),
            L::Raise => op(OpCode::Raise),
            L::RaiseFrom => runtime(OpKind::RaiseFrom),
            L::Reraise => runtime(OpKind::Reraise),
            L::ExceptionNewBuiltin => runtime(OpKind::ExceptionNewBuiltin),
            L::ExceptionMatch => runtime(OpKind::ExceptionMatchBuiltin),
            L::ExceptionPush => runtime(OpKind::ExceptionPush),
            L::ExceptionPop => runtime(OpKind::ExceptionPop),
            L::ExceptionClear => runtime(OpKind::ExceptionClear),
            L::ExceptionSetLast => runtime(OpKind::ExceptionSetLast),
            L::ExceptionCurrent => runtime(OpKind::ExceptionCurrent),
            L::ExceptionContextSet => runtime(OpKind::ExceptionContextSet),
            L::ExceptionGroupMatch => runtime(OpKind::ExceptiongroupMatch),
            L::ExceptionGroupCombine => runtime(OpKind::ExceptiongroupCombine),
            L::TryStart => op(OpCode::TryStart),
            L::TryEnd => op(OpCode::TryEnd),
            L::CheckException => op(OpCode::CheckException),
            L::StateYield => op(OpCode::StateYield),
            L::StateTransition => op(OpCode::StateTransition),
            L::StateSet => op(OpCode::StateSet),
            L::YieldValue => op(OpCode::Yield),
            L::YieldFromDelegate => op(OpCode::YieldFrom),
            L::GenSend => runtime(OpKind::GenSend),
            L::GenThrow => runtime(OpKind::GenThrow),
            L::GenClose => runtime(OpKind::GenClose),
            L::IsPending => op(OpCode::IsPending),
            L::TaskWait => op(OpCode::TaskWait),
            L::FrameSetLocation => op(OpCode::FrameSetLocation),
            L::FrameContextSet => op(OpCode::FrameContextSet),
            L::TraceEnter => runtime(OpKind::TraceEnterSlot),
            L::TraceExit => runtime(OpKind::TraceExit),
            L::FormatStr => runtime(OpKind::StrFromObj),
            L::FormatRepr => runtime(OpKind::ReprFromObj),
            L::FormatAscii => runtime(OpKind::AsciiFromObj),
            L::FormatSpec => runtime(OpKind::StringFormat),
            L::StringJoin => runtime(OpKind::StringJoin),
            L::TemplateBuild => Emit::Missing(MissingPrimitive::TemplateBuild),
            L::TypeAliasNew => Emit::Missing(MissingPrimitive::TypeAliasNew),
            L::TypeParamNew => Emit::Missing(MissingPrimitive::TypeParamNew),
            L::IsInstance => runtime(OpKind::Isinstance),
            L::Len => runtime(OpKind::Len),
            L::TypeOf => runtime(OpKind::TypeOf),
            L::MatchSequenceTest => Emit::Missing(MissingPrimitive::MatchSequenceTest),
            L::MatchMappingTest => Emit::Missing(MissingPrimitive::MatchMappingTest),
            L::MatchKeys => Emit::Missing(MissingPrimitive::MatchKeys),
            L::MatchClass => Emit::Missing(MissingPrimitive::MatchClass),
            L::DelBoundary => op(OpCode::DelBoundary),
            L::WarnCompile => op(OpCode::WarnStderr),
        }
    }

    pub const ALL: &'static [Self] = &[
        Self::ConstInt,
        Self::ConstBigInt,
        Self::ConstFloat,
        Self::ConstComplex,
        Self::ConstStr,
        Self::ConstBytes,
        Self::ConstBool,
        Self::ConstNone,
        Self::ConstEllipsis,
        Self::Add,
        Self::Sub,
        Self::Mul,
        Self::MatMul,
        Self::TrueDiv,
        Self::FloorDiv,
        Self::Mod,
        Self::Pow,
        Self::LShift,
        Self::RShift,
        Self::BitOr,
        Self::BitXor,
        Self::BitAnd,
        Self::InplaceAdd,
        Self::InplaceSub,
        Self::InplaceMul,
        Self::InplaceMatMul,
        Self::InplaceTrueDiv,
        Self::InplaceFloorDiv,
        Self::InplaceMod,
        Self::InplacePow,
        Self::InplaceLShift,
        Self::InplaceRShift,
        Self::InplaceBitOr,
        Self::InplaceBitXor,
        Self::InplaceBitAnd,
        Self::Neg,
        Self::Pos,
        Self::Invert,
        Self::Not,
        Self::Truth,
        Self::Eq,
        Self::Ne,
        Self::Lt,
        Self::Le,
        Self::Gt,
        Self::Ge,
        Self::Is,
        Self::IsNot,
        Self::In,
        Self::NotIn,
        Self::AttrLoad,
        Self::AttrStore,
        Self::AttrDel,
        Self::MethodLoad,
        Self::SpecialMethodLoad,
        Self::SuperMethodLoad,
        Self::ItemLoad,
        Self::ItemStore,
        Self::ItemDel,
        Self::SliceBuild,
        Self::TupleBuild,
        Self::ListBuild,
        Self::SetBuild,
        Self::DictBuild,
        Self::ListAppend,
        Self::ListExtend,
        Self::SetAdd,
        Self::SetUpdate,
        Self::DictSet,
        Self::DictUpdate,
        Self::TupleFromList,
        Self::UnpackSequence,
        Self::UnpackStar,
        Self::GetIter,
        Self::IterNext,
        Self::AsyncIter,
        Self::AsyncNext,
        Self::Call,
        Self::CallMethod,
        Self::CallLoadedMethod,
        Self::DirectCall,
        Self::CallArgsNew,
        Self::CallArgsPushPos,
        Self::CallArgsPushKw,
        Self::CallArgsExpandStar,
        Self::CallArgsExpandKwStar,
        Self::CallArgsPushReceiver,
        Self::FunctionNew,
        Self::ClosureFunctionNew,
        Self::CodeSlotSet,
        Self::ClassDef,
        Self::ClassSetDefinition,
        Self::NamespaceBody,
        Self::ClosureLoad,
        Self::ClosureStore,
        Self::CellNew,
        Self::CellLoad,
        Self::CellStore,
        Self::CellClear,
        Self::LocalDelete,
        Self::Unbound,
        Self::GlobalLoad,
        Self::GlobalStore,
        Self::GlobalDel,
        Self::GlobalDelIfPresent,
        Self::NameLoad,
        Self::BuiltinRef,
        Self::ModuleAttrLoad,
        Self::Import,
        Self::ImportFrom,
        Self::ImportStar,
        Self::Raise,
        Self::RaiseFrom,
        Self::Reraise,
        Self::ExceptionNewBuiltin,
        Self::ExceptionMatch,
        Self::ExceptionPush,
        Self::ExceptionPop,
        Self::ExceptionClear,
        Self::ExceptionSetLast,
        Self::ExceptionCurrent,
        Self::ExceptionContextSet,
        Self::ExceptionGroupMatch,
        Self::ExceptionGroupCombine,
        Self::TryStart,
        Self::TryEnd,
        Self::CheckException,
        Self::StateYield,
        Self::StateTransition,
        Self::StateSet,
        Self::YieldValue,
        Self::YieldFromDelegate,
        Self::GenSend,
        Self::GenThrow,
        Self::GenClose,
        Self::IsPending,
        Self::TaskWait,
        Self::FrameSetLocation,
        Self::FrameContextSet,
        Self::TraceEnter,
        Self::TraceExit,
        Self::FormatStr,
        Self::FormatRepr,
        Self::FormatAscii,
        Self::FormatSpec,
        Self::StringJoin,
        Self::TemplateBuild,
        Self::TypeAliasNew,
        Self::TypeParamNew,
        Self::IsInstance,
        Self::Len,
        Self::TypeOf,
        Self::MatchSequenceTest,
        Self::MatchMappingTest,
        Self::MatchKeys,
        Self::MatchClass,
        Self::DelBoundary,
        Self::WarnCompile,
    ];

    /// The in-place form of a binary operator (`AugAssign`).
    pub const fn inplace(self) -> Option<Self> {
        use LoweringOp as L;
        Some(match self {
            L::Add => L::InplaceAdd,
            L::Sub => L::InplaceSub,
            L::Mul => L::InplaceMul,
            L::MatMul => L::InplaceMatMul,
            L::TrueDiv => L::InplaceTrueDiv,
            L::FloorDiv => L::InplaceFloorDiv,
            L::Mod => L::InplaceMod,
            L::Pow => L::InplacePow,
            L::LShift => L::InplaceLShift,
            L::RShift => L::InplaceRShift,
            L::BitOr => L::InplaceBitOr,
            L::BitXor => L::InplaceBitXor,
            L::BitAnd => L::InplaceBitAnd,
            _ => return None,
        })
    }
}

/// `ast.operator` in CPython's order (`Add`, `Sub`, `Mult`, `MatMult`,
/// `Div`, `Mod`, `Pow`, `LShift`, `RShift`, `BitOr`, `BitXor`, `BitAnd`,
/// `FloorDiv`). The emitter maps Ruff's `Operator` with one exhaustive match
/// and indexes this table.
pub const BINARY_OPERATORS: [LoweringOp; 13] = [
    LoweringOp::Add,
    LoweringOp::Sub,
    LoweringOp::Mul,
    LoweringOp::MatMul,
    LoweringOp::TrueDiv,
    LoweringOp::Mod,
    LoweringOp::Pow,
    LoweringOp::LShift,
    LoweringOp::RShift,
    LoweringOp::BitOr,
    LoweringOp::BitXor,
    LoweringOp::BitAnd,
    LoweringOp::FloorDiv,
];

/// `ast.unaryop` in CPython's order (`Invert`, `Not`, `UAdd`, `USub`).
pub const UNARY_OPERATORS: [LoweringOp; 4] = [
    LoweringOp::Invert,
    LoweringOp::Not,
    LoweringOp::Pos,
    LoweringOp::Neg,
];

/// `ast.cmpop` in CPython's order (`Eq`, `NotEq`, `Lt`, `LtE`, `Gt`, `GtE`,
/// `Is`, `IsNot`, `In`, `NotIn`).
pub const COMPARE_OPERATORS: [LoweringOp; 10] = [
    LoweringOp::Eq,
    LoweringOp::Ne,
    LoweringOp::Lt,
    LoweringOp::Le,
    LoweringOp::Gt,
    LoweringOp::Ge,
    LoweringOp::Is,
    LoweringOp::IsNot,
    LoweringOp::In,
    LoweringOp::NotIn,
];

const fn same_opcode(a: OpCode, b: OpCode) -> bool {
    a as u16 == b as u16
}

/// Every origin agrees with the op-kind registry: a mapped kind keeps its
/// mapper opcode; an unmapped kind travels as a Copy-lifted carrier.
const fn origins_agree() -> bool {
    let mut index = 0;
    while index < LoweringOp::ALL.len() {
        if let Emit::Op {
            opcode,
            origin: Some(origin),
        } = LoweringOp::ALL[index].emit()
        {
            let agrees = match kind_to_opcode_table(origin) {
                Some(mapped) => same_opcode(mapped, opcode),
                None => same_opcode(opcode, OpCode::Copy),
            };
            if !agrees {
                return false;
            }
        }
        index += 1;
    }
    true
}

const _: () = assert!(
    origins_agree(),
    "a LoweringOp origin disagrees with op_kinds.toml"
);

/// `ALL` lists every variant once, in declaration order.
const fn all_complete() -> bool {
    let mut index = 0;
    while index < LoweringOp::ALL.len() {
        if LoweringOp::ALL[index] as usize != index {
            return false;
        }
        index += 1;
    }
    LoweringOp::ALL.len() == LoweringOp::WarnCompile as usize + 1
}

const _: () = assert!(
    all_complete(),
    "LoweringOp::ALL must list every variant in order"
);
