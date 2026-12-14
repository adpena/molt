// Final-link execution of one generated native object (Cranelift or LLVM)
// against a no_std Rust provider crate and a Rust harness. Include beside
// `cargo_test_artifacts`; every input, archive and image stays in Cargo image
// custody until successful execution retires the fixture's scratch.

use super::cargo_test_artifacts::CargoTestArtifacts;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Bind explicit fixture declarations to the same generated physical ABI as
/// the object under test. Signatures and arguments remain fixture-authored.
pub fn bind_execution_abi_source(source: &str) -> String {
    let source = if source.contains("@THREAD_RECORD_STORAGE@") {
        source.replace(
            "@THREAD_RECORD_STORAGE@",
            &thread_record_fixture_source(source),
        )
    } else {
        source.to_owned()
    };
    let source = source
        .replace(
            "@EXECUTION_SUFFIX@",
            molt_ir::runtime_callable_abi_generated::ATTACHED_EXECUTION_CONTEXT_ABI_SUFFIX,
        )
        .replace(
            "@BOX_NONE@",
            &(molt_codegen_abi::box_none_bits() as u64).to_string(),
        )
        .replace(
            "@BOX_INT_0@",
            &(molt_codegen_abi::box_int_bits(0) as u64).to_string(),
        )
        .replace(
            "@BOX_INT_7@",
            &(molt_codegen_abi::box_int_bits(7) as u64).to_string(),
        )
        .replace(
            "@BOX_PTR_PAYLOAD_MASK@",
            &molt_codegen_abi::POINTER_MASK.to_string(),
        )
        .replace(
            "@BOX_INLINE_MIN@",
            &molt_codegen_abi::INT_MIN_INLINE.to_string(),
        )
        .replace(
            "@BOX_INLINE_MAX@",
            &molt_codegen_abi::INT_MAX_INLINE.to_string(),
        );
    [
        0x100, 0x101, 0x102, 0x103, 0x200, 0x300, 0x301, 0x302, 0x400, 0x401, 0x501, 0x502,
    ]
    .into_iter()
    .fold(source, |source, address| {
        source.replace(
            &format!("@PTR_{address:X}@"),
            &(molt_codegen_abi::box_ptr_bits(address) as u64).to_string(),
        )
    })
}

/// The record type and the accessors `provider` calls, so no emitted item is
/// dead in any provider.
fn thread_record_fixture_source(provider: &str) -> String {
    use molt_codegen_abi::{
        CompiledRefcountAdmission, NO_VIRTUAL_EXCEPTION_DEPTH, SEQUENCE_STORAGE_WORD_BYTES,
        THREAD_RECORD_BYTES, THREAD_RECORD_EXCEPTION_PENDING_OFFSET,
        THREAD_RECORD_FRAME_TOP_OFFSET, THREAD_RECORD_PENDING_INVOCATION_OFFSET,
        THREAD_RECORD_PENDING_WORK_PTR_OFFSET, THREAD_RECORD_RECURSION_DEPTH_OFFSET,
        THREAD_RECORD_RECURSION_LIMIT_PTR_OFFSET, THREAD_RECORD_VIRTUAL_EXCEPTION_DEPTH_OFFSET,
        ThreadRecordWord,
    };

    let fields = [
        ("pending", "u8", THREAD_RECORD_EXCEPTION_PENDING_OFFSET),
        ("invocation", "u64", THREAD_RECORD_PENDING_INVOCATION_OFFSET),
        ("work", "u64", THREAD_RECORD_PENDING_WORK_PTR_OFFSET),
        ("frame_top", "u64", THREAD_RECORD_FRAME_TOP_OFFSET),
        ("depth", "u64", THREAD_RECORD_RECURSION_DEPTH_OFFSET),
        ("limit", "u64", THREAD_RECORD_RECURSION_LIMIT_PTR_OFFSET),
    ];
    let accessors = fields
        .into_iter()
        .filter(|(name, _, _)| provider.contains(&format!("FixtureThreadRecord::{name}(")))
        .map(|(name, storage, offset)| {
            format!(
                r#"
    unsafe fn {name}(record: *mut Self) -> *mut {storage} {{
        unsafe {{ record.cast::<u8>().add({offset}).cast() }}
    }}
"#
            )
        })
        .collect::<String>();
    let word_bytes = size_of::<u64>();
    format!(
        r#"
#[repr(C, align({alignment}))]
struct FixtureThreadRecord([u64; {words}]);
impl FixtureThreadRecord {{
    const fn new() -> Self {{
        let mut words = [0; {words}];
        words[{refcount_word}] = {runtime_refcount};
        words[{virtual_depth_word}] = {no_virtual_depth};
        Self(words)
    }}
{accessors}
}}
"#,
        alignment = SEQUENCE_STORAGE_WORD_BYTES,
        words = THREAD_RECORD_BYTES / word_bytes,
        refcount_word = ThreadRecordWord::RefcountAdmission.offset() as usize / word_bytes,
        runtime_refcount = CompiledRefcountAdmission::Runtime as u64,
        virtual_depth_word = THREAD_RECORD_VIRTUAL_EXCEPTION_DEPTH_OFFSET as usize / word_bytes,
        no_virtual_depth = NO_VIRTUAL_EXCEPTION_DEPTH,
    )
}

