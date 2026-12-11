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
//! foreign write set, or a module with computed own writes, every
//! global is writable. Otherwise a callback rebinds the names other code
//! writes, the names the module's own deferred code writes, and any name
//! outside a scan view's universe (the view does not say whether other code
//! writes it).

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

use crate::catalog_generated::FEATURE_DEPENDENT_NONE_INTRINSICS;
use crate::closed_world::cfg::{NameId, Names};
use molt_python_identity::IdentityMask;

/// The module globals a callback may rebind.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallbackWritable {
    writes: CallbackWrites,
    foreign: Option<HashSet<NameId>>,
    /// Out-of-table provider names whose explicit answer differs from the
    /// default for an uninterned member. These reads cross source generations.
    other_members: Option<HashSet<Box<str>>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum CallbackWrites {
    /// Any global: no closed graph, or a write with an unknown name.
    All,
    Bounded {
        /// Foreign named writes and the module's own deferred writes.
        names: HashSet<NameId>,
        /// The names the premise speaks for; `None` for a whole premise.
        universe: Option<HashSet<NameId>>,
    },
}

impl CallbackWritable {
    pub const ALL: Self = Self {
        writes: CallbackWrites::All,
        foreign: None,
        other_members: None,
    };

    /// Build the set from a premise's parts.
    ///
    /// `foreign`: the names other code writes, `None` when a written name is
    /// computed (open). `universe`: a scan view's name universe, `None` for a
    /// whole premise. `own`: the module's own deferred writes, `None` when the
    /// module can write through an unknown key.
    pub fn from_premise(
        foreign: Option<&[NameId]>,
        universe: Option<&[NameId]>,
        own: Option<&[NameId]>,
    ) -> Self {
        let writes = match (foreign, own) {
            (Some(foreign), Some(own)) => CallbackWrites::Bounded {
                names: foreign.iter().chain(own).copied().collect(),
                universe: universe.map(|names| names.iter().copied().collect()),
            },
            _ => CallbackWrites::All,
        };
        Self {
            writes,
            foreign: foreign.map(|names| names.iter().copied().collect()),
            other_members: None,
        }
    }

    /// Resolve a graph premise against a source-owned, immutable name table.
    /// Provider reads can spell arbitrary names, including ones absent from
    /// the tree and its implicit loader slots.
    pub fn from_spelled_premise(
        names: &Names,
        foreign: Option<&[Box<str>]>,
        universe: Option<&[Box<str>]>,
        own: Option<&[Box<str>]>,
    ) -> Self {
        let interned = |words: &[Box<str>]| {
            words
                .iter()
                .filter_map(|word| names.find(word.as_ref()))
                .collect::<Vec<_>>()
        };
        let mut result = Self::from_premise(
            foreign.map(interned).as_deref(),
            universe.map(interned).as_deref(),
            own.map(interned).as_deref(),
        );
        if let (Some(foreign), Some(own)) = (foreign, own) {
            let written: HashSet<_> = foreign
                .iter()
                .chain(own)
                .filter(|word| names.find(word.as_ref()).is_none())
                .collect();
            let exceptions: HashSet<Box<str>> = match universe {
                None => written.into_iter().cloned().collect(),
                Some(known) => known
                    .iter()
                    .filter(|word| names.find(word.as_ref()).is_none() && !written.contains(word))
                    .cloned()
                    .collect(),
            };
            if !exceptions.is_empty() {
                result.other_members = Some(exceptions);
            }
        }
        result
    }

    #[cfg(test)]
    pub(super) fn admits(&self, name: NameId) -> bool {
        self.answer(CallbackQuestion::MayRebind(name))
    }

    #[cfg(test)]
    pub(super) fn is_unrestricted(&self) -> bool {
        self.answer(CallbackQuestion::Unrestricted)
    }

    /// A from-import may name a member absent from the provider's interner.
    /// A whole bounded premise accounts for it; a scan view does not.
    pub(super) fn admits_provider_member(&self, name: Option<NameId>, spelling: &str) -> bool {
        match name {
            Some(name) => self.answer(CallbackQuestion::MayRebind(name)),
            None => {
                self.answer(CallbackQuestion::UninternedProviderMember)
                    ^ self
                        .other_members
                        .as_ref()
                        .is_some_and(|members| members.contains(spelling))
            }
        }
    }

