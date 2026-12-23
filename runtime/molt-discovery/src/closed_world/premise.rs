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

use super::cfg::BlockId;
use super::transfer::ImportedValue;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::catalog_generated::FEATURE_DEPENDENT_NONE_INTRINSICS;
use crate::symbol::{LocalSymbol, LocalSymbols};
use molt_python_identity::{IdentityMask, MemberMask};

/// A store through a module's own mapping: the mapping's expression and the
/// names, `None` for a computed one.
type InitializerStore = (crate::SourceKey, Option<HashSet<LocalSymbol>>);

/// The module globals a callback may rebind.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallbackWritable {
    writes: CallbackWrites,
    stars: Option<Arc<[(crate::SourceKey, StarExports)]>>,
    successful_imports: Option<Arc<[BlockId]>>,
    foreign: Option<HashSet<LocalSymbol>>,
    /// Whether reached code may write a frame's locals through the frame.
    /// `true` until the graph answers.
    frame_locals: bool,
    /// Each store the module's initializer makes through its own mapping. No
    /// callback makes these stores: the module's summary states them. `None`
    /// is any store: no summary has answered.
    initializer: Option<Arc<[InitializerStore]>>,
    /// What each from-import binds, where its provider proves it.
    imported: Option<Arc<[(crate::SourceKey, ImportedValue)]>>,
    /// Classes of this module on which reached code may store a name that
    /// class creation selects.
    replaced_hooks: Option<Arc<[crate::SourceKey]>>,
}

/// Exact export lists override the normal exclusion of private names.
/// No row for an alias means its provider has not proved either case.
#[derive(Clone, Debug, PartialEq, Eq)]
enum StarExports {
    // A suspended provider may not have reached its export declaration.
    // Both its current public names and its eventual list are possible.
    Reentrant(HashSet<LocalSymbol>),
    Public,
    Listed(HashSet<LocalSymbol>),
}

/// The provider at one import, as distinct from its eventual module exit.
pub enum StarImport {
    Exit(super::scan::SourceAllExports),
    /// No callback between the import and return to this initializer.
    Reentrant(Arc<[Box<str>]>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum CallbackWrites {
    /// Any global: no closed graph, or a write with an unknown name.
    All,
    Bounded {
        /// Foreign named writes and the module's own deferred writes.
        names: HashSet<LocalSymbol>,
        /// The names the premise speaks for; `None` for a whole premise.
        universe: Option<HashSet<LocalSymbol>>,
    },
}

/// Any callback write, in a module whose initializer makes no mapping store.
#[cfg(test)]
pub(crate) static ANY_CALLBACK_WITHOUT_STORES: std::sync::LazyLock<CallbackWritable> =
    std::sync::LazyLock::new(|| CallbackWritable::ALL.without_initializer_writes());

impl CallbackWritable {
    pub const ALL: Self = Self {
        writes: CallbackWrites::All,
        stars: None,
        successful_imports: None,
        foreign: None,
        frame_locals: true,
        initializer: None,
        imported: None,
        replaced_hooks: None,
    };

    /// Build the set from a premise's parts.
    ///
    /// `foreign`: the names other code writes, `None` when a written name is
    /// computed (open). `universe`: a scan view's name universe, `None` for a
    /// whole premise. `own`: the module's own deferred writes, `None` when the
    /// module can write through an unknown key.
    pub fn from_premise(
        foreign: Option<&[LocalSymbol]>,
        universe: Option<&[LocalSymbol]>,
        own: Option<&[LocalSymbol]>,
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
            stars: None,
            successful_imports: None,
            foreign: foreign.map(|names| names.iter().copied().collect()),
            frame_locals: true,
            initializer: None,
            imported: None,
            replaced_hooks: None,
        }
    }

    /// Whether the graph holds a writer of frame locals.
    #[must_use]
    pub fn with_frame_locals_writer(mut self, writer: bool) -> Self {
        self.frame_locals = writer;
        self
    }

    /// The stores the module's initializer makes through its own mapping.
    #[must_use]
    pub fn with_initializer_writes(
        mut self,
        names: &LocalSymbols,
        writes: &[crate::namespace_summary::InitializerWrite],
    ) -> Self {
        let rows = writes.iter().map(|write| {
            let written = write.names.as_ref();
            let written = written.map(|written| written.iter().filter_map(|name| names.find(name)));
            (write.mapping, written.map(Iterator::collect))
        });
        self.initializer = Some(rows.collect());
        self
    }

    /// A module whose initializer stores nothing through its own mapping.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn without_initializer_writes(mut self) -> Self {
        self.initializer = Some(Arc::default());
        self
    }

