use std::env;
use std::fs;
use std::path::{Path, PathBuf};

#[path = "../build_support/out_file.rs"]
mod out_file;
#[path = "../build_support/variadic_exports.rs"]
mod variadic_exports;
#[path = "../build_support/wasi_sysroot.rs"]
mod wasi_sysroot;

fn main() {
    // Native C fixtures use this image's Cargo identities, never an ambient
    // rustc host (which may differ during cross-target or emulated testing).
    for key in ["HOST", "TARGET"] {
        let value = env::var(key).unwrap_or_else(|_| panic!("Cargo {key} missing"));
        println!("cargo:rustc-env=MOLT_CARGO_{key}={value}");
    }
    emit_generated_object_abi_symbol();
    let target_arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let target_family = env::var("CARGO_CFG_TARGET_FAMILY").unwrap_or_default();
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR missing"));
    emit_wasm_long_double_link_policy(&target_arch, &out_dir);
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    emit_c_api_version(&manifest_dir, &out_dir);
    emit_cpython_abi_variadic_export_anchors(&manifest_dir, &out_dir);

    // The manifest owns only the dependency rlib. Final native/WASM producers
    // select their exact external crate types at Cargo level; Cargo's artifact
    // report, rather than a fixed-name target alias, owns publication identity.
    emit_cpython_abi_requested_export_anchors(&out_dir, &target_arch);
    emit_test_c_initializers(&out_dir);

    // Networking providers. The stdlib_net Cargo feature requests networking;
    // these cfgs name the provider that implements it:
    // - `molt_has_net_io`: the native socket ABI (unix targets);
    // - `molt_wasm_net`: the WASM host-call socket ABI;
    // - `molt_net`: either provider.
    // Without a provider the runtime defines no networking symbol. The
    // intrinsic manifest declares those symbols `feature = "stdlib_net",
    // not(target_os = "windows")`, so reachability selects the feature or
    // refuses the build (HF-487); nothing raises "not available" at run time.
    // Windows has no provider until the WinSock constants, sockaddr storage,
    // resolver, SSL fd ownership, and poller contracts land as one coherent
    // target implementation.
    println!("cargo:rustc-check-cfg=cfg(molt_has_net_io)");
    println!("cargo:rustc-check-cfg=cfg(molt_wasm_net)");
    println!("cargo:rustc-check-cfg=cfg(molt_net)");
    // CARGO_FEATURE_<NAME> is set for every enabled Cargo feature.
    if env::var("CARGO_FEATURE_STDLIB_NET").is_ok() {
        if target_arch == "wasm32" {
            println!("cargo:rustc-cfg=molt_wasm_net");
            println!("cargo:rustc-cfg=molt_net");
        } else if target_family.split(',').any(|family| family == "unix") {
            println!("cargo:rustc-cfg=molt_has_net_io");
            println!("cargo:rustc-cfg=molt_net");
        }
    }

    println!("cargo:rerun-if-changed=../build_support/wasi_sysroot.rs");
    println!("cargo:rerun-if-changed=../build_support/variadic_exports.rs");
    println!("cargo:rerun-if-changed=src/object/ops.rs");
    println!("cargo:rerun-if-changed=build.rs");
}

/// `export_name` takes a literal, so Cargo carries the computed link symbol to
/// the witness. The runtime asserts that its target build computes the same one.
fn emit_generated_object_abi_symbol() {
    let symbol = if env::var_os("CARGO_FEATURE_FREE_THREADED").is_some() {
        molt_codegen_abi::GENERATED_OBJECT_ABI_FREE_THREADED_SYMBOL
    } else {
        molt_codegen_abi::GENERATED_OBJECT_ABI_GIL_SYMBOL
    };
    println!("cargo:rustc-env=MOLT_GENERATED_OBJECT_ABI_SYMBOL={symbol}");
}

fn emit_cpython_abi_variadic_export_anchors(manifest_dir: &Path, out_dir: &Path) {
    let manifest = manifest_dir.join("../molt-cpython-abi/shims/pyarg_variadic.exports");
    let symbols = variadic_exports::load_variadic_exports(&manifest);
    let output = out_dir.join("molt_cpython_abi_variadic_exports.rs");
    out_file::write_if_changed(&output, variadic_exports::render_rust_anchors(&symbols))
        .unwrap_or_else(|error| panic!("failed to write {}: {error}", output.display()));
    println!("cargo:rerun-if-changed={}", manifest.display());
}

