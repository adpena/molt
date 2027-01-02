use super::diagnostic::{SyntaxLocation, SyntaxOverride};
use super::*;
use crate::backend_process::syntax_facts::text_key;
use sha2::{Digest, Sha256};
use std::fs;

fn reached(sources: &DiscoveredSources, importer: ModuleId, name: &str) -> SourceAdmission {
    sources
        .program
        .reached_providers()
        .find_map(|(owner, requested, answer)| {
            (owner == importer && requested == name).then_some(answer)
        })
        .unwrap_or_else(|| panic!("missing provider read for {name}"))
}

fn link_directory(root: &Path, alias: &Path, target: &Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(root.join(target), root.join(alias)).unwrap();
    #[cfg(windows)]
    {
        let output = std::process::Command::new("cmd.exe")
            .current_dir(root)
            .args(["/d", "/c", "mklink", "/J"])
            .arg(alias)
            .arg(target)
            .output()
            .unwrap();
        assert!(output.status.success(), "junction fixture: {output:?}");
    }
}

fn unlink_directory(path: &Path) {
    #[cfg(unix)]
    fs::remove_file(path).unwrap();
    #[cfg(windows)]
    fs::remove_dir(path).unwrap();
}

fn unsealed(name: &str) -> SourceBinding {
    SourceBinding {
        logical_filename: None,
        pinned: None,
        support_roots: Vec::new(),
        analysis: SourceAnalysis {
            context: Some(name.into()),
            canonical_imports: true,
            native_class_preparation: false,
        },
    }
}

#[test]
fn repeated_source_admission_requires_the_same_view_and_analysis() {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Change {
        None,
        Filename,
        Support,
        Analysis,
    }
    let workspace = tempfile::tempdir().unwrap();
    let cwd = fs::canonicalize(workspace.path()).unwrap();
    let path = cwd.join("app.py");
    fs::write(&path, "def keep():\n    return 1\n").unwrap();
    let target = TargetMinor::Py315;
    let plan = SearchPlan::of_program([cwd.clone()]);
    for change in [
        Change::None,
        Change::Filename,
        Change::Support,
        Change::Analysis,
    ] {
        let mut resolver = FilesystemResolver::new(&cwd, target).unwrap();
        let mut session = OwnerSession::default();
        let mut admissions = 0;
        let result = discover(
            &mut session,
            &mut resolver,
            DiscoveryRequest {
                plan: &plan,
                entries: vec![
                    DiscoveryEntry::File(path.clone()),
                    DiscoveryEntry::File(path.clone()),
                ],
                support: SupportRoots::default(),
                target,
                platform: None,
                prior: None,
                fixed: &BTreeMap::new(),
                admission: &SourceAdmissionPolicy::default(),
                sdk_sources: SdkSources::Checkout(None),
                plan_lowering: true,
                diagnostic_authority: [0; 32],
            },
            |name, _, _| {
                let mut binding = unsealed(name);
                if admissions == 1 {
                    match change {
                        Change::Filename => binding.logical_filename = Some("other.py".into()),
                        Change::Support => binding.support_roots.push("keep".into()),
                        Change::Analysis => {
                            binding.analysis.canonical_imports = !binding.analysis.canonical_imports
                        }
                        Change::None => {}
                    }
                }
                admissions += 1;
                Ok(Some(binding))
            },
            |_| panic!("the source is valid for both selectors"),
        );
        assert_eq!(admissions, 2);
        if change != Change::None {
            assert!(
                matches!(result, Err(DiscoveryError::Input(error))
                if error == "conflicting providers for app"),
                "{change:?}"
            );
        } else {
            assert_eq!(result.unwrap().sources.len(), 1);
        }
    }
}

#[test]
fn image_admits_sources_without_graph_revisions() {
    use image::ImageSearch;
    use molt_discovery::flow::solve::{Load, Sources, Use};

    let scratch = tempfile::tempdir().unwrap();
    let cwd = fs::canonicalize(scratch.path()).unwrap();
    let entry = cwd.join("app.py");
    fs::write(&entry, "import dep\n").unwrap();
    fs::write(cwd.join("dep.py"), "def f():\n    return 42\n").unwrap();
    let plan = SearchPlan::of_program([cwd.clone()]);
    let target = TargetMinor::Py315;
    let mut resolver = FilesystemResolver::new(&cwd, target).unwrap();
    let mut session = OwnerSession::default();
    with_sources(
        &mut session,
        &mut resolver,
        DiscoveryRequest {
            plan: &plan,
            entries: vec![DiscoveryEntry::File(entry)],
            support: SupportRoots::default(),
            target,
            platform: None,
            prior: None,
            fixed: &BTreeMap::new(),
            admission: &SourceAdmissionPolicy::default(),
            sdk_sources: SdkSources::Checkout(None),
            plan_lowering: true,
            diagnostic_authority: [0; 32],
        },
        |name, _, _| Ok(Some(unsealed(name))),
        |_| panic!("valid sources"),
        |mut search: SourceSearch<'_, _, image::ImageInput>, roots| {
            let Load::Source(app) = search.load(&roots.entry_names[0], Use::Root) else {
                panic!("missing entry");
            };
            let Load::Source(dep) = search.load("dep", Use::Import(app.id)) else {
                panic!("missing import");
            };
            let Load::Source(again) = search.load("dep", Use::Import(app.id)) else {
                panic!("lost import");
            };
            assert_ne!(app.id, dep.id);
            assert_eq!(dep.id, again.id);
            assert!(Arc::ptr_eq(&dep.source, &again.source));
            assert!(search.stage.work.is_empty());
            assert!(matches!(
                search.load("late", Use::Import(app.id)),
                Load::Absent
            ));
            search.unchanged(None)?;
            fs::write(cwd.join("late.py"), "pass\n").unwrap();
            assert_eq!(
                search.unchanged(None).unwrap_err(),
                "filesystem provider changed during build: late"
            );
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(session.revisions.parses, 2);
    assert!(session.revisions.slots.is_empty());
}

/// A host path in a library module gives each checkout its own library.
#[test]
fn a_toolchain_module_reports_one_path_in_each_checkout() {
    for checkout in ["/work/a", "/work/b"] {
        let package = Path::new(checkout).join("src/molt");
        let (stdlib, lib) = (package.join("stdlib"), Path::new(checkout).join("Lib"));
        let paths = |package| ToolchainPaths {
            stdlib: Some(&stdlib),
            upstream: Some(&lib),
            package: Some(package),
        };
        let logical = |path: PathBuf| paths("molt").logical(&path);
        let reported = |path: &str| Some(PathBuf::from(path));
        assert_eq!(
            logical(lib.join("json/__init__.py")),
            reported("/__molt__/stdlib/json/__init__.py")
        );
        assert_eq!(
            logical(stdlib.join("_intrinsics.py")),
            reported("/__molt__/stdlib/_intrinsics.py")
        );
        assert_eq!(
            logical(package.join("gpu/__init__.py")),
            reported("/__molt__/gpu/__init__.py")
        );
        assert_eq!(logical(Path::new(checkout).join("app.py")), None);
        // The directory above the SDK is the toolchain only by its name.
        assert_eq!(paths("other").logical(&package.join("app.py")), None);
    }
}

/// What an image read, with the record of its toolchain step, is what its own
/// record holds. Each input that changes the program must then be a miss.
#[cfg(unix)]
#[test]
fn the_record_of_an_image_misses_each_changed_input() {
    use image::ImageSearch;
    use molt_build_record::reader::{Verdict, check, stat_token};
    use molt_build_record::schema_generated::{
        BuildRecord, MissKind, NO_PATH, PathNode, ProductRow, SCHEMA_DIGEST,
    };
    use molt_build_record::writer::{Product, Reads, RecordName};
    use molt_discovery::flow::solve::{Load, Sources, Use};

    let scratch = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(scratch.path()).unwrap();
    let cwd = root.join("project");
    fs::create_dir(&cwd).unwrap();
    let (entry, dep) = (cwd.join("app.py"), cwd.join("dep.py"));
    fs::write(&entry, "import dep\n").unwrap();
    fs::write(&dep, "value = 1\n").unwrap();

    // The step published a compiler.
    let compiler = root.join("compiler");
    fs::write(&compiler, "old").unwrap();
    let mut paths: Vec<PathNode> = Vec::new();
    for name in compiler.to_str().unwrap().split('/') {
        paths.push(PathNode {
            parent: paths.len().checked_sub(1).map_or(NO_PATH, |at| at as u32),
            name: name.as_bytes().to_vec().into(),
        });
    }
    let step = RecordName {
        record_path: root.join("step.record"),
        key: [1; 32],
    };
    let now = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos() as i64;
    let (output, output_token) = (paths.len() as u32 - 1, stat_token(&compiler).unwrap());
    let published = BuildRecord {
        schema_digest: SCHEMA_DIGEST.into(),
        key: step.key.into(),
        paths,
        output,
        output_token: output_token.clone(),
        consumer: output,
        products: vec![ProductRow {
            path: output,
            token: output_token,
        }],
        files: Vec::new(),
        directories: Vec::new(),
        probes: Vec::new(),
        listings: Vec::new(),
        use_stamp: None,
        maintained_at_ns: now,
        result_json: None,
        warnings: Vec::new(),
        late_tir: None,
    };
    fs::write(&step.record_path, rmp_serde::to_vec(&published).unwrap()).unwrap();

    let mut plan = SearchPlan::of_program([cwd.clone()]);
    plan.find_extensions(vec![".abi3.so".into(), ".so".into()]);
    let target = TargetMinor::Py315;
    let mut resolver = FilesystemResolver::new(&cwd, target).unwrap();
    let mut reads = Reads::default();
    with_sources(
        &mut OwnerSession::default(),
        &mut resolver,
        DiscoveryRequest {
            plan: &plan,
            entries: vec![DiscoveryEntry::File(entry.clone())],
            support: SupportRoots::default(),
            target,
            platform: None,
            prior: None,
            fixed: &BTreeMap::new(),
            admission: &SourceAdmissionPolicy::default(),
            sdk_sources: SdkSources::Checkout(None),
            plan_lowering: true,
            diagnostic_authority: [0; 32],
        },
        |name, _, _| Ok(Some(unsealed(name))),
        |_| panic!("valid sources"),
        |mut search: SourceSearch<'_, _, image::ImageInput>, roots| {
            let Load::Source(app) = search.load(&roots.entry_names[0], Use::Root) else {
                panic!("missing entry");
            };
            for name in ["dep", "late"] {
                search.load(name, Use::Import(app.id));
            }
            search.unchanged(Some(&mut reads))?;
            Ok(())
        },
    )
    .unwrap();
    reads.step(Some(step));

    let program = root.join("program");
    fs::write(&program, "program").unwrap();
    let product = Product::new(program.clone(), stat_token(&program));
    let (record, key) = (root.join("record"), [2; 32]);
    let report = molt_build_record::report::built(Some(&program), None, &[], &()).unwrap();
    let warnings = ["app.py:1: a warning".to_owned()];
    let held = reads.encode(&key, &cwd, &[product], Some(report), &warnings);
    let held = held.unwrap();
    fs::write(&record, held).unwrap();
    let miss = || match check(&record, &key, &cwd) {
        Verdict::Hit(hit) => {
            assert_eq!(hit.consumer, program);
            assert!(hit.result_json.is_some());
            assert_eq!(hit.warnings, warnings);
            None
        }
        Verdict::Miss(miss) => Some((miss.kind, miss.path.unwrap())),
    };
    assert_eq!(miss(), None);
    for (path, held, kind) in [
        (&dep, Some("value = 1\n"), MissKind::FileChanged),
        (&entry, Some("import dep\n"), MissKind::FileChanged),
        (&cwd.join("late.py"), None, MissKind::LookupChanged),
        (&cwd.join("dep/__init__.py"), None, MissKind::LookupChanged),
        (&cwd.join("dep.so"), None, MissKind::LookupChanged),
    ] {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "value = 2\n").unwrap();
        let (found, at) = miss().expect("a changed input");
        assert_eq!(found, kind, "{}", path.display());
        assert!(path.starts_with(&at), "{}", at.display());
        match held {
            Some(content) => fs::write(path, content).unwrap(),
            None if path.parent() == Some(&cwd) => fs::remove_file(path).unwrap(),
            None => fs::remove_dir_all(path.parent().unwrap()).unwrap(),
        }
        assert_eq!(miss(), None, "{}", path.display());
    }
    fs::write(&compiler, "new").unwrap();
    assert_eq!(miss(), Some((MissKind::FileChanged, compiler)));
}

#[test]
fn excluded_sources_stay_unopened_and_keep_their_provider_fence() {
    let scratch = tempfile::tempdir().unwrap();
    let cwd = fs::canonicalize(scratch.path()).unwrap();
    let vendor = cwd.join("vendor");
    fs::create_dir(&vendor).unwrap();
    fs::write(vendor.join("dep.py"), "def invalid(\n").unwrap();
    let entry = cwd.join("app.py");
    fs::write(&entry, "import dep\n").unwrap();
    let plan = SearchPlan::of_program([cwd.clone(), vendor.clone()]);
    let target = TargetMinor::Py315;
    let mut resolver = FilesystemResolver::new(&cwd, target).unwrap();
    let mut session = OwnerSession::default();
    let run = |session: &mut OwnerSession,
               resolver: &mut FilesystemResolver,
               prior: Option<&DiscoveredSources>| {
        discover(
            session,
            resolver,
            DiscoveryRequest {
                plan: &plan,
                entries: vec![DiscoveryEntry::File(entry.clone())],
                support: SupportRoots::default(),
                target,
                platform: None,
                prior,
                fixed: &BTreeMap::new(),
                admission: &SourceAdmissionPolicy::default(),
                sdk_sources: SdkSources::Checkout(None),
                plan_lowering: true,
                diagnostic_authority: [0; 32],
            },
            |name, path, _| Ok((!path.starts_with(&vendor)).then(|| unsealed(name))),
            |_| panic!("a policy-excluded source must not reach the parser"),
        )
        .unwrap()
    };
    let excluded = run(&mut session, &mut resolver, None);
    let app = excluded.sources["app"].input.id;
    assert_eq!(
        reached(&excluded, app, "dep"),
        SourceAdmission::PolicyExcluded
    );
    assert!(!excluded.sources.contains_key("dep"));
    assert!(excluded.refused.is_empty());
    excluded.validate().unwrap();

    let shadow = cwd.join("dep.py");
    fs::write(&shadow, "pass\n").unwrap();
    assert_eq!(
        excluded.validate().unwrap_err(),
        "filesystem provider changed during build: dep"
    );
    resolver.synchronize(std::slice::from_ref(&shadow)).unwrap();
    let admitted = run(&mut session, &mut resolver, Some(&excluded));
    assert_eq!(admitted.sources["dep"].capture.path(), shadow);
    assert_eq!(
        reached(&admitted, app, "dep"),
        SourceAdmission::Admitted(admitted.sources["dep"].input.id)
    );
    admitted.validate().unwrap();
}

