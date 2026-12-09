//! A source extension's native callable in the walker: the two late-TIR
//! primitives `native_call_expansion` writes (`op_kinds.toml`
//! `NativeSymbolAddr`, `CallNative`). The meaning lives in that expansion.
//! Here the walker takes the symbol's address, or calls the symbol under the
//! machine signature its ABI token names; a backend only declares the symbol
//! (`CodegenBuilder::native_callee`).

use molt_ir::native_callable_abi::{NativeCallableMachineSignature, NativeCallableMachineType};
use molt_ir::runtime_fn_generated::RuntimeBoxedReturn;
use molt_ir::tir::op_routing::NativeCallableBinding;

use super::builder::CodegenBuilder;
use super::function::{FunctionCx, ResultCustody};
use super::value_table::HeldCarrier;
use crate::tir::ops::{AttrValue, TirOp};

impl<'func, B: CodegenBuilder> FunctionCx<'func, B> {
    /// Dynamic FFI calls borrow their TIR operands. The runtime consumes one
    /// builder reference for both capability denial and ordinary dispatch.
    pub(crate) fn invoke_ffi_op(&mut self, b: &mut B, op: &TirOp) {
        use molt_codegen_abi::inline_refcount::RefcountOperation;
        use molt_ir::runtime_fn_generated::RuntimeFn;

        if op.routing().native_callable_binding == Some(NativeCallableBinding::DirectSymbol) {
            self.fatal("direct_symbol invoke_ffi survived native_call_expansion");
            return;
        }
        let prebuilt = op
            .routing()
            .native_callable_abi
            .is_some_and(|abi| abi.uses_callargs());
        if op.operands.is_empty() || (prebuilt && op.operands.len() != 2) {
            self.fatal("invoke_ffi requires a callable and the payload specified by its ABI");
            return;
        }
        let bridge =
            matches!(op.attrs.get("s_value"), Some(AttrValue::Str(mode)) if mode == "bridge");
        let lane = if bridge {
            "invoke_ffi_bridge"
        } else {
            "invoke_ffi_deopt"
        };
        let site = self.next_inline_cache_site(b, lane);
        let result = self
            .operands()
            .with_words(b, &op.operands, lane, |b, words, name| {
                let invoke = |b: &mut B, builder: B::Word| {
                    let entry = b.runtime_callee(RuntimeFn::InvokeFfiIc);
                    let required =
                        b.constant(molt_codegen_abi::box_bool_bits(i64::from(bridge)) as u64);
                    let args = [site, words[0], builder, required].map(|word| b.word_value(word));
                    let result = b.call(entry, &args).expect("invoke_ffi returns one word");
                    b.set_name(result, name);
                    b.expect_word(result)
                };
                if prebuilt {
                    let retain = b.refcount_site(RefcountOperation::Retain);
                    b.refcount(retain, words[1]);
                    invoke(b, words[1])
                } else {
                    super::calls::with_callargs(b, &words[1..], invoke)
                }
            });
        let result = b.word_value(result);
        self.bind_owned(b, op, result);
    }

    /// The extension transactions borrow a Python payload alongside a raw
    /// code address. Boxing the address or passing a raw payload violates
    /// the runtime's mixed machine ABI.
    pub(crate) fn native_transaction(
        &mut self,
        b: &mut B,
        op: &TirOp,
        runtime: molt_ir::runtime_fn_generated::RuntimeFn,
    ) {
        use super::custody::{CallTarget, RuntimeArg};
        let Some((address, payload)) = op
            .operands
            .split_first()
            .filter(|(_, payload)| payload.len() + 1 == runtime.params())
        else {
            self.fatal(format!(
                "{} requires a code address and {} payload operands",
                runtime.symbol(),
                runtime.params() - 1
            ));
            return;
        };
        if !self.runtime.contains(runtime) {
            self.fatal(format!(
                "runtime symbol `{}` is unavailable in the selected runtime",
                runtime.symbol()
            ));
            return;
        }
        let address = self.operands().resolve(b, *address);
        let args: Vec<_> = std::iter::once(RuntimeArg::Word(address))
            .chain(payload.iter().copied().map(RuntimeArg::Operand))
            .collect();
        let callee = b.runtime_callee(runtime);
        self.runtime_call(
            b,
            op,
            CallTarget::Callee(callee),
            &args,
            ResultCustody::Boxed(RuntimeBoxedReturn::OwnedValue),
            "native_transaction",
            runtime.symbol(),
        );
    }

    /// The op's symbol and its machine signature for `payload_arity`, or a
    /// fatal diagnostic when the expansion left either malformed.
    fn native_target(
        &self,
        op: &TirOp,
        payload_arity: Option<usize>,
    ) -> Option<(&'func str, NativeCallableMachineSignature)> {
        let Some((symbol, abi)) = op.routing().native_symbol_target() else {
            self.fatal(format!("{:?} lacks its native symbol or ABI", op.opcode));
            return None;
        };
        let symbol = self.func.names().resolve(symbol);
        if symbol.is_empty() {
            self.fatal(format!("{:?} has an empty native symbol", op.opcode));
            return None;
        }
        let token = abi.token();
        let Some(signature) = payload_arity
            .or(abi.fixed_arity())
            .and_then(|arity| abi.native_machine_signature(arity))
        else {
            self.fatal(format!("`{symbol}` does not fit ABI `{token}`'s arity"));
            return None;
        };
        if signature.results.len() != 1 {
            self.fatal(format!("`{symbol}` must return one value: {signature:?}"));
            return None;
        }
        Some((symbol, signature))
    }

    /// The extension symbol's code address as a raw word. Only the address
    /// crosses into the runtime transaction, which calls it with the ABI's
    /// signature; the declaration still carries that exact signature.
    pub(crate) fn native_symbol_addr_op(&mut self, b: &mut B, op: &TirOp) {
        let Some((symbol, signature)) = self.native_target(op, None) else {
            return;
        };
        let callee = b.native_callee(symbol, &signature.params, signature.results[0]);
        let address = b.function_address(callee);
        if let Some(&result) = op.results.first() {
            let address = b.word_value(address);
            self.bind(result, address, HeldCarrier::RawI64);
        }
    }

    /// A direct call of the extension symbol: Molt values in, borrowed, and
    /// one owned Molt value out, as `molt.object_call_v1` defines.
    pub(crate) fn call_native_op(&mut self, b: &mut B, op: &TirOp) {
        let Some((symbol, signature)) = self.native_target(op, Some(op.operands.len())) else {
            return;
        };
        let molt_values = |types: &[NativeCallableMachineType]| {
            types
                .iter()
                .all(|&ty| ty == NativeCallableMachineType::MoltValue)
        };
        if signature.params.len() != op.operands.len()
            || !molt_values(&signature.params)
            || !molt_values(&signature.results)
        {
            self.fatal(format!(
                "CallNative of `{symbol}` passes and returns Molt values only: {signature:?}"
            ));
            return;
        }
        let callee = b.native_callee(symbol, &signature.params, signature.results[0]);
        self.positional_runtime_call(
            b,
            op,
            callee,
            ResultCustody::Boxed(RuntimeBoxedReturn::OwnedValue),
            "native_call",
            symbol,
        );
    }
}

#[cfg(test)]
#[path = "native_tests.rs"]
mod tests;
