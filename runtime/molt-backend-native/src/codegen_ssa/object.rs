//! Objects (design: `docs/design/foundation/codegen_walker.md`, W2,
//! "object"): attribute and item access, written once.
//!
//! A proven field or list item access calls the backend's site helper, the
//! shared `molt_codegen_abi` generator's body placed where the backend
//! chooses; every other access is a borrowed runtime call. An attribute name
//! is a borrowed immortal literal cell.

use molt_codegen_abi::list_item::ItemContainers;
use molt_ir::OpKind;
use molt_ir::literal_cell::LiteralKind;
use molt_ir::runtime_fn_generated::RuntimeFn;

use super::builder::{CodegenBuilder, MachineKind, RichCompareOp, SiteBody};
use super::constants::{fill_literal_cell, literal_cell};
use super::custody::{CallTarget, RuntimeArg};
use super::function::{FunctionCx, ResultCustody};
use super::value_table::HeldCarrier;
use crate::tir::ops::{OpCode, TirOp};
use crate::tir::types::TirType;
use crate::tir::values::ValueId;

/// Run `consume` with the attribute name `name` as a borrowed str word, and
/// return what it produced. The name is a literal cell (call_anatomy.md 4.9):
/// once filled, one load and one branch, with no runtime call and no
/// reference count, since the object is immortal. A failed first fill skips
/// `consume` and yields None with the exception pending, so the enclosing
/// operation's exception check keeps handler and cleanup flow.
pub(crate) fn with_name<B: CodegenBuilder>(
    b: &mut B,
    name: &str,
    consume: impl FnOnce(&mut B, B::Word) -> B::Word,
) -> B::Word {
    let cell = literal_cell(b, LiteralKind::Str, name.as_bytes());
    let cached = b.load_word(cell, 0);
    let cached = b.word_value(cached);
    let empty = b.is_zero(cached);
    let fill = b.create_block("name_fill");
    let ready = b.create_block("name_ready");
    let merge = b.create_block("name_merge");
    let word = b.append_block_param(ready, MachineKind::Word);
    b.set_name(word, "name");
    let result = b.append_block_param(merge, MachineKind::Word);
    b.set_name(result, "name_result");
    b.branch_if(empty, (fill, &[]), (ready, &[cached]));
    b.switch_to_block(fill);
    let filled = fill_literal_cell(b, cell, LiteralKind::Str, name.as_bytes());
    let none = b.constant(molt_codegen_abi::box_none_bits() as u64);
    let failed = b.int_compare(RichCompareOp::Eq, b.expect_word(filled), none);
    let none = b.word_value(none);
    b.branch_if(failed, (merge, &[none]), (ready, &[filled]));
    b.switch_to_block(ready);
    let word = b.expect_word(word);
    let consumed = consume(b, word);
    let consumed = b.word_value(consumed);
    b.jump(merge, &[consumed]);
    b.switch_to_block(merge);
    b.expect_word(result)
}

/// The class statement's program slot a layout op names (HF-220).
pub(crate) fn class_definition_slot<B: CodegenBuilder>(
    b: &mut B,
    op: &TirOp,
    names: &molt_ir::tir::names::TirNameInterner,
) -> B::Word {
    let owner = op
        .routing()
        .class_definition
        .as_ref()
        .expect("admitted class statement symbol")
        .symbol(names);
    b.program_slot(molt_ir::code_slots::ProgramSlotKind::Code, owner)
}

