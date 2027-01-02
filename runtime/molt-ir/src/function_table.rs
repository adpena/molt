//! Typed function identity (HF-847 slice 1, design 78 "Slice 1: typed
//! identity").
//!
//! A [`FunctionId`] is a dense index into one document's function vector:
//! `SimpleIR::functions`, bodies and extern declarations alike. That vector
//! is the function table; no second registry repeats its rows (I1). Decode
//! resolves each function-reference op's wire symbol to an id once
//! ([`resolve_function_references`]); after decode no op carries a callee
//! name (I2). A transformation that removes, reorders or partitions the
//! vector rewrites every id through [`remap_function_ids`] (I4), so an id is
//! always valid in the document that holds it, and a row a batch appends is
//! visible only in its own batch document (C2).

use crate::deterministic_hash::HashMap;

use crate::FunctionIR;
use crate::class_identity::ClassIdCollision;

pub(crate) mod published;

/// Why a document's function references do not resolve. Each variant names
/// the function, operation, kind and symbol the decode refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FunctionReferenceError {
    /// Two rows define one compiled function symbol.
    DuplicateOwner { symbol: String },
    /// A reference operation carries no target symbol.
    MissingTarget {
        function: String,
        op_index: usize,
        kind: crate::OpKind,
    },
    /// A required target names no row, or an optional one also names no
    /// runtime entry.
    UnresolvedTarget {
        function: String,
        op_index: usize,
        kind: crate::OpKind,
        symbol: String,
    },
    /// A typed reference is invalid in this document.
    InvalidCallee {
        function: String,
        op_index: usize,
        kind: crate::OpKind,
        violation: CalleeViolation,
    },
    /// Another object defines these entries, and no provider gave their ABI.
    UnprovidedEntries(Vec<String>),
    /// The providers of these initializers gave them an ABI that the runtime does
    /// not call them through.
    InitializerAbi(Vec<String>),
    /// Two distinct class statements share one id.
    ClassIdCollision(ClassIdCollision),
}

impl std::fmt::Display for FunctionReferenceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::DuplicateOwner { symbol } => {
                write!(f, "compiled function symbol `{symbol}` has multiple owners")
            }
            Self::MissingTarget {
                function,
                op_index,
                kind,
            } => write!(
                f,
                "{function} op#{op_index}: {kind} missing static target symbol"
            ),
            Self::UnresolvedTarget {
                function,
                op_index,
                kind,
                symbol,
            } => write!(
                f,
                "{function} op#{op_index}: `{kind}` target `{symbol}` has no admitted function or runtime entry"
            ),
            Self::InvalidCallee {
                function,
                op_index,
                kind,
                violation,
            } => {
                write!(f, "{function} op#{op_index}: `{kind}` {violation}")
            }
            Self::UnprovidedEntries(symbols) => write!(
                f,
                "no provider gives the linkage ABI of these compiled entries: {}",
                symbols.join(", ")
            ),
            Self::InitializerAbi(symbols) => write!(
                f,
                "these module initializers do not have the linkage ABI of their registry rows: {}",
                symbols.join(", ")
            ),
            Self::ClassIdCollision(collision) => write!(f, "{collision}"),
        }
    }
}

impl std::error::Error for FunctionReferenceError {}

impl From<ClassIdCollision> for FunctionReferenceError {
    fn from(collision: ClassIdCollision) -> Self {
        Self::ClassIdCollision(collision)
    }
}

impl crate::FunctionReferenceRole {
    /// A stable cell gains a required target when Rust publishes the function
    /// signature on this read. Prior to publication its string payload is data.
    pub fn with_python_signature(self, has_signature: impl FnOnce() -> bool) -> Self {
        match self {
            Self::Published if has_signature() => Self::Required,
            Self::Published => Self::None,
            role => role,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CalleeViolation {
    NotReference,
    DualTarget,
    OutsideDocument(FunctionId),
}

impl std::fmt::Display for CalleeViolation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotReference => f.write_str("cannot carry a callee"),
            Self::DualTarget => f.write_str("carries both a callee and the symbol `s_value`"),
            Self::OutsideDocument(id) => write!(f, "names callee {} outside its document", id.0),
        }
    }
}