/// A real context header shared by the provider and its host harness. The
/// provider expression resolves its independent thread-record oracle. This
/// getter is a host control boundary, not an attached Python callable.
pub fn execution_context_fixture_source(thread_record_expression: &str) -> String {
    use molt_codegen_abi::{
        ATTACHED_CONTEXT_THREAD_RECORD_OFFSET, AttachedExecutionContextStorage,
    };

    format!(
        r#"
#[repr(C, align({alignment}))]
struct FixtureExecutionContext([u8; {bytes}]);
static mut FIXTURE_EXECUTION_CONTEXT: FixtureExecutionContext = FixtureExecutionContext([0; {bytes}]);
#[no_mangle]
pub extern "C" fn fixed_execution_context() -> u64 {{
    unsafe {{
        let context = core::ptr::addr_of_mut!(FIXTURE_EXECUTION_CONTEXT);
        context.cast::<u8>().add({record}).cast::<u64>().write({thread_record_expression});
        context as u64
    }}
}}
"#,
        alignment = align_of::<AttachedExecutionContextStorage>(),
        bytes = size_of::<AttachedExecutionContextStorage>(),
        record = ATTACHED_CONTEXT_THREAD_RECORD_OFFSET,
    )
}

/// Resolve the fixture compiler; actual compilation must fail if it is unavailable.
pub fn rustc_path() -> PathBuf {
    std::env::var_os("RUSTC")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("rustc"))
}

fn run_checked(command: &mut Command, purpose: &str) {
    let output = command
        .output()
        .unwrap_or_else(|error| panic!("{purpose}: failed to start: {error}"));
    assert!(
        output.status.success(),
        "{purpose}: status={}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Compile `provider_source_text` to a Rust archive, final-link the generated
/// object with it into `harness_source_text`, and run the resulting binary.
pub fn link_and_run_native_object(
    rustc: &Path,
    artifact_name: &str,
    object_bytes: Vec<u8>,
    provider_source_text: &str,
    harness_source_text: &str,
    purpose: &str,
) {
    let artifacts = CargoTestArtifacts::new(artifact_name).unwrap_or_else(|error| {
        panic!("create {purpose} outputs within Cargo image custody: {error:?}")
    });
    let temp = artifacts.path();
    let app_object = temp.join("native_callable_app.o");
    let provider_source = temp.join("provider.rs");
    let provider_archive = temp.join("libnative_callable_provider.rlib");
    let harness_source = temp.join("harness.rs");
    let executable = temp.join(if cfg!(windows) {
        "native_callable_execution.exe"
    } else {
        "native_callable_execution"
    });
    fs::write(&app_object, object_bytes).expect("write generated app object");
    fs::write(
        &provider_source,
        bind_execution_abi_source(provider_source_text),
    )
    .expect("write native provider source");
    run_checked(
        artifacts
            .command(rustc)
            .expect("resolve fixture compiler")
            .arg("--edition=2021")
            .arg("--crate-name=native_callable_provider")
            .arg("--crate-type=rlib")
            .arg("-Cpanic=abort")
            .arg(artifacts.argument("", &provider_source).unwrap())
            .arg("-o")
            .arg(artifacts.argument("", &provider_archive).unwrap()),
        &format!("compile {purpose} provider Rust archive"),
    );
    // Let rustc order the provider before its transitive core/compiler-builtins
    // dependencies. A raw link-arg archive arrives after those libraries and
    // leaves AArch64 outlined atomics unresolved. This explicit crate use also
    // retains providers reached only from the generated object's C ABI calls.
    fs::write(
        &harness_source,
        format!(
            "{}\nextern crate native_callable_provider;\n",
            bind_execution_abi_source(harness_source_text)
        ),
    )
    .expect("write native execution harness");
    run_checked(
        artifacts
            .command(rustc)
            .expect("resolve fixture compiler")
            .arg("--edition=2021")
            .arg("-Cpanic=abort")
            .arg(artifacts.argument("", &harness_source).unwrap())
            .arg("--extern")
            .arg(
                artifacts
                    .argument("native_callable_provider=", &provider_archive)
                    .unwrap(),
            )
            .arg("-C")
            .arg(artifacts.argument("link-arg=", &app_object).unwrap())
            .arg("-o")
            .arg(artifacts.argument("", &executable).unwrap()),
        &format!("final-link generated object with {purpose} provider archive"),
    );
    run_checked(
        &mut Command::new(&executable),
        &format!("execute final-linked {purpose} binary"),
    );
    // The executable and both compiler invocations have exited. No replay
    // receipt refers to this fixture, so its owner is ready to retire.
    fs::remove_dir_all(temp).unwrap_or_else(|error| panic!("retire {purpose} scratch: {error}"));
}
