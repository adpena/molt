//! CPython's symbol table (`Python/symtable.c`) for one target minor.
//!
//! A faithful port of the two passes the `symtable` module exposes: symbol
//! collection (`symtable_visit_*`) and scope analysis (`analyze_block`,
//! `analyze_name`, `inline_comprehension`, `update_symbols`). Discovery reads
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
pub struct Entry {
    block: Block,
    /// The table's name (`ste_name`): what `is_namespace` matches.
    name: Box<str>,
    /// Symbol flags in insertion order (`ste_symbols`).
    symbols: Vec<(Box<str>, u32)>,
    index: HashMap<Box<str>, usize>,
    /// Resolved scopes after analysis.
    scopes: HashMap<Box<str>, Scope>,
    children: Vec<usize>,
    comprehension: bool,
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
            block,
            name: name.into(),
            symbols: Vec::new(),
            index: HashMap::new(),
            scopes: HashMap::new(),
            children: Vec::new(),
            comprehension: false,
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

    /// The table's symbol names, in insertion order.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.symbols.iter().map(|(name, _)| &**name)
    }

    pub fn scope(&self, name: &str) -> Option<Scope> {
        self.scopes.get(name).copied()
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn block(&self) -> Block {
        self.block
    }
}

pub(crate) const GENERATOR_NAME: &str = "<genexpr>";
pub(crate) const OUTER_ITERATOR: &str = ".0";
pub(crate) const LAMBDA_NAME: &str = "<lambda>";

struct FunctionScope {
    definition: NodeId,
    entry: usize,
    module_level: bool,
}

/// Resolved code scope for an alias value, type bound or default.
/// Expression identity distinguishes both thunks of a single parameter.
pub struct TypeEvaluator {
    pub name: Box<str>,
    pub freevars: Vec<Box<str>>,
    pub globals: Vec<Box<str>>,
    pub variables: Vec<Box<str>>,
    pub cellvars: Vec<Box<str>>,
}
pub const TYPE_TUPLE: &str = ".type_params";
pub const TYPE_FORMAT: &str = ".format";
pub const CLASS_ANNOTATE: &str = "__annotate_func__";
pub const CONDITIONAL_ANNOTATIONS: &str = "__conditional_annotations__";
pub const CLASS_MAPPING_CELL: &str = "__classdict__";

/// A module symbol can be written by a nested explicit global import.
/// Only module-level imports count for CPython stack-call selection, but
/// every possible imported member contributes to acquisition requirements.
#[derive(Default)]
struct ImportBinding {
    module_level: bool,
    members: Vec<NodeId>,
}

#[derive(Default)]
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

/// Scope data consumed by code-object and class publication.
#[derive(Default)]
pub(crate) struct CodeMetadata {
    pub suspended_methods: BTreeSet<NodeId>,
    pub classes: HashMap<NodeId, ClassCells>,
    pub evaluators: Vec<(NodeId, TypeEvaluator)>,
    pub freevars: HashMap<NodeId, Vec<Box<str>>>,
    pub cellvars: HashMap<NodeId, Vec<Box<str>>>,
    pub functions: Arc<HashMap<NodeId, CallableDeclaration>>,
    pub module_imports: ModuleImports,
    pub static_attributes: HashMap<NodeId, Vec<Box<str>>>,
}

pub struct SymbolTable {
    imports: ModuleImports,
    entries: Vec<Entry>,
    classes: HashMap<NodeId, usize>,
    functions: Vec<FunctionScope>,
    suspended_methods: BTreeSet<NodeId>,
    static_attributes: HashMap<usize, BTreeSet<Box<str>>>,
}

impl SymbolTable {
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

