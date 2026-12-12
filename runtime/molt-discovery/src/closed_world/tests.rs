//! Tests of part 1's scope tree, graphs and SSA.
//!
//! Two oracles:
//!
//! - hand-written expectations for the Python semantics each graph must
//!   encode (which definitions reach each read), written from the language
//!   reference, not from the builder;
//! - an independent reaching-definitions analysis (iterative set dataflow
//!   at event granularity) over the same graphs, which every SSA form must
//!   agree with, run over every scope of Molt's standard-library sources.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::PathBuf;

use super::cfg::{self, BlockId, Cfg, Event, Names, Var};
use super::program::{ModuleDiscovery, ModuleId, ProgramInputError, SourceAdmission};
use super::scope::{ScopeId, ScopeTree, Storage};
use super::ssa::{self, EventRef, Ssa, ValueDef, ValueId};
use crate::tree::{Node, Tree};
use crate::{TargetMinor, canonical, lexical, lower, parse_module};

pub(super) fn tree_of(source: &str, minor: u8) -> Tree {
    let target = TargetMinor::from_minor(minor).expect("a supported minor");
    let parsed = parse_module(source, target).expect("the source parses");
    let mut tree = lower::lower_module(parsed.parsed.syntax(), source, parsed.target);
    canonical::canonicalize(&mut tree);
    tree
}

fn scopes_of(tree: &Tree, minor: u8) -> ScopeTree {
    let target = TargetMinor::from_minor(minor).expect("a supported minor");
    ScopeTree::build(tree, lexical::module_annotation_execution(tree, target))
}

pub(super) fn run_program_fixture(
    sources: &[(&str, &str)],
    roots: &[ModuleId],
    activation_arguments: &[(crate::tree::NodeId, Box<str>)],
) -> Result<BTreeMap<ModuleId, ModuleDiscovery>, ProgramInputError> {
    use super::premise::CallbackWritable;
    run_program_fixture_with_callback(sources, roots, activation_arguments, &CallbackWritable::ALL)
}

pub(super) fn run_program_fixture_with_callback(
    sources: &[(&str, &str)],
    roots: &[ModuleId],
    activation_arguments: &[(crate::tree::NodeId, Box<str>)],
    callback: &super::premise::CallbackWritable,
) -> Result<BTreeMap<ModuleId, ModuleDiscovery>, ProgramInputError> {
    use super::program::{ProgramModule, ProgramSource, discover_program};
    use super::scan::ModuleContext;
    use super::transfer::{CodeRebinding, UnitPolicy};
    use std::sync::Arc;

    let target = TargetMinor::from_minor(12).unwrap();
    let revisions: Vec<_> = sources
        .iter()
        .map(|(_, text)| Arc::new(ProgramSource::parse(text, target).unwrap()))
        .collect();
    let policy = UnitPolicy {
        callback,
        canonical_imports: true,
        noncanonical_imports: &[],
        callback_member_writes: Default::default(),
        entry_invalid_members: Default::default(),
        normal_none_intrinsics: Default::default(),
        foreign_writes_builtins: false,
        target_minor: 12,
        target_sys_platform: None,
        native_class_preparation: false,
        activation_arguments,
        code_rebinding: CodeRebinding::Closed,
    };
    let modules: Vec<_> = sources
        .iter()
        .zip(&revisions)
        .map(|(&(name, _), source)| ProgramModule {
            name,
            source,
            context: ModuleContext {
                module_name: Some(name),
                is_package: false,
            },
            policy: &policy,
            opaque_activation_sources: None,
        })
        .collect();
    let discovered = discover_program(&modules, roots)?;
    assert_eq!(check_catalog_closure(sources, roots, &discovered), Ok(()));
    Ok(discovered)
}

#[derive(Debug, PartialEq, Eq)]
struct ClosureDifference {
    missing: BTreeSet<ModuleId>,
    unsupported: BTreeSet<ModuleId>,
}

// Derive edges from the emitted scans and the fixture catalog. A catalog
// target without a discovery row still has a node, so DFS can find omissions.
fn check_catalog_closure(
    sources: &[(&str, &str)],
    roots: &[ModuleId],
    discovered: &BTreeMap<ModuleId, ModuleDiscovery>,
) -> Result<(), ClosureDifference> {
    use petgraph::graph::DiGraph;
    use petgraph::visit::Dfs;

    let catalog: BTreeMap<_, _> = sources
        .iter()
        .enumerate()
        .map(|(index, &(name, _))| (name, ModuleId(index)))
        .collect();
    let mut graph = DiGraph::<ModuleId, ()>::new();
    let nodes: Vec<_> = (0..sources.len())
        .map(|index| graph.add_node(ModuleId(index)))
        .collect();
    for (&module_id, module) in discovered {
        let units = std::iter::once(&module.initializer)
            .chain(module.owners.values())
            .chain(module.contextual_calls.values().map(|call| &call.unit));
        for unit in units {
            let imports = &unit.scan().imports;
            assert_eq!(
                unit.admission_count(),
                imports.len(),
                "{module_id:?}, {imports:?}"
            );
            let expected: Vec<_> = imports
                .iter()
                .map(|name| {
                    let admission = match catalog.get(name.as_str()) {
                        Some(&target) => {
                            graph.add_edge(nodes[module_id.0], nodes[target.0], ());
                            SourceAdmission::Admitted(target)
                        }
                        None => SourceAdmission::RequiresResolver,
                    };
                    (name.as_str(), admission)
                })
                .collect();
            assert_eq!(
                unit.candidates().collect::<Vec<_>>(),
                expected,
                "{module_id:?}"
            );
        }
    }
    let mut reachable = BTreeSet::new();
    let mut dfs = Dfs::empty(&graph);
    for &root in roots {
        dfs.move_to(nodes[root.0]);
        while let Some(node) = dfs.next(&graph) {
            reachable.insert(graph[node]);
        }
    }
    let retained: BTreeSet<_> = discovered.keys().copied().collect();
    if reachable == retained {
        return Ok(());
    }
    Err(ClosureDifference {
        missing: reachable.difference(&retained).copied().collect(),
        unsupported: retained.difference(&reachable).copied().collect(),
    })
}

#[test]
fn catalog_closure_oracle_rejects_omitted_targets_and_unsupported_cycles() {
    let sources = [
        ("entry", "import leaf\n"),
        ("leaf", "pass\n"),
        ("cycle_left", "import cycle_right\n"),
        ("cycle_right", "import cycle_left\n"),
    ];
    let [entry, leaf, left, right] = [ModuleId(0), ModuleId(1), ModuleId(2), ModuleId(3)];
    let roots = [entry];
    // Obtain genuine scan rows for both sides of the cycle before removing
    // its root, so the two rows continue to support each other.
    let mut discovered = run_program_fixture(&sources, &[entry, left], &[]).unwrap();
    assert_eq!(
        check_catalog_closure(&sources, &roots, &discovered),
        Err(ClosureDifference {
            missing: BTreeSet::new(),
            unsupported: BTreeSet::from([left, right]),
        })
    );

    assert!(discovered.remove(&left).is_some());
    assert!(discovered.remove(&right).is_some());
    assert!(discovered.remove(&leaf).is_some());
    assert_eq!(
        check_catalog_closure(&sources, &roots, &discovered),
        Err(ClosureDifference {
            missing: BTreeSet::from([leaf]),
            unsupported: BTreeSet::new(),
        })
    );
}

#[test]
fn program_source_closure_follows_import_cycles_without_executing_a_read_function() {
    let sources = [
        (
            "molt_cycle_left",
            "import molt_cycle_right\ndef hold():\n    import molt_cycle_unused\nsaved = hold\n",
        ),
        ("molt_cycle_right", "import molt_cycle_left\n"),
        ("molt_cycle_unused", "pass\n"),
    ];
    let left = ModuleId(0);
    let right = ModuleId(1);
    for roots in [&[left][..], &[left, right, left][..], &[right, left][..]] {
        let reached = run_program_fixture(&sources, roots, &[]).unwrap();
        assert_eq!(reached.keys().copied().collect::<Vec<_>>(), [left, right]);
        assert_eq!(
            reached[&left].initializer.candidates().collect::<Vec<_>>(),
            [("molt_cycle_right", SourceAdmission::Admitted(right))]
        );
        assert_eq!(
            reached[&right].initializer.candidates().collect::<Vec<_>>(),
            [("molt_cycle_left", SourceAdmission::Admitted(left))]
        );
        let scan = reached[&left].initializer.scan();
        let [held] = scan.declarations.as_slice() else {
            panic!("expected the retained function declaration");
        };
        assert!(scan.demands.iter().any(|demand| {
            demand.source == held.owner && demand.phase == crate::facts::result::DemandPhase::Read
        }));
    }
}

#[test]
fn program_source_closure_keeps_unresolved_sites_under_their_module() {
    let sources = [
        ("left", "import absent\n__import__(external)\n"),
        ("right", "import absent\n__import__(external)\n"),
    ];
    let left = ModuleId(0);
    let right = ModuleId(1);
    let reached = run_program_fixture(&sources, &[left, right], &[]).unwrap();
    for id in [left, right] {
        let module = &reached[&id];
        assert_eq!(
            module.initializer.candidates().collect::<Vec<_>>(),
            [("absent", SourceAdmission::RequiresResolver)]
        );
        let [statement, call] = module.initializer.scan().sites.as_slice() else {
            panic!("expected the statement and the dynamic call");
        };
        assert_eq!(
            statement.source,
            reached[&left].initializer.scan().sites[0].source
        );
        assert!(statement.request.is_some());
        assert!(call.request.is_none());
        assert!(call.plan.requires_runtime);
    }
}

#[test]
fn initializer_call_evidence_names_the_reachable_local_definition() {
    let source = "def activate():\n    return 1\nactivate()\n";
    let module = ModuleId(0);
    let reached = run_program_fixture(&[("entry", source)], &[module], &[]).unwrap();
    let [call] = reached[&module].initializer.scan().local_calls.as_slice() else {
        panic!("expected one reachable local call");
    };
    let tree = tree_of(source, 12);
    assert!(matches!(tree.node(call.site), Node::Call { .. }));
    assert!(matches!(
        tree.node(call.definition),
        Node::FunctionDef { name, .. } if name.as_ref() == "activate"
    ));
    assert_eq!(tree.source_key(call.site).line, 3);
    assert_eq!(tree.source_key(call.definition).line, 1);
}

#[test]
fn initializer_call_evidence_excludes_uncertain_or_deferred_bodies() {
    for source in [
        "def activate():\n    pass\nif False:\n    activate()\n",
        "def activate(arg):\n    pass\nactivate()\n",
        "def activate():\n    yield\nactivate()\n",
        "async def activate():\n    pass\nactivate()\n",
        "@wrapper\ndef activate():\n    pass\nactivate()\n",
        "def activate():\n    pass\nactivate = lambda: None\nactivate()\n",
        "def activate():\n    pass\nopaque()\nactivate()\n",
        "if cond:\n    def activate():\n        pass\nelse:\n    def activate():\n        pass\nactivate()\n",
    ] {
        let module = ModuleId(0);
        let reached = run_program_fixture(&[("entry", source)], &[module], &[]).unwrap();
        assert!(
            reached[&module].initializer.scan().local_calls.is_empty(),
            "{source}"
        );
    }
}

#[test]
fn value_producing_boolean_operations_short_circuit_owner_activation() {
    for (expression, live) in [
        ("False or load()", true),
        ("True or load()", false),
        ("True and load()", true),
        ("False and load()", false),
        ("(True and False) or load()", true),
        ("False and (False or load())", false),
    ] {
        let source = format!("def load():\n    import leaf\nresult = {expression}\n");
        let reached = run_program_fixture(
            &[("entry", &source), ("leaf", "pass\n")],
            &[ModuleId(0)],
            &[],
        )
        .unwrap();
        assert_eq!(reached.contains_key(&ModuleId(1)), live, "{expression}");
    }
}

#[test]
fn program_source_closure_scans_the_proven_capture_free_owner() {
    use super::premise::CallbackWritable;
    let sources = [
        (
            "entry",
            "import peer\ndef activate():\n    import leaf\nactivate()\n",
        ),
        ("peer", "def activate():\n    import dormant\n"),
        ("leaf", "pass\n"),
        ("dormant", "pass\n"),
    ];
    let entry = ModuleId(0);
    let peer = ModuleId(1);
    let leaf = ModuleId(2);
    let callback = CallbackWritable::from_premise(Some(&[]), None, Some(&[]));
    let reached = run_program_fixture_with_callback(&sources, &[entry], &[], &callback).unwrap();
    assert_eq!(
        reached.keys().copied().collect::<Vec<_>>(),
        [entry, peer, leaf]
    );
    assert_eq!(
        reached[&entry].initializer.candidates().collect::<Vec<_>>(),
        [("peer", SourceAdmission::Admitted(peer))]
    );
    let [call] = reached[&entry].initializer.scan().local_calls.as_slice() else {
        panic!("expected one exact local call");
    };
    let owners = &reached[&entry].owners;
    assert_eq!(owners.len(), 1);
    assert_eq!(
        owners[&call.definition].candidates().collect::<Vec<_>>(),
        [("leaf", SourceAdmission::Admitted(leaf))]
    );
    assert!(reached[&peer].owners.is_empty());
}

#[test]
fn program_source_closure_retains_imported_call_evidence_without_admitting_its_body() {
    let sources = [
        (
            "entry",
            "from provider import activate\nactivate('third')\n",
        ),
        ("provider", "def activate(name):\n    __import__(name)\n"),
        ("third", "pass\n"),
    ];
    let reached = run_program_fixture(&sources, &[ModuleId(0)], &[]).unwrap();
    assert_eq!(
        reached.keys().copied().collect::<Vec<_>>(),
        [ModuleId(0), ModuleId(1)]
    );
    let entry = &reached[&ModuleId(0)];
    assert_eq!(
        entry.initializer.candidates().collect::<Vec<_>>(),
        [
            ("provider", SourceAdmission::Admitted(ModuleId(1))),
            ("provider.activate", SourceAdmission::RequiresResolver),
        ]
    );
    let [binding] = entry.initializer.scan().bindings.as_slice() else {
        panic!("expected one import binding");
    };
    assert_eq!(binding.member.spelling(), Some("activate"));
    assert!(
        entry
            .initializer
            .scan()
            .calls
            .iter()
            .any(|call| call.callees.contains(&binding.alias))
    );
}

#[test]
fn program_source_closure_refuses_invalid_catalogs_and_roots() {
    use crate::tree::NodeId;

    let entry = ("entry", "pass\n");
    let root = ModuleId(0);
    let missing = ModuleId(1);
    assert_eq!(
        run_program_fixture(&[("", "pass\n")], &[root], &[]).unwrap_err(),
        ProgramInputError::EmptyModuleName(root)
    );
    assert_eq!(
        run_program_fixture(&[entry, entry], &[root], &[]).unwrap_err(),
        ProgramInputError::DuplicateModuleName {
            first: root,
            second: missing
        }
    );
    assert_eq!(
        run_program_fixture(&[entry], &[root, missing], &[]).unwrap_err(),
        ProgramInputError::UnknownRoot(missing)
    );
    assert_eq!(
        run_program_fixture(&[entry], &[root], &[(NodeId(0), "argument".into())]).unwrap_err(),
        ProgramInputError::ContextualModulePolicy(root)
    );
}

#[test]
fn class_visible_deferred_annotations_keep_live_lookup_and_delay_imports() {
    use super::premise::CallbackWritable;
    use super::transfer::{CodeRebinding, UnitPolicy, module_expression_identities};
    use crate::catalog_generated::OTHER_IDENTITY;
    use molt_python_identity::PythonIdentity;
    let code = concat!(
        "class Local:\n",
        "    def f(self, item: dict[str, __import__('late')]): pass\n",
        "class Explicit:\n",
        "    global dict\n",
        "    def g(self, item: dict[str, int]): pass\n",
    );
    let target = TargetMinor::Py314;
    let tree = tree_of(code, target.minor());
    let table = super::table::module_table(&tree, target);
    let callback = CallbackWritable::from_premise(Some(&[]), None, Some(&[]));
    let policy = UnitPolicy {
        callback: &callback,
        canonical_imports: true,
        noncanonical_imports: &[],
        callback_member_writes: Default::default(),
        entry_invalid_members: Default::default(),
        normal_none_intrinsics: Default::default(),
        foreign_writes_builtins: false,
        target_minor: target.minor(),
        target_sys_platform: None,
        native_class_preparation: true,
        activation_arguments: &[],
        code_rebinding: CodeRebinding::Closed,
    };
    let identities: Vec<_> = module_expression_identities(&tree, &table, &policy)
        .into_iter()
        .filter(
            |(node, _)| matches!(tree.node(*node), Node::Name { id, .. } if id.as_ref() == "dict"),
        )
        .map(|(_, identities)| identities)
        .collect();
    assert_eq!(
        identities,
        [
            PythonIdentity::BUILTIN_DICT.mask() | OTHER_IDENTITY,
            PythonIdentity::BUILTIN_DICT.mask()
        ]
    );
    let context = super::scan::ModuleContext {
        module_name: Some("sample"),
        is_package: false,
    };
    let mut evaluation = super::transfer::ModuleEvaluation::new(&tree, &table, &policy);
    let scan = super::scan::scan_unit(
        &tree,
        &table,
        &mut evaluation,
        &context,
        super::scan::ScanUnit::Module,
        None,
    )
    .unwrap();
    assert!(scan.imports.is_empty());
    assert!(!scan.uses_runtime_import_protocol);
    assert!(scan.elements.iter().any(|row| row.source.line == 2));
}