impl<B: CodegenBuilder> FunctionCx<'_, B> {
    /// The exact builtins `container`'s refined TIR type lets an item read
    /// admit, or `None` for a dict, set or str, which keeps its runtime
    /// entry without the tests.
    fn item_read_containers(&self, container: ValueId) -> Option<ItemContainers> {
        match self.func.value_types.get(&container) {
            Some(TirType::Dict(_, _) | TirType::Set(_) | TirType::Str) => None,
            Some(TirType::Tuple(_)) => Some(ItemContainers::Tuple),
            Some(TirType::List(_)) => Some(ItemContainers::Lists),
            _ => Some(ItemContainers::ListsOrTuple),
        }
    }

    /// Whether `container`'s refined TIR type admits a list store.
    fn container_may_be_list(&self, container: ValueId) -> bool {
        !matches!(
            self.func.value_types.get(&container),
            Some(TirType::Dict(_, _) | TirType::Tuple(_) | TirType::Set(_) | TirType::Str)
        )
    }

    fn bind_boxed(&mut self, b: &mut B, id: ValueId, word: B::Word) {
        let value = b.word_value(word);
        self.bind(id, value, HeldCarrier::of(&TirType::DynBox));
    }

    /// Lower an object op: `LoadAttr`, `StoreAttr`, `DelAttr`, `Index`,
    /// `StoreIndex` or `DelIndex`.
    pub(crate) fn object_op(&mut self, b: &mut B, op: &TirOp) {
        match op.opcode {
            OpCode::LoadAttr => self.load_attr(b, op),
            OpCode::ProbeInlineField => self.probe_inline_field(b, op),
            OpCode::StoreAttr => self.store_attr(b, op),
            OpCode::DelAttr => self.del_attr(b, op),
            OpCode::Index => self.index(b, op),
            OpCode::StoreIndex => self.store_index(b, op),
            OpCode::DelIndex => self.del_index(b, op),
            other => unreachable!("{other:?} is not an object op"),
        }
    }

    /// `object()` (`class` None) or a proven `C()` allocation: the shared
    /// lifecycle allocation (`SiteBody::ObjectAlloc`), whose miss is the
    /// runtime constructor.
    pub(crate) fn object_alloc(&mut self, b: &mut B, op: &TirOp, class: Option<ValueId>) {
        let profile = b.profile_enabled();
        let admission = b.refcount_admission();
        // The builtin `object` cannot change, so its plan is a constant.
        let (root, plan, class) = match class {
            // A class whose layout the frontend proved carries its field word
            // count; its plan is then the shared formula's constant.
            Some(class) => (
                false,
                match op.definition_facts().release_plan {
                    Some(words) => {
                        if let [result] = op.results.as_slice() {
                            self.values.set_plain_field_words(*result, words);
                        }
                        molt_codegen_abi::object_lifecycle::PlanSource::Proven(
                            molt_codegen_abi::object_lifecycle::plain_instance_plan(
                                usize::from(words),
                                true,
                            ),
                        )
                    }
                    None => molt_codegen_abi::object_lifecycle::PlanSource::Guarded,
                },
                RuntimeArg::Operand(class),
            ),
            None => {
                let thread = b.thread_record_word();
                let thread = b.word_to_address(thread);
                let class = b.load_word(
                    thread,
                    molt_codegen_abi::ThreadRecordWord::ObjectClass.offset(),
                );
                (
                    true,
                    molt_codegen_abi::object_lifecycle::PlanSource::Proven(
                        molt_codegen_abi::object_lifecycle::ROOT_OBJECT_PLAN,
                    ),
                    RuntimeArg::Word(b.word_value(class)),
                )
            }
        };
        let args = [
            class,
            RuntimeArg::Word(b.word_value(profile)),
            RuntimeArg::Word(b.word_value(admission)),
        ];
        let word = self.operands().call(
            b,
            // The closed-world class model's proven plan replaces the guarded
            // load of a heap class where it holds (design step 7).
            CallTarget::Site(SiteBody::ObjectAlloc { root, plan }),
            &args,
            false,
            "object_new",
            "object_alloc",
        );
        self.bind_owned(b, op, b.word_value(word));
    }

    /// `type(operand)` (`type_of`) or `BUILTIN_TYPE(operand)`: the shared
    /// class reads (`SiteBody::TypeOf`, `SiteBody::BuiltinType`), whose miss
    /// is the runtime entry.
    pub(crate) fn class_of(&mut self, b: &mut B, op: &TirOp, operand: ValueId, type_of: bool) {
        let admission = b.refcount_admission();
        let (site, args, label) = if type_of {
            (
                SiteBody::TypeOf,
                [
                    RuntimeArg::Operand(operand),
                    RuntimeArg::Word(b.word_value(admission)),
                ],
                "type_of",
            )
        } else {
            (
                SiteBody::BuiltinType,
                [
                    RuntimeArg::Operand(operand),
                    RuntimeArg::Word(b.word_value(admission)),
                ],
                "builtin_type",
            )
        };
        let word = self
            .operands()
            .call(b, CallTarget::Site(site), &args, false, label, label);
        self.bind_owned(b, op, b.word_value(word));
    }

    /// The missing sentinel (`missing`): the shared singleton read
    /// (`SiteBody::Missing`), whose miss is `molt_missing`. The singleton is
    /// immortal, so its word binds unowned and no reference moves.
    pub(crate) fn missing_sentinel(&mut self, b: &mut B, op: &TirOp) {
        let admission = b.refcount_admission();
        let word = b.site(SiteBody::Missing, &[b.word_value(admission)]);
        if let Some(&result) = op.results.first() {
            self.bind(result, word, HeldCarrier::Boxed);
        }
    }

    fn probe_inline_field(&mut self, b: &mut B, op: &TirOp) {
        let offset = op
            .field_offset()
            .and_then(|offset| i32::try_from(offset).ok())
            .filter(|&offset| {
                molt_codegen_abi::field_slot::inline_field_word_index(offset).is_some()
            });
        let operands = self.operands();
        let receiver = op.operands[0];
        let word = if let Some(offset) = offset
            && operands.held(receiver) == HeldCarrier::Boxed
        {
            let value = operands.resolve(b, receiver);
            let unused_admission = b.constant(0);
            b.site(
                SiteBody::FieldProbe { offset },
                &[value, b.word_value(unused_admission)],
            )
        } else {
            let none = b.constant(molt_codegen_abi::box_none_bits() as u64);
            b.word_value(none)
        };
        self.bind(op.results[0], word, HeldCarrier::Boxed);
    }

    fn load_attr(&mut self, b: &mut B, op: &TirOp) {
        let origin = op.origin;
        use molt_ir::tir::call_targets::AttributeName;
        let target = op.named_attribute(self.func.names());
        if let Some((runtime, AttributeName::Operand)) = target {
            let callee = CallTarget::Callee(b.runtime_callee(runtime));
            let args = [
                RuntimeArg::Operand(op.operands[0]),
                RuntimeArg::Operand(op.operands[1]),
            ];
            let word = self.operands().call(
                b,
                callee,
                &args,
                false,
                "get_attr_name",
                "get_attr_name_dyn",
            );
            self.bind_owned(b, op, b.word_value(word));
            return;
        }
        if matches!(origin, Some(OpKind::Load | OpKind::GuardedLoad)) && !op.operands.is_empty() {
            let callee = CallTarget::Site(SiteBody::FieldGet {
                offset: field_offset(op),
            });
            let admission = b.refcount_admission();
            let args = [
                RuntimeArg::Operand(op.operands[0]),
                RuntimeArg::Word(b.word_value(admission)),
            ];
            let word = self
                .operands()
                .call(b, callee, &args, false, "field_load", "field_get");
            self.bind_owned(b, op, b.word_value(word));
            return;
        }
        if origin == Some(OpKind::ExceptionFieldGet) {
            // operands = [exception]; `value` is the member's typed id
            // (call_anatomy.md 4.5a, "Builtin layouts").
            let callee = CallTarget::Site(SiteBody::BuiltinFieldGet {
                field: super::bindings::exception_field(op)
                    .expect("a proven exception member carries its typed id"),
            });
            let admission = b.refcount_admission();
            let args = [
                RuntimeArg::Operand(op.operands[0]),
                RuntimeArg::Word(b.word_value(admission)),
            ];
            let word = self.operands().call(
                b,
                callee,
                &args,
                false,
                "exception_field_load",
                "exception_field_get",
            );
            self.bind_owned(b, op, b.word_value(word));
            return;
        }
        if origin == Some(OpKind::GuardedFieldGet) {
            // operands = [obj, expected_version]; the class statement is the
            // op's `class_definition` (HF-220).
            assert_eq!(op.operands.len(), 2, "admitted guarded_field_get operands");
            let name = op.name(self.func.names()).unwrap_or("<unknown>");
            let (name_ptr, name_len) = raw_name(b, name);
            let callee = CallTarget::Callee(b.runtime_callee(RuntimeFn::GuardedFieldGet));
            let offset = b.constant(op.field_offset().unwrap_or(0) as u64);
            let slot = class_definition_slot(b, op, self.func.names());
            let args = [
                RuntimeArg::Operand(op.operands[0]),
                RuntimeArg::Word(b.word_value(slot)),
                RuntimeArg::Operand(op.operands[1]),
                RuntimeArg::Word(b.word_value(offset)),
                RuntimeArg::Word(name_ptr),
                RuntimeArg::Word(b.word_value(name_len)),
            ];
            let word = self.operands().call(
                b,
                callee,
                &args,
                false,
                "guarded_field_get",
                "guarded_field_get",
            );
            self.bind_owned(b, op, b.word_value(word));
            return;
        }
        let (runtime, name, site_kind) = match target {
            Some((entry, AttributeName::Literal(name))) => (entry, name, None),
            Some((entry, AttributeName::Site(kind, name))) => (entry, name, Some(kind)),
            _ => {
                self.fatal(format!("unbound named attribute {op:?}"));
                return;
            }
        };
        let operands = self.operands();
        let mut custody = operands.begin(b, &op.operands[..1], "get_attr");
        let object = operands.operand(b, &mut custody, op.operands[0]);
        let word = if let Some(site_kind) = site_kind {
            let callee = b.runtime_callee(runtime);
            let (name_ptr, name_len) = raw_name_pointer(b, name);
            let site = self.next_inline_cache_site(b, site_kind.as_str());
            let args = [
                b.word_value(object),
                name_ptr,
                b.word_value(name_len),
                b.word_value(site),
            ];
            call_named(b, callee, &args, runtime.symbol())
        } else {
            let callee = b.runtime_callee(runtime);
            with_name(b, name, |b, name| {
                let args = [b.word_value(object), b.word_value(name)];
                call_named(b, callee, &args, runtime.symbol())
            })
        };
        // Runtime getattr entries return one owned result on every
        // successful path, including IC hits; a backend-side retain would
        // leak bound-method receivers.
        let operands = self.operands();
        let word = operands.finish(b, custody, word, "get_attr_result", |_| {});
        self.bind_owned(b, op, b.word_value(word));
    }

    fn store_attr(&mut self, b: &mut B, op: &TirOp) {
        let origin = op.origin;
        // Attribute setters borrow the receiver and value and return the
        // immortal None, so a discarded result needs no release.
        use molt_ir::tir::call_targets::AttributeName;
        let target = op.named_attribute(self.func.names());
        if let Some((runtime, AttributeName::Operand)) = target {
            let callee = CallTarget::Callee(b.runtime_callee(runtime));
            let args = [
                RuntimeArg::Operand(op.operands[0]),
                RuntimeArg::Operand(op.operands[1]),
                RuntimeArg::Operand(op.operands[2]),
            ];
            self.runtime_call(
                b,
                op,
                callee,
                &args,
                ResultCustody::Unowned,
                "set_attr_name",
                "set_attr_name_dyn",
            );
            return;
        }
        if origin == Some(OpKind::Store) && op.operands.len() >= 2 {
            let offset = field_offset(op);
            let suffix = molt_codegen_abi::field_slot::FieldStoreSuffix::from_allocation(
                self.values.plain_field_words(op.operands[0]),
                offset,
            );
            let callee = CallTarget::Site(SiteBody::FieldSet { offset, suffix });
            let admission = b.refcount_admission();
            let args = [
                RuntimeArg::Operand(op.operands[0]),
                RuntimeArg::Operand(op.operands[1]),
                RuntimeArg::Word(b.word_value(admission)),
            ];
            self.runtime_call(
                b,
                op,
                callee,
                &args,
                ResultCustody::Unowned,
                "field_store",
                "field_set",
            );
            return;
        }
        if origin == Some(OpKind::GuardedFieldSet) {
            // operands = [obj, expected_version, value] (HF-220).
            assert_eq!(op.operands.len(), 3, "admitted guarded_field_set operands");
            let name = op.name(self.func.names()).unwrap_or("<unknown>");
            let (name_ptr, name_len) = raw_name(b, name);
            let callee = CallTarget::Callee(b.runtime_callee(RuntimeFn::GuardedFieldSet));
            let offset = b.constant(op.field_offset().unwrap_or(0) as u64);
            let slot = class_definition_slot(b, op, self.func.names());
            let args = [
                RuntimeArg::Operand(op.operands[0]),
                RuntimeArg::Word(b.word_value(slot)),
                RuntimeArg::Operand(op.operands[1]),
                RuntimeArg::Word(b.word_value(offset)),
                RuntimeArg::Operand(op.operands[2]),
                RuntimeArg::Word(name_ptr),
                RuntimeArg::Word(b.word_value(name_len)),
            ];
            self.runtime_call(
                b,
                op,
                callee,
                &args,
                ResultCustody::Unowned,
                "guarded_field_set",
                "guarded_field_set",
            );
            return;
        }
        let (runtime, name, site_kind) = match target {
            Some((entry, AttributeName::Literal(name))) => (entry, name, None),
            Some((entry, AttributeName::Site(kind, name))) => (entry, name, Some(kind)),
            _ => {
                self.fatal(format!("unbound named attribute {op:?}"));
                return;
            }
        };
        let operands = self.operands();
        let mut custody = operands.begin(b, &op.operands[..2], "set_attr");
        let object = operands.operand(b, &mut custody, op.operands[0]);
        let value = operands.operand(b, &mut custody, op.operands[1]);
        let word = if let Some(site_kind) = site_kind {
            // A generic write site carries its id, so a warm site writes the
            // inferred field without building the name string.
            let callee = b.runtime_callee(runtime);
            let (name_ptr, name_len) = raw_name_pointer(b, name);
            let site = self.next_inline_cache_site(b, site_kind.as_str());
            let args = [
                b.word_value(object),
                name_ptr,
                b.word_value(name_len),
                b.word_value(value),
                b.word_value(site),
            ];
            call_named(b, callee, &args, runtime.symbol())
        } else {
            let callee = b.runtime_callee(runtime);
            with_name(b, name, |b, name| {
                let args = [
                    b.word_value(object),
                    b.word_value(name),
                    b.word_value(value),
                ];
                call_named(b, callee, &args, "setattr")
            })
        };
        let operands = self.operands();
        let word = operands.finish(b, custody, word, "set_attr_result", |_| {});
        if let Some(&result) = op.results.first() {
            self.bind_boxed(b, result, word);
        }
    }

    fn del_attr(&mut self, b: &mut B, op: &TirOp) {
        // Attribute deletion borrows the receiver and returns the immortal
        // None.
        use molt_ir::tir::call_targets::AttributeName;
        let target = op.named_attribute(self.func.names());
        if let Some((runtime, AttributeName::Operand)) = target {
            let callee = CallTarget::Callee(b.runtime_callee(runtime));
            let args = [
                RuntimeArg::Operand(op.operands[0]),
                RuntimeArg::Operand(op.operands[1]),
            ];
            self.runtime_call(
                b,
                op,
                callee,
                &args,
                ResultCustody::Unowned,
                "del_attr_name",
                "del_attr_name_dyn",
            );
            return;
        }
        let Some((runtime, AttributeName::Literal(name))) = target else {
            self.fatal(format!("unbound named attribute {op:?}"));
            return;
        };
        let operands = self.operands();
        let mut custody = operands.begin(b, &op.operands[..1], "del_attr");
        let object = operands.operand(b, &mut custody, op.operands[0]);
        let callee = b.runtime_callee(runtime);
        let word = with_name(b, name, |b, name| {
            let args = [b.word_value(object), b.word_value(name)];
            call_named(b, callee, &args, "del_attr_name")
        });
        let operands = self.operands();
        let word = operands.finish(b, custody, word, "del_attr_result", |_| {});
        if let Some(&result) = op.results.first() {
            self.bind_boxed(b, result, word);
        }
    }

    /// Whether an item read of `container` may call a user class's
    /// `__getitem__`: its refined type names no builtin kind. The answer only
    /// chooses code; every receiver keeps its behavior on the generic miss.
    fn item_read_may_call_class(&self, container: ValueId) -> bool {
        matches!(
            self.func.value_types.get(&container),
            None | Some(TirType::DynBox | TirType::Class(_) | TirType::Union(_))
        )
    }

    fn index(&mut self, b: &mut B, op: &TirOp) {
        let runtime = op.item_runtime().expect("item read");
        let containers = self.item_read_containers(op.operands[0]);
        // The generic protocol read of a receiver that may be a user class
        // instance takes the operator site (design 78 section 5.13): its
        // builtin arms are the item read's, and its miss fills the record.
        if runtime == RuntimeFn::GetitemMethod
            && self.item_read_may_call_class(op.operands[0])
            && let (Some(site), Some(containers)) = (op.method_site(), containers)
        {
            self.operator_item_get(b, op, site, containers);
            return;
        }
        self.item_get(b, op, containers, runtime);
    }

    /// `sequence[index]` at operator site `site`: the record's
    /// `__getitem__` call behind the builtin arms. Operands are borrowed.
    fn operator_item_get(
        &mut self,
        b: &mut B,
        op: &TirOp,
        site: molt_ir::tir::op_routing::MethodSiteId,
        containers: ItemContainers,
    ) {
        let Some(record) = self.method_site_record(b, site) else {
            self.fatal(format!("{op:?}: operator site {site} has no record"));
            return;
        };
        let admission = b.refcount_admission();
        let args = [
            RuntimeArg::Operand(op.operands[0]),
            RuntimeArg::Operand(op.operands[1]),
            RuntimeArg::Word(b.word_value(admission)),
        ];
        let callee = CallTarget::Site(SiteBody::OperatorItemGet { containers, record });
        let word = self.operands().call(
            b,
            callee,
            &args,
            false,
            "operator_item_get",
            RuntimeFn::ItemSiteMiss.symbol(),
        );
        self.bind_owned(b, op, b.word_value(word));
    }

    pub(crate) fn item_get(
        &mut self,
        b: &mut B,
        op: &TirOp,
        containers: Option<ItemContainers>,
        runtime: RuntimeFn,
    ) {
        // A container that may be a list or tuple takes the shared read,
        // which inlines an exact list or tuple at an inline int; its miss is
        // the runtime entry (`molt_codegen_abi::list_item`).
        let mut args = vec![
            RuntimeArg::Operand(op.operands[0]),
            RuntimeArg::Operand(op.operands[1]),
        ];
        let callee = if let Some(containers) = containers {
            let admission = b.refcount_admission();
            args.push(RuntimeArg::Word(b.word_value(admission)));
            CallTarget::Site(SiteBody::ItemGet {
                containers,
                cold: runtime,
            })
        } else {
            CallTarget::Callee(b.runtime_callee(runtime))
        };
        let word = self
            .operands()
            .call(b, callee, &args, false, "index", runtime.symbol());
        self.bind_owned(b, op, b.word_value(word));
    }

    /// Item assignment and deletion borrow their operands; the container
    /// retains what it stores, and the runtime returns only None or a
    /// boolean.
    fn store_index(&mut self, b: &mut B, op: &TirOp) {
        // A container that may be a list takes the shared list store; its
        // miss is `molt_setitem_method`.
        let mut args = vec![
            RuntimeArg::Operand(op.operands[0]),
            RuntimeArg::Operand(op.operands[1]),
            RuntimeArg::Operand(op.operands[2]),
        ];
        let callee = if self.container_may_be_list(op.operands[0]) {
            let admission = b.refcount_admission();
            args.push(RuntimeArg::Word(b.word_value(admission)));
            CallTarget::Site(SiteBody::ListItemSet)
        } else {
            CallTarget::Callee(b.runtime_callee(op.item_runtime().expect("item write")))
        };
        self.runtime_call(
            b,
            op,
            callee,
            &args,
            ResultCustody::Unowned,
            "store_index",
            "setitem",
        );
    }

    /// `list.append(value)` on a container that may be a list: the shared
    /// inline append (`generate_list_append`), whose miss is
    /// `molt_list_append`. False, with nothing emitted, for another
    /// container or a malformed op, which keeps the runtime call.
    pub(crate) fn list_append(
        &mut self,
        b: &mut B,
        op: &TirOp,
        result: molt_ir::runtime_fn_generated::RuntimeBoxedReturn,
    ) -> bool {
        let &[list, value] = op.operands.as_slice() else {
            return false;
        };
        if !self.container_may_be_list(list) {
            return false;
        }
        let admission = b.refcount_admission();
        let args = [
            RuntimeArg::Operand(list),
            RuntimeArg::Operand(value),
            RuntimeArg::Word(b.word_value(admission)),
        ];
        self.runtime_call(
            b,
            op,
            CallTarget::Site(SiteBody::ListAppend),
            &args,
            ResultCustody::Boxed(result),
            "list_append",
            "list_append",
        );
        true
    }

    fn del_index(&mut self, b: &mut B, op: &TirOp) {
        let runtime = op.item_runtime().expect("item delete");
        let callee = CallTarget::Callee(b.runtime_callee(runtime));
        let args = [
            RuntimeArg::Operand(op.operands[0]),
            RuntimeArg::Operand(op.operands[1]),
        ];
        self.runtime_call(
            b,
            op,
            callee,
            &args,
            ResultCustody::Unowned,
            "del_index",
            runtime.symbol(),
        );
    }
}