    fn answer(&self, question: CallbackQuestion) -> bool {
        match (&self.writes, question) {
            (_, CallbackQuestion::ForeignWrite(name)) => self
                .foreign
                .as_ref()
                .is_none_or(|foreign| foreign.contains(&name)),
            (_, CallbackQuestion::ForeignUnrestricted) => self.foreign.is_none(),
            (CallbackWrites::All, CallbackQuestion::ExplicitSlot(_))
            | (CallbackWrites::Bounded { .. }, CallbackQuestion::Unrestricted)
            | (
                CallbackWrites::Bounded { universe: None, .. },
                CallbackQuestion::UninternedProviderMember,
            ) => false,
            (CallbackWrites::All, _)
            | (
                CallbackWrites::Bounded {
                    universe: Some(_), ..
                },
                CallbackQuestion::UninternedProviderMember,
            ) => true,
            (CallbackWrites::Bounded { names, .. }, CallbackQuestion::ExplicitSlot(name)) => {
                names.contains(&name)
            }
            (CallbackWrites::Bounded { names, universe }, CallbackQuestion::MayRebind(name)) => {
                names.contains(&name)
                    || universe
                        .as_ref()
                        .is_some_and(|known| !known.contains(&name))
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum CallbackQuestion {
    ForeignWrite(NameId),
    MayRebind(NameId),
    ExplicitSlot(NameId),
    Unrestricted,
    ForeignUnrestricted,
    UninternedProviderMember,
}

/// Answers consumed by one local evaluation under a fixed tree/interner.
#[derive(Debug, Default)]
pub(super) struct PolicyReads {
    namespace: HashMap<CallbackQuestion, bool>,
    normal_results: IdentityMask,
}

impl PolicyReads {
    pub(super) fn normal_results(&self) -> IdentityMask {
        self.normal_results
    }

    /// Foreign-slot membership is the only part of a bounded local premise
    /// a change to one spelled foreign name can affect.
    pub(super) fn named_slots(&self) -> impl Iterator<Item = NameId> + '_ {
        self.namespace
            .keys()
            .filter_map(|question| match *question {
                CallbackQuestion::ForeignWrite(name)
                | CallbackQuestion::MayRebind(name)
                | CallbackQuestion::ExplicitSlot(name) => Some(name),
                CallbackQuestion::Unrestricted
                | CallbackQuestion::ForeignUnrestricted
                | CallbackQuestion::UninternedProviderMember => None,
            })
    }

    pub(super) fn holds_under(&self, premise: &CallbackWritable) -> bool {
        self.namespace
            .iter()
            .all(|(&question, &answer)| premise.answer(question) == answer)
    }
}

#[derive(Default)]
pub(super) struct PolicyReadLog(RefCell<PolicyReads>);

impl PolicyReadLog {
    pub(super) fn extend(&self, reads: PolicyReads) {
        let mut retained = self.0.borrow_mut();
        retained.namespace.extend(reads.namespace);
        retained.normal_results |= reads.normal_results;
    }

    pub(super) fn finish(self) -> PolicyReads {
        self.0.into_inner()
    }
}

/// A scope-local view of the same premise, optionally recording semantic reads.
#[derive(Clone, Copy)]
pub(super) struct PolicyReader<'a> {
    premise: &'a CallbackWritable,
    reads: Option<&'a PolicyReadLog>,
}

impl<'a> PolicyReader<'a> {
    pub(super) fn new(premise: &'a CallbackWritable, reads: Option<&'a PolicyReadLog>) -> Self {
        Self { premise, reads }
    }

    pub(super) fn admits(self, name: NameId) -> bool {
        self.read(CallbackQuestion::MayRebind(name))
    }

    /// Whether code outside the module may write a named export slot.
    /// Own writes and names outside a projected universe do not answer it.
    pub(super) fn foreign_write(self, name: Option<NameId>) -> bool {
        self.read(name.map_or(
            CallbackQuestion::ForeignUnrestricted,
            CallbackQuestion::ForeignWrite,
        ))
    }

    pub(super) fn writes_slot(self, name: NameId) -> bool {
        self.read(CallbackQuestion::ExplicitSlot(name))
    }

    pub(super) fn is_unrestricted(self) -> bool {
        self.read(CallbackQuestion::Unrestricted)
    }

    /// Whether code outside the module may write a name its premise does
    /// not spell. An unrestricted premise without it is open only through
    /// the module's own computed writes.
    pub(super) fn foreign_unrestricted(self) -> bool {
        self.read(CallbackQuestion::ForeignUnrestricted)
    }

    pub(super) fn normal_none(self, exact_callee: IdentityMask, supplied: IdentityMask) -> bool {
        // A runtime selection can change only the catalog's feature-dependent
        // intrinsic results. Remember the negative answers as well as positives.
        if !FEATURE_DEPENDENT_NONE_INTRINSICS.intersects(exact_callee) {
            return false;
        }
        if let Some(log) = self.reads {
            log.0.borrow_mut().normal_results |= exact_callee;
        }
        supplied.intersects(exact_callee)
    }

    fn read(self, question: CallbackQuestion) -> bool {
        let answer = self.premise.answer(question);
        if let Some(reads) = self.reads {
            reads.0.borrow_mut().namespace.insert(question, answer);
        }
        answer
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn individual_membership_does_not_certify_other_callback_answers() {
        let name = NameId::from_index(0);
        let projected = CallbackWritable::from_premise(Some(&[]), Some(&[]), Some(&[]));
        let explicit = CallbackWritable::from_premise(Some(&[name]), None, Some(&[]));
        assert_eq!(projected.admits(name), explicit.admits(name));
        assert_eq!(projected.admits(name), CallbackWritable::ALL.admits(name));

        let log = PolicyReadLog::default();
        let reader = PolicyReader::new(&projected, Some(&log));
        assert!(!reader.writes_slot(name));
        assert!(!log.finish().holds_under(&explicit));

        let log = PolicyReadLog::default();
        let reader = PolicyReader::new(&projected, Some(&log));
        assert!(!reader.is_unrestricted());
        assert!(!log.finish().holds_under(&CallbackWritable::ALL));

        // The same unrestricted local answer may name a very different
        // set of external writers when an own computed store is present.
        let own = CallbackWritable::from_premise(Some(&[]), None, None);
        let log = PolicyReadLog::default();
        let reader = PolicyReader::new(&own, Some(&log));
        assert!(reader.is_unrestricted());
        assert!(!reader.foreign_unrestricted());
        assert!(!log.finish().holds_under(&CallbackWritable::ALL));
    }
}
