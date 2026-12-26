//! CPython's symbol table (`Python/symtable.c`) for one target minor.
//!
//! Collect declarations before resolving lexical owners. CPython determines
//! which scopes see a binding and the observable order of code-object names.
//! Molt keeps the occurrence and storage facts together. Discovery reads
//! two facts from it: every name a module's code can reach in its namespace
//! (the module table's symbols and each nested table's global symbols) and
//! the names module initialization binds. Version differences follow each
//! minor's source: 3.12 and 3.13 visit annotations in the enclosing scope;
//! 3.14 and later give them annotation scopes (PEP 649); the async, `await`
//! and misplaced-`__future__` checks moved into the symbol table in 3.14.
//!
//! A source the symbol table refuses (a compile-time `SyntaxError` that the
//! parser accepts) yields [`SymtableError`], as `symtable.symtable` raises.
//! Proof: the CPython differential compares both facts with each minor's
//! own `symtable` over its standard library, SQLGlot and Ruff's corpus.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use crate::TargetMinor;
use crate::closed_world::scan::{CallableDeclaration, FunctionKind};
use crate::symbol::{LocalSymbol, LocalSymbols};
use crate::tree::{Constant, Ctx, Node, NodeId, Position, Tree};

pub(crate) const DEF_GLOBAL: u32 = 1;
pub(crate) const DEF_LOCAL: u32 = 2;
pub(crate) const DEF_PARAM: u32 = 4;
pub(crate) const DEF_NONLOCAL: u32 = 8;
pub(crate) const USE: u32 = 16;
const DEF_FREE_CLASS: u32 = 32;
pub(crate) const DEF_IMPORT: u32 = 64;
const DEF_ANNOT: u32 = 128;
const DEF_COMP_ITER: u32 = 256;
const DEF_TYPE_PARAM: u32 = 512;
const DEF_COMP_CELL: u32 = 1024;
const DEF_BOUND: u32 = DEF_LOCAL | DEF_PARAM | DEF_IMPORT;

/// A name's resolved scope (`symtable.h`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    Local,
    GlobalExplicit,
    GlobalImplicit,
    Free,
    Cell,
}

/// Lexical block kinds exposed by CPython's symbol table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Block {
    Module,
    Function,
    Class,
    Annotation,
    TypeVariable,
    TypeAlias,
    TypeParameters,
}

enum TypeParameterOwner {
    Function { keyword_defaults: bool },
    Class,
    Alias,
}

/// The compile-time error `symtable.symtable` raises.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SymtableError {
    pub message: String,
    pub line: u32,
    pub kind: SymtableErrorKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SymtableErrorKind {
    Syntax,
    ModuleScopeNonlocal { column: u32 },
}

type Result<T> = std::result::Result<T, SymtableError>;

/// Implicit cells of one class code object, captured by its child scopes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ClassCells {
    pub class: bool,
    pub namespace: bool,
    pub conditional_annotations: bool,
}

/// A symbol table entry (`PySTEntryObject`).
#[derive(Debug)]
pub struct Entry {
    pub(crate) declarations: Arc<crate::lexical::Declarations>,
    execution: Option<NodeId>,
    parent: Option<usize>,
    block: Block,
    /// The table's name (`ste_name`): what `is_namespace` matches.
    name: Box<str>,
    /// Symbol flags in insertion order (`ste_symbols`).
    symbols: Vec<(Box<str>, u32)>,
    augmented: HashSet<LocalSymbol>,
    pub(crate) counts: HashMap<LocalSymbol, u32>,
    index: HashMap<Box<str>, usize>,
    /// Resolved scopes after analysis.
    scopes: HashMap<Box<str>, Scope>,
    children: Vec<usize>,
    comprehension: Option<NodeId>,
    generator: bool,
    coroutine: bool,
    last_suspension: Option<NodeId>,
    can_see_class_scope: bool,
    mangled_names: Option<usize>,
    annotation_block: Option<usize>,
    type_expression: Option<NodeId>,
    has_conditional_annotations: bool,
    class_cells: ClassCells,
    in_conditional_block: bool,
    in_try_block: bool,
    comp_iter_target: bool,
    comp_iter_expr: u32,
    in_unevaluated_annotation: bool,
    comp_inlined: bool,
}

impl Entry {
    fn new(block: Block, name: &str) -> Self {
        Self {
            declarations: Default::default(),
            execution: None,
            parent: None,
            block,
            name: name.into(),
            symbols: Vec::new(),
            augmented: HashSet::new(),
            counts: HashMap::new(),
            index: HashMap::new(),
            scopes: HashMap::new(),
            children: Vec::new(),
            comprehension: None,
            generator: false,
            coroutine: false,
            last_suspension: None,
            can_see_class_scope: false,
            mangled_names: None,
            annotation_block: None,
            type_expression: None,
            has_conditional_annotations: false,
            class_cells: ClassCells::default(),
            in_conditional_block: false,
            in_try_block: false,
            comp_iter_target: false,
            comp_iter_expr: 0,
            in_unevaluated_annotation: false,
            comp_inlined: false,
        }
    }

    fn flags(&self, name: &str) -> u32 {
        self.index.get(name).map_or(0, |&at| self.symbols[at].1)
    }

    fn set_flags(&mut self, name: &str, flags: u32) {
        match self.index.get(name) {
            Some(&at) => self.symbols[at].1 = flags,
            None => {
                self.index.insert(name.into(), self.symbols.len());
                self.symbols.push((name.into(), flags));
            }
        }
    }

    fn contains(&self, name: &str) -> bool {
        self.index.contains_key(name)
    }

    fn remove(&mut self, name: &str) {
        if let Some(at) = self.index.remove(name) {
            self.symbols.remove(at);
            for slot in self.index.values_mut() {
                if *slot > at {
                    *slot -= 1;
                }
            }
        }
    }

    fn is_function_like(&self) -> bool {
        matches!(
            self.block,
            Block::Function
                | Block::Annotation
                | Block::TypeVariable
                | Block::TypeAlias
                | Block::TypeParameters
        )
    }

    // CPython codegen_push_inlined_comprehension_locals allocates a save
    // slot before entering the body, even for a global walrus destination.
    fn saved_locals(&self) -> impl Iterator<Item = &str> {
        self.symbols.iter().filter_map(move |(name, flags)| {
            (flags & (DEF_LOCAL | DEF_NONLOCAL) == DEF_LOCAL).then_some(name.as_ref())
        })
    }

    /// The arguments of a type parameter scope, and then each parameter
    /// that no nested scope captures.
    pub(crate) fn type_parameter_locals(&self) -> impl Iterator<Item = &str> {
        self.symbols.iter().filter_map(|(name, flags)| {
            (flags & (DEF_PARAM | DEF_TYPE_PARAM) != 0 && self.scope(name) == Some(Scope::Local))
                .then_some(name.as_ref())
        })
    }

    fn iteration_targets(&self) -> impl Iterator<Item = &str> {
        self.declarations
            .bound
            .iter()
            .filter(|name| self.flags(name) & DEF_COMP_ITER != 0)
            .map(AsRef::as_ref)
    }

    /// The table's symbol names, in insertion order.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.symbols.iter().map(|(name, _)| &**name)
    }

    fn uses<'a>(&'a self, names: &'a LocalSymbols) -> impl Iterator<Item = (&'a str, LocalSymbol)> {
        self.symbols.iter().filter_map(move |(name, flags)| {
            let symbol = names.find(name).expect("indexed symbol");
            (flags & (USE | DEF_NONLOCAL) != 0 || self.augmented.contains(&symbol))
                .then_some((name.as_ref(), symbol))
        })
    }

    pub(crate) fn cells(&self) -> BTreeSet<Box<str>> {
        self.names()
            .filter(|name| self.scope(name) == Some(Scope::Cell))
            .map(Into::into)
            .collect()
    }
    pub(crate) fn rebinds(&self, name: &str) -> bool {
        self.flags(name) & (DEF_LOCAL | DEF_IMPORT | DEF_GLOBAL | DEF_NONLOCAL) != 0
    }
    pub fn symbol_scopes(&self) -> impl Iterator<Item = (&str, Option<Scope>)> {
        self.names().map(|name| (name, self.scope(name)))
    }

    pub(crate) fn declarations_with_flags(&self) -> impl Iterator<Item = (&str, u32)> {
        self.symbols
            .iter()
            .map(|(name, flags)| (name.as_ref(), *flags))
    }

    fn scope(&self, name: &str) -> Option<Scope> {
        self.scopes.get(name).copied()
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub(crate) fn execution(&self) -> Option<NodeId> {
        self.execution
    }

    /// Locals-plus closure suffix before co_varnames folds shared slots
    /// into the fast prefix. CPython compile.c:dictbytype sorts the two
    /// dictionaries independently, then appends the implicit class cells.
    pub fn closure_names(&self) -> (Vec<Box<str>>, Vec<Box<str>>) {
        let mut cells = Vec::new();
        let mut free = Vec::new();
        for (name, flags) in &self.symbols {
            let scope = self.scope(name);
            if scope == Some(Scope::Cell) || flags & DEF_COMP_CELL != 0 {
                cells.push(name.clone());
            }
            if scope == Some(Scope::Free) || flags & DEF_FREE_CLASS != 0 {
                free.push(name.clone());
            }
        }
        cells.sort_unstable();
        free.sort_unstable();
        if self.block == Block::Class {
            for (captured, name) in [
                (self.class_cells.class, "__class__"),
                (self.class_cells.namespace, CLASS_MAPPING_CELL),
                (
                    self.class_cells.conditional_annotations,
                    CONDITIONAL_ANNOTATIONS,
                ),
            ] {
                if captured && !cells.iter().any(|k| k.as_ref() == name) {
                    cells.push(Box::from(name));
                }
            }
        }
        (cells, free)
    }

    pub fn block(&self) -> Block {
        self.block
    }
}

pub(crate) const GENERATOR_NAME: &str = "<genexpr>";

pub(crate) fn comprehension_code_name(node: &Node) -> &'static str {
    match node {
        Node::GeneratorExp { .. } => GENERATOR_NAME,
        Node::ListComp { .. } => "<listcomp>",
        Node::SetComp { .. } => "<setcomp>",
        Node::DictComp { .. } => "<dictcomp>",
        _ => unreachable!("comprehension scope"),
    }
}

pub(crate) const OUTER_ITERATOR: &str = ".0";
pub(crate) const LAMBDA_NAME: &str = "<lambda>";

#[derive(Debug)]
struct FunctionScope {
    definition: NodeId,
    entry: usize,
    module_level: bool,
}

/// Resolved code scope for an alias value, type bound or default.
/// Expression identity distinguishes both thunks of a single parameter.
pub struct TypeEvaluator {
    pub frame: Option<FrameBindings>,
    pub captures: Option<Vec<BindingId>>,
    pub name: Box<str>,
    pub freevars: Vec<Box<str>>,
    pub globals: Vec<Box<str>>,
    pub variables: Vec<Box<str>>,
    pub cellvars: Vec<Box<str>>,
}
pub const DEFAULTS: &str = ".defaults";
pub const KEYWORD_DEFAULTS: &str = ".kwdefaults";
pub const GENERIC_BASE: &str = ".generic_base";
pub const TYPE_TUPLE: &str = ".type_params";
pub const TYPE_FORMAT: &str = ".format";
pub const CLASS_ANNOTATE: &str = "__annotate_func__";
pub const CONDITIONAL_ANNOTATIONS: &str = "__conditional_annotations__";
pub const CLASS_MAPPING_CELL: &str = "__classdict__";

/// A module symbol can be written by a nested explicit global import.
/// Only module-level imports count for CPython stack-call selection, but
/// every possible imported member contributes to acquisition requirements.
#[derive(Default, Clone, Debug)]
struct ImportBinding {
    module_level: bool,
    members: Vec<NodeId>,
}

#[derive(Default, Clone, Debug)]
pub struct ModuleImports(BTreeMap<Box<str>, ImportBinding>);

impl ModuleImports {
    pub(crate) fn defined_at_module_level(&self, name: &str) -> bool {
        self.0.get(name).is_some_and(|binding| binding.module_level)
    }

