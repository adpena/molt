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

use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;

use super::cfg::{self, BlockId, Cfg, Event, Names, Var};
use super::scope::{ScopeId, ScopeTree, Storage};
use super::ssa::{self, EventRef, Ssa, ValueDef, ValueId};
use crate::tree::{Node, Tree};
use crate::{TargetMinor, canonical, lexical, lower, parse_module};

fn tree_of(source: &str, minor: u8) -> Tree {
    let target = TargetMinor::from_minor(minor).expect("a supported minor");
    let parsed = parse_module(source, target).expect("the source parses");
    let mut tree = lower::lower_module(parsed.parsed.syntax(), source);
    canonical::canonicalize(&mut tree);
    tree
}

fn scopes_of(tree: &Tree, minor: u8) -> ScopeTree {
    let target = TargetMinor::from_minor(minor).expect("a supported minor");
    let (future, eager) = lexical::module_annotation_execution(tree, target);
    ScopeTree::build(tree, eager, future)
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
            for &operand in operands {
                ssa_atoms(ssa, operand, out, seen);
            }
        }
        ValueDef::Clobber { prev, .. } => {
            out.insert(Atom::Clobbered);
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
            flow(handler, &start, &mut work);
        }
    }
    reads
}

/// Every read's SSA atoms equal its reaching definitions.
fn assert_ssa_matches_dataflow(source: &str, minor: u8, label: &str) -> usize {
    let tree = tree_of(source, minor);
    let scopes = scopes_of(&tree, minor);
    let mut checked = 0;
    for index in 0..scopes.scopes.len() {
        let mut names = Names::default();
        let graph = cfg::build(&tree, &scopes, ScopeId(index as u32), &mut names);
        let form = ssa::build(&graph);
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
    let form = ssa::build(&graph);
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
            let mut tree = lower::lower_module(parsed.parsed.syntax(), source);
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
            blocks += graph.cfg.blocks.len();
            values += graph.ssa.values.len();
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