    /// Resolve a graph premise against a source-owned, immutable name table.
    /// Provider reads can spell arbitrary names, including ones absent from
    /// the tree and its implicit loader slots.
    pub fn from_spelled_premise(
        names: &LocalSymbols,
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
        Self::from_premise(
            foreign.map(interned).as_deref(),
            universe.map(interned).as_deref(),
            own.map(interned).as_deref(),
        )
    }

    #[cfg(test)]
    pub(super) fn admits(&self, name: LocalSymbol) -> bool {
        self.answer(CallbackQuestion::MayRebind(name))
    }

    /// A changed provider or hook reopens the exceptional edge under
    /// the same read certificate as a changed binding.
    pub fn set_successful_imports(&mut self, blocks: Vec<BlockId>) -> bool {
        if self.successful_imports() == blocks {
            return false;
        }
        self.successful_imports = (!blocks.is_empty()).then(|| blocks.into());
        true
    }

    /// What each from-import binds. Rows with no proof are left out.
    pub fn set_imported(&mut self, values: Vec<(crate::SourceKey, ImportedValue)>) -> bool {
        if self.imported.as_deref().unwrap_or_default() == values {
            return false;
        }
        self.imported = (!values.is_empty()).then(|| values.into());
        true
    }

    fn imported(&self, alias: crate::SourceKey) -> Option<ImportedValue> {
        self.imported
            .iter()
            .flat_map(|values| values.iter())
            .find(|(site, _)| *site == alias)
            .map(|(_, value)| *value)
    }

    #[must_use]
    pub fn with_replaced_hooks(mut self, classes: &[crate::SourceKey]) -> Self {
        self.replaced_hooks = (!classes.is_empty()).then(|| classes.into());
        self
    }

    pub fn successful_imports(&self) -> &[BlockId] {
        self.successful_imports.as_deref().unwrap_or_default()
    }

    pub fn set_star_exports(
        &mut self,
        names: &LocalSymbols,
        exports: &[(crate::SourceKey, StarImport)],
    ) -> bool {
        use super::scan::SourceAllExports;
        let stars: Vec<_> = exports
            .iter()
            .filter_map(|(alias, answer)| {
                let bound = match answer {
                    StarImport::Reentrant(keys) => StarExports::Reentrant(
                        keys.iter().filter_map(|key| names.find(key)).collect(),
                    ),
                    StarImport::Exit(SourceAllExports::Known(keys)) => {
                        StarExports::Listed(keys.iter().filter_map(|key| names.find(key)).collect())
                    }
                    StarImport::Exit(SourceAllExports::Absent) => StarExports::Public,
                    StarImport::Exit(
                        SourceAllExports::Unknown(_) | SourceAllExports::Incomplete,
                    ) => return None,
                };
                Some((*alias, bound))
            })
            .collect();
        if self.stars() == stars {
            return false;
        }
        self.stars = (!stars.is_empty()).then(|| Arc::from(stars));
        true
    }

    fn stars(&self) -> &[(crate::SourceKey, StarExports)] {
        self.stars.as_deref().unwrap_or_default()
    }