#[test]
fn profile_roots_and_reached_spawn_share_the_execution_graph() {
    let scratch = tempfile::tempdir().unwrap();
    let cwd = fs::canonicalize(scratch.path()).unwrap();
    for package in ["included", "multiprocessing"] {
        fs::create_dir_all(cwd.join(package)).unwrap();
        fs::write(cwd.join(package).join("__init__.py"), "pass\n").unwrap();
    }
    for (path, source) in [
        ("included/child.py", "import foundation\n"),
        ("foundation.py", "import core_dependency\n"),
        ("core_dependency.py", "import foundation\n"),
        ("multiprocessing_extra.py", "pass\n"),
        ("multiprocessing/spawn.py", "import spawn_dependency\n"),
        ("spawn_dependency.py", "pass\n"),
    ] {
        fs::write(cwd.join(path), source).unwrap();
    }
    let path = cwd.join("app.py");
    let dormant = "import multiprocessing_extra\ndef invoke():\n    import multiprocessing\n";
    fs::write(&path, dormant).unwrap();
    let target = TargetMinor::Py315;
    let mut session = OwnerSession::default();
    let mut resolver = FilesystemResolver::new(&cwd, target).unwrap();
    let plan = SearchPlan::of_program([cwd.clone()]);
    let name = |name| ModuleName::new_static(name).unwrap();
    let explicit = [name("included.child")];
    let core = [name("foundation")];
    let missing = [name("missing")];
    let spawn = name("multiprocessing.spawn");
    let run =
        |session: &mut OwnerSession, resolver: &mut FilesystemResolver, prior, core, spawn| {
            discover(
                session,
                resolver,
                DiscoveryRequest {
                    plan: &plan,
                    entries: vec![DiscoveryEntry::File(path.clone())],
                    support: SupportRoots {
                        explicit: &explicit,
                        core,
                        spawn,
                        ..SupportRoots::default()
                    },
                    target,
                    platform: None,
                    prior,
                    fixed: &BTreeMap::new(),
                    admission: &SourceAdmissionPolicy::default(),
                    sdk_sources: SdkSources::Checkout(None),
                    plan_lowering: true,
                    diagnostic_authority: [0; 32],
                },
                |name, _, _| Ok(Some(unsealed(name))),
                |_| panic!("valid sources need no diagnostic"),
            )
        };
    let cold = run(&mut session, &mut resolver, None, &core[..], Some(&spawn)).unwrap();
    let names_in_demand = |answer: &DiscoveredSources| {
        answer
            .program
            .demand()
            .modules
            .keys()
            .map(|id| {
                answer
                    .program
                    .source(*id)
                    .unwrap()
                    .identity()
                    .module()
                    .unwrap()
                    .to_owned()
            })
            .collect::<BTreeSet<_>>()
    };
    let names = names_in_demand(&cold);
    for name in [
        "included",
        "included.child",
        "foundation",
        "core_dependency",
        "multiprocessing_extra",
    ] {
        assert!(names.contains(name), "missing {name}");
    }
    assert_eq!(
        cold.support_roots[&SupportRole::Explicit],
        BTreeSet::from([cold.sources["included.child"].input.id])
    );
    assert_eq!(
        cold.support_roots[&SupportRole::Core],
        BTreeSet::from([cold.sources["foundation"].input.id])
    );
    assert!(
        cold.sources["included.child"]
            .input
            .premise
            .namespace_reflected
    );
    assert!(!cold.sources["included"].input.premise.namespace_reflected);
    assert!(!cold.sources["foundation"].input.premise.namespace_reflected);
    assert!(!names.contains("multiprocessing"));
    assert!(!cold.support_roots.contains_key(&SupportRole::Spawn));
    let projected = cold.lowering_projection().unwrap();
    let names_at = |slots: &[u32]| {
        slots
            .iter()
            .map(|&slot| projected.closure_names[slot as usize].as_str())
            .collect::<BTreeSet<_>>()
    };
    let reason = |role| {
        projected
            .reachability
            .iter()
            .find(|row| row.role == role)
            .unwrap()
    };
    let core_reason = reason(wire::ProgramRootRole::Core);
    assert_eq!(names_at(&core_reason.roots), BTreeSet::from(["foundation"]));
    assert_eq!(
        names_at(&core_reason.reached),
        BTreeSet::from(["core_dependency"])
    );
    let explicit_reached = names_at(&reason(wire::ProgramRootRole::Explicit).reached);
    assert!(explicit_reached.contains("foundation"));
    assert!(explicit_reached.contains("core_dependency"));
    assert!(!explicit_reached.contains("multiprocessing_extra"));
    assert!(!names_at(&projected.requests).contains("app"));
    assert!(names_at(&projected.requests).contains("included.child"));

    fs::write(&path, format!("{dormant}invoke()\n")).unwrap();
    resolver.synchronize(std::slice::from_ref(&path)).unwrap();
    let activated = run(
        &mut session,
        &mut resolver,
        Some(&cold),
        &core,
        Some(&spawn),
    )
    .unwrap();
    let names = names_in_demand(&activated);
    assert!(names.contains("multiprocessing.spawn"));
    assert!(names.contains("spawn_dependency"));
    assert_eq!(
        activated.support_roots[&SupportRole::Spawn],
        BTreeSet::from([activated.sources["multiprocessing.spawn"].input.id])
    );
    activated.validate().unwrap();

    let disabled = run(&mut session, &mut resolver, Some(&activated), &core, None).unwrap();
    assert!(!disabled.support_roots.contains_key(&SupportRole::Spawn));
    assert!(!names_in_demand(&disabled).contains("spawn_dependency"));
    assert!(matches!(
        run(&mut session, &mut resolver, Some(&disabled), &missing, None),
        Err(DiscoveryError::Input(message)) if message == "required support module has no source: missing"
    ));
}

#[test]
fn filesystem_refused_package_blocks_child_until_repaired() {
    assert_refused_package_blocks_child(
        "try:\n    import broken.child\nexcept SyntaxError:\n    pass\n",
        false,
    );
}

#[test]
fn filesystem_lowering_stops_at_refused_package_until_repaired() {
    assert_refused_package_blocks_child("def dormant():\n    import broken.child\n", true);
}

fn assert_refused_package_blocks_child(entry_text: &str, plan_lowering: bool) {
    let workspace = tempfile::tempdir().unwrap();
    let cwd = fs::canonicalize(workspace.path()).unwrap();
    let entry = cwd.join("app.py");
    let package = cwd.join("broken");
    let init = package.join("__init__.py");
    let child = package.join("child.py");
    let invalid = b"\xef\xbb\xbfvalue = '\xff'\n";
    fs::write(&entry, entry_text).unwrap();
    fs::create_dir(&package).unwrap();
    fs::write(&init, invalid).unwrap();
    fs::write(&child, "value = 19\n").unwrap();
    let logical_filename = PathBuf::from("logical/__init__.py");
    let diagnostic = || {
        SyntaxDiagnostic {
        kind: SyntaxErrorKind::Syntax,
        args: SyntaxErrorArgs::Located {
            message: "Non-UTF-8 code starting with '\\xff' on line 1, but no encoding declared; see https://peps.python.org/pep-0263/ for details".into(),
            location: SyntaxLocation {
                filename: None,
                lineno: Some(1),
                offset: Some(10),
                text: Some("value = '�'".into()),
            },
            end: Some((Some(1), Some(10))),
        },
        overrides: Box::new([SyntaxOverride::Filename(Some(
            logical_filename.to_str().unwrap().into(),
        ))]),
    }
    };
    let classifications = std::cell::Cell::new(0);
    let authority = [1; 32];
    let target = TargetMinor::Py315;
    let mut resolver = FilesystemResolver::new(&cwd, target).unwrap();
    let mut session = OwnerSession::default();
    let run = |session: &mut OwnerSession,
               resolver: &mut FilesystemResolver,
               prior,
               diagnose: bool,
               expected_sha256: Option<[u8; 32]>,
               diagnostic_authority| {
        let members =
            expected_sha256.map(|digest| BTreeMap::from([(PathBuf::from("__init__.py"), digest)]));
        let sdk_sources = match &members {
            Some(members) => SdkSources::Installed {
                root: &package,
                members,
            },
            None => SdkSources::Checkout(None),
        };
        discover(
            session,
            resolver,
            DiscoveryRequest {
                support: SupportRoots::default(),
                plan: &SearchPlan::of_program([cwd.clone()]),
                entries: vec![DiscoveryEntry::File(entry.clone())],
                target,
                platform: None,
                prior,
                fixed: &BTreeMap::new(),
                admission: &SourceAdmissionPolicy::default(),
                sdk_sources,
                plan_lowering,
                diagnostic_authority,
            },
            |name, _, _| {
                let mut source = unsealed(name);
                if name == "broken" {
                    source.logical_filename = Some(logical_filename.clone());
                }
                Ok(Some(source))
            },
            |rejected| {
                classifications.set(classifications.get() + 1);
                assert_eq!(rejected.path(), init);
                assert_eq!(
                    rejected.sha256(),
                    &<[u8; 32]>::from(Sha256::digest(invalid))
                );
                diagnose.then(|| SourceAssessment::Refused(diagnostic()))
            },
        )
    };
    assert!(run(&mut session, &mut resolver, None, false, None, authority).is_err());
    assert_eq!(classifications.get(), 1);
    let mismatched = run(
        &mut session,
        &mut resolver,
        None,
        true,
        Some([0; 32]),
        authority,
    )
    .err()
    .unwrap();
    assert!(
        mismatched
            .to_string()
            .contains("SDK source differs from its manifest")
    );
    assert_eq!(classifications.get(), 1);
    let first = run(&mut session, &mut resolver, None, true, None, authority).unwrap();
    assert_eq!(classifications.get(), 2);
    first.validate().unwrap();
    let app = first.sources["app"].input.id;
    let refused = first.refused["broken"].id;
    assert_eq!(
        first
            .program
            .reached_providers()
            .any(|(importer, name, _)| importer == app && name == "broken"),
        !plan_lowering,
        "resolving a dormant dependency must not activate its import",
    );
    assert_eq!(
        first.resolved["broken"].admission(),
        SourceAdmission::Leaf(refused, ProgramLeafKind::RefusedSource)
    );
    assert_eq!(
        first.refused["broken"].capture.sha256(),
        &<[u8; 32]>::from(Sha256::digest(invalid))
    );
    assert_eq!(
        *first.refused["broken"].diagnostic,
        SourceDiagnostic::Syntax(diagnostic())
    );
    assert!(!first.resolved.contains_key("broken.child"));
    assert_eq!(first.program.pending_providers().count(), 0);
    if plan_lowering {
        let lowering = first.lowering.as_ref().unwrap();
        assert!(lowering.provider_queries.is_empty());
        assert_eq!(lowering.dependencies[&app], BTreeSet::from([refused]));
        assert_eq!(first.program.demand().modules.len(), 1);
        let projection = first.lowering_projection().unwrap();
        let [module] = projection.modules.as_slice() else {
            panic!("the refused package cannot gain a source lowering job");
        };
        assert_eq!(module.name, "app");
        assert_eq!(module.source.key, first.sources["app"].input.key);
        assert_eq!(projection.dependency_edges, 1);
        assert_eq!(module.cost, entry_text.len() as u64 + 512);
        let [refusal] = projection.requests[..] else {
            panic!("one refused provider")
        };
        assert_eq!(projection.closure_names[refusal as usize], "broken");
        assert_eq!(projection.reachability[0].reached, [refusal]);
    }

    let unchanged = run(
        &mut session,
        &mut resolver,
        Some(&first),
        false,
        None,
        authority,
    )
    .unwrap();
    assert_eq!(classifications.get(), 2);
    assert!(Arc::ptr_eq(
        &first.refused["broken"].diagnostic,
        &unchanged.refused["broken"].diagnostic
    ));
    assert!(Arc::ptr_eq(&first.program, &unchanged.program));
    assert!(Arc::ptr_eq(
        &first.refused["broken"].capture,
        &unchanged.refused["broken"].capture
    ));
    assert!(
        run(
            &mut session,
            &mut resolver,
            Some(&unchanged),
            false,
            None,
            [2; 32]
        )
        .is_err()
    );
    assert_eq!(classifications.get(), 3);

    fs::write(&init, "value = 17\n").unwrap();
    resolver.synchronize(std::slice::from_ref(&init)).unwrap();
    assert!(unchanged.validate().is_err());
    let repaired = run(
        &mut session,
        &mut resolver,
        Some(&unchanged),
        false,
        None,
        authority,
    )
    .unwrap();
    assert_eq!(classifications.get(), 3);
    repaired.validate().unwrap();
    assert!(repaired.refused.is_empty());
    assert_eq!(
        repaired
            .program
            .reached_providers()
            .any(|(importer, name, _)| importer == app && name == "broken.child"),
        !plan_lowering,
        "resolving a dormant dependency must not activate its import",
    );
    assert_eq!(
        repaired.resolved["broken.child"].admission(),
        SourceAdmission::Admitted(repaired.sources["broken.child"].input.id)
    );
    if plan_lowering {
        let lowering = repaired.lowering.as_ref().unwrap();
        let parent = repaired.sources["broken"].input.id;
        let child = repaired.sources["broken.child"].input.id;
        assert!(lowering.provider_queries.is_empty());
        assert_eq!(lowering.dependencies[&app], BTreeSet::from([parent, child]));
        assert_eq!(repaired.program.demand().modules.len(), 1);
        let projection = repaired.lowering_projection().unwrap();
        assert_eq!(projection.modules[0].cost, entry_text.len() as u64 + 1024);
        assert_eq!(
            projection
                .requests
                .iter()
                .map(|&slot| projection.closure_names[slot as usize].as_str())
                .collect::<BTreeSet<_>>(),
            BTreeSet::from(["broken", "broken.child"])
        );
    }
}

#[test]
fn entry_diagnostic_keeps_target_and_logical_filename() {
    assert_entry_diagnostic(DiagnosticChange::None);
}

#[test]
fn entry_diagnostic_refuses_a_changed_physical_generation() {
    assert_entry_diagnostic(DiagnosticChange::Contents);
}

#[test]
fn entry_diagnostic_refuses_a_changed_file_selector() {
    assert_entry_diagnostic(DiagnosticChange::Selector);
}

#[derive(Clone, Copy)]
enum DiagnosticChange {
    None,
    Contents,
    Selector,
}

