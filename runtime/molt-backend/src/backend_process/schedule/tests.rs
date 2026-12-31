//! What a build answers before it has a toolchain product: which project, which
//! Python, and each cause at once.

use std::fs;
use std::path::Path;

use serde_json::{Value, json};

use super::{BuildRequest, Inputs, TargetPython, config, sources};

/// The four pinned releases, as a receipt orders them.
fn pythons() -> Vec<TargetPython> {
    let python = |(minor, micro)| {
        serde_json::from_value(json!({
            "minor": minor, "micro": micro, "release": "final", "serial": 0,
            "sys_platform": "linux", "upstream": "/Lib",
            "search": {
                "stdlib_modules": [], "extension_modules": [], "extension_suffixes": [],
                "toolchain_package": "molt", "guest_sources": [], "regression_package": "test",
                "regression_data": "", "use_checkout_tests": false,
            },
        }))
        .unwrap()
    };
    [(15, 2), (14, 4), (13, 9), (12, 16)].map(python).into()
}

/// The answer of the sources stage: its Python, its project and its causes.
fn answer(root: &Path, fields: Value) -> (Option<String>, Option<String>, Vec<Value>) {
    let mut request = json!({
        "toolchain": root.join("toolchain.json"), "cwd": root, "store": root.join("store"),
        "output": {"executable": root.join("program")},
    });
    let fields = fields.as_object().unwrap().clone();
    request.as_object_mut().unwrap().extend(fields);
    let request: BuildRequest = serde_json::from_value(request).unwrap();
    let pythons = pythons();
    let mut inputs = Inputs {
        refusals: request.path_refusals(),
        ..Inputs::default()
    };
    let settings = config::Settings::read(&request, &pythons, &mut inputs);
    sources::roots(&request, &settings, &mut inputs);
    let refusals = serde_json::to_value(&inputs.refusals).unwrap();
    (
        settings.python.map(TargetPython::version),
        settings
            .project
            .map(|project| project.to_str().unwrap().into()),
        refusals.as_array().unwrap().clone(),
    )
}

fn directory() -> (tempfile::TempDir, std::path::PathBuf) {
    let held = tempfile::tempdir().unwrap();
    let root = held.path().canonicalize().unwrap();
    fs::write(root.join("app.py"), "").unwrap();
    (held, root)
}

/// The key and the name of the cause of each config refusal.
fn config_causes(refusals: &[Value]) -> Vec<(String, String)> {
    let mut causes: Vec<_> = refusals
        .iter()
        .map(|row| {
            assert_eq!(row["kind"], "config", "{refusals:?}");
            let cause = &row["detail"]["cause"];
            let name = cause.as_object().map(|cause| cause.keys().next().unwrap());
            (
                row["detail"]["key"].as_str().unwrap_or("").to_owned(),
                name.map_or_else(|| cause.as_str().unwrap().to_owned(), String::clone),
            )
        })
        .collect();
    causes.sort();
    causes
}