#[test]
fn ordinary_annotations_follow_the_module_execution_policy() {
    use lexical::AnnotationExecution::{Deferred, Eager, Stringized};

    for (minor, prefix, expected) in [
        (13, "", Eager),
        (14, "", Deferred),
        (15, "from __future__ import annotations\n", Stringized),
    ] {
        let tree = tree_of(&format!("{prefix}def f(x: annotation()): pass\n"), minor);
        let function = tree
            .walk(Tree::ROOT)
            .into_iter()
            .find(|&node| matches!(tree.node(node), Node::FunctionDef { .. }))
            .expect("the function definition");
        let [annotation] = lexical::function_annotations(&tree, function)
            .try_into()
            .expect("one annotation");
        let scopes = scopes_of(&tree, minor);
        assert_eq!(scopes.annotation_execution, expected);
        let (immediate, deferred) =
            lexical::evaluation_regions(&tree, function, scopes.annotation_execution);
        assert_eq!(immediate.contains(&annotation), expected == Eager);
        assert_eq!(deferred.contains(&annotation), expected == Deferred);
    }
}

/// A definition that may reach a read, for comparison.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Atom {
    Entry,
    Write(EventRef),
    Delete(EventRef),
    /// A callback may have changed the memory variable.
    Clobbered,
}

fn ssa_atoms(ssa: &Ssa, value: ValueId, out: &mut BTreeSet<Atom>, seen: &mut BTreeSet<ValueId>) {
    if !seen.insert(value) {
        return;
    }
    match ssa.value(value) {
        ValueDef::Entry(_) => {
            out.insert(Atom::Entry);
        }
        ValueDef::Write(at) => {
            out.insert(Atom::Write(*at));
        }
        ValueDef::Delete(at) => {
            out.insert(Atom::Delete(*at));
        }
        ValueDef::Phi { operands, .. } => {
            for &operand in ssa.phi_operands(*operands) {
                ssa_atoms(ssa, operand, out, seen);
            }
        }
        ValueDef::Clobber { prev, memory, .. } => {
            // A callback may rebind only a memory variable; a local's clobber
            // keeps its definitions.
            if *memory {
                out.insert(Atom::Clobbered);
            }
            ssa_atoms(ssa, *prev, out, seen);
        }
        ValueDef::Unreachable => {}
    }
}

type State = HashMap<Var, BTreeSet<Atom>>;

/// Reaching definitions by iterative dataflow: the independent oracle.
fn reaching(cfg: &Cfg) -> HashMap<EventRef, BTreeSet<Atom>> {
    let mut vars: std::collections::HashSet<Var> = std::collections::HashSet::new();
    for block in &cfg.blocks {
        for event in &block.events {
            if let Event::Read { var, .. } | Event::Write { var, .. } | Event::Delete { var, .. } =
                event
            {
                vars.insert(*var);
            }
        }
    }
    let mut entry_states: Vec<Option<State>> = vec![None; cfg.blocks.len()];
    entry_states[cfg.entry.index()] = Some(
        vars.iter()
            .map(|var| (*var, BTreeSet::from([Atom::Entry])))
            .collect(),
    );
    let mut reads = HashMap::new();
    let mut work = vec![cfg.entry];
    while let Some(block) = work.pop() {
        let Some(start) = entry_states[block.index()].clone() else {
            continue;
        };
        let mut state = start.clone();
        let mut raising_effect = false;
        for (index, event) in cfg.blocks[block.index()].events.iter().enumerate() {
            let at = EventRef {
                block,
                index: index as u32,
            };
            match event {
                Event::Read { var, .. } => {
                    reads.insert(at, state[var].clone());
                }
                Event::Write { var, .. } => {
                    state.insert(*var, BTreeSet::from([Atom::Write(at)]));
                }
                Event::Delete { var, .. } => {
                    state.insert(*var, BTreeSet::from([Atom::Delete(at)]));
                }
                Event::Effect { .. } => {
                    raising_effect = true;
                    for (var, atoms) in state.iter_mut() {
                        if var.is_memory() {
                            atoms.insert(Atom::Clobbered);
                        }
                    }
                }
                Event::Define { .. } => {}
            }
        }
        let mut flow = |target: BlockId, incoming: &State, work: &mut Vec<BlockId>| {
            let slot = &mut entry_states[target.index()];
            let changed = match slot {
                None => {
                    *slot = Some(incoming.clone());
                    true
                }
                Some(existing) => {
                    let mut changed = false;
                    for (var, atoms) in incoming {
                        let entry = existing.entry(*var).or_default();
                        for atom in atoms {
                            changed |= entry.insert(atom.clone());
                        }
                    }
                    changed
                }
            };
            if changed {
                work.push(target);
            }
        };
        for target in cfg.successors(block) {
            flow(target, &state, &mut work);
        }
        if let Some(handler) = cfg.blocks[block.index()].exception {
            flow(
                handler,
                if raising_effect { &state } else { &start },
                &mut work,
            );
        }
    }
    reads
}

/// Reconstruct the captured binding index from graph events and SSA values.
fn assert_captured_bindings(graph: &Cfg, form: &Ssa, label: &str, scope: usize) {
    let events = || graph.blocks.iter().flat_map(|block| &block.events);
    let definitions: HashSet<_> = events()
        .filter_map(|event| match event {
            Event::Define { node } => Some(*node),
            _ => None,
        })
        .collect();
    let captured: HashSet<_> = events()
        .filter_map(|event| match event {
            Event::Read { var, node } if definitions.contains(node) => Some(*var),
            _ => None,
        })
        .collect();
    let mut values = HashMap::new();
    for (index, &def) in form.values.iter().enumerate() {
        if let ValueDef::Write(at) | ValueDef::Delete(at) = def {
            assert!(
                values.insert(at, ValueId(index as u32)).is_none(),
                "{label}: scope {scope}, duplicate binding value at {at:?}"
            );
        }
    }
    let mut expected = HashMap::<Var, Vec<ValueId>>::new();
    for (block, body) in graph.blocks.iter().enumerate() {
        for (index, event) in body.events.iter().enumerate() {
            let var = match event {
                Event::Read { var, .. } | Event::Write { var, .. } | Event::Delete { var, .. } => {
                    *var
                }
                _ => continue,
            };
            let bindings = expected.entry(var).or_default();
            if !captured.contains(&var) {
                continue;
            }
            let at = EventRef {
                block: BlockId(block as u32),
                index: index as u32,
            };
            let def = match event {
                Event::Write { .. } => ValueDef::Write(at),
                Event::Delete { .. } => ValueDef::Delete(at),
                _ => continue,
            };
            let value = values[&at];
            assert_eq!(*form.value(value), def, "{label}: scope {scope}, {at:?}");
            bindings.push(value);
        }
    }
    for (var, bindings) in expected {
        assert_eq!(
            form.captured_bindings(var),
            bindings.as_slice(),
            "{label}: scope {scope}, captured bindings of {var:?}"
        );
    }
}

/// Every read's SSA atoms equal its reaching definitions.
fn assert_ssa_matches_dataflow(source: &str, minor: u8, label: &str) -> usize {
    let tree = tree_of(source, minor);
    let scopes = scopes_of(&tree, minor);
    let mut checked = 0;
    for index in 0..scopes.scopes.len() {
        let mut names = Names::default();
        let graph = cfg::build(&tree, &scopes, ScopeId(index as u32), &mut names);
        let form = ssa::build(&tree, &graph);
        ssa::assert_program_order(&graph, &form);
        assert_captured_bindings(&graph, &form, label, index);
        let oracle = reaching(&graph);
        for (at, value) in &form.reads {
            let mut atoms = BTreeSet::new();
            ssa_atoms(&form, *value, &mut atoms, &mut BTreeSet::new());
            let expected = oracle.get(at).cloned().unwrap_or_default();
            assert_eq!(
                atoms,
                expected,
                "{label}: scope {index}, read {at:?} ({:?})",
                graph.blocks[at.block.index()].events[at.index as usize]
            );
            checked += 1;
        }
    }
    checked
}

/// The definitions that reach each read of `name` in the module scope (or
/// the first scope whose node is a function named `function`), as source
/// lines, with `entry`, `del` and `callback` markers.
fn reaching_lines(source: &str, scope_name: Option<&str>, name: &str) -> Vec<Vec<String>> {
    let tree = tree_of(source, 12);
    let scopes = scopes_of(&tree, 12);
    let scope = match scope_name {
        None => ScopeId::MODULE,
        Some(wanted) => (0..scopes.scopes.len())
            .map(|index| ScopeId(index as u32))
            .find(|&id| {
                matches!(tree.node(scopes.scope(id).node),
                    Node::FunctionDef { name, .. } | Node::ClassDef { name, .. } if &**name == wanted)
            })
            .expect("the named scope"),
    };
    let mut names = Names::default();
    let graph = cfg::build(&tree, &scopes, scope, &mut names);
    let form = ssa::build(&tree, &graph);
    let wanted = names.intern(name.into());
    let mut out = Vec::new();
    let mut ordered: Vec<(crate::tree::SourceKey, &EventRef, &ValueId)> = form
        .reads
        .iter()
        .filter_map(
            |(at, value)| match &graph.blocks[at.block.index()].events[at.index as usize] {
                Event::Read { var, node } if var.name == wanted => {
                    Some((tree.source_key(*node), at, value))
                }
                _ => None,
            },
        )
        .collect();
    ordered.sort_by_key(|(key, _, _)| (key.line, key.col));
    for (_, _, value) in ordered {
        let mut atoms = BTreeSet::new();
        ssa_atoms(&form, *value, &mut atoms, &mut BTreeSet::new());
        let mut lines: Vec<String> = atoms
            .into_iter()
            .map(|atom| match atom {
                Atom::Entry => "entry".to_owned(),
                Atom::Clobbered => "callback".to_owned(),
                Atom::Write(at) => {
                    let Event::Write { node, .. } =
                        &graph.blocks[at.block.index()].events[at.index as usize]
                    else {
                        unreachable!()
                    };
                    format!("{}", tree.line(*node))
                }
                Atom::Delete(at) => {
                    let Event::Delete { node, .. } =
                        &graph.blocks[at.block.index()].events[at.index as usize]
                    else {
                        unreachable!()
                    };
                    format!("del{}", tree.line(*node))
                }
            })
            .collect();
        lines.sort();
        out.push(lines);
    }
    out
}

fn lines(items: &[&[&str]]) -> Vec<Vec<String>> {
    items
        .iter()
        .map(|row| row.iter().map(|item| (*item).to_owned()).collect())
        .collect()
}

#[test]
fn a_failed_import_falls_back_to_the_handler_binding() {
    // `x` after the statement is the module or the handler's None; the
    // import's own binding cannot reach the handler. The `print` call is an
    // effect point, so the second read may see a callback's write.
    let source = "\
try:
    import x
except ImportError:
    x = None
print(x)
print(x)
";
    assert_eq!(
        reaching_lines(source, None, "x"),
        lines(&[&["2", "4"], &["2", "4", "callback"]])
    );
}

#[test]
fn a_local_is_not_clobbered_and_a_loop_joins_its_back_edge() {
    let source = "\
def f(items):
    total = 0
    for item in items:
        if item:
            break
        total = total + item
    else:
        total = -1
    return total
";
    // In the loop body `total` is the initial 0 or the previous iteration's
    // sum; after the loop: break (0 or sum), or the else branch (-1).
    assert_eq!(
        reaching_lines(source, Some("f"), "total"),
        lines(&[&["2", "6"], &["2", "6", "8"]])
    );
}

#[test]
fn a_comprehension_target_is_isolated_and_a_walrus_escapes() {
    let source = "\
x = 1
y = [x for x in range(3)]
z = [(w := x) for x in range(2)]
print(x, w)
";
    // The comprehensions' own `x` reads see only their targets; the module's
    // `x` is line 1's, which the `range` calls (effect points) may have let
    // a callback replace. `w` is bound by the walrus in the module scope, or
    // still holds its entry binding if the loop ran zero times.
    assert_eq!(
        reaching_lines(source, None, "x"),
        lines(&[&["2"], &["3"], &["1", "callback"]])
    );
    assert_eq!(
        reaching_lines(source, None, "w"),
        lines(&[&["3", "callback", "entry"]])
    );
}

#[test]
fn an_inline_target_and_its_lambda_capture_share_the_same_cell() {
    use crate::tree::Ctx;

    let tree = tree_of(
        "def f(items):\n    return [lambda: item for item in items]\n",
        12,
    );
    let Node::Module { body } = tree.node(Tree::ROOT) else {
        panic!("expected a module");
    };
    let function = body[0];
    let comprehension = tree
        .walk(function)
        .into_iter()
        .find(|&node| matches!(tree.node(node), Node::ListComp { .. }))
        .expect("list comprehension");
    let Node::ListComp { elt: closure, .. } = tree.node(comprehension) else {
        unreachable!("the node is a list comprehension");
    };
    let table = super::table::module_table(&tree, TargetMinor::from_minor(12).unwrap());
    let function = table.scopes.scope_of(function).expect("function scope");
    let comprehension = table
        .scopes
        .scope_of(comprehension)
        .expect("comprehension scope");
    let events = || {
        table.graphs[function.index()]
            .cfg()
            .blocks
            .iter()
            .flat_map(|block| &block.events)
    };
    let target = events()
        .find_map(|event| match event {
            Event::Write { var, node, .. }
                if matches!(tree.node(*node), Node::Name { id, ctx: Ctx::Store } if &**id == "item") =>
            {
                Some(*var)
            }
            _ => None,
        })
        .expect("inline iteration target");
    assert_eq!(target.storage, Storage::Cell(comprehension));
    assert!(events().any(|event| {
        matches!(event, Event::Read { var, node } if node == closure && *var == target)
    }));
}

#[test]
fn storage_follows_global_nonlocal_and_capture() {
    let source = "\
counter = 0
def outer():
    seen = []
    def inner():
        nonlocal seen
        global counter
        counter += 1
        seen = seen + [counter]
    plain = 1
    copied = [plain for item in range(2)]
    return inner, plain
";
    let tree = tree_of(source, 12);
    let scopes = scopes_of(&tree, 12);
    let outer = (0..scopes.scopes.len())
        .map(|index| ScopeId(index as u32))
        .find(|&id| matches!(tree.node(scopes.scope(id).node), Node::FunctionDef { name, .. } if &**name == "outer"))
        .unwrap();
    let inner = (0..scopes.scopes.len())
        .map(|index| ScopeId(index as u32))
        .find(|&id| matches!(tree.node(scopes.scope(id).node), Node::FunctionDef { name, .. } if &**name == "inner"))
        .unwrap();
    assert_eq!(scopes.storage(outer, "seen"), Storage::Cell(outer));
    assert_eq!(scopes.storage(outer, "plain"), Storage::Fast);
    assert_eq!(scopes.storage(inner, "seen"), Storage::Cell(outer));
    assert_eq!(scopes.storage(inner, "counter"), Storage::Global);
    assert_eq!(scopes.storage(inner, "len"), Storage::Global);
    assert_eq!(scopes.storage(ScopeId::MODULE, "counter"), Storage::Global);
}

#[test]
fn inline_comprehensions_only_use_cells_for_real_captures() {
    for (expression, captures) in [
        ("[value for _ in ()]", false),
        ("{value for _ in ()}", false),
        ("{value: 1 for _ in ()}", false),
        ("[lambda: value for _ in ()]", true),
        ("(value for _ in ())", true),
    ] {
        let tree = tree_of(&format!("def f(value):\n    return {expression}\n"), 12);
        let Node::Module { body } = tree.node(Tree::ROOT) else {
            panic!("expected a module");
        };
        let scopes = scopes_of(&tree, 12);
        let function = scopes.scope_of(body[0]).expect("function scope");
        let expected = if captures {
            Storage::Cell(function)
        } else {
            Storage::Fast
        };
        assert_eq!(scopes.storage(function, "value"), expected, "{expression}");
    }
}

#[test]
fn a_class_body_reads_its_namespace_then_the_globals() {
    let source = "\
x = 1
def f():
    y = 2
    class C:
        z = y
        y = 3
        w = y
    return C
";
    let tree = tree_of(source, 12);
    let scopes = scopes_of(&tree, 12);
    let class = (0..scopes.scopes.len())
        .map(|index| ScopeId(index as u32))
        .find(|&id| matches!(tree.node(scopes.scope(id).node), Node::ClassDef { .. }))
        .unwrap();
    // `y` is bound in the class body, so both reads go to the class
    // namespace; the first finds it unbound (entry) and falls back.
    assert_eq!(scopes.storage(class, "y"), Storage::ClassNamespace);
    assert_eq!(
        reaching_lines(source, Some("C"), "y"),
        lines(&[&["entry"], &["6"]])
    );
}

#[test]
fn finally_runs_on_return_and_on_raise() {
    let source = "\
def f(g):
    state = 1
    try:
        state = 2
        return g()
    finally:
        print(state)
";
    // The finally body sees `state` from the normal path (2) or from an
    // exception raised before the write (1) or by `g()` (2).
    assert_eq!(
        reaching_lines(source, Some("f"), "state"),
        lines(&[&["2", "4"]])
    );
}

#[test]
fn a_callback_can_rebind_a_global_before_raising() {
    let source = "target = 'early'\ntry:\n    opaque()\nexcept:\n    observed = target\n";
    assert_eq!(
        reaching_lines(source, None, "target"),
        lines(&[&["1", "callback"]])
    );
}

#[test]
fn an_except_as_name_is_deleted_after_its_handler() {
    let source = "\
def f(g):
    try:
        g()
    except Exception as error:
        pass
    return error
";
    // After the statement `error` is unbound: never bound on the normal
    // path, deleted at the handler's end.
    assert_eq!(
        reaching_lines(source, Some("f"), "error"),
        lines(&[&["del4", "entry"]])
    );
}