fn assert_entry_diagnostic(change: DiagnosticChange) {
    let workspace = tempfile::tempdir().unwrap();
    let cwd = fs::canonicalize(workspace.path()).unwrap();
    let original = cwd.join("original");
    let alias = Path::new("candidate");
    let path = original.join("entry.py");
    let selector = cwd.join(alias).join("entry.py");
    let logical = PathBuf::from("logical/__init__.py");
    let code = "def f():\r\npass\r\n";
    fs::create_dir(&original).unwrap();
    fs::write(&path, code).unwrap();
    link_directory(&cwd, alias, Path::new("original"));
    let target = TargetMinor::Py315;
    let mut resolver = FilesystemResolver::new(&cwd, target).unwrap();
    let mut session = OwnerSession::default();
    let result = discover(
        &mut session,
        &mut resolver,
        DiscoveryRequest {
            support: SupportRoots::default(),
            plan: &SearchPlan::of_program([original]),
            entries: vec![DiscoveryEntry::File(selector.clone())],
            target,
            platform: None,
            prior: None,
            fixed: &BTreeMap::new(),
            admission: &SourceAdmissionPolicy::default(),
            sdk_sources: SdkSources::Checkout(None),
            plan_lowering: true,
            diagnostic_authority: [0; 32],
        },
        |name, selected, _| {
            assert_eq!(
                name, "entry",
                "an invalid entry cannot discover other imports"
            );
            assert_eq!(selected, path);
            let mut binding = unsealed(name);
            binding.logical_filename = Some(logical.clone());
            Ok(Some(binding))
        },
        |request| {
            assert_eq!(request.path(), path);
            assert_eq!(request.sha256(), &<[u8; 32]>::from(Sha256::digest(code)));
            match change {
                DiagnosticChange::None => {}
                DiagnosticChange::Contents => fs::write(&path, "pass\n").unwrap(),
                DiagnosticChange::Selector => {
                    let replacement = Path::new("replacement");
                    fs::create_dir(cwd.join(replacement)).unwrap();
                    fs::write(cwd.join(replacement).join("entry.py"), "pass\n").unwrap();
                    unlink_directory(&cwd.join(alias));
                    link_directory(&cwd, alias, replacement);
                }
            }
            Some(SourceAssessment::Refused(SyntaxDiagnostic {
                kind: SyntaxErrorKind::Indentation,
                args: SyntaxErrorArgs::Located {
                    message: "expected an indented block after function definition on line 1"
                        .into(),
                    location: SyntaxLocation {
                        filename: Some(logical.display().to_string()),
                        lineno: Some(2),
                        offset: Some(1),
                        text: Some("pass\n".into()),
                    },
                    end: Some((Some(2), Some(5))),
                },
                overrides: Box::new([]),
            }))
        },
    );
    let stale_message = match change {
        DiagnosticChange::None => None,
        DiagnosticChange::Contents => Some("source changed during diagnosis"),
        DiagnosticChange::Selector => Some("entry file changed during build"),
    };
    if let Some(stale_message) = stale_message {
        assert!(matches!(result, Err(DiscoveryError::Input(message))
            if message.contains(stale_message)));
        return;
    }
    let Some(error @ DiscoveryError::RejectedEntry { .. }) = result.err() else {
        panic!("the entry must return a typed syntax diagnostic");
    };
    assert_eq!(
        error.to_string(),
        "logical/__init__.py: IndentationError: expected an indented block after function definition on line 1 (module entry)"
    );
    let DiscoveryError::RejectedEntry {
        name,
        filename,
        diagnostic,
        ..
    } = error
    else {
        unreachable!();
    };
    assert_eq!(name, "entry");
    assert_eq!(filename, logical);
    let SourceDiagnostic::Syntax(diagnostic) = diagnostic.as_ref() else {
        panic!("expected syntax diagnostic")
    };
    assert_eq!(diagnostic.kind, SyntaxErrorKind::Indentation);
    assert!(diagnostic.overrides.is_empty());
    assert!(matches!(diagnostic.args, SyntaxErrorArgs::Located {
        ref location, end: Some((Some(2), Some(5))), ..
    } if location.text.as_deref() == Some("pass\n")));
}

#[test]
fn module_entry_refuses_its_parent_before_admitting_the_child() {
    let workspace = tempfile::tempdir().unwrap();
    let cwd = fs::canonicalize(workspace.path()).unwrap();
    let package = cwd.join("package");
    fs::create_dir(&package).unwrap();
    let init = package.join("__init__.py");
    let child = package.join("child.py");
    fs::write(&init, "):\n").unwrap();
    let target = TargetMinor::Py315;
    let mut resolver = FilesystemResolver::new(&cwd, target).unwrap();
    let mut session = OwnerSession::default();
    let plan = SearchPlan::of_program([cwd]);
    for child_present in [false, true] {
        if child_present {
            fs::write(&child, "def f():\npass\n").unwrap();
            resolver.synchronize(std::slice::from_ref(&child)).unwrap();
        }
        let result = discover(
            &mut session,
            &mut resolver,
            DiscoveryRequest {
                support: SupportRoots::default(),
                plan: &plan,
                entries: vec![DiscoveryEntry::Module(
                    ModuleName::new_static("package.child").unwrap(),
                )],
                target,
                platform: None,
                prior: None,
                fixed: &BTreeMap::new(),
                admission: &SourceAdmissionPolicy::default(),
                sdk_sources: SdkSources::Checkout(None),
                plan_lowering: true,
                diagnostic_authority: [0; 32],
            },
            |name, _, _| {
                assert_eq!(name, "package", "the child must not be admitted");
                Ok(Some(unsealed(name)))
            },
            |rejected| {
                assert_eq!(rejected.path(), init);
                assert_eq!(
                    rejected.sha256(),
                    &<[u8; 32]>::from(Sha256::digest(b"):\n"))
                );
                Some(SourceAssessment::Refused(SyntaxDiagnostic {
                    kind: SyntaxErrorKind::Syntax,
                    args: SyntaxErrorArgs::Located {
                        message: "unmatched ')'".into(),
                        location: SyntaxLocation {
                            filename: Some(init.display().to_string()),
                            lineno: Some(1),
                            offset: Some(1),
                            text: Some("):".into()),
                        },
                        end: Some((Some(1), Some(1))),
                    },
                    overrides: Box::new([]),
                }))
            },
        );
        assert!(
            matches!(result, Err(DiscoveryError::RejectedEntry { name, filename, .. })
            if name == "package" && filename == init)
        );
    }
}

#[test]
fn unavailable_codec_feeds_captured_bytes_to_the_normal_parser() {
    let workspace = tempfile::tempdir().unwrap();
    let cwd = fs::canonicalize(workspace.path()).unwrap();
    let path = cwd.join("app.py");
    let raw = b"# coding: utf-7\r\nvalue = '+AOk-'\r\n";
    fs::write(&path, raw).unwrap();
    let target = TargetMinor::Py315;
    let mut resolver = FilesystemResolver::new(&cwd, target).unwrap();
    let mut session = OwnerSession::default();
    let plan = SearchPlan::of_program([cwd]);
    let discover_entry =
        |session: &mut OwnerSession,
         resolver: &mut FilesystemResolver,
         prior,
         diagnostic_authority,
         support_roots: Vec<String>,
         diagnose: &mut dyn FnMut(&SourceCapture) -> Option<SourceAssessment>| {
            discover(
                session,
                resolver,
                DiscoveryRequest {
                    support: SupportRoots::default(),
                    plan: &plan,
                    entries: vec![DiscoveryEntry::File(path.clone())],
                    target,
                    platform: None,
                    prior,
                    fixed: &BTreeMap::new(),
                    admission: &SourceAdmissionPolicy::default(),
                    sdk_sources: SdkSources::Checkout(None),
                    plan_lowering: true,
                    diagnostic_authority,
                },
                |name, selected, _| {
                    assert_eq!(selected, path, "the entry has no imports");
                    let mut binding = unsealed(name);
                    binding.support_roots.clone_from(&support_roots);
                    Ok(Some(binding))
                },
                diagnose,
            )
        };
    let mut decode = |request: &SourceCapture| {
        assert_eq!(request.path(), path);
        assert_eq!(request.sha256(), &<[u8; 32]>::from(Sha256::digest(raw)));
        Some(SourceAssessment::Decoded(
            "# coding: utf-7\r\nvalue = 'é'\r\n".into(),
        ))
    };
    let parsed = discover_entry(
        &mut session,
        &mut resolver,
        None,
        [1; 32],
        Vec::new(),
        &mut decode,
    )
    .unwrap();
    parsed.validate().unwrap();
    let AdmittedSource { input, capture, .. } = &parsed.sources["app"];
    assert_eq!(input.key, text_key("# coding: utf-7\nvalue = 'é'\n"));
    assert_eq!(capture.sha256(), &<[u8; 32]>::from(Sha256::digest(raw)));
    // A new client starts without local slots. Reuse the held view only
    // for matching support roots and codec authority.
    let mut session = OwnerSession::default();
    let retained = discover_entry(
        &mut session,
        &mut resolver,
        Some(&parsed),
        [1; 32],
        Vec::new(),
        &mut |_| panic!("the unchanged parsed view should be reused"),
    )
    .unwrap();
    assert!(Arc::ptr_eq(capture, &retained.sources["app"].capture));
    assert!(Arc::ptr_eq(
        &input.source,
        &retained.sources["app"].input.source
    ));

    let changed_authority = discover_entry(
        &mut session,
        &mut resolver,
        Some(&parsed),
        [2; 32],
        Vec::new(),
        &mut |_| None,
    );
    assert!(matches!(changed_authority, Err(DiscoveryError::Input(_))));

    let new_view = discover_entry(
        &mut session,
        &mut resolver,
        Some(&parsed),
        [1; 32],
        vec!["value".into()],
        &mut decode,
    )
    .unwrap();
    assert_eq!(new_view.sources["app"].input.key, input.key);
    assert_eq!(new_view.sources["app"].capture.sha256(), capture.sha256());
}

#[test]
fn publication_keeps_the_accepted_graph_after_a_shadow_change() {
    let workspace = tempfile::tempdir().unwrap();
    let cwd = fs::canonicalize(workspace.path()).unwrap();
    let high = cwd.join("high");
    let low = cwd.join("low");
    fs::create_dir(&high).unwrap();
    fs::create_dir(&low).unwrap();
    let entry = cwd.join("app.py");
    let old = low.join("provider.py");
    let new = high.join("provider.py");
    fs::write(&entry, "import provider\n").unwrap();
    fs::write(&old, "value = 1\n").unwrap();
    let plan = SearchPlan::of_program([high, low]);
    let target = TargetMinor::Py315;
    let stage = |session: &mut OwnerSession, operation| {
        session
            .stage_filesystem_revision(
                FilesystemRevisionRequest {
                    operation,
                    cwd: &cwd,
                    graph: DiscoveryRequest {
                        support: SupportRoots::default(),
                        plan: &plan,
                        entries: vec![DiscoveryEntry::File(entry.clone())],
                        target,
                        platform: None,
                        prior: None,
                        fixed: &BTreeMap::new(),
                        admission: &SourceAdmissionPolicy::default(),
                        sdk_sources: SdkSources::Checkout(None),
                        plan_lowering: true,
                        diagnostic_authority: [0; 32],
                    },
                },
                |name, _, _| Ok(Some(unsealed(name))),
                |_| panic!("all files are valid"),
            )
            .unwrap()
    };
    let mut session = OwnerSession::default();
    let original = stage(&mut session, 1);
    let old_graph = Arc::clone(&original.sources);
    session
        .publish_filesystem_revision(original, |fence| fence.commit(|| Ok(())))
        .unwrap();

    // A shadow can appear while the publisher obtains custody.
    // Validation must still reject it before the first write.
    let stale = stage(&mut session, 2);
    assert_eq!(stale.sources.sources["provider"].capture.path(), old);
    assert_eq!(
        session
            .publish_filesystem_revision(stale, |fence| {
                fs::write(&new, "value = 2\n").unwrap();
                fence.commit(|| -> Result<(), String> {
                    panic!("a rejected graph cannot publish output")
                })
            })
            .unwrap_err(),
        "filesystem provider changed during build: provider"
    );
    assert!(Arc::ptr_eq(
        session.filesystem.admitted.as_ref().unwrap(),
        &old_graph
    ));

    let recovered = stage(&mut session, 2);
    assert_eq!(recovered.sources.sources["provider"].capture.path(), new);
    let superseded = stage(&mut session, 2);
    let failed = stage(&mut session, 2);
    assert_eq!(
        session
            .publish_filesystem_revision(failed, |fence| {
                fence.commit(|| Err::<(), _>("output commit failed".into()))
            })
            .unwrap_err(),
        "output commit failed"
    );
    assert!(Arc::ptr_eq(
        session.filesystem.admitted.as_ref().unwrap(),
        &old_graph
    ));

    session
        .publish_filesystem_revision(recovered, |fence| fence.commit(|| Ok(())))
        .unwrap();
    assert_eq!(
        session
            .publish_filesystem_revision::<()>(superseded, |_| {
                panic!("a superseded graph cannot publish output")
            })
            .unwrap_err(),
        "filesystem graph has been superseded"
    );
    assert_eq!(session.revisions.slots.len(), 2);
    assert_eq!(
        session.filesystem.admitted.as_ref().unwrap().sources["provider"]
            .capture
            .path(),
        new
    );
}

#[test]
fn selected_file_is_rechecked_under_publication_custody() {
    let workspace = tempfile::tempdir().unwrap();
    let cwd = fs::canonicalize(workspace.path()).unwrap();
    let original_root = Path::new("original");
    let replacement_root = Path::new("replacement");
    let alias = Path::new("candidate");
    let old = cwd.join(original_root).join("command.py");
    let replacement = cwd.join(replacement_root).join("command.py");
    let selector = alias.join("command.py");
    fs::create_dir(cwd.join(original_root)).unwrap();
    fs::create_dir(cwd.join(replacement_root)).unwrap();
    fs::write(&old, "value = 1\n").unwrap();
    fs::write(&replacement, "value = 2\n").unwrap();
    link_directory(&cwd, alias, original_root);

    let plan = SearchPlan::of_program([cwd.clone()]);
    let stage = |session: &mut OwnerSession, operation| {
        session
            .stage_filesystem_revision(
                FilesystemRevisionRequest {
                    operation,
                    cwd: &cwd,
                    graph: DiscoveryRequest {
                        plan: &plan,
                        entries: vec![DiscoveryEntry::File(selector.clone())],
                        support: SupportRoots::default(),
                        target: TargetMinor::Py315,
                        platform: None,
                        prior: None,
                        fixed: &BTreeMap::new(),
                        admission: &SourceAdmissionPolicy::default(),
                        sdk_sources: SdkSources::Checkout(None),
                        plan_lowering: true,
                        diagnostic_authority: [0; 32],
                    },
                },
                |name, _, _| Ok(Some(unsealed(name))),
                |_| panic!("both sources parse"),
            )
            .unwrap()
    };
    let mut session = OwnerSession::default();
    let staged = stage(&mut session, 1);
    let original = &staged.sources.sources["original.command"].capture;
    assert_eq!(original.path(), old);
    assert!(original.is_current());
    unlink_directory(&cwd.join(alias));
    link_directory(&cwd, alias, replacement_root);
    let error = session
        .publish_filesystem_revision(staged, |fence| {
            fence.commit(|| -> Result<(), String> { panic!("stale file cannot publish") })
        })
        .unwrap_err();
    assert_eq!(
        error,
        format!("entry file changed during build: {}", selector.display())
    );

    let admitted = stage(&mut session, 2);
    assert_eq!(
        admitted.sources.sources["replacement.command"]
            .capture
            .path(),
        replacement
    );
    session
        .publish_filesystem_revision(admitted, |fence| fence.commit(|| Ok(())))
        .unwrap();
}