    fn answer(&self, question: CallbackQuestion) -> bool {
        match (&self.writes, question) {
            (_, CallbackQuestion::Star(alias, name, private)) => self
                .stars()
                .iter()
                .find(|(site, _)| *site == alias)
                .is_none_or(|(_, exports)| match exports {
                    StarExports::Reentrant(names) => !private || names.contains(&name),
                    StarExports::Public => !private,
                    StarExports::Listed(names) => names.contains(&name),
                }),
            (_, CallbackQuestion::ReentrantImport(alias)) => {
                self.stars().iter().any(|(site, exports)| {
                    *site == alias && matches!(exports, StarExports::Reentrant(_))
                })
            }
            (_, CallbackQuestion::ImportSucceeded(block)) => {
                self.successful_imports().contains(&block)
            }
            (_, CallbackQuestion::ForeignWrite(name)) => self
                .foreign
                .as_ref()
                .is_none_or(|foreign| foreign.contains(&name)),
            (_, CallbackQuestion::ForeignUnrestricted) => self.foreign.is_none(),
            (_, CallbackQuestion::FrameLocals) => self.frame_locals,
            (_, CallbackQuestion::InitializerWrite(name, at)) => {
                self.initializer.as_ref().is_none_or(|rows| {
                    rows.iter().any(|(mapping, names)| {
                        at.is_none_or(|at| at == *mapping)
                            && names.as_ref().is_none_or(|names| names.contains(&name))
                    })
                })
            }
            (_, CallbackQuestion::InitializerUnstated) => self.initializer.is_none(),
            (_, CallbackQuestion::Imported(alias, value)) => self.imported(alias) == value,
            (_, CallbackQuestion::HookReplaced(class)) => self
                .replaced_hooks
                .as_ref()
                .is_some_and(|classes| classes.contains(&class)),
            (CallbackWrites::All, CallbackQuestion::ExplicitSlot(_))
            | (CallbackWrites::Bounded { .. }, CallbackQuestion::Unrestricted) => false,
            (CallbackWrites::All, _) => true,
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
    Star(crate::SourceKey, LocalSymbol, bool),
    ReentrantImport(crate::SourceKey),
    ImportSucceeded(BlockId),
    ForeignWrite(LocalSymbol),
    MayRebind(LocalSymbol),
    ExplicitSlot(LocalSymbol),
    Unrestricted,
    ForeignUnrestricted,
    FrameLocals,
    /// Whether no summary states the initializer's stores.
    InitializerUnstated,
    /// Whether the initializer may store the name through its own mapping, at
    /// this mapping expression or (`None`) anywhere.
    InitializerWrite(LocalSymbol, Option<crate::SourceKey>),
    /// Whether the import binds exactly this proven value (or none).
    Imported(crate::SourceKey, Option<ImportedValue>),
    HookReplaced(crate::SourceKey),
}

/// Answers consumed by one local evaluation under a fixed tree/interner.
#[derive(Clone, Debug, Default)]
pub(super) struct PolicyReads {
    // A settled answer and the evaluator it resumes share immutable reads.
    namespace: Arc<[(CallbackQuestion, bool)]>,
    normal_results: IdentityMask,
    /// The canonical members whose validity the evaluation asked about.
    /// Only these bits of the graph's member writes reach its answer.
    members: MemberMask,
}

impl PolicyReads {
    pub(super) fn normal_results(&self) -> IdentityMask {
        self.normal_results
    }

    pub(super) fn member_reads(&self) -> MemberMask {
        self.members
    }

    /// Foreign-slot membership is the only part of a bounded local premise
    /// a change to one spelled foreign name can affect.
    pub(super) fn named_slots(&self) -> impl Iterator<Item = LocalSymbol> + '_ {
        self.namespace
            .iter()
            .filter_map(|&(question, _)| match question {
                CallbackQuestion::Star(_, name, _)
                | CallbackQuestion::ForeignWrite(name)
                | CallbackQuestion::MayRebind(name)
                | CallbackQuestion::ExplicitSlot(name) => Some(name),
                CallbackQuestion::ReentrantImport(_)
                | CallbackQuestion::ImportSucceeded(_)
                | CallbackQuestion::Unrestricted
                | CallbackQuestion::ForeignUnrestricted
                | CallbackQuestion::FrameLocals
                | CallbackQuestion::InitializerWrite(..)
                | CallbackQuestion::InitializerUnstated
                | CallbackQuestion::Imported(..)
                | CallbackQuestion::HookReplaced(_) => None,
            })
    }

    pub(super) fn holds_under(&self, premise: &CallbackWritable) -> bool {
        self.namespace
            .iter()
            .all(|&(question, answer)| premise.answer(question) == answer)
    }
}

#[derive(Default)]
struct PendingReads {
    parameter_read: bool,
    namespace: HashMap<CallbackQuestion, bool>,
    normal_results: IdentityMask,
    members: MemberMask,
}

#[derive(Default)]
pub(super) struct PolicyReadLog(RefCell<PendingReads>);

impl PolicyReadLog {
    pub(super) fn parameter_read(&self) -> bool {
        self.0.borrow().parameter_read
    }

