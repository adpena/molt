//! The expected texts are what CPython 3.15.2 gives `eval` for the same calls.

use super::evaluated_text::{
    EvaluatedTexts, InitialNames, MissCause, TextArguments, TextMode, evaluated_texts,
};
use super::program_texts::{indirect_reads, text_sites};
use super::tests::tree_of;
use crate::facts::result::Results;
use crate::tree::{Node, NodeId, Tree};

const BUILD: &str = r#"
import sys as _sys
from keyword import iskeyword as _iskeyword
def build(typename, field_names, *, rename=False):
    if isinstance(field_names, str):
        field_names = field_names.replace(',', ' ').split()
    field_names = list(map(str, field_names))
    typename = _sys.intern(str(typename))
    if rename:
        for index, name in enumerate(field_names):
            if not name.isidentifier() or _iskeyword(name) or name.startswith('_'):
                field_names[index] = f'_{index}'
    for name in [typename] + field_names:
        if type(name) is not str:
            raise TypeError
        if _iskeyword(name):
            raise ValueError
    field_names = tuple(map(_sys.intern, field_names))
    arg_list = ', '.join(field_names)
    if len(field_names) == 1:
        arg_list += ','
    return eval(f'lambda _cls, {arg_list}: ({arg_list}, {typename!r})', {})
"#;

/// The texts of `call`, the one call in its source, on the function `build`.
fn texts_of(module: &str, call: &str) -> EvaluatedTexts {
    let mut results = Results::new();
    let caller = tree_of(call, 15);
    let find = |tree: &Tree, wanted: fn(&Node) -> bool| {
        tree.walk(Tree::ROOT)
            .into_iter()
            .find(|&id| wanted(tree.node(id)))
            .expect("the source holds the node")
    };
    let call = find(&caller, |node| matches!(node, Node::Call { .. }));
    let Node::Call { args, keywords, .. } = caller.node(call) else {
        unreachable!()
    };
    let value = |results: &mut Results, node: NodeId| results.expression(&caller, node, None);
    let arguments = TextArguments {
        positional: args.iter().map(|&arg| value(&mut results, arg)).collect(),
        keywords: keywords
            .iter()
            .map(|&keyword| match caller.node(keyword) {
                Node::Keyword {
                    arg: Some(name),
                    value: node,
                } => (name.clone(), value(&mut results, *node)),
                _ => unreachable!(),
            })
            .collect(),
    };
    let tree = tree_of(module, 15);
    let function = find(
        &tree,
        |node| matches!(node, Node::FunctionDef { name, .. } if &**name == "build"),
    );
    evaluated_texts(
        &mut results,
        &tree,
        &InitialNames::of(&tree),
        function,
        &arguments,
    )
}

fn spellings(found: &EvaluatedTexts) -> Vec<&str> {
    found
        .texts
        .iter()
        .map(|(_, mode, text)| {
            assert_eq!(*mode, TextMode::Eval);
            text.as_utf8().expect("scalar text")
        })
        .collect()
}

#[test]
fn constant_arguments_give_the_texts_cpython_evaluates() {
    for (call, text) in [
        ("build('P', 'x y')", "lambda _cls, x, y: (x, y, 'P')"),
        ("build('P', 'x,y')", "lambda _cls, x, y: (x, y, 'P')"),
        ("build('P', ['x', 'y'])", "lambda _cls, x, y: (x, y, 'P')"),
        ("build('P', ('x',))", "lambda _cls, x,: (x,, 'P')"),
        ("build('P', '')", "lambda _cls, : (, 'P')"),
        (
            "build('P', '\u{e9}\u{3000}y')",
            "lambda _cls, \u{e9}, y: (\u{e9}, y, 'P')",
        ),
    ] {
        let found = texts_of(BUILD, call);
        assert_eq!(spellings(&found), [text], "{call}: {:?}", found.misses);
        assert!(found.misses.is_empty(), "{call}: {:?}", found.misses);
    }
}

