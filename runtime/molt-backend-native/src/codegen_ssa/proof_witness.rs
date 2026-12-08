//! The checked build profile (HF-1029,
//! `docs/design/foundation/typed_identity_state_machines.md`, "Self-checking
//! proofs"). With `MOLT_PROOF_WITNESSES=1` the walker places, beside each
//! operation that carries a proof, that proof's witness: a test of exactly
//! what the proof claims, built from the shared `molt_codegen_abi`
//! generators. A false proof leaves through one cold call to
//! `molt_proof_witness_failed`, which names the proof attribute, its claim,
//! the function and the operation, then aborts.
//!
//! The witnesses live in the walker, after the last TIR pass, so a checked
//! build compiles exactly the TIR an unchecked build compiles and no pass can
//! move or delete a check. Every backend that lowers final TIR through the
//! walker (Cranelift, LLVM native and LLVM wasm32) gets the same checks.

use molt_codegen_abi::boxed_word::{
    BoxTag, generate_has_tag, generate_inline_int_fits, generate_is_float,
    generate_unbox_inline_int,
};
use molt_codegen_abi::proof_witness::generate_signed_range_holds;
use molt_codegen_abi::{INT_MAX_INLINE, INT_MIN_INLINE, THREAD_RECORD_PYTHON_ENTRY_COUNT_OFFSET};
use molt_ir::backend_environment::{BackendEnv, BackendEnvironment};
use molt_ir::runtime_fn_generated::RuntimeFn;
use molt_ir::tir::op_kinds_generated::ProofKind;
#[cfg(test)]
use molt_ir::tir::op_kinds_generated::{ProofWitness, WitnessCoverage};

use super::builder::CodegenBuilder;
use super::function::FunctionCx;
use super::pending;
use super::scalar;
use super::value_table::HeldCarrier;
use crate::tir::ops::TirOp;
use crate::tir::types::TirType;
use crate::tir::values::ValueId;

/// Whether this compilation is the checked build. Read once per function.
pub(crate) fn witnesses_enabled(environment: &BackendEnvironment) -> bool {
    environment.enabled(BackendEnv::MOLT_PROOF_WITNESSES)
}

/// The witnesses `witness_after` emits. A test holds this equal to the
/// `[[proof_witness]]` rows whose coverage is checked or partial, so the
/// table cannot claim a check the walker does not make, nor omit one it does.
#[cfg(test)]
const EMITTED: &[ProofWitness] = &[
    ProofWitness::NoPendingException,
    ProofWitness::PythonEntryCountUnchanged,
    ProofWitness::ResultTypeMatches,
    ProofWitness::ResultInRange,
    ProofWitness::ResultFitsInlineInt,
];

/// The state a witness reads before its operation runs.
#[derive(Clone, Copy)]
pub(crate) struct BeforeOp<W> {
    /// The pending-exception word, read when the op carries `Nothrow`.
    pending: Option<W>,
    /// The Python entry count, read when the op carries `CallbackFree`.
    entries: Option<W>,
}

/// The checked build's prologue charge: one more Python entry on this thread.
pub(crate) fn count_python_entry<B: CodegenBuilder>(b: &mut B) {
    let thread = b.thread_record_word();
    let record = b.word_to_address(thread);
    let count = b.load_word(record, THREAD_RECORD_PYTHON_ENTRY_COUNT_OFFSET);
    let next = b.add_immediate(count, 1);
    b.store_word(record, THREAD_RECORD_PYTHON_ENTRY_COUNT_OFFSET, next);
}

fn python_entry_count<B: CodegenBuilder>(b: &mut B) -> B::Word {
    let thread = b.thread_record_word();
    let record = b.word_to_address(thread);
    b.load_word(record, THREAD_RECORD_PYTHON_ENTRY_COUNT_OFFSET)
}