    pub fn members(&self, name: &str) -> &[NodeId] {
        self.0
            .get(name)
            .map_or(&[], |binding| binding.members.as_slice())
    }
}

/// The closure of the scope that evaluates one statement's type parameters.
pub(crate) struct TypeParameterClosure {
    pub owner: NodeId,
    pub freevars: Vec<LocalSymbol>,
    pub cellvars: Vec<Box<str>>,
}

/// Scope data consumed by code-object and class publication.
#[derive(Default)]
pub(crate) struct CodeMetadata {
    pub suspended_methods: BTreeSet<NodeId>,
    pub classes: HashMap<NodeId, ClassCells>,
    pub evaluators: Vec<(NodeId, TypeEvaluator)>,
    pub type_parameters: Vec<TypeParameterClosure>,
    pub freevars: HashMap<NodeId, Vec<LocalSymbol>>,
    pub cellvars: HashMap<NodeId, Vec<Box<str>>>,
    pub functions: Arc<HashMap<NodeId, CallableDeclaration>>,
    pub module_imports: ModuleImports,
    pub static_attributes: HashMap<NodeId, Vec<Box<str>>>,
}

#[derive(Default, Debug)]
pub(crate) struct BindingWrites {
    pub module: HashMap<NodeId, Vec<LocalSymbol>>,
    pub globals: BTreeSet<LocalSymbol>,
    pub annotations: HashMap<NodeId, usize>,
    pub(crate) names: LocalSymbols,
    sites: Vec<Option<(usize, LocalSymbol, Evaluation)>>,
    aliases: HashMap<NodeId, usize>,
    pub(crate) star_import: bool,
}

impl BindingWrites {
    pub(crate) fn is_global_write(&self, name: &str) -> bool {
        self.names
            .find(name)
            .is_some_and(|id| self.globals.contains(&id))
    }

    pub(crate) fn global_names(&self) -> impl Iterator<Item = Box<str>> + '_ {
        self.globals.iter().map(|&id| self.names.get(id).into())
    }
}

impl Tree {
    pub fn may_write_global_from_child(&self, name: &str) -> bool {
        self.symbol_table()
            .map_or(true, |table| table.writes.is_global_write(name))
    }

    pub(crate) fn symbol_table(&self) -> std::result::Result<&Arc<SymbolTable>, &SymtableError> {
        self.symbols
            .get_or_init(|| analyze(self, self.target).map(Arc::new))
            .as_ref()
    }
}

#[derive(Debug)]
pub struct SymbolTable {
    pub(crate) writes: BindingWrites,
    resolved: Vec<HashMap<LocalSymbol, NameAccess>>,
    borrowed_homes: HashSet<FrameHome>,
    pub(crate) definitions: HashMap<NodeId, usize>,
    imports: ModuleImports,
    entries: Vec<Entry>,
    functions: Vec<FunctionScope>,
    suspended_methods: BTreeSet<NodeId>,
    static_attributes: HashMap<usize, BTreeSet<Box<str>>>,
}

/// Where a name read or written in a scope lives.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Storage<Owner> {
    /// A function or comprehension local that no nested scope captures.
    Fast,
    /// A class body's namespace entry. A read that may find it unbound falls
    /// back to the globals and builtins (`LOAD_NAME`).
    ClassNamespace,
    /// The module's global namespace. A read that may find it unbound falls
    /// back to the builtins.
    Global,
    /// A cell owned by this function scope (its own captured local, or the
    /// target of a nested `nonlocal`), or the implicit `__class__` cell of the
    /// class a method reads it from.
    Cell(Owner),
    /// PEP 695 captures a parameter from an implicit evaluator. Its owner
    /// is a symbol-table entry, not a body in the execution graph.
    TypeParameterCell(usize),
    /// A required enclosing cell has no defining scope. Never a global.
    UnresolvedOwner,
}

/// Where a load probes before its lexical storage. Stores and
/// deletions go straight to that storage.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Lookup {
    Direct,
    Module,
    Class,
    ClassMapping,
}

/// Storage and lookup order are resolved together before building
/// any execution graph. Inlining changes neither the lexical entry
/// nor the identity of a captured cell.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NameAccess {
    pub storage: Storage<usize>,
    pub lookup: Lookup,
    /// Lexical binding owner, including a fast local read by inlined code.
    pub owner: Option<usize>,
}

/// An inactive declaration still participates in symbol analysis.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Evaluation {
    Executable,
    DeclarationOnly,
}

/// Identity within one analyzed tree. The lexical owner survives inlining.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BindingId(usize, LocalSymbol);

/// Physical layout of one activation. Inlined comprehensions can borrow
/// a physical home without taking the identity of the enclosing binding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrameBindings {
    block: usize,
    pub variables: Vec<BindingId>,
    pub cells: Vec<BindingId>,
    pub class_object: Option<BindingId>,
    pub type_tuple: Option<BindingId>,
    pub class_mapping: Option<BindingId>,
    pub format: Option<BindingId>,
}

/// A lexical binding projected into the code object that owns its slot.
/// Only SymbolTable can prove the path through inline scopes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FrameHome(BindingId);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameId(usize);

/// Membership in co_cellvars. It says nothing about a physical slot's contents.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeclaredCell(BindingId);

impl DeclaredCell {
    pub fn occupies(self, FrameHome(binding): FrameHome) -> bool {
        self.0 == binding
    }

    /// A free slot and a local slot may name the same PEP 709 target.
    pub fn shadows(self, capture: BindingId) -> bool {
        self.0.1 == capture.1
    }
}

impl FrameBindings {
    pub fn id(&self) -> FrameId {
        FrameId(self.block)
    }

    pub fn declared_cell(&self, FrameHome(variable): FrameHome) -> Option<DeclaredCell> {
        self.cells
            .contains(&variable)
            .then_some(DeclaredCell(variable))
    }
    pub fn shadowed_capture(&self, capture: BindingId) -> Option<DeclaredCell> {
        self.cells
            .iter()
            .copied()
            .map(DeclaredCell)
            .find(|cell| cell.shadows(capture))
    }
    pub fn captures_mapping(&self, capture: BindingId) -> bool {
        self.class_mapping.is_some_and(|id| id.1 == capture.1)
    }
}

impl NameAccess {
    const UNRESOLVED: Self = Self {
        storage: Storage::UnresolvedOwner,
        lookup: Lookup::Direct,
        owner: None,
    };
}

impl SymbolTable {
    pub(crate) fn block_for(&self, node: NodeId, annotation: bool) -> Option<usize> {
        if annotation {
            self.writes.annotations.get(&node).copied()
        } else {
            self.definitions.get(&node).copied()
        }
    }

    /// The scope that evaluates the type parameters of this definition or
    /// alias, and what CPython compiles beside them (PEP 695).
    pub fn type_parameter_block(&self, node: NodeId) -> Option<usize> {
        let statement = self
            .definitions
            .get(&node)
            .or_else(|| self.writes.aliases.get(&node))?;
        let block = self.entry(*statement).parent?;
        (self.entry(block).block == Block::TypeParameters).then_some(block)
    }

    fn site(&self, node: NodeId) -> Option<&(usize, LocalSymbol, Evaluation)> {
        self.writes.sites.get(node.index())?.as_ref()
    }

    /// A syntactic occurrence stays attached to its lexical block even
    /// when its code is emitted into another block (PEP 709).
    pub fn resolve(&self, node: NodeId) -> NameAccess {
        let Some(&(block, symbol, _)) = self.site(node) else {
            return NameAccess::UNRESOLVED;
        };
        self.resolved[block]
            .get(&symbol)
            .copied()
            .unwrap_or(NameAccess::UNRESOLVED)
    }

    pub fn owner_block(&self, id: usize) -> Option<usize> {
        self.physical_block(id)
    }
    pub(crate) fn inline_comprehension(&self, node: NodeId) -> bool {
        self.block_for(node, false)
            .is_some_and(|index| self.entries[index].comp_inlined)
    }

    pub(crate) fn inline_locals(&self, node: NodeId) -> impl Iterator<Item = &str> {
        self.block_for(node, false)
            .into_iter()
            .flat_map(|block| self.entries[block].saved_locals())
    }

