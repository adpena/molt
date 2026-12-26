//! The call sites that the demand solve has reached. One row holds what
//! every scan of the enclosing body found at one syntactic call.

use std::sync::Arc;

use super::super::ModuleId;
use super::{Binding, BindingKey, DemandInput, ImportEffect};
use super::{Callable, NamespaceView, Value};
use crate::SourceKey;
use crate::closed_world::transfer::{MemberCall, Selector, SourceCall};
use crate::facts::intern::{Id, Interner};
use molt_python_identity::PythonIdentity;

/// Keep the scan's canonical argument row, including the member name
/// for descriptor dispatch. A direct call never aliases a member call.
#[derive(PartialEq, Eq, Hash)]
pub(super) enum SiteCall {
    Direct(Arc<SourceCall>),
    Member(Arc<MemberCall>),
}

impl std::ops::Deref for SiteCall {
    type Target = SourceCall;
    fn deref(&self) -> &Self::Target {
        match self {
            Self::Direct(call) => call,
            Self::Member(row) => &row.call,
        }
    }
}

/// A call site: one syntactic call in one module, as a direct or a
/// member call. Every scan of the enclosing body, ordinary or contextual,
/// finds the same site.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct SiteKey {
    pub(super) module: ModuleId,
    pub(super) owner: SourceKey,
    pub(super) member: bool,
}

/// What one scan of the enclosing body found at a site: its argument
/// facts and import effects. Scans under different contexts may differ.
#[derive(PartialEq, Eq, Hash)]
pub(super) struct Variant {
    pub(super) call: SiteCall,
    pub(super) imports: Box<[Arc<ImportEffect>]>,
}

pub(super) type Selectors = Box<[Option<Selector>]>;

pub(super) struct Site {
    pub(super) module: ModuleId,
    pub(super) owner: SourceKey,
    pub(super) callee: Value,
    /// The argument syntax, the same in every variant.
    pub(super) selectors: Id<Selectors>,
    pub(super) variants: indexmap::IndexSet<Variant>,
    /// The callees the site entered, with their binding, in order.
    pub(super) edges: Vec<(Callable, Binding)>,
    /// The imported identities the site's callee value delivered.
    pub(super) imported: Vec<PythonIdentity>,
    /// The namespace methods the site's callee value delivered.
    pub(super) namespaces: Vec<NamespaceView>,
}

impl Site {
    pub(super) fn variant(&self, variant: usize) -> &Variant {
        self.variants.get_index(variant).expect("site variant")
    }

    /// Any variant: for the facts every variant shares.
    pub(super) fn call(&self) -> &SiteCall {
        &self.variant(0).call
    }
}

/// What `Sites::register` found new.
pub(super) struct Registered {
    pub(super) site: usize,
    pub(super) variant: usize,
    pub(super) new_site: bool,
}

#[derive(Default)]
pub(super) struct Sites {
    pub(super) rows: indexmap::IndexMap<SiteKey, Site>,
    pub(super) selectors: Interner<Selectors>,
}

impl Sites {
    /// Join a scan's row to its site. `None` when the scan did not reach
    /// the call or the site already holds the same variant.
    pub(super) fn register(
        &mut self,
        module: ModuleId,
        call: SiteCall,
        scan: &DemandInput,
        callee: impl FnOnce(usize) -> Value,
    ) -> Option<Registered> {
        if scan.reached_call_sites.binary_search(&call.owner).is_err() {
            return None;
        }
        let imports = scan
            .call_imports
            .iter()
            .filter(|row| row.source == call.owner)
            .cloned()
            .collect();
        let key = SiteKey {
            module,
            owner: call.owner,
            member: matches!(call, SiteCall::Member(_)),
        };
        let selectors = self.selectors.intern(
            call.arguments
                .iter()
                .map(|(selector, _, _)| selector.clone())
                .collect(),
        );
        let entry = self.rows.entry(key);
        let site = entry.index();
        let new_site = matches!(entry, indexmap::map::Entry::Vacant(_));
        let row = entry.or_insert_with(|| Site {
            module,
            owner: key.owner,
            callee: callee(site),
            selectors,
            variants: indexmap::IndexSet::new(),
            edges: Vec::new(),
            imported: Vec::new(),
            namespaces: Vec::new(),
        });
        debug_assert!(row.selectors == selectors, "a site's argument syntax");
        let (variant, new_variant) = row.variants.insert_full(Variant { call, imports });
        new_variant.then_some(Registered {
            site,
            variant,
            new_site,
        })
    }

    pub(super) fn binding(&self, id: usize, target: Callable, binding: Binding) -> BindingKey {
        BindingKey {
            target,
            binding,
            selectors: self.get(id).selectors,
        }
    }

    pub(super) fn get(&self, id: usize) -> &Site {
        self.rows.get_index(id).expect("registered call site").1
    }

    pub(super) fn get_mut(&mut self, id: usize) -> &mut Site {
        self.rows.get_index_mut(id).expect("registered call site").1
    }
}