    pub(crate) fn into_code_metadata(mut self) -> CodeMetadata {
        let mut metadata = CodeMetadata {
            module_imports: self.imports,
            suspended_methods: self.suspended_methods,
            ..CodeMetadata::default()
        };
        let mut functions = HashMap::new();
        let owners = self
            .classes
            .into_iter()
            .chain(
                self.functions
                    .into_iter()
                    .map(|function| (function.definition, function.entry)),
            )
            // An inlined comprehension can contribute captured targets to
            // the module code object without making that object callable.
            .chain(std::iter::once((Tree::ROOT, Self::TOP)));
        for (node, index) in owners {
            let class = self.entries[index].block == Block::Class;
            if (class || index == Self::TOP)
                && let Some(scope) = self.entries[index].annotation_block
            {
                self.entries[scope].type_expression = Some(node);
            }
            let entry = &self.entries[index];
            let mut free = Vec::new();
            let mut cells = Vec::new();
            if class {
                let class_cells = entry.class_cells;
                metadata.classes.insert(node, class_cells);
                cells.extend(
                    [
                        (class_cells.class, "__class__"),
                        (class_cells.namespace, "__classdict__"),
                        (class_cells.conditional_annotations, CONDITIONAL_ANNOTATIONS),
                    ]
                    .into_iter()
                    .filter(|(captured, _)| *captured)
                    .map(|(_, name)| Box::from(name)),
                );
                if let Some(attrs) = self.static_attributes.remove(&index) {
                    metadata
                        .static_attributes
                        .insert(node, attrs.into_iter().collect());
                }
            }
            for (name, flags) in &entry.symbols {
                let scope = entry.scope(name);
                if scope == Some(Scope::Free) || (class && flags & DEF_FREE_CLASS != 0) {
                    free.push(name.clone());
                }
                if scope == Some(Scope::Cell) || flags & DEF_COMP_CELL != 0 {
                    cells.push(name.clone());
                }
            }
            if entry.block == Block::Function {
                functions.insert(
                    node,
                    CallableDeclaration::new(FunctionKind::from_flags(
                        entry.coroutine,
                        entry.generator,
                    )),
                );
            }
            if !free.is_empty() {
                free.sort_unstable();
                metadata.freevars.insert(node, free);
            }
            if !cells.is_empty() {
                metadata.cellvars.insert(node, cells);
            }
        }
        for entry in self.entries {
            let Some(expression) = entry.type_expression else {
                continue;
            };
            let mut freevars = Vec::new();
            let mut globals = Vec::new();
            let mut variables = Vec::new();
            let mut cellvars = Vec::new();
            for (name, flags) in &entry.symbols {
                if flags & (DEF_COMP_ITER | DEF_COMP_CELL) != 0 {
                    variables.push(name.clone());
                }
                if flags & DEF_COMP_CELL != 0 || entry.scope(name) == Some(Scope::Cell) {
                    cellvars.push(name.clone());
                }
                match entry.scope(name) {
                    Some(Scope::Free) => freevars.push(name.clone()),
                    Some(Scope::GlobalExplicit | Scope::GlobalImplicit) => {
                        globals.push(name.clone())
                    }
                    _ => {}
                }
            }
            freevars.sort_unstable();
            metadata.evaluators.push((
                expression,
                TypeEvaluator {
                    name: entry.name,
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

    /// `symbol.is_assigned()` of a module symbol.
    pub fn module_flags(&self, name: &str) -> u32 {
        self.entries[Self::TOP].flags(name)
    }
}

/// `Lib/symtable.py`'s `symtable(source)` for an admitted module tree.
pub fn build(tree: &Tree, target: TargetMinor) -> Result<SymbolTable> {
    let mut builder = Builder {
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
        record_static_attributes: target.minor() >= 13,
        private: None,
        future_annotations: tree.future_annotations(),
        future_end: None,
        first_module_nonlocal: None,
    };
    builder.future(Tree::ROOT)?;
    builder.enter_block(Block::Module, "top", 0)?;
    if let Node::Module { body } = tree.node(Tree::ROOT) {
        for &stmt in body {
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
    Ok(SymbolTable {
        imports: builder.imports,
        entries,
        classes: builder.classes,
        functions: builder.functions,
        suspended_methods: builder.suspended_methods,
        static_attributes: builder.static_attributes,
    })
}

struct Builder<'a> {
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
    record_static_attributes: bool,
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

    fn with_static_attribute_stores<T>(
        &mut self,
        enabled: bool,
        visit: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<T> {
        let previous = self.record_static_attributes;
        self.record_static_attributes &= enabled;
        let result = visit(self);
        self.record_static_attributes = previous;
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
                !entry.comprehension || entry.generator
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
                return error(
                    format!("duplicate argument '{name}' in function definition"),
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
                self.add_def(".defaults", DEF_PARAM, line)?;
                if keyword_defaults {
                    self.add_def(".kwdefaults", DEF_PARAM, line)?;
                }
            }
            TypeParameterOwner::Class => {
                self.add_def(TYPE_TUPLE, DEF_LOCAL, line)?;
                self.add_def(TYPE_TUPLE, USE, line)?;
                self.add_def(".generic_base", DEF_LOCAL, line)?;
                self.add_def(".generic_base", USE, line)?;
            }
            TypeParameterOwner::Alias => {}
        }
        Ok(())
    }

    fn stmt(&mut self, id: NodeId) -> Result<()> {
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
                        name,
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
                self.with_static_attribute_stores(!self.future_annotations, |this| {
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
                self.add_def(name, DEF_LOCAL, line)?;
                self.exprs(decorator_list)?;
                let saved = self.private.clone();
                let generic = !type_params.is_empty();
                if generic {
                    self.enter_type_param_block(name, TypeParameterOwner::Class, line)?;
                    self.private = Some(name.clone());
                    self.mangled.push(HashSet::new());
                    let set = self.mangled.len() - 1;
                    self.ste().mangled_names = Some(set);
                    for &param in type_params {
                        self.type_param(param)?;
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
                let in_class = self.entries[self.cur()].block == Block::Class;
                let generic = !type_params.is_empty();
                if generic {
                    self.enter_type_param_block(alias, TypeParameterOwner::Alias, line)?;
                    for &param in type_params {
                        self.type_param(param)?;
                    }
                }
                self.enter_block(Block::TypeAlias, alias, line)?;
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
                self.with_static_attribute_stores(emitted_annotation, |this| {
                    this.annotation(*annotation)
                })?;
                if let Some(value) = value {
                    self.expr(*value)?;
                }
            }
            Node::AugAssign { target, value, .. } => {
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
                                let handler_line = this.line(handler);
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
                if self.entries[self.cur()].block != Block::Module {
                    return error("import * only allowed at module level", line);
                }
                continue;
            }
            let store = bound.split('.').next().unwrap_or(bound);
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
            self.exprs(&ordered)?;
            if let Some(returns) = returns {
                self.expr(returns)?;
            }
            self.exit_block();
        } else {
            if self.future_annotations {
                self.enter_block(Block::Annotation, "_annotation", line)?;
            }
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
                if parent_block == Block::Module && !self.future_annotations {
                    // The evaluator loads the live set before each expression.
                    self.add_def(CONDITIONAL_ANNOTATIONS, USE, line)?;
                }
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
        self.add_def(name, DEF_TYPE_PARAM | DEF_LOCAL, line)?;
        for expr in bounds.into_iter().flatten() {
            if name == "__classdict__" {
                return error(
                    "reserved name '__classdict__' cannot be used for type parameter",
                    line,
                );
            }
            let in_class = self.entries[self.cur()].can_see_class_scope;
            let expr_line = self.line(expr);
            self.enter_block(Block::TypeVariable, name, expr_line)?;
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
                if self.entries[self.cur()].comprehension {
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
                if self.entries[self.cur()].comprehension {
                    return error("'yield' inside comprehension", line);
                }
            }
            Node::YieldFrom { value } => {
                self.raise_if_annotation_block("yield expression", line)?;
                self.expr(*value)?;
                self.ste().generator = true;
                self.ste().last_suspension = Some(id);
                if self.entries[self.cur()].comprehension {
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
                    if !async_def && !entry.comprehension {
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
                if self.record_static_attributes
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
            if self.entries[ste].comprehension {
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
            match self.entries[ste].block {
                Block::Function => {
                    let flags = self.entries[ste].flags(&mangled);
                    if flags & DEF_GLOBAL != 0 {
                        self.add_def(name, DEF_GLOBAL, line)?;
                    } else {
                        self.add_def(name, DEF_NONLOCAL, line)?;
                    }
                    return self.add_def_helper(name, DEF_LOCAL, ste, line);
                }
                Block::Module => {
                    self.add_def(name, DEF_GLOBAL, line)?;
                    return self.add_def_helper(name, DEF_GLOBAL, ste, line);
                }
                Block::Class => {
                    return error(
                        "assignment expression within a comprehension cannot be used in a class body",
                        line,
                    );
                }
                Block::TypeParameters | Block::TypeAlias | Block::TypeVariable => {
                    return error(
                        "assignment expression within a comprehension cannot be used within a type scope",
                        line,
                    );
                }
                Block::Annotation => {}
            }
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
        let name = match (self.node(id), self.minor >= 15) {
            (Node::GeneratorExp { .. }, false) => "genexpr",
            (Node::ListComp { .. }, false) => "listcomp",
            (Node::SetComp { .. }, false) => "setcomp",
            (Node::DictComp { .. }, false) => "dictcomp",
            (Node::GeneratorExp { .. }, true) => GENERATOR_NAME,
            (Node::ListComp { .. }, true) => "<listcomp>",
            (Node::SetComp { .. }, true) => "<setcomp>",
            _ => "<dictcomp>",
        };
        let entry = self.enter_block(Block::Function, name, line)?;
        if is_generator {
            self.functions.push(FunctionScope {
                definition: id,
                entry,
                module_level: false,
            });
        }
        self.ste().comprehension = true;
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
                if !async_def && !entry.comprehension {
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
    entry: &Entry,
    scopes: &mut HashMap<Box<str>, Scope>,
    name: &str,
    flags: u32,
    bound: Option<&HashSet<Box<str>>>,
    local: &mut HashSet<Box<str>>,
    free: &mut HashSet<Box<str>>,
    global: &mut HashSet<Box<str>>,
    type_params: &mut HashSet<Box<str>>,
    class_entry: Option<&Entry>,
    bound_discard: &mut Vec<Box<str>>,
) -> Result<()> {
    let _ = entry;
    if flags & DEF_GLOBAL != 0 {
        if flags & DEF_NONLOCAL != 0 {
            return error(format!("name '{name}' is nonlocal and global"), 0);
        }
        scopes.insert(name.into(), Scope::GlobalExplicit);
        global.insert(name.into());
        if bound.is_some() {
            bound_discard.push(name.into());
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
        if !bound.contains(name) {
            return error(format!("no binding for nonlocal '{name}' found"), 0);
        }
        if type_params.contains(name) {
            return error(
                format!("nonlocal binding not allowed for type parameter '{name}'"),
                0,
            );
        }
        scopes.insert(name.into(), Scope::Free);
        free.insert(name.into());
        return Ok(());
    }
    if flags & DEF_BOUND != 0 {
        scopes.insert(name.into(), Scope::Local);
        local.insert(name.into());
        global.remove(name);
        if flags & DEF_TYPE_PARAM != 0 {
            type_params.insert(name.into());
        } else {
            type_params.remove(name);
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
        && bound.contains(name)
    {
        scopes.insert(name.into(), Scope::Free);
        free.insert(name.into());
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

fn inline_comprehension(
    entries: &mut [Entry],
    minor: u8,
    ste: usize,
    comp: usize,
    scopes: &mut HashMap<Box<str>, Scope>,
    comp_free: &mut HashSet<Box<str>>,
    inlined_cells: &mut HashSet<Box<str>>,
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
        let mut scope = entries[comp]
            .scopes
            .get(&name)
            .copied()
            .unwrap_or(Scope::GlobalImplicit);
        if scope == Scope::Cell || comp_flags & DEF_COMP_CELL != 0 {
            inlined_cells.insert(name.clone());
        }
        let existing = entries[ste]
            .contains(&name)
            .then(|| entries[ste].flags(&name));
        if scope == Scope::Free && class_parent && dunders.contains(&&*name) {
            scope = Scope::GlobalImplicit;
            if minor < 14 || !is_free_in_any_child(entries, comp, &name) {
                comp_free.remove(&name);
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
                    comp_free.remove(&name);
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
    entries: &mut Vec<Entry>,
    minor: u8,
    ste: usize,
    mut bound: Option<&mut HashSet<Box<str>>>,
    free: &mut HashSet<Box<str>>,
    global: &mut HashSet<Box<str>>,
    type_params: &mut HashSet<Box<str>>,
    class_entry: Option<usize>,
) -> Result<()> {
    let mut local: HashSet<Box<str>> = HashSet::new();
    let mut scopes: HashMap<Box<str>, Scope> = HashMap::new();
    let mut newglobal: HashSet<Box<str>> = HashSet::new();
    let mut newfree: HashSet<Box<str>> = HashSet::new();
    let mut newbound: HashSet<Box<str>> = HashSet::new();
    let mut inlined_cells: HashSet<Box<str>> = HashSet::new();
    let block = entries[ste].block;
    if block == Block::Class {
        newglobal.extend(global.iter().cloned());
        if let Some(bound) = bound.as_deref() {
            newbound.extend(bound.iter().cloned());
        }
    }
    {
        let symbols = entries[ste].symbols.clone();
        let mut discards = Vec::new();
        for (name, flags) in &symbols {
            let class = class_entry.map(|id| &entries[id]);
            analyze_name(
                &entries[ste],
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
        newbound.insert("__class__".into());
        newbound.insert("__classdict__".into());
        if minor >= 14 {
            newbound.insert(CONDITIONAL_ANNOTATIONS.into());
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
        let inline = entries[child].comprehension
            && !entries[child].generator
            && (minor == 12 || !parent_sees_class);
        let mut child_bound = newbound.clone();
        let mut child_free = newfree.clone();
        let mut child_global = newglobal.clone();
        let mut child_type_params = type_params.clone();
        analyze_block(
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
            if *scope == Scope::Local && (newfree.contains(name) || inlined_cells.contains(name)) {
                *scope = Scope::Cell;
                newfree.remove(name);
            }
        }
    } else if block == Block::Class {
        let captures_conditional_annotations = newfree.remove(CONDITIONAL_ANNOTATIONS);
        entries[ste].class_cells = ClassCells {
            class: newfree.remove("__class__"),
            namespace: newfree.remove("__classdict__"),
            conditional_annotations: entries[ste].has_conditional_annotations
                || captures_conditional_annotations,
        };
    }
    // update_symbols
    let classflag = block == Block::Class || entries[ste].can_see_class_scope;
    let entry = &mut entries[ste];
    for index in 0..entry.symbols.len() {
        let name = entry.symbols[index].0.clone();
        if inlined_cells.contains(&name) {
            entry.symbols[index].1 |= DEF_COMP_CELL;
        }
        let scope = scopes.get(&name).copied().unwrap_or(Scope::GlobalImplicit);
        entry.scopes.insert(name, scope);
    }
    let mut free_names: Vec<Box<str>> = newfree.iter().cloned().collect();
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
            && !bound.contains(&name)
        {
            continue;
        }
        entry.set_flags(&name, 0);
        entry.scopes.insert(name, Scope::Free);
    }
    free.extend(newfree);
    Ok(())
}
