use super::{PublicationObligation, PublishedFunction};
use crate::closed_world::program::{ModuleId, SourceAdmission};
use crate::closed_world::tests::run_program_fixture;

#[test]
fn imported_function_uses_exit_provenance_and_keeps_activation_open() {
    let importer = ModuleId(0);
    let provider = ModuleId(1);
    let reached = run_program_fixture(
        &[
            (
                "entry",
                "from provider import activate as run\nrun()\ncopy = run\ncopy()\n",
            ),
            (
                "provider",
                "def activate():\n    pass\ndef chosen():\n    import dormant\nactivate = chosen\n",
            ),
            ("dormant", "pass\n"),
        ],
        &[importer],
        &[],
    )
    .unwrap();
    assert_eq!(
        reached.keys().copied().collect::<Vec<_>>(),
        [importer, provider]
    );
    let [row] = reached[&importer].imported_functions.as_slice() else {
        panic!("expected one from-import binding used as a callee");
    };
    assert_eq!(row.provider, SourceAdmission::Admitted(provider));
    assert_eq!(
        row.binding,
        reached[&importer].initializer.scan().bindings[0].alias,
    );
    assert_eq!(
        row.call_sites
            .iter()
            .map(|site| site.line)
            .collect::<Vec<_>>(),
        [2, 4],
    );
    let chosen = reached[&provider].initializer.scan().declarations[1].owner;
    assert_eq!(chosen.line, 3);
    assert_eq!(
        row.functions,
        [PublishedFunction {
            module: provider,
            declaration: chosen,
        }],
    );
    assert!(
        row.unresolved
            .contains(&PublicationObligation::ImportResolution)
    );
    assert!(
        row.unresolved
            .contains(&PublicationObligation::InitializationOrder)
    );
    assert!(
        row.unresolved
            .contains(&PublicationObligation::NamespaceWrites)
    );
    assert!(!row.unresolved.contains(&PublicationObligation::ImportCycle));
    assert!(reached[&provider].owners.is_empty());
}

#[test]
fn imported_function_retains_multiple_qualified_provider_origins() {
    let reached = run_program_fixture(
        &[
            (
                "entry",
                "from left import activate as one\nfrom right import activate as two\none()\ntwo()\n",
            ),
            (
                "left",
                "if flag:\n    def activate():\n        pass\nelse:\n    def activate():\n        pass\n",
            ),
            ("right", "if flag:\n    def activate():\n        pass\n"),
        ],
        &[ModuleId(0)],
        &[],
    )
    .unwrap();
    let [left, right] = reached[&ModuleId(0)].imported_functions.as_slice() else {
        panic!("expected distinct from-import bindings");
    };
    let [first, second] = left.functions.as_slice() else {
        panic!("both left definitions can reach its normal exit");
    };
    let [same_coordinates] = right.functions.as_slice() else {
        panic!("expected the right module's conditional definition");
    };
    assert_eq!((first.module, second.module), (ModuleId(1), ModuleId(1)));
    assert_eq!((first.declaration.line, second.declaration.line), (2, 5));
    assert_eq!(first.declaration, same_coordinates.declaration);
    assert_eq!(same_coordinates.module, ModuleId(2));
    assert!(
        right
            .unresolved
            .contains(&PublicationObligation::MemberMayBeAbsentAtExit)
    );
}

#[test]
fn imported_function_distinguishes_missing_rebound_and_noncompleting_providers() {
    for (source, reason) in [
        (
            "def activate():\n    pass\ndel activate\n",
            Some(PublicationObligation::MemberMayBeAbsentAtExit),
        ),
        ("def activate():\n    pass\nactivate = 0\n", None),
        ("def activate():\n    pass\nactivate = [activate]\n", None),
        (
            "def activate():\n    pass\nraise RuntimeError\n",
            Some(PublicationObligation::NoNormalInitializerExit),
        ),
    ] {
        let reached = run_program_fixture(
            &[
                ("entry", "from provider import activate\nactivate()\n"),
                ("provider", source),
            ],
            &[ModuleId(0)],
            &[],
        )
        .unwrap();
        let [row] = reached[&ModuleId(0)].imported_functions.as_slice() else {
            panic!("expected a binding with unresolved lookup");
        };
        assert!(row.functions.is_empty(), "{source}");
        assert_eq!(row.provider, SourceAdmission::Admitted(ModuleId(1)));
        assert!(
            row.unresolved
                .contains(&PublicationObligation::ModuleGetattr)
        );
        assert_eq!(
            row.unresolved.iter().copied().find(|reason| matches!(
                reason,
                PublicationObligation::MemberMayBeAbsentAtExit
                    | PublicationObligation::NoNormalInitializerExit
            )),
            reason,
            "{source}",
        );
    }
}

