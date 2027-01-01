//! Module obligations at the compiler/runtime boundary. One variant per
//! root in registry order. Static dispatch borrows the target slice.

use crate::{NameId, RuntimeCallable};

/// One step the runtime takes when the body of a pinned module completes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CompletionStep {
    /// Import a module.
    Load(RuntimeRoot),
    /// Call a function of the completed module with modules as arguments.
    Call {
        function: NameId,
        arguments: &'static [RuntimeRoot],
    },
    /// Bind the completed module to a name in another module.
    Store { name: NameId, into: RuntimeRoot },
}

impl CompletionStep {
    /// The other modules this step imports.
    pub const fn modules(&self) -> &[RuntimeRoot] {
        match self {
            Self::Load(root) | Self::Store { into: root, .. } => core::slice::from_ref(root),
            Self::Call { arguments, .. } => arguments,
        }
    }
}

/// One part of a native import object that runs a pinned module
/// (`importer` in `runtime_abi.toml`).
#[derive(Clone, Copy, Debug)]
pub struct ImporterEntry {
    pub entry: RuntimeCallable,
    /// The members of the object that call `entry`; none when the program
    /// holds `entry` itself.
    pub members: &'static [NameId],
    /// A program gets the object only through one of these reads.
    pub reached_by: &'static [ImporterSource],
}

/// A name that gives a native import object, and what has it: a module, `*` for
/// every module, or a class.
#[derive(Clone, Copy, Debug)]
pub struct ImporterSource {
    pub owner: &'static str,
    pub name: NameId,
}

impl ImporterEntry {
    pub fn is_reached_by(&self, name: NameId) -> bool {
        self.reached_by.iter().any(|source| source.name == name)
    }
}

/// The entry that reduces an object of the runtime, when the reduction imports
/// a module (`reduction_of` in `runtime_abi.toml`).
#[derive(Clone, Copy, Debug)]
pub struct ReductionEntry {
    /// The symbol of the entry that makes the object.
    pub maker: &'static str,
    pub symbol: &'static str,
    pub entry: RuntimeCallable,
}

macro_rules! runtime_roots {
    ($($id:ident => $name:literal [$($caller:ident),*],)+) => {
        /// The module registry records this ordinal, never a process address.
        #[repr(u8)]
        #[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
        pub enum RuntimeRoot { $($id,)+ }

        impl RuntimeRoot {
            pub const COUNT: usize = [$($name,)+].len();
            pub const ALL: [Self; Self::COUNT] = [$(Self::$id,)+];

            pub const fn name(self) -> &'static str {
                match self { $(Self::$id => $name,)+ }
            }

            /// The runtime entries whose Rust bodies import this root. Only the
            /// completion of a pinned module imports a root without one.
            pub const fn declared_by(self) -> &'static [&'static str] {
                match self { $(Self::$id => &[$(stringify!($caller)),*],)+ }
            }

            pub const fn index(self) -> u8 { self as u8 }

            pub const fn from_index(index: u8) -> Option<Self> {
                if (index as usize) < Self::COUNT { Some(Self::ALL[index as usize]) } else { None }
            }
        }
    };
}

macro_rules! runtime_imports {
    (
        compiled { $($compiled:ident => [$($target:ident),+],)* }
        $($entry:ident => [$($root:ident),+] $(as $key:ident $member:ident)?,)+
    ) => {
        impl RuntimeRoot {
            /// The modules that the entry with this symbol imports, also when
            /// only compiled code calls it and it has no callable identity.
            pub fn imported_by(symbol: &str) -> &'static [Self] {
                match symbol {
                    $(stringify!($entry) => &[$(Self::$root),+],)+
                    $(stringify!($compiled) => &[$(Self::$target),+],)*
                    _ => &[],
                }
            }
        }

        impl RuntimeCallable {
            $($(pub const $key: NameId = NameId::$member;)?)+
            pub const ROOTED_OBJECT_METHODS: &'static [(NameId, Self)] = &[
                $($((Self::$key, Self::$entry),)?)+
            ];

            /// The callable with this symbol, when a call of it imports a module.
            pub fn importing(symbol: &str) -> Option<Self> {
                match symbol {
                    $(stringify!($entry) => Some(Self::$entry),)+
                    _ => None,
                }
            }

            /// The symbol of an entry whose body imports a root.
            pub const fn importing_symbol(self) -> Option<&'static str> {
                match self {
                    $(Self::$entry => Some(stringify!($entry)),)+
                    _ => None,
                }
            }

            pub const fn runtime_roots(self) -> &'static [RuntimeRoot] {
                match self {
                    $(Self::$entry => &[$(RuntimeRoot::$root),+],)+
                    _ => &[],
                }
            }
        }
    };
}

macro_rules! runtime_reductions {
    ($($maker:ident => $entry:ident,)+) => {
        impl RuntimeCallable {
            /// The reduction of the object that the entry `maker` makes. The
            /// reduction of any object calls it for that object.
            pub fn reduction_of(maker: &str) -> Option<&'static ReductionEntry> {
                const ROWS: &[ReductionEntry] = &[$(ReductionEntry {
                    maker: stringify!($maker),
                    symbol: stringify!($entry),
                    entry: RuntimeCallable::$entry,
                }),+];
                ROWS.iter().find(|row| row.maker == maker)
            }
        }
    };
}

macro_rules! runtime_completions {
    ($($root:ident => [$($step:ident $(NameId::$name:ident)? ($($module:ident),*)),+],)+) => {
        impl RuntimeRoot {
            /// The modules with completion steps.
            pub const COMPLETED: &'static [Self] = &[$(Self::$root),+];

            /// What the runtime does, in order, when this module's body completes.
            pub const fn completion(self) -> &'static [CompletionStep] {
                match self {
                    $(Self::$root => &[$(completion_step!($step $(NameId::$name)? ($($module),*))),+],)+
                    _ => &[],
                }
            }
        }
    };
}

macro_rules! completion_step {
    (load ($root:ident)) => { CompletionStep::Load(RuntimeRoot::$root) };
    (call NameId::$name:ident ($($argument:ident),*)) => {
        CompletionStep::Call {
            function: NameId::$name,
            arguments: &[$(RuntimeRoot::$argument),*],
        }
    };
    (store NameId::$name:ident ($root:ident)) => {
        CompletionStep::Store { name: NameId::$name, into: RuntimeRoot::$root }
    };
}

macro_rules! runtime_importers {
    ($($entry:ident [$(NameId::$member:ident),*] from [$($owner:literal NameId::$name:ident),+],)+) => {
        impl RuntimeCallable {
            /// The parts of the native import objects that run a pinned module.
            pub const IMPORTERS: &'static [ImporterEntry] = &[$(ImporterEntry {
                entry: Self::$entry,
                members: &[$(NameId::$member),*],
                reached_by: &[$(ImporterSource { owner: $owner, name: NameId::$name }),+],
            }),+];
        }
    };
}

macro_rules! pinned_entries {
    ($($entry:ident),+) => {
        impl RuntimeCallable {
            /// The entries that run a pinned module for a function without a body.
            pub const PINNED_ENTRIES: &'static [Self] = &[$(Self::$entry),+];
        }
    };
}

include!("runtime_roots_generated.rs");
