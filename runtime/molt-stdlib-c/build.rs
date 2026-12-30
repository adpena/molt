use std::env;
use std::fs;
use std::path::{Path, PathBuf};

#[path = "../build_support/c_codegen.rs"]
mod c_codegen;
#[path = "../build_support/wasi_sysroot.rs"]
mod wasi_sysroot;

/// The driver (`molt.cli.stdlib_c_archive`) names every input. This script
/// does no search and has no default.
fn input(name: &str) -> String {
    println!("cargo:rerun-if-env-changed={name}");
    env::var(name)
        .unwrap_or_else(|_| panic!("{name} is absent: molt.cli.stdlib_c_archive builds this crate"))
}

/// CPython 3.15 needs C11 atomics and statement attributes. GCC has them from
/// version 11.
fn require_supported_compiler(tool: &cc::Tool) {
    if tool.is_like_clang() {
        return;
    }
    assert!(
        tool.is_like_gnu(),
        "the pinned CPython modules need Clang or GCC, not {}",
        tool.path().display()
    );
    let output = tool
        .to_command()
        .arg("-dumpversion")
        .output()
        .expect("ask the C compiler for its version");
    let version = String::from_utf8_lossy(&output.stdout);
    let major = version
        .trim()
        .split('.')
        .next()
        .and_then(|n| n.parse().ok());
    assert!(
        major.is_some_and(|major: u32| major >= 11),
        "the pinned CPython modules need GCC 11 or newer, not {}",
        version.trim()
    );
}

/// The files that a `-MD` rule lists after its target.
fn dependencies(rule: &str) -> Vec<PathBuf> {
    let rule = rule.replace("\\\r\n", " ").replace("\\\n", " ");
    let (_, listed) = rule
        .split_once(": ")
        .expect("the compiler wrote a depfile rule");
    let mut files = vec![String::new()];
    let mut characters = listed.chars().peekable();
    while let Some(character) = characters.next() {
        match character {
            '\\' if matches!(characters.peek(), Some(' ' | '#')) => {
                files.last_mut().unwrap().extend(characters.next());
            }
            '$' if characters.peek() == Some(&'$') => {
                files.last_mut().unwrap().extend(characters.next());
            }
            character if character.is_whitespace() => files.push(String::new()),
            character => files.last_mut().unwrap().push(character),
        }
    }
    files
        .into_iter()
        .filter(|file| !file.is_empty())
        .map(PathBuf::from)
        .collect()
}

fn main() {
    println!("cargo:rerun-if-env-changed=MOLT_STDLIB_C_SOURCES");
    if env::var_os("MOLT_STDLIB_C_SOURCES").is_none() {
        // A workspace-wide check or lint asks for no archive.
        return;
    }
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let sources = PathBuf::from(input("MOLT_STDLIB_C_SOURCES"));
    let headers = PathBuf::from(input("MOLT_STDLIB_C_HEADERS"));
    let version = input("MOLT_STDLIB_C_PYTHON");
    let checkout = manifest.join("../..");
    let wasi = (env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("wasm32"))
        .then(wasi_sysroot::WasiCAbiPlan::from_environment);
    let new_build = || {
        let mut build = cc::Build::new();
        if let Some(plan) = &wasi {
            build
                .target(plan.c_target())
                .compiler(&plan.driver)
                .flag("--no-default-config")
                .flag("--sysroot")
                .flag(&plan.root)
                .include(&plan.include_dir)
                // CPython's configure sets this for WASI: its headers read the
                // signal declarations. The link gets no emulation library, so
                // a module that calls one fails there with the name.
                .define("_WASI_EMULATED_SIGNAL", None);
        }
        build
    };
    let mut archive = new_build();
    // Each line is a module and its C source. One object for each module.
    for row in input("MOLT_STDLIB_C_MODULES").lines() {
        let (module, source) = row.split_once('=').expect("a module=source row");
        let private = headers.join(module);
        let mut build = new_build();
        build
            .file(sources.join(source))
            .std("c11")
            .define("NDEBUG", None)
            .define("Py_BUILD_CORE", "1")
            .define("Py_BUILD_CORE_MODULE", "1")
            .include(&private)
            .include(checkout.join("include/molt/python-versions").join(&version))
            .include(checkout.join("runtime/molt-cpython-abi/include"))
            .include(checkout.join("include/molt/shared"))
            .include(checkout.join("include/molt"))
            .include(sources.join("Modules"))
            .flag("-include")
            .flag(private.join("_molt_private.h"))
            // CPython's own build defines signed overflow. Its C relies on it.
            .flag("-fno-strict-overflow")
            .flag("-MD");
        c_codegen::apply_codegen_policy(&mut build, &target_os, &manifest, &out_dir);
        require_supported_compiler(&build.get_compiler());
        for object in build.compile_intermediates() {
            report_reads(&object.with_extension("d"));
            archive.object(object);
        }
    }
    archive.cargo_metadata(false).compile("molt_stdlib_c");
}

fn report_reads(depfile: &Path) {
    let rule = fs::read_to_string(depfile)
        .unwrap_or_else(|error| panic!("no depfile at {}: {error}", depfile.display()));
    for file in dependencies(&rule) {
        println!("cargo:rerun-if-changed={}", file.display());
    }
}