impl crate::OpIR {
    /// A resolved target replaces its spelling (I2). Check before either
    /// trusting an internal transport or projecting a portable body.
    pub(crate) fn checked_callee(&self) -> Result<Option<FunctionId>, CalleeViolation> {
        let Some(id) = self.callee else {
            return Ok(None);
        };
        if self.function_reference_role() == crate::FunctionReferenceRole::None {
            return Err(CalleeViolation::NotReference);
        }
        if self.s_value.is_some() {
            return Err(CalleeViolation::DualTarget);
        }
        Ok(Some(id))
    }
}

/// Dense identity of one function in its document (I1, I3, I4).
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
#[serde(transparent)]
pub struct FunctionId(pub u32);

impl FunctionId {
    pub fn index(self) -> usize {
        self.0 as usize
    }

    pub fn from_index(index: usize) -> Self {
        Self(u32::try_from(index).expect("function table exceeds the u32 FunctionId domain"))
    }
}

/// Whether a row has a body in this document.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FunctionRowKind {
    Body,
    Extern,
}

/// A projection of one document's function vector for consumers that do not
/// hold the vector (the TIR module, a backend's call lowering). Structure of
/// arrays indexed by [`FunctionId`]. Built at a boundary by [`Self::of`]; it
/// never diverges from the vector it was built from.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FunctionTable {
    symbols: Vec<String>,
    kinds: Vec<FunctionRowKind>,
}

impl FunctionTable {
    /// One row per function, in vector order.
    pub fn of(functions: &[FunctionIR]) -> Self {
        Self {
            symbols: functions.iter().map(|f| f.name.clone()).collect(),
            kinds: functions
                .iter()
                .map(|f| {
                    if f.is_extern {
                        FunctionRowKind::Extern
                    } else {
                        FunctionRowKind::Body
                    }
                })
                .collect(),
        }
    }

    /// Rows from `(symbol, kind)` pairs in document order, for a consumer that
    /// holds lifted bodies rather than the vector itself.
    pub fn from_rows<'a>(rows: impl IntoIterator<Item = (&'a str, FunctionRowKind)>) -> Self {
        let (symbols, kinds) = rows
            .into_iter()
            .map(|(symbol, kind)| (symbol.to_string(), kind))
            .unzip();
        Self { symbols, kinds }
    }

    /// The linker symbol of `id` (I7). Panics on an id from another
    /// document (I3).
    pub fn symbol(&self, id: FunctionId) -> &str {
        self.symbols.get(id.index()).unwrap_or_else(|| {
            panic!(
                "FunctionId {} is outside its table of {}",
                id.0,
                self.symbols.len()
            )
        })
    }

    pub fn kind(&self, id: FunctionId) -> FunctionRowKind {
        self.kinds[id.index()]
    }

    /// Whether `id` has a body in this document.
    pub fn defines(&self, id: FunctionId) -> bool {
        self.kind(id) == FunctionRowKind::Body
    }

    pub fn len(&self) -> usize {
        self.symbols.len()
    }

    pub fn is_empty(&self) -> bool {
        self.symbols.is_empty()
    }

    pub fn ids(&self) -> impl Iterator<Item = FunctionId> + '_ {
        (0..self.symbols.len()).map(FunctionId::from_index)
    }

    /// Append the row of a function a pass creates (megafunction split).
    pub fn push(&mut self, function: &FunctionIR) -> FunctionId {
        let id = FunctionId::from_index(self.symbols.len());
        self.symbols.push(function.name.clone());
        self.kinds.push(if function.is_extern {
            FunctionRowKind::Extern
        } else {
            FunctionRowKind::Body
        });
        id
    }
}

/// A set of functions as a bitset over one table.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FunctionSet {
    words: Vec<u64>,
}

impl FunctionSet {
    pub fn with_capacity(len: usize) -> Self {
        Self {
            words: vec![0; len.div_ceil(64)],
        }
    }

