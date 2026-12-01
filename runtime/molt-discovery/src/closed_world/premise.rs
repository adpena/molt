//! Which module globals a callback may rebind (`rsolve.core.design.md` 5.4).
//!
//! The solve derives `CallbackWritable(m, n)` from named foreign writes, the
//! module's own deferred writes and computed writes. The oracle harness feeds
//! a unit a recorded Python premise instead (`PremiseInput::Recorded`, R3);
//! both reach the transfer as one [`CallbackWritable`] per module, so the
//! transfer cannot tell them apart.
//!
//! Python's rule (`_Analyzer._configure_callback_namespace` and
//! `_callback_rebinds_module_name`, `python_binding_flow.py`): with no closed
//! foreign write set, or a module that reflects its own namespace, every
//! global is writable. Otherwise a callback rebinds the names other code
//! writes, the names the module's own deferred code writes, and any name
//! outside a scan view's universe (the view does not say whether other code
//! writes it).

use std::collections::HashSet;

use crate::closed_world::cfg::NameId;

/// The module globals a callback may rebind.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CallbackWritable {
    /// Any global: no closed graph, or the module reflects its namespace.
    All,
    Bounded {
        /// Foreign named writes and the module's own deferred writes.
        names: HashSet<NameId>,
        /// The names the premise speaks for; `None` for a whole premise.
        universe: Option<HashSet<NameId>>,
    },
}

impl CallbackWritable {
    /// Build the set from a premise's parts.
    ///
    /// `foreign`: the names other code writes, `None` when a written name is
    /// computed (open). `universe`: a scan view's name universe, `None` for a
    /// whole premise. `own`: the module's own deferred writes, `None` when the
    /// module reflects its own namespace.
    pub fn from_premise(
        foreign: Option<&[NameId]>,
        universe: Option<&[NameId]>,
        own: Option<&[NameId]>,
    ) -> Self {
        match (foreign, own) {
            (Some(foreign), Some(own)) => CallbackWritable::Bounded {
                names: foreign.iter().chain(own).copied().collect(),
                universe: universe.map(|names| names.iter().copied().collect()),
            },
            _ => CallbackWritable::All,
        }
    }

    /// Whether a callback may rebind `name`.
    pub fn admits(&self, name: NameId) -> bool {
        match self {
            CallbackWritable::All => true,
            CallbackWritable::Bounded { names, universe } => {
                names.contains(&name)
                    || universe
                        .as_ref()
                        .is_some_and(|known| !known.contains(&name))
            }
        }
    }
}
