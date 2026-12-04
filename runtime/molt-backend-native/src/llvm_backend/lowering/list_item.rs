//! LLVM's placement of the shared list item read and store
//! (`molt_codegen_abi::list_item` owns the meaning; the walker's object
//! family calls it as a site body). As the method site bodies are, each
//! runtime miss entry gets one always-inlined internal body.
use super::*;
#[cfg(feature = "llvm")]
use crate::llvm_backend::execution_abi::ExecutionBuilderExt;
use molt_codegen_abi::iter_step::generate_iter_step;
use molt_codegen_abi::list_item::{
    ItemContainers, ListLocking, generate_list_append, generate_list_item_get,
    generate_list_item_set, generate_list_length,
};
use molt_codegen_abi::tee_step::generate_tee_next;
use molt_codegen_abi::word::WordBuilder;

impl<'ctx> LlvmBackend<'ctx> {
    /// The closure slot read (`molt_codegen_abi::closure_slot`), always
    /// inlined: `(context, owner, offset, admission) -> owned word`.
    pub(super) fn closure_load_helper(&self) -> FunctionValue<'ctx> {
        self.site_helper("__molt_closure_load", 3, |b, words| {
            let &[owner, offset] = words else {
                unreachable!("the closure load helper's parameters")
            };
            molt_codegen_abi::closure_slot::generate_closure_load(b, owner, offset)
        })
    }

    /// The closure slot store, whose miss calls `molt_closure_store(owner,
    /// offset, value)`: `(context, owner, offset, value, admission) -> None`.
    pub(super) fn closure_store_helper(&self) -> FunctionValue<'ctx> {
        let cold_fn = self.runtime_import(RuntimeFn::ClosureStore);
        self.site_helper("__molt_closure_store", 4, |b, words| {
            let &[owner, offset, value] = words else {
                unreachable!("the closure store helper's parameters")
            };
            molt_codegen_abi::closure_slot::generate_closure_store(
                b,
                owner,
                offset,
                value,
                ListLocking::BUILD,
                |b| {
                    b.words
                        .builder
                        .build_execution_call(
                            cold_fn,
                            &[owner.into(), offset.into(), value.into()],
                            "closure_store_miss",
                        )
                        .unwrap();
                },
            );
            b.constant(molt_codegen_abi::QNAN | molt_codegen_abi::TAG_NONE)
        })
    }

    /// The sequence iterator step (`molt_codegen_abi::iter_step`), whose miss
    /// calls `molt_iter_next_unboxed(iterator, out)`: `(context, iterator,
    /// out, admission) -> done word`.
    pub(super) fn iter_step_helper(&self) -> FunctionValue<'ctx> {
        let cold_fn = self.runtime_import(RuntimeFn::IterNextUnboxed);
        self.site_helper("__molt_iter_step", 3, |b, words| {
            let &[iterator, out] = words else {
                unreachable!("the iterator step helper's parameters")
            };
            generate_iter_step(b, iterator, out, ListLocking::BUILD, |b| {
                b.words
                    .builder
                    .build_execution_call(cold_fn, &[iterator.into(), out.into()], "iter_step_miss")
                    .unwrap()
                    .try_as_basic_value()
                    .unwrap_basic()
                    .into_int_value()
            })
        })
    }

    /// `next(reader)` on a proven tee reader (`molt_codegen_abi::tee_step`),
    /// whose miss calls `molt_next_builtin(reader, default)`: `(context,
    /// reader, default, admission) -> owned item`.
    pub(super) fn tee_next_helper(&self) -> FunctionValue<'ctx> {
        let cold_fn = self.runtime_import(RuntimeFn::NextBuiltin);
        self.site_helper("__molt_tee_next", 3, |b, words| {
            let &[reader, default] = words else {
                unreachable!("the tee step helper's parameters")
            };
            generate_tee_next(b, reader, ListLocking::BUILD, |b| {
                b.words
                    .builder
                    .build_execution_call(
                        cold_fn,
                        &[reader.into(), default.into()],
                        "tee_next_miss",
                    )
                    .unwrap()
                    .try_as_basic_value()
                    .unwrap_basic()
                    .into_int_value()
            })
        })
    }

    /// The read body over the `containers` a site's proof admits, whose miss
    /// calls `cold(sequence, index)`: `(context, sequence, index, admission)
    /// -> owned item`.
    pub(super) fn list_item_get_helper(
        &self,
        containers: ItemContainers,
        cold: RuntimeFn,
    ) -> FunctionValue<'ctx> {
        let cold_fn = self.runtime_import(cold);
        let kinds = match containers {
            ItemContainers::Lists => "lists",
            ItemContainers::Tuple => "tuple",
            ItemContainers::ListsOrTuple => "sequence",
        };
        self.site_helper(
            &format!("__molt_item_get_{kinds}_{}", cold.symbol()),
            3,
            |b, words| {
                let &[sequence, index] = words else {
                    unreachable!("the item read helper's parameters")
                };
                generate_list_item_get(b, sequence, index, containers, ListLocking::BUILD, |b| {
                    b.words
                        .builder
                        .build_execution_call(
                            cold_fn,
                            &[sequence.into(), index.into()],
                            "item_get_miss",
                        )
                        .unwrap()
                        .try_as_basic_value()
                        .unwrap_basic()
                        .into_int_value()
                })
            },
        )
    }

    pub(super) fn list_length_helper(&self) -> FunctionValue<'ctx> {
        let cold = self.runtime_import(RuntimeFn::LenList);
        self.site_helper("__molt_list_length", 2, |b, words| {
            let &[list] = words else {
                unreachable!("the list length helper's parameters")
            };
            generate_list_length(b, list, ListLocking::BUILD, |b| {
                b.words
                    .builder
                    .build_execution_call(cold, &[list.into()], "list_length_miss")
                    .unwrap()
                    .try_as_basic_value()
                    .unwrap_basic()
                    .into_int_value()
            })
        })
    }

    /// The append body whose miss calls `molt_list_append(list, value)`.
    pub(super) fn list_append_helper(&self) -> FunctionValue<'ctx> {
        let cold_fn = self.runtime_import(RuntimeFn::ListAppend);
        self.site_helper("__molt_list_append", 3, |b, words| {
            let &[list, value] = words else {
                unreachable!("the list append helper's parameters")
            };
            let none = b.constant(molt_codegen_abi::QNAN | molt_codegen_abi::TAG_NONE);
            generate_list_append(b, list, value, ListLocking::BUILD, none, |b| {
                b.words
                    .builder
                    .build_execution_call(cold_fn, &[list.into(), value.into()], "list_append_miss")
                    .unwrap()
                    .try_as_basic_value()
                    .unwrap_basic()
                    .into_int_value()
            })
        })
    }

    /// The store body whose miss calls `molt_setitem_method(list, index, value)`.
    pub(super) fn list_item_set_helper(&self) -> FunctionValue<'ctx> {
        let cold_fn = self.runtime_import(RuntimeFn::SetitemMethod);
        self.site_helper("__molt_list_item_set", 4, |b, words| {
            let &[list, index, value] = words else {
                unreachable!("the list store helper's parameters")
            };
            let none = b.constant(molt_codegen_abi::QNAN | molt_codegen_abi::TAG_NONE);
            generate_list_item_set(b, list, index, value, ListLocking::BUILD, none, |b| {
                b.words
                    .builder
                    .build_execution_call(
                        cold_fn,
                        &[list.into(), index.into(), value.into()],
                        "list_set_miss",
                    )
                    .unwrap()
                    .try_as_basic_value()
                    .unwrap_basic()
                    .into_int_value()
            })
        })
    }
}