fn field_offset(op: &TirOp) -> i32 {
    i32::try_from(
        op.field_offset()
            .expect("a proven field access carries its offset"),
    )
    .expect("a proven field offset fits an i32")
}

/// `name`'s bytes as a private constant: its address and its length.
pub(crate) fn raw_name_pointer<B: CodegenBuilder>(b: &mut B, name: &str) -> (B::Value, B::Word) {
    let pointer = b.bytes_constant(
        name.as_bytes(),
        "__guard_attr_str_",
        &format!("_{}", name.replace(|c: char| !c.is_alphanumeric(), "_")),
    );
    let len = b.constant(name.len() as u64);
    (pointer, len)
}

/// [`raw_name_pointer`] with the address as a word.
fn raw_name<B: CodegenBuilder>(b: &mut B, name: &str) -> (B::Value, B::Word) {
    let (pointer, len) = raw_name_pointer(b, name);
    let word = b.address_to_word(pointer);
    let word = b.word_value(word);
    b.set_name(word, "guard_attr_ptr");
    (word, len)
}

/// Call `callee` for its word, named `name`.
fn call_named<B: CodegenBuilder>(
    b: &mut B,
    callee: B::Callee,
    args: &[B::Value],
    name: &str,
) -> B::Word {
    let value = b
        .call(callee, args)
        .unwrap_or_else(|| panic!("{name} returns a word"));
    b.set_name(value, name);
    b.expect_word(value)
}