/// `packaging` 26.3 gave each expected answer, for the releases above. The
/// build takes the first that a project admits.
#[test]
fn a_version_specifier_admits_what_packaging_admits() {
    let (_held, root) = directory();
    for (specifier, expected) in [
        (">=3.12,", "3.15.2"),
        (",", "3.15.2"),
        (">=3.12,,<3.15", "3.14.4"),
        (" >= 3.12 , < 3.14 ", "3.13.9"),
        ("==3.12.*", "3.12.16"),
        ("!=3.15.*", "3.14.4"),
        ("~=3.12", "3.15.2"),
        ("~=3.13.2", "3.13.9"),
        ("===3.12.16", "3.12.16"),
        (">=v3.14", "3.15.2"),
        (">=0!3.14", "3.15.2"),
        ("<1!3.0", "3.15.2"),
        ("!=1!3.*", "3.15.2"),
        ("<3.15rc1", "3.14.4"),
        (">=3.15.2rc1", "3.15.2"),
        (">3.12.16.post1", "3.15.2"),
        ("<=3.12.16-1", "3.12.16"),
        ("<3.13.0.POST1.dev2", "3.12.16"),
        (">=3.12rc.", "3.15.2"),
        (">=3.12rc1.post2.dev3", "3.15.2"),
        ("!=3.12.16+local", "3.15.2"),
        ("==03.12.16", "3.12.16"),
        ("==3.12.16.0.*", "3.12.16"),
        ("== v3.12.*", "3.12.16"),
        ("==3.12", "python"),
        (">=1!3.0", "python"),
        ("==1!3.*", "python"),
        ("==3.12.16rc1", "python"),
        ("==3.12.16+a.b-1", "python"),
        ("", "value"),
        ("~=3", "value"),
        ("~=3.12.*", "value"),
        (">=3.12+local", "value"),
        (">=3.*", "value"),
        ("3.12", "value"),
        (">=3.12 <3.14", "value"),
        ("=>3.12", "value"),
        (">=3.12;", "value"),
        (">=3.12.x", "value"),
        (">=3..12", "value"),
        (">= 3.12.", "value"),
        (">=3.12post1rc1", "value"),
        ("==3.12rc1.*", "value"),
        (">=3.12-", "value"),
        ("==3.12.16+", "value"),
        ("==3.12.16+a..b", "value"),
    ] {
        let text = format!("[project]\nrequires-python = {specifier:?}\n");
        fs::write(root.join("pyproject.toml"), text).unwrap();
        let (python, _, refusals) =
            answer(&root, json!({"entry": {"script": root.join("app.py")}}));
        let found = python.unwrap_or_else(|| config_causes(&refusals).remove(0).1);
        assert_eq!(found, expected, "{specifier:?}: {refusals:?}");
    }
}

#[test]
fn a_config_key_that_no_build_reads_is_refused() {
    let (_held, root) = directory();
    let build = "[tool.molt.build]\n";
    let cases: &[(&str, String, &[(&str, &str)])] = &[
        ("pyproject.toml", "[tool.molt\n".into(), &[("", "syntax")]),
        (
            "pyproject.toml",
            format!("{build}nosuch = 1\n"),
            &[("nosuch", "unread")],
        ),
        (
            "pyproject.toml",
            format!(
                "{build}target = 'native'\nemit = 'obj'\noutput = 'x'\n\
                 capabilities = ['fs']\ninclude-modules = ['a']\ntype_hints = 'trust'\n"
            ),
            &[
                ("capabilities", "toolchain"),
                ("emit", "unwired"),
                ("include-modules", "unwired"),
                ("output", "caller"),
                ("type_hints", "unwired"),
            ],
        ),
        (
            "pyproject.toml",
            "[tool.molt.biuld]\nstdlib-profile = 'edge'\n[tool.molt.capabilities]\n".into(),
            &[("biuld", "unread"), ("capabilities", "unread")],
        ),
        ("pyproject.toml", "[tool.molt.deps]\ntier = 1\n".into(), &[]),
        (
            "pyproject.toml",
            format!("{build}stdlib-profile = 'huge'\nlib-paths = 'one'\n"),
            &[("lib-paths", "value"), ("stdlib-profile", "value")],
        ),
        (
            "pyproject.toml",
            format!("{build}lib-paths = []\nlib_paths = []\n"),
            &[("lib_paths", "repeated")],
        ),
        (
            "pyproject.toml",
            format!("{build}build_profile = 'dev'\nprofile = 'dev'\n"),
            &[("profile", "repeated")],
        ),
        (
            "pyproject.toml",
            format!("{build}python-version = '3.11'\n"),
            &[("python-version", "python")],
        ),
        (
            "pyproject.toml",
            "[tool]\nmolt = 1\n".into(),
            &[("molt", "value")],
        ),
        (
            "molt.toml",
            "[build]\nentry-file = 'app.py'\n[run]\ntiming = true\n[biuld]\n".into(),
            &[("biuld", "moved"), ("entry-file", "moved")],
        ),
        (
            "molt.toml",
            "capabilities = ['fs']\n[tool.molt.build]\ntarget = 'native'\n".into(),
            &[("capabilities", "moved"), ("target", "moved")],
        ),
    ];
    for (file, text, expected) in cases {
        fs::write(root.join(file), text).unwrap();
        let request = json!({"entry": {"script": root.join("app.py")}, "project_root": root});
        let (_, _, refusals) = answer(&root, request);
        let found = config_causes(&refusals);
        let found: Vec<_> = found
            .iter()
            .map(|(key, cause)| (&**key, &**cause))
            .collect();
        assert_eq!(found, *expected, "{text}: {refusals:?}");
        fs::remove_file(root.join(file)).unwrap();
    }
}

