//! Determinism and size guard for the native arithmetic codegen family.
//!
//! Cranelift lowers scalar add/sub/mul (and their in-place and checked forms)
//! through the shared final-TIR walker, as LLVM does. The guard checks the
//! durable properties: deterministic object bytes and a bounded size for the
//! full arithmetic-family stress program, per compiler build profile.

use super::*;
use molt_ir::OpKind;

/// Deterministic 64-bit FNV-1a over the object image. A single differing
/// codegen byte flips the digest, so equality is a byte-identity assertion.
fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn binop(kind: OpKind, lhs: &str, rhs: &str, out: &str) -> OpIR {
    OpIR {
        args: Some(vec![lhs.to_string(), rhs.to_string()]),
        out: Some(out.to_string()),
        ..OpIR::new(kind)
    }
}

/// The arithmetic chain under int annotations. Entry annotations alone
/// cannot exclude boxed arguments or remove the generic Python fallback.
fn typed_int_function() -> FunctionIR {
    FunctionIR {
        module: None,
        return_abi: molt_ir::FunctionReturnAbi::Value,
        name: "arith_typed_int".to_string(),
        params: vec!["a".to_string(), "b".to_string()],
        ops: vec![
            binop(OpKind::Add, "a", "b", "s0"),
            binop(OpKind::Sub, "s0", "b", "s1"),
            binop(OpKind::Mul, "s1", "a", "s2"),
            binop(OpKind::InplaceAdd, "s2", "b", "s3"),
            binop(OpKind::InplaceSub, "s3", "a", "s4"),
            binop(OpKind::InplaceMul, "s4", "b", "s5"),
            OpIR {
                args: Some(vec!["s5".to_string()]),
                ..OpIR::new(OpKind::Ret)
            },
        ],
        param_types: Some(vec!["int".to_string(), "int".to_string()]),
        source_file: None,
        is_extern: false,
        codegen_partition: false,
        frame_locals_exposed: false,
        entries_resolved: false,
        code_temperature: Default::default(),
        execution_kind: Default::default(),
        parameter_custody: Vec::new(),
        execution_context: Default::default(),
    }
}

/// Generic (untyped) function: forces the boxed tag-check + inline-float +
/// mixed-int/float slow lanes of every family, since operands carry no static
/// scalar representation.
fn generic_function() -> FunctionIR {
    FunctionIR {
        module: None,
        return_abi: molt_ir::FunctionReturnAbi::Value,
        name: "arith_generic".to_string(),
        params: vec!["x".to_string(), "y".to_string()],
        ops: vec![
            binop(OpKind::Add, "x", "y", "g0"),
            binop(OpKind::Sub, "g0", "y", "g1"),
            binop(OpKind::Mul, "g1", "x", "g2"),
            binop(OpKind::InplaceAdd, "g2", "y", "g3"),
            binop(OpKind::InplaceSub, "g3", "x", "g4"),
            binop(OpKind::InplaceMul, "g4", "y", "g5"),
            OpIR {
                args: Some(vec!["g5".to_string()]),
                ..OpIR::new(OpKind::Ret)
            },
        ],
        param_types: None,
        source_file: None,
        is_extern: false,
        codegen_partition: false,
        frame_locals_exposed: false,
        entries_resolved: false,
        code_temperature: Default::default(),
        execution_kind: Default::default(),
        parameter_custody: Vec::new(),
        execution_context: Default::default(),
    }
}

/// The arithmetic chain under float annotations. Proven raw float operations
/// have separate machine and TIR oracles.
fn typed_float_function() -> FunctionIR {
    FunctionIR {
        module: None,
        return_abi: molt_ir::FunctionReturnAbi::Value,
        name: "arith_typed_float".to_string(),
        params: vec!["p".to_string(), "q".to_string()],
        ops: vec![
            binop(OpKind::Add, "p", "q", "f0"),
            binop(OpKind::Sub, "f0", "q", "f1"),
            binop(OpKind::Mul, "f1", "p", "f2"),
            binop(OpKind::InplaceAdd, "f2", "q", "f3"),
            binop(OpKind::InplaceSub, "f3", "p", "f4"),
            binop(OpKind::InplaceMul, "f4", "q", "f5"),
            OpIR {
                args: Some(vec!["f5".to_string()]),
                ..OpIR::new(OpKind::Ret)
            },
        ],
        param_types: Some(vec!["float".to_string(), "float".to_string()]),
        source_file: None,
        is_extern: false,
        codegen_partition: false,
        frame_locals_exposed: false,
        entries_resolved: false,
        code_temperature: Default::default(),
        execution_kind: Default::default(),
        parameter_custody: Vec::new(),
        execution_context: Default::default(),
    }
}