/// The body of the program's one terminal-release helper: the release of an
/// object whose count read 1 (`SiteBody::ReleaseTerminal`). Every release
/// refcount site's slow call reaches it, so a plain instance nothing observes
/// frees without a runtime call; its miss is `molt_dec_ref_obj`.
pub(crate) struct ReleaseTerminalBody;

impl super::builder::HelperBody for ReleaseTerminalBody {
    fn build<H: super::task::TaskPlacement>(&self, h: &mut H, params: &[H::Word]) -> H::Word {
        let &[bits] = params else {
            unreachable!("the terminal-release helper takes one word")
        };
        let admission = h.refcount_admission();
        let args = [h.word_value(bits), h.word_value(admission)];
        let answer = h.site(SiteBody::ReleaseTerminal, &args);
        h.expect_word(answer)
    }
}

/// The body of the program's one operator item miss
/// (`SiteBody::OperatorItemMiss`): every operator item site calls it for a
/// receiver whose header carries a class edge, so the site's loop holds one
/// cold call, as a site-free item read does. Its words are the record's
/// address, the sequence, the header flags and class bits the site's edge
/// test read, and the index.
pub(crate) struct OperatorItemMissBody;

impl super::builder::HelperBody for OperatorItemMissBody {
    fn build<H: super::task::TaskPlacement>(&self, h: &mut H, params: &[H::Word]) -> H::Word {
        let &[record, sequence, header, class, index] = params else {
            unreachable!("the operator item miss takes five words")
        };
        let thread = h.thread_record_word();
        let admission = h.refcount_admission();
        let args = [thread, record, sequence, header, class, index, admission]
            .map(|word| h.word_value(word));
        let answer = h.site(SiteBody::OperatorItemMiss, &args);
        h.expect_word(answer)
    }
}