#[test]
fn a_with_body_exception_may_be_swallowed() {
    let source = "\
def f(manager, g):
    value = 1
    with manager:
        value = g()
    return value
";
    // `__exit__` may swallow an exception raised by `g()` before the write.
    assert_eq!(
        reaching_lines(source, Some("f"), "value"),
        lines(&[&["2", "4"]])
    );
}

#[test]
fn ssa_agrees_with_reaching_definitions_on_constructs() {
    let sources = [
        "a = 1\nwhile a:\n    if a > 2:\n        continue\n    a = a + 1\nelse:\n    a = 0\nprint(a)\n",
        "def f(x):\n    try:\n        y = x()\n    except (KeyError, ValueError) as e:\n        y = e\n    else:\n        y = y + 1\n    finally:\n        z = y\n    return z\n",
        "def f(m):\n    match m:\n        case [a, *rest] if a:\n            r = rest\n        case {'k': v, **kw}:\n            r = kw\n        case C(x=q):\n            r = q\n        case _:\n            r = None\n    return r\n",
        "def g():\n    for i in range(3):\n        try:\n            if i:\n                break\n        finally:\n            j = i\n    return j\n",
        "x = [y for y in range(3) if y] or {k: v for k, v in []}\nwith open(x) as f, open(f) as g:\n    del f\nprint(x)\n",
        "async def f(a):\n    async with a as b:\n        await b\n    async for c in b:\n        yield c\n    return (lambda q=c: q)\n",
        "class C(B, metaclass=M):\n    x: int = 1\n    y: str\n    def m(self):\n        return x\n",
        "x = 1\ndef f():\n    return x, missing\ndef g():\n    return x\ndel x\nx = 2\ny = 3\n",
    ];
    for (index, source) in sources.iter().enumerate() {
        assert!(assert_ssa_matches_dataflow(source, 12, &format!("construct {index}")) > 0);
    }
}

#[test]
fn ssa_agrees_with_reaching_definitions_on_the_standard_library() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../src/molt/stdlib");
    let mut files = 0;
    let mut reads = 0;
    let mut stack = vec![root];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|ext| ext == "py") {
                let Ok(source) = std::fs::read_to_string(&path) else {
                    continue;
                };
                let target = TargetMinor::from_minor(12).expect("3.12");
                if parse_module(&source, target).is_err() {
                    continue;
                }
                reads += assert_ssa_matches_dataflow(&source, 12, &path.display().to_string());
                files += 1;
            }
        }
    }
    assert!(files > 100, "the corpus holds the stdlib sources ({files})");
    assert!(reads > 10_000, "the corpus exercises many reads ({reads})");
}

/// Cost of part 1 over a corpus: `MOLT_TABLE_CORPUS=<dir> cargo test
/// --release -p molt-discovery --lib table_cost -- --ignored --nocapture`.
#[test]
#[ignore = "a measurement, run by hand"]
fn table_cost() {
    let root = PathBuf::from(std::env::var("MOLT_TABLE_CORPUS").expect("MOLT_TABLE_CORPUS"));
    let mut sources = Vec::new();
    let mut stack = vec![root];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).expect("a directory").flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|ext| ext == "py")
                && let Ok(source) = std::fs::read_to_string(&path)
            {
                sources.push(source);
            }
        }
    }
    let target = TargetMinor::from_minor(12).expect("3.12");
    let lines: usize = sources.iter().map(|source| source.lines().count()).sum();
    let started = std::time::Instant::now();
    let mut trees = Vec::new();
    for source in &sources {
        if let Ok(parsed) = parse_module(source, target) {
            let mut tree = lower::lower_module(parsed.parsed.syntax(), source, parsed.target);
            canonical::canonicalize(&mut tree);
            trees.push(tree);
        }
    }
    let parsed = started.elapsed();
    let started = std::time::Instant::now();
    let mut blocks = 0;
    let mut values = 0;
    for tree in &trees {
        let table = super::table::module_table(tree, target);
        for graph in &table.graphs {
            blocks += graph.cfg().blocks.len();
            values += graph.ssa().values.len();
        }
    }
    let tabled = started.elapsed();
    eprintln!(
        "files {} lines {lines}: parse+lower+canonical {parsed:?}, tables {tabled:?} \
         ({:.2} us/line), blocks {blocks}, values {values}",
        trees.len(),
        tabled.as_secs_f64() * 1e6 / lines as f64
    );
}

/// The recorded-premise adapter (R3) against Python's own rule: for every
/// module analysis `tools/record_discovery_vectors.py` recorded under a
/// closed premise, [`super::premise::CallbackWritable`] admits exactly the
/// names Python lets a callback rebind. The tracked corpus is the
/// five-import program; `MOLT_DISCOVERY_VECTORS=<dir>` adds a recorded
/// corpus outside tracked source (SQLGlot).
#[test]
fn the_adapter_admits_the_names_python_lets_a_callback_rebind() {
    use super::cfg::NameId;
    use super::premise::CallbackWritable;
    let mut files = vec![
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/molt_discovery/callback_writable.jsonl"),
    ];
    if let Ok(extra) = std::env::var("MOLT_DISCOVERY_VECTORS") {
        files.push(PathBuf::from(extra).join("callback_writable.jsonl"));
    }
    let mut checked = 0;
    for file in files {
        let text = std::fs::read_to_string(&file).expect("the recorded vectors");
        for line in text.lines() {
            let record: serde_json::Value = serde_json::from_str(line).expect("a JSON line");
            let mut names = Names::default();
            let list = |key: &str, names: &mut Names| -> Option<Vec<NameId>> {
                record[key].as_array().map(|items| {
                    items
                        .iter()
                        .map(|item| names.intern(item.as_str().expect("a name").into()))
                        .collect()
                })
            };
            let foreign = list("foreign_writes", &mut names);
            let universe = list("foreign_universe", &mut names);
            let own = list("own_names", &mut names);
            let writable = list("writable", &mut names);
            let outside = names.intern("__molt_probe_outside__".into());
            let adapter = CallbackWritable::from_premise(
                foreign.as_deref(),
                universe.as_deref(),
                own.as_deref(),
            );
            // Python: `names is None or name in names or not known(name)`.
            let python = |name: NameId| -> bool {
                writable
                    .as_ref()
                    .is_none_or(|writable| writable.contains(&name))
                    || universe
                        .as_ref()
                        .is_some_and(|universe| !universe.contains(&name))
            };
            let mut probes: Vec<NameId> = [&foreign, &universe, &own, &writable]
                .into_iter()
                .flatten()
                .flatten()
                .copied()
                .collect();
            probes.push(outside);
            for name in probes {
                assert_eq!(
                    adapter.admits(name),
                    python(name),
                    "{}: {:?}",
                    record["source_digest"],
                    names.get(name)
                );
            }
            checked += 1;
        }
    }
    assert!(checked > 0, "the corpus holds recorded analyses");
}

/// The layer oracle for the unit transfer: module-body global name reads
/// against the Python producer's recorded binding facts
/// (`MOLT_BINDING_VECTORS=<dir with bindings.jsonl and sources/>`). Reports
/// agreement per fact field; the ratchet keeps it from falling.
#[test]
#[ignore = "reads a recorded corpus outside tracked source"]
fn module_name_facts_against_recorded_bindings() {
    use super::premise::CallbackWritable;
    use super::transfer::{UnitPolicy, module_name_facts};
    let Ok(dir) = std::env::var("MOLT_BINDING_VECTORS") else {
        return;
    };
    let dir = PathBuf::from(dir);
    let text = std::fs::read_to_string(dir.join("bindings.jsonl")).expect("bindings.jsonl");
    let (mut total, mut identities, mut invalidated, mut bound, mut all) = (0, 0, 0, 0, 0);
    let mut shown = 0;
    let mut causes: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    let mut by_kind: std::collections::BTreeMap<&str, (usize, usize)> =
        std::collections::BTreeMap::new();
    let mut kind_samples: std::collections::BTreeMap<&str, usize> =
        std::collections::BTreeMap::new();
    for line in text.lines() {
        let record: serde_json::Value = serde_json::from_str(line).expect("a JSON line");
        let policy = &record["policy"];
        if policy["deferred_binding_path"] != serde_json::json!({"$set": []})
            || policy["activation_argument_values"]
                .as_array()
                .is_some_and(|values| !values.is_empty())
        {
            continue;
        }
        let sha = record["source_sha256"].as_str().expect("a digest");
        let Ok(source) = std::fs::read_to_string(dir.join("sources").join(format!("{sha}.py")))
        else {
            continue;
        };
        let minor = policy["target_python"][1].as_u64().expect("a minor") as u8;
        let tree = tree_of(&source, minor);
        let target = TargetMinor::from_minor(minor).expect("a supported minor");
        let mut table = super::table::module_table(&tree, target);
        let names = &mut table.names;
        let list = |value: &serde_json::Value, names: &mut Names| -> Option<Vec<cfg::NameId>> {
            value.as_array().map(|items| {
                items
                    .iter()
                    .map(|item| names.intern(item.as_str().expect("a name").into()))
                    .collect()
            })
        };
        let foreign = list(&policy["foreign_namespace_writes"], names);
        let universe = list(&policy["foreign_namespace_universe"]["$set"], names)
            .or_else(|| list(&policy["foreign_namespace_universe"], names));
        let own = list(&policy["own_namespace_writes"]["names"]["$set"], names)
            .or_else(|| list(&policy["own_namespace_writes"]["names"], names));
        let callback =
            CallbackWritable::from_premise(foreign.as_deref(), universe.as_deref(), own.as_deref());
        let noncanonical: Vec<String> = policy["noncanonical_imports"]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        let unit = UnitPolicy {
            callback: &callback,
            canonical_imports: policy["standard_imports_are_canonical"]
                .as_bool()
                .unwrap_or(true),
            noncanonical_imports: &noncanonical,
            callback_member_writes: mask_of(&policy["callback_member_writes"]),
            entry_invalid_members: mask_of(&policy["entry_invalid_members"]),
            normal_none_intrinsics: policy
                .get("normal_none_intrinsics")
                .map(mask_of)
                .unwrap_or_default(),
            foreign_writes_builtins: policy["foreign_namespace_writes"]
                .as_array()
                .is_some_and(|names| names.iter().any(|name| name == "__builtins__")),
            target_minor: minor,
            target_sys_platform: policy["target_sys_platform"].as_str(),
            native_class_preparation: policy["class_preparation"]
                == "PythonClassPreparation.MOLT_NATIVE",
            activation_arguments: &[],
            code_rebinding: super::transfer::CodeRebinding::Closed,
        };
        let facts = module_name_facts(&tree, &table, &unit);
        let all_rows: HashMap<(u32, u32, u32, u32, &str), &serde_json::Value> =
            record["expressions"]
                .as_array()
                .expect("expressions")
                .iter()
                .map(|row| {
                    let key = &row[0];
                    let at = |index: usize| key[index].as_u64().expect("a position") as u32;
                    (
                        (at(0), at(1), at(2), at(3), key[4].as_str().expect("a kind")),
                        row,
                    )
                })
                .collect();
        for (node, identities) in
            super::transfer::module_expression_identities(&tree, &table, &unit)
        {
            let key = tree.source_key(node);
            let Some(row) = all_rows.get(&(
                key.line,
                key.col,
                key.end_line,
                key.end_col,
                key.kind.as_str(),
            )) else {
                continue;
            };
            let agree = mask_of::<4>(&row[1]) == identities;
            let entry = by_kind.entry(key.kind.as_str()).or_insert((0usize, 0usize));
            entry.0 += usize::from(agree);
            entry.1 += 1;
            if !agree && key.kind == crate::SourceKind::Call {
                let text = source
                    .lines()
                    .nth(key.line as usize - 1)
                    .and_then(|line| line.get(key.col as usize..))
                    .unwrap_or("?");
                let callee = text.split('(').next().unwrap_or("?").trim();
                eprintln!(
                    "callmiss {callee} | rust {:?} | python {}",
                    identities, row[1]
                );
            }
            if !agree && key.kind == crate::SourceKind::Name {
                let text = source
                    .lines()
                    .nth(key.line as usize - 1)
                    .and_then(|line| line.get(key.col as usize..key.end_col as usize))
                    .unwrap_or("?");
                eprintln!(
                    "namemiss {text} | rust {:?} | python {}",
                    identities, row[1]
                );
            }
            if !agree && kind_samples.entry(key.kind.as_str()).or_insert(0usize) < &mut 2 {
                *kind_samples.get_mut(key.kind.as_str()).expect("present") += 1;
                let text = source
                    .lines()
                    .nth(key.line as usize - 1)
                    .unwrap_or("?")
                    .trim();
                eprintln!(
                    "expr [{}] {sha:.12} {}:{} `{text}` rust {:?} / python {}",
                    key.kind.as_str(),
                    key.line,
                    key.col,
                    identities,
                    row[1]
                );
            }
        }
        let recorded: HashMap<(u32, u32, u32, u32), &serde_json::Value> = record["expressions"]
            .as_array()
            .expect("expressions")
            .iter()
            .filter(|row| row[0][4] == "Name")
            .map(|row| {
                let key = &row[0];
                let at = |index: usize| key[index].as_u64().expect("a position") as u32;
                ((at(0), at(1), at(2), at(3)), row)
            })
            .collect();
        for fact in facts {
            let key = tree.source_key(fact.node);
            let Some(row) = recorded.get(&(key.line, key.col, key.end_line, key.end_col)) else {
                continue;
            };
            total += 1;
            let expected_identities = crate::closed_world::tests::mask_of(&row[1]);
            let identities_ok = expected_identities == fact.identities;
            let invalidated_ok = row[3].as_bool() == Some(fact.invalidated);
            let bound_ok = row[4].as_bool() == Some(fact.bound);
            identities += usize::from(identities_ok);
            invalidated += usize::from(invalidated_ok);
            bound += usize::from(bound_ok);
            all += usize::from(identities_ok && invalidated_ok && bound_ok);
            if !(identities_ok && invalidated_ok && bound_ok) {
                let field = match (identities_ok, invalidated_ok, bound_ok) {
                    (false, true, true) => "identities",
                    (true, false, true) => "invalidated",
                    (true, true, false) => "bound",
                    _ => "several",
                };
                let cause = reaching_source_kinds(&table, &tree, fact.node);
                let label = format!("{field}: {cause}");
                let count = causes.entry(label.clone()).or_insert(0usize);
                *count += 1;
                if *count <= 2 {
                    let text = source
                        .lines()
                        .nth(key.line as usize - 1)
                        .unwrap_or("?")
                        .trim();
                    eprintln!(
                        "sample [{label}] {sha:.12} {}:{} `{text}` rust {:?} {} {} / python {} callback_all={}",
                        key.line,
                        key.col,
                        fact.identities,
                        fact.invalidated,
                        fact.bound,
                        serde_json::json!([row[1], row[3], row[4]]),
                        callback.is_unrestricted()
                    );
                }
            }
            if !(identities_ok && invalidated_ok && bound_ok) && shown < 0 {
                shown += 1;
                let text = source
                    .lines()
                    .nth(key.line as usize - 1)
                    .and_then(|line| line.get(key.col as usize..key.end_col as usize))
                    .unwrap_or("?");
                eprintln!(
                    "mismatch {sha:.12} {}:{} {text} rust ids={:?} inval={} bound={} / python {}",
                    key.line,
                    key.col,
                    fact.identities,
                    fact.invalidated,
                    fact.bound,
                    serde_json::json!([row[1], row[3], row[4]])
                );
            }
        }
    }
    eprintln!(
        "module name facts: {all}/{total} agree (identities {identities}, invalidated {invalidated}, bound {bound})"
    );
    let (agree, total): (usize, usize) = by_kind
        .values()
        .fold((0, 0), |(a, t), (x, y)| (a + x, t + y));
    eprintln!("module expression identities: {agree}/{total} agree");
    for (kind, (agree, total)) in &by_kind {
        if agree != total {
            eprintln!("  {kind:14} {agree}/{total}");
        }
    }
    let mut ranked: Vec<_> = causes.into_iter().collect();
    ranked.sort_by_key(|entry| std::cmp::Reverse(entry.1));
    for (cause, count) in ranked {
        eprintln!("  {count:5}  {cause}");
    }
}

/// The kinds of the writes that reach a module-scope read, e.g.
/// `Value(Call)+Entry`, for classifying disagreements.
fn reaching_source_kinds(
    table: &super::table::ModuleTable,
    tree: &Tree,
    node: crate::tree::NodeId,
) -> String {
    use super::cfg::WriteSource;
    let graph = &table.graphs[ScopeId::MODULE.index()];
    let Some(value) = graph.ssa().reads.iter().find_map(|(at, value)| {
        match &graph.cfg().blocks[at.block.index()].events[at.index as usize] {
            Event::Read { node: read, .. } if *read == node => Some(*value),
            _ => None,
        }
    }) else {
        return "no-read".into();
    };
    let mut kinds = BTreeSet::new();
    let mut stack = vec![value];
    let mut seen = BTreeSet::new();
    while let Some(value) = stack.pop() {
        if !seen.insert(value) {
            continue;
        }
        match graph.ssa().value(value) {
            ValueDef::Entry(_) => {
                kinds.insert("Entry".to_owned());
            }
            ValueDef::Delete(_) => {
                kinds.insert("Delete".to_owned());
            }
            ValueDef::Unreachable => {}
            ValueDef::Phi { operands, .. } => {
                stack.extend(graph.ssa().phi_operands(*operands).iter().copied());
            }
            ValueDef::Clobber { prev, .. } => stack.push(*prev),
            ValueDef::Write(at) => {
                let Event::Write { source, .. } =
                    &graph.cfg().blocks[at.block.index()].events[at.index as usize]
                else {
                    continue;
                };
                let kind = match source {
                    WriteSource::Value(expr) => format!("Value({})", tree.node(*expr).kind()),
                    WriteSource::Element(_) => "Element".into(),
                    WriteSource::Iteration(_) => "Iteration".into(),
                    WriteSource::ContextEnter(_) => "ContextEnter".into(),
                    WriteSource::Parameter(_) => "Parameter".into(),
                    WriteSource::Definition(def) => {
                        format!("Definition({})", tree.node(*def).kind())
                    }
                    WriteSource::Import(_) => "Import".into(),
                    WriteSource::ImportFrom(_) => "ImportFrom".into(),
                    WriteSource::Exception(_) => "Exception".into(),
                    WriteSource::Augmented(_) => "Augmented".into(),
                    WriteSource::Pattern(_) => "Pattern".into(),
                    WriteSource::TypeAlias(_) => "TypeAlias".into(),
                    WriteSource::NamespaceItem(_) => "NamespaceItem".into(),
                    WriteSource::Receiver(_) => "Receiver".into(),
                };
                kinds.insert(kind);
            }
        }
    }
    kinds.into_iter().collect::<Vec<_>>().join("+")
}