    pub fn insert(&mut self, id: FunctionId) -> bool {
        let (word, bit) = (id.index() / 64, id.index() % 64);
        if word >= self.words.len() {
            self.words.resize(word + 1, 0);
        }
        let mask = 1u64 << bit;
        let fresh = self.words[word] & mask == 0;
        self.words[word] |= mask;
        fresh
    }

    pub fn contains(&self, id: FunctionId) -> bool {
        let (word, bit) = (id.index() / 64, id.index() % 64);
        self.words
            .get(word)
            .is_some_and(|value| value & (1u64 << bit) != 0)
    }

    pub fn iter(&self) -> impl Iterator<Item = FunctionId> + '_ {
        self.words.iter().enumerate().flat_map(|(word, value)| {
            (0..64)
                .filter(move |bit| value & (1u64 << bit) != 0)
                .map(move |bit| FunctionId::from_index(word * 64 + bit))
        })
    }

    pub fn len(&self) -> usize {
        self.words.iter().map(|w| w.count_ones() as usize).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.words.iter().all(|w| *w == 0)
    }
}

impl FromIterator<FunctionId> for FunctionSet {
    fn from_iter<T: IntoIterator<Item = FunctionId>>(ids: T) -> Self {
        let mut set = Self::default();
        for id in ids {
            set.insert(id);
        }
        set
    }
}

/// Resolve each function-reference op's wire symbol to a [`FunctionId`] in
/// `functions`, once, at decode (D2). A resolved op carries `callee` and no
/// `s_value`. An op whose generated role requires a compiled function
/// (`call_internal`, `call_guarded`, `func_new`, `func_new_closure`; the
/// generated `simpleir_function_reference_roles` table) and names no row is a
/// decode error: a caller that spells a callee instead of
/// reading the definer's symbol fails here, not in a late lowering. An
/// optional reference (`call`, `alloc_task`, ...) whose symbol names no row
/// keeps it: that is its runtime or external target, decoded at TIR ingest
/// (HF-821 B1).
///
/// Requires: `functions` as the wire delivered them; an op that already
/// carries `callee` came from an internal transport and is left as is.
/// Ensures: I2 and I3 for every op.
/// Raises: Err for competing function owners or unresolved symbol references.
pub fn resolve_function_references(
    functions: &mut [FunctionIR],
) -> Result<(), FunctionReferenceError> {
    resolve_function_references_in(functions, OutsideSymbols::Reject)?;
    published::link_reads(functions);
    Ok(())
}

/// What decode does with a required reference whose symbol names no row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutsideSymbols {
    /// A whole program: the symbol is a spelled callee no definer compiled.
    Reject,
    /// A fragment checked on its own (a megafunction split's stub and
    /// chunks): the symbol names a row of the enclosing document.
    Keep,
}

/// Resolve wire and descriptor symbols in the enclosing document's row order.
pub fn function_ids_by_symbol(functions: &[FunctionIR]) -> HashMap<&str, FunctionId> {
    functions
        .iter()
        .enumerate()
        .map(|(index, f)| (f.name.as_str(), FunctionId::from_index(index)))
        .collect()
}