/// The body of the program's one field-release helper: the terminal release
/// of an instance whose fields may hold references calls it out of line
/// (`object_lifecycle::generate_release_fields`), so the release of an
/// instance without references keeps a lean path. Its words are the dying
/// instance's data address and its field count.
pub(crate) struct ReleaseFieldsBody;

impl super::builder::HelperBody for ReleaseFieldsBody {
    fn build<H: super::task::TaskPlacement>(&self, h: &mut H, params: &[H::Word]) -> H::Word {
        let &[pointer, fields] = params else {
            unreachable!("the field-release helper takes two words")
        };
        let admission = h.refcount_admission();
        let args = [
            h.word_value(pointer),
            h.word_value(fields),
            h.word_value(admission),
        ];
        let answer = h.site(SiteBody::ReleaseFields, &args);
        h.expect_word(answer)
    }
}

#[cfg(test)]
mod tests {
    //! The object family on the interpreting builder and as Cranelift
    //! machine code. The oracle is the runtime model: each entry answers an
    //! object determined by its arguments (a name by its bytes), and a site
    //! body's arm for a receiver that is no object pointer is the one the
    //! shared generator documents (a field read answers None, an item access
    //! takes its miss).

    use std::cell::RefCell;

    use super::super::differential::{Run, both, kernel, machine};
    use super::super::scalar::tests::{Value, literal_word};
    use super::super::value_table::ValueTable;
    use super::*;
    use crate::representation_plan::ProducerCarrierPlan;
    use crate::tir::function::TirFunction;