impl<B: CodegenBuilder> FunctionCx<'_, B> {
    /// Read what `op`'s witnesses compare against, before the op runs.
    pub(crate) fn witness_before(&mut self, b: &mut B, op: &TirOp) -> BeforeOp<B::Word> {
        let pending = op.has_proof(ProofKind::Nothrow).then(|| {
            let thread = b.thread_record_word();
            pending::exception_pending_word(b, thread)
        });
        let entries = op
            .has_proof(ProofKind::CallbackFree)
            .then(|| python_entry_count(b));
        BeforeOp { pending, entries }
    }

    /// Check each proof `op` carries, on its successful continuation.
    /// `ordinal` is the op's position in the function's emitted order.
    pub(crate) fn witness_after(
        &mut self,
        b: &mut B,
        op: &TirOp,
        before: BeforeOp<B::Word>,
        ordinal: usize,
    ) {
        if let Some(entries_before) = before.entries {
            // The op ran no Python code: no compiled prologue counted an entry
            // while it ran, whether it completed or raised.
            let entries_after = python_entry_count(b);
            let holds = b.compare(
                molt_codegen_abi::word::WordComparison::Equal,
                entries_before,
                entries_after,
            );
            self.witness(b, holds, ProofKind::CallbackFree, ordinal);
        }
        let has_result_proof =
            op.has_proof(ProofKind::InlineInt) || op.exact_result_proof().is_some();
        if before.pending.is_none() && !has_result_proof {
            return;
        }
        let thread = b.thread_record_word();
        let pending_after = pending::exception_pending_word(b, thread);
        let zero = b.constant(0);
        let still_clear = b.compare(
            molt_codegen_abi::word::WordComparison::Equal,
            pending_after,
            zero,
        );
        if let Some(pending_before) = before.pending {
            // The op cannot raise: when nothing was pending before it,
            // nothing is pending after it.
            let was_clear = b.compare(
                molt_codegen_abi::word::WordComparison::Equal,
                pending_before,
                zero,
            );
            let raised = b.bit_not(still_clear);
            let raised_here = b.both(was_clear, raised);
            let holds = b.bit_not(raised_here);
            self.witness(b, holds, ProofKind::Nothrow, ordinal);
        }
        // A result proof claims the value the op produces when it completes.
        // An op that raised produced none: its result word means nothing until
        // the following `check_exception` routes the raise. So a pending
        // exception passes every result witness. The result tests below are
        // pure word arithmetic, safe on any word. The cost: an op that
        // completes while an earlier exception is still in flight goes
        // unchecked (the rows' coverage notes say so).
        if op.has_proof(ProofKind::InlineInt) {
            for &result in &op.results {
                if let Some(holds) = self.inline_int_holds(b, result) {
                    let holds = on_completion(b, still_clear, holds);
                    self.witness(b, holds, ProofKind::InlineInt, ordinal);
                }
            }
        }
        if let (Some(ty), Some(&result)) = (op.exact_result_proof(), op.results.first()) {
            if let Some(holds) = self.exact_type_holds(b, result, &ty) {
                let holds = on_completion(b, still_clear, holds);
                self.witness(b, holds, ProofKind::ExactResult, ordinal);
            }
            if let Some(range) = op.exact_result_range()
                && let Some(holds) = self.range_holds(b, result, range.lo, range.hi)
            {
                let holds = on_completion(b, still_clear, holds);
                self.witness(b, holds, ProofKind::ExactResultRange, ordinal);
            }
        }
    }

    /// The carrier and value of an op result the walker has bound.
    fn bound(&mut self, b: &mut B, id: ValueId) -> Option<(HeldCarrier, B::Value)> {
        let carrier = self.values.repr(id)?;
        let value = self.operands().resolve(b, id);
        Some((carrier, value))
    }

    /// `InlineInt`: a raw integer result fits the inline window; a boxed one
    /// carries the inline-int tag. Other carriers hold no integer.
    fn inline_int_holds(&mut self, b: &mut B, id: ValueId) -> Option<B::Predicate> {
        match self.bound(b, id)? {
            (HeldCarrier::RawI64, value) => {
                let word = b.expect_word(value);
                Some(generate_inline_int_fits(b, word))
            }
            (HeldCarrier::Boxed, value) => {
                let word = scalar::word_of(b, value);
                Some(generate_has_tag(b, word, BoxTag::Int))
            }
            _ => None,
        }
    }

    /// `ExactResult`: a raw carrier is its type by construction; a boxed
    /// bool, float or None result carries that tag (`ProofWitness::note`).
    fn exact_type_holds(&mut self, b: &mut B, id: ValueId, ty: &TirType) -> Option<B::Predicate> {
        let (HeldCarrier::Boxed, value) = self.bound(b, id)? else {
            return None;
        };
        let word = scalar::word_of(b, value);
        match ty {
            TirType::Bool => Some(generate_has_tag(b, word, BoxTag::Bool)),
            TirType::None => Some(generate_has_tag(b, word, BoxTag::None)),
            TirType::F64 => Some(generate_is_float(b, word)),
            _ => None,
        }
    }

    /// `ExactResultRange`: the integer result lies in `lo..=hi`. A boxed
    /// result must be an inline int when the range lies in the inline
    /// window (`ProofWitness::note`).
    fn range_holds(&mut self, b: &mut B, id: ValueId, lo: i64, hi: i64) -> Option<B::Predicate> {
        match self.bound(b, id)? {
            (HeldCarrier::RawI64, value) => {
                let word = b.expect_word(value);
                generate_signed_range_holds(b, word, lo, hi)
            }
            (HeldCarrier::Boxed, value) if INT_MIN_INLINE <= lo && hi <= INT_MAX_INLINE => {
                let word = scalar::word_of(b, value);
                let tagged = generate_has_tag(b, word, BoxTag::Int);
                let payload = generate_unbox_inline_int(b, word);
                let in_range = generate_signed_range_holds(b, payload, lo, hi)?;
                Some(b.both(tagged, in_range))
            }
            _ => None,
        }
    }

    /// Continue when `holds`; otherwise report `kind` at this op and abort.
    fn witness(&mut self, b: &mut B, holds: B::Predicate, kind: ProofKind, ordinal: usize) {
        let message = format!("{} ({}) in {}", kind.attr(), kind.claim(), self.func.name);
        emit_witness(b, holds, &message, ordinal);
    }
}