/// A Python identity mask (an arbitrary-precision JSON integer) as bits.
pub(super) fn mask_of<const N: usize>(value: &serde_json::Value) -> molt_python_identity::Bits<N> {
    let text = match value {
        serde_json::Value::String(text) if !text.starts_with("0x") => {
            // A decimal integer too wide for a JSON number.
            let mut words = [0u64; N];
            for digit in text.bytes() {
                let mut carry = u128::from(digit - b'0');
                for word in &mut words {
                    let wide = u128::from(*word) * 10 + carry;
                    *word = wide as u64;
                    carry = wide >> 64;
                }
            }
            return molt_python_identity::Bits(words);
        }
        serde_json::Value::String(text) => text.clone(),
        serde_json::Value::Object(map) => map["$int"].as_str().expect("a hex int").to_owned(),
        other => format!("{:#x}", other.as_u64().expect("an exact integer")),
    };
    let hex = text.trim_start_matches("0x");
    let mut words = [0u64; N];
    for (index, chunk) in hex.as_bytes().rchunks(16).enumerate() {
        words[index] = u64::from_str_radix(std::str::from_utf8(chunk).expect("ascii"), 16)
            .expect("hex digits");
    }
    molt_python_identity::Bits(words)
}

/// The callback premise and non-canonical imports of a compacted fixture
/// policy (`record_discovery_vectors._policy_inputs`).
fn compact_premise(
    policy: &serde_json::Value,
    table: &mut super::table::ModuleTable,
) -> (super::premise::CallbackWritable, Vec<String>) {
    let names = &mut table.names;
    let list = |value: &serde_json::Value, names: &mut Names| -> Option<Vec<cfg::NameId>> {
        value.as_array().map(|items| {
            items
                .iter()
                .map(|item| names.intern(item.as_str().expect("a name").into()))
                .collect()
        })
    };
    let foreign = list(&policy["foreign_namespace_writes"], names);
    let universe = list(&policy["foreign_namespace_universe"], names);
    let own = list(&policy["own_names"], names);
    let callback = super::premise::CallbackWritable::from_premise(
        foreign.as_deref(),
        universe.as_deref(),
        own.as_deref(),
    );
    let noncanonical = policy["noncanonical_imports"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    (callback, noncanonical)
}

/// The unit policy of a compacted fixture policy.
fn compact_unit<'p>(
    policy: &'p serde_json::Value,
    callback: &'p super::premise::CallbackWritable,
    noncanonical: &'p [String],
) -> super::transfer::UnitPolicy<'p> {
    super::transfer::UnitPolicy {
        callback,
        canonical_imports: policy["standard_imports_are_canonical"]
            .as_bool()
            .unwrap_or(true),
        noncanonical_imports: noncanonical,
        callback_member_writes: mask_of(&policy["callback_member_writes"]),
        entry_invalid_members: mask_of(&policy["entry_invalid_members"]),
        normal_none_intrinsics: policy
            .get("normal_none_intrinsics")
            .map(mask_of)
            .unwrap_or_default(),
        foreign_writes_builtins: policy["foreign_namespace_writes"]
            .as_array()
            .is_some_and(|names| names.iter().any(|name| name == "__builtins__")),
        target_minor: policy["target_minor"].as_u64().expect("a minor") as u8,
        target_sys_platform: policy["target_sys_platform"].as_str(),
        native_class_preparation: policy["class_preparation"]
            == "PythonClassPreparation.MOLT_NATIVE",
        activation_arguments: &[],
        code_rebinding: super::transfer::CodeRebinding::Closed,
    }
}

/// The tracked layer oracle of function units: every expression identity
/// the activation of each of the five-import program's 734 single-body
/// analyses evaluates (not its decorators or defaults, which its definer
/// evaluates), as the Python producer computed them
/// (`tests/fixtures/molt_discovery/function_bindings.jsonl.gz`, written by
/// `tools/record_discovery_vectors.py --compact --function-fixture`). The
/// transfer must agree on at least `AGREEING` of them and disagree on at
/// most `DISAGREEING`; each port slice raises the one and lowers the other.
#[test]
fn function_bindings_fixture_agrees_with_python() {
    use super::transfer::ModuleEvaluation;
    use std::io::Read;
    const AGREEING: usize = 11_369;
    const DISAGREEING: usize = 36;
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/molt_discovery/function_bindings.jsonl.gz");
    let mut text = String::new();
    flate2::read::GzDecoder::new(std::fs::File::open(&path).expect("the fixture"))
        .read_to_string(&mut text)
        .expect("a gzip stream");
    let mut lines = text.lines();
    let header: serde_json::Value =
        serde_json::from_str(lines.next().expect("a header")).expect("json");
    assert_eq!(
        header["schema"],
        "molt.discovery-vectors.function-bindings.v1"
    );
    let mut sources: HashMap<String, String> = HashMap::new();
    // One module solve serves every activation of a source under one
    // premise: group the analyses by (source, policy).
    let mut groups: std::collections::BTreeMap<(String, String), Vec<serde_json::Value>> =
        Default::default();
    for line in lines {
        let record: serde_json::Value = serde_json::from_str(line).expect("json");
        if let Some(sha) = record["source"].as_str() {
            sources.insert(
                sha.to_owned(),
                record["text"].as_str().expect("text").to_owned(),
            );
            continue;
        }
        let key = (
            record["function"].as_str().expect("a function").to_owned(),
            record["policy"].to_string(),
        );
        groups.entry(key).or_default().push(record);
    }
    let (mut agree, mut total, mut units) = (0usize, 0usize, 0usize);
    for ((sha, _), records) in &groups {
        let source = &sources[sha];
        let policy = &records[0]["policy"];
        let minor = policy["target_minor"].as_u64().expect("a minor") as u8;
        let tree = tree_of(source, minor);
        let target = TargetMinor::from_minor(minor).expect("a supported minor");
        let mut table = super::table::module_table(&tree, target);
        let (callback, noncanonical) = compact_premise(policy, &mut table);
        let unit = compact_unit(policy, &callback, &noncanonical);
        let mut evaluation = ModuleEvaluation::new(&tree, &table, &unit);
        for record in records {
            let owner = &record["owner"];
            let definition = tree
                .walk(Tree::ROOT)
                .into_iter()
                .find(|&node| {
                    let key = tree.source_key(node);
                    serde_json::json!([
                        key.line,
                        key.col,
                        key.end_line,
                        key.end_col,
                        key.kind.as_str()
                    ]) == *owner
                })
                .expect("the activation's function");
            let recorded: HashMap<String, molt_python_identity::IdentityMask> =
                record["expressions"]
                    .as_array()
                    .expect("expressions")
                    .iter()
                    .map(|row| {
                        let key = serde_json::json!([row[0], row[1], row[2], row[3], row[4]]);
                        (key.to_string(), mask_of::<4>(&row[5]))
                    })
                    .collect();
            units += 1;
            for (node, identities) in evaluation.function_identities(definition) {
                let key = tree.source_key(node);
                let spelled = serde_json::json!([
                    key.line,
                    key.col,
                    key.end_line,
                    key.end_col,
                    key.kind.as_str()
                ])
                .to_string();
                if let Some(expected) = recorded.get(&spelled) {
                    total += 1;
                    agree += usize::from(*expected == identities);
                }
            }
        }
    }
    eprintln!("function bindings fixture: {agree}/{total} expression identities agree");
    assert_eq!(units, 734);
    assert!(
        agree >= AGREEING,
        "function units agree on {agree} of {total} recorded identities, fewer than {AGREEING}"
    );
    assert!(
        total - agree <= DISAGREEING,
        "function units disagree on {} of {total} recorded identities, more than {DISAGREEING}",
        total - agree
    );
}

/// The tracked layer oracle of the unit transfer: every module-body and
/// class-body expression identity of the five-import program's 163
/// module-body binding analyses, as the Python producer computed them
/// (`tests/fixtures/molt_discovery/module_bindings.jsonl.gz`, written by
/// `tools/record_discovery_vectors.py --compact`). The transfer must agree on
/// at least `AGREEING` of them; each port slice raises it, and the known
/// differences are listed in `rsolve.core.design.md`'s C2 notes.
#[test]
fn module_bindings_fixture_agrees_with_python() {
    use super::transfer::module_expression_identities;
    use std::io::Read;
    const AGREEING: usize = 37_607;
    const DISAGREEING: usize = 49;
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/molt_discovery/module_bindings.jsonl.gz");
    let mut text = String::new();
    flate2::read::GzDecoder::new(std::fs::File::open(&path).expect("the fixture"))
        .read_to_string(&mut text)
        .expect("a gzip stream");
    let mut lines = text.lines();
    let header: serde_json::Value =
        serde_json::from_str(lines.next().expect("a header")).expect("json");
    assert_eq!(
        header["schema"],
        "molt.discovery-vectors.module-bindings.v1"
    );
    let mut sources: HashMap<String, String> = HashMap::new();
    let (mut agree, mut total) = (0usize, 0usize);
    for line in lines {
        let record: serde_json::Value = serde_json::from_str(line).expect("json");
        if let Some(sha) = record["source"].as_str() {
            sources.insert(
                sha.to_owned(),
                record["text"].as_str().expect("text").to_owned(),
            );
            continue;
        }
        let source = &sources[record["analysis"].as_str().expect("an analysis")];
        let policy = &record["policy"];
        let minor = policy["target_minor"].as_u64().expect("a minor") as u8;
        let tree = tree_of(source, minor);
        let target = TargetMinor::from_minor(minor).expect("a supported minor");
        let mut table = super::table::module_table(&tree, target);
        let (callback, noncanonical) = compact_premise(policy, &mut table);
        let unit = compact_unit(policy, &callback, &noncanonical);
        let recorded: HashMap<(u32, u32, u32, u32, String), molt_python_identity::IdentityMask> =
            record["expressions"]
                .as_array()
                .expect("expressions")
                .iter()
                .map(|row| {
                    let at = |index: usize| row[index].as_u64().expect("a position") as u32;
                    (
                        (
                            at(0),
                            at(1),
                            at(2),
                            at(3),
                            row[4].as_str().expect("a kind").to_owned(),
                        ),
                        mask_of::<4>(&row[5]),
                    )
                })
                .collect();
        for (node, identities) in module_expression_identities(&tree, &table, &unit) {
            let key = tree.source_key(node);
            let Some(expected) = recorded.get(&(
                key.line,
                key.col,
                key.end_line,
                key.end_col,
                key.kind.as_str().to_owned(),
            )) else {
                continue;
            };
            total += 1;
            agree += usize::from(*expected == identities);
        }
    }
    eprintln!("module bindings fixture: {agree}/{total} expression identities agree");
    assert!(
        agree >= AGREEING,
        "the transfer agrees on {agree} of {total} recorded identities, fewer than {AGREEING}"
    );
    assert!(
        total - agree <= DISAGREEING,
        "the transfer disagrees on {} of {total} recorded identities, more than {DISAGREEING}",
        total - agree
    );
}

/// The scan projection of the unit each recorded scan names (its
/// `source_owner`, else the module body). Every record shares one module
/// evaluation: the same source, `target`, `platform`, premise inputs and
/// module context ([`evaluation_key`]); each unit is a query of that one
/// solve. A record is a raw `scans.jsonl` line or a fixture line. `None`
/// for an owner the projection does not evaluate.
fn recorded_unit_scans(
    records: &[&serde_json::Value],
    source: &str,
) -> Vec<Option<super::scan::UnitScan>> {
    use super::premise::CallbackWritable;
    use super::scan::{ModuleContext, ScanUnit, scan_unit};
    use super::transfer::{ModuleEvaluation, UnitPolicy};
    let record = records[0];
    let output = &record["output"];
    let premise = &record["premise"];
    let minor: u8 = record["target"]
        .as_str()
        .and_then(|target| target.strip_prefix("py3"))
        .and_then(|minor| minor.parse().ok())
        .expect("a target");
    use super::program::{OwnerQuery, ProgramModule, ProgramSource};
    use std::sync::Arc;
    let target = TargetMinor::from_minor(minor).expect("a supported minor");
    let revision = Arc::new(ProgramSource::parse(source, target).expect("an admitted source"));
    let tree = revision.tree();
    let table = revision.table();
    let list = |value: &serde_json::Value| {
        value.as_array().map(|items| {
            items
                .iter()
                .map(|item| Box::<str>::from(item.as_str().expect("a name")))
                .collect::<Vec<_>>()
        })
    };
    let foreign = list(&premise["foreign_writes"]);
    let universe = list(&premise["foreign_universe"]);
    let own = crate::namespace_summary::namespace_summary(tree, None, target)
        .own_names
        .map(|names| names.into_iter().collect::<Vec<_>>());
    let callback = CallbackWritable::from_spelled_premise(
        &table.names,
        foreign.as_deref(),
        universe.as_deref(),
        own.as_deref(),
    );
    let strings = |value: &serde_json::Value| -> Vec<String> {
        value
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    };
    let noncanonical = strings(&premise["noncanonical_imports"]);
    let nodes: HashMap<String, crate::tree::NodeId> = tree
        .walk(Tree::ROOT)
        .into_iter()
        .map(|node| (key_json(tree.source_key(node)).to_string(), node))
        .collect();
    // Under `code_rebinding` the opaque activations decide lookups, so the
    // evaluation key carries them (`evaluation_key`).
    let code_rebinding_opaque: Option<Vec<crate::tree::SourceKey>> =
        premise["opaque_activation_sources"]
            .as_array()
            .map(|sources| {
                sources
                    .iter()
                    .filter_map(|source| nodes.get(&source.to_string()))
                    .map(|&node| tree.source_key(node))
                    .collect()
            });
    let unit = UnitPolicy {
        callback: &callback,
        canonical_imports: true,
        noncanonical_imports: &noncanonical,
        callback_member_writes: mask_of(&premise["member_writes"]),
        entry_invalid_members: mask_of(&premise["entry_member_writes"]),
        normal_none_intrinsics: premise
            .get("normal_none_intrinsics")
            .map(mask_of)
            .unwrap_or_default(),
        foreign_writes_builtins: premise["foreign_writes"]
            .as_array()
            .is_some_and(|names| names.iter().any(|name| name == "__builtins__")),
        target_minor: minor,
        target_sys_platform: record["platform"].as_str(),
        // Every source scan prepares classes natively
        // (`_source_binding_policy`, `PythonClassPreparation.MOLT_NATIVE`).
        native_class_preparation: true,
        activation_arguments: &[],
        code_rebinding: if premise["code_rebinding"].as_bool() == Some(true) {
            super::transfer::CodeRebinding::Possible {
                opaque_activation_sources: code_rebinding_opaque.as_deref(),
            }
        } else {
            super::transfer::CodeRebinding::Closed
        },
    };
    let module = ProgramModule {
        name: output["module_name"].as_str().unwrap_or("__main__"),
        source: &revision,
        context: ModuleContext {
            module_name: output["module_name"].as_str(),
            is_package: output["is_package"].as_bool().unwrap_or(false),
        },
        policy: &unit,
        opaque_activation_sources: None,
    };
    let opaque: Vec<Option<Vec<_>>> = records
        .iter()
        .map(|record| {
            record["premise"]["opaque_activation_sources"]
                .as_array()
                .map(|sources| {
                    sources
                        .iter()
                        .filter_map(|key| nodes.get(&key.to_string()))
                        .map(|&node| tree.source_key(node))
                        .collect()
                })
        })
        .collect();
    if records[0]["output"]["source_owner"].is_null() {
        let mut evaluation = ModuleEvaluation::new(tree, table, &unit);
        return records
            .iter()
            .zip(opaque)
            .map(|(record, opaque)| {
                assert!(record["output"]["source_owner"].is_null());
                scan_unit(
                    tree,
                    table,
                    &mut evaluation,
                    &module.context,
                    ScanUnit::Module,
                    opaque.as_deref(),
                )
            })
            .collect();
    }
    let arguments: Vec<Vec<(usize, Box<str>)>> = records
        .iter()
        .map(|record| {
            record["output"]["source_arguments"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|slot| {
                    (
                        usize::try_from(slot[0].as_u64().expect("a slot")).unwrap(),
                        slot[1].as_str().expect("a spelling").into(),
                    )
                })
                .collect()
        })
        .collect();
    let queries: Vec<_> = records
        .iter()
        .zip(&arguments)
        .zip(&opaque)
        .map(|((record, arguments), opaque)| {
            let node = nodes
                .get(&record["output"]["source_owner"].to_string())
                .expect("a recorded owner");
            OwnerQuery {
                owner: tree.source_key(*node),
                arguments,
                opaque_activation_sources: opaque.as_deref(),
            }
        })
        .collect();
    module
        .scan_owners(&queries)
        .expect("recorded deferred owners")
        .into_iter()
        .map(Some)
        .collect()
}