/// A project that appears nearer to the entry is another program.
#[test]
fn the_entry_selects_its_project() {
    let (_held, root) = directory();
    let app = root.join("app");
    fs::create_dir(&app).unwrap();
    fs::write(app.join("main.py"), "").unwrap();
    let project = |request: Value| answer(&root, request).1;
    let entry = json!({"entry": {"script": app.join("main.py")}});
    fs::write(root.join("pyproject.toml"), "").unwrap();
    assert_eq!(project(entry.clone()).as_deref(), root.to_str());
    fs::write(app.join("pyproject.toml"), "").unwrap();
    assert_eq!(project(entry.clone()).as_deref(), app.to_str());
    let mut chosen = entry.clone();
    chosen["project_root"] = json!(root);
    assert_eq!(project(chosen.clone()).as_deref(), root.to_str());
    chosen["project_root"] = Value::Null;
    assert_eq!(project(chosen), None);
}

#[test]
fn a_build_names_each_cause_at_once() {
    let (_held, root) = directory();
    let environment = root.join(".venv");
    fs::create_dir(&environment).unwrap();
    let settings = environment.join("pyvenv.cfg");
    fs::write(&settings, "include-system-site-packages = true\n").unwrap();
    let rows = |refusals: &[Value]| -> Vec<_> {
        let mut rows: Vec<_> = (refusals.iter())
            .map(|row| {
                (
                    row["kind"].as_str().unwrap().to_owned(),
                    row["detail"].clone(),
                )
            })
            .collect();
        rows.sort_by(|left, right| left.0.cmp(&right.0));
        rows
    };
    let row = |kind: &str, detail: Value| (kind.to_owned(), detail);
    let (_, _, refusals) = answer(
        &root,
        json!({
            "entry": {"script": root.join("none.py")}, "project_root": root,
            "python_version": "3.11", "lib_paths": [root.join("nolib")],
            "module_roots": ["relative"],
        }),
    );
    let alone = json!({
        "entry": {"script": root.join("app.py")}, "project_root": root, "skip_environment": true,
    });
    assert_eq!(answer(&root, alone).2, Vec::<Value>::new());
    let relative = json!("relative");
    let found = rows(&refusals);
    for expected in [
        row("missing_root", json!(root.join("none.py"))),
        row("missing_root", json!(root.join("nolib"))),
        row("python", json!("3.11")),
        row("relative_path", relative),
        row("unwired", json!("system_site_packages")),
    ] {
        assert!(found.contains(&expected), "{expected:?} in {found:?}");
    }
    // No entry hides nothing, and a file that is no text is the user's.
    fs::write(&settings, [0xff]).unwrap();
    let same = json!({"project_root": root, "output": {"executable": root.join("one"), "rows": root.join("one")}});
    let (_, _, refusals) = answer(&root, same);
    assert_eq!(
        rows(&refusals),
        [
            row("no_entry", Value::Null),
            row("path_entry", json!(settings)),
            row("same_output", json!(root.join("one"))),
        ]
    );
}