/// `iskeyword` is unknown, so each field has two spellings.
#[test]
fn an_unknown_test_keeps_both_texts_up_to_the_limit() {
    let found = texts_of(BUILD, "build('P', 'a class _b', rename=True)");
    assert_eq!(found.texts.len(), 8);
    assert!(spellings(&found).contains(&"lambda _cls, a, _1, _2: (a, _1, _2, 'P')"));
    let found = texts_of(BUILD, "build('P', 'a b c d', rename=True)");
    assert!(found.texts.is_empty());
    assert_eq!(found.misses.len(), 1);
    assert_eq!(found.misses.first().unwrap().cause, MissCause::Texts);
}

/// Each construct that visits elements pays for them, nested ones too.
#[test]
fn work_over_known_elements_is_bounded() {
    for body in [
        "[[[a for a in s] for b in s] for c in s]",
        "[list(map(str, s)) for b in s for c in s]",
        "[[list(map(str, s)) for b in s] for c in s]",
        "[[len(list(enumerate(s))) for b in s] for c in s]",
        // 1,200 texts of 4,000 bytes: few values, many bytes.
        "[[s.replace('x', 'xxxxxxxxxx') for b in s] for c in 'abc']",
    ] {
        let module = format!("def build(s):\n x = {body}\n eval(s)\n");
        let call = format!("build({:?})", "x".repeat(400));
        let found = texts_of(&module, &call);
        let causes: Vec<_> = found.misses.iter().map(|miss| miss.cause).collect();
        if body.contains("for b in s for c") {
            // Two generators are one unknown value, so nothing is visited.
            assert!(causes.is_empty(), "{body}: {causes:?}");
        } else {
            assert_eq!(causes, [MissCause::Steps], "{body}");
            assert!(found.texts.is_empty(), "{body}");
        }
    }
}

/// An unknown argument, a callee that may change a list and a loop without an
/// end give no text, and each names its cause.
#[test]
fn a_text_that_is_not_known_is_a_miss() {
    for (module, call, cause) in [
        (BUILD, "build('P', fields)", MissCause::UnknownValue),
        (
            "def build(names):\n names = list(names)\n change(names)\n eval(names[0])\n",
            "build(['x'])",
            MissCause::UnknownValue,
        ),
        (
            "def build(x):\n while True: pass\n eval(x)\n",
            "build('1')",
            MissCause::Statement,
        ),
    ] {
        let found = texts_of(module, call);
        assert!(found.texts.is_empty(), "{call}");
        assert_eq!(
            found
                .misses
                .iter()
                .map(|miss| miss.cause)
                .collect::<Vec<_>>(),
            [cause],
            "{call}"
        );
    }
}

/// Each place that may give the builtin has a row, and a variable of a
/// function has none. A default is read outside its function.
#[test]
fn a_read_that_may_be_the_builtin_has_a_row() {
    use MissCause::{Indirect, Unproven};
    let causes = |source: &str| -> Vec<MissCause> {
        let tree = tree_of(source, 15);
        indirect_reads(&tree, &text_sites(&tree))
            .into_iter()
            .map(|(_, _, cause)| cause)
            .collect()
    };
    for (source, expected) in [
        (
            "import builtins\ngetattr(builtins, 'exec')('1')\n",
            vec![Unproven],
        ),
        (
            "import builtins\nbuiltins.__dict__['exec']('1')\n",
            vec![Unproven],
        ),
        ("exec('1')\nexec = print\n", vec![Unproven]),
        (
            "def f():\n global exec\n exec = print\nexec('1')\n",
            vec![Unproven],
        ),
        ("cursor.exec('1')\n", vec![Unproven]),
        ("def f(exec=exec): exec('1')\n", vec![Indirect]),
        ("exec = print\ndef f(exec): exec('1')\n", vec![]),
        (
            "exec = print\ndef f():\n def g(exec): pass\n exec('1')\n",
            vec![Unproven],
        ),
        ("compile('1', 'f', 'exec')\n", vec![]),
    ] {
        assert_eq!(causes(source), expected, "{source}");
    }
}
