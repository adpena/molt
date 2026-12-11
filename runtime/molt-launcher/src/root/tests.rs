use super::*;

// The guard ends the directory's lifetime with the test.
struct Scratch {
    path: PathBuf,
    _artifacts: crate::cargo_test_artifacts::CargoTestArtifacts,
}

impl Scratch {
    fn new() -> Self {
        let artifacts =
            crate::cargo_test_artifacts::CargoTestArtifacts::new("molt-launcher-root-fence")
                .expect("Cargo-owned scratch");
        Self {
            path: artifacts.path().to_path_buf(),
            _artifacts: artifacts,
        }
    }
}

fn git_directory(path: &Path) {
    fs::create_dir(path).expect("Git directory");
    fs::write(path.join("HEAD"), "ref: refs/heads/main\n").expect("Git HEAD");
}

#[test]
fn a_changed_project_git_pointer_refuses_an_admitted_cache() {
    let scratch = Scratch::new();
    let project = scratch.path.join("project");
    fs::create_dir(&project).expect("project");
    git_directory(&scratch.path.join("first"));
    git_directory(&scratch.path.join("second"));
    let pointer = project.join(".git");
    fs::write(&pointer, "gitdir: ../first\n").expect("first selector");
    let selection = compile_cache(&RootInputs {
        environment: &[],
        cwd: &project,
        compiler_checkout: None,
    })
    .expect("admit project cache");
    assert_eq!(selection.verify_current(), Ok(()));

    fs::write(pointer, "gitdir: ../second\n").expect("retarget selector");
    assert!(selection.families[0].still_current().expect("old binding"));
    assert_eq!(
        selection.verify_current(),
        Err("the Git checkout selection changed during replay")
    );
}

#[test]
fn a_new_compiler_common_directory_refuses_an_admitted_cache() {
    let scratch = Scratch::new();
    let project = scratch.path.join("project");
    let compiler = scratch.path.join("compiler");
    fs::create_dir(&project).expect("project");
    fs::create_dir(&compiler).expect("compiler");
    git_directory(&compiler.join(".git"));
    git_directory(&scratch.path.join("common"));
    let selection = compile_cache(&RootInputs {
        environment: &[],
        cwd: &project,
        compiler_checkout: Some(&compiler),
    })
    .expect("admit compiler cache");
    assert_eq!(selection.verify_current(), Ok(()));

    fs::write(compiler.join(".git/commondir"), "../../common\n").expect("add common selector");
    assert!(
        selection
            .families
            .last()
            .unwrap()
            .still_current()
            .expect("old binding")
    );
    assert_eq!(
        selection.verify_current(),
        Err("the Git checkout selection changed during replay")
    );
}

#[test]
fn a_new_family_refuses_an_admitted_home_cache() {
    let scratch = Scratch::new();
    let home = scratch.path.join("home");
    let environment = [(OsString::from("HOME"), home.clone().into_os_string())];
    let selection = compile_cache(&RootInputs {
        environment: &environment,
        cwd: &scratch.path,
        compiler_checkout: None,
    })
    .expect("admit the home cache");
    assert_eq!(selection.path(), home.join(".cache/molt"));
    assert!(selection.families.is_empty());
    assert_eq!(selection.verify_current(), Ok(()));

    git_directory(&scratch.path.join(".git"));
    assert_eq!(
        selection.verify_current(),
        Err("the Git checkout selection changed during replay")
    );
}