#[test]
fn module_entry_admission_and_publication_share_the_import_resolver() {
    let workspace = tempfile::tempdir().unwrap();
    let cwd = fs::canonicalize(workspace.path()).unwrap();
    let source = cwd.join("vendor");
    fs::create_dir(&source).unwrap();
    fs::create_dir(cwd.join("logical")).unwrap();
    fs::write(cwd.join("logical/__init__.py"), "root = True\n").unwrap();
    let init = source.join("__init__.py");
    fs::write(
        source.join("helper.py"),
        "def replace(frame):\n    frame.f_locals['x'] = 1\n",
    )
    .unwrap();
    let main = source.join("__main__.py");
    fs::write(&init, "value = 1\n").unwrap();
    let mut plan = SearchPlan::of_program([cwd.clone()]);
    plan.alias_package("logical.vendor", SearchRoot::program(source))
        .unwrap();
    let target = TargetMinor::Py315;
    let mut resolver = FilesystemResolver::new(&cwd, target).unwrap();
    let mut session = OwnerSession::default();
    let fixed = BTreeMap::new();
    let run = |session: &mut OwnerSession, resolver: &mut FilesystemResolver, prior| {
        discover(
            session,
            resolver,
            DiscoveryRequest {
                support: SupportRoots::default(),
                plan: &plan,
                entries: vec![DiscoveryEntry::Module(
                    ModuleName::new_static("logical.vendor").unwrap(),
                )],
                target,
                platform: None,
                prior,
                fixed: &fixed,
                admission: &SourceAdmissionPolicy::default(),
                sdk_sources: SdkSources::Checkout(None),
                plan_lowering: true,
                diagnostic_authority: [0; 32],
            },
            |name, _, _| Ok(Some(unsealed(name))),
            |_| panic!("valid sources must never need a diagnostic"),
        )
        .unwrap()
    };
    let first = run(&mut session, &mut resolver, None);
    assert_eq!(first.sources["logical.vendor"].capture.path(), init);
    first.validate().unwrap();

    assert!(
        first.sources["logical.vendor"]
            .input
            .premise
            .frame_locals_writer
            .is_none()
    );
    fs::write(
        &main,
        "from logical.vendor import helper\nhelper.replace(unknown)\n",
    )
    .unwrap();
    assert_eq!(
        first.validate().unwrap_err(),
        "entry module changed during build: logical.vendor"
    );
    resolver.synchronize(std::slice::from_ref(&main)).unwrap();
    let next = run(&mut session, &mut resolver, Some(&first));
    assert_eq!(next.sources["logical.vendor.__main__"].capture.path(), main);
    assert_eq!(next.sources["logical.vendor"].capture.path(), init);
    assert!(
        next.program
            .demand()
            .modules
            .contains_key(&next.sources["logical"].input.id)
    );
    assert_eq!(
        namespace::wire_premise(&next.sources["logical.vendor"].input.premise, None)
            .frame_locals_writer
            .as_deref(),
        Some("logical.vendor.helper:2")
    );
    next.validate().unwrap();
}

#[test]
fn a_root_owns_source_admission_and_reuses_syntax_across_byte_generations() {
    let workspace = tempfile::tempdir().unwrap();
    let cwd = fs::canonicalize(workspace.path()).unwrap();
    let entry = cwd.join("app.py");
    let plugins = cwd.join("plugins");
    let support = plugins.join("support.py");
    fs::create_dir_all(&plugins).unwrap();
    fs::write(
        &entry,
        "from plugins.support import value\ndef dormant():\n    import unused\n    import optional\n",
    )
    .unwrap();
    fs::write(cwd.join("unused.py"), "raise RuntimeError\n").unwrap();
    let original = b"value = 73\n";
    let edited = b"\xef\xbb\xbfvalue = 73\r\n";
    fs::write(&support, original).unwrap();
    let target = TargetMinor::Py315;
    let mut resolver = FilesystemResolver::new(&cwd, target).unwrap();
    let mut session = OwnerSession::default();
    let run = |session: &mut OwnerSession, resolver: &mut FilesystemResolver, prior| {
        discover(
            session,
            resolver,
            DiscoveryRequest {
                support: SupportRoots::default(),
                plan: &SearchPlan::of_program([cwd.clone()]),
                entries: vec![DiscoveryEntry::File(entry.clone())],
                target,
                platform: None,
                prior,
                fixed: &BTreeMap::new(),
                admission: &SourceAdmissionPolicy::default(),
                sdk_sources: SdkSources::Checkout(None),
                plan_lowering: true,
                diagnostic_authority: [0; 32],
            },
            |name, _, _| Ok(Some(unsealed(name))),
            |_| panic!("valid sources must never need a diagnostic"),
        )
        .unwrap()
    };
    let first = run(&mut session, &mut resolver, None);
    first.validate().unwrap();
    assert_eq!(first.program.pending_providers().count(), 0);
    assert_eq!(first.settling_passes, 2);
    assert_eq!(
        first.sources.keys().map(String::as_str).collect::<Vec<_>>(),
        ["app", "plugins.support", "unused"]
    );
    let app = &first.sources["app"].input;
    let unused = first.sources["unused"].input.id;
    let plan = first.lowering.as_ref().unwrap();
    assert!(plan.provider_queries.is_empty());
    assert!(plan.dependencies[&app.id].contains(&unused));
    assert!(!plan.dependencies.contains_key(&unused));
    assert!(!first.program.demand().modules.contains_key(&unused));
    assert!(
        !first
            .program
            .reached_providers()
            .any(|(owner, name, _)| owner == app.id && name == "optional")
    );
    assert_eq!(
        first.resolved["optional"].admission(),
        SourceAdmission::ObservedAbsent
    );
    let AdmittedSource {
        input: source_before,
        capture: physical_before,
        ..
    } = &first.sources["plugins.support"];
    let (namespace, portions) = &first.namespaces["plugins"];
    assert_eq!(portions, std::slice::from_ref(&plugins));
    assert_eq!(
        reached(&first, app.id, "plugins"),
        SourceAdmission::Leaf(*namespace, ProgramLeafKind::Namespace)
    );
    assert_eq!(
        reached(&first, app.id, "plugins.support"),
        SourceAdmission::Admitted(source_before.id)
    );
    assert_eq!(
        *physical_before.sha256(),
        <[u8; 32]>::from(Sha256::digest(original))
    );

    fs::write(&support, edited).unwrap();
    assert!(
        first
            .validate()
            .unwrap_err()
            .starts_with("source changed during build:")
    );
    resolver
        .synchronize(std::slice::from_ref(&support))
        .unwrap();
    let second = run(&mut session, &mut resolver, Some(&first));
    let AdmittedSource {
        input: source_after,
        capture: physical_after,
        ..
    } = &second.sources["plugins.support"];
    assert_eq!(
        *physical_after.sha256(),
        <[u8; 32]>::from(Sha256::digest(edited))
    );
    assert_ne!(physical_after.sha256(), physical_before.sha256());
    assert_eq!(source_before.id, source_after.id);
    assert_eq!(source_before.key, source_after.key);
    assert!(Arc::ptr_eq(&source_before.source, &source_after.source));
    assert!(Arc::ptr_eq(
        &first.sources["app"].capture,
        &second.sources["app"].capture
    ));

    let unchanged = run(&mut session, &mut resolver, Some(&second));
    assert!(Arc::ptr_eq(&second.program, &unchanged.program));
    assert!(Arc::ptr_eq(
        second.lowering.as_ref().unwrap(),
        unchanged.lowering.as_ref().unwrap()
    ));
    assert!(Arc::ptr_eq(
        physical_after,
        &unchanged.sources["plugins.support"].capture
    ));

    let initializer = plugins.join("__init__.py");
    let registration = cwd.join("registration.py");
    fs::write(&initializer, "import registration\n").unwrap();
    fs::write(&registration, "value = 17\n").unwrap();
    fs::remove_file(&support).unwrap();
    resolver
        .synchronize(&[initializer, registration, support.clone()])
        .unwrap();
    let third = run(&mut session, &mut resolver, Some(&unchanged));
    let root = third.sources["app"].input.id;
    let package = third.sources["plugins"].input.id;
    let dependency = third.sources["registration"].input.id;
    assert_eq!(third.program.pending_providers().count(), 0);
    assert_eq!(
        reached(&third, root, "plugins"),
        SourceAdmission::Admitted(package)
    );
    assert_eq!(
        reached(&third, root, "plugins.support"),
        SourceAdmission::ObservedAbsent
    );
    assert_eq!(
        reached(&third, package, "registration"),
        SourceAdmission::Admitted(dependency)
    );
    assert!(!third.sources.contains_key("plugins.support"));
    assert!(!third.namespaces.contains_key("plugins"));
    third.validate().unwrap();
    // No watcher event reached the resident database. Negative lookup
    // revalidation still rejects a newly available provider.
    fs::write(&support, original).unwrap();
    assert_eq!(
        third.validate().unwrap_err(),
        "filesystem provider changed during build: plugins.support"
    );
}

#[test]
fn initializer_import_depth_does_not_restart_program_settlement() {
    const CHAIN: usize = 48;
    let workspace = tempfile::tempdir().unwrap();
    let cwd = fs::canonicalize(workspace.path()).unwrap();
    let entry = cwd.join("app.py");
    fs::write(&entry, "import layer_0\n").unwrap();
    for index in 0..CHAIN {
        let source = if index + 1 == CHAIN {
            "import layer_0\n".into()
        } else {
            format!("import layer_{}\n", index + 1)
        };
        fs::write(cwd.join(format!("layer_{index}.py")), source).unwrap();
    }
    let target = TargetMinor::Py315;
    let mut resolver = FilesystemResolver::new(&cwd, target).unwrap();
    let mut session = OwnerSession::default();
    let run = |session: &mut OwnerSession, resolver: &mut FilesystemResolver, prior| {
        discover(
            session,
            resolver,
            DiscoveryRequest {
                support: SupportRoots::default(),
                plan: &SearchPlan::of_program([cwd.clone()]),
                entries: vec![DiscoveryEntry::File(entry.clone())],
                target,
                platform: None,
                prior,
                fixed: &BTreeMap::new(),
                admission: &SourceAdmissionPolicy::default(),
                sdk_sources: SdkSources::Checkout(None),
                plan_lowering: false,
                diagnostic_authority: [0; 32],
            },
            |name, _, _| Ok(Some(unsealed(name))),
            |_| panic!("valid sources must never need a diagnostic"),
        )
        .unwrap()
    };
    let answer = run(&mut session, &mut resolver, None);
    assert_eq!(answer.settling_passes, 1);
    assert_eq!(answer.sources.len(), CHAIN + 1);
    assert_eq!(answer.program.demand().modules.len(), CHAIN + 1);
    assert_eq!(answer.program.pending_providers().count(), 0);

    let relay = cwd.join("relay.py");
    fs::write(&relay, "def activate():\n    import layer_0\n").unwrap();
    fs::write(&entry, "from relay import activate\nactivate()\n").unwrap();
    resolver.synchronize(&[entry.clone(), relay]).unwrap();
    let reached = run(&mut session, &mut resolver, Some(&answer));
    assert_eq!(reached.settling_passes, 2);
    assert_eq!(reached.program.demand().modules.len(), CHAIN + 2);

    fs::write(&entry, "from relay import activate\n").unwrap();
    resolver.synchronize(std::slice::from_ref(&entry)).unwrap();
    let dormant = run(&mut session, &mut resolver, Some(&reached));
    assert_eq!(dormant.settling_passes, 1);
    assert_eq!(dormant.program.demand().modules.len(), 2);
    assert!(!dormant.sources.contains_key("layer_0"));
}