    pub fn code_owner(&self, id: usize) -> Option<NodeId> {
        if id == Self::TOP {
            return Some(Tree::ROOT);
        }
        let entry = self.entry(id);
        if entry.comp_inlined || !matches!(entry.block, Block::Class | Block::Function) {
            return None;
        }
        entry.execution
    }
    /// Future-stringized function annotations still have a code object,
    /// although symtable omits their block from the lexical children.
    pub fn detached_evaluators(&self) -> impl Iterator<Item = usize> + '_ {
        self.entries.iter().enumerate().filter_map(|(id, entry)| {
            let parent = self.entry(entry.parent?);
            (entry.block == Block::Annotation
                && entry.type_expression.is_some()
                && parent.annotation_block != Some(id)
                && !parent.children.contains(&id))
            .then_some(id)
        })
    }
    pub fn evaluator_owner(&self, id: usize) -> Option<NodeId> {
        self.entry(id).type_expression
    }
    fn physical_block(&self, mut block: usize) -> Option<usize> {
        while self.entries[block].comp_inlined {
            block = self.entries[block].parent?;
        }
        Some(block)
    }

    /// CPython's `CO_NESTED`: a function's code whose scope lies in another
    /// function, however many classes are between them. An inlined
    /// comprehension still counts as a function here.
    pub fn nested_code(&self, frame: FrameId) -> bool {
        let function = |block| !matches!(block, Block::Module | Block::Class);
        let entry = self.entry(frame.0);
        let mut parent = entry.parent;
        while let Some(id) = parent {
            let enclosing = self.entry(id);
            if function(enclosing.block) {
                return function(entry.block);
            }
            parent = enclosing.parent;
        }
        false
    }

    /// A target can borrow only its own code object's frame. An evaluator
    /// emitted in its caller still owns a separate locals layout.
    pub fn home(&self, frame: FrameId, binding: BindingId) -> Option<FrameHome> {
        let block = self.physical_block(binding.0)?;
        (block == frame.0).then_some(FrameHome(BindingId(block, binding.1)))
    }

    /// A comprehension can take this slot between publication and a later read.
    pub fn lends_home(&self, home: FrameHome) -> bool {
        self.borrowed_homes.contains(&home)
    }

    /// Physical closure depth. Inlined comprehensions contribute no frame.
    pub fn cell_depth(&self, node: NodeId) -> Option<usize> {
        let access = self.resolve(node);
        let (Storage::Cell(owner) | Storage::TypeParameterCell(owner)) = access.storage else {
            return None;
        };
        let owner = self.physical_block(owner)?;
        let mut current = self.physical_block(self.site_entry(node)?)?;
        let mut depth = 0;
        while current != owner {
            current = self.physical_block(self.entries[current].parent?)?;
            depth += 1;
        }
        Some(depth)
    }

    /// Per-block projection, including implicit symbols without bytecode.
    pub fn bindings(&self, block: usize) -> impl Iterator<Item = (&str, NameAccess)> {
        self.entry(block).names().map(move |name| {
            let access = self
                .writes
                .names
                .find(name)
                .and_then(|id| self.resolved[block].get(&id).copied())
                .unwrap_or(NameAccess::UNRESOLVED);
            (name, access)
        })
    }

    pub(crate) fn binding_count(&self, node: NodeId) -> Option<u32> {
        let BindingId(owner, symbol) = self.binding_id(node)?;
        self.entry(owner).counts.get(&symbol).copied()
    }

    pub fn binding_id(&self, node: NodeId) -> Option<BindingId> {
        let &(block, symbol, _) = self.site(node)?;
        Some(BindingId(self.resolved[block].get(&symbol)?.owner?, symbol))
    }

    /// Bindings in the exact order of the PEP 709 save/restore region.
    pub fn inline_bindings(&self, node: NodeId) -> Option<Vec<(BindingId, &str, bool)>> {
        let &block = self.definitions.get(&node)?;
        let entry = self.entry(block);
        entry
            .iteration_targets()
            .map(|name| {
                let symbol = self.writes.names.find(name)?;
                let cell = matches!(self.resolved[block].get(&symbol)?.storage, Storage::Cell(_));
                Some((BindingId(block, symbol), name, cell))
            })
            .collect()
    }

    pub(crate) fn frame_bindings<'a>(
        &self,
        block: usize,
        variables: impl Iterator<Item = &'a str>,
        cells: impl Iterator<Item = &'a str>,
    ) -> Option<FrameBindings> {
        let key = |name: &str| {
            self.writes
                .names
                .find(name)
                .map(|symbol| BindingId(block, symbol))
        };
        Some(FrameBindings {
            block,
            variables: variables.map(key).collect::<Option<_>>()?,
            cells: cells.map(key).collect::<Option<_>>()?,
            class_object: key("__class__"),
            type_tuple: self.writes.names.find(TYPE_TUPLE).and_then(|symbol| {
                Some(BindingId(self.resolved[block].get(&symbol)?.owner?, symbol))
            }),
            class_mapping: key(CLASS_MAPPING_CELL),
            format: key(TYPE_FORMAT),
        })
    }

    // The CPython ordering boundary is lexical, including implicit names.
    // Translate it once, before any frame or evaluator requests captures.
    fn free_symbols(&self, names: &[Box<str>]) -> Vec<LocalSymbol> {
        names
            .iter()
            .map(|name| self.writes.names.find(name).expect("indexed free symbol"))
            .collect()
    }

    pub(crate) fn capture_ids(
        &self,
        block: usize,
        freevars: &[LocalSymbol],
    ) -> Option<Vec<(BindingId, Storage<usize>)>> {
        freevars
            .iter()
            .map(|&symbol| {
                let mut current = Some(block);
                while let Some(id) = current {
                    let entry = self.entry(id);
                    if let Some(access) = self.resolved[id].get(&symbol)
                        && matches!(
                            access.storage,
                            Storage::Cell(_) | Storage::TypeParameterCell(_)
                        )
                    {
                        return Some((BindingId(access.owner?, symbol), access.storage));
                    }
                    current = entry.parent;
                }
                None
            })
            .collect()
    }

    /// An isolated comprehension local needs a host frame home even
    /// when a nested function captures it in a cell.
    pub(crate) fn inline_owner(&self, node: NodeId) -> Option<NodeId> {
        let owner = self.entry(self.resolve(node).owner?);
        owner.comprehension.filter(|_| owner.comp_inlined)
    }

    pub fn evaluation(&self, node: NodeId) -> Option<Evaluation> {
        self.site(node).map(|site| site.2)
    }
    pub(crate) fn site_entry(&self, node: NodeId) -> Option<usize> {
        self.site(node).map(|(index, _, _)| *index)
    }

    pub(crate) fn comprehension_targets(&self, node: NodeId) -> Vec<Box<str>> {
        let Some(&index) = self.definitions.get(&node) else {
            return Vec::new();
        };
        let entry = self.entry(index);
        entry.iteration_targets().map(Box::from).collect()
    }

    pub fn occurrences(&self) -> impl Iterator<Item = (NodeId, usize, &str)> {
        self.writes
            .sites
            .iter()
            .enumerate()
            .filter_map(|(node, site)| {
                let &(entry, name, _) = site.as_ref()?;
                Some((NodeId(node as u32), entry, self.writes.names.get(name)))
            })
    }

    pub(crate) fn uses(&self, block: usize) -> impl Iterator<Item = (&str, Storage<usize>)> {
        self.entry(block)
            .uses(&self.writes.names)
            .map(move |(name, symbol)| {
                let access = self.resolved[block]
                    .get(&symbol)
                    .copied()
                    .unwrap_or(NameAccess::UNRESOLVED);
                (name, access.storage)
            })
    }

    fn index_bindings(
        entries: &[Entry],
        names: &mut LocalSymbols,
        borrowed_homes: &mut HashSet<FrameHome>,
    ) -> Vec<HashMap<LocalSymbol, NameAccess>> {
        for implicit in [
            TYPE_FORMAT,
            CONDITIONAL_ANNOTATIONS,
            CLASS_MAPPING_CELL,
            OUTER_ITERATOR,
        ] {
            names.intern_str(implicit);
        }
        let mut rows: Vec<HashMap<LocalSymbol, NameAccess>> = Vec::with_capacity(entries.len());
        for (index, entry) in entries.iter().enumerate() {
            let mut frame = index;
            while entries[frame].comp_inlined {
                let Some(parent) = entries[frame].parent else {
                    break;
                };
                frame = parent;
            }
            let code = &entries[frame];
            if entry.comp_inlined {
                for target in entry.iteration_targets() {
                    borrowed_homes.insert(FrameHome(BindingId(frame, names.intern_str(target))));
                }
            }
            let mut row = HashMap::with_capacity(entry.scopes.len());
            for (name, scope) in &entry.scopes {
                let symbol = names.intern_str(name);
                let mut local_owner = index;
                let storage = match scope {
                    _ if entry.block == Block::Module => Storage::Global,
                    Scope::Local if entry.block == Block::Class => Storage::ClassNamespace,
                    Scope::Local => Storage::Fast,
                    Scope::Cell if entry.block == Block::TypeParameters => {
                        Storage::TypeParameterCell(index)
                    }
                    Scope::Cell => Storage::Cell(index),
                    Scope::GlobalExplicit | Scope::GlobalImplicit => Storage::Global,
                    Scope::Free => {
                        let mut parent = entry.parent;
                        loop {
                            let Some(id) = parent else {
                                break Storage::UnresolvedOwner;
                            };
                            let p = &entries[id];
                            if p.block == Block::Class {
                                if (&**name == "__class__" && p.class_cells.class)
                                    || (&**name == CLASS_MAPPING_CELL && p.class_cells.namespace)
                                    || (&**name == CONDITIONAL_ANNOTATIONS
                                        && p.class_cells.conditional_annotations)
                                {
                                    break Storage::Cell(id);
                                }
                            } else if let Some(&place) = rows[id].get(&symbol) {
                                match place.storage {
                                    Storage::Fast if entry.comp_inlined => {
                                        local_owner = place.owner.unwrap_or(id);
                                        break Storage::Fast;
                                    }
                                    Storage::Fast => break Storage::Cell(id),
                                    Storage::Cell(_) | Storage::TypeParameterCell(_) => {
                                        break place.storage;
                                    }
                                    Storage::Global
                                    | Storage::ClassNamespace
                                    | Storage::UnresolvedOwner => {}
                                }
                            }
                            parent = p.parent;
                        }
                    }
                };
                let lookup = match storage {
                    Storage::Fast | Storage::UnresolvedOwner => Lookup::Direct,
                    _ if *scope == Scope::GlobalExplicit => Lookup::Direct,
                    _ if entry.block == Block::Class => Lookup::Class,
                    _ if entry.can_see_class_scope => Lookup::ClassMapping,
                    Storage::Global if code.block == Block::Module => Lookup::Module,
                    _ => Lookup::Direct,
                };
                let owner = match storage {
                    Storage::Fast | Storage::ClassNamespace => Some(local_owner),
                    Storage::Cell(owner) | Storage::TypeParameterCell(owner) => Some(owner),
                    Storage::Global => Some(Self::TOP),
                    Storage::UnresolvedOwner => None,
                };
                row.insert(
                    symbol,
                    NameAccess {
                        storage,
                        lookup,
                        owner,
                    },
                );
            }
            rows.push(row);
        }
        rows
    }

    pub const TOP: usize = 0;

    pub fn entry(&self, id: usize) -> &Entry {
        &self.entries[id]
    }

    pub fn children(&self, id: usize) -> &[usize] {
        &self.entries[id].children
    }

    pub(crate) fn module_functions(&self) -> impl Iterator<Item = (NodeId, FunctionKind)> + '_ {
        self.functions
            .iter()
            .filter(|function| function.module_level)
            .map(|function| {
                let entry = &self.entries[function.entry];
                (
                    function.definition,
                    FunctionKind::from_flags(entry.coroutine, entry.generator),
                )
            })
    }

    pub(crate) fn code_metadata(&self) -> CodeMetadata {
        let mut metadata = CodeMetadata {
            module_imports: self.imports.clone(),
            suspended_methods: self.suspended_methods.clone(),
            ..CodeMetadata::default()
        };
        // A code object need not have a callable declaration. In particular,
        // the symbol pass can decline to inline a non-generator comprehension.
        let mut functions = HashMap::new();
        for function in &self.functions {
            let entry = &self.entries[function.entry];
            functions.insert(
                function.definition,
                CallableDeclaration::new(FunctionKind::from_flags(
                    entry.coroutine,
                    entry.generator,
                )),
            );
        }
        for (&node, &index) in &self.definitions {
            if self.code_owner(index) != Some(node) {
                continue;
            }
            let class = self.entries[index].block == Block::Class;
            let entry = &self.entries[index];
            let (cells, free) = entry.closure_names();
            if class {
                let class_cells = entry.class_cells;
                metadata.classes.insert(node, class_cells);
                if let Some(attrs) = self.static_attributes.get(&index) {
                    metadata
                        .static_attributes
                        .insert(node, attrs.iter().cloned().collect());
                }
            }
            if !free.is_empty() {
                metadata.freevars.insert(node, self.free_symbols(&free));
            }
            if !cells.is_empty() {
                metadata.cellvars.insert(node, cells);
            }
        }
        for &owner in self.definitions.keys().chain(self.writes.aliases.keys()) {
            if let Some(block) = self.type_parameter_block(owner) {
                let (cellvars, free) = self.entries[block].closure_names();
                metadata.type_parameters.push(TypeParameterClosure {
                    owner,
                    freevars: self.free_symbols(&free),
                    cellvars,
                });
            }
        }
        metadata
            .type_parameters
            .sort_unstable_by_key(|scope| scope.owner.index());
        // Inlining does not give the evaluator a new symbol when a target
        // already names a global or a free variable. Reserve its distinct
        // local home from the writing scope, in comprehension order.
        let mut evaluator_targets = HashMap::<usize, indexmap::IndexSet<&str>>::new();
        for (child, entry) in self.entries.iter().enumerate() {
            if entry.comp_inlined
                && let Some(owner) = self.physical_block(child)
                && self.entries[owner].type_expression.is_some()
            {
                evaluator_targets
                    .entry(owner)
                    .or_default()
                    .extend(entry.saved_locals());
            }
        }
        for (block, entry) in self.entries.iter().enumerate() {
            let Some(expression) = entry.type_expression else {
                continue;
            };
            let (mut cellvars, mut freevars) = entry.closure_names();
            let mut captures = self
                .capture_ids(block, &self.free_symbols(&freevars))
                .map(|v| v.into_iter().map(|(k, _)| k).collect::<Vec<_>>());
            // The ordinal test in codegen_deferred_annotations_body appends
            // the implicit class operand after the expression's free slots.
            if let Some(parent) = entry.parent
                && self.entries[parent].annotation_block == Some(block)
                && self.entries[parent].block == Block::Class
                && self.entries[parent].has_conditional_annotations
                && !freevars
                    .iter()
                    .any(|name| name.as_ref() == CONDITIONAL_ANNOTATIONS)
            {
                freevars.push(CONDITIONAL_ANNOTATIONS.into());
                captures = captures.and_then(|mut slots| {
                    slots.push(BindingId(
                        parent,
                        self.writes.names.find(CONDITIONAL_ANNOTATIONS)?,
                    ));
                    Some(slots)
                });
            }
            let mut globals = Vec::new();
            let variables: Vec<Box<str>> = evaluator_targets
                .remove(&block)
                .into_iter()
                .flatten()
                .map(Box::from)
                .collect();
            for (name, _) in &entry.symbols {
                if matches!(
                    entry.scope(name),
                    Some(Scope::GlobalExplicit | Scope::GlobalImplicit)
                ) {
                    globals.push(name.clone());
                }
            }
            cellvars.sort_by_key(|name| {
                variables
                    .iter()
                    .position(|key| key == name)
                    .unwrap_or(usize::MAX)
            });
            metadata.evaluators.push((
                expression,
                TypeEvaluator {
                    frame: self.frame_bindings(
                        block,
                        variables.iter().map(Box::as_ref),
                        cellvars.iter().map(Box::as_ref),
                    ),
                    captures,
                    name: entry.name.clone(),
                    freevars,
                    globals,
                    variables,
                    cellvars,
                },
            ));
        }
        metadata
            .evaluators
            .sort_unstable_by_key(|(key, _)| key.index());
        metadata.functions = Arc::new(functions);
        metadata
    }
}