fn compile_arithmetic_object(
    environment: &std::sync::Arc<molt_ir::backend_environment::BackendEnvironment>,
    function: FunctionIR,
) -> Vec<u8> {
    SimpleBackend::with_compiler_resources(
        None,
        std::sync::Arc::clone(environment),
        Default::default(),
        Default::default(),
    )
    .compile(SimpleIR {
        functions: vec![function],
        profile: None,
    })
    .bytes
}

#[test]
fn arith_codegen_is_deterministic_and_size_bounded() {
    let environment = super::full_runtime_fixture();
    // Build each family as the entry. Putting three unreferenced functions
    // in one document lets whole-program reachability discard two of them.
    for function in [
        typed_int_function(),
        generic_function(),
        typed_float_function(),
    ] {
        let name = function.name.clone();
        let first = compile_arithmetic_object(&environment, function.clone());
        let second = compile_arithmetic_object(&environment, function);
        assert_eq!(
            first, second,
            "{name}: native arithmetic codegen changed bytes"
        );
        assert!(
            first.len() <= ARITH_OBJECT_SIZE_CEILING,
            "{name}: native arithmetic stress object grew past its explicit size ceiling: len={}, digest=0x{:016x}",
            first.len(),
            fnv1a_64(&first),
        );
    }
}

// Variant E with the merged producer-carrier plan emits 4,552 bytes on arm64
// (2026-11-04). Its inline RC sites deliberately add text; retain the existing
// 10.3% layout headroom rather than pinning the old runtime-call representation.
// Explicit live transport previously emitted 3,713 bytes. Deterministic layout
// movement while making another unbounded live-range/code-size regression red.
// The matching Linux x86_64 control at 4d99469744 emits a 5,576-byte ELF
// object (FNV 57e0d4815f12c728), including its different code and object
// layout. Keep approximately the same headroom for that measured target;
// the arm64 calibration is not an x86_64 object-format budget.
//
// The emitted object depends on the compiler's own build profile: a debug
// compiler hardens every pointer refcount into one runtime call
// (`RefcountStorage::HardenedPlain`), and a release compiler inlines the
// attached-plain transition (`Plain`), as production code does since Cranelift
// moved to the shared walker (5144080ca6). arm64, 2026-11-20 at 7584d01602:
// debug 4,720 bytes (FNV 46b7b3fd84e0c9d9), release 6,352 bytes
// (FNV ada08ea9e15b080e). A release compiler's object also holds the
// program's one terminal-release helper (object lifecycle S3, which every
// release site's slow call reaches): arm64, 2026-11-21, release 7,232 bytes
// (FNV c8b82a214fc2741c); a debug compiler emits no helper. Each profile keeps
// about 10% headroom. The Linux x86_64 release ceiling scales the measured
// debug control by the arm64 release/debug ratio; it is unverified until a
// Linux release run measures it. The Linux x86_64 debug control is CI's own
// measurement since the walker switch: 8,696 bytes at ed6df54b53 (CI run
// 44874314443) and 6,896 bytes (FNV 15b0f00d7379fdb8) at ccd5ac1ed8 (run
// 44889909492); the 6,144 ceiling from 4d99469744's 5,576 bytes kept main red.
//
// Successful immediate-word guards now remove RC only inside the proven
// region. On f3581ad29, Linux x86-64 cross-emission measured 11,040 bytes
// before the change and 7,824 bytes after it for the int-annotated and
// generic functions. Keep the existing ceilings for each individual object.
//
// Linux arm64 ELF from 0ce3f9c419, 2026-11-23, emits 5,880 bytes with
// debug assertions (FNV ff26fb6f2144ba98) and 9,160 without them (FNV
// 5111047ad1cbe8fe). The changed compiler produces the same release object.
// Each ceiling keeps about 10% headroom for that format and build profile.
const ARITH_OBJECT_SIZE_CEILING: usize = {
    let (debug, release) = if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        (6_480, 10_080)
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        (7_600, 9_424)
    } else {
        (5_024, 7_952)
    };
    if cfg!(debug_assertions) {
        debug
    } else {
        release
    }
};

/// One-shot capture probe: run with `--ignored --nocapture` to print the
/// current `(len, digest)` when investigating a deliberate codegen change.
#[test]
#[ignore = "capture-only: prints the golden digest, does not assert"]
fn arith_codegen_golden_capture() {
    let environment = super::full_runtime_fixture();
    for function in [
        typed_int_function(),
        generic_function(),
        typed_float_function(),
    ] {
        let name = function.name.clone();
        let bytes = compile_arithmetic_object(&environment, function);
        println!(
            "{name}: {} bytes, FNV-1a=0x{:016x}",
            bytes.len(),
            fnv1a_64(&bytes)
        );
    }
}