/// A result witness's predicate: `holds`, or the op did not complete
/// (`completed` is false while an exception is pending).
fn on_completion<B: CodegenBuilder>(
    b: &mut B,
    completed: B::Predicate,
    holds: B::Predicate,
) -> B::Predicate {
    let fails = b.bit_not(holds);
    let completed_and_fails = b.both(completed, fails);
    b.bit_not(completed_and_fails)
}

/// Continue in a fresh block when `holds`; otherwise call
/// `molt_proof_witness_failed` with `message` and `ordinal` from a cold
/// block that never returns.
pub(crate) fn emit_witness<B: CodegenBuilder>(
    b: &mut B,
    holds: B::Predicate,
    message: &str,
    ordinal: usize,
) {
    let checked = b.create_block("proof_witness_checked");
    let failed = b.create_block("proof_witness_failed");
    b.branch_if(holds, (checked, &[]), (failed, &[]));
    b.switch_to_block(failed);
    let address = b.bytes_constant(message.as_bytes(), "__molt_proof_witness_", "");
    let address = b.address_to_word(address);
    let length = b.constant(message.len() as u64);
    let ordinal = b.constant(ordinal as u64);
    let callee = b.runtime_callee(RuntimeFn::ProofWitnessFailed);
    let args = [
        b.word_value(address),
        b.word_value(length),
        b.word_value(ordinal),
    ];
    b.call_cold(callee, &args);
    b.unreachable();
    b.switch_to_block(checked);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The table's checked and partial witnesses are exactly the ones the
    /// walker emits, and every proof kind's witness is a table row.
    #[test]
    fn coverage_names_exactly_the_emitted_witnesses() {
        let tested: Vec<_> = ProofWitness::ALL
            .iter()
            .copied()
            .filter(|w| w.coverage() != WitnessCoverage::Pending)
            .collect();
        assert_eq!(tested, EMITTED);
        for kind in ProofKind::ALL {
            assert!(ProofWitness::ALL.contains(&kind.witness()), "{kind:?}");
        }
    }

    /// The `InlineInt` witness as Cranelift machine code: the input word
    /// stands for the raw result the proof covers.
    #[cfg(feature = "native-backend")]
    fn inline_int_kernel() -> impl crate::codegen_ssa::differential::Kernel<Fact = ()> {
        crate::codegen_ssa::differential::kernel!(; |b, inputs| -> () {
            let word = b.expect_word(inputs[0]);
            let holds = generate_inline_int_fits(b, word);
            emit_witness(b, holds, "inline_int_proof (test claim) in witness_kernel", 7);
            ((), vec![inputs[0]])
        })
    }

    /// A true proof passes its witness: the code continues with the value
    /// and asks the runtime for nothing.
    #[cfg(feature = "native-backend")]
    #[test]
    fn a_true_proof_continues_past_its_witness() {
        use crate::codegen_ssa::scalar::tests::Value;
        for value in [
            0i64,
            -1,
            molt_codegen_abi::INT_MAX_INLINE,
            molt_codegen_abi::INT_MIN_INLINE,
        ] {
            let run = crate::codegen_ssa::differential::machine(
                &inline_int_kernel(),
                &[Value::Word(value as u64)],
                false,
            );
            assert!(
                run.runtime_calls.is_empty(),
                "{value}: {:?}",
                run.runtime_calls
            );
            assert!(matches!(run.results[..], [Value::Word(w)] if w == value as u64));
        }
    }

    const DEATH_CHILD: &str = "MOLT_PROOF_WITNESS_DEATH_TEST_CHILD";

    /// Run `test` (this module's test of that name) as a child that must
    /// abort with `report` on stderr.
    #[cfg(feature = "native-backend")]
    fn assert_child_aborts(test: &str, report: &str) {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                &format!("codegen_ssa::proof_witness::tests::{test}"),
                "--nocapture",
                "--test-threads=1",
            ])
            .env(DEATH_CHILD, "1")
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            !output.status.success(),
            "the child exited cleanly: {stderr}"
        );
        assert!(
            stderr.contains(report),
            "the abort did not name the proof: {stderr}"
        );
        assert!(!stderr.contains("let a false proof continue"), "{stderr}");
    }

    /// A false proof stops at its witness: the program aborts and names the
    /// proof and the operation. The aborting run is a child process.
    #[cfg(feature = "native-backend")]
    #[test]
    fn a_false_proof_aborts_at_its_witness_naming_it() {
        use crate::codegen_ssa::scalar::tests::Value;
        if std::env::var_os(DEATH_CHILD).is_some() {
            let outside = (molt_codegen_abi::INT_MAX_INLINE + 1) as u64;
            crate::codegen_ssa::differential::machine(
                &inline_int_kernel(),
                &[Value::Word(outside)],
                false,
            );
            unreachable!("the witness let a false proof continue");
        }
        assert_child_aborts(
            "a_false_proof_aborts_at_its_witness_naming_it",
            "molt: proof witness failed: inline_int_proof (test claim) in witness_kernel, op 7",
        );
    }

    /// A `CallbackFree` witness around a stand-in op: `entries` prologue
    /// charges run between the two reads, as a hidden callback's would.
    #[cfg(feature = "native-backend")]
    fn callback_free_kernel(
        entries: usize,
    ) -> impl crate::codegen_ssa::differential::Kernel<Fact = ()> {
        crate::codegen_ssa::differential::kernel!(entries: usize = entries; |b, inputs| -> () {
            let before = python_entry_count(b);
            for _ in 0..*entries {
                count_python_entry(b);
            }
            let after = python_entry_count(b);
            let holds = b.compare(
                molt_codegen_abi::word::WordComparison::Equal,
                before,
                after,
            );
            emit_witness(b, holds, "callback_free_proof (test claim) in callback_kernel", 5);
            ((), vec![inputs[0]])
        })
    }

    /// An op that entered no Python code passes its witness.
    #[cfg(feature = "native-backend")]
    #[test]
    fn a_callback_free_op_continues_past_its_witness() {
        use crate::codegen_ssa::scalar::tests::Value;
        let run = crate::codegen_ssa::differential::machine(
            &callback_free_kernel(0),
            &[Value::Word(9)],
            false,
        );
        assert!(run.runtime_calls.is_empty(), "{:?}", run.runtime_calls);
        assert!(matches!(run.results[..], [Value::Word(9)]));
    }

    /// An op that entered Python code aborts at its witness.
    #[cfg(feature = "native-backend")]
    #[test]
    fn an_op_that_entered_python_aborts_at_its_callback_free_witness() {
        use crate::codegen_ssa::scalar::tests::Value;
        if std::env::var_os(DEATH_CHILD).is_some() {
            crate::codegen_ssa::differential::machine(
                &callback_free_kernel(1),
                &[Value::Word(9)],
                false,
            );
            unreachable!("the witness let a false proof continue");
        }
        assert_child_aborts(
            "an_op_that_entered_python_aborts_at_its_callback_free_witness",
            "molt: proof witness failed: callback_free_proof (test claim) in callback_kernel, op 5",
        );
    }

    /// A result witness after an op that may raise: the op is a sized
    /// constructor (the model fails it on request), the second input stands
    /// for the op's result word.
    #[cfg(feature = "native-backend")]
    fn raising_op_kernel() -> impl crate::codegen_ssa::differential::Kernel<Fact = ()> {
        crate::codegen_ssa::differential::kernel!(; |b, inputs| -> () {
            let constructor = b.runtime_callee(RuntimeFn::SetNew);
            b.call(constructor, &[inputs[0]]);
            let thread = b.thread_record_word();
            let pending = pending::exception_pending_word(b, thread);
            let zero = b.constant(0);
            let completed = b.compare(
                molt_codegen_abi::word::WordComparison::Equal,
                pending,
                zero,
            );
            let word = b.expect_word(inputs[1]);
            let holds = generate_inline_int_fits(b, word);
            let holds = on_completion(b, completed, holds);
            emit_witness(b, holds, "inline_int_proof (test claim) in raising_kernel", 3);
            ((), vec![inputs[1]])
        })
    }

    /// An op that raised produced no result, so its result witness passes
    /// whatever word the result holds; an op that completed is checked.
    #[cfg(feature = "native-backend")]
    #[test]
    fn a_result_witness_passes_an_op_that_raised() {
        use crate::codegen_ssa::scalar::tests::Value;
        use crate::native_backend::codegen_builder::machine::run_with_pending_byte;
        let outside = (molt_codegen_abi::INT_MAX_INLINE + 1) as u64;
        for (fail, result) in [(true, outside), (false, 5)] {
            let run = run_with_pending_byte(
                &raising_op_kernel(),
                &[Value::Word(4), Value::Word(result)],
                fail,
                u8::from(fail),
            );
            assert!(
                !run.runtime_calls.contains(&RuntimeFn::ProofWitnessFailed),
                "fail={fail}: {:?}",
                run.runtime_calls
            );
            assert!(matches!(run.results[..], [Value::Word(w)] if w == result));
        }
    }

    /// An op that completed with a false result aborts at the witness.
    #[cfg(feature = "native-backend")]
    #[test]
    fn a_completed_op_with_a_false_result_aborts() {
        use crate::codegen_ssa::scalar::tests::Value;
        use crate::native_backend::codegen_builder::machine::run_with_pending_byte;
        if std::env::var_os(DEATH_CHILD).is_some() {
            let outside = (molt_codegen_abi::INT_MAX_INLINE + 1) as u64;
            run_with_pending_byte(
                &raising_op_kernel(),
                &[Value::Word(4), Value::Word(outside)],
                false,
                0,
            );
            unreachable!("the witness let a false proof continue");
        }
        assert_child_aborts(
            "a_completed_op_with_a_false_result_aborts",
            "molt: proof witness failed: inline_int_proof (test claim) in raising_kernel, op 3",
        );
    }
}
