//! Tests of part 1's scope tree, graphs and SSA.
//!
//! Two oracles:
//!
//! - hand-written expectations for the Python semantics each graph must
//!   encode (which definitions reach each read), written from the language
//!   reference, not from the builder;
//! - an independent reaching-definitions analysis (iterative set dataflow
//!   at event granularity) over the same graphs, which every SSA form must
//!   agree with, run over every scope of the basic differential programs.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::PathBuf;

use super::cfg::{self, BlockId, Cfg, Event, Var};
use super::premise::ANY_CALLBACK_WITHOUT_STORES;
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
    ScopeTree::build(
        tree,
        tree.symbol_table().unwrap().clone(),
        lexical::module_annotation_execution(tree, target),
    )
}

pub(super) fn run_program_fixture(
    sources: &[(&str, &str)],
    roots: &[ModuleId],
    activation_arguments: &[(crate::tree::NodeId, Box<str>)],
) -> Result<BTreeMap<ModuleId, ModuleDiscovery>, ProgramInputError> {
    run_program_fixture_with_callback(
        sources,
        roots,
        activation_arguments,
        &super::premise::CallbackWritable::ALL,
    )
}

pub(super) fn run_program_fixture_with_callback(
    sources: &[(&str, &str)],
    roots: &[ModuleId],
    activation_arguments: &[(crate::tree::NodeId, Box<str>)],
    callback: &super::premise::CallbackWritable,
) -> Result<BTreeMap<ModuleId, ModuleDiscovery>, ProgramInputError> {
    use super::program::{ProgramModule, ProgramSource, SourceIdentity, discover_program};
    use super::scan::ModuleContext;
    use super::transfer::{CodeRebinding, UnitEntry, UnitPolicy};
    use std::sync::Arc;

    let target = TargetMinor::from_minor(12).unwrap();
    let revisions: Vec<_> = sources
        .iter()
        .map(|(_, text)| Arc::new(ProgramSource::parse(text, target).unwrap()))
        .collect();
    // Each module states its own initializer stores, as production does.
    let callbacks: Vec<_> = revisions
        .iter()
        .map(|source| {
            let own = crate::namespace_summary::namespace_summary(source.tree(), None, target);
            callback
                .clone()
                .with_initializer_writes(&source.table().names, &own.initializer_writes)
        })
        .collect();
    let policies = callbacks.iter().map(|callback| UnitPolicy {
        callback,
        canonical_imports: true,
        noncanonical_imports: &[],
        callback_member_writes: Default::default(),
        entry_invalid_members: Default::default(),
        foreign_writes_builtins: false,
        target_minor: 12,
        target_sys_platform: None,
        entry: UnitEntry::MODULE,
        native_class_preparation: false,
        activation_arguments,
        code_rebinding: CodeRebinding::Closed,
    });
    let policies: Vec<_> = policies.collect();
    let modules: Vec<_> = sources
        .iter()
        .zip(&revisions)
        .zip(&policies)
        .map(|((&(name, _), source), policy)| ProgramModule {
            identity: SourceIdentity::Module(name),
            source,
            context: ModuleContext {
                module_name: Some(name),
                is_package: false,
            },
            policy,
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
    use super::transfer::{CodeRebinding, UnitEntry, UnitPolicy, module_expression_identities};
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
    let callback =
        CallbackWritable::from_premise(Some(&[]), None, Some(&[])).without_initializer_writes();
    let policy = UnitPolicy {
        callback: &callback,
        canonical_imports: true,
        noncanonical_imports: &[],
        callback_member_writes: Default::default(),
        entry_invalid_members: Default::default(),
        foreign_writes_builtins: false,
        target_minor: target.minor(),
        target_sys_platform: None,
        entry: UnitEntry::MODULE,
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

/// Carry `state` through the events of `block` and record what each read sees.
/// Did an effect run, which can raise after it changed a variable?
fn run_block(
    cfg: &Cfg,
    block: BlockId,
    state: &mut State,
    reads: &mut HashMap<EventRef, BTreeSet<Atom>>,
) -> bool {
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
    raising_effect
}

/// Reaching definitions by iterative dataflow: the independent oracle. A block
/// that no path enters starts with no definition and gives none to another.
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
        let raising_effect = run_block(cfg, block, &mut state, &mut reads);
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
    for (index, start) in entry_states.iter().enumerate() {
        if start.is_none() {
            let mut state = vars.iter().map(|var| (*var, BTreeSet::new())).collect();
            run_block(cfg, BlockId(index as u32), &mut state, &mut reads);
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
    let mut graphs = cfg::ModuleGraphs::new(&tree, &scopes);
    for index in 0..scopes.scopes.len() {
        let graph = graphs.build(ScopeId(index as u32));
        let form = ssa::build(&tree, &graph);
        ssa::assert_program_order(&graph, &form);
        assert_captured_bindings(&graph, &form, label, index);
        let oracle = reaching(&graph);
        for (at, value) in &form.reads {
            let mut atoms = BTreeSet::new();
            ssa_atoms(&form, *value, &mut atoms, &mut BTreeSet::new());
            assert_eq!(
                atoms,
                oracle[at],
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
    let mut builder = cfg::ModuleGraphs::new(&tree, &scopes);
    let graph = builder.build(scope);
    let mut names = builder.into_names();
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
        return len(seen)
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
    let at = |line, name: &str| {
        let rows: Vec<_> = scopes
            .symbols()
            .occurrences()
            .filter(|&(node, _, text)| {
                text == name && tree.position(node).is_some_and(|pos| pos.line == line)
            })
            .map(|(node, _, _)| scopes.resolve(node))
            .collect();
        assert!(!rows.is_empty());
        assert!(rows.iter().all(|storage| *storage == rows[0]));
        rows[0]
    };
    assert_eq!(at(3, "seen"), Storage::Cell(outer));
    assert_eq!(at(10, "plain"), Storage::Fast);
    assert_eq!(at(8, "seen"), Storage::Cell(outer));
    assert_eq!(at(7, "counter"), Storage::Global);
    assert_eq!(at(9, "len"), Storage::Global);
    assert_eq!(scopes.resolve(Tree::ROOT), Storage::UnresolvedOwner);
    assert_eq!(at(1, "counter"), Storage::Global);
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
        let parameter = scopes
            .symbols()
            .occurrences()
            .find(|&(node, _, _)| matches!(tree.node(node), Node::Arg { .. }))
            .unwrap()
            .0;
        assert_eq!(scopes.resolve(parameter), expected, "{expression}");
    }
}

#[test]
fn a_class_body_reads_its_namespace_then_the_globals() {
    let tree = tree_of(
        "conv=int\ndef f(conv):\n    class C:\n        conv=conv\n        def m(self,s):return conv(s)\n    return C\n",
        15,
    );
    let table = super::table::module_table(&tree, TargetMinor::from_minor(15).unwrap());
    let Node::Module { body } = tree.node(Tree::ROOT) else {
        unreachable!()
    };
    let function = table.scopes.scope_of(body[1]).unwrap();
    let Node::FunctionDef { body, .. } = tree.node(body[1]) else {
        unreachable!()
    };
    let class_binding = table.names.find("C").unwrap();
    assert_eq!(
        table.resolution.get(body[0]),
        super::resolved::Resolved::Local {
            owner: function,
            name: class_binding
        }
    );
    let captured: HashSet<_> = table.graphs[function.index()]
        .cfg()
        .blocks
        .iter()
        .flat_map(|block| &block.events)
        .filter_map(|event| match event {
            Event::Read { node, var }
                if *node == body[0] && table.names.get(var.name) == "conv" =>
            {
                Some(var.storage)
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        captured,
        HashSet::from([Storage::Cell(function), Storage::Global])
    );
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
    let reads: Vec<_> = scopes
        .symbols()
        .occurrences()
        .filter(|&(node, _, name)| {
            name == "y"
                && matches!(
                    tree.node(node),
                    Node::Name {
                        ctx: crate::Ctx::Load,
                        ..
                    }
                )
        })
        .map(|(node, _, _)| scopes.resolve(node))
        .collect();
    assert_eq!(reads, [Storage::ClassNamespace; 2]);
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
    // So it is when an exception or a jump leaves the handler. The name of the
    // handler on line 5 never reaches the read. Each path out has its own delete:
    // `return g()` has two, because the call can raise before the return.
    let (one, two) = (&["del5", "entry"][..], &["del5", "del5", "entry"][..]);
    for (source, expected) in [
        (
            "def f(g):\n    try:\n        try:\n            g()\n        except KeyError as error:\n            raise ValueError\n    except ValueError:\n        pass\n    return error\n",
            one,
        ),
        (
            "def f(g):\n    try:\n        try:\n            g()\n        except KeyError as error:\n            return g()\n    finally:\n        print(error)\n",
            two,
        ),
        (
            "def f(g):\n    for item in g:\n        try:\n            g()\n        except KeyError as error:\n            break\n    return error\n",
            one,
        ),
    ] {
        assert_eq!(
            reaching_lines(source, Some("f"), "error"),
            lines(&[expected]),
            "{source}"
        );
    }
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
fn ssa_agrees_with_reaching_definitions_on_the_python_tree() {
    // The differential programs of the language. They have each statement that
    // binds, deletes or jumps.
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/differential/basic");
    let mut paths = Vec::new();
    let mut stack = vec![root];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).expect("a directory").flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|ext| ext == "py") {
                paths.push(path);
            }
        }
    }
    let check = |paths: &[PathBuf]| {
        let target = TargetMinor::from_minor(12).expect("3.12");
        let (mut files, mut reads, mut failed) = (0, 0, Vec::new());
        for path in paths {
            let source = std::fs::read_to_string(path).expect("a source");
            // Some programs need the syntax of a later version.
            if parse_module(&source, target).is_err() {
                continue;
            }
            files += 1;
            let label = path.display().to_string();
            // One run names each file that fails.
            let run = || assert_ssa_matches_dataflow(&source, 12, &label);
            match std::panic::catch_unwind(run) {
                Ok(checked) => reads += checked,
                Err(_) => failed.push(label),
            }
        }
        (files, reads, failed)
    };
    let workers = std::thread::available_parallelism().map_or(1, usize::from);
    let (files, reads, failed) = std::thread::scope(|scope| {
        let parts = paths.chunks(paths.len().div_ceil(workers).max(1));
        let runs: Vec<_> = parts.map(|part| scope.spawn(|| check(part))).collect();
        runs.into_iter().fold((0, 0, Vec::new()), |mut sum, run| {
            let part = run.join().expect("the sources open");
            sum.2.extend(part.2);
            (sum.0 + part.0, sum.1 + part.1, sum.2)
        })
    });
    assert!(
        failed.is_empty(),
        "{} files fail: {failed:#?}",
        failed.len()
    );
    assert!(files > 1_000, "the corpus holds the programs ({files})");
    assert!(reads > 100_000, "the corpus exercises many reads ({reads})");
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
    use super::transfer::{ModuleEvaluation, UnitEntry, UnitPolicy};
    let cases: [(&str, CallbackWritable, &[&str]); 13] = [
        (
            "from typing import TYPE_CHECKING\nif TYPE_CHECKING:\n    import a\nelse:\n    import b\n",
            ANY_CALLBACK_WITHOUT_STORES.clone(),
            &["typing", "typing.TYPE_CHECKING", "b"],
        ),
        (
            "import typing as t\nif t.TYPE_CHECKING:\n    import a\nimport c\n",
            ANY_CALLBACK_WITHOUT_STORES.clone(),
            &["typing", "c"],
        ),
        (
            "import typing\nclass K:\n    if typing.TYPE_CHECKING:\n        import a\n    import d\n",
            ANY_CALLBACK_WITHOUT_STORES.clone(),
            &["typing", "d"],
        ),
        // `__import__` imports its name and each fromlist child; a starred
        // operand leaves the binding to run time.
        (
            "m = __import__(\"a.b\", None, None, (\"C\",), 0)\nn = __import__(*names)\n",
            ANY_CALLBACK_WITHOUT_STORES.clone(),
            &["a.b", "a.b.C"],
        ),
        (
            "import importlib\nimportlib.import_module(\"x.y\")\n",
            ANY_CALLBACK_WITHOUT_STORES.clone(),
            &["importlib", "x.y"],
        ),
        (
            "import importlib\nimportlib.import_module(f\"x.{'y'!s}\")\n",
            ANY_CALLBACK_WITHOUT_STORES.clone(),
            &["importlib", "x.y"],
        ),
        (
            "import importlib\nimportlib.import_module(f\"x.{'y'!r}\")\n",
            ANY_CALLBACK_WITHOUT_STORES.clone(),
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
            ANY_CALLBACK_WITHOUT_STORES.clone(),
            &["guard", "active", "default", "tail"],
        ),
        // A call in a function body does not run at module init.
        (
            "def f():\n    __import__(\"z\")\n",
            ANY_CALLBACK_WITHOUT_STORES.clone(),
            &[],
        ),
        // A nonempty tuple of exception types can still fail to match.
        (
            "try:\n    opaque()\nexcept (KeyError, IndexError):\n    import first\nexcept ValueError:\n    import second\n",
            ANY_CALLBACK_WITHOUT_STORES.clone(),
            &["first", "second"],
        ),
        // A later package write cannot retroactively redirect an earlier import.
        (
            "__package__ = 'first'\nfrom . import x\n__package__ = 'second'\nfrom . import y\n",
            ANY_CALLBACK_WITHOUT_STORES.clone(),
            &["first", "first.x", "second", "second.y"],
        ),
        // Before any callback the loader's `__package__` holds.
        (
            "from . import x\n",
            ANY_CALLBACK_WITHOUT_STORES.clone(),
            &["p", "p.x"],
        ),
        // After an import that may run code, an open premise loses it; the
        // lexical candidates remain as witnesses.
        (
            "import other\nfrom . import x\n",
            ANY_CALLBACK_WITHOUT_STORES.clone(),
            &["other", "p", "p.x"],
        ),
    ];
    // Even without a read, replacement must observe the declaration in
    // the module dictionary. Ordinary imports keep their cell eligibility.
    for (statement, line) in [
        ("lazy import absent", 2),
        ("lazy from absent import item", 2),
        ("import absent", 0),
    ] {
        let tree = tree_of(&format!("value = 1\n{statement}\n"), 15);
        let summary = crate::namespace_summary::namespace_summary(&tree, None, TargetMinor::Py315);
        assert_eq!(summary.own_namespace_line, line, "{statement}");
    }
    // A lazy declaration cannot prune a branch on the provider's current value.
    let deferred: [(&str, CallbackWritable, &[&str]); 4] = [
        // Reading the deferred binding may run the provider after the
        // assignment. Its initializer can set the importing module's flag.
        (
            "lazy import writer\nenabled = False\nalias = writer\nif enabled:\n    import required\n",
            ANY_CALLBACK_WITHOUT_STORES.clone(),
            &["writer", "required"],
        ),
        (
            "lazy from writer import member as trigger\nenabled = False\nalias = trigger\nif enabled:\n    import required\n",
            ANY_CALLBACK_WITHOUT_STORES.clone(),
            &["writer", "writer.member", "required"],
        ),
        (
            "lazy from typing import TYPE_CHECKING\nif TYPE_CHECKING:\n    import a\nelse:\n    import b\n",
            ANY_CALLBACK_WITHOUT_STORES.clone(),
            &["typing", "typing.TYPE_CHECKING", "a", "b"],
        ),
        (
            "lazy import typing as t\nif t.TYPE_CHECKING:\n    import a\nimport c\n",
            ANY_CALLBACK_WITHOUT_STORES.clone(),
            &["typing", "a", "c"],
        ),
    ];
    for (minor, (source, callback, expected)) in cases
        .into_iter()
        .map(|case| (12, case))
        .chain(deferred.into_iter().map(|case| (15, case)))
    {
        let tree = tree_of(source, minor);
        let table = super::table::module_table(&tree, TargetMinor::from_minor(minor).unwrap());
        let unit = UnitPolicy {
            callback: &callback,
            canonical_imports: true,
            noncanonical_imports: &[],
            callback_member_writes: Default::default(),
            entry_invalid_members: Default::default(),
            foreign_writes_builtins: false,
            target_minor: minor,
            target_sys_platform: None,
            entry: UnitEntry::MODULE,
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
    use super::transfer::{CodeRebinding, ModuleEvaluation, UnitEntry, UnitPolicy};

    let known = |names: &[&str]| Known(names.iter().copied().map(Box::<str>::from).collect());
    let cases = [
        (
            "__all__ = names()\n",
            Unknown(NonliteralOrObservableAssignment),
        ),
        (
            "a=1\nb=2\n[(__all__ := ['a']) for _ in [1]]",
            Unknown(NonliteralOrConditionalBinding),
        ),
        (
            "__all__ = ['a']\ncommit(globals())",
            Unknown(ObservableNamespace),
        ),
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
        let callback = super::premise::CallbackWritable::from_premise(Some(&[]), None, Some(&[]))
            .without_initializer_writes();
        let policy = UnitPolicy {
            callback: &callback,
            canonical_imports: true,
            noncanonical_imports: &[],
            callback_member_writes: Default::default(),
            entry_invalid_members: Default::default(),
            foreign_writes_builtins: false,
            target_minor: 15,
            target_sys_platform: Some("darwin"),
            entry: UnitEntry::MODULE,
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
    use super::transfer::{CodeRebinding, ModuleEvaluation, UnitEntry, UnitPolicy};

    let examples = [
        (
            "machinery = __import__('importlib.machinery', fromlist=('ModuleSpec',))",
            None,
            true,
        ),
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
        let callback = super::premise::CallbackWritable::from_premise(Some(&[]), None, Some(&[]))
            .without_initializer_writes();
        let policy = UnitPolicy {
            callback: &callback,
            canonical_imports: true,
            noncanonical_imports: &[],
            callback_member_writes: Default::default(),
            entry_invalid_members: Default::default(),
            foreign_writes_builtins: false,
            target_minor: 12,
            target_sys_platform: None,
            entry: UnitEntry::MODULE,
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
    use super::scan::{
        ImportGlobals, ImportGlobalsState, ImportRequestKind, MetadataValue, ModuleContext,
        ScanUnit, scan_unit,
    };
    use super::transfer::{ModuleEvaluation, UnitEntry, UnitPolicy};

    let tree = tree_of(
        "def owner(receiver):\n    receiver.lookup('empty', {})\n    receiver.lookup('a.b', {}, None, unknown)\n    receiver.lookup('c.d', **opts)\n    receiver.lookup('e.f', *args, level=0)\n    receiver.lookup('irrelevant', {'key': 1})\n    receiver.lookup('metadata', {'__package__': 'old', '__name__': None, '__spec__': None, '__path__': [], '__package__': 'new'})\n",
        12,
    );
    let table = super::table::module_table(&tree, TargetMinor::from_minor(12).unwrap());
    let owner = tree
        .walk(Tree::ROOT)
        .into_iter()
        .find(|&node| matches!(tree.node(node), Node::FunctionDef { .. }))
        .unwrap();
    let policy = UnitPolicy {
        callback: &ANY_CALLBACK_WITHOUT_STORES,
        canonical_imports: true,
        noncanonical_imports: &[],
        callback_member_writes: Default::default(),
        entry_invalid_members: Default::default(),
        foreign_writes_builtins: false,
        target_minor: 12,
        target_sys_platform: None,
        entry: UnitEntry::MODULE,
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
    let open = scan
        .call_imports
        .iter()
        .find(|row| row.site.owner_plan.modules == ["a.b"] && row.site.plan.requires_runtime)
        .expect("an unknown fromlist cannot prove an empty fromlist");
    assert!(open.site.request.is_none() && open.site.plan.requires_runtime_execution);
    assert_eq!(open.returned_modules, ["a", "a.b"]);
    for (name, root, expanded_level) in [("c.d", "c", true), ("e.f", "e", false)] {
        let row = scan
            .call_imports
            .iter()
            .find(|row| {
                row.identities
                    .intersects(molt_python_identity::PythonIdentity::BUILTINS_IMPORT.mask())
                    && row.site.owner_plan.modules == [name]
            })
            .unwrap();
        assert!(row.site.request.is_none() && row.site.plan.requires_runtime);
        assert_eq!(row.site.owner_plan.requires_runtime, expanded_level);
        assert_eq!(row.returned_modules, [root, name]);
    }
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
    use super::transfer::{ModuleEvaluation, UnitEntry, UnitPolicy};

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
            CallbackWritable::from_premise(Some(&[]), None, Some(&[])).without_initializer_writes(),
            &["p", "p.x"][..],
            &[][..],
            false,
        ),
        (
            CallbackWritable::from_premise(Some(&[spec]), None, Some(&[]))
                .without_initializer_writes(),
            &["p", "p.x"][..],
            &[][..],
            true,
        ),
        // An unknown package leaves resolution to the loader; the lexical
        // package's candidates still enter the image as witnesses.
        (
            ANY_CALLBACK_WITHOUT_STORES.clone(),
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
            foreign_writes_builtins: false,
            target_minor: 12,
            target_sys_platform: None,
            entry: UnitEntry::MODULE,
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
    use super::scan::{ModuleContext, ScanUnit, scan_unit};
    use super::transfer::{ModuleEvaluation, UnitEntry, UnitPolicy};

    let tree = tree_of("result = __import__('a.b', fromlist=external)\n", 12);
    let table = super::table::module_table(&tree, TargetMinor::from_minor(12).unwrap());
    let policy = UnitPolicy {
        callback: &ANY_CALLBACK_WITHOUT_STORES,
        canonical_imports: true,
        noncanonical_imports: &[],
        callback_member_writes: Default::default(),
        entry_invalid_members: Default::default(),
        foreign_writes_builtins: false,
        target_minor: 12,
        target_sys_platform: None,
        entry: UnitEntry::MODULE,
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
    use super::scan::{ModuleContext, ScanUnit, scan_unit};
    use super::transfer::{ModuleEvaluation, UnitEntry, UnitPolicy};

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
            callback: &ANY_CALLBACK_WITHOUT_STORES,
            canonical_imports: true,
            noncanonical_imports: &[],
            callback_member_writes: Default::default(),
            entry_invalid_members: Default::default(),
            foreign_writes_builtins: false,
            target_minor: 12,
            target_sys_platform: None,
            entry: UnitEntry::MODULE,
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
    use super::scan::{ModuleContext, ScanUnit, scan_unit};
    use super::transfer::{ModuleEvaluation, UnitEntry, UnitPolicy};

    let callback = ANY_CALLBACK_WITHOUT_STORES.clone();
    let context = ModuleContext {
        module_name: Some("entry"),
        is_package: false,
    };
    for (body, expected) in [
        (
            "    if gate:\n        leaf = replacement\n    return importlib.import_module(f'.{leaf}', 'pkg')\n",
            &["pkg.y"][..],
        ),
        (
            "    if gate:\n        leaf = replacement\n    return __import__(leaf, fromlist=['child'])\n",
            &["y", "y.child"][..],
        ),
        (
            "    if gate:\n        leaf = replacement\n    loaded = importlib.import_module(f'x.{leaf}')\n    [leaf for item in replacement]\n    return loaded\n",
            &["x.y"][..],
        ),
        (
            "    if gate:\n        leaf = replacement\n    return __import__(f'x.{leaf}', fromlist=['part'])\n",
            &["x.y", "x.y.part"][..],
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
            foreign_writes_builtins: false,
            target_minor: 12,
            target_sys_platform: None,
            entry: UnitEntry::MODULE,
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
    use super::scan::{ModuleContext, ScanUnit, scan_unit};
    use super::transfer::{ModuleEvaluation, UnitEntry, UnitPolicy};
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
        let callback = ANY_CALLBACK_WITHOUT_STORES.clone();
        let unit = UnitPolicy {
            callback: &callback,
            canonical_imports: true,
            noncanonical_imports: &[],
            callback_member_writes: Default::default(),
            entry_invalid_members: Default::default(),
            foreign_writes_builtins: false,
            target_minor: 12,
            target_sys_platform: None,
            entry: UnitEntry::MODULE,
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
    use super::scan::{ModuleContext, ScanUnit, scan_unit};
    use super::transfer::{CodeRebinding, ModuleEvaluation, UnitEntry, UnitPolicy};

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
        callback: &ANY_CALLBACK_WITHOUT_STORES,
        canonical_imports: true,
        noncanonical_imports: &[],
        callback_member_writes: Default::default(),
        entry_invalid_members: Default::default(),
        foreign_writes_builtins: false,
        target_minor: 12,
        target_sys_platform: None,
        entry: UnitEntry::MODULE,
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
    use super::transfer::{CodeRebinding, ModuleEvaluation, UnitEntry, UnitPolicy};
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
            callback: &ANY_CALLBACK_WITHOUT_STORES,
            canonical_imports: true,
            noncanonical_imports: &[],
            callback_member_writes: Default::default(),
            entry_invalid_members: Default::default(),
            foreign_writes_builtins: false,
            target_minor: 12,
            target_sys_platform: None,
            entry: UnitEntry::MODULE,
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
    use super::scan::{ModuleContext, ScanUnit, scan_unit};
    use super::transfer::{CodeRebinding, ModuleEvaluation, UnitEntry, UnitPolicy};

    let table = super::table::module_table(tree, TargetMinor::from_minor(12).unwrap());
    let policy = UnitPolicy {
        callback: &ANY_CALLBACK_WITHOUT_STORES,
        canonical_imports: true,
        noncanonical_imports: &[],
        callback_member_writes: Default::default(),
        entry_invalid_members: Default::default(),
        foreign_writes_builtins: false,
        target_minor: 12,
        target_sys_platform: None,
        entry: UnitEntry::MODULE,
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