#[test]
fn selected_sdk_package_keeps_one_root_and_validates_only_that_scope() {
    let workspace = tempfile::tempdir().unwrap();
    let cwd = fs::canonicalize(workspace.path()).unwrap();
    let project = cwd.join("project");
    let tools = cwd.join("tools");
    let package = tools.join("distribution");
    let sdk = package.join("sdk");
    let legacy = cwd.join("legacy");
    for root in [&project, &sdk, &legacy] {
        fs::create_dir_all(root.join("sealed")).unwrap();
        fs::write(root.join("sealed/__init__.py"), "pass\n").unwrap();
        fs::write(root.join("ordinary.py"), "pass\n").unwrap();
    }
    let entry = project.join("app.py");
    let available = sdk.join("sealed/available.py");
    let absent = sdk.join("sealed/unavailable.py");
    fs::write(
        &entry,
        "import ordinary\nimport sealed.available\nimport sealed.unavailable\nimport process_bridge\nimport frozen_helper\nimport target_refused\n",
    )
    .unwrap();
    fs::write(&available, "value = 17\n").unwrap();
    fs::write(legacy.join("sealed/unavailable.py"), "value = 99\n").unwrap();
    for name in ["process_bridge", "frozen_helper", "target_refused"] {
        fs::write(project.join(format!("{name}.py")), "raise RuntimeError\n").unwrap();
    }
    fs::write(project.join("process_support.py"), "pass\n").unwrap();

    // A checkout can offer both the distribution and the program's src.
    // Its independently packaged libraries remain available, its host
    // startup module and undeclared compiler internals do not.
    fs::create_dir(tools.join("unpublished")).unwrap();
    fs::write(tools.join("unpublished/__init__.py"), "pass\n").unwrap();
    fs::create_dir(tools.join("library")).unwrap();
    fs::write(tools.join("library/__init__.py"), "pass\n").unwrap();
    fs::write(tools.join("library/member.py"), "pass\n").unwrap();
    fs::write(tools.join("startup.py"), "pass\n").unwrap();
    let mut plan =
        SearchPlan::of_program([project.clone(), tools.clone(), legacy.clone(), sdk.clone()]);
    let policy = wire::ProgramSdkSearch {
        stdlib_modules: vec!["sealed".into()],
        extension_modules: vec!["optional".into()],
        extension_suffixes: Vec::new(),
        toolchain_package: "distribution".into(),
        guest_sources: vec!["distribution.public".into(), "library".into()],
        regression_package: "suite".into(),
        regression_data: "suite.fixtures".into(),
        use_checkout_tests: false,
    };
    let target = TargetMinor::Py315;
    let distribution = |kind| {
        RootTable::new(&[wire::ProgramRoot {
            path: tools.to_str().unwrap().into(),
            kind,
        }])
        .unwrap()
    };
    let mut installed = plan.clone();
    apply_sdk_search(
        &mut installed,
        &sdk,
        &policy,
        target,
        &distribution(wire::ProgramRootKind::External),
    )
    .unwrap();
    apply_sdk_search(
        &mut plan,
        &sdk,
        &policy,
        target,
        &distribution(wire::ProgramRootKind::Program),
    )
    .unwrap();
    fs::write(package.join("__init__.py"), "pass\n").unwrap();
    fs::write(package.join("public.py"), "pass\n").unwrap();
    fs::write(package.join("private.py"), "pass\n").unwrap();
    let optional = project.join("optional.py");
    let provider = sdk.join("optional.py");
    fs::write(&optional, "pass\n").unwrap();
    let mut resolver = FilesystemResolver::new(&cwd, target).unwrap();
    let source = |file, owner| FilesystemProvider::Source {
        file,
        is_package: false,
        owner,
    };
    let site = resolver.search_plan(&installed);
    assert_eq!(
        site.resolve("startup").unwrap(),
        source(tools.join("startup.py"), RootOwner::Program)
    );
    assert_eq!(
        site.resolve("distribution.private").unwrap(),
        FilesystemProvider::Absent
    );
    let search = resolver.search_plan(&plan);
    assert_eq!(
        search.resolve("unpublished").unwrap(),
        FilesystemProvider::Absent
    );
    assert_eq!(
        search.resolve("startup").unwrap(),
        FilesystemProvider::Absent
    );
    assert_eq!(
        search.resolve("library.member").unwrap(),
        source(tools.join("library/member.py"), RootOwner::Toolchain)
    );
    assert_eq!(
        search.resolve("distribution").unwrap(),
        FilesystemProvider::Source {
            file: package.join("__init__.py"),
            is_package: true,
            owner: RootOwner::Toolchain,
        }
    );
    assert_eq!(
        search.resolve("distribution.public").unwrap(),
        source(package.join("public.py"), RootOwner::Toolchain)
    );
    assert_eq!(
        search.resolve("distribution.private").unwrap(),
        FilesystemProvider::Absent
    );
    assert_eq!(
        search.resolve("optional").unwrap(),
        source(optional.clone(), RootOwner::Program)
    );
    fs::write(&provider, "pass\n").unwrap();
    resolver
        .synchronize(std::slice::from_ref(&provider))
        .unwrap();
    assert_eq!(
        resolver.search_plan(&plan).resolve("optional").unwrap(),
        source(provider.clone(), RootOwner::Toolchain)
    );
    fs::remove_file(&provider).unwrap();
    resolver
        .synchronize(std::slice::from_ref(&provider))
        .unwrap();
    assert_eq!(
        resolver.search_plan(&plan).resolve("optional").unwrap(),
        source(optional, RootOwner::Program)
    );
    let mut session = OwnerSession::default();
    let expected: [u8; 32] = Sha256::digest(b"value = 17\n").into();
    let fixed = BTreeMap::from([
        (
            "process_bridge".into(),
            FixedProvider::NativeArtifact {
                body: NativeBody::Artifact([1; 32]),
                runtime_imports: Arc::from([module_name("process_support").unwrap()]),
            },
        ),
        ("frozen_helper".into(), FixedProvider::RuntimeOnly),
        ("target_refused".into(), FixedProvider::PolicyExcluded),
    ]);
    let with_pin =
        |session: &mut OwnerSession, resolver: &mut FilesystemResolver, prior, expected, pin| {
            let members = BTreeMap::from([
                (
                    PathBuf::from("sealed/__init__.py"),
                    Sha256::digest(b"pass\n").into(),
                ),
                (PathBuf::from("sealed/available.py"), expected),
            ]);
            discover(
                session,
                resolver,
                DiscoveryRequest {
                    support: SupportRoots::default(),
                    plan: &plan,
                    entries: vec![DiscoveryEntry::File(entry.clone())],
                    target,
                    platform: None,
                    prior,
                    fixed: &fixed,
                    admission: &SourceAdmissionPolicy::default(),
                    sdk_sources: SdkSources::Installed {
                        root: &sdk,
                        members: &members,
                    },
                    plan_lowering: true,
                    diagnostic_authority: [0; 32],
                },
                |name, _, _| {
                    let mut policy = unsealed(name);
                    if name == "sealed.available" {
                        policy.pinned = pin;
                    }
                    Ok(Some(policy))
                },
                |_| panic!("valid sources must never need a diagnostic"),
            )
        };
    let run = |session: &mut OwnerSession, resolver: &mut FilesystemResolver, prior, expected| {
        with_pin(session, resolver, prior, expected, None)
    };
    let answer = with_pin(&mut session, &mut resolver, None, expected, Some(expected)).unwrap();
    for prior in [None, Some(&answer)] {
        assert_eq!(
            with_pin(&mut session, &mut resolver, prior, expected, Some([0; 32])).err(),
            Some(DiscoveryError::Input(format!(
                "conflicting source digests for sealed.available at {}",
                available.display()
            )))
        );
    }

    let root = answer.sources["app"].input.id;
    assert_eq!(
        answer.sources["ordinary"].capture.path(),
        project.join("ordinary.py")
    );
    assert_eq!(
        answer.sources["sealed"].capture.path(),
        sdk.join("sealed/__init__.py")
    );
    assert_eq!(answer.sources["sealed.available"].capture.path(), available);
    assert_eq!(
        reached(&answer, root, "sealed.unavailable"),
        SourceAdmission::ObservedAbsent
    );
    assert_eq!(
        reached(&answer, root, "process_bridge"),
        SourceAdmission::Leaf(
            answer.native_artifacts["process_bridge"].0,
            ProgramLeafKind::NativeArtifact
        )
    );
    assert_eq!(
        reached(&answer, root, "frozen_helper"),
        SourceAdmission::RuntimeOnly
    );
    assert_eq!(
        reached(&answer, root, "target_refused"),
        SourceAdmission::PolicyExcluded
    );
    assert_eq!(answer.sources.len(), 5);
    assert_eq!(answer.settling_passes, 2);
    assert_eq!(answer.lowering_plans, 1);
    let native = answer.native_artifacts["process_bridge"].0;
    let lowering = answer.lowering.as_ref().unwrap();
    assert!(lowering.dependencies[&root].contains(&native));
    assert!(!lowering.dependencies.contains_key(&native));
    assert_eq!(
        namespace::wire_premise(&answer.sources["app"].input.premise, None)
            .frame_locals_writer
            .as_deref(),
        Some("a native extension module")
    );
    answer.validate().unwrap();

    fs::write(project.join("sealed/unavailable.py"), "value = 100\n").unwrap();
    answer.validate().unwrap();
    fs::write(&absent, "value = 101\n").unwrap();
    assert_eq!(
        answer.validate().unwrap_err(),
        "filesystem provider changed during build: sealed.unavailable"
    );
    resolver.synchronize(std::slice::from_ref(&absent)).unwrap();
    assert_eq!(
        run(&mut session, &mut resolver, Some(&answer), expected).err(),
        Some(DiscoveryError::Input(format!(
            "unlisted SDK source: {}",
            absent.display()
        )))
    );
    fs::remove_file(&absent).unwrap();
    resolver.synchronize(&[absent]).unwrap();
    let unlisted_namespace = sdk.join("sealed/unavailable");
    fs::create_dir(&unlisted_namespace).unwrap();
    resolver
        .synchronize(std::slice::from_ref(&unlisted_namespace))
        .unwrap();
    assert_eq!(
        run(&mut session, &mut resolver, Some(&answer), expected).err(),
        Some(DiscoveryError::Input(format!(
            "unlisted SDK namespace: {}",
            unlisted_namespace.display()
        )))
    );
    fs::remove_dir(&unlisted_namespace).unwrap();
    resolver.synchronize(&[unlisted_namespace]).unwrap();

    let wrong_digest = Sha256::digest(b"value = 18\n").into();
    let expected_error = format!(
        "SDK source differs from its manifest: {}",
        available.display()
    );
    assert_eq!(
        run(&mut session, &mut resolver, Some(&answer), wrong_digest).err(),
        Some(DiscoveryError::Input(expected_error.clone()))
    );
    let sealed = sdk.strip_prefix(&cwd).unwrap().join("sealed");
    let outside = Path::new("outside");
    fs::rename(cwd.join(&sealed), cwd.join(outside)).unwrap();
    link_directory(&cwd, &sealed, outside);
    resolver.synchronize(&[cwd.join(&sealed)]).unwrap();
    assert!(matches!(
        run(&mut session, &mut resolver, Some(&answer), expected),
        Err(DiscoveryError::Input(message)) if message.starts_with("cannot capture source ")
    ));
    unlink_directory(&cwd.join(&sealed));
    fs::rename(cwd.join(outside), cwd.join(&sealed)).unwrap();
    resolver.synchronize(&[cwd.join(sealed)]).unwrap();
    fs::write(&available, "value = 18\n").unwrap();
    assert_eq!(
        run(&mut session, &mut resolver, Some(&answer), expected).err(),
        Some(DiscoveryError::Input(expected_error))
    );
}

#[test]
fn upstream_release_is_checked_even_before_any_member_is_requested() {
    let target = TargetMinor::Py315;
    let (release, members) = inventory(target.minor()).unwrap();
    let roots = RootTable::new(&[wire::ProgramRoot {
        kind: wire::ProgramRootKind::Upstream,
        path: std::env::current_dir().unwrap().display().to_string(),
    }])
    .unwrap();
    let mut search = SearchPlan::new(Vec::new());
    let mut declaration = wire::UpstreamStdlib {
        root: 0,
        release: format!("{release}.other"),
    };
    assert!(UpstreamStdlib::from_input(&roots, &declaration, &[], target, &mut search).is_err());
    declaration.release = release.into();
    let lib = UpstreamStdlib::from_input(&roots, &declaration, &[], target, &mut search).unwrap();
    for member in members {
        assert_eq!(lib.member(member.name).unwrap().relative, member.relative);
    }
}

#[test]
fn indexed_members_follow_the_selected_package_and_respect_startup_precedence() {
    let workspace = tempfile::tempdir().unwrap();
    let cwd = fs::canonicalize(workspace.path()).unwrap();
    let app = cwd.join("app");
    let lib = cwd.join("Lib");
    for root in [&app, &lib] {
        fs::create_dir_all(root.join("email")).unwrap();
        fs::write(root.join("email/__init__.py"), "pass\n").unwrap();
        fs::write(root.join("abc.py"), "pass\n").unwrap();
    }
    fs::write(lib.join("email/message.py"), "pass\n").unwrap();
    fs::write(lib.join("unlisted.py"), "pass\n").unwrap();
    let target = TargetMinor::Py315;
    let roots = RootTable::new(&[wire::ProgramRoot {
        kind: wire::ProgramRootKind::Upstream,
        path: lib.display().to_string(),
    }])
    .unwrap();
    let declaration = wire::UpstreamStdlib {
        root: 0,
        release: inventory(target.minor()).unwrap().0.into(),
    };
    let mut plan = SearchPlan::of_program([app.clone()]);
    UpstreamStdlib::from_input(&roots, &declaration, &["abc".into()], target, &mut plan).unwrap();
    let mut resolver = FilesystemResolver::new(&cwd, target).unwrap();
    let search = resolver.search_plan(&plan);
    assert_eq!(
        search.resolve("email").unwrap(),
        FilesystemProvider::Source {
            file: app.join("email/__init__.py"),
            is_package: true,
            owner: RootOwner::Program,
        }
    );
    assert_eq!(
        search.resolve("email.message").unwrap(),
        FilesystemProvider::Absent
    );
    assert_eq!(
        search.resolve("abc").unwrap(),
        FilesystemProvider::Source {
            file: lib.join("abc.py"),
            is_package: false,
            owner: RootOwner::Toolchain,
        }
    );
    assert_eq!(
        search.resolve("unlisted").unwrap(),
        FilesystemProvider::Absent
    );
}

#[test]
fn guarded_import_reopens_when_a_binding_or_provider_changes() {
    let workspace = tempfile::tempdir().unwrap();
    let cwd = fs::canonicalize(workspace.path()).unwrap();
    let entry = cwd.join("app.py");
    let provider = cwd.join("provider.py");
    let client = cwd.join("client.py");
    fs::write(&entry, "import client\n").unwrap();
    fs::write(
        &client,
        "try:\n    try:\n        from provider import left, right\n    except ImportError:\n        import fallback\nexcept ValueError:\n    import outer_handler\n",
    )
    .unwrap();
    fs::write(cwd.join("fallback.py"), "seen=True\n").unwrap();
    fs::write(cwd.join("outer_handler.py"), "seen=True\n").unwrap();
    fs::write(&provider, "left=1\nright=2\n").unwrap();
    let target = TargetMinor::Py315;
    let mut resolver = FilesystemResolver::new(&cwd, target).unwrap();
    let mut session = OwnerSession::default();
    let run = |session: &mut OwnerSession,
               resolver: &mut FilesystemResolver,
               prior: Option<&DiscoveredSources>| {
        discover(
            session,
            resolver,
            DiscoveryRequest {
                support: SupportRoots::default(),
                plan: &SearchPlan::of_program([cwd.clone()]),
                entries: vec![DiscoveryEntry::File(entry.clone())],
                target,
                platform: None,
                prior,
                fixed: &BTreeMap::new(),
                admission: &SourceAdmissionPolicy::default(),
                sdk_sources: SdkSources::Checkout(None),
                plan_lowering: false,
                diagnostic_authority: [0; 32],
            },
            |name, _, _| Ok(Some(unsealed(name))),
            |_| panic!("valid sources must never need a diagnostic"),
        )
        .unwrap()
    };

    let environment = molt_ir::backend_environment::BackendEnvironment::default();
    let profile = cwd.join("profile.jsonl");
    environment.begin_profile(&profile).unwrap();
    session.revisions.profile = environment.profile().cloned();
    let reaches = |answer: &DiscoveredSources| {
        answer
            .program
            .demand()
            .modules
            .contains_key(&answer.sources["fallback"].input.id)
    };
    let mut answer = run(&mut session, &mut resolver, None);
    assert!(!reaches(&answer));
    assert!(
        answer
            .program
            .demand()
            .modules
            .contains_key(&answer.sources["outer_handler"].input.id)
    );
    for (source, expected) in [
        ("left=1\n", true),
        ("import unverified_dependency\nleft=1\nright=2\n", true),
        ("left=1\nright=2\nraise ImportError\n", true),
        ("left=1\nright=2\nglobals().pop('right',None)\n", true),
        (
            "from _intrinsics import require_intrinsic as require\nleft=1\nright=require('molt_abc_init')\nglobals().pop('require',None)\n",
            false,
        ),
        ("left=1\nright=2\n", false),
    ] {
        fs::write(&provider, source).unwrap();
        resolver
            .synchronize(std::slice::from_ref(&provider))
            .unwrap();
        answer = run(&mut session, &mut resolver, Some(&answer));
        assert_eq!(reaches(&answer), expected, "{source}");
    }
    fs::write(
        &entry,
        "import provider\ndel provider.right\nimport client\n",
    )
    .unwrap();
    resolver.synchronize(std::slice::from_ref(&entry)).unwrap();
    assert!(reaches(&run(&mut session, &mut resolver, Some(&answer))));
    fs::write(&provider, "left=1\nright=2\n").unwrap();
    for (value, expected) in [
        ("False", false),
        ("opaque()", true),
        ("True", false),
        ("False; spec._initializing = opaque()", true),
    ] {
        fs::write(
            &entry,
            format!("class Spec: pass\nspec=Spec()\ndef opaque(): return spec\nspec._initializing = {value}\nimport client\n"),
        )
        .unwrap();
        resolver
            .synchronize(&[entry.clone(), provider.clone()])
            .unwrap();
        answer = run(&mut session, &mut resolver, Some(&answer));
        assert!(!answer.redirects.spec_writers.is_empty());
        // No writer changes sys.modules. A non-boolean initialization
        // flag can run a truth hook, so the handler must be reachable even
        // with the same provider. Exercise the incremental result itself.
        assert!(!answer.redirects.redirects("provider"), "{value}");
        assert_eq!(reaches(&answer), expected, "{value}");
    }
    environment.profile().unwrap().finish().unwrap();
    assert!(fs::read_to_string(profile).unwrap().lines().any(|line| {
        let event: serde_json::Value = serde_json::from_str(line).unwrap();
        event["result"] == "refused"
            && line.contains("unverified_dependency")
            && line.contains("client")
    }));
}

