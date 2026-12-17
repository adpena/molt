//! Builtin bindings per (module, name): whether a module's global load of a
//! builtin name always finds that builtin (`rust_compiler_pipeline.md`, Order
//! step 1). The owner session computes them once per program from the
//! namespace summaries and the whole-program member writes. SimpleIR-to-TIR
//! admission matches a load's spelling here once; the load is typed after.

use molt_python_identity::PythonIdentity;
use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

/// The code that may make a module's load of a builtin name see another value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BuiltinWriter {
    /// Code may run the module's functions over another globals mapping.
    CodeRebinding,
    /// Code may reach the module's namespace mapping by identity.
    NamespaceReflection,
    /// A write into the module's namespace has a computed name.
    ComputedForeignWrite,
    /// A star import may bind the name in the module's namespace.
    StarImport { line: u32 },
    /// The module's own code binds the name, or declares it `global`.
    ModuleBinding,
    /// Code writes the name into the module's namespace: in `writer` at
    /// `line`, or (`None`) through a receiver no row names.
    ForeignWrite { writer: Option<Box<str>>, line: u32 },
    /// Code may rebind the module's `__builtins__`.
    BuiltinsRebinding,
    /// Code writes the name into the `builtins` module: in `writer` at
    /// `line`, or (`None`) through a computed or indirect write.
    BuiltinsWrite { writer: Option<Box<str>>, line: u32 },
}

impl fmt::Display for BuiltinWriter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CodeRebinding => f.write_str("code may rebind function globals"),
            Self::NamespaceReflection => f.write_str("code may reach the module namespace"),
            Self::ComputedForeignWrite => f.write_str("a foreign write has a computed name"),
            Self::StarImport { line } => write!(f, "star import at line {line}"),
            Self::ModuleBinding => f.write_str("the module binds the name"),
            Self::ForeignWrite {
                writer: Some(writer),
                line,
            } => {
                write!(f, "{writer} writes it at line {line}")
            }
            Self::ForeignWrite { writer: None, .. } => f.write_str("an unlocated foreign write"),
            Self::BuiltinsRebinding => f.write_str("code may rebind __builtins__"),
            Self::BuiltinsWrite {
                writer: Some(writer),
                line,
            } => {
                write!(f, "{writer} writes it into builtins at line {line}")
            }
            Self::BuiltinsWrite { writer: None, .. } => {
                f.write_str("a computed or indirect write into builtins")
            }
        }
    }
}

/// One module's builtin loads, keyed by spelling: the builtin every load of
/// the name finds, or the first writer that refutes it.
pub type ModuleBuiltins = BTreeMap<Box<str>, Result<PythonIdentity, BuiltinWriter>>;

/// The program's builtin bindings, or why the compile has none.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum BuiltinBindings {
    /// The compile read its program without an owner session, or the session
    /// held no settled program, so builtin loads stay generic.
    #[default]
    NoOwnerSession,
    /// Per module name.
    Program(Arc<BTreeMap<Box<str>, ModuleBuiltins>>),
}

impl BuiltinBindings {
    /// The refusal a compile without a table reports.
    pub const NO_OWNER_SESSION: &'static str = "no owner session: builtin loads stay generic";

    /// The builtin a load of `name` in `module` always finds.
    pub fn identity(&self, module: &str, name: &str) -> Result<PythonIdentity, Refusal<'_>> {
        let Self::Program(modules) = self else {
            return Err(Refusal::NoOwnerSession);
        };
        match modules.get(module).and_then(|names| names.get(name)) {
            Some(Ok(identity)) => Ok(*identity),
            Some(Err(writer)) => Err(Refusal::Writer(writer)),
            None => Err(Refusal::NotBuiltin),
        }
    }
}

/// Why a load keeps its generic form.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal<'a> {
    NoOwnerSession,
    /// The module or name has no entry: the spelling names no builtin the
    /// module reads.
    NotBuiltin,
    Writer(&'a BuiltinWriter),
}
