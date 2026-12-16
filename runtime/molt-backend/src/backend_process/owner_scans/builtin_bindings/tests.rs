use super::*;
use molt_discovery::TargetMinor;
use molt_discovery::closed_world::program::ProgramSource;
use molt_discovery::namespace_summary::namespace_summary;
use molt_python_identity::{PythonIdentity, PythonMember};

struct Module {
    name: &'static str,
    source: ProgramSource,
    own: Option<Vec<Box<str>>>,
    initial: InitializerBuiltinWrites,
    writes: Box<[NamedWrite]>,
    foreign: Vec<Box<str>>,
    code_rebinding: bool,
}

fn module(name: &'static str, text: &str, foreign: &[&str], code_rebinding: bool) -> Module {
    let target = TargetMinor::from_minor(15).unwrap();
    let source = ProgramSource::parse(text, target).unwrap();
    let summary = namespace_summary(source.tree(), None, target);
    Module {
        name,
        own: summary
            .own_names
            .as_ref()
            .map(|own| own.iter().cloned().collect()),
        initial: summary.initializer_builtin_writes,
        writes: builtin_writes(&summary),
        source,
        foreign: foreign.iter().copied().map(Into::into).collect(),
        code_rebinding,
    }
}

/// Each refusal names its first writer; a load no writer reaches keeps its
/// builtin. The member mask is the premise's whole-program `member_writes`.
#[test]
fn each_builtin_load_names_its_identity_or_first_writer() {
    let program = [
        module(
            "app",
            "sorted = list\n\
             def f(x):\n    global repr\n    repr = str\n    \
             return len(x), print(x), sorted(x), open(x), range(x)\n",
            &["print"],
            false,
        ),
        module(
            "w",
            "import app\nimport builtins\napp.print = None\nbuiltins.open = None\n",
            &[],
            false,
        ),
        module("star", "from os import *\nlen(())\n", &[], false),
        module(
            "immediate",
            "globals()['len'] = fake\nglobals().update(abs=fake)\nlen(x), abs(x), range(x)\n",
            &[],
            false,
        ),
        module("open", "globals()[key] = fake\nlen(x)\n", &[], false),
        module(
            "prepared",
            "class C:\n    def print(ns): ns['len'] = fake\n    print(globals())\nlen(())\n",
            &[],
            false,
        ),
        module(
            "dispatch",
            "isinstance(globals(), policy)\nlen(())\n",
            &[],
            false,
        ),
        module(
            "forwarded",
            "def check(ns): isinstance(ns, policy)\ncheck(globals())\nlen(())\n",
            &[],
            false,
        ),
        module("rebound", "len(())\n", &[], true),
    ];
    let members = PythonMember::BUILTINS_OPEN.mask();
    let inputs = program
        .iter()
        .map(|module| ModuleInputs {
            name: module.name,
            table: module.source.table(),
            own_writes: module.own.as_deref(),
            foreign_writes: Some(module.foreign.as_slice()),
            code_rebinding: module.code_rebinding,
            members,
            initializer_builtin_writes: module.initial,
            writes: &module.writes,
        })
        .collect::<Vec<_>>();
    use std::collections::BTreeMap;
    let modules: BTreeMap<_, _> = inputs
        .iter()
        .map(|m| {
            (
                m.name,
                module_builtins(m, &inputs)
                    .map(|(name, identity, check)| (name, check.map(|()| identity)))
                    .collect::<BTreeMap<_, _>>(),
            )
        })
        .collect();
    let app = &modules["app"];
    let writer = |writer: &str| Some(Box::<str>::from(writer));
    assert_eq!(app["len"], Ok(PythonIdentity::BUILTIN_LEN));
    assert_eq!(app["range"], Ok(PythonIdentity::BUILTIN_RANGE));
    assert_eq!(app["sorted"], Err(BuiltinWriter::ModuleBinding));
    assert_eq!(app["repr"], Err(BuiltinWriter::ModuleBinding));
    assert_eq!(
        app["print"],
        Err(BuiltinWriter::ForeignWrite {
            writer: writer("w"),
            line: 3
        })
    );
    assert_eq!(
        app["open"],
        Err(BuiltinWriter::BuiltinsWrite {
            writer: writer("w"),
            line: 4
        })
    );
    assert_eq!(
        modules["star"]["len"],
        Err(BuiltinWriter::StarImport { line: 1 })
    );
    assert_eq!(modules["rebound"]["len"], Err(BuiltinWriter::CodeRebinding));
    assert_eq!(
        modules["immediate"]["len"],
        Err(BuiltinWriter::ModuleBinding)
    );
    assert_eq!(
        modules["immediate"]["abs"],
        Err(BuiltinWriter::ModuleBinding)
    );
    assert_eq!(
        modules["immediate"]["range"],
        Ok(PythonIdentity::BUILTIN_RANGE)
    );
    assert_eq!(modules["open"]["len"], Err(BuiltinWriter::ComputedOwnWrite));
    for writer in ["prepared", "dispatch", "forwarded"] {
        assert_eq!(modules[writer]["len"], Err(BuiltinWriter::ComputedOwnWrite));
    }
    let (mask, refusals) =
        lowering_fields(ModuleId(0), &inputs[0], &inputs, &MappingSites::default());
    assert_eq!(
        mask,
        [
            PythonIdentity::BUILTIN_LEN,
            PythonIdentity::BUILTIN_RANGE,
            PythonIdentity::BUILTIN_LIST,
            PythonIdentity::BUILTIN_STR,
        ]
        .into_iter()
        .fold(
            molt_python_identity::IdentityMask::EMPTY,
            |mask, identity| { mask.union(identity.mask()) }
        )
        .0
        .to_vec()
    );
    assert!(
        refusals
            .iter()
            .any(|refusal| refusal.name == "print" && refusal.writer == "w writes it at line 3")
    );
}
