//! Source candidate closure for a catalog of admitted program modules.
//!
//! Each reached module contributes one initializer scan under its supplied
//! premise. The scan retains the requests and binding facts that later rules
//! need to settle import resolution and callable activation.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

use crate::closed_world::cfg::Event;
use crate::closed_world::scan::{ModuleContext, ScanUnit, UnitScan, scan_unit};
use crate::closed_world::scope::ScopeId;
use crate::closed_world::table::ModuleTable;
use crate::closed_world::transfer::{ModuleEvaluation, UnitPolicy};
use crate::tree::{Node, NodeId, SourceKey, Tree};

/// A module's position in this solve's admitted catalog.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ModuleId(pub usize);

/// The inputs of one admitted module. Its tree and table must describe the
/// same canonical source and target. Its policy is for the initializer.
pub struct ProgramModule<'a> {
    /// Canonical name in the source catalog, including for script entries.
    pub name: &'a str,
    pub tree: &'a Tree,
    pub table: &'a ModuleTable,
    pub context: ModuleContext<'a>,
    pub policy: &'a UnitPolicy<'a>,
    pub opaque_activation_sources: Option<&'a [SourceKey]>,
}

/// Why the solve rejected its input catalog or roots before scanning.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProgramInputError {
    EmptyModuleName(ModuleId),
    DuplicateModuleName { first: ModuleId, second: ModuleId },
    ContextualModulePolicy(ModuleId),
    UnknownRoot(ModuleId),
}

/// Source admission of a projected import candidate. An unlisted candidate
/// still needs source resolution, including when it names a possible member.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceAdmission {
    Admitted(ModuleId),
    RequiresResolver,
}

/// One unit's scan and the catalog outcome of each import candidate.
#[derive(Debug)]
pub struct UnitDiscovery {
    scan: UnitScan,
    admissions: Vec<SourceAdmission>,
}

impl UnitDiscovery {
    pub fn scan(&self) -> &UnitScan {
        &self.scan
    }

    /// The candidates in scan order. An admitted candidate schedules a
    /// source scan. The original sites retain runtime import obligations.
    pub fn candidates(&self) -> impl Iterator<Item = (&str, SourceAdmission)> + '_ {
        self.scan
            .imports
            .iter()
            .map(String::as_str)
            .zip(self.admissions.iter().copied())
    }
}

/// A reached module's initializer and the function bodies it can activate
/// without capturing a caller's bindings.
#[derive(Debug)]
pub struct ModuleDiscovery {
    pub initializer: UnitDiscovery,
    /// The defining nodes belong to this module's canonical tree.
    pub owners: BTreeMap<NodeId, UnitDiscovery>,
}

/// Scan the admitted sources reachable from `roots` through C2's initializer
/// import candidates and operand-free, exact local calls of functions whose
/// bodies have no captured bindings. Each owner is scanned once per module.
pub fn discover_program(
    modules: &[ProgramModule<'_>],
    roots: &[ModuleId],
) -> Result<BTreeMap<ModuleId, ModuleDiscovery>, ProgramInputError> {
    let mut names = HashMap::with_capacity(modules.len());
    for (index, module) in modules.iter().enumerate() {
        let id = ModuleId(index);
        if module.name.is_empty() {
            return Err(ProgramInputError::EmptyModuleName(id));
        }
        if let Some(first) = names.insert(module.name, id) {
            return Err(ProgramInputError::DuplicateModuleName { first, second: id });
        }
        if !module.policy.activation_arguments.is_empty() {
            return Err(ProgramInputError::ContextualModulePolicy(id));
        }
    }

    let mut scheduled = vec![false; modules.len()];
    let mut queue = VecDeque::new();
    for &root in roots {
        let Some(seen) = scheduled.get_mut(root.0) else {
            return Err(ProgramInputError::UnknownRoot(root));
        };
        if !std::mem::replace(seen, true) {
            queue.push_back(root);
        }
    }

    let mut discovered = BTreeMap::new();
    while let Some(id) = queue.pop_front() {
        let module = &modules[id.0];
        let mut evaluation = ModuleEvaluation::new(module.tree, module.table, module.policy);
        let scan = scan_unit(
            module.tree,
            module.table,
            &mut evaluation,
            &module.context,
            ScanUnit::Module,
            module.opaque_activation_sources,
        )
        .expect("a canonical module has an initializer scan");
        let mut admit = |scan: UnitScan| {
            let admissions = scan
                .imports
                .iter()
                .map(|candidate| {
                    let Some(&target) = names.get(candidate.as_str()) else {
                        return SourceAdmission::RequiresResolver;
                    };
                    if !std::mem::replace(&mut scheduled[target.0], true) {
                        queue.push_back(target);
                    }
                    SourceAdmission::Admitted(target)
                })
                .collect();
            UnitDiscovery { scan, admissions }
        };
        let initializer = admit(scan);
        let mut owners = BTreeMap::new();
        if !initializer.scan.local_calls.is_empty() {
            // The CFG represents each outer binding an activation may read
            // as a read at its defining node, including reads of nested scopes.
            let captures: HashSet<_> = module.table.graphs[ScopeId::MODULE.index()]
                .cfg
                .blocks
                .iter()
                .flat_map(|block| &block.events)
                .filter_map(|event| match event {
                    Event::Read { node, .. }
                        if matches!(module.tree.node(*node), Node::FunctionDef { .. }) =>
                    {
                        Some(*node)
                    }
                    _ => None,
                })
                .collect();
            for call in &initializer.scan.local_calls {
                if captures.contains(&call.definition) {
                    continue;
                }
                owners.entry(call.definition).or_insert_with(|| {
                    let scan = scan_unit(
                        module.tree,
                        module.table,
                        &mut evaluation,
                        &module.context,
                        ScanUnit::Owner(call.definition),
                        module.opaque_activation_sources,
                    )
                    .expect("local call evidence names a function scope");
                    admit(scan)
                });
            }
        }
        discovered.insert(
            id,
            ModuleDiscovery {
                initializer,
                owners,
            },
        );
    }
    Ok(discovered)
}