fn emit_cpython_abi_requested_export_anchors(out_dir: &Path, target_arch: &str) {
    println!("cargo:rerun-if-env-changed=MOLT_WASM_CPYTHON_ABI_EXPORTS");
    println!("cargo:rerun-if-env-changed=MOLT_WASM_CPYTHON_ABI_DATA_EXPORTS");
    let output = out_dir.join("molt_cpython_abi_requested_exports.rs");
    let raw = env::var("MOLT_WASM_CPYTHON_ABI_EXPORTS").unwrap_or_default();
    let raw_data = env::var("MOLT_WASM_CPYTHON_ABI_DATA_EXPORTS").unwrap_or_default();
    let mut function_symbols = Vec::new();
    let mut data_symbols = Vec::new();
    if target_arch == "wasm32" {
        let requested_symbols = parse_cpython_abi_export_symbol_list(&raw);
        let requested_data_symbols = parse_cpython_abi_export_symbol_list(&raw_data);
        for symbol in &requested_data_symbols {
            if !requested_symbols.contains(symbol) {
                panic!(
                    "CPython ABI data export symbol {symbol} was not requested for WASM runtime"
                );
            }
        }
        for symbol in requested_symbols {
            if requested_data_symbols.contains(&symbol) {
                data_symbols.push(symbol.to_string());
            } else {
                function_symbols.push(symbol.to_string());
            }
        }
        function_symbols.sort();
        function_symbols.dedup();
        data_symbols.sort();
        data_symbols.dedup();
    }

    let mut source = String::new();
    source.push_str("// @generated by runtime/molt-runtime/build.rs\n");
    if !function_symbols.is_empty() || !data_symbols.is_empty() {
        source.push_str("unsafe extern \"C\" {\n");
        for symbol in &function_symbols {
            source.push_str(&format!("    fn {symbol}();\n"));
        }
        for symbol in &data_symbols {
            source.push_str(&format!("    static mut {symbol}: u8;\n"));
        }
        source.push_str("}\n\n");
    }
    source.push_str(&format!(
        "#[used]\nstatic MOLT_CPYTHON_ABI_REQUESTED_FUNCTION_EXPORT_ANCHORS: [unsafe extern \"C\" fn(); {}] = [\n",
        function_symbols.len()
    ));
    for symbol in &function_symbols {
        source.push_str(&format!("    {symbol},\n"));
    }
    source.push_str("];\n\n");
    source.push_str("pub(super) fn requested_export_anchor_count() -> usize {\n");
    source.push_str(
        "    core::hint::black_box(MOLT_CPYTHON_ABI_REQUESTED_FUNCTION_EXPORT_ANCHORS.as_ptr());\n",
    );
    if !data_symbols.is_empty() {
        source.push_str("    unsafe {\n");
        for symbol in &data_symbols {
            source.push_str(&format!(
                "        core::hint::black_box(&raw mut {symbol});\n"
            ));
        }
        source.push_str("    }\n");
    }
    source.push_str("    MOLT_CPYTHON_ABI_REQUESTED_FUNCTION_EXPORT_ANCHORS.len()");
    if !data_symbols.is_empty() {
        source.push_str(&format!(" + {}", data_symbols.len()));
    }
    source.push('\n');
    source.push_str("}\n");
    out_file::write_if_changed(output, source)
        .expect("failed to write CPython ABI WASM export anchors");
}

/// Link the pinned C archive into the test image, and list its initializers
/// with their addresses. The first line of the variable is the archive.
fn emit_test_c_initializers(out_dir: &Path) {
    println!("cargo:rerun-if-env-changed=MOLT_TEST_C_ARCHIVE");
    let request = env::var("MOLT_TEST_C_ARCHIVE").unwrap_or_default();
    let mut lines = request.lines();
    if let Some(archive) = lines.next().map(Path::new) {
        let (Some(directory), Some(name)) = (archive.parent(), archive.file_name()) else {
            panic!("MOLT_TEST_C_ARCHIVE names no archive: {request}");
        };
        println!("cargo:rerun-if-changed={}", archive.display());
        println!("cargo:rustc-link-search=native={}", directory.display());
        println!(
            "cargo:rustc-link-lib=static:-bundle,+verbatim={}",
            name.display()
        );
    }
    let symbols: Vec<_> = lines.collect();
    let mut source = String::from("// @generated by runtime/molt-runtime/build.rs\n");
    for symbol in &symbols {
        assert!(is_c_identifier(symbol), "not a C symbol: {symbol}");
        source.push_str(&format!("unsafe extern \"C\" {{ fn {symbol}(); }}\n"));
    }
    source.push_str("const C_INITIALIZERS: &[(&str, unsafe extern \"C\" fn())] = &[\n");
    for symbol in &symbols {
        source.push_str(&format!("    (\"{symbol}\", {symbol}),\n"));
    }
    source.push_str("];\n");
    out_file::write_if_changed(out_dir.join("test_c_initializers.rs"), source)
        .expect("write the C initializers of the test image");
}