    /// A receiver no site body treats as an object: an inline int.
    const RECEIVER: u64 = molt_codegen_abi::box_int_bits(5) as u64;
    const KEY: u64 = molt_codegen_abi::box_int_bits(9) as u64;
    const VALUE: u64 = molt_codegen_abi::box_int_bits(11) as u64;

    fn key(words: &[u64]) -> Vec<u8> {
        words.iter().flat_map(|word| word.to_le_bytes()).collect()
    }

    fn name_word(name: &str) -> u64 {
        literal_word(RuntimeFn::StringFromBytes, name.as_bytes())
    }

    /// Lower `op` over boxed operands %0, %1, %2 (the inputs), %0 typed
    /// `container`; the result is %3's word, or None when the op binds none.
    fn object_op(
        op: TirOp,
        container: TirType,
        inputs: &[Value],
        on_machine_only: Option<bool>,
        names: &molt_ir::tir::names::TirNameInterner,
    ) -> Run<()> {
        let lower = kernel!(names: molt_ir::tir::names::TirNameInterner = names.clone(), op: TirOp = op, container: TirType = container; |b, inputs| -> () {
            let mut func = TirFunction::new(
                "objects".into(),
                vec![],
                TirType::None,
                molt_ir::FunctionReturnAbi::Value,
            ).with_name_table(names.clone());
            func.value_types.insert(ValueId(0), container.clone());
            let plan = ProducerCarrierPlan::default();
            let mut values = ValueTable::with_capacity(4);
            for (index, &input) in inputs.iter().enumerate() {
                values.set_value(ValueId(index as u32), input);
                values.set_repr(ValueId(index as u32), HeldCarrier::Boxed);
            }
            let diagnostics = RefCell::new(Vec::new());
            let mut cx = FunctionCx::<B> {
                func: &func,
                plan: &plan,
                values: &mut values,
                diagnostics: &diagnostics,
                runtime: &super::super::differential::every_runtime_entry(),
                linkage: &Default::default(),
                functions: &Default::default(),
                call_sites: &std::cell::Cell::new(0),
            };
            cx.object_op(b, op);
            assert!(diagnostics.borrow().is_empty(), "{:?}", diagnostics.borrow());
            let result = match values.value(ValueId(3)) {
                Some(value) => value,
                None => {
                    let none = b.constant(molt_codegen_abi::box_none_bits() as u64);
                    b.word_value(none)
                }
            };
            ((), vec![result])
        });
        match on_machine_only {
            None => both(&lower, inputs),
            Some(fail_allocation) => machine(&lower, inputs, fail_allocation),
        }
    }

