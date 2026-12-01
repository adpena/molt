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

#[test]
fn reexports_reach_definitions_across_diamonds_and_withdrawn_support() {
    let cases = [
        (
            "from impls import live as exposed\n",
            "from impls import live as exposed\n",
            vec![3],
        ),
        (
            "from impls import live as exposed\n",
            "from impls import alternate as exposed\n",
            vec![3, 5],
        ),
        (
            "from impls import live\nexposed = [live]\n",
            "from impls import alternate as exposed\n",
            vec![5],
        ),
        (
            "from impls import live\nexposed = [live]\n",
            "from impls import alternate as exposed\nexposed = 1\n",
            vec![],
        ),
    ];
    for (left, right, expected_lines) in cases {
        let reached = run_program_fixture(&[
            ("entry", "from facade import run\nrun()\n"),
            ("facade", "if choice:\n    from left import exposed as run\nelse:\n    from right import exposed as run\n"),
            ("left", left),
            ("right", right),
            ("impls", "def dormant():\n    pass\ndef live():\n    pass\ndef alternate():\n    pass\n"),
        ], &[ModuleId(0)], &[]).unwrap();
        let [row] = reached[&ModuleId(0)].imported_functions.as_slice() else {
            panic!("one binding")
        };
        assert_eq!(
            row.functions
                .iter()
                .map(|f| (f.module, f.declaration.line))
                .collect::<Vec<_>>(),
            expected_lines
                .into_iter()
                .map(|line| (ModuleId(4), line))
                .collect::<Vec<_>>()
        );
        for binding in &reached[&ModuleId(1)].initializer.scan().bindings {
            assert!(
                row.unresolved
                    .contains(&PublicationObligation::ReexportBinding {
                        module: ModuleId(1),
                        alias: binding.alias
                    })
            );
        }
        assert!(
            row.unresolved
                .contains(&PublicationObligation::ImportResolution)
        );
        assert!(reached[&ModuleId(4)].owners.is_empty());
    }
}

#[test]
fn cyclic_reexports_require_a_rooted_definition() {
    for (source, count) in [
        ("from facade import run\n", 0),
        (
            "if flag:\n    from facade import run\nelse:\n    def run():\n        pass\n",
            1,
        ),
    ] {
        let reached = run_program_fixture(
            &[
                ("entry", "from facade import run\nrun()\n"),
                ("facade", "from impls import run\n"),
                ("impls", source),
            ],
            &[ModuleId(0)],
            &[],
        )
        .unwrap();
        let [row] = reached[&ModuleId(0)].imported_functions.as_slice() else {
            panic!("one binding")
        };
        assert_eq!(row.functions.len(), count);
        assert!(
            row.functions
                .iter()
                .all(|function| function.module == ModuleId(2))
        );
        for id in [ModuleId(1), ModuleId(2)] {
            assert!(row.unresolved.iter().any(|reason| matches!(*reason, PublicationObligation::ReexportBinding { module, .. } if module == id)));
        }
    }
}

#[test]
fn reached_owner_call_joins_reexports_without_admitting_the_callee_body() {
    use super::ImportedCallContext;

    let entry = ModuleId(0);
    let provider = ModuleId(2);
    let reached = run_program_fixture(
        &[
            (
                "entry",
                "def run():\n    from bridge import dispatch\n    dispatch()\n    if False:\n        dispatch()\ndef dormant():\n    from bridge import dispatch\n    dispatch()\nrun()\n",
            ),
            ("bridge", "from provider import dispatch\n"),
            ("provider", "def dispatch():\n    import only_if_called\n"),
            ("only_if_called", "pass\n"),
        ],
        &[entry],
        &[],
    )
    .unwrap();
    let entry = &reached[&entry];
    let [row] = entry.imported_functions.as_slice() else {
        panic!("only the executed owner contributes a call");
    };
    let owner = entry.initializer.scan().declarations[0].owner;
    assert_eq!(row.context, ImportedCallContext::Owner(owner));
    assert_eq!(row.binding.line, 2);
    assert_eq!(row.call_sites.len(), 1);
    assert_eq!(row.call_sites[0].line, 3);
    assert_eq!(row.provider, SourceAdmission::Admitted(ModuleId(1)));
    assert_eq!(
        row.functions,
        [PublishedFunction {
            module: provider,
            declaration: reached[&provider].initializer.scan().declarations[0].owner,
        }],
    );
    assert!(
        row.unresolved
            .contains(&PublicationObligation::ReexportBinding {
                module: ModuleId(1),
                alias: reached[&ModuleId(1)].initializer.scan().bindings[0].alias,
            }),
    );
    assert!(
        row.unresolved
            .contains(&PublicationObligation::InitializationOrder)
    );
    assert!(reached[&provider].owners.is_empty());
    assert!(!reached.contains_key(&ModuleId(3)));
}

#[test]
fn captured_calls_keep_the_activation_site_and_selected_import() {
    use super::ImportedCallContext;
    use crate::closed_world::premise::CallbackWritable;
    use crate::closed_world::tests::run_program_fixture_with_callback;

    let entry = ModuleId(0);
    let callback = CallbackWritable::from_premise(Some(&[]), None, Some(&[]));
    for (pick, binding, provider) in [("True", 4, ModuleId(1)), ("False", 6, ModuleId(2))] {
        let source = format!(
            "pick_first = {pick}\ndef run():\n    if pick_first:\n        from first import dispatch\n    else:\n        from second import dispatch\n    dispatch()\nrun()\n"
        );
        let reached = run_program_fixture_with_callback(
            &[
                ("entry", &source),
                ("first", "def dispatch():\n    pass\n"),
                ("second", "def dispatch():\n    pass\n"),
            ],
            &[entry],
            &[],
            &callback,
        )
        .unwrap();
        let entry = &reached[&entry];
        let [row] = entry.imported_functions.as_slice() else {
            panic!("expected only the selected import in the captured call");
        };
        let ImportedCallContext::Contextual { site, owner } = row.context else {
            panic!("expected a captured call context");
        };
        assert_eq!(owner, entry.initializer.scan().declarations[0].owner);
        assert_eq!(site.line, 8);
        assert_eq!(row.binding.line, binding);
        assert_eq!(row.call_sites.len(), 1);
        assert_eq!(row.call_sites[0].line, 7);
        assert_eq!(row.provider, SourceAdmission::Admitted(provider));
        assert_eq!(
            row.functions,
            [PublishedFunction {
                module: provider,
                declaration: reached[&provider].initializer.scan().declarations[0].owner,
            }],
        );
        assert_eq!(reached.len(), 2);
    }
}