/// What decides a recorded scan's module evaluation: its source, target,
/// platform, premise inputs and module context.
fn evaluation_key(record: &serde_json::Value, source: &str) -> String {
    let output = &record["output"];
    // Activation arguments bind in the owner's evaluator, so a scan that
    // carries them solves alone.
    let arguments = match output["source_arguments"].as_array() {
        Some(slots) if !slots.is_empty() => {
            format!("{}{}", output["source_owner"], output["source_arguments"])
        }
        _ => String::new(),
    };
    // The opaque activations choose between rows the evaluation records
    // for both premises (`GuardedRows`): they split evaluations only when
    // code may rebind a function's globals (`CodeRebinding`).
    let mut premise = record["premise"].clone();
    if let Some(premise) = premise.as_object_mut()
        && premise.get("code_rebinding") != Some(&serde_json::Value::Bool(true))
    {
        premise.remove("opaque_activation_sources");
    }
    format!(
        "{}|{}|{}|{}|{}|{}|{arguments}",
        source.len(),
        record["target"],
        record["platform"],
        premise,
        output["module_name"],
        output["is_package"]
    ) + source
}

/// [`unit_agreement`] for each recorded scan, in order, solving each
/// distinct [`evaluation_key`] once.
fn unit_agreements(scans: &[(serde_json::Value, &str)]) -> Vec<[bool; FIELDS]> {
    let mut groups: HashMap<String, Vec<usize>> = HashMap::new();
    for (index, (record, source)) in scans.iter().enumerate() {
        groups
            .entry(evaluation_key(record, source))
            .or_default()
            .push(index);
    }
    let mut agreements = vec![[false; FIELDS]; scans.len()];
    for indices in groups.values() {
        let records: Vec<&serde_json::Value> =
            indices.iter().map(|&index| &scans[index].0).collect();
        let found = recorded_unit_scans(&records, scans[indices[0]].1);
        for (&index, found) in indices.iter().zip(found) {
            agreements[index] = unit_agreement(&scans[index].0, found);
        }
    }
    agreements
}

/// A `PythonSourceKey` as the scan payload spells it.
fn key_json(key: crate::tree::SourceKey) -> serde_json::Value {
    serde_json::json!([
        key.line,
        key.col,
        key.end_line,
        key.end_col,
        key.kind.as_str()
    ])
}

/// A payload set of source keys in one order (the payload's set order is
/// not the projection's).
fn sorted_keys(value: &serde_json::Value) -> Vec<serde_json::Value> {
    let mut keys = value.as_array().cloned().unwrap_or_default();
    keys.sort_by_key(|key| key.to_string());
    keys
}

/// One import site as the scan payload spells it (`SourceImportSite`).
fn site_json(site: &super::scan::ImportSite) -> serde_json::Value {
    let plan = |plan: &super::scan::ImportPlan| {
        serde_json::json!({
            "modules": plan.modules,
            "errors": plan.errors.iter().map(|error| error.as_str()).collect::<Vec<_>>(),
            "runtime": plan.requires_runtime,
            "execution": plan.requires_runtime_execution,
        })
    };
    let metadata = |value: Option<&super::scan::MetadataValue>| {
        let (kind, value) = value.map_or(("absent", None), super::scan::MetadataValue::parts);
        serde_json::json!({ "kind": kind, "value": value })
    };
    let request = site.request.as_ref().map(|request| {
        use super::scan::ImportGlobals;
        let globals_state = match &request.globals {
            ImportGlobals::Captured(state) => Some(serde_json::json!({
                "package": metadata(state.package.as_ref()),
                "spec_parent": metadata(state.spec_parent.as_ref()),
                "name": metadata(state.name.as_ref()),
                "has_path": state.has_path,
            })),
            ImportGlobals::Omitted | ImportGlobals::Supplied => None,
        };
        serde_json::json!({
            "kind": request.kind.as_str(),
            "name": request.name,
            "level": request.level,
            "fromlist": request.fromlist,
            "package_argument": request.package_argument.as_ref().map(|value| metadata(Some(value))),
            "globals_state": globals_state,
            "globals_were_supplied": request.globals != ImportGlobals::Omitted,
            "level_is_invalid": request.level_is_invalid,
        })
    });
    serde_json::json!({
        "source": key_json(site.source),
        "request": request,
        "plan": plan(&site.plan),
        "owner_plan": plan(&site.owner_plan),
        "bindings": site.bindings.iter().map(|(bound, name)| serde_json::json!([bound, name])).collect::<Vec<_>>(),
    })
}

/// One declaration row as the scan payload spells it, its required set in
/// [`sorted_keys`] order.
fn declaration_json(declaration: &super::scan::Declaration) -> serde_json::Value {
    let required = serde_json::Value::Array(
        declaration
            .required
            .iter()
            .map(|&key| key_json(key))
            .collect(),
    );
    serde_json::json!([
        key_json(declaration.owner),
        declaration.kind.as_str(),
        declaration
            .positional
            .iter()
            .map(|&key| key_json(key))
            .collect::<Vec<_>>(),
        declaration.vararg.map(key_json),
        declaration
            .keywords
            .iter()
            .map(|(name, key)| serde_json::json!([name, key_json(*key)]))
            .collect::<Vec<_>>(),
        declaration.kwarg.map(key_json),
        sorted_keys(&required),
    ])
}

/// The scan payload fields the projection ports, in [`unit_agreement`]'s
/// order.
const FIELDS: usize = 17;
const UNIT_FIELDS: [&str; FIELDS] = [
    "imports",
    "star_modules",
    "source_bindings",
    "source_sites",
    "source_values.declarations",
    "source_values.functions",
    "source_values.attributes",
    "source_values.callables",
    "source_values.elements",
    "source_values.activation_partitions",
    "source_values.attribute_writes",
    "source_values.calls",
    "source_values.completions",
    "source_values.call_imports",
    "source_demands",
    "uses_runtime_import_protocol",
    "all_exports",
];

/// One function result row as the scan payload spells it, its sets in
/// [`sorted_keys`] order.
fn function_json(function: &super::scan::FunctionResult) -> serde_json::Value {
    let keys = |keys: &[crate::tree::SourceKey]| {
        sorted_keys(&serde_json::Value::Array(
            keys.iter().map(|&key| key_json(key)).collect(),
        ))
    };
    serde_json::json!([
        key_json(function.owner),
        keys(&function.returned),
        keys(&function.returned_exposed),
        keys(&function.yielded),
        keys(&function.yielded_exposed),
        function.returns_calls_only,
    ])
}

fn exports_json(exports: &super::scan::SourceAllExports) -> serde_json::Value {
    use super::scan::SourceAllExports::*;
    let (status, names, reason): (_, &[Box<str>], _) = match exports {
        Absent => ("absent", &[], None),
        Known(names) => ("known", names, None),
        Unknown(reason) => ("unknown", &[], Some(reason.as_str())),
        Incomplete => ("incomplete", &[], Some("export source is not a module")),
    };
    serde_json::json!({ "status": status, "names": names, "reason": reason })
}