fn parse_cpython_abi_export_symbol_list(raw: &str) -> Vec<String> {
    let mut symbols = Vec::new();
    for symbol in raw.split(|ch: char| ch == ',' || ch == ';' || ch.is_whitespace()) {
        let symbol = symbol.trim();
        if symbol.is_empty() {
            continue;
        }
        if !is_c_identifier(symbol) {
            panic!("invalid CPython ABI export symbol requested for WASM runtime: {symbol}");
        }
        symbols.push(symbol.to_string());
    }
    symbols.sort();
    symbols.dedup();
    symbols
}

fn is_c_identifier(symbol: &str) -> bool {
    let mut chars = symbol.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first == '_' || first.is_ascii_alphabetic()) {
        return false;
    }
    chars.all(|ch| ch == '_' || ch.is_ascii_alphanumeric())
}

/// Local native-library ordering puts the SDK formatter before SDK libc.
/// Unbundled lazy inputs avoid duplicating the formatter in the manual reloc
/// link. Raw library links use the selected libc and no executable startup CRT.
/// Emscripten owns a different C runtime and receives no WASI archive.
fn emit_wasm_long_double_link_policy(target_arch: &str, out_dir: &Path) {
    if target_arch != "wasm32" {
        return;
    }
    let target_os = env::var("CARGO_CFG_TARGET_OS").expect("Cargo target OS");
    if target_os == "emscripten" {
        return;
    }
    if target_os != "wasi" && target_os != "unknown" {
        panic!("unsupported wasm C-runtime target OS: {target_os}");
    }
    let plan = wasi_sysroot::WasiCAbiPlan::from_environment();
    let member = |role: &str| {
        plan.members
            .iter()
            .find(|(name, _)| name == role)
            .expect("canonical WASI member role")
            .1
            .as_path()
    };
    // Only the cfg(test) WASI command image consumes this object. Keeping its
    // selection in the admitted C-ABI plan avoids a second SDK path authority;
    // a Cargo-wide link argument would also reach unrelated final artifacts.
    if target_os == "wasi" {
        let filename = member("crt_command")
            .file_name()
            .and_then(|name| name.to_str())
            .expect("WASI command CRT filename");
        // Rust's raw WasmLd forwards native names as `-l NAME` and does not
        // implement +verbatim. wasm-ld's colon syntax selects the exact object
        // without library prefix/suffix expansion or copying it into an archive.
        let name = format!(":{filename}");
        // #[link] requires a literal, so project the admitted filename through
        // the same build output mechanism used by the other Rust declarations.
        out_file::write_if_changed(
            out_dir.join("molt_wasi_test_startup.rs"),
            format!(
                "#[link(name = {name:?}, kind = \"static\", modifiers = \"-bundle\")]\nunsafe extern \"C\" {{}}\n"
            ),
        )
        .expect("cannot write WASI test startup declaration");
    }
    // SDK filenames already follow the target's lib<name>.a grammar.
    // Keep the original admitted bytes in place; no OUT_DIR copies or aliases.
    for (source, library) in [
        (member("long_double"), "c-printscan-long-double"),
        (member("libc"), "c"),
        (member("compiler_rt"), "clang_rt.builtins"),
    ] {
        // Target flags already own the SDK search context, including for
        // dependencies and proof capture before this build script executes.
        let whole = if source == member("long_double") {
            ",+whole-archive"
        } else {
            ""
        };
        println!("cargo:rustc-link-lib=static:-bundle{whole}={library}");
    }
}

/// The shipped header owns the compiled C layout major on every target.
fn emit_c_api_version(manifest_dir: &Path, out_dir: &Path) {
    let header = manifest_dir.join("../../include/molt/molt.h");
    println!("cargo:rerun-if-changed={}", header.display());
    let source = fs::read_to_string(&header).expect("cannot read C API version authority");
    let definitions: Vec<Vec<_>> = source
        .lines()
        .map(|line| line.split_whitespace().collect::<Vec<_>>())
        .filter(|words| words.starts_with(&["#define", "MOLT_C_API_VERSION"]))
        .collect();
    assert_eq!(
        definitions.len(),
        1,
        "expected one whole-line C API version definition"
    );
    assert_eq!(
        definitions[0].len(),
        3,
        "C API version must be a single numeric literal"
    );
    let literal = definitions[0][2];
    let digits = literal.strip_suffix('u').unwrap_or(literal);
    assert!(
        !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit()),
        "C API version must be a numeric u32 literal"
    );
    let version = digits.parse::<u32>().expect("C API version exceeds u32");
    out_file::write_if_changed(
        out_dir.join("molt_c_api_version.rs"),
        format!(
            "/// libmolt C-API surface version.\npub const MOLT_C_API_VERSION: u32 = {version};\n"
        ),
    )
    .expect("cannot write C API version projection");
}