/// `Lib/symtable.py`'s `symtable(source)` for an admitted module tree.
pub fn build(tree: &Tree, target: TargetMinor) -> Result<Arc<SymbolTable>> {
    if target != tree.target {
        return analyze(tree, target).map(Arc::new);
    }
    tree.symbol_table().cloned().map_err(Clone::clone)
}

fn analyze(tree: &Tree, target: TargetMinor) -> Result<SymbolTable> {
    let mut builder = Builder {
        statement: Tree::ROOT,
        writes: BindingWrites {
            sites: vec![None; tree.len()],
            ..BindingWrites::default()
        },
        imports: ModuleImports::default(),
        tree,
        minor: target.minor(),
        entries: Vec::new(),
        classes: HashMap::new(),
        functions: Vec::new(),
        suspended_methods: BTreeSet::new(),
        stack: Vec::new(),
        mangled: Vec::new(),
        static_attributes: HashMap::new(),
        evaluating: true,
        private: None,
        future_annotations: tree.future_annotations(),
        future_end: None,
        first_module_nonlocal: None,
    };
    builder.future(Tree::ROOT)?;
    builder.enter_block(Block::Module, "top", 0)?;
    if let Node::Module { body } = tree.node(Tree::ROOT) {
        for &stmt in body {
            builder.statement = stmt;
            builder.stmt(stmt)?;
        }
    }
    builder.exit_block();
    let mut entries = builder.entries;
    let minor = target.minor();
    let mut free = HashSet::new();
    let mut global = HashSet::new();
    let mut type_params = HashSet::new();
    analyze_block(
        &mut builder.writes.names,
        &mut entries,
        minor,
        SymbolTable::TOP,
        None,
        &mut free,
        &mut global,
        &mut type_params,
        None,
    )
    .map_err(|mut error| {
        if let (SymtableErrorKind::ModuleScopeNonlocal { .. }, Some(position)) =
            (error.kind, builder.first_module_nonlocal)
        {
            error.line = position.line;
            error.kind = SymtableErrorKind::ModuleScopeNonlocal {
                column: position.col,
            };
        }
        error
    })?;
    let mut definitions = builder.classes.clone();
    definitions.extend(builder.writes.aliases.drain());
    definitions.insert(Tree::ROOT, SymbolTable::TOP);
    for (&node, &idx) in &definitions {
        if let Some(annotation) = entries[idx].annotation_block {
            entries[annotation].type_expression = Some(node);
        }
    }
    definitions.extend(builder.functions.iter().map(|f| (f.definition, f.entry)));
    definitions.extend(
        entries
            .iter()
            .enumerate()
            .filter_map(|(i, e)| e.comprehension.map(|node| (node, i))),
    );
    for (id, entry) in entries.iter().enumerate() {
        if let Some(expr) = entry.type_expression
            && matches!(entry.block, Block::TypeVariable | Block::TypeAlias)
        {
            builder.writes.annotations.insert(expr, id);
        }
    }
    // Implicit evaluators have no defining statement. Their reads still
    // belong to the surrounding activation, as do inlined comprehensions.
    for (&node, &index) in &definitions {
        if node != Tree::ROOT && !entries[index].comp_inlined {
            entries[index].execution = Some(node);
        }
    }
    for index in 1..entries.len() {
        if entries[index].execution.is_none() {
            entries[index].execution = entries[index].parent.and_then(|p| entries[p].execution);
        }
    }
    let mut borrowed_homes = HashSet::new();
    let resolved =
        SymbolTable::index_bindings(&entries, &mut builder.writes.names, &mut borrowed_homes);
    Ok(SymbolTable {
        resolved,
        borrowed_homes,
        definitions,
        writes: builder.writes,
        imports: builder.imports,
        entries,
        functions: builder.functions,
        suspended_methods: builder.suspended_methods,
        static_attributes: builder.static_attributes,
    })
}

struct Builder<'a> {
    statement: NodeId,
    writes: BindingWrites,
    imports: ModuleImports,
    tree: &'a Tree,
    minor: u8,
    entries: Vec<Entry>,
    classes: HashMap<NodeId, usize>,
    functions: Vec<FunctionScope>,
    suspended_methods: BTreeSet<NodeId>,
    stack: Vec<usize>,
    mangled: Vec<HashSet<Box<str>>>,
    static_attributes: HashMap<usize, BTreeSet<Box<str>>>,
    evaluating: bool,
    private: Option<Box<str>>,
    future_annotations: bool,
    /// The last leading `from __future__` import's end (`ff_location`).
    future_end: Option<(u32, u32, u32)>,
    first_module_nonlocal: Option<Position>,
}

fn error<T>(message: impl Into<String>, line: u32) -> Result<T> {
    Err(SymtableError {
        message: message.into(),
        line,
        kind: SymtableErrorKind::Syntax,
    })
}

/// `_Py_Mangle`.
fn mangle(private: Option<&str>, name: &str) -> Option<String> {
    let private = private?;
    if !name.starts_with("__") || name.ends_with("__") || name.contains('.') {
        return None;
    }
    let stripped = private.trim_start_matches('_');
    if stripped.is_empty() {
        return None;
    }
    Some(format!("_{stripped}{name}"))
}

fn is_docstring(tree: &Tree, body: &[NodeId]) -> bool {
    body.first().is_some_and(|&first| match tree.node(first) {
        Node::Expr { value } => matches!(
            tree.node(*value),
            Node::Constant {
                value: Constant::Str(_)
            }
        ),
        _ => false,
    })
}

const FUTURE_FEATURES: [&str; 10] = [
    "nested_scopes",
    "generators",
    "division",
    "absolute_import",
    "with_statement",
    "print_function",
    "unicode_literals",
    "barry_as_FLUFL",
    "generator_stop",
    "annotations",
];

