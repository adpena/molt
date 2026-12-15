use std::env;
use std::path::{Path, PathBuf};

#[path = "../build_support/c_codegen.rs"]
mod c_codegen;
#[path = "../build_support/out_file.rs"]
mod out_file;
#[path = "../build_support/variadic_exports.rs"]
mod variadic_exports;
#[path = "../build_support/wasi_sysroot.rs"]
mod wasi_sysroot;

fn c_macro_int(preprocessor_output: &str, name: &str) -> i32 {
    let prefix = format!("#define {name} ");
    let raw = preprocessor_output
        .lines()
        .find_map(|line| line.strip_prefix(&prefix))
        .unwrap_or_else(|| panic!("target <errno.h> did not define {name}"))
        .trim()
        .trim_matches(['(', ')']);
    raw.parse::<i32>()
        .unwrap_or_else(|_| panic!("target <errno.h> defined non-integer {name}={raw:?}"))
}

fn emit_freestanding_errno_authority(build: &mut cc::Build, out_dir: &Path) {
    let probe = out_dir.join("molt_freestanding_errno_probe.c");
    out_file::write_if_changed(&probe, "#include <errno.h>\n").expect("write errno macro probe");
    let output = build
        .get_compiler()
        .to_command()
        .args(["-dM", "-E"])
        .arg(&probe)
        .output()
        .expect("preprocess target errno macros");
    if !output.status.success() {
        panic!(
            "target errno macro probe failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let macros = String::from_utf8(output.stdout).expect("target errno macros are UTF-8");
    let edom = c_macro_int(&macros, "EDOM");
    let erange = c_macro_int(&macros, "ERANGE");
    out_file::write_if_changed(
        out_dir.join("freestanding_errno.rs"),
        format!(
            "// @generated from the target C <errno.h>; do not edit.\n\
             pub(crate) const C_EDOM: c_int = {edom};\n\
             pub(crate) const C_ERANGE: c_int = {erange};\n"
        ),
    )
    .expect("write freestanding errno constants");

    // Compile the values back through the target C frontend. This prevents a
    // host-only probe or parser regression from silently publishing constants
    // that disagree with the C shim's target headers.
    let assertion = out_dir.join("molt_freestanding_errno_assert.c");
    out_file::write_if_changed(
        &assertion,
        format!(
            "#include <errno.h>\n\
             _Static_assert(EDOM == {edom}, \"EDOM generator drift\");\n\
             _Static_assert(ERANGE == {erange}, \"ERANGE generator drift\");\n"
        ),
    )
    .expect("write target errno assertions");
    build.file(assertion);
}

fn main() {
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let shim = manifest.join("shims/pyarg_variadic.c");
    let layout_assert = manifest.join("shims/abi_layout_assert.c");
    let abi_include = manifest.join("include");
    let shared_abi_include = manifest.join("../../include/molt/shared");
    // The runtime is not built per target; it takes the default version header.
    let version_include = manifest.join("../../include/molt/python-versions/runtime");
    let shim_exports = manifest.join("shims/pyarg_variadic.exports");
    let variadic_export_symbols = variadic_exports::load_variadic_exports(&shim_exports);
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let target_arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    let wasi_plan = if target_arch == "wasm32" && matches!(target_os.as_str(), "wasi" | "unknown") {
        Some(wasi_sysroot::WasiCAbiPlan::from_environment())
    } else {
        None
    };

    // Compile the C variadic shim into a static library.
    let mut build = cc::Build::new();
    let owns_archive_link = target_os == "linux"
        || target_os == "macos"
        || (target_os == "windows" && target_env == "msvc");
    if owns_archive_link {
        build.cargo_metadata(false);
    }
    build
        .file(&shim)
        // Both translation units use the same target compiler/sysroot. The
        // generated repr(C) projection checks native AND wasm32 layouts.
        .file(&layout_assert)
        .include(&abi_include)
        .include(&shared_abi_include)
        .include(&version_include)
        // Auto-vectorisation hints for clang/gcc.
        .flag_if_supported("-fvectorize")
        .flag_if_supported("-fslp-vectorize");
    if target_arch == "wasm32" {
        match target_os.as_str() {
            "wasi" | "unknown" => {
                // Pure wasm32-unknown extensions remain freestanding. This
                // explicit CPython-ABI provider needs the one SDK C ABI for
                // FILE, allocation and errno even on the unknown Rust target.
                let provider = wasi_plan.as_ref().expect("selected WASI C ABI");
                build.target(provider.c_target()).compiler(&provider.driver);
                build
                    .flag("--no-default-config")
                    .flag("--sysroot")
                    .flag(&provider.root);
                build.include(&provider.include_dir);
                if target_os == "unknown" {
                    emit_freestanding_errno_authority(&mut build, &out_dir);
                }
            }
            "emscripten" => {
                // emcc owns its sysroot and CRT selection. Injecting WASI flags
                // here creates a mixed FILE/allocator provider and is forbidden.
            }
            other => panic!(
                "unsupported wasm32 CPython ABI target_os={other:?}; expected wasi, unknown, or emscripten"
            ),
        }
    }

    c_codegen::apply_codegen_policy(&mut build, &target_os, &manifest, &out_dir);

    // On Linux (rust-lld) the shim archive was force-included via a separate
    // `--whole-archive <full-path>` link-arg (the old `"linux"` match arm below)
    // ON TOP of cc's automatic lazy `-lmolt_pyarg_shims`. LLD then pulled the one
    // archive two ways and hard-errored `duplicate symbol: PyTuple_Pack` (+~20),
    // so molt-cpython-abi did not even BUILD on native x86_64 Linux. macOS ld64
    // dedups the `-l`+`-force_load` overlap; LLD does not. A plain
    // `cargo_metadata(false)` alone over-corrects the other way: cc's link-lib is
    // what PROPAGATES the shim to downstream cdylibs, so dropping it strands their
    // references. Fix: suppress cc's metadata (kills the duplicate lazy pull) and
    // emit ONE propagating `static:+whole-archive` link-lib, so the shim is linked
    // exactly once and still propagates to this crate's cdylib and the discovery
    // harness cdylib. WASM instead keeps cc's normal archive bundling. NB:
    // `nm` still lists ~20 weak/lazy Py* as "missing"
    // from the harness — those bind at array-op runtime, not init, and do NOT
    // block PyInit (the native drive reaches `numpy.exceptions` regardless).
    build.compile("molt_pyarg_shims");
    if target_arch == "wasm32" && target_os == "unknown" {
        // The admitted target flags supply the SDK search context. This
        // provider owns the library obligation, not a second path projection.
        println!("cargo:rustc-link-lib=static=c");
    }
    if owns_archive_link {
        println!("cargo:rustc-link-search=native={}", out_dir.display());
    }
    if target_arch != "wasm32" && owns_archive_link {
        println!("cargo:rustc-link-lib=static:+whole-archive=molt_pyarg_shims");
    }

    println!("cargo:rerun-if-changed={}", layout_assert.display());
    println!("cargo:rerun-if-changed={}", abi_include.display());
    println!("cargo:rerun-if-changed={}", shared_abi_include.display());

    // Force the static shim's symbols into the cdylib output so that
    // PyArg_ParseTuple / PyArg_ParseTupleAndKeywords are exported even
    // though no Rust code calls them directly.
    //
    // macOS: -force_load <path> includes every object file in the archive.
    // Linux: --whole-archive / --no-whole-archive does the same.
    match target_os.as_str() {
        "macos" => {
            // Apple targets emit SUBSECTIONS_VIA_SYMBOLS, so the section-level dead-stripper
            // can still remove symbols from whole archives if nothing calls them.
            // Explicitly export the variadic shim symbols to pin them in the dylib exports trie.
            for symbol in &variadic_export_symbols {
                let sym = format!("_{symbol}");
                println!("cargo:rustc-cdylib-link-arg=-Wl,-exported_symbol,{sym}");
            }
        }
        "linux" => {
            // Handled above by a propagating `static:+whole-archive` link-lib —
            // see the comment at the `build.compile("molt_pyarg_shims")` site.
            // A separate `--whole-archive` link-arg here double-pulled the
            // archive on LLD (`duplicate symbol`) and did not propagate to the
            // discovery harness cdylib.
            for symbol in &variadic_export_symbols {
                println!("cargo:rustc-cdylib-link-arg=-Wl,--export-dynamic-symbol={symbol}");
            }
        }
        "windows" if target_env == "msvc" => {
            for symbol in &variadic_export_symbols {
                println!("cargo:rustc-cdylib-link-arg=/EXPORT:{symbol}");
            }
        }
        "wasi" if target_arch == "wasm32" => {
            // cc owns the wasm shim archive and emits normal Cargo link metadata.
            // That bundles the single archive into molt-cpython-abi's rlib/staticlib,
            // so reloc links retain errno and variadic definitions without a second
            // downstream archive link arm or duplicate-symbol risk.
        }
        _ => {}
    }

    println!("cargo:rerun-if-changed={}", shim.display());
    println!("cargo:rerun-if-changed={}", shim_exports.display());
    println!("cargo:rerun-if-changed=../build_support/variadic_exports.rs");
    println!("cargo:rerun-if-changed=../build_support/c_codegen.rs");
    println!("cargo:rerun-if-changed=src/api/strings.rs");
    // The layout-assertion TU is generated from the Rust repr(C) authority; rebuild
    // it if that authority changes so a drift is caught immediately.
    println!("cargo:rerun-if-changed=src/abi_types.rs");
    println!("cargo:rerun-if-changed=build.rs");
}