/// [`resolve_function_references`] with an explicit policy for symbols
/// outside `functions`.
pub fn resolve_function_references_in(
    functions: &mut [FunctionIR],
    outside: OutsideSymbols,
) -> Result<(), FunctionReferenceError> {
    let by_symbol = function_ids_by_symbol(functions);
    if by_symbol.len() != functions.len() {
        let duplicate = functions
            .iter()
            .enumerate()
            .find(|(index, function)| {
                by_symbol[function.name.as_str()] != FunctionId::from_index(*index)
            })
            .expect("a function symbol with multiple owners");
        return Err(FunctionReferenceError::DuplicateOwner {
            symbol: duplicate.1.name.clone(),
        });
    }
    let mut resolved: Vec<(usize, usize, FunctionId)> = Vec::new();
    for (function_index, function) in functions.iter().enumerate() {
        for (op_index, op) in function.ops.iter().enumerate() {
            let invalid = |violation| FunctionReferenceError::InvalidCallee {
                function: function.name.clone(),
                op_index,
                kind: op.kind,
                violation,
            };
            if let Some(id) = op.checked_callee().map_err(invalid)? {
                if id.index() >= functions.len() {
                    return Err(invalid(CalleeViolation::OutsideDocument(id)));
                }
                continue;
            }
            if let Some(id) = bind_function_reference(
                &function.name,
                op_index,
                op.kind,
                op.function_reference_role(),
                op.s_value.as_deref(),
                &by_symbol,
                outside,
            )? {
                resolved.push((function_index, op_index, id));
            }
        }
    }
    for (function_index, op_index, id) in resolved {
        let op = &mut functions[function_index].ops[op_index];
        op.callee = Some(id);
        op.s_value = None;
    }
    Ok(crate::class_identity::check_class_identities(functions)?)
}

pub(crate) fn bind_function_reference(
    caller: &str,
    index: usize,
    kind: crate::OpKind,
    role: crate::FunctionReferenceRole,
    symbol: Option<&str>,
    symbols: &HashMap<&str, FunctionId>,
    outside: OutsideSymbols,
) -> Result<Option<FunctionId>, FunctionReferenceError> {
    use crate::FunctionReferenceRole::{None as NonReference, Required};
    if role == NonReference {
        return Ok(None);
    }
    let Some(symbol) = symbol.filter(|value| !value.is_empty()) else {
        if role == Required || kind == crate::OpKind::Call {
            return Err(FunctionReferenceError::MissingTarget {
                function: caller.to_owned(),
                op_index: index,
                kind,
            });
        }
        return Ok(None);
    };
    match symbols.get(symbol).copied() {
        None if outside == OutsideSymbols::Reject
            && (role == Required
                || crate::tir::call_targets::runtime_symbol_for_kind(kind, symbol).is_none()) =>
        {
            Err(FunctionReferenceError::UnresolvedTarget {
                function: caller.to_owned(),
                op_index: index,
                kind,
                symbol: symbol.to_owned(),
            })
        }
        target => Ok(target),
    }
}

/// Rewrite every `callee` in `functions` through `map` (old index -> new
/// id). The one helper for a transformation that removes, reorders or
/// partitions a document's function vector (I4).
///
/// Requires: `map[old]` is `Some` for every id an op of `functions` names.
/// Raises: panics naming the function and the dropped id otherwise; a
/// dangling reference is a broken transformation, never a fallback.
pub fn remap_function_ids(functions: &mut [FunctionIR], map: &[Option<FunctionId>]) {
    for function in functions.iter_mut() {
        for op in &mut function.ops {
            remap_callee(&mut op.callee, map, &function.name);
        }
    }
}

/// Apply a document row transformation to one reference in either transport
/// or terminal TIR. An omitted target is a producer error in both forms.
pub fn remap_callee(callee: &mut Option<FunctionId>, map: &[Option<FunctionId>], owner: &str) {
    if let Some(old) = *callee {
        *callee = Some(map.get(old.index()).copied().flatten().unwrap_or_else(|| {
            panic!(
                "{owner}: callee FunctionId {} has no row after the transformation",
                old.0
            )
        }));
    }
}

/// Keep the functions `keep` selects and compact ids (dead-function
/// elimination). Returns the old-index -> new-id map it applied.
pub fn retain_functions(
    functions: &mut Vec<FunctionIR>,
    mut keep: impl FnMut(&FunctionIR) -> bool,
) -> Vec<Option<FunctionId>> {
    let mut map = Vec::with_capacity(functions.len());
    let mut next = 0usize;
    let mut kept = Vec::with_capacity(functions.len());
    for function in functions.drain(..) {
        if keep(&function) {
            map.push(Some(FunctionId::from_index(next)));
            next += 1;
            kept.push(function);
        } else {
            map.push(None);
        }
    }
    remap_function_ids(&mut kept, &map);
    *functions = kept;
    map
}