    fn op(opcode: OpCode, origin: Option<OpKind>, operands: u32, result: bool) -> TirOp {
        let mut op = TirOp::new(
            opcode,
            (0..operands).map(ValueId).collect(),
            if result { vec![ValueId(3)] } else { vec![] },
        )
        .with_origin(origin);
        op.set_source_op_index(4);
        op
    }

    fn words(inputs: &[u64]) -> Vec<Value> {
        inputs.iter().copied().map(Value::Word).collect()
    }

    #[test]
    fn a_named_access_borrows_its_immortal_name_cell() {
        for (opcode, entry, operands) in [
            (OpCode::LoadAttr, RuntimeFn::GetAttrName, 1),
            (OpCode::DelAttr, RuntimeFn::DelAttrName, 1),
            (OpCode::StoreAttr, RuntimeFn::SetAttrName, 2),
        ] {
            let mut names = molt_ir::tir::names::TirNameInterner::default();
            let access = op(opcode, None, operands, true).with_name(names.intern("attr"));
            let inputs = words(&[RECEIVER, VALUE][..operands as usize]);
            let run = object_op(
                access.clone(),
                TirType::DynBox,
                &inputs,
                Some(false),
                &names,
            );
            let mut args = vec![RECEIVER, name_word("attr")];
            if operands == 2 {
                args.push(VALUE);
            }
            assert_eq!(
                run.results,
                [Value::Word(literal_word(entry, &key(&args)))],
                "{opcode:?}"
            );
            // The first evaluation fills the name's cell, cold; the name is
            // immortal, so nothing is released after the access.
            assert_eq!(run.runtime_calls, [RuntimeFn::LiteralCellFill, entry]);
            assert!(run.refcounts.is_empty(), "{opcode:?}: {:?}", run.refcounts);
            // A name is a fixed-size literal: building it never fails, even
            // where sized allocations do, so the access runs alike.
            let run = object_op(access, TirType::DynBox, &inputs, Some(true), &names);
            assert_eq!(
                run.results,
                [Value::Word(literal_word(entry, &key(&args)))],
                "{opcode:?}"
            );
            assert_eq!(run.runtime_calls, [RuntimeFn::LiteralCellFill, entry]);
            assert!(run.refcounts.is_empty());
        }
    }

