//! Held output of an operation-scoped demand query, including the source
//! generations needed to interpret its module IDs, source keys and obligations.
use super::{
    DemandDiscovery, DemandError, ModuleId, ProgramCatalog, ProgramModule, ProgramScanCache,
    ProgramSource,
};
use crate::SourceKey;
use crate::closed_world::premise::CallbackWritable;
use crate::closed_world::transfer::UnitPolicyInputs;
use std::collections::BTreeMap;
use std::sync::{Arc, Weak};

pub struct SettledSource {
    name: Box<str>,
    source: Arc<ProgramSource>,
    context: Option<Box<str>>,
    package: bool,
    policy: UnitPolicyInputs,
    callback: CallbackWritable,
    opaque: Option<Vec<SourceKey>>,
}

impl SettledSource {
    fn capture(module: &ProgramModule<'_, '_>) -> Self {
        Self {
            name: module.name.into(),
            source: Arc::clone(module.source),
            context: module.context.module_name.map(Into::into),
            package: module.context.is_package,
            policy: module.policy.into(),
            callback: module.policy.callback.clone(),
            opaque: module.opaque_activation_sources.map(<[_]>::to_vec),
        }
    }

    fn current(&self, module: &ProgramModule<'_, '_>) -> bool {
        Arc::ptr_eq(&self.source, module.source)
            && self.name.as_ref() == module.name
            && self.context.as_deref() == module.context.module_name
            && self.package == module.context.is_package
            && self.policy == module.policy.into()
            && &self.callback == module.policy.callback
            && self.opaque.as_deref() == module.opaque_activation_sources
    }

    pub fn name(&self) -> &str {
        &self.name
    }
    pub fn source(&self) -> &ProgramSource {
        &self.source
    }
}

pub struct SettledProgram {
    demand: DemandDiscovery,
    sources: BTreeMap<ModuleId, SettledSource>,
}

impl SettledProgram {
    pub fn demand(&self) -> &DemandDiscovery {
        &self.demand
    }
    pub fn source(&self, module: ModuleId) -> Option<&SettledSource> {
        self.sources.get(&module)
    }
}

#[derive(Default)]
pub(super) struct SettledOutputs {
    revision: Weak<()>,
    // Unresolved candidate names (including loader submodules) can become
    // available after an addition or removal. Preserve the exact ID/name map.
    names: Vec<Box<str>>,
    outputs: BTreeMap<Vec<ModuleId>, Arc<SettledProgram>>,
}

impl SettledOutputs {
    fn enter(&mut self, catalog: &ProgramCatalog<'_, '_, '_>) {
        if self.revision.ptr_eq(&Arc::downgrade(&catalog.revision)) {
            return;
        }
        let inputs = catalog.modules;
        if !self
            .names
            .iter()
            .map(AsRef::as_ref)
            .eq(inputs.iter().map(|module| module.name))
        {
            self.names = inputs.iter().map(|module| module.name.into()).collect();
            self.outputs.clear();
        } else {
            self.outputs.retain(|_, result| {
                result
                    .sources
                    .iter()
                    .all(|(id, generation)| generation.current(&inputs[id.0]))
            });
        }
        self.revision = Arc::downgrade(&catalog.revision);
    }
}

impl ProgramScanCache {
    /// Return the same held answer to successive binary consumers when the
    /// observed program and its positive and negative source admission agree.
    pub fn settle(
        &mut self,
        catalog: &ProgramCatalog<'_, '_, '_>,
        roots: &[ModuleId],
    ) -> Result<Arc<SettledProgram>, DemandError> {
        self.settled.enter(catalog);
        let mut entries = roots.to_vec();
        entries.sort_unstable();
        entries.dedup();
        if let Some(answer) = self.settled.outputs.get(&entries) {
            return Ok(Arc::clone(answer));
        }
        let demand = self.discover_catalog_demands(catalog, &entries)?;
        let sources = demand
            .modules
            .keys()
            .map(|&id| (id, SettledSource::capture(&catalog.modules[id.0])))
            .collect();
        let answer = Arc::new(SettledProgram { demand, sources });
        self.settled.outputs.insert(entries, Arc::clone(&answer));
        Ok(answer)
    }
}