/// Keep the rows `keep` names, with `side[i]` the fact of row `i`, and compact
/// ids through [`retain_functions`]. Returns the old-index -> new-id map.
pub fn retain_rows_with<T>(
    functions: &mut Vec<FunctionIR>,
    side: &mut Vec<T>,
    keep: &FunctionSet,
) -> Vec<Option<FunctionId>> {
    assert_eq!(
        functions.len(),
        side.len(),
        "row facts must align with rows"
    );
    let mut index = 0usize;
    *side = std::mem::take(side)
        .into_iter()
        .enumerate()
        .filter_map(|(row, fact)| keep.contains(FunctionId::from_index(row)).then_some(fact))
        .collect();
    retain_functions(functions, |_| {
        index += 1;
        keep.contains(FunctionId::from_index(index - 1))
    })
}

/// Build a sub-document (a batch, a partition, an object job) from bodies of
/// one document: `bodies[i]` (with its id `old` in the source document)
/// becomes row `i`; then each source row the bodies reference that is not
/// among them becomes one extern declaration, in first-use order,
/// `declaration(old)` supplying it. Every callee is rewritten to the
/// sub-document's ids, so an id never crosses documents (I4, C2).
///
/// Requires: each body's callees index the source document.
/// Ensures: the result resolves every callee in itself.
pub fn project_document(
    bodies: Vec<(FunctionId, FunctionIR)>,
    declaration: impl FnMut(FunctionId) -> FunctionIR,
) -> Vec<FunctionIR> {
    let (mut functions, externs) = project_document_rows(bodies, declaration, |body, remap| {
        for op in &mut body.ops {
            op.callee = op.callee.map(&mut *remap);
        }
    });
    functions.extend(externs);
    functions
}