    pub(super) fn extend(&self, reads: PolicyReads) {
        let mut retained = self.0.borrow_mut();
        retained.namespace.extend(reads.namespace.iter().copied());
        retained.normal_results |= reads.normal_results;
        retained.members |= reads.members;
    }

    pub(super) fn finish(self) -> PolicyReads {
        let pending = self.0.into_inner();
        PolicyReads {
            namespace: pending.namespace.into_iter().collect(),
            normal_results: pending.normal_results,
            members: pending.members,
        }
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

    pub(super) fn reentrant_import(self, alias: crate::SourceKey) -> bool {
        self.read(CallbackQuestion::ReentrantImport(alias))
    }

    pub(super) fn star_writes(
        self,
        site: crate::SourceKey,
        name: LocalSymbol,
        names: &LocalSymbols,
    ) -> bool {
        self.read(CallbackQuestion::Star(
            site,
            name,
            names.get(name).starts_with('_'),
        ))
    }

    /// Whether code outside a frame may write its locals.
    pub(super) fn writes_frame_locals(self) -> bool {
        self.read(CallbackQuestion::FrameLocals)
    }

    /// Whether the initializer may store `name` through its own mapping.
    pub(super) fn initializer_writes(self, name: LocalSymbol) -> bool {
        self.read(CallbackQuestion::InitializerWrite(name, None))
    }

    /// The mapping expressions through which the initializer may store `name`,
    /// `None` when no summary states them.
    pub(super) fn initializer_mappings(self, name: LocalSymbol) -> Option<Vec<crate::SourceKey>> {
        if self.read(CallbackQuestion::InitializerUnstated) {
            return None;
        }
        let rows = self.premise.initializer.iter().flat_map(|rows| rows.iter());
        let mappings = rows
            .map(|&(mapping, _)| mapping)
            .filter(|&mapping| self.read(CallbackQuestion::InitializerWrite(name, Some(mapping))));
        Some(mappings.collect())
    }

    /// What the from-import `alias` binds, when its provider proves it.
    pub(super) fn imported(self, alias: crate::SourceKey) -> Option<ImportedValue> {
        let value = self.premise.imported(alias);
        self.read(CallbackQuestion::Imported(alias, value));
        value
    }

    /// Whether reached code may replace a name that class creation selects
    /// on a class of this module.
    pub(super) fn creation_hook_replaced(self, class: crate::SourceKey) -> bool {
        self.read(CallbackQuestion::HookReplaced(class))
    }

    pub(super) fn import_succeeded(self, block: BlockId) -> bool {
        self.read(CallbackQuestion::ImportSucceeded(block))
    }

    pub(super) fn observe_parameter(self) {
        if let Some(log) = self.reads {
            log.0.borrow_mut().parameter_read = true;
        }
    }

    pub(super) fn admits(self, name: LocalSymbol) -> bool {
        self.read(CallbackQuestion::MayRebind(name))
    }

    /// Whether code outside the module may write a named export slot.
    /// Own writes and names outside a projected universe do not answer it.
    pub(super) fn foreign_write(self, name: Option<LocalSymbol>) -> bool {
        self.read(name.map_or(
            CallbackQuestion::ForeignUnrestricted,
            CallbackQuestion::ForeignWrite,
        ))
    }

    pub(super) fn writes_slot(self, name: LocalSymbol) -> bool {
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

    /// Record the canonical members a validity question names. The
    /// caller must see no other bits of the policy's member masks.
    pub(super) fn observe_members(self, members: MemberMask) {
        if let Some(log) = self.reads {
            log.0.borrow_mut().members |= members;
        }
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
        let name = LocalSymbol::from_index(0);
        let projected = CallbackWritable::from_premise(Some(&[]), Some(&[]), Some(&[]));
        let explicit = CallbackWritable::from_premise(Some(&[name]), None, Some(&[]));
        assert_eq!(projected.admits(name), explicit.admits(name));
        assert_eq!(projected.admits(name), CallbackWritable::ALL.admits(name));
        // A premise that states no initializer stores does not deny them.
        assert!(PolicyReader::new(&projected, None).initializer_writes(name));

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