#[test]
fn imported_function_keeps_cycle_and_getattr_lookup_unresolved() {
    let reached = run_program_fixture(
        &[
            ("entry", "from provider import activate\nactivate()\n"),
            (
                "provider",
                "def __getattr__(name):\n    return missing\nimport intermediate\ndef activate():\n    pass\n",
            ),
            ("intermediate", "import entry\n"),
        ],
        &[ModuleId(0)],
        &[],
    )
    .unwrap();
    let [row] = reached[&ModuleId(0)].imported_functions.as_slice() else {
        panic!("expected one cyclic from-import binding");
    };
    assert_eq!(row.functions.len(), 1);
    assert!(
        row.unresolved
            .contains(&PublicationObligation::InitializationOrder)
    );
    assert!(row.unresolved.contains(&PublicationObligation::ImportCycle));
    assert!(
        row.unresolved
            .contains(&PublicationObligation::ModuleGetattr)
    );
}

#[test]
fn imported_function_finds_cycles_through_contextual_owner_imports() {
    let importer = ModuleId(0);
    let provider = ModuleId(1);
    let reached = run_program_fixture(
        &[
            ("entry", "from provider import activate\nactivate()\n"),
            (
                "provider",
                "target = 'entry'\ndef back():\n    __import__(target)\nback()\ndef activate():\n    pass\n",
            ),
        ],
        &[importer],
        &[],
    )
    .unwrap();
    let provider = &reached[&provider];
    assert!(provider.initializer.candidates().next().is_none());
    assert_eq!(provider.contextual_calls.len(), 1);
    let activation = provider.contextual_calls.values().next().unwrap();
    assert_eq!(
        activation.unit.candidates().collect::<Vec<_>>(),
        [("entry", SourceAdmission::Admitted(importer))],
    );
    let [row] = reached[&importer].imported_functions.as_slice() else {
        panic!("expected one from-import binding");
    };
    assert!(row.unresolved.contains(&PublicationObligation::ImportCycle));
}

#[test]
fn imported_function_requires_an_admitted_edge_before_reporting_a_cycle() {
    let importer = ModuleId(0);
    let provider = ModuleId(2);
    let reached = run_program_fixture(
        &[
            (
                "pkg.entry",
                "import pkg.bridge\nfrom .provider import activate\nactivate()\n",
            ),
            ("pkg.bridge", "import pkg.provider\n"),
            (
                "pkg.provider",
                "import pkg.entry\ndef activate():\n    pass\n",
            ),
        ],
        &[importer],
        &[],
    )
    .unwrap();
    let entry = &reached[&importer];
    assert_eq!(
        entry.initializer.candidates().collect::<Vec<_>>(),
        [("pkg.bridge", SourceAdmission::Admitted(ModuleId(1)))],
    );
    let [row] = entry.imported_functions.as_slice() else {
        panic!("expected one binding with unresolved loader metadata");
    };
    assert_eq!(row.provider, SourceAdmission::Admitted(provider));
    assert_eq!(row.functions.len(), 1);
    assert!(
        row.unresolved
            .contains(&PublicationObligation::InitializationOrder)
    );
    assert!(!row.unresolved.contains(&PublicationObligation::ImportCycle));
}

#[test]
fn imported_function_keeps_an_open_provider_and_excludes_deferred_or_dead_calls() {
    let reached = run_program_fixture(
        &[(
            "entry",
            "from external import activate\nif False:\n    dead = activate()\ndef deferred():\n    activate()\ngen = (activate() for _ in range(1))\nactivate()\n",
        )],
        &[ModuleId(0)],
        &[],
    )
    .unwrap();
    let [row] = reached[&ModuleId(0)].imported_functions.as_slice() else {
        panic!("expected the unresolved from-import binding");
    };
    assert_eq!(row.provider, SourceAdmission::RequiresResolver);
    assert!(row.functions.is_empty());
    assert_eq!(
        row.call_sites
            .iter()
            .map(|site| site.line)
            .collect::<Vec<_>>(),
        [7],
    );
    assert!(
        row.unresolved
            .contains(&PublicationObligation::ImportResolution)
    );
    assert!(
        row.unresolved
            .contains(&PublicationObligation::NamespaceWrites)
    );
}

#[test]
fn imported_function_preserves_a_provider_star_write_obligation() {
    let reached = run_program_fixture(
        &[
            ("entry", "from provider import activate\nactivate()\n"),
            (
                "provider",
                "def activate():\n    pass\nfrom sibling import *\n",
            ),
            ("sibling", "pass\n"),
        ],
        &[ModuleId(0)],
        &[],
    )
    .unwrap();
    let [row] = reached[&ModuleId(0)].imported_functions.as_slice() else {
        panic!("expected the from-import binding");
    };
    assert!(
        row.unresolved
            .contains(&PublicationObligation::StarImportWrite)
    );
}