/// Project rows in original order. A row may remap admitted symbolic edges
/// from its body handle without decoding the operation array.
pub fn project_document_rows<T>(
    rows: Vec<(FunctionId, T)>,
    mut declaration: impl FnMut(FunctionId) -> FunctionIR,
    mut remap_row: impl FnMut(&mut T, &mut dyn FnMut(FunctionId) -> FunctionId),
) -> (Vec<T>, Vec<FunctionIR>) {
    let mut map: HashMap<FunctionId, FunctionId> = rows
        .iter()
        .enumerate()
        .map(|(index, (old, _))| (*old, FunctionId::from_index(index)))
        .collect();
    let mut functions: Vec<_> = rows.into_iter().map(|(_, row)| row).collect();
    let mut externs: Vec<FunctionIR> = Vec::new();
    let base = functions.len();
    for row in &mut functions {
        remap_row(row, &mut |old| {
            let next = FunctionId::from_index(base + externs.len());
            *map.entry(old).or_insert_with(|| {
                let mut row = declaration(old);
                if !row.is_extern {
                    row = row
                        .extern_declaration()
                        .unwrap_or_else(|error| panic!("invalid projected declaration: {error}"));
                }
                externs.push(row);
                next
            })
        });
    }
    (functions, externs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{FunctionReturnAbi, OpIR, OpKind};

    fn function(name: &str, ops: Vec<OpIR>) -> FunctionIR {
        FunctionIR {
            module: None,
            name: name.into(),
            return_abi: FunctionReturnAbi::Void,
            params: vec![],
            ops,
            param_types: None,
            source_file: None,
            is_extern: false,
            execution_context: Default::default(),
            codegen_partition: false,
            frame_locals_exposed: false,
            entries_resolved: false,
            code_temperature: Default::default(),
            execution_kind: Default::default(),
            parameter_custody: vec![],
        }
    }

    fn named(kind: OpKind, symbol: &str) -> OpIR {
        OpIR {
            s_value: Some(symbol.into()),
            ..OpIR::new(kind)
        }
    }

    #[test]
    fn decode_moves_each_defined_symbol_into_a_typed_callee() {
        let len = crate::runtime_fn_generated::RuntimeFn::Len.symbol();
        let mut functions = vec![
            function(
                "entry",
                vec![
                    named(OpKind::CallInternal, "helper"),
                    named(OpKind::Call, len),
                ],
            ),
            function("helper", vec![]),
        ];
        resolve_function_references(&mut functions).unwrap();
        let ops = &functions[0].ops;
        assert_eq!(ops[0].callee, Some(FunctionId(1)));
        // A runtime entry outside the table stays: TIR ingest decodes its
        // runtime target (HF-821 B1).
        assert_eq!(ops[1].callee, None);
        assert_eq!(ops[1].s_value.as_deref(), Some(len));
    }

    #[test]
    fn decode_refuses_a_spelled_callee_that_no_definer_compiled() {
        // `import m; m.main()`: the definer compiled `main` under a counter
        // suffix, so the caller's spelled `py.m.main` names nothing.
        let mut functions = vec![
            function("entry", vec![named(OpKind::CallGuarded, "py.m.main")]),
            function("py.m.main_1", vec![]),
        ];
        let error = resolve_function_references(&mut functions).unwrap_err();
        assert!(
            matches!(
                &error,
                FunctionReferenceError::UnresolvedTarget {
                    kind: OpKind::CallGuarded,
                    symbol,
                    ..
                } if symbol == "py.m.main"
            ),
            "{error}"
        );
    }

    #[test]
    fn invalid_internal_reference_leaves_wire_calls_unresolved() {
        for (kind, id, cause) in [
            (
                OpKind::RetVoid,
                FunctionId(0),
                CalleeViolation::NotReference,
            ),
            (
                OpKind::Call,
                FunctionId(1),
                CalleeViolation::OutsideDocument(FunctionId(1)),
            ),
        ] {
            let mut invalid = OpIR::new(kind);
            invalid.callee = Some(id);
            let mut functions = vec![function(
                "entry",
                vec![named(OpKind::Call, "entry"), invalid],
            )];
            assert!(matches!(
                resolve_function_references(&mut functions),
                Err(FunctionReferenceError::InvalidCallee { op_index: 1, violation, .. }) if violation == cause
            ));
            assert_eq!(functions[0].ops[0].s_value.as_deref(), Some("entry"));
            assert_eq!(functions[0].ops[0].callee, None);
        }
    }

    #[test]
    fn retain_compacts_ids_and_rewrites_every_callee() {
        let mut functions = vec![
            function("entry", vec![named(OpKind::CallInternal, "kept")]),
            function("dead", vec![]),
            function("kept", vec![]),
        ];
        resolve_function_references(&mut functions).unwrap();
        assert_eq!(functions[0].ops[0].callee, Some(FunctionId(2)));
        let map = retain_functions(&mut functions, |f| f.name != "dead");
        assert_eq!(map, vec![Some(FunctionId(0)), None, Some(FunctionId(1))]);
        assert_eq!(functions[0].ops[0].callee, Some(FunctionId(1)));
        assert_eq!(FunctionTable::of(&functions).symbol(FunctionId(1)), "kept");
    }

    #[test]
    #[should_panic(expected = "has no row after the transformation")]
    fn retain_refuses_to_drop_a_referenced_function() {
        let mut functions = vec![
            function("entry", vec![named(OpKind::CallInternal, "helper")]),
            function("helper", vec![]),
        ];
        resolve_function_references(&mut functions).unwrap();
        retain_functions(&mut functions, |f| f.name != "helper");
    }

    #[test]
    fn function_set_is_a_bitset_over_ids() {
        let mut set = FunctionSet::with_capacity(3);
        assert!(set.insert(FunctionId(70)));
        assert!(!set.insert(FunctionId(70)));
        assert!(set.insert(FunctionId(1)));
        assert!(set.contains(FunctionId(1)) && !set.contains(FunctionId(2)));
        assert_eq!(
            set.iter().collect::<Vec<_>>(),
            [FunctionId(1), FunctionId(70)]
        );
        assert_eq!(set.len(), 2);
    }
}