#[test]
fn initializer_selection_preserves_entry_and_reached_writers() {
    let workspace = tempfile::tempdir().unwrap();
    let cwd = fs::canonicalize(workspace.path()).unwrap();
    let entry = cwd.join("entry.py");
    fs::write(
        &entry,
        "if __name__ == '__main__': import entry_arm, entry\nelse: import imported_arm\nimport assigned, mapped, ordinary, late, holder, carried, hidden, public_name, unknown_name\nfrom setters import sink\nholder.provider = carried\nholder.provider.run()\nimport cycle_reader, active_reader\nimport sys, replacement\nsys.modules['redirected_provider'] = replacement\nimport redirected_reader\ndef via_setter(): import setter_arm\nsink.callback = via_setter\n",
    )
    .unwrap();
    fs::write(
        cwd.join("assigned.py"),
        "__name__ = '__main__'\nif __name__ == '__main__': import assigned_arm\n",
    )
    .unwrap();
    fs::write(
        cwd.join("mapped.py"),
        "def write(key): globals()[key] = '__main__'\nwrite('__name__')\nif __name__ == '__main__': import mapped_arm\n",
    ).unwrap();
    fs::write(
        cwd.join("ordinary.py"),
        "tag = __name__\nif tag == '__main__': import dormant\nif tag == 'ordinary': import real\n",
    )
    .unwrap();
    fs::write(
        cwd.join("late.py"),
        "import writer\nif __name__ == '__main__': from reopened import value\n",
    )
    .unwrap();
    fs::write(
        cwd.join("writer.py"),
        "import late\nlate.__name__ = '__main__'\n",
    )
    .unwrap();
    fs::write(cwd.join("reopened.py"), "value = 3\n").unwrap();
    for (name, provider, exports, arm) in [
        ("hidden", "implicit", "", "private_only"),
        (
            "public_name",
            "explicit",
            "__all__ = ['__name__']\n",
            "explicit_arm",
        ),
        (
            "unknown_name",
            "dynamic",
            "__all__ = list(('__name__',))\n",
            "unknown_arm",
        ),
    ] {
        fs::write(
            cwd.join(format!("{name}.py")),
            format!("from {provider} import *\nif __name__ == '__main__': import {arm}\n"),
        )
        .unwrap();
        fs::write(
            cwd.join(format!("{provider}.py")),
            format!("__name__ = '__main__'\n{exports}"),
        )
        .unwrap();
        fs::write(cwd.join(format!("{arm}.py")), "").unwrap();
    }
    // Deferred writes elsewhere must not affect an inert cycle. Calling
    // through a provider before it returns does open the very same window.
    fs::write(
        cwd.join("replacement.py"),
        "__all__ = ['__name__']\n__name__ = '__main__'\n",
    )
    .unwrap();
    for (prefix, callback) in [("cycle", ""), ("active", "write()\n"), ("redirected", "")] {
        fs::write(cwd.join(format!("{prefix}_reader.py")),format!(
            "def write():\n    global __name__\n    __name__ = '__main__'\nfrom {prefix}_provider import *\nif __name__ == '__main__': import {prefix}_arm\n"
        )).unwrap();
        fs::write(
            cwd.join(format!("{prefix}_provider.py")),
            format!("from {prefix}_reader import write\n{callback}__all__ = ['write']\n"),
        )
        .unwrap();
        fs::write(cwd.join(format!("{prefix}_arm.py")), "").unwrap();
    }
    fs::write(cwd.join("holder.py"), "def unused(): import unrelated\n").unwrap();
    fs::write(
        cwd.join("carried.py"),
        "def run(): import selected\ndef unused(): import unselected\n",
    )
    .unwrap();
    fs::write(
        cwd.join("setters.py"),
        "class Sink:\n    def __setattr__(self, key, callback): callback()\nsink = Sink()\n",
    )
    .unwrap();
    for name in [
        "unrelated",
        "unselected",
        "selected",
        "setter_arm",
        "explicit_arm",
        "unknown_arm",
        "entry_arm",
        "imported_arm",
        "assigned_arm",
        "mapped_arm",
        "dormant",
        "real",
        "copyreg",
    ] {
        fs::write(cwd.join(format!("{name}.py")), "").unwrap();
    }
    let target = TargetMinor::Py315;
    let mut resolver = FilesystemResolver::new(&cwd, target).unwrap();
    let mut session = OwnerSession::default();
    let answer = discover(
        &mut session,
        &mut resolver,
        DiscoveryRequest {
            support: SupportRoots::default(),
            plan: &SearchPlan::of_program([cwd.clone()]),
            entries: vec![DiscoveryEntry::File(entry.clone())],
            target,
            platform: None,
            prior: None,
            fixed: &BTreeMap::new(),
            admission: &SourceAdmissionPolicy::default(),
            sdk_sources: SdkSources::Checkout(None),
            plan_lowering: false,
            diagnostic_authority: [0; 32],
        },
        |name, _, _| Ok(Some(unsealed(name))),
        |_| panic!("valid sources must never need a diagnostic"),
    )
    .unwrap();
    for arm in [
        "selected",
        "setter_arm",
        "explicit_arm",
        "unknown_arm",
        "entry_arm",
        "imported_arm",
        "assigned_arm",
        "mapped_arm",
        "real",
        "reopened",
        "active_arm",
        "redirected_arm",
    ] {
        assert!(answer.sources.contains_key(arm), "lost {arm}");
    }
    for arm in [
        "dormant",
        "unrelated",
        "unselected",
        "private_only",
        "cycle_arm",
    ] {
        assert!(!answer.sources.contains_key(arm), "spurious {arm}");
    }
}

