//! Source candidate closure for a catalog of admitted program modules.
//!
//! Each reached module contributes one initializer scan under its supplied
//! premise. The scan retains the requests and binding facts that later rules
//! need to settle import resolution and callable activation.

use std::collections::{BTreeMap, HashMap, VecDeque};

use crate::closed_world::scan::{ModuleContext, ScanUnit, UnitScan, scan_unit};
use crate::closed_world::scope::ScopeId;
use crate::closed_world::table::ModuleTable;
use crate::closed_world::transfer::{ModuleEvaluation, UnitPolicy};
use crate::tree::{NodeId, SourceKey, Tree};

mod publication;
pub use publication::{ImportedFunctionPublication, PublicationObligation, PublishedFunction};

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

    #[cfg(test)]
    pub(super) fn admission_count(&self) -> usize {
        self.admissions.len()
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

/// A captured activation and the exact local definition it invokes.
#[derive(Debug)]
pub struct ContextualCallDiscovery {
    pub definition: NodeId,
    pub unit: UnitDiscovery,
}

/// A reached module's initializer and the function bodies it can activate.
#[derive(Debug)]
pub struct ModuleDiscovery {
    pub initializer: UnitDiscovery,
    /// The defining nodes belong to this module's canonical tree.
    pub owners: BTreeMap<NodeId, UnitDiscovery>,
    /// Captured activations keyed by call node in this module's tree.
    pub contextual_calls: BTreeMap<NodeId, ContextualCallDiscovery>,
    /// From-import bindings used as possible callees during initialization.
    pub imported_functions: Vec<ImportedFunctionPublication>,
}

/// Scan the admitted sources reachable from `roots` through C2's initializer
/// import candidates and operand-free, exact local calls. A body with
/// captures is considered under each proved initializer call's bindings.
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
    let mut publications = Vec::with_capacity(modules.len());
    publications.resize_with(modules.len(), || None);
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
        publications[id.0] = Some(publication::normal_exit(
            module,
            &evaluation,
            initializer.scan(),
        ));
        let mut owners = BTreeMap::new();
        let mut contextual_calls = BTreeMap::new();
        let ssa = module.table.graphs[ScopeId::MODULE.index()].ssa();
        for call in &initializer.scan.local_calls {
            let Some(row) = ssa.initializer_call(call.site) else {
                continue;
            };
            let capture_free = row.captures.is_empty();
            if (capture_free && owners.contains_key(&call.definition))
                || contextual_calls.contains_key(&call.site)
            {
                continue;
            }
            let Some(scan) =
                evaluation.with_initializer_activation(call.site, call.definition, |evaluation| {
                    scan_unit(
                        module.tree,
                        module.table,
                        evaluation,
                        &module.context,
                        ScanUnit::Owner(call.definition),
                        module.opaque_activation_sources,
                    )
                })
            else {
                continue;
            };
            let unit = admit(scan);
            if capture_free {
                owners.insert(call.definition, unit);
            } else {
                contextual_calls.insert(
                    call.site,
                    ContextualCallDiscovery {
                        definition: call.definition,
                        unit,
                    },
                );
            }
        }
        discovered.insert(
            id,
            ModuleDiscovery {
                initializer,
                owners,
                contextual_calls,
                imported_functions: Vec::new(),
            },
        );
    }
    publication::project_calls(modules, &names, &publications, &mut discovered);
    Ok(discovered)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TargetMinor;
    use crate::closed_world::premise::CallbackWritable;
    use crate::closed_world::scan::ImportError;
    use crate::closed_world::table::module_table;
    use crate::closed_world::tests::{run_program_fixture_with_callback, tree_of};
    use crate::closed_world::transfer::CodeRebinding;

    const ENTRY: ModuleId = ModuleId(0);

    fn closed_callback() -> CallbackWritable {
        CallbackWritable::from_premise(Some(&[]), None, Some(&[]))
    }

    #[test]
    fn captured_import_uses_the_binding_at_call_time() {
        let source = "target = 'early'\ndef activate():\n    __import__(target)\ntarget = 'actual'\nactivate()\ntarget = 'late'\n";
        let reached = run_program_fixture_with_callback(
            &[
                ("entry", source),
                ("early", ""),
                ("actual", ""),
                ("late", ""),
            ],
            &[ENTRY],
            &[],
            &CallbackWritable::All,
        )
        .unwrap();
        assert_eq!(
            reached.keys().copied().collect::<Vec<_>>(),
            [ENTRY, ModuleId(2)]
        );
        let module = &reached[&ENTRY];
        let [call] = module.initializer.scan().local_calls.as_slice() else {
            panic!("expected one exact local call");
        };
        assert!(module.owners.is_empty());
        let activation = &module.contextual_calls[&call.site];
        assert_eq!(activation.definition, call.definition);
        assert_eq!(
            activation.unit.candidates().collect::<Vec<_>>(),
            [("actual", SourceAdmission::Admitted(ModuleId(2)))]
        );
        let [site] = activation.unit.scan().sites.as_slice() else {
            panic!("expected one import site");
        };
        assert_eq!(site.request.as_ref().unwrap().name, "actual");
        assert!(activation.unit.scan().partitions.is_empty());
    }

    #[test]
    fn open_capture_or_reentrant_importer_keeps_a_runtime_site() {
        for (source, callback) in [
            (
                "target = acquire()\ndef activate():\n    __import__(target)\nactivate()\n",
                closed_callback(),
            ),
            (
                "target = 'candidate'\ndef activate():\n    callback()\n    __import__(target)\nactivate()\n",
                CallbackWritable::All,
            ),
        ] {
            let reached = run_program_fixture_with_callback(
                &[("entry", source), ("candidate", "")],
                &[ENTRY],
                &[],
                &callback,
            )
            .unwrap();
            assert_eq!(reached.keys().copied().collect::<Vec<_>>(), [ENTRY]);
            let module = &reached[&ENTRY];
            let [call] = module.initializer.scan().local_calls.as_slice() else {
                panic!("expected one exact initializer edge");
            };
            let [site] = module.contextual_calls[&call.site]
                .unit
                .scan()
                .sites
                .as_slice()
            else {
                panic!("expected the unresolved import site");
            };
            assert!(site.request.is_none());
            assert!(site.plan.requires_runtime && site.plan.requires_runtime_execution);
        }
    }

    #[test]
    fn relative_import_retains_runtime_package_resolution() {
        let source = "target = 'captured'\ndef activate():\n    from . import sibling\n    return target\nactivate()\n";
        let reached = run_program_fixture_with_callback(
            &[("package.entry", source), ("package.sibling", "")],
            &[ENTRY],
            &[],
            &closed_callback(),
        )
        .unwrap();
        assert_eq!(reached.keys().copied().collect::<Vec<_>>(), [ENTRY]);
        let activation = reached[&ENTRY].contextual_calls.values().next().unwrap();
        let [site] = activation.unit.scan().sites.as_slice() else {
            panic!("expected the relative statement site");
        };
        assert_eq!(site.request.as_ref().unwrap().level, 1);
        assert_eq!(site.plan.errors, [ImportError::UnknownPackage]);
        assert!(site.plan.requires_runtime);
    }

    #[test]
    fn initializer_never_specializes_across_unmodeled_callbacks() {
        for source in [
            // A truth conversion can rebind the initializer callee.
            "def activate():\n    import stale\nif flag:\n    activate()\n",
            // The discarded Boolean operation may dispatch `flag.__bool__`.
            "def activate():\n    import stale\nnot flag\nactivate()\n",
            // Dropping the named binding can run the displaced object's finalizer.
            "victim = acquire()\ndef activate():\n    import stale\ndel victim\nactivate()\n",
            // A callback may install a shadowed value before the def's store.
            "import callback\ndef activate():\n    import stale\nactivate()\n",
            // The clobber on the exceptional edge may change the callee.
            // Both normal truth outcomes break. A raising truth callback
            // reaches the handler directly from the branch.
            "while True:\n    def activate():\n        import stale\n    try:\n        if flag:\n            break\n        else:\n            break\n        break\n    except:\n        activate()\n        break\n",
            "def activate():\n    import stale\ntry:\n    callback()\nexcept:\n    activate()\n",
        ] {
            let reached = run_program_fixture_with_callback(
                &[("entry", source), ("stale", "")],
                &[ENTRY],
                &[],
                &CallbackWritable::All,
            )
            .unwrap();
            let module = &reached[&ENTRY];
            assert!(module.initializer.scan().local_calls.is_empty(), "{source}");
            assert!(module.owners.is_empty(), "{source}");
            assert!(module.contextual_calls.is_empty(), "{source}");
            assert!(!reached.contains_key(&ModuleId(1)), "{source}");
        }

        for source in [
            "target = 'stale'\ndef activate():\n    if flag:\n        __import__(target)\nactivate()\n",
            "target = 'stale'\ndef activate():\n    victim = acquire()\n    del victim\n    __import__(target)\nactivate()\n",
        ] {
            let reached = run_program_fixture_with_callback(
                &[("entry", source), ("stale", "")],
                &[ENTRY],
                &[],
                &CallbackWritable::All,
            )
            .unwrap();
            let module = &reached[&ENTRY];
            assert_eq!(module.initializer.scan().local_calls.len(), 1, "{source}");
            assert!(module.contextual_calls.is_empty(), "{source}");
            assert!(!reached.contains_key(&ModuleId(1)), "{source}");
        }
    }

    #[test]
    fn contextual_scans_isolate_the_same_owner_and_its_eager_class() {
        let source = concat!(
            "choice = option is None\n",
            "def activate():\n",
            "    class Reader:\n",
            "        __import__(target)\n",
            "if choice:\n",
            "    target = 'left'\n",
            "    activate()\n",
            "else:\n",
            "    target = 'right'\n",
            "    activate()\n",
        );
        let callback = closed_callback();
        let tree = tree_of(source, 12);
        let table = module_table(&tree, TargetMinor::from_minor(12).unwrap());
        let context = ModuleContext {
            module_name: Some("entry"),
            is_package: false,
        };
        let policy = UnitPolicy {
            callback: &callback,
            canonical_imports: true,
            noncanonical_imports: &[],
            callback_member_writes: Default::default(),
            entry_invalid_members: Default::default(),
            foreign_writes_builtins: false,
            target_minor: 12,
            target_sys_platform: None,
            native_class_preparation: false,
            activation_arguments: &[],
            code_rebinding: CodeRebinding::Closed,
        };
        let mut evaluation = ModuleEvaluation::new(&tree, &table, &policy);
        let scan = |evaluation: &mut ModuleEvaluation<'_>, unit| {
            scan_unit(&tree, &table, evaluation, &context, unit, None)
        };
        let initial = scan(&mut evaluation, ScanUnit::Module).unwrap();
        let [left, right] = initial.local_calls.as_slice() else {
            panic!("expected both mutually exclusive initializer sites");
        };
        assert_eq!(left.definition, right.definition);
        let owner = ScanUnit::Owner(left.definition);
        let baseline = scan(&mut evaluation, owner).unwrap();
        assert!(baseline.imports.is_empty());
        assert_eq!(baseline.partitions.len(), 1);
        for (call, name) in [(left, "left"), (right, "right")] {
            let activated = evaluation
                .with_initializer_activation(call.site, call.definition, |evaluation| {
                    scan(evaluation, owner)
                })
                .unwrap();
            assert_eq!(activated.imports, [name]);
            assert!(activated.partitions.is_empty());
            assert_eq!(scan(&mut evaluation, owner).unwrap(), baseline);
        }
        let reached = run_program_fixture_with_callback(
            &[("entry", source), ("left", ""), ("right", "")],
            &[ENTRY],
            &[],
            &callback,
        )
        .unwrap();
        assert_eq!(reached[&ENTRY].contextual_calls.len(), 2);
        assert_eq!(
            reached.keys().copied().collect::<Vec<_>>(),
            [ENTRY, ModuleId(1), ModuleId(2)]
        );
    }
}