    #[test]
    fn a_cached_or_guarded_access_passes_its_name_bytes_and_site() {
        let site = molt_codegen_abi::stable_ic_site_id("objects", 0, "get_attr_generic_obj");
        let mut names = molt_ir::tir::names::TirNameInterner::default();
        let field = names.intern("field");
        let load = op(OpCode::LoadAttr, Some(OpKind::GetAttrGenericObj), 1, true).with_name(field);
        let run = object_op(load, TirType::DynBox, &words(&[RECEIVER]), None, &names);
        let mut expected = key(&[RECEIVER]);
        expected.extend(b"field");
        expected.extend(key(&[molt_codegen_abi::box_int_bits(site) as u64]));
        assert_eq!(
            run.results,
            [Value::Word(literal_word(
                RuntimeFn::GetAttrObjectIc,
                &expected
            ))]
        );
        let mut guarded = op(OpCode::LoadAttr, Some(OpKind::GuardedFieldGet), 2, true)
            .with_name(field)
            .with_field_offset(24);
        guarded.set_routing(molt_ir::tir::op_routing::OpRouting {
            class_definition: Some(molt_ir::tir::op_routing::ClassDefinition::intern(
                "Point", &mut names,
            )),
            ..Default::default()
        });
        let run = object_op(
            guarded,
            TirType::DynBox,
            &words(&[RECEIVER, KEY]),
            None,
            &names,
        );
        let slot = super::super::scalar::tests::program_slot_word(
            &molt_ir::code_slots::program_slot_symbol(
                molt_ir::code_slots::ProgramSlotKind::Code,
                "Point",
            ),
        );
        let mut expected = key(&[RECEIVER, slot, KEY, 24]);
        expected.extend(b"field");
        assert_eq!(
            run.results,
            [Value::Word(literal_word(
                RuntimeFn::GuardedFieldGet,
                &expected
            ))]
        );
    }

    #[test]
    fn a_site_body_takes_its_documented_arm_for_a_non_object() {
        let field = op(OpCode::LoadAttr, Some(OpKind::Load), 1, true).with_field_offset(16);
        let run = object_op(
            field,
            TirType::DynBox,
            &words(&[RECEIVER]),
            None,
            &Default::default(),
        );
        assert_eq!(
            run.results,
            [Value::Word(molt_codegen_abi::box_none_bits() as u64)],
            "a field read of no object"
        );
        assert!(run.runtime_calls.is_empty());
        for (container, entry) in [
            (TirType::DynBox, RuntimeFn::GetitemMethod),
            (
                TirType::List(Box::new(TirType::DynBox)),
                RuntimeFn::GetitemMethod,
            ),
            (TirType::Str, RuntimeFn::GetitemMethod),
        ] {
            let index = op(OpCode::Index, None, 2, true);
            let run = object_op(
                index,
                container.clone(),
                &words(&[RECEIVER, KEY]),
                None,
                &Default::default(),
            );
            assert_eq!(
                run.results,
                [Value::Word(literal_word(entry, &key(&[RECEIVER, KEY])))],
                "{container:?}"
            );
            assert_eq!(run.runtime_calls, [entry], "{container:?}");
        }
        for container in [
            TirType::DynBox,
            TirType::Dict(Box::new(TirType::DynBox), Box::new(TirType::DynBox)),
        ] {
            let store = op(OpCode::StoreIndex, None, 3, false);
            let run = object_op(
                store,
                container.clone(),
                &words(&[RECEIVER, KEY, VALUE]),
                None,
                &Default::default(),
            );
            assert_eq!(
                run.runtime_calls,
                [RuntimeFn::SetitemMethod],
                "{container:?}"
            );
        }
        let delete = op(OpCode::DelIndex, None, 2, false);
        let run = object_op(
            delete,
            TirType::DynBox,
            &words(&[RECEIVER, KEY]),
            None,
            &Default::default(),
        );
        assert_eq!(run.runtime_calls, [RuntimeFn::DelitemMethod]);
    }
}