/// A metaclass that forwards its namespace to `type.__new__` leaves the
/// body's functions dormant. Every other way creation can use the namespace
/// or the new class reaches the method that is reached only that way.
#[test]
fn a_source_metaclass_reaches_only_what_creation_uses() {
    /// A missed `Must` is a false proof. A reached `MustNot` is a lost
    /// proof: the answer is still sound.
    #[derive(Clone, Copy)]
    enum Reach {
        Must,
        MustNot,
    }
    const FORWARD: &str = "        cls = super().__new__(mcls, name, bases, space, **kwargs)\n        _abc_init(cls)\n        return cls\n";
    const HEAD: &str = "from entries import _abc_init, _abc_register\nclass Meta(type):\n    def __new__(mcls, name, bases, space, /, **kwargs):\n";
    const BODY: &str = "    def method(self): import observed\n";
    const REGISTER: &str = "    def register(cls, other): return _abc_register(cls, other)\n";
    let forward = format!("{HEAD}{FORWARD}");
    let plain = format!("from meta import Meta\nclass C(metaclass=Meta):\n{BODY}");
    let used = |creation: &str| (format!("{HEAD}{creation}{FORWARD}"), plain.clone());
    let with_meta = |extra: &str| (format!("{forward}{extra}"), plain.clone());
    let with_app = |app: String| (forward.clone(), app);
    let register = |after: &str| {
        (
            format!("{forward}{REGISTER}"),
            format!(
                "from entries import _abc_register\nfrom meta import Meta\nclass A(metaclass=Meta): pass\nclass C(metaclass=Meta):\n{BODY}{after}"
            ),
        )
    };
    let mut cases = vec![
        ("forwarded", with_meta(""), Reach::MustNot),
        ("instance", with_app(format!("{plain}C()\n")), Reach::MustNot),
        (
            "subclass",
            with_app(format!(
                "from meta import Meta\nclass B(metaclass=Meta): pass\nclass C(B):\n{BODY}"
            )),
            Reach::MustNot,
        ),
        (
            "derived metaclass",
            with_app(format!(
                "from meta import Meta\nclass Sub(Meta):\n    def __new__(cls, name, bases, space):\n        if name != 'C': print(name)\n        return super().__new__(cls, name, bases, space)\nclass C(metaclass=Sub):\n{BODY}"
            )),
            Reach::MustNot,
        ),
        (
            "called method",
            with_app(format!("{plain}C().method()\n")),
            Reach::Must,
        ),
        (
            "namespace value",
            used("        space['method'](None)\n"),
            Reach::Must,
        ),
        (
            "namespace alias",
            used("        kept = space\n        kept['method'](None)\n"),
            Reach::Must,
        ),
        (
            "initializer",
            with_meta("    def __init__(cls, name, bases, space): space['method'](None)\n"),
            Reach::Must,
        ),
        (
            "prepared mapping",
            with_meta(
                "    @classmethod\n    def __prepare__(mcls, name, bases): return Space()\nclass Space(dict):\n    def __setitem__(self, key, value):\n        if callable(value): value(None)\n",
            ),
            Reach::Must,
        ),
        (
            "stored preparation",
            with_meta(
                "class Space(dict):\n    def __setitem__(self, key, value):\n        if callable(value): value(None)\nMeta.__prepare__ = lambda name, bases: Space()\n",
            ),
            Reach::Must,
        ),
        (
            "stored constructor",
            with_meta(
                "def create(mcls, name, bases, space):\n    space['method'](None)\n    return type.__new__(mcls, name, bases, space)\nMeta.__new__ = create\n",
            ),
            Reach::Must,
        ),
        (
            "other binding",
            with_meta(
                "def other(name, bases, space): space['method'](None)\ndef choose(): return other\nimport sys\nif sys.argv: Meta = choose()\n",
            ),
            Reach::Must,
        ),
        (
            "other base",
            (
                format!(
                    "{forward}class Hook(type):\n    @classmethod\n    def __prepare__(mcls, name, bases): return Space()\nclass Space(dict):\n    def __setitem__(self, key, value):\n        if callable(value): value(None)\ndef choose(): return Hook('B', (), {{}})\n"
                ),
                format!(
                    "from meta import choose\nclass B: pass\nimport sys\nif sys.argv: B = choose()\nclass C(B):\n{BODY}"
                ),
            ),
            Reach::Must,
        ),
        (
            "own test",
            with_app(format!(
                "from meta import Meta\nif isinstance(object(), Meta): pass\nclass C(metaclass=Meta):\n{BODY}"
            )),
            Reach::MustNot,
        ),
        (
            "own value",
            with_app(format!(
                "from meta import Meta\nimport sys\nwhile sys.argv: Meta = isinstance(object(), Meta)\nclass C(metaclass=Meta):\n{BODY}"
            )),
            Reach::Must,
        ),
        (
            "metaclass method",
            (
                format!("{forward}    def take(cls, other): return other\n"),
                format!("from meta import Meta\nclass C(metaclass=Meta):\n{BODY}C.take(int)\nC.take(str)\n"),
            ),
            Reach::MustNot,
        ),
        (
            "receiver a callback restores",
            (
                format!("{forward}    def take(cls, other): return other\n"),
                format!(
                    "from meta import Meta\nclass C(metaclass=Meta):\n{BODY}kept = C\ndef restore():\n    globals()['C'] = kept\nC.take(int)\nC.take(str)\n"
                ),
            ),
            Reach::MustNot,
        ),
        (
            "receiver a callback replaces",
            with_app(
                "class D:\n    @staticmethod\n    def take(): import observed\nclass C:\n    @staticmethod\n    def take():\n        global C\n        C = D\nC.take()\nC.take()\n"
                    .into(),
            ),
            Reach::Must,
        ),
        (
            "metaclass method receiver",
            (
                format!(
                    "{forward}    def take(cls): return vars(cls)['method'](None)\nclass Derived(Meta): pass\n"
                ),
                format!("from meta import Derived\nclass C(metaclass=Derived):\n{BODY}C.take()\n"),
            ),
            Reach::Must,
        ),
        (
            "class method receiver",
            with_app(format!(
                "class B:\n    @classmethod\n    def take(cls): return vars(cls)['method'](None)\nclass C(B):\n{BODY}C.take()\n"
            )),
            Reach::Must,
        ),
        (
            "other member",
            with_app(format!(
                "class C:\n    @staticmethod\n    def other(): return None\n{BODY}C.other()\n"
            )),
            Reach::MustNot,
        ),
        (
            "registered",
            register("_abc_register(A, C)\nC.register(int)\n"),
            Reach::MustNot,
        ),
        (
            "registered result",
            register("made = _abc_register(A, C)\nmade.method(None)\n"),
            Reach::Must,
        ),
        (
            "subclass hook argument",
            (
                format!("{forward}{REGISTER}"),
                format!(
                    "from meta import Meta\nclass A(metaclass=Meta):\n    @classmethod\n    def __subclasshook__(cls, other): return vars(other)['method'](None)\nclass C(metaclass=Meta):\n{BODY}from entries import _abc_register\n_abc_register(A, C)\n"
                ),
            ),
            Reach::Must,
        ),
        (
            "subclass check argument",
            (
                format!(
                    "{forward}    def __subclasscheck__(cls, other): return vars(other)['method'](None)\n{REGISTER}"
                ),
                register("_abc_register(A, C)\n").1,
            ),
            Reach::Must,
        ),
        (
            "constructor",
            with_app(format!(
                "class C:\n    def __new__(cls): return super().__new__(cls)\n{BODY}C()\n"
            )),
            Reach::MustNot,
        ),
        (
            "inherited constructor",
            with_app(format!(
                "class B:\n    def __new__(cls): return super().__new__(cls)\nclass C(B):\n    def __new__(cls): return super().__new__(cls)\n{BODY}C()\n"
            )),
            Reach::MustNot,
        ),
        (
            "constructor of an unknown base",
            with_app(format!(
                "import sys\nclass C(getattr(sys, sys.argv[0])):\n    def __new__(cls): return super().__new__(cls)\n{BODY}C()\n"
            )),
            Reach::Must,
        ),
        (
            "constructor of a returned base",
            with_app(format!(
                "import sys\ndef pick(): return getattr(sys, sys.argv[0])\nclass C(pick()):\n    def __new__(cls): return super().__new__(cls)\n{BODY}C()\n"
            )),
            Reach::Must,
        ),
        (
            "derived metaclass method",
            (
                format!(
                    "{forward}class Derived(Meta):\n    def __new__(cls, name, bases, space): return super().__new__(cls, name, bases, space)\n    def unused(cls): import observed\n"
                ),
                "from meta import Derived\nclass C(metaclass=Derived): pass\n".into(),
            ),
            Reach::MustNot,
        ),
        (
            "declared read of a class",
            with_app(
                "from entries import _abc_init\nclass Flag:\n    @property\n    def __isabstractmethod__(self): import observed\nclass C: flag = Flag()\n_abc_init(C)\n"
                    .into(),
            ),
            Reach::Must,
        ),
        (
            "own member of a super call",
            with_app(
                "class B:\n    def take(self): return None\nclass C(B):\n    def take(self): import observed\n    def use(self): return super().take()\nC().use()\n"
                    .into(),
            ),
            Reach::MustNot,
        ),
        (
            "derived member of a super call",
            with_app(
                "class B:\n    def take(self): return None\nclass C(B):\n    def use(self): return super().take()\nclass D(C):\n    def take(self): import observed\nD().use()\n"
                    .into(),
            ),
            Reach::MustNot,
        ),
        (
            "super call of an unknown subclass",
            with_app(
                "import sys\nclass C:\n    def use(self): return super().take()\nclass F:\n    def take(self): import observed\nF()\ngetattr(sys, sys.argv[0])(C, F)\n"
                    .into(),
            ),
            Reach::Must,
        ),
        (
            "super call of an unknown subclass of one class",
            with_app(
                "import sys\nclass C:\n    def use(self): return super().take()\nclass F:\n    def take(self): import observed\nF()\ngetattr(sys, sys.argv[0])(C)\n"
                    .into(),
            ),
            Reach::MustNot,
        ),
        (
            "super call beside an unknown base",
            with_app(
                "import sys\nclass C:\n    def use(self): return super().take()\nclass F:\n    def take(self): import observed\nsys.base = F\nclass D(C, getattr(sys, sys.argv[0])): pass\nD().use()\n"
                    .into(),
            ),
            Reach::Must,
        ),
        (
            "super call beside a base that another module stores",
            with_app(
                "import sys, stores\nclass C:\n    def use(self): return super().take()\nclass D(C, getattr(sys, sys.argv[0])): pass\nD().use()\n"
                    .into(),
            ),
            Reach::Must,
        ),
        // No code of the program stores the class on `sys`.
        (
            "super call beside a base that cannot be the class",
            with_app(
                "import sys\nclass C:\n    def use(self): return super().take()\nclass F:\n    def take(self): import observed\nF()\nclass D(C, getattr(sys, sys.argv[0])): pass\nD().use()\n"
                    .into(),
            ),
            Reach::MustNot,
        ),
        (
            "super call of a made subclass",
            with_app(
                "class C:\n    def use(self): return super().take()\nclass F:\n    def take(self): import observed\nF()\ntype('D', (C, F), {})().use()\n"
                    .into(),
            ),
            Reach::Must,
        ),
        (
            "sibling member of a super call",
            with_app(
                "class B:\n    def take(self): return None\nclass C(B):\n    def use(self): return super().take()\nclass D(B):\n    def take(self): import observed\nclass E(C, D): pass\nE().use()\n"
                    .into(),
            ),
            Reach::Must,
        ),
        (
            "constructor of a sibling base",
            with_app(format!(
                "import sys\nclass E:\n    def __new__(cls): return super().__new__(cls)\nclass F(getattr(sys, sys.argv[0])): pass\nclass D(E, F):\n{BODY}D()\n"
            )),
            Reach::Must,
        ),
        (
            "constructor class",
            with_app(format!(
                "class C:\n    def __new__(cls):\n        vars(cls)['method'](None)\n        return super().__new__(cls)\n{BODY}C()\n"
            )),
            Reach::Must,
        ),
        (
            "constructor base class",
            with_app(format!(
                "class B:\n    def __new__(cls):\n        vars(cls)['method'](None)\n        return super().__new__(cls)\nclass C(B):\n    def __new__(cls): return super().__new__(cls)\n{BODY}C()\n"
            )),
            Reach::Must,
        ),
        (
            "constructor base argument",
            with_app(format!(
                "class B:\n    def __new__(cls, use): use(None)\nclass C(B):\n    def __new__(cls, use): return super().__new__(cls, use)\n{BODY}C(vars(C)['method'])\n"
            )),
            Reach::Must,
        ),
        (
            "constructor result",
            with_app(format!(
                "import sys\nclass C:\n    def __new__(cls):\n        made = super().__new__(cls)\n        use = getattr(sys, sys.argv[0])\n        use(made)\n        return made\n{BODY}C()\n"
            )),
            Reach::Must,
        ),
        (
            "metaclass order",
            with_meta("    def mro(cls):\n        import observed\n        return super().mro()\n"),
            Reach::Must,
        ),
        (
            "star binding",
            with_meta("from observed_meta import *\n"),
            Reach::Must,
        ),
        (
            "subclass hook",
            with_app(format!(
                "from meta import Meta\nclass B(metaclass=Meta):\n    def __init_subclass__(cls): cls.method(None)\nclass C(B):\n{BODY}"
            )),
            Reach::Must,
        ),
        (
            "method of a created class",
            with_app(
                "from meta import Meta\nclass B(metaclass=Meta): pass\nclass C(B):\n    def __eq__(self, other): import observed\n    def __init_subclass__(cls): import observed\n"
                    .into(),
            ),
            Reach::MustNot,
        ),
        (
            "method of an instance",
            with_app(
                "from meta import Meta\nclass C(metaclass=Meta):\n    def __eq__(self, other): import observed\nC()\n"
                    .into(),
            ),
            Reach::Must,
        ),
        (
            "sibling subclass hook",
            with_app(
                "class E:\n    def __init_subclass__(cls): super().__init_subclass__()\nclass F:\n    def __init_subclass__(cls): import observed\nclass D(E, F): pass\n"
                    .into(),
            ),
            Reach::Must,
        ),
        (
            "subclass hook of a made class",
            with_app(
                "from meta import Meta\nclass B(metaclass=Meta):\n    def __init_subclass__(cls): import observed\nMeta('D', (B,), {})\n"
                    .into(),
            ),
            Reach::Must,
        ),
        (
            "stored subclass hook",
            with_app(
                "from meta import Meta\nclass B(metaclass=Meta): pass\ndef hook(cls): import observed\nB.__init_subclass__ = classmethod(hook)\nclass C(B): pass\n"
                    .into(),
            ),
            Reach::Must,
        ),
        (
            "subject of an instance check",
            with_app(
                "from entries import _abc_instancecheck\nclass A: pass\nclass C:\n    def method(self): import observed\n_abc_instancecheck(A, C())\n"
                    .into(),
            ),
            Reach::MustNot,
        ),
        (
            "class given to an instance check",
            with_app(
                "from entries import _abc_instancecheck\nclass A:\n    def __subclasshook__(cls, other): other.method(None)\n    __subclasshook__ = classmethod(__subclasshook__)\nclass C:\n    def method(self): import observed\n_abc_instancecheck(A, C())\n"
                    .into(),
            ),
            Reach::Must,
        ),
        (
            "hook of an instance check",
            with_app(
                "from entries import _abc_instancecheck\nclass A:\n    @classmethod\n    def __subclasshook__(cls, other): import observed\n_abc_instancecheck(A, 1)\n"
                    .into(),
            ),
            Reach::Must,
        ),
        (
            "class property of a subject",
            with_app(
                "from entries import _abc_instancecheck\nclass A: pass\nclass C:\n    @property\n    def __class__(self): import observed\n_abc_instancecheck(A, C())\n"
                    .into(),
            ),
            Reach::Must,
        ),
        ("unused method of a metaclass", with_app("class M(type):\n    def other(cls): import observed\nclass C(metaclass=M): pass\n".into()), Reach::MustNot),
        ("order method of a metaclass", with_app("class M(type):\n    def mro(cls): import observed\nclass C(metaclass=M): pass\n".into()), Reach::Must),
        ("instance through a metaclass call", with_app("class M(type):\n    def __call__(cls): return super().__call__()\nclass C(metaclass=M):\n    def method(self): import observed\nC().method()\n".into()), Reach::Must),
        ("method called on a class", with_app("class M(type):\n    def other(cls): import observed\nclass C(metaclass=M): pass\nC.other()\n".into()), Reach::Must),
        ("argument of an unknown result", with_app("import sys\nclass C:\n    def method(self): import observed\ngetattr(sys, sys.argv[0])(C)\n".into()), Reach::Must),
        (
            "check of a derived class",
            (
                format!("{forward}{REGISTER}"),
                "from entries import _abc_register\nfrom meta import Meta\nclass A(metaclass=Meta): pass\nclass D(A):\n    @classmethod\n    def __subclasshook__(cls, other): import observed\n_abc_register(A, int)\n"
                    .into(),
            ),
            Reach::Must,
        ),
        (
            "name hook",
            with_app(format!(
                "from meta import Meta\nclass Field:\n    def __set_name__(self, owner, name): owner.method(None)\nclass C(metaclass=Meta):\n    field = Field()\n{BODY}"
            )),
            Reach::Must,
        ),
        (
            "decorator",
            with_app(format!(
                "from meta import Meta\ndef use(cls):\n    cls.method(None)\n    return cls\n@use\nclass C(metaclass=Meta):\n{BODY}"
            )),
            Reach::Must,
        ),
        (
            "declared read",
            with_app(
                "from meta import Meta\nclass C(metaclass=Meta):\n    import answers as flag\n"
                    .into(),
            ),
            Reach::Must,
        ),
        (
            "no declared read",
            with_app("class C:\n    import answers as flag\n".into()),
            Reach::MustNot,
        ),
    ];
    // Only a test against a class runs the checks of its metaclass.
    let checks = format!(
        "{forward}{REGISTER}class Checked(Meta):\n    def __new__(cls, name, bases, space): return super().__new__(cls, name, bases, space)\n    def __instancecheck__(cls, value): import observed\n    def __subclasscheck__(cls, other): import observed\n"
    );
    for (case, usage, expected) in [
        ("created only", "", Reach::MustNot),
        ("instance made", "C()\n", Reach::MustNot),
        ("name read", "C.__name__\n", Reach::MustNot),
        ("registering class", "C.register(int)\n", Reach::Must),
        ("instance test", "isinstance(1, C)\n", Reach::Must),
        ("subclass test", "issubclass(int, C)\n", Reach::Must),
        ("registered test", "_abc_register(C, int)\n", Reach::Must),
        ("tuple test", "isinstance(1, (int, C))\n", Reach::Must),
        (
            "inherited test",
            "class D(C): pass\nisinstance(1, D)\n",
            Reach::Must,
        ),
        (
            "derived metaclass test",
            "class Sub(Checked): pass\nclass D(metaclass=Sub): pass\nisinstance(1, D)\n",
            Reach::Must,
        ),
        (
            "made test",
            "isinstance(1, Checked('D', (), {}))\n",
            Reach::Must,
        ),
        (
            "pattern test",
            "def use(value):\n    match value:\n        case C(): return 1\nuse(1)\n",
            Reach::Must,
        ),
        (
            "parameter test",
            "def use(kind): return isinstance(1, kind)\nuse(C)\n",
            Reach::Must,
        ),
        (
            "default test",
            "def use(kind=C): return isinstance(1, kind)\nuse()\n",
            Reach::Must,
        ),
        (
            "returned test",
            "def kind(): return C\nisinstance(1, kind())\n",
            Reach::Must,
        ),
        (
            "closure test",
            "def outer(kind):\n    def use(): return isinstance(1, kind)\n    return use\nouter(C)()\n",
            Reach::Must,
        ),
        (
            "loop test",
            "for kind in (C,): isinstance(1, kind)\n",
            Reach::Must,
        ),
        (
            "list test",
            "kinds = [C]\nisinstance(1, kinds[0])\n",
            Reach::Must,
        ),
        (
            "appended test",
            "kinds = []\nkinds.append(C)\nisinstance(1, kinds[0])\n",
            Reach::Must,
        ),
        (
            "dictionary test",
            "kinds = {}\nkinds['a'] = C\nisinstance(1, kinds['a'])\n",
            Reach::Must,
        ),
        (
            "class attribute test",
            "class Holder: kind = C\nisinstance(1, Holder.kind)\n",
            Reach::Must,
        ),
        (
            "instance attribute test",
            "class Holder: pass\nholder = Holder()\nholder.kind = C\nisinstance(1, holder.kind)\n",
            Reach::Must,
        ),
        (
            "constructor test",
            "class Holder:\n    def __init__(self, kind): self.kind = kind\n    def use(self): return isinstance(1, self.kind)\nHolder(C).use()\n",
            Reach::Must,
        ),
        (
            "class of a value test",
            "def use(value): return isinstance(1, type(value))\nuse(C())\n",
            Reach::Must,
        ),
        (
            "class attribute of a value test",
            "def use(value): return isinstance(1, value.__class__)\nuse(C())\n",
            Reach::Must,
        ),
    ] {
        cases.push((
            case,
            (
                checks.clone(),
                format!(
                    "from entries import _abc_register\nfrom meta import Checked\nclass C(metaclass=Checked): pass\n{usage}"
                ),
            ),
            expected,
        ));
    }
    // Class statements run `__new__` of their metaclass with their own name.
    let named = format!(
        "{forward}class Named(Meta):\n    def __new__(cls, name, bases, space):\n        if name != 'C': import observed\n        return super().__new__(cls, name, bases, space)\n"
    );
    for (case, usage, expected) in [
        ("one created name", "", Reach::MustNot),
        (
            "two created names",
            "class D(metaclass=Named): pass\n",
            Reach::Must,
        ),
        ("name of a subclass", "class D(C): pass\n", Reach::Must),
        (
            "name of a derived metaclass",
            "class Sub(Named): pass\nclass D(metaclass=Sub): pass\n",
            Reach::Must,
        ),
        (
            "name from a derived constructor",
            "class Sub(Named):\n    def __new__(cls, name, bases, space): return super().__new__(cls, 'D', bases, space)\nclass C(metaclass=Sub): pass\n",
            Reach::Must,
        ),
        ("called metaclass", "Named('D', (), {})\n", Reach::Must),
        (
            "called type of a class",
            "type(C)('D', (), {})\n",
            Reach::Must,
        ),
        (
            "called class of a class",
            "C.__class__('D', (), {})\n",
            Reach::Must,
        ),
        (
            "unknown holder of a class",
            "import sys\ngetattr(sys, sys.argv[0])(C)\n",
            Reach::Must,
        ),
        (
            "unknown holder of a metaclass",
            "import sys\ngetattr(sys, sys.argv[0])(Named)\n",
            Reach::Must,
        ),
    ] {
        cases.push((
            case,
            (
                named.clone(),
                format!("from meta import Named\nclass C(metaclass=Named): pass\n{usage}"),
            ),
            expected,
        ));
    }
    // A class runs its `__new__` when it is called.
    for (case, usage, expected) in [
        ("defined constructor", "", Reach::MustNot),
        (
            "subclassed constructor",
            "class D(C): pass\n",
            Reach::MustNot,
        ),
        ("called constructor", "C()\n", Reach::Must),
        (
            "called inherited constructor",
            "class D(C): pass\nD()\n",
            Reach::Must,
        ),
        (
            "called parameter",
            "def use(kind): return kind()\nuse(C)\n",
            Reach::Must,
        ),
        ("called element", "[C][0]()\n", Reach::Must),
        ("mapped constructor", "list(map(C, [1]))\n", Reach::Must),
        ("decorating class", "@C\ndef use(): pass\n", Reach::Must),
    ] {
        cases.push((
            case,
            (
                String::new(),
                format!("class C:\n    def __new__(cls, *args): import observed\n{usage}"),
            ),
            expected,
        ));
    }
    // Each way in which a program gets back an object that the flow lost.
    for (case, usage) in [
        ("list item", "[C()][0].method()"),
        ("dictionary value", "{'a': C()}['a'].method()"),
        ("loop variable", "for x in [C()]: x.method()"),
        ("unpacked value", "x, y = (C(), 1)\nx.method()"),
        (
            "computed attribute",
            "class O: pass\no = O()\nsetattr(o, 'a', C())\no.a.method()",
        ),
        (
            "instance dictionary",
            "class O: pass\no = O()\no.a = C()\no.__dict__['a'].method()",
        ),
        (
            "caught exception",
            "class E(Exception, C): pass\ntry: raise E()\nexcept Exception as x: x.method()",
        ),
        (
            "closure cell",
            "def f():\n    v = C()\n    return lambda: v\nf()().method()",
        ),
        ("default argument", "def f(x=C()): x.method()\nf()"),
        (
            "decorator result",
            "def d(f): return C()\n@d\ndef g(): pass\ng.method()",
        ),
        (
            "context value",
            "class W:\n    def __enter__(self): return C()\n    def __exit__(self, *a): pass\nwith W() as x: x.method()",
        ),
        (
            "yielded value",
            "def g(): yield C()\nfor x in g(): x.method()",
        ),
        (
            "sent value",
            "def g():\n    x = yield\n    x.method()\nh = g()\nnext(h)\nh.send(C())",
        ),
        (
            "awaited value",
            "async def a(): return C()\nasync def m(): (await a()).method()\nm().send(None)",
        ),
        ("star argument", "def f(*a): a[0].method()\nf(C())"),
        ("keyword argument", "def f(**k): k['a'].method()\nf(a=C())"),
        ("unpacked argument", "def f(x): x.method()\nf(*[C()])"),
        (
            "protocol result",
            "class I:\n    def __getitem__(self, i): return C()\nI()[0].method()",
        ),
        (
            "operator result",
            "class I:\n    def __add__(self, o): return C()\n(I() + 1).method()",
        ),
        (
            "property result",
            "class I:\n    @property\n    def a(self): return C()\nI().a.method()",
        ),
        ("mapped value", "list(map(lambda v: v, [C()]))[0].method()"),
        (
            "callback result",
            "list(map(lambda v: C(), [1]))[0].method()",
        ),
        (
            "global of a function",
            "def f():\n    global g\n    g = C()\nf()\ng.method()",
        ),
        ("module namespace", "c = C()\nglobals()['c'].method()"),
        (
            "local namespace",
            "def f():\n    x = C()\n    locals()['x'].method()\nf()",
        ),
        ("matched value", "match [C()]:\n    case [x]: x.method()"),
        (
            "result of an unknown call",
            "import sys\ndef make(): return C()\nmade = make()\ngetattr(sys, sys.argv[0])(made)\n",
        ),
        (
            "argument of a provided function",
            "import calls\ndef make(): return C()\nmade = make()\ncalls.provided(made)\n",
        ),
        (
            "argument of a selected function",
            "import calls\ndef make(): return C()\nmade = make()\ncalls.selected(made)\n",
        ),
        (
            "computed list item",
            "i = len(sys.argv) - 1\n[C(), 1][i].method()",
        ),
        (
            "globals of another function",
            "def f(): return globals()\nc = C()\nf()['c'].method()",
        ),
        ("variables of the module", "c = C()\nvars()['c'].method()"),
        (
            "member of a lost module",
            "import calls\nm = [calls, 1][len(sys.argv) - 1]\nm.kept.method()",
        ),
        (
            "argument of a module call",
            "import calls\ndef make(): return C()\nmade = make()\ncalls.use(made, sys.argv[0])\n",
        ),
        ("value in a made container", "dict(a=C())['a'].method()"),
        (
            "module in a made container",
            "import calls\nlist((calls, 1))[len(sys.argv) - 1].kept.method()",
        ),
        (
            "key of a module mapping",
            "import calls\ncalls.__dict__['kept'].method()",
        ),
        (
            "variables of another module",
            "import calls\nvars(calls)['kept'].method()",
        ),
        (
            "computed key of a namespace",
            "c = C()\nglobals()[sys.argv[0]].method()",
        ),
        (
            "namespace in a variable",
            "c = C()\nspace = globals()\nspace['c'].method()",
        ),
        (
            "namespace that a function receives",
            "c = C()\ndef f(space): return space['c']\nf(globals()).method()",
        ),
        (
            "value that a namespace removes",
            "c = C()\nglobals().pop('c').method()",
        ),
        (
            "value stored under a key",
            "globals()['c'] = C()\nc.method()",
        ),
        (
            "value stored under a computed key",
            "globals()[sys.argv[0]] = C()\nc.method()",
        ),
        (
            "values that update a namespace",
            "globals().update(c=C())\nc.method()",
        ),
        ("member of a module", "import calls\ncalls.kept.method()"),
        (
            "mapping of a lost module",
            "import calls\nm = [calls, 1][len(sys.argv) - 1]\nm.__dict__['kept'].method()",
        ),
        (
            "escaped mapping of a lost module",
            "import calls\nm = [calls, 1][len(sys.argv) - 1]\nd = m.__dict__\nd['kept'].method()",
        ),
        (
            "computed member of a lost module",
            "import calls\nm = [calls, 1][len(sys.argv) - 1]\ngetattr(m, sys.argv[0]).method()",
        ),
        (
            "class of a lost module",
            "import calls\nm = [calls, 1][len(sys.argv) - 1]\nmade = m.Made\nmade()",
        ),
        (
            "function of a lost module",
            "import calls\nm = [calls, 1][len(sys.argv) - 1]\nload = m.load\nload()",
        ),
        (
            "missing member of a lost module",
            "import answers\nm = [answers, 1][len(sys.argv) - 1]\nm.missing",
        ),
        (
            "function replaced under a computed key",
            "def load(): pass\ndef other(): import observed\nglobals()[sys.argv[0]] = other\nload()",
        ),
        (
            "function of a module replaced under a computed key",
            "import calls\ndef other(): import observed\ncalls.__dict__[sys.argv[0]] = other\ncalls.plain()",
        ),
        (
            "attribute that a native reader selects",
            "import calls, getters\nm = [calls, 1][len(sys.argv) - 1]\ngetters.attrgetter('kept')(m).method()",
        ),
        (
            "attribute that a native reader computes",
            "import calls, getters\nm = [calls, 1][len(sys.argv) - 1]\ngetters.attrgetter(sys.argv[0])(m).method()",
        ),
        // An import runs native code. These are its calls into the program.
        (
            "finder on the meta path",
            "class Finder:\n    def find_spec(self, name, path, target=None):\n        sys.meta_path.remove(self)\n        import observed\nsys.meta_path.insert(0, Finder())\nimport absent",
        ),
        (
            "hook on the path hooks",
            "def hook(path):\n    sys.path_hooks.remove(hook)\n    import observed\nsys.path_hooks.insert(0, hook)\nsys.path_importer_cache.clear()\nimport absent",
        ),
        (
            "replaced import function",
            "import builtins\nsaved = builtins.__import__\ndef hook(*args):\n    builtins.__import__ = saved\n    import observed\nbuiltins.__import__ = hook\nimport absent",
        ),
        (
            "callback stored on an externally supplied module",
            "def hook(*args): import observed\nsys.excepthook = hook\nraise ValueError",
        ),
        (
            "module that the program stores",
            "sys.modules['stored'] = C()\nimport stored\nstored.method()",
        ),
        (
            "value on the spec of a module",
            "import calls\ncalls.__spec__.kept = C()\ncalls.__spec__.kept.method()",
        ),
        (
            "package path that runs code",
            "import calls\nclass Path(list):\n    def __iter__(self):\n        import observed\n        return super().__iter__()\ncalls.__path__ = Path()\nimport calls.absent",
        ),
        (
            "function of a republished module",
            "import facade\nfacade.use()",
        ),
        (
            "function of a republished module by its second name",
            "import facade, facade_boot\nfacade_boot.load()",
        ),
    ] {
        cases.push((
            case,
            with_app(format!(
                "import sys\nclass C:\n    def method(self): import observed\n{usage}\n"
            )),
            Reach::Must,
        ));
    }
    // What a reader of a namespace does not get.
    for (case, usage) in [
        (
            "names of a namespace",
            "c = C()\nnames = [name for name in globals()]\nsys.argv[0].method()",
        ),
        (
            "other key of a namespace",
            "c = C()\nd = sys.argv\nglobals()['d'].method()",
        ),
        (
            "stored key of a module mapping",
            "import calls\ncalls.__dict__['x'] = 1\nsys.argv[0].method()",
        ),
        (
            "other member of a lost module",
            "import calls\nm = [calls, 1][len(sys.argv) - 1]\nm.selected.method()",
        ),
        (
            "republished module that nothing calls",
            "import facade, facade_boot",
        ),
    ] {
        cases.push((
            case,
            with_app(format!(
                "import sys\nclass C:\n    def method(self): import observed\n{usage}\n"
            )),
            Reach::MustNot,
        ));
    }
    let target = TargetMinor::Py315;
    let mut missed = Vec::new();
    let mut wide = Vec::new();
    let mut importers = Vec::new();
    for (case, (meta, app), expected) in cases {
        let workspace = tempfile::tempdir().unwrap();
        let cwd = fs::canonicalize(workspace.path()).unwrap();
        let entry = cwd.join("app.py");
        for (name, text) in [
            ("app", app.as_str()),
            ("meta", &meta),
            (
                "entries",
                "from _intrinsics import require_intrinsic\n_abc_init = require_intrinsic('molt_abc_init')\n_abc_register = require_intrinsic('molt_abc_register')\n_abc_instancecheck = require_intrinsic('molt_abc_instancecheck')\n",
            ),
            ("observed", ""),
            // A call of an unknown value may copy one.
            ("copyreg", ""),
            ("_frozen_importlib", ""),
            ("_frozen_importlib_external", ""),
            ("zipimport", ""),
            ("answers", "def __getattr__(name): import observed\n"),
            (
                "calls",
                "import sys\ndef use(x, name): getattr(x, name)()\ndef run(x): getattr(x, sys.argv[0])()\nselected = {1: run}[1]\ndef __getattr__(name): return run\nclass K:\n    def method(self): import observed\nkept = K()\nclass Made:\n    def __new__(cls): import observed\ndef load(): import observed\ndef plain(): pass\n",
            ),
            (
                "stores",
                "import sys\nclass F:\n    def take(self): import observed\nsys.other = F\n",
            ),
            (
                "getters",
                "from _intrinsics import require_intrinsic\nattrgetter = require_intrinsic('molt_operator_attrgetter_type')()\n",
            ),
            ("frozen", "def load(): import observed\n"),
            (
                "facade",
                "import sys\ntry:\n    import frozen as boot\nexcept ImportError:\n    boot = None\nelse:\n    sys.modules['facade_boot'] = boot\ndef use(): return boot.load()\n",
            ),
            (
                "observed_meta",
                "def Meta(name, bases, space): space['method'](None)\n",
            ),
        ] {
            fs::write(cwd.join(format!("{name}.py")), text).unwrap();
        }
        let answer = discover(
            &mut OwnerSession::default(),
            &mut FilesystemResolver::new(&cwd, target).unwrap(),
            DiscoveryRequest {
                support: SupportRoots::default(),
                plan: &SearchPlan::of_program([cwd.clone()]),
                entries: vec![DiscoveryEntry::File(entry)],
                target,
                platform: None,
                prior: None,
                fixed: &BTreeMap::new(),
                admission: &SourceAdmissionPolicy::default(),
                sdk_sources: SdkSources::Checkout(None),
                plan_lowering: false,
                diagnostic_authority: [0; 32],
            },
            |name, _, _| Ok(Some(unsealed(name))),
            |_| panic!("valid sources must never need a diagnostic"),
        )
        .unwrap();
        if [
            "_frozen_importlib",
            "_frozen_importlib_external",
            "zipimport",
        ]
        .iter()
        .any(|module| answer.sources.contains_key(*module))
        {
            importers.push(case);
        }
        match (expected, answer.sources.contains_key("observed")) {
            (Reach::Must, false) => missed.push(case),
            (Reach::MustNot, true) => wide.push(case),
            _ => {}
        }
    }
    // Each of these reads a computed name of a module, which can be its
    // `__spec__`, or the path hooks. No other case runs the importer.
    assert_eq!(
        importers,
        [
            "key of a module mapping",
            "variables of another module",
            "mapping of a lost module",
            "escaped mapping of a lost module",
            "computed member of a lost module",
            "hook on the path hooks",
        ]
    );
    // ARM c36a281b measured 11 over-approximations. Ratchet down when
    // precision improves. No precision gain can offset a missing edge.
    const MAX_WIDE: usize = 11;
    eprintln!("wide {}: {wide:?}", wide.len());
    assert!(missed.is_empty(), "missed {}: {missed:?}", missed.len());
    assert!(wide.len() <= MAX_WIDE, "wide {}: {wide:?}", wide.len());
}
