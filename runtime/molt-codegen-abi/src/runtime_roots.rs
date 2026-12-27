//! Module obligations at the compiler/runtime boundary. One variant per
//! root in registry order. Static dispatch borrows the target slice.

use crate::{NameId, RuntimeCallable};

macro_rules! runtime_roots {
    ($($id:ident => $name:literal [$($caller:ident),+],)+) => {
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

            /// The runtime entries whose Rust bodies import this root.
            pub const fn declared_by(self) -> &'static [&'static str] {
                match self { $(Self::$id => &[$(stringify!($caller)),+],)+ }
            }

            pub const fn index(self) -> u8 { self as u8 }

            pub const fn from_index(index: u8) -> Option<Self> {
                if (index as usize) < Self::COUNT { Some(Self::ALL[index as usize]) } else { None }
            }
        }
    };
}

macro_rules! runtime_imports {
    ($($entry:ident => [$($root:ident),+] $(as $key:ident $member:ident)?,)+) => {
        impl RuntimeCallable {
            $($(pub const $key: NameId = NameId::$member;)?)+
            pub const ROOTED_OBJECT_METHODS: &'static [(NameId, Self)] = &[
                $($((Self::$key, Self::$entry),)?)+
            ];

            /// Admit a symbol once, before demand for its loader effects.
            pub fn importing(symbol: &str) -> Option<Self> {
                match symbol {
                    $(stringify!($entry) => Some(Self::$entry),)+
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

include!("runtime_roots_generated.rs");
