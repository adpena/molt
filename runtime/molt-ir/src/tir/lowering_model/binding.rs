//! Family 5: binding routes.
//!
//! The Rust symbol table (`molt_discovery::symtable`, checked against
//! CPython's `symtable` on 19,068 inputs) settles each name's scope. This
//! table maps that answer to a storage route and its unbound error. It
//! re-derives nothing: the emitter mirrors `Block`, `Scope` and `Ctx` with
//! one exhaustive match each and reads the entry's `can_see_class_scope`.
//!
//! CPython oracle: `codegen_nameop` (`Python/codegen.c`, 3.13+;
//! `compiler_nameop` in 3.12 `Python/compile.c`), which selects
//! `LOAD_FAST`/`LOAD_DEREF`/`LOAD_GLOBAL`/`LOAD_NAME`/
//! `LOAD_FROM_DICT_OR_DEREF`/`LOAD_FROM_DICT_OR_GLOBALS` and their stores and
//! deletes from the same three facts.

/// Mirror of `molt_discovery::symtable::Block`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BindingBlock {
    Module,
    Function,
    Class,
    Annotation,
    TypeVariable,
    TypeAlias,
    TypeParameters,
}

/// Mirror of `molt_discovery::symtable::Scope`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BindingScope {
    Local,
    GlobalExplicit,
    GlobalImplicit,
    Free,
    Cell,
}

/// Mirror of `molt_discovery::tree::Ctx`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BindingCtx {
    Load,
    Store,
    Del,
}

/// Whether an annotation or type-parameter scope reads its class's
/// namespace first (`Entry::can_see_class_scope`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ClassView {
    Plain,
    SeesClass,
}

/// Where a name's value lives and how it is reached.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StorageRoute {
    /// An SSA value or frame slot of the activation (`LOAD_FAST`).
    FastLocal,
    /// A cell the activation owns (`LOAD_DEREF` of a cellvar).
    OwnCell,
    /// A cell captured from an enclosing activation (`LOAD_DEREF` of a
    /// freevar).
    ClosureCell,
    /// The module namespace, then builtins on load (`LOAD_GLOBAL`).
    Global,
    /// The current namespace mapping, then globals, then builtins on load
    /// (`LOAD_NAME`/`STORE_NAME`/`DELETE_NAME`). Module and class bodies.
    Namespace,
    /// The class namespace, then the captured cell (`LOAD_FROM_DICT_OR_DEREF`).
    ClassNamespaceThenCell,
    /// The class namespace, then globals and builtins
    /// (`LOAD_FROM_DICT_OR_GLOBALS`).
    ClassNamespaceThenGlobal,
}

/// The error raised when the route finds no binding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnboundError {
    /// `UnboundLocalError: cannot access local variable '{}' where it is not
    /// associated with a value`.
    Local,
    /// `NameError: cannot access free variable '{}' where it is not
    /// associated with a value in enclosing scope`.
    Free,
    /// `NameError: name '{}' is not defined`.
    Name,
    /// A store cannot fail to find its binding.
    Never,
}

/// One binding rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BindingRule {
    pub route: StorageRoute,
    pub unbound: UnboundError,
}

const fn rule(route: StorageRoute, unbound: UnboundError) -> BindingRule {
    BindingRule { route, unbound }
}

/// The binding rule for a settled name. Total over the four mirrored facts.
pub const fn binding_route(
    block: BindingBlock,
    scope: BindingScope,
    ctx: BindingCtx,
    view: ClassView,
) -> BindingRule {
    use BindingBlock as B;
    use BindingCtx as C;
    use BindingScope as S;
    use StorageRoute as R;
    use UnboundError as U;
    match (scope, block, ctx, view) {
        // Explicit and implicit globals read the module, then builtins. A
        // module- or class-level implicit global is a namespace access.
        (S::GlobalExplicit, _, C::Load, _) => rule(R::Global, U::Name),
        (S::GlobalExplicit, _, C::Store, _) => rule(R::Global, U::Never),
        (S::GlobalExplicit, _, C::Del, _) => rule(R::Global, U::Name),
        (S::GlobalImplicit, B::Module | B::Class, C::Load, _) => rule(R::Namespace, U::Name),
        (S::GlobalImplicit, B::Module | B::Class, C::Store, _) => rule(R::Namespace, U::Never),
        (S::GlobalImplicit, B::Module | B::Class, C::Del, _) => rule(R::Namespace, U::Name),
        (
            S::GlobalImplicit,
            B::Annotation | B::TypeVariable | B::TypeAlias | B::TypeParameters,
            C::Load,
            ClassView::SeesClass,
        ) => rule(R::ClassNamespaceThenGlobal, U::Name),
        (S::GlobalImplicit, _, C::Load, _) => rule(R::Global, U::Name),
        (S::GlobalImplicit, _, C::Store, _) => rule(R::Global, U::Never),
        (S::GlobalImplicit, _, C::Del, _) => rule(R::Global, U::Name),

        // Locals: module and class bodies own a namespace mapping; function
        // and annotation scopes own fast locals.
        (S::Local, B::Module | B::Class, C::Load, _) => rule(R::Namespace, U::Name),
        (S::Local, B::Module | B::Class, C::Store, _) => rule(R::Namespace, U::Never),
        (S::Local, B::Module | B::Class, C::Del, _) => rule(R::Namespace, U::Name),
        (S::Local, _, C::Load | C::Del, _) => rule(R::FastLocal, U::Local),
        (S::Local, _, C::Store, _) => rule(R::FastLocal, U::Never),

        // Cells the scope owns. A class cell (`__class__`, `__classdict__`)
        // is owned by the class code object.
        (S::Cell, _, C::Load | C::Del, _) => rule(R::OwnCell, U::Local),
        (S::Cell, _, C::Store, _) => rule(R::OwnCell, U::Never),

        // Free variables. A class body, or an annotation scope that sees its
        // class, reads the class namespace before the captured cell.
        (S::Free, B::Class, C::Load, _) => rule(R::ClassNamespaceThenCell, U::Free),
        (
            S::Free,
            B::Annotation | B::TypeVariable | B::TypeAlias | B::TypeParameters,
            C::Load,
            ClassView::SeesClass,
        ) => rule(R::ClassNamespaceThenCell, U::Free),
        (S::Free, _, C::Load | C::Del, _) => rule(R::ClosureCell, U::Free),
        (S::Free, _, C::Store, _) => rule(R::ClosureCell, U::Never),
    }
}