/// Whether the projection `found` for one recorded scan agrees with it, per
/// [`UNIT_FIELDS`] field; differences go to stderr. A unit the projection
/// does not evaluate disagrees on every field.
fn unit_agreement(
    record: &serde_json::Value,
    found: Option<super::scan::UnitScan>,
) -> [bool; FIELDS] {
    let output = &record["output"];
    let Some(found) = found else {
        eprintln!("unit {}: not evaluated", output["source_owner"]);
        return [false; FIELDS];
    };
    let module = output["module_name"].as_str().unwrap_or("<script>");
    let owner = &output["source_owner"];
    let strings = |value: &serde_json::Value| -> Vec<String> {
        value
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    };
    let expected_imports = strings(&output["imports"]);
    let imports = found.imports == expected_imports;
    if !imports {
        eprintln!(
            "imports {module} {owner}:\n  found    {:?}\n  expected {expected_imports:?}",
            found.imports
        );
    }
    let stars = found.star_modules == strings(&output["star_modules"]);
    if !stars {
        eprintln!(
            "stars {module}: {:?} vs {}",
            found.star_modules, output["star_modules"]
        );
    }
    let expected_bindings: Vec<String> = output["source_bindings"]
        .as_array()
        .expect("bindings")
        .iter()
        .map(|binding| binding.to_string())
        .collect();
    let found_bindings: Vec<String> = found
        .bindings
        .iter()
        .map(|binding| {
            let key = &binding.alias;
            serde_json::json!([
                [
                    key.line,
                    key.col,
                    key.end_line,
                    key.end_col,
                    key.kind.as_str()
                ],
                binding.bases,
                binding.member.spelling(),
                false
            ])
            .to_string()
        })
        .collect();
    let bindings = found_bindings == expected_bindings;
    if !bindings {
        eprintln!(
            "bindings {module} {owner}:\n  found    {found_bindings:?}\n  expected {expected_bindings:?}"
        );
    }
    let found_sites: Vec<serde_json::Value> = found.sites.iter().map(site_json).collect();
    let expected_sites = output["source_sites"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let sites = found_sites == expected_sites;
    if !sites {
        eprintln!(
            "sites {module} {owner}:\n  found    {}\n  expected {}",
            serde_json::Value::Array(found_sites),
            serde_json::Value::Array(expected_sites)
        );
    }
    let found_declarations: Vec<serde_json::Value> =
        found.declarations.iter().map(declaration_json).collect();
    let expected_declarations: Vec<serde_json::Value> = output["source_values"]["declarations"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .map(|mut row| {
            row[6] = serde_json::Value::Array(sorted_keys(&row[6]));
            row
        })
        .collect();
    let declarations = found_declarations == expected_declarations;
    if !declarations {
        eprintln!(
            "declarations {module} {owner}:\n  found    {}\n  expected {}",
            serde_json::Value::Array(found_declarations),
            serde_json::Value::Array(expected_declarations)
        );
    }
    let found_functions: Vec<serde_json::Value> =
        found.function.iter().map(function_json).collect();
    let expected_functions: Vec<serde_json::Value> = output["source_values"]["functions"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .map(|mut row| {
            for index in 1..5 {
                row[index] = serde_json::Value::Array(sorted_keys(&row[index]));
            }
            row
        })
        .collect();
    let functions = found_functions == expected_functions;
    if !functions {
        eprintln!(
            "functions {module} {owner}:\n  found    {}\n  expected {}",
            serde_json::Value::Array(found_functions),
            serde_json::Value::Array(expected_functions)
        );
    }
    let found_attributes: Vec<serde_json::Value> = found
        .attributes
        .iter()
        .map(|attribute| {
            serde_json::json!([
                key_json(attribute.source),
                attribute.name,
                sorted_keys(&serde_json::Value::Array(
                    attribute
                        .receivers
                        .iter()
                        .map(|&key| key_json(key))
                        .collect()
                )),
            ])
        })
        .collect();
    let expected_attributes: Vec<serde_json::Value> = output["source_values"]["attributes"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .map(|mut row| {
            row[2] = serde_json::Value::Array(sorted_keys(&row[2]));
            row
        })
        .collect();
    let attributes = found_attributes == expected_attributes;
    if !attributes {
        eprintln!(
            "attributes {module} {owner}:\n  found    {}\n  expected {}",
            serde_json::Value::Array(found_attributes),
            serde_json::Value::Array(expected_attributes)
        );
    }
    let found_callables: Vec<(serde_json::Value, molt_python_identity::IdentityMask)> = found
        .callables
        .iter()
        .map(|&(key, mask)| (key_json(key), mask))
        .collect();
    let expected_callables: Vec<(serde_json::Value, molt_python_identity::IdentityMask)> =
        output["source_values"]["callables"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .map(|row| (row[0].clone(), mask_of(&row[1])))
            .collect();
    let callables = found_callables == expected_callables;
    if !callables {
        eprintln!(
            "callables {module} {owner}:\n  found    {found_callables:?}\n  expected {expected_callables:?}"
        );
    }
    let found_elements: Vec<serde_json::Value> = found
        .elements
        .iter()
        .map(|element| {
            serde_json::json!([
                key_json(element.source),
                element.protocol.name(),
                sorted_keys(&serde_json::Value::Array(
                    element.origins.iter().map(|&key| key_json(key)).collect()
                )),
                element.key.as_deref(),
            ])
        })
        .collect();
    let expected_elements: Vec<serde_json::Value> = output["source_values"]["elements"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .map(|mut row| {
            row[2] = serde_json::Value::Array(sorted_keys(&row[2]));
            row
        })
        .collect();
    let elements = found_elements == expected_elements;
    if !elements {
        eprintln!(
            "elements {module} {owner}:\n  found    {}\n  expected {}",
            serde_json::Value::Array(found_elements),
            serde_json::Value::Array(expected_elements)
        );
    }
    let found_partitions: Vec<serde_json::Value> = found
        .partitions
        .iter()
        .map(|(owner, classes)| {
            serde_json::json!([
                key_json(*owner),
                classes
                    .iter()
                    .map(|class| class.as_ref().map(|literals| {
                        literals
                            .iter()
                            .map(|literal| &**literal)
                            .collect::<Vec<&str>>()
                    }))
                    .collect::<Vec<_>>(),
            ])
        })
        .collect();
    // A class's literals are a set: compare them in one order.
    let expected_partitions: Vec<serde_json::Value> =
        output["source_values"]["activation_partitions"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .map(|mut row| {
                if let Some(classes) = row[1].as_array_mut() {
                    for class in classes {
                        if let Some(literals) = class.as_array_mut() {
                            literals.sort_by_key(|literal| literal.to_string());
                        }
                    }
                }
                row
            })
            .collect();
    let partitions = found_partitions == expected_partitions;
    if !partitions {
        eprintln!(
            "partitions {module} {owner}:\n  found    {}\n  expected {}",
            serde_json::Value::Array(found_partitions),
            serde_json::Value::Array(expected_partitions)
        );
    }
    let found_writes: Vec<serde_json::Value> = found
        .attribute_writes
        .iter()
        .map(|write| {
            serde_json::json!([
                key_json(write.source),
                write.owner.map(key_json),
                sorted_keys(&serde_json::Value::Array(
                    write.receivers.iter().map(|&key| key_json(key)).collect()
                )),
                write.names,
            ])
        })
        .collect();
    let expected_writes: Vec<serde_json::Value> = output["source_values"]["attribute_writes"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .map(|mut row| {
            row[2] = serde_json::Value::Array(sorted_keys(&row[2]));
            row
        })
        .collect();
    let attribute_writes = found_writes == expected_writes;
    if !attribute_writes {
        eprintln!(
            "attribute_writes {module} {owner}:\n  found    {}\n  expected {}",
            serde_json::Value::Array(found_writes),
            serde_json::Value::Array(expected_writes)
        );
    }
    let keys = |keys: &[crate::tree::SourceKey]| {
        sorted_keys(&serde_json::Value::Array(
            keys.iter().map(|&key| key_json(key)).collect(),
        ))
    };
    let found_calls: Vec<(serde_json::Value, molt_python_identity::IdentityMask)> = found
        .calls
        .iter()
        .map(|call| {
            let arguments: Vec<serde_json::Value> = call
                .arguments
                .iter()
                .map(|(selector, origins, exposed)| {
                    let selector = match selector {
                        Some(super::transfer::Selector::Position(index)) => {
                            serde_json::json!(index)
                        }
                        Some(super::transfer::Selector::Keyword(name)) => serde_json::json!(name),
                        None => serde_json::Value::Null,
                    };
                    serde_json::json!([selector, keys(origins), keys(exposed)])
                })
                .collect();
            (
                serde_json::json!([
                    key_json(call.owner),
                    keys(&call.callees),
                    arguments,
                    call.argument_strings,
                    call.bound_update_keys,
                    call.unbound_update_keys,
                    call.dispatch.as_str(),
                    call.frame.map(key_json),
                ]),
                call.intrinsic_result,
            )
        })
        .collect();
    let expected_calls: Vec<(serde_json::Value, molt_python_identity::IdentityMask)> =
        output["source_values"]["calls"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .map(|row| {
                let sorted =
                    |value: &serde_json::Value| serde_json::Value::Array(sorted_keys(value));
                let arguments: Vec<serde_json::Value> = row[3]
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|argument| {
                        serde_json::json!([argument[0], sorted(&argument[1]), sorted(&argument[2])])
                    })
                    .collect();
                (
                    serde_json::json!([
                        row[0],
                        sorted(&row[1]),
                        arguments,
                        row[4],
                        row[5],
                        row[6],
                        row[7],
                        row[8]
                    ]),
                    mask_of(&row[2]),
                )
            })
            .collect();
    let calls = found_calls == expected_calls;
    if !calls {
        let show = |rows: &[(serde_json::Value, molt_python_identity::IdentityMask)]| {
            serde_json::Value::Array(rows.iter().map(|(row, _)| row.clone()).collect())
        };
        eprintln!(
            "calls {module} {owner}:\n  found    {}\n  expected {}",
            show(&found_calls),
            show(&expected_calls)
        );
    }
    let found_completions: Vec<serde_json::Value> = found
        .completions
        .iter()
        .map(|(site, origins)| serde_json::json!([key_json(*site), keys(origins)]))
        .collect();
    let expected_completions: Vec<serde_json::Value> = output["source_values"]["completions"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .map(|row| serde_json::json!([row[0], sorted_keys(&row[1])]))
        .collect();
    let completions = found_completions == expected_completions;
    if !completions {
        eprintln!(
            "completions {module} {owner}:\n  found    {}\n  expected {}",
            serde_json::Value::Array(found_completions),
            serde_json::Value::Array(expected_completions)
        );
    }
    let found_call_imports: Vec<(serde_json::Value, molt_python_identity::IdentityMask)> = found
        .call_imports
        .iter()
        .map(|plan| {
            (
                serde_json::json!([
                    site_json(&plan.site),
                    plan.returned_modules,
                    keys(&plan.returned_sources),
                    keys(&plan.returned_exposed),
                ]),
                plan.identities,
            )
        })
        .collect();
    let expected_call_imports: Vec<(serde_json::Value, molt_python_identity::IdentityMask)> =
        output["source_values"]["call_imports"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .map(|row| {
                (
                    serde_json::json!(
                        [row[1], row[2], sorted_keys(&row[3]), sorted_keys(&row[4]),]
                    ),
                    mask_of(&row[0]),
                )
            })
            .collect();
    let call_imports = found_call_imports == expected_call_imports;
    let found_demands: Vec<serde_json::Value> = found
        .demands
        .iter()
        .map(|demand| {
            serde_json::json!([
                key_json(demand.source),
                demand.phase.name(),
                demand.argument_count,
                demand.owner.map(key_json),
                demand.argument_call.map(key_json),
            ])
        })
        .collect();
    let expected_demands: Vec<serde_json::Value> = output["source_demands"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    // Demands are a set: their consumer (`SourceDemands::collect`) joins each
    // incidence once and drains to a fixed point, so recording order carries
    // no meaning. Compare canonical (sorted) forms.
    let canonical = |rows: &[serde_json::Value]| {
        let mut rows: Vec<String> = rows.iter().map(serde_json::Value::to_string).collect();
        rows.sort_unstable();
        rows
    };
    let demands = canonical(&found_demands) == canonical(&expected_demands);
    if !demands {
        eprintln!(
            "demands {module} {owner}:\n  found    {}\n  expected {}",
            serde_json::Value::Array(found_demands),
            serde_json::Value::Array(expected_demands)
        );
    }
    if !call_imports {
        let show = |rows: &[(serde_json::Value, molt_python_identity::IdentityMask)]| {
            serde_json::Value::Array(rows.iter().map(|(row, _)| row.clone()).collect())
        };
        eprintln!(
            "call_imports {module} {owner}:\n  found    {}\n  expected {}",
            show(&found_call_imports),
            show(&expected_call_imports)
        );
    }
    let uses_runtime_import_protocol = output["uses_runtime_import_protocol"]
        .as_bool()
        .expect("a recorded runtime import protocol outcome")
        == found.uses_runtime_import_protocol;
    if !uses_runtime_import_protocol {
        eprintln!(
            "uses_runtime_import_protocol {module} {owner}: found {}, expected {}",
            found.uses_runtime_import_protocol, output["uses_runtime_import_protocol"]
        );
    }
    let expected_exports = output
        .get("all_exports")
        .expect("a recorded export outcome");
    let actual_exports = exports_json(&found.all_exports);
    let all_exports = actual_exports == *expected_exports;
    if !all_exports {
        eprintln!(
            "all_exports {module} {owner}: found {actual_exports}, expected {expected_exports}"
        );
    }
    [
        imports,
        stars,
        bindings,
        sites,
        declarations,
        functions,
        attributes,
        callables,
        elements,
        partitions,
        attribute_writes,
        calls,
        completions,
        call_imports,
        demands,
        uses_runtime_import_protocol,
        all_exports,
    ]
}

/// [`unit_agreement`] over the fields the module-body fixture records:
/// (imports, star modules, source bindings, runtime protocol and exports).
fn scan_agreement(record: &serde_json::Value, source: &str) -> [bool; 5] {
    let found = recorded_unit_scans(&[record], source).pop().flatten();
    let [imports, stars, bindings, .., protocol, exports] = unit_agreement(record, found);
    [imports, stars, bindings, protocol, exports]
}

/// The tracked layer oracle of the scan projection: the five-import
/// program's 40 module-body `module_init` scans as the Python producer
/// computed them (`tests/fixtures/molt_discovery/module_scans.jsonl.gz`,
/// written by `tools/record_discovery_vectors.py --compact --scan-fixture`).
/// Every scan agrees on its imports, star modules, source bindings,
/// runtime import protocol outcome and export proof.
#[test]
fn module_scans_fixture_agrees_with_python() {
    use std::io::Read;
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/molt_discovery/module_scans.jsonl.gz");
    let mut text = String::new();
    flate2::read::GzDecoder::new(std::fs::File::open(&path).expect("the fixture"))
        .read_to_string(&mut text)
        .expect("a gzip stream");
    let mut lines = text.lines();
    let header: serde_json::Value =
        serde_json::from_str(lines.next().expect("a header")).expect("json");
    assert_eq!(header["schema"], "molt.discovery-vectors.module-scans.v2");
    let mut sources: HashMap<String, String> = HashMap::new();
    let (mut scans, mut disagreeing) = (0usize, 0usize);
    for line in lines {
        let record: serde_json::Value = serde_json::from_str(line).expect("json");
        if let Some(sha) = record["source"].as_str() {
            sources.insert(
                sha.to_owned(),
                record["text"].as_str().expect("text").to_owned(),
            );
            continue;
        }
        let source = &sources[record["scan"].as_str().expect("a scan")];
        scans += 1;
        if scan_agreement(&record, source) != [true; 5] {
            disagreeing += 1;
        }
    }
    assert_eq!(scans, 40);
    assert_eq!(
        disagreeing, 0,
        "module-body scans that disagree with Python"
    );
}

/// The tracked layer oracle of owner scans: the five-import program's 737
/// `source_owner` scans as the Python producer computed them
/// (`tests/fixtures/molt_discovery/owner_scans.jsonl.gz`, written by
/// `tools/record_discovery_vectors.py --compact --owner-scan-fixture`). Each
/// field the projection ports ([`UNIT_FIELDS`]) agrees on at least its
/// floor; a field's floor rises with its port and never falls.
#[test]
fn owner_scans_fixture_agrees_with_python() {
    use std::io::Read;
    const FLOORS: [usize; FIELDS] = [
        737, 737, 737, 737, 737, 737, 737, 733, 733, 737, 737, 737, 737, 737, 737, 737, 737,
    ];
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/molt_discovery/owner_scans.jsonl.gz");
    let mut text = String::new();
    flate2::read::GzDecoder::new(std::fs::File::open(&path).expect("the fixture"))
        .read_to_string(&mut text)
        .expect("a gzip stream");
    let mut lines = text.lines();
    let header: serde_json::Value =
        serde_json::from_str(lines.next().expect("a header")).expect("json");
    assert_eq!(header["schema"], "molt.discovery-vectors.owner-scans.v2");
    let mut sources: HashMap<String, String> = HashMap::new();
    let mut records = Vec::new();
    for line in lines {
        let record = recorded_scan_line(line);
        if let Some(sha) = record["source"].as_str() {
            sources.insert(
                sha.to_owned(),
                record["text"].as_str().expect("text").to_owned(),
            );
        } else {
            let mut record = record;
            let output = &mut record["output"];
            // This frozen Python scan widened every global after _load_payload
            // passed globals() to the intrinsic. Only that actual argument
            // escapes the module. The builtin isinstance and RuntimeError
            // calls and the two intrinsic uses retain their known bindings.
            // Subtract just the obsolete incidences, checking each exists.
            if output["module_name"] == "_frozen_importlib_external" {
                let owner = &output["source_owner"];
                let mut remove = Vec::new();
                let mut obsolete = |source: [u32; 4], kind: &str, phase: &str| {
                    let [a, b, c, d] = source;
                    remove.push(serde_json::json!([
                        [a, b, c, d, kind],
                        phase,
                        null,
                        owner,
                        null
                    ]));
                };
                match owner[0].as_u64() {
                    Some(28) => {
                        obsolete([8, 13, 8, 72], "Call", "escape");
                        obsolete([29, 66, 29, 75], "Call", "escape");
                        obsolete([29, 66, 29, 75], "Call", "release");
                        obsolete([29, 14, 29, 76], "Call", "escape");
                        obsolete([30, 11, 30, 36], "Call", "truth");
                        obsolete([31, 14, 31, 86], "Call", "protocol");
                    }
                    Some(line @ (35 | 60 | 65 | 69 | 73)) => {
                        obsolete([0; 4], "Module", "escape");
                        if line == 35 {
                            obsolete([37, 14, 37, 88], "Call", "protocol");
                        } else if line == 73 {
                            obsolete([8, 13, 8, 72], "Call", "escape");
                        }
                    }
                    _ => {}
                }
                let demands = output["source_demands"].as_array_mut().unwrap();
                for row in remove {
                    let index = demands
                        .iter()
                        .position(|d| d == &row)
                        .expect("frozen demand");
                    demands.swap_remove(index);
                }
            }
            records.push(record);
        }
    }
    let scans: Vec<(serde_json::Value, &str)> = records
        .into_iter()
        .map(|record| {
            let source = sources[record["scan"].as_str().expect("a scan")].as_str();
            (record, source)
        })
        .collect();
    let mut agreeing = [0usize; FIELDS];
    for agreement in unit_agreements(&scans) {
        for (count, agrees) in agreeing.iter_mut().zip(agreement) {
            *count += usize::from(agrees);
        }
    }
    let scans = scans.len();
    assert_eq!(scans, 737);
    for ((field, count), floor) in UNIT_FIELDS.iter().zip(agreeing).zip(FLOORS) {
        assert!(
            count >= floor,
            "owner scans agree on {field} in {count} of {scans}, below the floor {floor}"
        );
    }
}

/// One `scans.jsonl` or fixture line. Identity and member masks may be
/// wider than a JSON number: every integer of 16 or more digits outside a
/// string is read as decimal text ([`mask_of`] parses it).
fn recorded_scan_line(line: &str) -> serde_json::Value {
    let mut quoted = Vec::with_capacity(line.len());
    let (mut in_string, mut escaped) = (false, false);
    let bytes = line.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        if in_string {
            quoted.push(byte);
            match (escaped, byte) {
                (true, _) => escaped = false,
                (false, b'\\') => escaped = true,
                (false, b'"') => in_string = false,
                _ => {}
            }
            index += 1;
            continue;
        }
        if byte == b'"' {
            in_string = true;
        }
        let starts_number = byte.is_ascii_digit()
            && !matches!(quoted.last(), Some(b'.' | b'e' | b'E' | b'-' | b'+'));
        if starts_number {
            let end = bytes[index..]
                .iter()
                .position(|byte| !byte.is_ascii_digit())
                .map_or(bytes.len(), |offset| index + offset);
            let fractional = matches!(bytes.get(end), Some(b'.' | b'e' | b'E'));
            if end - index >= 16 && !fractional {
                quoted.push(b'"');
                quoted.extend_from_slice(&bytes[index..end]);
                quoted.push(b'"');
            } else {
                quoted.extend_from_slice(&bytes[index..end]);
            }
            index = end;
            continue;
        }
        quoted.push(byte);
        index += 1;
    }
    serde_json::from_slice(&quoted).expect("a JSON line")
}

#[test]
fn recorded_scan_lines_keep_unicode_spellings_and_wide_masks() {
    let literal = "\u{feff}café\" 🐍12345678901234567890";
    let key = "clé";
    let expected = serde_json::json!({
        key: literal,
        "mask": "123456789012345678901234567890",
    });
    let line = format!(
        "{{{}:{},\"mask\":123456789012345678901234567890}}",
        serde_json::to_string(key).unwrap(),
        serde_json::to_string(literal).unwrap()
    );
    assert_eq!(recorded_scan_line(&line), expected);
}

/// Development harness for the scan projection over a scratch recording
/// (`MOLT_SCAN_VECTORS`: `scans.jsonl` plus `sources/`, written by
/// `tools/record_discovery_vectors.py`): per-field agreement ([`UNIT_FIELDS`])
/// over every `module_init` module-body scan, then every `source_owner` scan.
#[test]
#[ignore = "development harness over a scratch recording"]
fn scans_against_recorded_scans() {
    let dir =
        std::env::var_os("MOLT_SCAN_VECTORS").expect("set MOLT_SCAN_VECTORS to the recording");
    let dir = PathBuf::from(dir);
    let text = std::fs::read_to_string(dir.join("scans.jsonl")).expect("scans.jsonl");
    let mut sources: HashMap<String, String> = HashMap::new();
    let mut records = [Vec::new(), Vec::new()];
    for line in text.lines() {
        let record = recorded_scan_line(line);
        let output = &record["output"];
        if output["import_scan_mode"] != "module_init" {
            continue;
        }
        let sha = output["source_sha256"]
            .as_str()
            .expect("a digest")
            .to_owned();
        sources.entry(sha.clone()).or_insert_with(|| {
            std::fs::read_to_string(dir.join("sources").join(format!("{sha}.py")))
                .expect("a recorded source")
        });
        let owner = !output["source_owner"].is_null();
        records[usize::from(owner)].push((record, sha));
    }
    assert!(
        records.iter().any(|group| !group.is_empty()),
        "no module_init scans in {}",
        dir.display()
    );
    for (label, records) in ["module", "owner"].into_iter().zip(records) {
        let scans: Vec<(serde_json::Value, &str)> = records
            .into_iter()
            .map(|(record, sha)| (record, sources[&sha].as_str()))
            .collect();
        let mut agreeing = [0usize; FIELDS];
        for ((record, _), agreement) in scans.iter().zip(unit_agreements(&scans)) {
            for (field, &agrees) in UNIT_FIELDS.iter().zip(&agreement) {
                if matches!(*field, "imports" | "source_sites" | "source_bindings") {
                    assert!(
                        agrees,
                        "{label} {field} disagrees for {} owner {}",
                        record["output"]["source_sha256"], record["output"]["source_owner"]
                    );
                }
            }
            for (count, agrees) in agreeing.iter_mut().zip(agreement) {
                *count += usize::from(agrees);
            }
        }
        let fields: Vec<String> = UNIT_FIELDS
            .iter()
            .zip(agreeing)
            .map(|(field, count)| format!("{field} {count}"))
            .collect();
        eprintln!("{label} scans: {}, {}", scans.len(), fields.join(", "));
    }
}

/// The scan projection executes a branch only when static truth admits it:
/// `typing.TYPE_CHECKING` is `False` at run time, through a from-import or
/// a module attribute, so its body's imports never run (CPython semantics;
/// `ModuleImportFlow.may_execute`). A relative import resolves only while
/// the loader's `__package__` is proven. An absolute import call imports
/// its name and fromlist children (CPython's `__import__`).
#[test]
fn statement_imports_follow_static_truth_and_the_loader_package() {
    use super::premise::CallbackWritable;
    use super::scan::{ModuleContext, ScanUnit, scan_unit};
    use super::transfer::{ModuleEvaluation, UnitPolicy};
    let cases: [(&str, CallbackWritable, &[&str]); 12] = [
        (
            "from typing import TYPE_CHECKING\nif TYPE_CHECKING:\n    import a\nelse:\n    import b\n",
            CallbackWritable::ALL,
            &["typing", "typing.TYPE_CHECKING", "b"],
        ),
        (
            "import typing as t\nif t.TYPE_CHECKING:\n    import a\nimport c\n",
            CallbackWritable::ALL,
            &["typing", "c"],
        ),
        (
            "import typing\nclass K:\n    if typing.TYPE_CHECKING:\n        import a\n    import d\n",
            CallbackWritable::ALL,
            &["typing", "d"],
        ),
        // `__import__` imports its name and each fromlist child; a starred
        // operand leaves the binding to run time.
        (
            "m = __import__(\"a.b\", None, None, (\"C\",), 0)\nn = __import__(*names)\n",
            CallbackWritable::ALL,
            &["a.b", "a.b.C"],
        ),
        (
            "import importlib\nimportlib.import_module(\"x.y\")\n",
            CallbackWritable::ALL,
            &["importlib", "x.y"],
        ),
        (
            "import importlib\nimportlib.import_module(f\"x.{'y'!s}\")\n",
            CallbackWritable::ALL,
            &["importlib", "x.y"],
        ),
        (
            "import importlib\nimportlib.import_module(f\"x.{'y'!r}\")\n",
            CallbackWritable::ALL,
            &["importlib"],
        ),
        (
            concat!(
                "if __import__('guard'):\n",
                "    __import__('active')\n",
                "    def never(arg=__import__('default')):\n",
                "        __import__('dormant')\n",
                "__import__('tail')\n",
            ),
            CallbackWritable::ALL,
            &["guard", "active", "default", "tail"],
        ),
        // A call in a function body does not run at module init.
        (
            "def f():\n    __import__(\"z\")\n",
            CallbackWritable::ALL,
            &[],
        ),
        // A nonempty tuple of exception types can still fail to match.
        (
            "try:\n    opaque()\nexcept (KeyError, IndexError):\n    import first\nexcept ValueError:\n    import second\n",
            CallbackWritable::ALL,
            &["first", "second"],
        ),
        // Before any callback the loader's `__package__` holds.
        ("from . import x\n", CallbackWritable::ALL, &["p", "p.x"]),
        // After an import that may run code, an open premise loses it; the
        // lexical candidates remain as witnesses.
        (
            "import other\nfrom . import x\n",
            CallbackWritable::ALL,
            &["other", "p", "p.x"],
        ),
    ];
    for (source, callback, expected) in cases {
        let tree = tree_of(source, 12);
        let table = super::table::module_table(&tree, TargetMinor::from_minor(12).unwrap());
        let unit = UnitPolicy {
            callback: &callback,
            canonical_imports: true,
            noncanonical_imports: &[],
            callback_member_writes: Default::default(),
            entry_invalid_members: Default::default(),
            normal_none_intrinsics: Default::default(),
            foreign_writes_builtins: false,
            target_minor: 12,
            target_sys_platform: None,
            native_class_preparation: false,
            activation_arguments: &[],
            code_rebinding: super::transfer::CodeRebinding::Closed,
        };
        let mut evaluation = ModuleEvaluation::new(&tree, &table, &unit);
        let context = ModuleContext {
            module_name: Some("p.m"),
            is_package: false,
        };
        let found = scan_unit(
            &tree,
            &table,
            &mut evaluation,
            &context,
            ScanUnit::Module,
            None,
        )
        .expect("a module unit");
        assert_eq!(found.imports, expected, "{source}");
    }
}

#[test]
fn module_export_projection_keeps_literal_order_and_rejects_exposure() {
    use super::scan::{
        ExportUncertainty::*, ModuleContext, ScanUnit, SourceAllExports::*, scan_unit,
    };
    use super::transfer::{CodeRebinding, ModuleEvaluation, UnitPolicy};

    let types = include_str!("../../../../src/molt/stdlib/types.py");
    let io = include_str!("../../../../src/molt/stdlib/io.py");
    let bootstrap = include_str!("../../../../src/molt/stdlib/_frozen_importlib_external.py");
    let known = |names: &[&str]| Known(names.iter().copied().map(Box::<str>::from).collect());
    let cases = [
        (
            types,
            known(&[
                "AsyncGeneratorType",
                "BuiltinFunctionType",
                "BuiltinMethodType",
                "CapsuleType",
                "CellType",
                "ClassMethodDescriptorType",
                "CodeType",
                "CoroutineType",
                "EllipsisType",
                "FrameType",
                "FunctionType",
                "GeneratorType",
                "MappingProxyType",
                "MethodType",
                "MethodDescriptorType",
                "MethodWrapperType",
                "ModuleType",
                "NoneType",
                "NotImplementedType",
                "GenericAlias",
                "GetSetDescriptorType",
                "LambdaType",
                "MemberDescriptorType",
                "SimpleNamespace",
                "TracebackType",
                "UnionType",
                "WrapperDescriptorType",
                "DynamicClassAttribute",
                "coroutine",
                "get_original_bases",
                "new_class",
                "prepare_class",
                "resolve_bases",
            ]),
        ),
        (io, Unknown(NonliteralOrObservableAssignment)),
        (bootstrap, Unknown(ObservableNamespace)),
        ("pass", Absent),
        ("__all__ = ()", known(&[])),
        (
            "def deferred():\n    return __all__\n__all__ = ['β', 'a', 'β']",
            known(&["β", "a", "β"]),
        ),
        (
            "__all__ = ['a']\nalias = __all__",
            Unknown(ExposedOrMutated),
        ),
        (
            "__all__ = ['a']\nif flag:\n    __all__ = ['b']",
            Unknown(NonliteralOrConditionalBinding),
        ),
        (
            "__all__ = ['a']\nflag = False\nif flag:\n    alias = __all__",
            Unknown(ExposedOrMutated),
        ),
        (
            "__all__ = ['a']\nif False:\n    alias = __all__",
            known(&["a"]),
        ),
        (
            "def __getattr__(name):\n    return 1",
            Unknown(ModuleGetattr),
        ),
        (
            "globals()\n__all__: tuple = ('restored',)",
            known(&["restored"]),
        ),
    ];
    for (source, expected) in cases {
        let tree = tree_of(source, 15);
        let table = super::table::module_table(&tree, TargetMinor::from_minor(15).unwrap());
        let callback = super::premise::CallbackWritable::from_premise(Some(&[]), None, Some(&[]));
        let policy = UnitPolicy {
            callback: &callback,
            canonical_imports: true,
            noncanonical_imports: &[],
            callback_member_writes: Default::default(),
            entry_invalid_members: Default::default(),
            normal_none_intrinsics: Default::default(),
            foreign_writes_builtins: false,
            target_minor: 15,
            target_sys_platform: Some("darwin"),
            native_class_preparation: true,
            activation_arguments: &[],
            code_rebinding: CodeRebinding::Closed,
        };
        let context = ModuleContext {
            module_name: Some("exports"),
            is_package: false,
        };
        let mut evaluation = ModuleEvaluation::new(&tree, &table, &policy);
        let found = scan_unit(
            &tree,
            &table,
            &mut evaluation,
            &context,
            ScanUnit::Module,
            None,
        )
        .expect("module scan");
        assert_eq!(found.all_exports, expected, "{source}");
    }
}

#[test]
fn scan_uses_runtime_import_protocol_for_reached_canonical_calls() {
    use super::scan::{ModuleContext, ScanUnit, scan_unit};
    use super::transfer::{CodeRebinding, ModuleEvaluation, UnitPolicy};

    // The recorded Python module-init scan finds the source-owned
    // __import__ call in the frozen bootstrap at module scope.
    let bootstrap = include_str!("../../../../src/molt/stdlib/_frozen_importlib_external.py");
    let examples = [
        (bootstrap, None, true),
        ("import lib", None, false),
        ("def load(name):\n    return __import__(name)", None, false),
        (
            "def load(name):\n    return __import__(name)",
            Some(0),
            true,
        ),
        (
            "def load(__import__):\n    return __import__('decimal')",
            Some(0),
            false,
        ),
        ("if False:\n    __import__('decimal')", None, false),
        ("__import__('\\ud800')", None, true),
        (
            "__import__('pkg', fromlist=['\\ud800', 'child'])",
            None,
            true,
        ),
        (
            "from importlib import import_module\nimport_module('\\ud800')",
            None,
            true,
        ),
        (
            "from _intrinsics import require_intrinsic\nload = require_intrinsic(\"molt_module_import\")\nload()",
            None,
            false,
        ),
        (
            "from _intrinsics import require_intrinsic\nload = require_intrinsic(\"molt_module_import\")\nload(*args)",
            None,
            true,
        ),
        ("__import__()", None, true),
    ];
    for (source, owner, expected) in examples {
        let target = TargetMinor::from_minor(12).unwrap();
        let tree = tree_of(source, 12);
        let table = super::table::module_table(&tree, target);
        let callback = super::premise::CallbackWritable::from_premise(Some(&[]), None, Some(&[]));
        let policy = UnitPolicy {
            callback: &callback,
            canonical_imports: true,
            noncanonical_imports: &[],
            callback_member_writes: Default::default(),
            entry_invalid_members: Default::default(),
            normal_none_intrinsics: Default::default(),
            foreign_writes_builtins: false,
            target_minor: 12,
            target_sys_platform: None,
            native_class_preparation: true,
            activation_arguments: &[],
            code_rebinding: CodeRebinding::Closed,
        };
        let context = ModuleContext {
            module_name: Some("_frozen_importlib_external"),
            is_package: false,
        };
        let unit = owner.map_or(ScanUnit::Module, |index| {
            let Node::Module { body } = tree.node(Tree::ROOT) else {
                unreachable!();
            };
            ScanUnit::Owner(body[index])
        });
        let found = scan_unit(
            &tree,
            &table,
            &mut ModuleEvaluation::new(&tree, &table, &policy),
            &context,
            unit,
            None,
        )
        .expect("valid scan unit");
        assert_eq!(found.uses_runtime_import_protocol, expected, "{source}");
    }
}

#[test]
fn conditional_absolute_import_captures_literal_globals() {
    use super::premise::CallbackWritable;
    use super::scan::{
        ImportGlobals, ImportGlobalsState, ImportRequestKind, MetadataValue, ModuleContext,
        ScanUnit, scan_unit,
    };
    use super::transfer::{ModuleEvaluation, UnitPolicy};

    let tree = tree_of(
        "def owner(receiver):\n    receiver.lookup('empty', {})\n    receiver.lookup('irrelevant', {'key': 1})\n    receiver.lookup('metadata', {'__package__': 'old', '__name__': None, '__spec__': None, '__path__': [], '__package__': 'new'})\n",
        12,
    );
    let table = super::table::module_table(&tree, TargetMinor::from_minor(12).unwrap());
    let owner = tree
        .walk(Tree::ROOT)
        .into_iter()
        .find(|&node| matches!(tree.node(node), Node::FunctionDef { .. }))
        .unwrap();
    let policy = UnitPolicy {
        callback: &CallbackWritable::ALL,
        canonical_imports: true,
        noncanonical_imports: &[],
        callback_member_writes: Default::default(),
        entry_invalid_members: Default::default(),
        normal_none_intrinsics: Default::default(),
        foreign_writes_builtins: false,
        target_minor: 12,
        target_sys_platform: None,
        native_class_preparation: false,
        activation_arguments: &[],
        code_rebinding: super::transfer::CodeRebinding::Closed,
    };
    let mut evaluation = ModuleEvaluation::new(&tree, &table, &policy);
    let scan = scan_unit(
        &tree,
        &table,
        &mut evaluation,
        &ModuleContext {
            module_name: Some("package.owner"),
            is_package: false,
        },
        ScanUnit::Owner(owner),
        None,
    )
    .expect("an owner scan");
    for (name, state) in [
        ("empty", ImportGlobalsState::default()),
        ("irrelevant", ImportGlobalsState::default()),
        (
            "metadata",
            ImportGlobalsState {
                package: Some(MetadataValue::Known("new".into())),
                spec_parent: Some(MetadataValue::None),
                name: Some(MetadataValue::None),
                has_path: true,
            },
        ),
    ] {
        let row = scan
            .call_imports
            .iter()
            .find(|row| {
                row.site.request.as_ref().is_some_and(|request| {
                    request.kind == ImportRequestKind::DunderImport && request.name == name
                })
            })
            .expect("an open source call may dispatch to __import__");
        assert_eq!(
            row.site.request.as_ref().unwrap().globals,
            ImportGlobals::Captured(state)
        );
        assert_eq!(row.site.plan.modules, [name]);
        assert_eq!(row.returned_modules, [name]);
    }
    assert!(scan.imports.is_empty());
}

#[test]
fn relative_imports_preserve_the_spec_check_and_unknown_package() {
    use super::premise::CallbackWritable;
    use super::scan::{ImportError, ModuleContext, ScanUnit, scan_unit};
    use super::transfer::{ModuleEvaluation, UnitPolicy};

    let tree = tree_of("__spec__\ncallback()\nfrom . import x\n", 12);
    let table = super::table::module_table(&tree, TargetMinor::from_minor(12).unwrap());
    let spec = table
        .names
        .find(&Box::from("__spec__"))
        .expect("the source reads the module spec");
    let context = ModuleContext {
        module_name: Some("p.m"),
        is_package: false,
    };
    let cases = [
        (
            CallbackWritable::from_premise(Some(&[]), None, Some(&[])),
            &["p", "p.x"][..],
            &[][..],
            false,
        ),
        (
            CallbackWritable::from_premise(Some(&[spec]), None, Some(&[])),
            &["p", "p.x"][..],
            &[][..],
            true,
        ),
        // An unknown package leaves resolution to the loader; the lexical
        // package's candidates still enter the image as witnesses.
        (
            CallbackWritable::ALL,
            &["p", "p.x"][..],
            &[ImportError::UnknownPackage][..],
            false,
        ),
    ];
    for (callback, imports, errors, requires_execution) in cases {
        let policy = UnitPolicy {
            callback: &callback,
            canonical_imports: true,
            noncanonical_imports: &[],
            callback_member_writes: Default::default(),
            entry_invalid_members: Default::default(),
            normal_none_intrinsics: Default::default(),
            foreign_writes_builtins: false,
            target_minor: 12,
            target_sys_platform: None,
            native_class_preparation: false,
            activation_arguments: &[],
            code_rebinding: super::transfer::CodeRebinding::Closed,
        };
        let mut evaluation = ModuleEvaluation::new(&tree, &table, &policy);
        let found = scan_unit(
            &tree,
            &table,
            &mut evaluation,
            &context,
            ScanUnit::Module,
            None,
        )
        .expect("a module unit");
        let [site] = found.sites.as_slice() else {
            panic!("expected one import site");
        };
        assert_eq!(found.imports, imports);
        for plan in [&site.plan, &site.owner_plan] {
            assert_eq!(plan.errors, errors);
            assert_eq!(plan.requires_runtime, !errors.is_empty());
            assert_eq!(plan.requires_runtime_execution, requires_execution);
        }
    }
}

#[test]
fn a_dynamic_fromlist_retains_possible_import_return_modules() {
    use super::premise::CallbackWritable;
    use super::scan::{ModuleContext, ScanUnit, scan_unit};
    use super::transfer::{ModuleEvaluation, UnitPolicy};

    let tree = tree_of("result = __import__('a.b', fromlist=external)\n", 12);
    let table = super::table::module_table(&tree, TargetMinor::from_minor(12).unwrap());
    let policy = UnitPolicy {
        callback: &CallbackWritable::ALL,
        canonical_imports: true,
        noncanonical_imports: &[],
        callback_member_writes: Default::default(),
        entry_invalid_members: Default::default(),
        normal_none_intrinsics: Default::default(),
        foreign_writes_builtins: false,
        target_minor: 12,
        target_sys_platform: None,
        native_class_preparation: false,
        activation_arguments: &[],
        code_rebinding: super::transfer::CodeRebinding::Closed,
    };
    let mut evaluation = ModuleEvaluation::new(&tree, &table, &policy);
    let context = ModuleContext {
        module_name: Some("entry"),
        is_package: false,
    };
    let found = scan_unit(
        &tree,
        &table,
        &mut evaluation,
        &context,
        ScanUnit::Module,
        None,
    )
    .expect("a module unit");
    let [site] = found.sites.as_slice() else {
        panic!("expected one import site");
    };
    assert!(site.plan.requires_runtime);
    let [binding] = found.bindings.as_slice() else {
        panic!("expected one possible return binding");
    };
    assert_eq!(binding.alias, site.source);
    assert_eq!(binding.bases, ["a", "a.b"]);
}

#[test]
fn formatted_imports_read_proven_activation_arguments() {
    use super::premise::CallbackWritable;
    use super::scan::{ModuleContext, ScanUnit, scan_unit};
    use super::transfer::{ModuleEvaluation, UnitPolicy};

    let tree = tree_of("def load(leaf):\n    return __import__(f'x.{leaf}')\n", 12);
    let Node::Module { body } = tree.node(Tree::ROOT) else {
        panic!("expected a module");
    };
    let owner = body[0];
    let Node::FunctionDef { args, .. } = tree.node(owner) else {
        panic!("expected a function");
    };
    let Node::Arguments { args, .. } = tree.node(*args) else {
        panic!("expected function arguments");
    };
    let arguments = [(args[0], "y".into())];
    let table = super::table::module_table(&tree, TargetMinor::from_minor(12).unwrap());
    let context = ModuleContext {
        module_name: Some("entry"),
        is_package: false,
    };
    for (activation_arguments, expected) in [(&arguments[..], &["x.y"][..]), (&[][..], &[][..])] {
        let policy = UnitPolicy {
            callback: &CallbackWritable::ALL,
            canonical_imports: true,
            noncanonical_imports: &[],
            callback_member_writes: Default::default(),
            entry_invalid_members: Default::default(),
            normal_none_intrinsics: Default::default(),
            foreign_writes_builtins: false,
            target_minor: 12,
            target_sys_platform: None,
            native_class_preparation: false,
            activation_arguments,
            code_rebinding: super::transfer::CodeRebinding::Closed,
        };
        let mut evaluation = ModuleEvaluation::new(&tree, &table, &policy);
        let found = scan_unit(
            &tree,
            &table,
            &mut evaluation,
            &context,
            ScanUnit::Owner(owner),
            None,
        )
        .expect("a function unit");
        assert_eq!(found.imports, expected);
    }
}

#[test]
fn contextual_import_witnesses_keep_runtime_binding() {
    use super::premise::CallbackWritable;
    use super::scan::{ModuleContext, ScanUnit, scan_unit};
    use super::transfer::{ModuleEvaluation, UnitPolicy};

    let callback = CallbackWritable::ALL;
    let context = ModuleContext {
        module_name: Some("entry"),
        is_package: false,
    };
    for (body, expected) in [
        (
            "    if gate:\n        leaf = replacement\n    loaded = importlib.import_module(f'x.{leaf}')\n    [leaf for item in replacement]\n    return loaded\n",
            &["x.y"][..],
        ),
        (
            "    leaf = replacement\n    return importlib.import_module(f'x.{leaf}')\n",
            &[][..],
        ),
        (
            "    if gate:\n        leaf = other = replacement\n    return importlib.import_module(f'x.{leaf}.{other}')\n",
            &[][..],
        ),
    ] {
        let source = format!("import importlib\ndef load(leaf, other, gate, replacement):\n{body}");
        let tree = tree_of(&source, 12);
        let Node::Module { body } = tree.node(Tree::ROOT) else {
            panic!("expected a module");
        };
        let owner = body[1];
        let Node::FunctionDef { args, .. } = tree.node(owner) else {
            panic!("expected a function");
        };
        let Node::Arguments { args, .. } = tree.node(*args) else {
            panic!("expected function arguments");
        };
        let arguments = [(args[0], "y".into()), (args[1], "z".into())];
        let table = super::table::module_table(&tree, TargetMinor::from_minor(12).unwrap());
        let policy = UnitPolicy {
            callback: &callback,
            canonical_imports: true,
            noncanonical_imports: &[],
            callback_member_writes: Default::default(),
            entry_invalid_members: Default::default(),
            normal_none_intrinsics: Default::default(),
            foreign_writes_builtins: false,
            target_minor: 12,
            target_sys_platform: None,
            native_class_preparation: false,
            activation_arguments: &arguments,
            code_rebinding: super::transfer::CodeRebinding::Closed,
        };
        let mut evaluation = ModuleEvaluation::new(&tree, &table, &policy);
        let found = scan_unit(
            &tree,
            &table,
            &mut evaluation,
            &context,
            ScanUnit::Owner(owner),
            None,
        )
        .expect("a function unit");
        assert_eq!(found.imports, expected, "{source}");
        assert_eq!(found.sites.len(), 1, "{source}");
        assert!(found.sites[0].plan.requires_runtime, "{source}");
        assert!(found.sites[0].request.is_none(), "{source}");
        assert!(found.bindings.is_empty(), "{source}");
    }
}

/// A positional parameter the body observes only by string-literal tests
/// collapses to those literals (`ParameterLiteralPlan`): a positive test,
/// a terminal chain, a builtin exception's f-string message. A rebinding,
/// another load or a nested scope that names it keeps exact activations,
/// and a call into source code makes the message an observation.
#[test]
fn activation_partitions_follow_literal_tests() {
    use super::premise::CallbackWritable;
    use super::scan::{ModuleContext, ScanUnit, scan_unit};
    use super::transfer::{ModuleEvaluation, UnitPolicy};
    let cases: [(&str, &[Option<&[&str]>]); 6] = [
        (
            "def f(p, q):\n    if p == 'a':\n        return q\n    return 0\n",
            &[Some(&["a"]), None],
        ),
        (
            "def f(p):\n    if p in ('x', 'y'):\n        pass\n    elif p == 'z':\n        pass\n    else:\n        raise ValueError(f'bad {p}')\n    return p\n",
            &[Some(&["x", "y", "z"])],
        ),
        ("def f(p):\n    p = 1\n    return p\n", &[None]),
        ("def f(p):\n    return lambda: p\n", &[None]),
        (
            "def g(m):\n    return m\ndef f(p):\n    raise g(f'{p}')\n",
            &[None],
        ),
        ("f = lambda p: p == 'k'\n", &[Some(&["k"])]),
    ];
    for (source, expected) in cases {
        let tree = tree_of(source, 12);
        let table = super::table::module_table(&tree, TargetMinor::from_minor(12).unwrap());
        let callback = CallbackWritable::ALL;
        let unit = UnitPolicy {
            callback: &callback,
            canonical_imports: true,
            noncanonical_imports: &[],
            callback_member_writes: Default::default(),
            entry_invalid_members: Default::default(),
            normal_none_intrinsics: Default::default(),
            foreign_writes_builtins: false,
            target_minor: 12,
            target_sys_platform: None,
            native_class_preparation: false,
            activation_arguments: &[],
            code_rebinding: super::transfer::CodeRebinding::Closed,
        };
        // The `def f`, else the module's lambda.
        let nodes = tree.walk(Tree::ROOT);
        let owner = nodes
            .iter()
            .copied()
            .find(
                |&node| matches!(tree.node(node), Node::FunctionDef { name, .. } if &**name == "f"),
            )
            .or_else(|| {
                nodes
                    .iter()
                    .copied()
                    .find(|&node| matches!(tree.node(node), Node::Lambda { .. }))
            })
            .expect("an owner");
        let mut evaluation = ModuleEvaluation::new(&tree, &table, &unit);
        let context = ModuleContext {
            module_name: Some("m"),
            is_package: false,
        };
        let found = scan_unit(
            &tree,
            &table,
            &mut evaluation,
            &context,
            ScanUnit::Owner(owner),
            None,
        )
        .expect("an owner unit");
        let classes: Vec<Option<Vec<&str>>> = found.partitions[0]
            .1
            .iter()
            .map(|class| {
                class
                    .as_ref()
                    .map(|set| set.iter().map(|text| &**text).collect())
            })
            .collect();
        let expected: Vec<Option<Vec<&str>>> = expected
            .iter()
            .map(|class| class.map(<[&str]>::to_vec))
            .collect();
        assert_eq!(classes, expected, "{source}");
    }
}

/// Development harness for function units: every function-body expression
/// identity of each recorded single-body activation analysis
/// (`MOLT_BINDING_VECTORS`: `bindings.jsonl` plus `sources/`), per kind.
#[test]
#[ignore = "development harness over a scratch recording"]
fn function_facts_against_recorded_bindings() {
    use super::premise::CallbackWritable;
    use super::transfer::{ModuleEvaluation, UnitPolicy};
    let Ok(dir) = std::env::var("MOLT_BINDING_VECTORS") else {
        return;
    };
    let dir = PathBuf::from(dir);
    let text = std::fs::read_to_string(dir.join("bindings.jsonl")).expect("bindings.jsonl");
    let (mut units, mut total, mut agree) = (0usize, 0usize, 0usize);
    let mut by_kind: std::collections::BTreeMap<String, (usize, usize)> = Default::default();
    let mut shown = 0;
    for line in text.lines() {
        let record: serde_json::Value = serde_json::from_str(line).expect("a JSON line");
        let policy = &record["policy"];
        let Some(path) = policy["deferred_binding_path"]["$set"].as_array() else {
            continue;
        };
        if path.len() != 1
            || policy["activation_argument_values"]
                .as_array()
                .is_some_and(|values| !values.is_empty())
        {
            continue;
        }
        let owner = &path[0];
        let sha = record["source_sha256"].as_str().expect("a digest");
        let Ok(source) = std::fs::read_to_string(dir.join("sources").join(format!("{sha}.py")))
        else {
            continue;
        };
        let minor = policy["target_python"][1].as_u64().expect("a minor") as u8;
        let tree = tree_of(&source, minor);
        let Some(definition) = tree.walk(Tree::ROOT).into_iter().find(|&node| {
            let key = tree.source_key(node);
            serde_json::json!([
                key.line,
                key.col,
                key.end_line,
                key.end_col,
                key.kind.as_str()
            ]) == *owner
        }) else {
            continue;
        };
        let target = TargetMinor::from_minor(minor).expect("a supported minor");
        let mut table = super::table::module_table(&tree, target);
        let names = &mut table.names;
        let list = |value: &serde_json::Value, names: &mut Names| -> Option<Vec<cfg::NameId>> {
            value.as_array().map(|items| {
                items
                    .iter()
                    .map(|item| names.intern(item.as_str().expect("a name").into()))
                    .collect()
            })
        };
        let foreign = list(&policy["foreign_namespace_writes"], names);
        let universe = list(&policy["foreign_namespace_universe"]["$set"], names)
            .or_else(|| list(&policy["foreign_namespace_universe"], names));
        let own = list(&policy["own_namespace_writes"]["names"]["$set"], names)
            .or_else(|| list(&policy["own_namespace_writes"]["names"], names));
        let callback =
            CallbackWritable::from_premise(foreign.as_deref(), universe.as_deref(), own.as_deref());
        let noncanonical: Vec<String> = policy["noncanonical_imports"]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        let unit = UnitPolicy {
            callback: &callback,
            canonical_imports: policy["standard_imports_are_canonical"]
                .as_bool()
                .unwrap_or(true),
            noncanonical_imports: &noncanonical,
            callback_member_writes: mask_of(&policy["callback_member_writes"]),
            entry_invalid_members: mask_of(&policy["entry_invalid_members"]),
            normal_none_intrinsics: policy
                .get("normal_none_intrinsics")
                .map(mask_of)
                .unwrap_or_default(),
            foreign_writes_builtins: policy["foreign_namespace_writes"]
                .as_array()
                .is_some_and(|names| names.iter().any(|name| name == "__builtins__")),
            target_minor: minor,
            target_sys_platform: policy["target_sys_platform"].as_str(),
            native_class_preparation: policy["class_preparation"]
                == "PythonClassPreparation.MOLT_NATIVE",
            activation_arguments: &[],
            code_rebinding: super::transfer::CodeRebinding::Closed,
        };
        let recorded: HashMap<String, molt_python_identity::IdentityMask> = record["expressions"]
            .as_array()
            .expect("expressions")
            .iter()
            .map(|row| (row[0].to_string(), mask_of::<4>(&row[1])))
            .collect();
        units += 1;
        let mut evaluation = ModuleEvaluation::new(&tree, &table, &unit);
        for (node, identities) in evaluation.function_identities(definition) {
            let key = tree.source_key(node);
            let spelled = serde_json::json!([
                key.line,
                key.col,
                key.end_line,
                key.end_col,
                key.kind.as_str()
            ])
            .to_string();
            let Some(expected) = recorded.get(&spelled) else {
                continue;
            };
            total += 1;
            let entry = by_kind.entry(key.kind.as_str().to_owned()).or_default();
            entry.1 += 1;
            if *expected == identities {
                agree += 1;
                entry.0 += 1;
            } else if shown < 25 {
                shown += 1;
                eprintln!(
                    "{sha:.6} {spelled}: found {:?} expected {:?}",
                    identities.0, expected.0
                );
            }
        }
    }
    eprintln!("function units: {units}, identities agree {agree}/{total}");
    for (kind, (good, all)) in by_kind {
        if good != all {
            eprintln!("  {kind}: {good}/{all}");
        }
    }
}

#[test]
fn joining_literal_tuples_keeps_the_common_element_summary() {
    let tree = tree_of("values = [(1, 2), (3, 4)]", 12);
    let list = tree
        .walk(Tree::ROOT)
        .into_iter()
        .find(|&node| matches!(tree.node(node), Node::List { .. }))
        .expect("the list of tuple alternatives");
    let mut results = crate::facts::result::Results::new();
    let list_result = results.expression(&tree, list, None);
    let tuple = results.get(list_result).element.expect("a tuple element");
    let tuple = results.get(tuple);
    assert!(tuple.items.is_none());
    assert!(!tuple.recursively_stable);
}

#[test]
fn tuple_alternatives_keep_positional_source_call_origins() {
    use super::premise::CallbackWritable;
    use super::scan::{ModuleContext, ScanUnit, scan_unit};
    use super::transfer::{CodeRebinding, ModuleEvaluation, UnitPolicy};

    let tree = tree_of(
        "\
def use(left, right, sink, alternate, index):
    values = (left.first, right.first)
    if alternate:
        values = (left.second, right.second)
    sink(values[0])
    sink(values[-1])
    sink(values[index])
",
        12,
    );
    let table = super::table::module_table(&tree, TargetMinor::from_minor(12).unwrap());
    let policy = UnitPolicy {
        callback: &CallbackWritable::ALL,
        canonical_imports: true,
        noncanonical_imports: &[],
        callback_member_writes: Default::default(),
        entry_invalid_members: Default::default(),
        normal_none_intrinsics: Default::default(),
        foreign_writes_builtins: false,
        target_minor: 12,
        target_sys_platform: None,
        native_class_preparation: false,
        activation_arguments: &[],
        code_rebinding: CodeRebinding::Closed,
    };
    let context = ModuleContext {
        module_name: Some("entry"),
        is_package: false,
    };
    let Node::Module { body } = tree.node(Tree::ROOT) else {
        unreachable!();
    };
    let mut evaluation = ModuleEvaluation::new(&tree, &table, &policy);
    let scan = scan_unit(
        &tree,
        &table,
        &mut evaluation,
        &context,
        ScanUnit::Owner(body[0]),
        None,
    )
    .expect("a function scan");
    let receiver_origins = |receiver| {
        tree.walk(body[0])
            .into_iter()
            .filter_map(|node| match tree.node(node) {
                Node::Attribute { value, .. }
                    if matches!(
                        tree.node(*value), Node::Name { id, .. } if &**id == receiver
                    ) =>
                {
                    Some(tree.source_key(node))
                }
                _ => None,
            })
            .collect::<BTreeSet<_>>()
    };
    let left = receiver_origins("left");
    let right = receiver_origins("right");
    assert_eq!(left.len(), 2);
    assert_eq!(right.len(), 2);
    let selected: Vec<_> = scan
        .calls
        .iter()
        .map(|call| {
            let [(_, direct, exposed)] = call.arguments.as_slice() else {
                panic!("expected one source argument");
            };
            assert_eq!(direct, exposed);
            direct.iter().copied().collect::<BTreeSet<_>>()
        })
        .collect();
    assert_eq!(
        selected,
        [
            left.clone(),
            right.clone(),
            left.union(&right).copied().collect()
        ]
    );
}

#[test]
fn truth_conversion_clobbers_bindings_on_normal_and_exceptional_edges() {
    use super::premise::CallbackWritable;
    use super::transfer::{CodeRebinding, ModuleEvaluation, UnitPolicy};
    use crate::catalog_generated::OTHER_IDENTITY;
    use molt_python_identity::PythonIdentity;

    for (source, may_rebind) in [
        (
            "saved = __import__\nif gate:\n    pass\nafter = saved\n",
            true,
        ),
        (
            "saved = __import__\ntry:\n    if gate:\n        pass\nexcept:\n    after = saved\n",
            true,
        ),
        (
            "saved = __import__\nresult = not gate\nafter = saved\n",
            true,
        ),
        (
            "saved = __import__\ngate = 42\nif gate:\n    pass\nafter = saved\n",
            false,
        ),
        (
            "saved = __import__\nif not False:\n    pass\nafter = saved\n",
            false,
        ),
    ] {
        let tree = tree_of(source, 12);
        let table = super::table::module_table(&tree, TargetMinor::from_minor(12).unwrap());
        let policy = UnitPolicy {
            callback: &CallbackWritable::ALL,
            canonical_imports: true,
            noncanonical_imports: &[],
            callback_member_writes: Default::default(),
            entry_invalid_members: Default::default(),
            normal_none_intrinsics: Default::default(),
            foreign_writes_builtins: false,
            target_minor: 12,
            target_sys_platform: None,
            native_class_preparation: false,
            activation_arguments: &[],
            code_rebinding: CodeRebinding::Closed,
        };
        let saved_read = tree
            .walk(Tree::ROOT)
            .into_iter()
            .find(|&node| {
                matches!(tree.node(node), Node::Name { id, ctx: crate::tree::Ctx::Load } if &**id == "saved")
            })
            .expect("a saved binding read");
        let mut evaluation = ModuleEvaluation::new(&tree, &table, &policy);
        let identities = evaluation.identities(saved_read);
        if may_rebind {
            assert!(identities.intersects(OTHER_IDENTITY), "{source}");
        } else {
            assert_eq!(
                identities,
                PythonIdentity::BUILTINS_IMPORT.mask(),
                "{source}"
            );
        }
    }
}

#[test]
fn initializer_call_remains_exact_before_its_result_is_truth_tested() {
    let reached = run_program_fixture(
        &[
            (
                "entry",
                "def load():\n    import leaf\nif load():\n    pass\n",
            ),
            ("leaf", ""),
        ],
        &[ModuleId(0)],
        &[],
    )
    .unwrap();
    assert_eq!(
        reached[&ModuleId(0)].initializer.scan().local_calls.len(),
        1
    );
    assert!(reached.contains_key(&ModuleId(1)));
}

/// Scan the first function of `source` with the closed default policy.
fn scan_first_function(tree: &Tree) -> super::scan::UnitScan {
    use super::premise::CallbackWritable;
    use super::scan::{ModuleContext, ScanUnit, scan_unit};
    use super::transfer::{CodeRebinding, ModuleEvaluation, UnitPolicy};

    let table = super::table::module_table(tree, TargetMinor::from_minor(12).unwrap());
    let policy = UnitPolicy {
        callback: &CallbackWritable::ALL,
        canonical_imports: true,
        noncanonical_imports: &[],
        callback_member_writes: Default::default(),
        entry_invalid_members: Default::default(),
        normal_none_intrinsics: Default::default(),
        foreign_writes_builtins: false,
        target_minor: 12,
        target_sys_platform: None,
        native_class_preparation: false,
        activation_arguments: &[],
        code_rebinding: CodeRebinding::Closed,
    };
    let context = ModuleContext {
        module_name: Some("entry"),
        is_package: false,
    };
    let Node::Module { body } = tree.node(Tree::ROOT) else {
        unreachable!();
    };
    let mut evaluation = ModuleEvaluation::new(tree, &table, &policy);
    scan_unit(
        tree,
        &table,
        &mut evaluation,
        &context,
        ScanUnit::Owner(body[0]),
        None,
    )
    .expect("a function scan")
}

/// HF-1042: a value nested in itself once per iteration (`x = [x]`, the
/// tuple form, gettext's `_parse_expr`) used to grow one result level per
/// fixpoint round until `solve_values` gave up. Truncation at
/// `MAX_RESULT_HEIGHT` bounds the lattice; the cut keeps the entry value's
/// provenance, so the call after the loop still sees it.
#[test]
fn self_nesting_loop_values_converge_and_keep_provenance() {
    for (shape, body) in [
        ("list", "x = [x]"),
        ("tuple", "x = (x,)"),
        ("gettext", "x = (\"binop\", seed, x, other)"),
    ] {
        let source = format!(
            "\
def use(seed, other, sink, count):
    x = seed.first
    for _ in range(count):
        {body}
    sink(x)
"
        );
        let tree = tree_of(&source, 12);
        let entry = tree
            .walk(Tree::ROOT)
            .into_iter()
            .find(|&node| matches!(tree.node(node), Node::Attribute { .. }))
            .map(|node| tree.source_key(node))
            .expect("the entry attribute");
        let scan = scan_first_function(&tree);
        let sink = scan
            .calls
            .iter()
            .find(|call| call.arguments.len() == 1)
            .unwrap_or_else(|| panic!("{shape}: the sink call"));
        let (_, _, exposed) = &sink.arguments[0];
        assert!(
            exposed.contains(&entry),
            "{shape}: the entry value's origin reaches the sink"
        );
    }
}