impl<'a> Builder<'a> {
    fn node(&self, id: NodeId) -> &'a Node {
        self.tree.node(id)
    }

    fn line(&self, id: NodeId) -> u32 {
        self.tree.line(id)
    }

    fn cur(&self) -> usize {
        *self.stack.last().expect("a block is open")
    }

    fn with_evaluation<T>(
        &mut self,
        enabled: bool,
        visit: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<T> {
        let previous = self.evaluating;
        self.evaluating &= enabled;
        let result = visit(self);
        self.evaluating = previous;
        result
    }

    // The current code unit is excluded. An inlined comprehension does not
    // contribute a code unit. The source attribute spelling precedes mangling.
    fn record_static_attribute(&mut self, name: &str) {
        let class = self
            .stack
            .iter()
            .copied()
            .filter(|&id| {
                let entry = &self.entries[id];
                entry.comprehension.is_none() || entry.generator
            })
            .rev()
            .skip(1)
            .find(|&id| self.entries[id].block == Block::Class);
        if let Some(class) = class {
            self.static_attributes
                .entry(class)
                .or_default()
                .insert(name.into());
        }
    }

    // Augmented and annotation-only targets visit the attribute's receiver
    // but do not run the ordinary attribute-store code path.
    fn visit_target_without_attribute_store(&mut self, id: NodeId) -> Result<()> {
        if let Node::Attribute { value, attr, ctx } = self.node(id) {
            self.check_name(attr, *ctx, self.line(id))?;
            self.expr(*value)
        } else {
            self.expr(id)
        }
    }

    fn ste(&mut self) -> &mut Entry {
        let cur = self.cur();
        &mut self.entries[cur]
    }

    /// `future_parse`: leading `from __future__` imports set features.
    fn future(&mut self, root: NodeId) -> Result<()> {
        let Node::Module { body } = self.node(root) else {
            return Ok(());
        };
        let skip = usize::from(is_docstring(self.tree, body));
        for &stmt in &body[skip.min(body.len())..] {
            // 3.12 reads `from .__future__ import x` as a future import.
            let Node::ImportFrom {
                module: Some(module),
                names,
                level,
                ..
            } = self.node(stmt)
            else {
                break;
            };
            if &**module != "__future__" || (*level != 0 && self.minor >= 13) {
                break;
            }
            for &alias in names {
                let Node::Alias { name, .. } = self.node(alias) else {
                    continue;
                };
                if &**name == "braces" {
                    return error("not a chance", self.line(alias));
                } else if !FUTURE_FEATURES.contains(&&**name) {
                    return error(
                        format!("future feature {name} is not defined"),
                        self.line(alias),
                    );
                }
            }
            let position = self.tree.position(stmt).expect("statements have positions");
            self.future_end = Some((position.line, position.end_line, position.end_col));
        }
        Ok(())
    }

    fn new_entry(&mut self, block: Block, name: &str) -> usize {
        self.entries.push(Entry::new(block, name));
        self.entries.len() - 1
    }

    fn enter_existing_block(&mut self, ste: usize, add_to_children: bool) {
        let prev = self.stack.last().copied();
        self.entries[ste].parent = prev;
        self.stack.push(ste);
        if let Some(prev) = prev {
            self.entries[ste].comp_iter_expr = self.entries[prev].comp_iter_expr;
            if self.entries[prev].mangled_names.is_some() && self.entries[ste].block != Block::Class
            {
                self.entries[ste].mangled_names = self.entries[prev].mangled_names;
            }
        }
        // Under `from __future__ import annotations`, annotation blocks have
        // no effect on the table: they are never children.
        if self.entries[ste].block == Block::Annotation && self.future_annotations {
            return;
        }
        if add_to_children && let Some(prev) = prev {
            self.entries[prev].children.push(ste);
        }
    }

    fn enter_block(&mut self, block: Block, name: &str, line: u32) -> Result<usize> {
        let ste = self.new_entry(block, name);
        self.enter_existing_block(ste, true);
        if self.minor >= 14
            && matches!(
                block,
                Block::Annotation | Block::TypeVariable | Block::TypeAlias
            )
        {
            self.add_def(TYPE_FORMAT, DEF_PARAM, line)?;
            self.add_def(TYPE_FORMAT, USE, line)?;
        }
        Ok(ste)
    }

    fn exit_block(&mut self) {
        self.stack.pop();
    }

    /// `_Py_MaybeMangle` against the current entry.
    fn maybe_mangle(&self, name: &str) -> Box<str> {
        let cur = self.cur();
        if let Some(set) = self.entries[cur].mangled_names
            && !self.mangled[set].contains(name)
        {
            return name.into();
        }
        match mangle(self.private.as_deref(), name) {
            Some(mangled) => mangled.into(),
            None => name.into(),
        }
    }

    fn lookup(&self, name: &str) -> u32 {
        let mangled = self.maybe_mangle(name);
        self.entries[self.cur()].flags(&mangled)
    }

    /// `__debug__` stores are a symbol-table error from 3.14 (the compiler
    /// refused them before).
    fn check_name(&self, name: &str, ctx: Ctx, line: u32) -> Result<()> {
        if self.minor >= 14
            && let Some(message) = crate::lexical::reserved_name_write(name, ctx)
        {
            return error(message, line);
        }
        Ok(())
    }

    fn add_def_ctx(&mut self, name: &str, flag: u32, ctx: Ctx, line: u32) -> Result<()> {
        if flag & (DEF_PARAM | DEF_LOCAL | DEF_IMPORT) != 0 {
            self.check_name(name, ctx, line)?;
        }
        if flag & DEF_TYPE_PARAM != 0
            && let Some(set) = self.entries[self.cur()].mangled_names
        {
            self.mangled[set].insert(name.into());
        }
        let cur = self.cur();
        self.add_def_helper(name, flag, cur, line)
    }

    fn add_def(&mut self, name: &str, flag: u32, line: u32) -> Result<()> {
        let ctx = if flag == USE { Ctx::Load } else { Ctx::Store };
        self.add_def_ctx(name, flag, ctx, line)
    }

    fn add_def_helper(&mut self, name: &str, flag: u32, ste: usize, line: u32) -> Result<()> {
        let mangled = self.maybe_mangle(name);
        let entry = &mut self.entries[ste];
        let mut val = flag;
        if entry.contains(&mangled) {
            let old = entry.flags(&mangled);
            if flag & DEF_PARAM != 0 && old & DEF_PARAM != 0 {
                let noun = if self.minor >= 15 {
                    "parameter"
                } else {
                    "argument"
                };
                return error(
                    format!("duplicate {noun} '{name}' in function definition"),
                    line,
                );
            }
            if flag & DEF_TYPE_PARAM != 0 && old & DEF_TYPE_PARAM != 0 {
                return error(format!("duplicate type parameter '{name}'"), line);
            }
            val |= old;
        }
        if entry.comp_iter_target {
            if val & (DEF_GLOBAL | DEF_NONLOCAL) != 0 {
                return error(
                    format!(
                        "comprehension inner loop cannot rebind assignment expression target '{name}'"
                    ),
                    line,
                );
            }
            val |= DEF_COMP_ITER;
        }
        entry.set_flags(&mangled, val);
        let d = Arc::make_mut(&mut entry.declarations);
        if ste != SymbolTable::TOP && flag & DEF_GLOBAL != 0 {
            d.globals.insert(mangled.clone());
        }
        if flag & DEF_NONLOCAL != 0 {
            d.nonlocals.insert(mangled.clone());
        }
        if flag & DEF_BOUND != 0
            && (ste == SymbolTable::TOP || val & (DEF_GLOBAL | DEF_NONLOCAL) == 0)
        {
            let symbol = self.writes.names.intern_str(&mangled);
            *entry.counts.entry(symbol).or_default() += 1;
            d.bound.insert(mangled.clone());
            if ste == SymbolTable::TOP {
                self.writes
                    .module
                    .entry(self.statement)
                    .or_default()
                    .push(symbol);
            }
        }
        if ste != SymbolTable::TOP && val & DEF_GLOBAL != 0 && flag & DEF_BOUND != 0 {
            self.writes
                .globals
                .insert(self.writes.names.intern_str(&mangled));
        }
        if flag & DEF_PARAM == 0 && flag & DEF_GLOBAL != 0 {
            let top = &mut self.entries[SymbolTable::TOP];
            let old = top.flags(&mangled);
            top.set_flags(&mangled, old | flag);
        }
        Ok(())
    }

    fn exprs(&mut self, exprs: &[NodeId]) -> Result<()> {
        for &expr in exprs {
            self.expr(expr)?;
        }
        Ok(())
    }

    fn opt_exprs(&mut self, exprs: &[Option<NodeId>]) -> Result<()> {
        for expr in exprs.iter().flatten() {
            self.expr(*expr)?;
        }
        Ok(())
    }

    fn stmts(&mut self, stmts: &[NodeId]) -> Result<()> {
        for &stmt in stmts {
            self.stmt(stmt)?;
        }
        Ok(())
    }

    fn conditional<T>(&mut self, f: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        let saved = self.ste().in_conditional_block;
        self.ste().in_conditional_block = true;
        let result = f(self);
        self.ste().in_conditional_block = saved;
        result
    }

    fn enter_type_param_block(
        &mut self,
        name: &str,
        owner: TypeParameterOwner,
        line: u32,
    ) -> Result<()> {
        let current = self.entries[self.cur()].block;
        self.enter_block(Block::TypeParameters, name, line)?;
        if current == Block::Class {
            self.ste().can_see_class_scope = true;
            self.add_def(CLASS_MAPPING_CELL, USE, line)?;
        }
        match owner {
            TypeParameterOwner::Function { keyword_defaults } => {
                // CPython's parser supplies a positional-default sequence
                // even when it is empty.
                self.add_def(DEFAULTS, DEF_PARAM, line)?;
                if keyword_defaults {
                    self.add_def(KEYWORD_DEFAULTS, DEF_PARAM, line)?;
                }
            }
            TypeParameterOwner::Class => {
                self.add_def(TYPE_TUPLE, DEF_LOCAL, line)?;
                self.add_def(TYPE_TUPLE, USE, line)?;
                self.add_def(GENERIC_BASE, DEF_LOCAL, line)?;
                self.add_def(GENERIC_BASE, USE, line)?;
            }
            TypeParameterOwner::Alias => {}
        }
        Ok(())
    }

    fn stmt(&mut self, id: NodeId) -> Result<()> {
        if matches!(self.node(id), Node::Try { .. } | Node::With { .. }) {
            Arc::make_mut(&mut self.ste().declarations).has_handlers = true;
        }
        let line = self.line(id);
        match self.node(id) {
            Node::FunctionDef {
                is_async,
                name,
                args,
                body,
                decorator_list,
                returns,
                type_params,
            } => {
                let module_scope = self.ste().block == Block::Module;
                self.record_name(id, name);
                self.add_def(name, DEF_LOCAL, line)?;
                let Node::Arguments {
                    defaults,
                    kw_defaults,
                    ..
                } = self.node(*args)
                else {
                    unreachable!("a function's args are arguments")
                };
                self.exprs(defaults)?;
                self.opt_exprs(kw_defaults)?;
                self.exprs(decorator_list)?;
                let generic = !type_params.is_empty();
                if generic {
                    self.enter_type_param_block(
                        self.tree.definition_name(id).unwrap_or(name),
                        TypeParameterOwner::Function {
                            keyword_defaults: kw_defaults.iter().any(Option::is_some),
                        },
                        line,
                    )?;
                    for &param in type_params {
                        self.type_param(param)?;
                    }
                }
                let function = self.new_entry(Block::Function, name);
                self.functions.push(FunctionScope {
                    definition: id,
                    entry: function,
                    module_level: module_scope,
                });
                self.with_evaluation(!self.future_annotations, |this| {
                    this.annotations(id, *args, *returns, line)
                })?;
                self.enter_existing_block(function, true);
                if *is_async {
                    self.ste().coroutine = true;
                }
                self.arguments(*args)?;
                self.stmts(body)?;
                self.exit_block();
                if generic {
                    self.exit_block();
                }
            }
            Node::ClassDef {
                name,
                bases,
                keywords,
                body,
                decorator_list,
                type_params,
            } => {
                self.record_name(id, name);
                self.add_def(name, DEF_LOCAL, line)?;
                self.exprs(decorator_list)?;
                let saved = self.private.clone();
                let generic = !type_params.is_empty();
                if generic {
                    let spelled = self.tree.definition_name(id).unwrap_or(name);
                    self.enter_type_param_block(spelled, TypeParameterOwner::Class, line)?;
                    self.private = Some(name.clone());
                    self.mangled.push(HashSet::new());
                    let set = self.mangled.len() - 1;
                    self.ste().mangled_names = Some(set);
                    for &param in type_params {
                        self.type_param(param)?;
                    }
                }
                if generic {
                    let entry = self.cur();
                    for &base in bases {
                        self.writes.annotations.insert(base, entry);
                    }
                    for &keyword in keywords {
                        if let Node::Keyword { value, .. } = self.node(keyword) {
                            self.writes.annotations.insert(*value, entry);
                        }
                    }
                }
                self.exprs(bases)?;
                self.keywords(keywords)?;
                let class = self.enter_block(Block::Class, name, line)?;
                self.classes.insert(id, class);
                self.private = Some(name.clone());
                if generic {
                    self.add_def("__type_params__", DEF_LOCAL, line)?;
                    self.add_def(TYPE_TUPLE, USE, line)?;
                }
                self.stmts(body)?;
                self.exit_block();
                if generic {
                    self.exit_block();
                }
                self.private = saved;
            }
            Node::TypeAlias {
                name,
                type_params,
                value,
            } => {
                self.expr(*name)?;
                let Node::Name { id: alias, .. } = self.node(*name) else {
                    unreachable!("a type alias names a Name")
                };
                let name = self.tree.definition_name(id).unwrap_or(alias);
                let in_class = self.entries[self.cur()].block == Block::Class;
                let generic = !type_params.is_empty();
                if generic {
                    self.enter_type_param_block(name, TypeParameterOwner::Alias, line)?;
                    for &param in type_params {
                        self.type_param(param)?;
                    }
                }
                let entry = self.enter_block(Block::TypeAlias, name, line)?;
                self.writes.aliases.insert(id, entry);
                self.ste().type_expression = Some(*value);
                self.ste().can_see_class_scope = in_class;
                if in_class {
                    let value_line = self.line(*value);
                    self.add_def(CLASS_MAPPING_CELL, USE, value_line)?;
                }
                self.expr(*value)?;
                self.exit_block();
                if generic {
                    self.exit_block();
                }
            }
            Node::Return { value } => {
                if let Some(value) = value {
                    self.expr(*value)?;
                }
            }
            Node::Delete { targets } => self.exprs(targets)?,
            Node::Assign { targets, value, .. } => {
                self.exprs(targets)?;
                self.expr(*value)?;
            }
            Node::AnnAssign {
                target,
                annotation,
                value,
                simple,
            } => {
                if let Node::Name { id: name, .. } = self.node(*target) {
                    self.with_evaluation(value.is_some(), |this| {
                        this.record_name(*target, name);
                        Ok(())
                    })?;
                    let cur = self.lookup(name);
                    let at_module = self.cur() == SymbolTable::TOP;
                    if cur & (DEF_GLOBAL | DEF_NONLOCAL) != 0 && !at_module && *simple {
                        let kind = if cur & DEF_GLOBAL != 0 {
                            "global"
                        } else {
                            "nonlocal"
                        };
                        return error(format!("annotated name '{name}' can't be {kind}"), line);
                    }
                    let name_line = self.line(*target);
                    if *simple {
                        self.add_def(name, DEF_ANNOT | DEF_LOCAL, name_line)?;
                    } else if value.is_some() {
                        self.add_def(name, DEF_LOCAL, name_line)?;
                    }
                } else if value.is_some() {
                    self.expr(*target)?;
                } else {
                    self.visit_target_without_attribute_store(*target)?;
                }
                let namespace =
                    matches!(self.entries[self.cur()].block, Block::Module | Block::Class);
                let emitted_annotation = namespace
                    && !self.future_annotations
                    && (self.minor < 14
                        || (*simple && matches!(self.node(*target), Node::Name { .. })));
                self.with_evaluation(emitted_annotation, |this| this.annotation(*annotation))?;
                if let Some(value) = value {
                    self.expr(*value)?;
                }
            }
            Node::AugAssign { target, value, .. } => {
                if let Node::Name { id: name, .. } = self.node(*target) {
                    let name = self.maybe_mangle(name);
                    let symbol = self.writes.names.intern_str(&name);
                    self.ste().augmented.insert(symbol);
                }
                self.visit_target_without_attribute_store(*target)?;
                self.expr(*value)?;
            }
            Node::For {
                is_async,
                target,
                iter,
                body,
                orelse,
            } => {
                if *is_async && self.minor >= 14 && !self.entries[self.cur()].coroutine {
                    return error("'async for' outside async function", line);
                }
                self.expr(*target)?;
                self.expr(*iter)?;
                self.conditional(|this| {
                    this.stmts(body)?;
                    this.stmts(orelse)
                })?;
            }
            Node::While { test, body, orelse } | Node::If { test, body, orelse } => {
                self.expr(*test)?;
                self.conditional(|this| {
                    this.stmts(body)?;
                    this.stmts(orelse)
                })?;
            }
            Node::Match { subject, cases } => {
                self.expr(*subject)?;
                self.conditional(|this| {
                    for &case in cases {
                        let Node::MatchCase {
                            pattern,
                            guard,
                            body,
                        } = this.node(case)
                        else {
                            unreachable!("match cases")
                        };
                        this.pattern(*pattern)?;
                        if let Some(guard) = guard {
                            this.expr(*guard)?;
                        }
                        this.stmts(body)?;
                    }
                    Ok(())
                })?;
            }
            Node::Raise { exc, cause } => {
                if let Some(exc) = exc {
                    self.expr(*exc)?;
                    if let Some(cause) = cause {
                        self.expr(*cause)?;
                    }
                }
            }
            Node::Try {
                body,
                handlers,
                orelse,
                finalbody,
                ..
            } => {
                self.conditional(|this| {
                    let saved = this.ste().in_try_block;
                    this.ste().in_try_block = true;
                    let result = (|| {
                        this.stmts(body)?;
                        // CPython 3.12 binds the else suite before handlers.
                        let (before_handlers, after_handlers) = if this.minor == 12 {
                            (orelse.as_slice(), &[][..])
                        } else {
                            (&[][..], orelse.as_slice())
                        };
                        this.stmts(before_handlers)?;
                        for &handler in handlers {
                            let Node::ExceptHandler { type_, name, body } = this.node(handler)
                            else {
                                unreachable!("handlers")
                            };
                            if let Some(type_) = type_ {
                                this.expr(*type_)?;
                            }
                            if let Some(name) = name {
                                Arc::make_mut(&mut this.ste().declarations)
                                    .clears
                                    .push(handler);
                                let handler_line = this.line(handler);
                                this.record_name(handler, name);
                                this.add_def(name, DEF_LOCAL, handler_line)?;
                            }
                            this.stmts(body)?;
                        }
                        this.stmts(after_handlers)?;
                        this.stmts(finalbody)
                    })();
                    this.ste().in_try_block = saved;
                    result
                })?;
            }
            Node::Assert { test, msg } => {
                self.expr(*test)?;
                if let Some(msg) = msg {
                    self.expr(*msg)?;
                }
            }
            Node::Import { names, is_lazy } => {
                if *is_lazy {
                    self.lazy_import_context("import", line)?;
                }
                self.aliases(names, false)?;
            }
            Node::ImportFrom {
                module,
                names,
                level,
                is_lazy,
            } => {
                if *is_lazy {
                    self.lazy_import_context("from ... import", line)?;
                    for &alias in names {
                        if matches!(self.node(alias), Node::Alias { name, .. } if &**name == "*") {
                            return error("lazy from ... import * is not allowed", line);
                        }
                    }
                }
                self.aliases(names, true)?;
                if self.minor >= 14 && *level == 0 && module.as_deref() == Some("__future__") {
                    let position = self.tree.position(id).expect("statements have positions");
                    let (fut_line, fut_end_line, fut_end_col) =
                        self.future_end.unwrap_or((0, 0, 0));
                    if position.line > fut_line
                        || (position.line == fut_end_line && position.col > fut_end_col)
                    {
                        return error(
                            "from __future__ imports must occur at the beginning of the file",
                            line,
                        );
                    }
                }
            }
            Node::Global { names } => {
                for name in names {
                    let cur = self.lookup(name);
                    if cur & (DEF_PARAM | DEF_LOCAL | USE | DEF_ANNOT) != 0 {
                        return error(
                            format!("name '{name}' is used prior to global declaration"),
                            line,
                        );
                    }
                    self.add_def(name, DEF_GLOBAL, line)?;
                }
            }
            Node::Nonlocal { names } => {
                if self.cur() == SymbolTable::TOP && self.first_module_nonlocal.is_none() {
                    self.first_module_nonlocal = self.tree.position(id);
                }
                for name in names {
                    let cur = self.lookup(name);
                    if cur & (DEF_PARAM | DEF_LOCAL | USE | DEF_ANNOT) != 0 {
                        return error(
                            format!("name '{name}' is used prior to nonlocal declaration"),
                            line,
                        );
                    }
                    self.add_def(name, DEF_NONLOCAL, line)?;
                }
            }
            Node::Expr { value } => self.expr(*value)?,
            Node::Pass | Node::Break | Node::Continue => {}
            Node::With {
                is_async,
                items,
                body,
            } => {
                if *is_async && self.minor >= 14 && !self.entries[self.cur()].coroutine {
                    return error("'async with' outside async function", line);
                }
                self.conditional(|this| {
                    for &item in items {
                        let Node::WithItem {
                            context_expr,
                            optional_vars,
                        } = this.node(item)
                        else {
                            unreachable!("with items")
                        };
                        this.expr(*context_expr)?;
                        if let Some(vars) = optional_vars {
                            this.expr(*vars)?;
                        }
                    }
                    this.stmts(body)
                })?;
            }
            other => unreachable!("not a statement: {}", other.kind()),
        }
        Ok(())
    }

    fn lazy_import_context(&self, kind: &str, line: u32) -> Result<()> {
        let entry = &self.entries[self.cur()];
        if entry.in_try_block {
            return error(
                format!("lazy {kind} not allowed inside try/except blocks"),
                line,
            );
        }
        match entry.block {
            Block::Function => error(format!("lazy {kind} not allowed inside functions"), line),
            Block::Class => error(format!("lazy {kind} not allowed inside classes"), line),
            _ => Ok(()),
        }
    }

    fn aliases(&mut self, names: &[NodeId], from: bool) -> Result<()> {
        for &alias in names {
            let Node::Alias { name, asname } = self.node(alias) else {
                unreachable!("aliases")
            };
            let bound = asname.as_deref().unwrap_or(name);
            let line = self.line(alias);
            if bound == "*" {
                self.writes.star_import = true;
                if self.entries[self.cur()].block != Block::Module {
                    return error("import * only allowed at module level", line);
                }
                continue;
            }
            let store = bound.split('.').next().unwrap_or(bound);
            self.record_name(alias, store);
            self.add_def(store, DEF_IMPORT, line)?;
            let module_level = self.cur() == SymbolTable::TOP;
            if module_level || (from && self.lookup(store) & DEF_GLOBAL != 0) {
                let bound = self.maybe_mangle(store);
                let binding = self.imports.0.entry(bound).or_default();
                binding.module_level |= module_level;
                if from && asname.is_some() {
                    binding.members.push(alias);
                }
            }
        }
        Ok(())
    }

    fn keywords(&mut self, keywords: &[NodeId]) -> Result<()> {
        for &keyword in keywords {
            if let Node::Keyword { arg: Some(arg), .. } = self.node(keyword) {
                self.check_name(arg, Ctx::Store, self.line(keyword))?;
            }
        }
        for &keyword in keywords {
            let Node::Keyword { value, .. } = self.node(keyword) else {
                unreachable!("keywords")
            };
            self.expr(*value)?;
        }
        Ok(())
    }

    fn arguments(&mut self, args: NodeId) -> Result<()> {
        let Node::Arguments {
            posonlyargs,
            args,
            vararg,
            kwonlyargs,
            kwarg,
            ..
        } = self.node(args)
        else {
            unreachable!("arguments")
        };
        for &arg in posonlyargs.iter().chain(args).chain(kwonlyargs) {
            self.param(arg)?;
        }
        if let Some(arg) = vararg {
            self.param(*arg)?;
        }
        if let Some(arg) = kwarg {
            self.param(*arg)?;
        }
        Ok(())
    }

    fn param(&mut self, arg: NodeId) -> Result<()> {
        let Node::Arg { arg: name, .. } = self.node(arg) else {
            unreachable!("parameters")
        };
        let line = self.line(arg);
        self.record_name(arg, name);
        self.add_def(name, DEF_PARAM, line)
    }

    /// A function's parameter and return annotations.
    fn annotations(
        &mut self,
        def: NodeId,
        args: NodeId,
        returns: Option<NodeId>,
        line: u32,
    ) -> Result<()> {
        let Node::Arguments {
            posonlyargs,
            args,
            vararg,
            kwonlyargs,
            kwarg,
            ..
        } = self.node(args)
        else {
            unreachable!("arguments")
        };
        let annotation = |builder: &Self, arg: NodeId| match builder.node(arg) {
            Node::Arg { annotation, .. } => *annotation,
            _ => None,
        };
        let mut ordered: Vec<NodeId> = Vec::new();
        for &arg in posonlyargs.iter().chain(args) {
            ordered.extend(annotation(self, arg));
        }
        if let Some(arg) = vararg {
            ordered.extend(annotation(self, *arg));
        }
        if let Some(arg) = kwarg {
            ordered.extend(annotation(self, *arg));
        }
        for &arg in kwonlyargs {
            ordered.extend(annotation(self, arg));
        }
        if self.minor >= 14 {
            let in_class = self.entries[self.cur()].can_see_class_scope;
            let current = self.entries[self.cur()].block;
            self.enter_block(Block::Annotation, "__annotate__", line)?;
            if !ordered.is_empty() || returns.is_some() {
                self.ste().type_expression = Some(def);
            }
            if in_class || current == Block::Class {
                self.ste().can_see_class_scope = true;
                self.add_def(CLASS_MAPPING_CELL, USE, line)?;
            }
            let index = self.cur();
            self.writes.annotations.extend(
                ordered
                    .iter()
                    .chain(returns.iter())
                    .map(|&expr| (expr, index)),
            );
            self.exprs(&ordered)?;
            if let Some(returns) = returns {
                self.expr(returns)?;
            }
            self.exit_block();
        } else {
            if self.future_annotations {
                self.enter_block(Block::Annotation, "_annotation", line)?;
            }
            let index = self.cur();
            self.writes.annotations.extend(
                ordered
                    .iter()
                    .chain(returns.iter())
                    .map(|&expr| (expr, index)),
            );
            self.exprs(&ordered)?;
            if self.future_annotations {
                self.exit_block();
            }
            if let Some(returns) = returns {
                self.annotation(returns)?;
            }
        }
        Ok(())
    }

    /// `symtable_visit_annotation`: one annotation expression.
    fn annotation(&mut self, annotation: NodeId) -> Result<()> {
        let line = self.line(annotation);
        if self.minor < 14 {
            if self.future_annotations {
                self.enter_block(Block::Annotation, "_annotation", line)?;
            }
            self.expr(annotation)?;
            if self.future_annotations {
                self.exit_block();
            }
            return Ok(());
        }
        let cur = self.cur();
        let unevaluated = self.entries[cur].block == Block::Function;
        let conditional = (self.entries[cur].block == Block::Class
            && self.entries[cur].in_conditional_block)
            || self.entries[cur].block == Block::Module;
        if conditional && !self.entries[cur].has_conditional_annotations {
            self.entries[cur].has_conditional_annotations = true;
            self.add_def(CONDITIONAL_ANNOTATIONS, USE, line)?;
        }
        match self.entries[cur].annotation_block {
            None => {
                let parent_block = self.entries[cur].block;
                let block = self.enter_block(Block::Annotation, "__annotate__", line)?;
                self.entries[cur].annotation_block = Some(block);
                if parent_block == Block::Class && !self.future_annotations {
                    self.ste().can_see_class_scope = true;
                    self.add_def(CLASS_MAPPING_CELL, USE, line)?;
                }
            }
            Some(block) => self.enter_existing_block(block, false),
        }
        if unevaluated {
            self.ste().in_unevaluated_annotation = true;
        }
        self.writes.annotations.insert(annotation, self.cur());
        let result = self.expr(annotation);
        if unevaluated {
            self.ste().in_unevaluated_annotation = false;
        }
        self.exit_block();
        result
    }

    fn type_param(&mut self, id: NodeId) -> Result<()> {
        let line = self.line(id);
        let (name, bounds): (&str, [Option<NodeId>; 2]) = match self.node(id) {
            Node::TypeVar {
                name,
                bound,
                default_value,
            } => (name, [*bound, *default_value]),
            Node::ParamSpec {
                name,
                default_value,
            }
            | Node::TypeVarTuple {
                name,
                default_value,
            } => (name, [None, *default_value]),
            other => unreachable!("not a type parameter: {}", other.kind()),
        };
        self.record_name(id, name);
        self.add_def(name, DEF_TYPE_PARAM | DEF_LOCAL, line)?;
        let visible = self.tree.definition_name(id).unwrap_or(name);
        for expr in bounds.into_iter().flatten() {
            if name == "__classdict__" {
                return error(
                    "reserved name '__classdict__' cannot be used for type parameter",
                    line,
                );
            }
            let in_class = self.entries[self.cur()].can_see_class_scope;
            let expr_line = self.line(expr);
            self.enter_block(Block::TypeVariable, visible, expr_line)?;
            self.ste().type_expression = Some(expr);
            self.ste().can_see_class_scope = in_class;
            if in_class {
                self.add_def(CLASS_MAPPING_CELL, USE, expr_line)?;
            }
            self.expr(expr)?;
            self.exit_block();
        }
        Ok(())
    }

    fn pattern(&mut self, id: NodeId) -> Result<()> {
        let line = self.line(id);
        match self.node(id) {
            Node::MatchValue { value } => self.expr(*value)?,
            Node::MatchSingleton { .. } => {}
            Node::MatchSequence { patterns } | Node::MatchOr { patterns } => {
                for &pattern in patterns {
                    self.pattern(pattern)?;
                }
            }
            Node::MatchStar { name } => {
                if let Some(name) = name {
                    self.record_name(id, name);
                    self.add_def(name, DEF_LOCAL, line)?;
                }
            }
            Node::MatchMapping {
                keys,
                patterns,
                rest,
            } => {
                self.exprs(keys)?;
                for &pattern in patterns {
                    self.pattern(pattern)?;
                }
                if let Some(rest) = rest {
                    self.record_name(id, rest);
                    self.add_def(rest, DEF_LOCAL, line)?;
                }
            }
            Node::MatchClass {
                cls,
                patterns,
                kwd_attrs,
                kwd_patterns,
            } => {
                self.expr(*cls)?;
                for &pattern in patterns {
                    self.pattern(pattern)?;
                }
                for (attr, &pattern) in kwd_attrs.iter().zip(kwd_patterns) {
                    self.check_name(attr, Ctx::Store, self.line(pattern))?;
                }
                for &pattern in kwd_patterns {
                    self.pattern(pattern)?;
                }
            }
            Node::MatchAs { pattern, name } => {
                if let Some(pattern) = pattern {
                    self.pattern(*pattern)?;
                }
                if let Some(name) = name {
                    self.record_name(id, name);
                    self.add_def(name, DEF_LOCAL, line)?;
                }
            }
            other => unreachable!("not a pattern: {}", other.kind()),
        }
        Ok(())
    }

    fn raise_if_annotation_block(&self, what: &str, line: u32) -> Result<()> {
        let message = match self.entries[self.cur()].block {
            Block::Annotation => format!("{what} cannot be used within an annotation"),
            Block::TypeVariable => format!("{what} cannot be used within a TypeVar bound"),
            Block::TypeAlias => format!("{what} cannot be used within a type alias"),
            Block::TypeParameters => {
                format!("{what} cannot be used within the definition of a generic")
            }
            _ => return Ok(()),
        };
        error(message, line)
    }

    fn record_name(&mut self, node: NodeId, name: &str) {
        let name = self.maybe_mangle(name);
        let symbol = self.writes.names.intern_str(&name);
        let evaluation = if self.evaluating {
            Evaluation::Executable
        } else {
            Evaluation::DeclarationOnly
        };
        self.writes.sites[node.index()] = Some((self.cur(), symbol, evaluation));
    }

    fn expr(&mut self, id: NodeId) -> Result<()> {
        let line = self.line(id);
        match self.node(id) {
            Node::NamedExpr { target, value } => {
                self.raise_if_annotation_block("named expression", line)?;
                if self.entries[self.cur()].comp_iter_expr > 0 {
                    return error(
                        "assignment expression cannot be used in a comprehension iterable expression",
                        line,
                    );
                }
                if self.entries[self.cur()].comprehension.is_some() {
                    self.extend_namedexpr_scope(*target)?;
                }
                self.expr(*value)?;
                self.expr(*target)?;
            }
            Node::BoolOp { values, .. } => self.exprs(values)?,
            Node::BinOp { left, right, .. } => {
                self.expr(*left)?;
                self.expr(*right)?;
            }
            Node::UnaryOp { operand, .. } => self.expr(*operand)?,
            Node::Lambda { args, body } => {
                let Node::Arguments {
                    defaults,
                    kw_defaults,
                    ..
                } = self.node(*args)
                else {
                    unreachable!("arguments")
                };
                self.exprs(defaults)?;
                self.opt_exprs(kw_defaults)?;
                let lambda = if self.minor >= 15 {
                    LAMBDA_NAME
                } else {
                    "lambda"
                };
                let entry = self.enter_block(Block::Function, lambda, line)?;
                self.functions.push(FunctionScope {
                    definition: id,
                    entry,
                    // A lambda never publishes a named module declaration.
                    module_level: false,
                });
                self.arguments(*args)?;
                self.expr(*body)?;
                self.exit_block();
            }
            Node::IfExp { test, body, orelse } => {
                self.expr(*test)?;
                self.expr(*body)?;
                self.expr(*orelse)?;
            }
            Node::Dict { keys, values } => {
                self.opt_exprs(keys)?;
                self.exprs(values)?;
            }
            Node::Set { elts } => self.exprs(elts)?,
            Node::GeneratorExp { elt, generators } => {
                self.comprehension(id, generators, *elt, None, true)?
            }
            Node::ListComp { elt, generators } | Node::SetComp { elt, generators } => {
                self.comprehension(id, generators, *elt, None, false)?
            }
            Node::DictComp {
                key,
                value,
                generators,
            } => self.comprehension(id, generators, *key, *value, false)?,
            Node::Yield { value } => {
                self.raise_if_annotation_block("yield expression", line)?;
                if let Some(value) = value {
                    self.expr(*value)?;
                }
                self.ste().generator = true;
                self.ste().last_suspension = Some(id);
                if self.entries[self.cur()].comprehension.is_some() {
                    return error("'yield' inside comprehension", line);
                }
            }
            Node::YieldFrom { value } => {
                self.raise_if_annotation_block("yield expression", line)?;
                self.expr(*value)?;
                self.ste().generator = true;
                self.ste().last_suspension = Some(id);
                if self.entries[self.cur()].comprehension.is_some() {
                    return error("'yield' inside comprehension", line);
                }
            }
            Node::Await { value } => {
                self.raise_if_annotation_block("await expression", line)?;
                if self.minor >= 14 {
                    let entry = &self.entries[self.cur()];
                    if !entry.is_function_like() {
                        return error("'await' outside function", line);
                    }
                    let async_def = entry.block == Block::Function && entry.coroutine;
                    if !async_def && entry.comprehension.is_none() {
                        return error("'await' outside async function", line);
                    }
                }
                self.expr(*value)?;
                self.ste().coroutine = true;
                self.ste().last_suspension = Some(id);
            }
            Node::Compare {
                left, comparators, ..
            } => {
                self.expr(*left)?;
                self.exprs(comparators)?;
            }
            Node::Call {
                func,
                args,
                keywords,
            } => {
                self.expr(*func)?;
                // A method pair lives only across the operands. The lexical
                // entry sees lambda defaults and a genexpr's first iterable,
                // but never a suspension in the nested code they create.
                let before = self.ste().last_suspension;
                self.exprs(args)?;
                self.keywords(keywords)?;
                if before != self.ste().last_suspension
                    && matches!(self.node(*func), Node::Attribute { .. })
                {
                    self.suspended_methods.insert(*func);
                }
            }
            Node::FormattedValue {
                value, format_spec, ..
            }
            | Node::Interpolation {
                value, format_spec, ..
            } => {
                self.expr(*value)?;
                if let Some(spec) = format_spec {
                    self.expr(*spec)?;
                }
            }
            Node::JoinedStr { values } | Node::TemplateStr { values } => self.exprs(values)?,
            Node::Constant { .. } => {}
            Node::Attribute { value, attr, ctx } => {
                self.check_name(attr, *ctx, line)?;
                if self.minor >= 13
                    && self.evaluating
                    && *ctx == Ctx::Store
                    && matches!(self.node(*value), Node::Name { id, .. } if id.as_ref() == "self")
                {
                    self.record_static_attribute(attr);
                }
                self.expr(*value)?;
            }
            Node::Subscript { value, slice, .. } => {
                self.expr(*value)?;
                self.expr(*slice)?;
            }
            Node::Starred { value, .. } => self.expr(*value)?,
            Node::Slice { lower, upper, step } => {
                for part in [lower, upper, step].into_iter().flatten() {
                    self.expr(*part)?;
                }
            }
            Node::Name { id: name, ctx } => {
                if *ctx == Ctx::Del {
                    Arc::make_mut(&mut self.ste().declarations).clears.push(id);
                }
                self.record_name(id, name);
                if !self.entries[self.cur()].in_unevaluated_annotation {
                    let flag = if *ctx == Ctx::Load { USE } else { DEF_LOCAL };
                    self.add_def_ctx(name, flag, *ctx, line)?;
                    if *ctx == Ctx::Load
                        && self.entries[self.cur()].is_function_like()
                        && &**name == "super"
                    {
                        self.add_def("__class__", USE, line)?;
                    }
                }
            }
            Node::List { elts, .. } | Node::Tuple { elts, .. } => self.exprs(elts)?,
            other => unreachable!("not an expression: {}", other.kind()),
        }
        Ok(())
    }

    fn extend_namedexpr_scope(&mut self, target: NodeId) -> Result<()> {
        let Node::Name { id: name, .. } = self.node(target) else {
            unreachable!("assignment expression targets are names")
        };
        let line = self.line(target);
        for depth in (0..self.stack.len()).rev() {
            let ste = self.stack[depth];
            let mangled = self.maybe_mangle(name);
            if self.entries[ste].comprehension.is_some() {
                let flags = self.entries[ste].flags(&mangled);
                if flags & DEF_COMP_ITER != 0 && flags & DEF_LOCAL != 0 {
                    return error(
                        format!(
                            "assignment expression cannot rebind comprehension iteration variable '{name}'"
                        ),
                        line,
                    );
                }
                continue;
            }
            let scope = match self.entries[ste].block {
                Block::Function | Block::Module => {
                    let module = self.entries[ste].block == Block::Module;
                    if module {
                        let symbol = self.writes.names.intern_str(&mangled);
                        self.writes
                            .module
                            .entry(self.statement)
                            .or_default()
                            .push(symbol);
                        Arc::make_mut(&mut self.entries[ste].declarations)
                            .bound
                            .insert(mangled.clone());
                        *self.entries[ste].counts.entry(symbol).or_default() += 1;
                    }
                    let global = module || self.entries[ste].flags(&mangled) & DEF_GLOBAL != 0;
                    self.add_def(name, if global { DEF_GLOBAL } else { DEF_NONLOCAL }, line)?;
                    return self.add_def_helper(
                        name,
                        if module { DEF_GLOBAL } else { DEF_LOCAL },
                        ste,
                        line,
                    );
                }
                Block::Class => "in a class body",
                Block::TypeParameters => "within the definition of a generic",
                Block::TypeAlias => "in a type alias",
                Block::TypeVariable => "in a TypeVar bound",
                Block::Annotation => continue,
            };
            return error(
                format!("assignment expression within a comprehension cannot be used {scope}"),
                line,
            );
        }
        unreachable!("a comprehension is always nested in a module, class or function")
    }

    fn comprehension(
        &mut self,
        id: NodeId,
        generators: &[NodeId],
        elt: NodeId,
        value: Option<NodeId>,
        is_generator: bool,
    ) -> Result<()> {
        let line = self.line(id);
        let Node::Comprehension {
            target,
            iter,
            ifs,
            is_async,
        } = self.node(generators[0])
        else {
            unreachable!("comprehension clauses")
        };
        self.ste().comp_iter_expr += 1;
        let outer = self.expr(*iter);
        self.ste().comp_iter_expr -= 1;
        outer?;
        let code_name = comprehension_code_name(self.node(id));
        // Only the symbol table omitted brackets before Python 3.15.
        let name = if self.minor >= 15 {
            code_name
        } else {
            code_name.trim_matches(['<', '>'])
        };
        let entry = self.enter_block(Block::Function, name, line)?;
        if is_generator {
            self.functions.push(FunctionScope {
                definition: id,
                entry,
                module_level: false,
            });
        }
        self.ste().comprehension = Some(id);
        self.ste().generator = is_generator;
        if *is_async {
            self.ste().coroutine = true;
        }
        self.add_def(OUTER_ITERATOR, DEF_PARAM, line)?;
        self.ste().comp_iter_target = true;
        let visited = self.expr(*target);
        self.ste().comp_iter_target = false;
        visited?;
        self.exprs(ifs)?;
        for &generator in &generators[1..] {
            let Node::Comprehension {
                target,
                iter,
                ifs,
                is_async,
            } = self.node(generator)
            else {
                unreachable!("comprehension clauses")
            };
            self.ste().comp_iter_target = true;
            let visited = self.expr(*target);
            self.ste().comp_iter_target = false;
            visited?;
            self.ste().comp_iter_expr += 1;
            let visited = self.expr(*iter);
            self.ste().comp_iter_expr -= 1;
            visited?;
            self.exprs(ifs)?;
            if *is_async {
                self.ste().coroutine = true;
            }
        }
        if let Some(value) = value {
            self.expr(value)?;
        }
        self.expr(elt)?;
        let is_async = self.entries[self.cur()].coroutine && !is_generator;
        self.exit_block();
        if is_async {
            if self.minor >= 14 {
                let entry = &self.entries[self.cur()];
                let async_def = entry.block == Block::Function && entry.coroutine;
                if !async_def && entry.comprehension.is_none() {
                    return error(
                        "asynchronous comprehension outside of an asynchronous function",
                        line,
                    );
                }
            }
            self.ste().coroutine = true;
            self.ste().last_suspension = Some(id);
        }
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
fn analyze_name(
    symbol: LocalSymbol,
    scopes: &mut HashMap<Box<str>, Scope>,
    name: &str,
    flags: u32,
    bound: Option<&HashSet<LocalSymbol>>,
    local: &mut HashSet<LocalSymbol>,
    free: &mut HashSet<LocalSymbol>,
    global: &mut HashSet<LocalSymbol>,
    type_params: &mut HashSet<LocalSymbol>,
    class_entry: Option<&Entry>,
    bound_discard: &mut Vec<LocalSymbol>,
) -> Result<()> {
    if flags & DEF_GLOBAL != 0 {
        if flags & DEF_NONLOCAL != 0 {
            return error(format!("name '{name}' is nonlocal and global"), 0);
        }
        scopes.insert(name.into(), Scope::GlobalExplicit);
        global.insert(symbol);
        if bound.is_some() {
            bound_discard.push(symbol);
        }
        return Ok(());
    }
    if flags & DEF_NONLOCAL != 0 {
        let Some(bound) = bound else {
            return Err(SymtableError {
                message: "nonlocal declaration not allowed at module level".into(),
                line: 0,
                kind: SymtableErrorKind::ModuleScopeNonlocal { column: 0 },
            });
        };
        if !bound.contains(&symbol) {
            return error(format!("no binding for nonlocal '{name}' found"), 0);
        }
        if type_params.contains(&symbol) {
            return error(
                format!("nonlocal binding not allowed for type parameter '{name}'"),
                0,
            );
        }
        scopes.insert(name.into(), Scope::Free);
        free.insert(symbol);
        return Ok(());
    }
    if flags & DEF_BOUND != 0 {
        scopes.insert(name.into(), Scope::Local);
        local.insert(symbol);
        global.remove(&symbol);
        if flags & DEF_TYPE_PARAM != 0 {
            type_params.insert(symbol);
        } else {
            type_params.remove(&symbol);
        }
        return Ok(());
    }
    if let Some(class_entry) = class_entry {
        let class_flags = class_entry.flags(name);
        if class_flags & DEF_GLOBAL != 0 {
            scopes.insert(name.into(), Scope::GlobalExplicit);
            return Ok(());
        } else if class_flags & DEF_BOUND != 0 && class_flags & DEF_NONLOCAL == 0 {
            scopes.insert(name.into(), Scope::GlobalImplicit);
            return Ok(());
        }
    }
    if let Some(bound) = bound
        && bound.contains(&symbol)
    {
        scopes.insert(name.into(), Scope::Free);
        free.insert(symbol);
        return Ok(());
    }
    scopes.insert(name.into(), Scope::GlobalImplicit);
    Ok(())
}

fn is_free_in_any_child(entries: &[Entry], entry: usize, name: &str) -> bool {
    entries[entry]
        .children
        .iter()
        .any(|&child| entries[child].scopes.get(name) == Some(&Scope::Free))
}

#[allow(clippy::too_many_arguments)]
fn inline_comprehension(
    names: &mut LocalSymbols,
    entries: &mut [Entry],
    minor: u8,
    ste: usize,
    comp: usize,
    scopes: &mut HashMap<Box<str>, Scope>,
    comp_free: &mut HashSet<LocalSymbol>,
    inlined_cells: &mut HashSet<LocalSymbol>,
) {
    let dunders: &[&str] = match minor {
        12 => &["__class__"],
        13 => &["__class__", "__classdict__"],
        _ => &["__class__", "__classdict__", CONDITIONAL_ANNOTATIONS],
    };
    let mut removed: Vec<&str> = Vec::new();
    let symbols: Vec<(Box<str>, u32)> = entries[comp].symbols.clone();
    let class_parent = entries[ste].block == Block::Class;
    for (name, comp_flags) in symbols {
        if comp_flags & DEF_PARAM != 0 {
            continue;
        }
        let symbol = names.intern_str(&name);
        let mut scope = entries[comp]
            .scopes
            .get(&name)
            .copied()
            .unwrap_or(Scope::GlobalImplicit);
        if scope == Scope::Cell || comp_flags & DEF_COMP_CELL != 0 {
            inlined_cells.insert(symbol);
        }
        let existing = entries[ste]
            .contains(&name)
            .then(|| entries[ste].flags(&name));
        if scope == Scope::Free && class_parent && dunders.contains(&&*name) {
            scope = Scope::GlobalImplicit;
            entries[comp].scopes.insert(name.clone(), scope);
            if minor < 14 || !is_free_in_any_child(entries, comp, &name) {
                comp_free.remove(&symbol);
            }
            removed.push(
                dunders
                    .iter()
                    .find(|d| **d == &*name)
                    .copied()
                    .unwrap_or(""),
            );
        }
        match existing {
            None => {
                entries[ste].set_flags(&name, comp_flags);
                scopes.insert(name.clone(), scope);
            }
            Some(flags) => {
                if minor >= 14
                    && scope == Scope::Free
                    && !class_parent
                    && comp_flags & USE != 0
                    && flags & USE == 0
                {
                    entries[ste].set_flags(&name, flags | USE);
                }
                if flags & DEF_BOUND != 0
                    && !class_parent
                    && !is_free_in_any_child(entries, comp, &name)
                {
                    comp_free.remove(&symbol);
                }
            }
        }
    }
    for name in removed {
        entries[comp].remove(name);
    }
}

#[allow(clippy::too_many_arguments)]
fn analyze_block(
    names: &mut LocalSymbols,
    entries: &mut Vec<Entry>,
    minor: u8,
    ste: usize,
    mut bound: Option<&mut HashSet<LocalSymbol>>,
    free: &mut HashSet<LocalSymbol>,
    global: &mut HashSet<LocalSymbol>,
    type_params: &mut HashSet<LocalSymbol>,
    class_entry: Option<usize>,
) -> Result<()> {
    let mut local: HashSet<LocalSymbol> = HashSet::new();
    let mut scopes: HashMap<Box<str>, Scope> = HashMap::new();
    let mut newglobal: HashSet<LocalSymbol> = HashSet::new();
    let mut newfree: HashSet<LocalSymbol> = HashSet::new();
    let mut newbound: HashSet<LocalSymbol> = HashSet::new();
    let mut inlined_cells: HashSet<LocalSymbol> = HashSet::new();
    let block = entries[ste].block;
    if block == Block::Class {
        newglobal.extend(global.iter().cloned());
        if let Some(bound) = bound.as_deref() {
            newbound.extend(bound.iter().cloned());
        }
    }
    {
        let symbols = &entries[ste].symbols;
        let mut discards = Vec::new();
        for (name, flags) in symbols {
            let class = class_entry.map(|id| &entries[id]);
            analyze_name(
                names.intern_str(name),
                &mut scopes,
                name,
                *flags,
                bound.as_deref(),
                &mut local,
                free,
                global,
                type_params,
                class,
                &mut discards,
            )?;
            if let Some(bound) = bound.as_deref_mut() {
                for name in discards.drain(..) {
                    bound.remove(&name);
                }
            }
        }
    }
    if block != Block::Class {
        if entries[ste].is_function_like() {
            newbound.extend(local.iter().cloned());
        }
        if let Some(bound) = bound.as_deref() {
            newbound.extend(bound.iter().cloned());
        }
        newglobal.extend(global.iter().cloned());
    } else {
        newbound.insert(names.intern_str("__class__"));
        newbound.insert(names.intern_str("__classdict__"));
        if minor >= 14 {
            newbound.insert(names.intern_str(CONDITIONAL_ANNOTATIONS));
        }
    }
    let children = entries[ste].children.clone();
    let parent_sees_class = entries[ste].can_see_class_scope;
    for &child in &children {
        let new_class_entry = if entries[child].can_see_class_scope {
            if block == Block::Class {
                Some(ste)
            } else {
                class_entry
            }
        } else {
            None
        };
        let inline = entries[child].comprehension.is_some()
            && !entries[child].generator
            && (minor == 12 || !parent_sees_class);
        let mut child_bound = newbound.clone();
        let mut child_free = HashSet::new();
        let mut child_global = newglobal.clone();
        let mut child_type_params = type_params.clone();
        analyze_block(
            names,
            entries,
            minor,
            child,
            Some(&mut child_bound),
            &mut child_free,
            &mut child_global,
            &mut child_type_params,
            new_class_entry,
        )?;
        if inline {
            inline_comprehension(
                names,
                entries,
                minor,
                ste,
                child,
                &mut scopes,
                &mut child_free,
                &mut inlined_cells,
            );
            entries[child].comp_inlined = true;
        }
        newfree.extend(child_free);
    }
    let mut spliced = Vec::new();
    for &child in &children {
        if entries[child].comp_inlined {
            spliced.extend(entries[child].children.iter().copied());
        } else {
            spliced.push(child);
        }
    }
    entries[ste].children = spliced;
    if entries[ste].is_function_like() {
        // analyze_cells
        for (name, scope) in scopes.iter_mut() {
            let symbol = names.intern_str(name);
            if *scope == Scope::Local
                && (newfree.contains(&symbol) || inlined_cells.contains(&symbol))
            {
                *scope = Scope::Cell;
                newfree.remove(&symbol);
            }
        }
    } else if block == Block::Class {
        let captures_conditional_annotations =
            newfree.remove(&names.intern_str(CONDITIONAL_ANNOTATIONS));
        entries[ste].class_cells = ClassCells {
            class: newfree.remove(&names.intern_str("__class__")),
            namespace: newfree.remove(&names.intern_str("__classdict__")),
            conditional_annotations: entries[ste].has_conditional_annotations
                || captures_conditional_annotations,
        };
    }
    // update_symbols
    let classflag = block == Block::Class || entries[ste].can_see_class_scope;
    let entry = &mut entries[ste];
    for index in 0..entry.symbols.len() {
        let name = entry.symbols[index].0.clone();
        if inlined_cells.contains(&names.intern_str(&name)) {
            entry.symbols[index].1 |= DEF_COMP_CELL;
        }
        let scope = scopes.get(&name).copied().unwrap_or(Scope::GlobalImplicit);
        entry.scopes.insert(name, scope);
    }
    let mut free_names: Vec<Box<str>> = newfree.iter().map(|&id| names.get(id).into()).collect();
    free_names.sort();
    for name in free_names {
        if entry.contains(&name) {
            if classflag {
                let flags = entry.flags(&name);
                entry.set_flags(&name, flags | DEF_FREE_CLASS);
            }
            continue;
        }
        if let Some(bound) = bound.as_deref()
            && !bound.contains(&names.intern_str(&name))
        {
            continue;
        }
        entry.set_flags(&name, 0);
        entry.scopes.insert(name, Scope::Free);
    }
    free.extend(newfree);
    Ok(())
}
