//! The reference interpreter judges the pass: a body and its rewrite must
//! show every call the same objects. "The same" is identity, contents and
//! what the home slots hold, on every path the choices take. A return shows
//! its object as a call does. No operation, edge or return may read a value
//! whose lifetime ended, or a view of a home slot after a write to the slot, a
//! call, which may write it through a frame proxy, or the frame's exit.

use crate::tir::op_kinds_generated::ExceptionEdgeKind;
use std::cell::RefCell;

use super::*;
use crate::tir::function::TirModule;
use crate::tir::op_kinds_generated::SccpConstantSeedRule;
use crate::tir::passes::alias_analysis::build_alias_union_find;
use crate::tir::passes::ownership_lattice_min::expired_binding_view_read;
use crate::tir::passes::value_identity::forwarded_python_value_source;
use crate::tir::semantics::reference::{Effect, ExecutionHost, execute_with};
use crate::tir::semantics::{ConstVal, literal};

const NO_CHOICE_LEFT: &str = "no choice left";

#[derive(Clone, Debug)]
enum Word {
    Constant(ConstVal),
    Object(usize),
}

struct Object {
    instance: bool,
    fields: BTreeMap<i64, Word>,
}

/// A heap of tuples and instances. A call sees its arguments and the home
/// slots, and writes into every instance it can reach.
struct Heap<'a> {
    /// A call may rebind the homes, through a proxy of the frame.
    exposed: bool,
    objects: Vec<Object>,
    homes: BTreeMap<Option<usize>, Word>,
    /// The booleans that take the next choice.
    chosen: &'a HashSet<ValueId>,
    choices: std::vec::IntoIter<bool>,
    /// Each object's number, by first sight.
    seen: HashMap<usize, usize>,
    calls: Vec<String>,
    /// The values whose lifetime ended, and what each plain copy copies.
    ended: RefCell<HashSet<ValueId>>,
    copied: RefCell<HashMap<ValueId, ValueId>>,
    /// The home slot each view reads.
    views: RefCell<HashMap<ValueId, Option<usize>>>,
}

impl Heap<'_> {
    fn owner(&self, value: ValueId) -> ValueId {
        *self.copied.borrow().get(&value).unwrap_or(&value)
    }

    fn read(&self, value: ValueId) -> Result<ValueId, String> {
        let owner = self.owner(value);
        if self.ended.borrow().contains(&owner) {
            return Err(format!("{value:?} is read after its lifetime ended"));
        }
        Ok(owner)
    }

    /// The views of the slots that `which` names end.
    fn end_views(&self, which: impl Fn(Option<usize>) -> bool) {
        let views = self.views.borrow();
        let ending = views.iter().filter(|(_, slot)| which(**slot));
        self.ended
            .borrow_mut()
            .extend(ending.map(|(&view, _)| view));
    }

    /// `value` is bound anew.
    fn bind(&self, value: ValueId) {
        self.ended.borrow_mut().remove(&value);
        self.copied.borrow_mut().remove(&value);
        self.views.borrow_mut().remove(&value);
    }

    fn choose(&mut self) -> Result<bool, String> {
        self.choices.next().ok_or_else(|| NO_CHOICE_LEFT.into())
    }

    fn allocate(&mut self, instance: bool, words: &[Word]) -> Word {
        self.objects.push(Object {
            instance,
            fields: (0..).zip(words.iter().cloned()).collect(),
        });
        Word::Object(self.objects.len() - 1)
    }

    fn show(&mut self, word: &Word) -> String {
        self.show_inside(word, &mut Vec::new())
    }

    /// `around` holds the objects whose fields are being shown: one may hold
    /// itself.
    fn show_inside(&mut self, word: &Word, around: &mut Vec<usize>) -> String {
        match word {
            Word::Constant(value) => format!("{value:?}"),
            Word::Object(at) => {
                let next = self.seen.len();
                let number = *self.seen.entry(*at).or_insert(next);
                if around.contains(at) {
                    return format!("#{number}");
                }
                around.push(*at);
                let fields = self.objects[*at].fields.clone();
                let fields: Vec<String> = fields
                    .iter()
                    .map(|(offset, word)| format!("{offset}: {}", self.show_inside(word, around)))
                    .collect();
                around.pop();
                format!("#{number}({})", fields.join(", "))
            }
        }
    }

    fn write_into(&mut self, word: &Word, value: i64, written: &mut HashSet<usize>) {
        if let Word::Object(at) = word
            && written.insert(*at)
        {
            for held in self.objects[*at].fields.clone().values() {
                self.write_into(held, value, written);
            }
            if self.objects[*at].instance {
                let written = Word::Constant(ConstVal::Int(value));
                self.objects[*at].fields.insert(0, written);
            }
        }
    }

    fn call(&mut self, args: &[Word]) -> Word {
        let homes: Vec<Word> = self.homes.values().cloned().collect();
        let args_seen: Vec<String> = args.iter().map(|word| self.show(word)).collect();
        let homes: Vec<String> = homes.iter().map(|word| self.show(word)).collect();
        self.calls
            .push(format!("{} | {}", args_seen.join(", "), homes.join(", ")));
        let value = 1000 + self.calls.len() as i64;
        for word in args {
            self.write_into(word, value, &mut HashSet::default());
        }
        if self.exposed && value % 2 == 0 {
            let rebound = Word::Constant(ConstVal::Int(value));
            self.homes
                .values_mut()
                .for_each(|word| *word = rebound.clone());
        }
        Word::Constant(ConstVal::Int(value))
    }
}

impl ExecutionHost for Heap<'_> {
    type Word = Word;
    type Exception = ();
    type Witness = ();

    fn begin_step(&self, op: &TirOp, _: &[Word]) -> Result<(), String> {
        for &value in &op.operands {
            let owner = self.read(value)?;
            if op.is_custody_end() {
                self.ended.borrow_mut().insert(owner);
            }
        }
        let source = op.copy_value_source().map(|source| self.owner(source));
        let home = home_of(op);
        if let Some((OpKind::FrameHomeStore | OpKind::FrameHomeClear, slot)) = home {
            self.end_views(|viewed| viewed == slot);
        }
        if op.opcode == OpCode::Call || is_frame_exit(op) {
            self.end_views(|_| true);
        }
        for &result in &op.results {
            self.bind(result);
            if let Some((_, slot)) = home {
                self.views.borrow_mut().insert(result, slot);
            }
            if let Some(source) = source {
                self.copied.borrow_mut().insert(result, source);
            }
        }
        Ok(())
    }

    fn finish_step(&self, _: &TirOp, _: (), _: Option<&Word>, _: bool) -> Result<(), String> {
        Ok(())
    }

    fn transfer(&self, passed: &[ValueId], bound: &[TirValue]) -> Result<(), String> {
        // A parameter that receives a view is one.
        let mut lent = Vec::new();
        for &value in passed {
            let owner = self.read(value)?;
            lent.push(self.views.borrow().get(&owner).copied());
        }
        bound.iter().for_each(|param| self.bind(param.id));
        for (param, slot) in bound.iter().zip(lent) {
            if let Some(slot) = slot {
                self.views.borrow_mut().insert(param.id, slot);
            }
        }
        Ok(())
    }

    fn export_results(&mut self, _: &TirFunction, words: &mut [Word]) -> Result<(), String> {
        let returned: Vec<String> = words.iter().map(|word| self.show(word)).collect();
        self.calls.push(format!("return {}", returned.join(", ")));
        Ok(())
    }

    fn materialize(&mut self, op: &TirOp, rule: SccpConstantSeedRule) -> Result<Word, String> {
        if self.chosen.contains(&op.results[0]) {
            return Ok(Word::Constant(ConstVal::Bool(self.choose()?)));
        }
        literal(op, rule)
            .map(Word::Constant)
            .ok_or_else(|| format!("literal {rule:?}"))
    }

    fn apply(
        &mut self,
        _: &TirFunction,
        op: &TirOp,
        args: &[Word],
    ) -> Result<Effect<Word, ()>, String> {
        if let Some((_, offset)) = op.plain_typed_slot_store() {
            let Word::Object(at) = args[0] else {
                return Err("a store into no object".into());
            };
            self.objects[at].fields.insert(offset, args[1].clone());
            return Ok(Effect::Done);
        }
        if let Some((_, offset)) = op.plain_typed_slot_load() {
            let Word::Object(at) = args[0] else {
                return Err("a load from no object".into());
            };
            let word = self.objects[at].fields.get(&offset);
            return Ok(Effect::One(word.ok_or("a load of a missing word")?.clone()));
        }
        let home = home_of(op);
        if let Some((OpKind::FrameHomeLoad, slot)) = home {
            let word = self.homes.get(&slot).cloned();
            return Ok(Effect::One(word.unwrap_or(Word::Constant(ConstVal::None))));
        }
        if let Some((_, slot)) = home {
            let word = args.first().cloned();
            self.homes
                .insert(slot, word.unwrap_or(Word::Constant(ConstVal::None)));
            return Ok(match op.results[..] {
                [] => Effect::Done,
                _ => Effect::One(args[0].clone()),
            });
        }
        if is_frame_exit(op) {
            return Ok(Effect::Done);
        }
        if op.fresh_container().is_some() {
            return Ok(Effect::One(self.allocate(false, args)));
        }
        if forwarded_python_value_source(op).is_some() {
            return Ok(Effect::One(args[0].clone()));
        }
        Ok(match op.opcode {
            OpCode::ObjectAllocPlanned => Effect::One(self.allocate(true, &[])),
            OpCode::Call => Effect::One(self.call(&args[1..])),
            OpCode::CustodyEnd => Effect::Done,
            OpCode::CheckException if self.choose()? => {
                Effect::Taken(Word::Constant(ConstVal::None))
            }
            OpCode::CheckException => Effect::Done,
            OpCode::Is => Effect::One(Word::Constant(ConstVal::Bool(match (&args[0], &args[1]) {
                (Word::Object(a), Word::Object(b)) => a == b,
                (Word::Constant(a), Word::Constant(b)) => a == b,
                _ => false,
            }))),
            _ => return Err(format!("unmodelled {op:?}")),
        })
    }

    fn predicate(&self, value: &Word) -> Option<bool> {
        match value {
            Word::Constant(ConstVal::Bool(value)) => Some(*value),
            _ => None,
        }
    }

    fn switch_key(&self, _: &Word) -> Option<i64> {
        None
    }
}

/// The kind and the slot of an operation on a home.
fn home_of(op: &TirOp) -> Option<(OpKind, Option<usize>)> {
    let kind = op.origin.filter(|_| op.opcode == OpCode::Copy)?;
    matches!(
        kind,
        OpKind::FrameHomeStore | OpKind::FrameHomeLoad | OpKind::FrameHomeClear
    )
    .then(|| {
        let slot = crate::tir::passes::frame_location_placement::home_slot(op);
        (kind, slot)
    })
}

fn is_frame_exit(op: &TirOp) -> bool {
    op.opcode == OpCode::Copy && op.origin == Some(OpKind::TraceExit)
}

/// What each call and the return of `func` see when its choices go as
/// `choices` says, or why the body cannot run.
fn calls(
    func: &TirFunction,
    chosen: &HashSet<ValueId>,
    choices: u64,
) -> Result<Vec<String>, String> {
    let module = TirModule::with_own_table("m", vec![func.clone()]);
    let mut heap = Heap {
        exposed: func.frame_locals_exposed(),
        objects: Vec::new(),
        homes: BTreeMap::new(),
        chosen,
        choices: (0..CHOICES)
            .map(|at| choices >> at & 1 == 1)
            .collect::<Vec<_>>()
            .into_iter(),
        seen: HashMap::default(),
        calls: Vec::new(),
        ended: RefCell::default(),
        copied: RefCell::default(),
        views: RefCell::default(),
    };
    let entry = molt_ir::FunctionId::from_index(0);
    match execute_with(&module, entry, &mut heap, &[], 1_000_000, |_| {}) {
        Err(error) if !error.contains(NO_CHOICE_LEFT) => Err(error),
        _ => Ok(heap.calls),
    }
}

/// How `after` differs from `before` under some choices. The input runs even
/// when the two are equal: a body the interpreter cannot run proves nothing.
fn difference(before: &TirFunction, after: &TirFunction, body: &Choices) -> Option<String> {
    // Every outcome of a few choices, else a sample.
    let all = 2 * body.count <= 6;
    (0..64).find_map(|run| {
        let choices = if all { run } else { mix(run) };
        let expected = calls(before, &body.chosen, choices)
            .unwrap_or_else(|error| panic!("the input does not run: {error}\n{before:#?}"));
        if after == before {
            return None;
        }
        let shown = calls(after, &body.chosen, choices);
        (shown.as_ref() != Ok(&expected))
            .then(|| format!("choices {choices:b}\n left: {shown:?}\nright: {expected:?}"))
    })
}

/// Where a body takes a choice: the booleans, and one at each check.
#[derive(Clone, Default)]
struct Choices {
    chosen: HashSet<ValueId>,
    count: usize,
}

const CHOICES: usize = 12;

/// splitmix64's `at`th number.
fn mix(at: u64) -> u64 {
    let mut mixed = at.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    mixed ^ (mixed >> 31)
}

/// Writes a body one operation at a time.
struct Writer {
    func: TirFunction,
    /// The open block.
    at: BlockId,
    args: Vec<TirValue>,
    ops: Vec<TirOp>,
    choices: Choices,
    class: ValueId,
    callable: ValueId,
}

impl Writer {
    fn new() -> Self {
        let mut func = TirFunction::new(
            "f".into(),
            vec![],
            TirType::DynBox,
            molt_ir::FunctionReturnAbi::Value,
        );
        func.execution_context = ExecutionContextPolicy::Local;
        let at = func.entry_block;
        let mut writer = Self {
            func,
            at,
            args: Vec::new(),
            ops: Vec::new(),
            choices: Choices::default(),
            class: ValueId(0),
            callable: ValueId(0),
        };
        writer.class = writer.none();
        writer.callable = writer.none();
        writer
    }

    fn value(&mut self, ty: TirType) -> ValueId {
        let value = self.func.fresh_value();
        self.func.value_types.insert(value, ty);
        value
    }

    fn none(&mut self) -> ValueId {
        let value = self.value(TirType::DynBox);
        self.ops.push(op(OpCode::ConstNone, vec![], vec![value]));
        value
    }

    fn item(&mut self, number: i64) -> ValueId {
        let value = self.value(TirType::I64);
        self.ops.push(const_int(number, value));
        value
    }

    fn choice(&mut self) -> ValueId {
        let value = self.value(TirType::Bool);
        self.ops.push(TirOp::const_bool(true, value));
        self.choices.chosen.insert(value);
        self.choices.count += 1;
        value
    }

    fn container(&mut self, kind: OpKind, items: Vec<ValueId>) -> ValueId {
        let value = self.value(TirType::DynBox);
        let mut container = copy(kind, items, vec![value]);
        container.mark_proof(ProofKind::ReleaseUnobservable);
        self.ops.push(container);
        value
    }

    fn tuple(&mut self, items: Vec<ValueId>) -> ValueId {
        self.container(OpKind::TupleNew, items)
    }

    /// Another name of `value`, with a reference of its own.
    fn alias(&mut self, value: ValueId) -> ValueId {
        let result = self.value(TirType::DynBox);
        let alias = crate::tir::passes::ownership_lattice_min::owned_alias(value, result, None);
        self.ops.push(alias);
        result
    }

    fn is(&mut self, left: ValueId, right: ValueId) -> ValueId {
        let result = self.value(TirType::Bool);
        self.ops
            .push(op(OpCode::Is, vec![left, right], vec![result]));
        result
    }

    fn home(&mut self, kind: OpKind, slot: i64, results: Vec<ValueId>) {
        let mut home = copy(kind, vec![], results);
        home.payload = molt_ir::tir::ops::OpPayload::FrameHome(slot);
        self.ops.push(home);
    }

    /// An instance whose fields are not stored yet.
    fn allocation(&mut self, class: ValueId) -> ValueId {
        let value = self.value(TirType::DynBox);
        let allocation = quiet_allocation(self.func.names_mut(), class, value);
        self.ops.push(allocation);
        value
    }

    /// An instance of two fields.
    fn instance(&mut self, class: ValueId, items: [ValueId; 2]) -> ValueId {
        let value = self.allocation(class);
        for (item, offset) in items.into_iter().zip([0, 8]) {
            self.ops.push(field_store(value, item, offset));
        }
        value
    }

    fn store(&mut self, object: ValueId, item: ValueId) {
        self.ops.push(field_store(object, item, 0));
    }

    /// Store into a home slot, and return the view that the slot lends.
    fn home_view(&mut self, item: ValueId, slot: i64) -> ValueId {
        let view = self.value(TirType::DynBox);
        let mut store = home_store(item, slot);
        store.results.push(view);
        self.ops.push(store);
        view
    }

    /// A block that no path reaches, which `write` writes.
    fn unreached(&mut self, write: impl FnOnce(&mut Self)) {
        let [unreached, onward] = [self.func.fresh_block(), self.func.fresh_block()];
        self.go(onward, vec![], unreached);
        write(self);
        let none = self.none();
        self.leave(none, onward);
    }

    fn end_lifetime(&mut self, value: ValueId) {
        self.ops.push(op(OpCode::CustodyEnd, vec![value], vec![]));
    }

    fn load(&mut self, object: ValueId, offset: i64) -> ValueId {
        let value = self.value(TirType::DynBox);
        let mut load = op(OpCode::LoadAttr, vec![object], vec![value]);
        load.origin = Some(OpKind::Load);
        load.payload = molt_ir::tir::ops::OpPayload::FieldOffset(offset);
        self.ops.push(load);
        value
    }

    /// A call the pass knows nothing of: the first operand is the callable.
    fn call(&mut self, args: Vec<ValueId>) -> ValueId {
        let value = self.value(TirType::DynBox);
        let operands = std::iter::once(self.callable).chain(args).collect();
        let mut call = op(OpCode::Call, operands, vec![value]);
        call.origin = Some(OpKind::CallFunc);
        self.ops.push(call);
        value
    }

    /// End the open block and open `next`.
    fn end(&mut self, terminator: Terminator, next: BlockId) {
        self.func.insert_block(TirBlock {
            id: self.at,
            args: std::mem::take(&mut self.args),
            ops: std::mem::take(&mut self.ops),
            terminator,
        });
        self.at = next;
    }

    /// Give the open block a parameter.
    fn parameter(&mut self) -> ValueId {
        let id = self.value(TirType::DynBox);
        self.args.push(TirValue {
            id,
            ty: TirType::DynBox,
        });
        id
    }

    /// Branch on a choice and open the first arm; returns the second.
    fn branch(&mut self) -> BlockId {
        let cond = self.choice();
        let [first, second] = [self.func.fresh_block(), self.func.fresh_block()];
        let terminator = Terminator::CondBranch {
            cond,
            then_block: first,
            then_args: vec![],
            else_block: second,
            else_args: vec![],
        };
        self.end(terminator, first);
        second
    }

    /// Return on one side of a choice and go on with the other.
    fn leave_early(&mut self) {
        let onward = self.branch();
        let none = self.none();
        self.leave(none, onward);
    }

    /// The frame's exit, then the return.
    fn leave(&mut self, value: ValueId, next: BlockId) {
        self.ops.push(copy(OpKind::TraceExit, vec![], vec![]));
        self.end(
            Terminator::Return {
                values: vec![value],
            },
            next,
        );
    }

    /// A check that may leave for a handler of its own, which `handle` writes
    /// from the values that the check passes.
    fn check(&mut self, passed: Vec<ValueId>, handle: impl FnOnce(&mut Self, Vec<ValueId>)) {
        let handler = self.handler();
        let count = passed.len();
        self.check_for(handler, passed);
        self.handle(handler, count, handle);
    }

    fn handler(&mut self) -> BlockId {
        self.func.has_exception_handling = true;
        let handler = self.func.fresh_block();
        let label = 100 + i64::from(handler.0);
        self.func.label_id_map.insert(handler.0, label);
        handler
    }

    fn check_for(&mut self, handler: BlockId, passed: Vec<ValueId>) {
        self.choices.count += 1;
        let check = op(OpCode::CheckException, passed, vec![])
            .with_exception_label(self.func.label_id_map[&handler.0])
            .with_exception_edge_kind(ExceptionEdgeKind::Origin);
        self.ops.push(check);
    }

    /// Write `handler`, which receives `count` values.
    fn handle(
        &mut self,
        handler: BlockId,
        count: usize,
        handle: impl FnOnce(&mut Self, Vec<ValueId>),
    ) {
        let open = (
            std::mem::replace(&mut self.at, handler),
            std::mem::take(&mut self.args),
            std::mem::take(&mut self.ops),
        );
        let received = (0..count).map(|_| self.parameter()).collect();
        handle(self, received);
        let none = self.none();
        self.leave(none, open.0);
        (_, self.args, self.ops) = open;
    }

    fn go(&mut self, target: BlockId, args: Vec<ValueId>, next: BlockId) {
        self.end(Terminator::Branch { target, args }, next);
    }

    fn finish(mut self) -> (TirFunction, Choices) {
        let unused = self.func.fresh_block();
        let none = self.none();
        self.leave(none, unused);
        (self.func, self.choices)
    }

    /// Run the pass and compare what every call sees; whether it rewrote,
    /// and the allocations it left with their reasons. No view is read after
    /// drop insertion says it ended, and an object that stays on the heap
    /// pays for no owner that the pass made.
    fn judge(self, title: &str) -> (bool, Vec<(ValueId, EscapeRefusal)>) {
        let (before, choices) = self.finish();
        let mut after = before.clone();
        let (_, declined) = run_recording(&mut after);
        if let Some(difference) = difference(&before, &after, &choices) {
            panic!("{title}, {difference}\n{before:#?}\n{after:#?}");
        }
        let declined = declined.into_iter().map(|DeclinedSite { site, refusal }| {
            let object = after.block(site.0).ops[site.1].results[0];
            (object, refusal)
        });
        let declined: Vec<(ValueId, EscapeRefusal)> = declined.collect();
        let late = expired_binding_view_read(&after, &build_alias_union_find(&after));
        assert!(
            late.is_none(),
            "{title}, a late view\n{before:#?}\n{after:#?}"
        );
        let results = |func: &TirFunction, of: fn(&TirOp) -> bool| -> HashSet<ValueId> {
            let ops = func.blocks().flat_map(|block| &block.ops);
            ops.filter(|op| of(op))
                .flat_map(|op| op.results.clone())
                .collect()
        };
        let known = results(&before, |_| true);
        let mut owners = results(&after, |op| forwarded_python_value_source(op).is_some());
        owners.retain(|owner| !known.contains(owner));
        for op in after.blocks().flat_map(|block| &block.ops) {
            let object = match op.plain_typed_slot_store() {
                Some((object, _)) => object,
                None if op.fresh_container().is_some() => op.results[0],
                None => continue,
            };
            let kept = declined.iter().any(|(declined, _)| *declined == object);
            assert!(
                !(kept && op.operands.iter().any(|value| owners.contains(value))),
                "{title}, {object:?} stays and pays for an owner\n{before:#?}\n{after:#?}"
            );
        }
        (after != before, declined)
    }
}

/// The judge refuses a rewrite that builds the object twice, and one that
/// reads a value after its lifetime ended: in an operation, on an edge, in a
/// return, or through a view of a slot written since.
#[test]
fn the_judge_refuses_a_wrong_rewrite() {
    #[derive(Clone, Copy, PartialEq)]
    enum Fault {
        None,
        Twice,
        LateOperand,
        LateEdge,
        LateReturn,
        LateView,
        LateViewParameter,
        ViewAcrossCall,
        ViewAfterExit,
    }
    let body = |fault: Fault| {
        let mut writer = Writer::new();
        let item = writer.item(7);
        let mut read = item;
        match fault {
            Fault::LateView | Fault::ViewAcrossCall | Fault::ViewAfterExit => {
                read = writer.home_view(item, 1);
            }
            Fault::LateViewParameter => {
                let view = writer.home_view(item, 1);
                let next = writer.func.fresh_block();
                writer.go(next, vec![view], next);
                read = writer.parameter();
            }
            _ => {}
        }
        match fault {
            Fault::LateView | Fault::LateViewParameter => {
                writer.ops.push(home_store(item, 1));
            }
            Fault::ViewAcrossCall => {
                writer.call(vec![]);
            }
            Fault::ViewAfterExit => {
                writer.ops.push(copy(OpKind::TraceExit, vec![], vec![]));
            }
            _ => {}
        }
        if fault == Fault::LateOperand {
            writer.end_lifetime(item);
        }
        let first = writer.tuple(vec![read]);
        let second = match fault {
            Fault::Twice => writer.tuple(vec![item]),
            _ => first,
        };
        writer.call(vec![first]);
        writer.call(vec![second]);
        let last = writer.func.fresh_block();
        if fault == Fault::LateEdge {
            writer.end_lifetime(item);
        }
        writer.go(last, vec![item], last);
        let param = writer.parameter();
        if fault == Fault::LateReturn {
            writer.end_lifetime(param);
        }
        let unused = writer.func.fresh_block();
        writer.leave(param, unused);
        writer.finish()
    };
    let (right, choices) = body(Fault::None);
    assert_eq!(difference(&right, &right, &choices), None);
    for fault in [
        Fault::Twice,
        Fault::LateOperand,
        Fault::LateEdge,
        Fault::LateReturn,
        Fault::LateView,
        Fault::LateViewParameter,
        Fault::ViewAcrossCall,
        Fault::ViewAfterExit,
    ] {
        let (wrong, _) = body(fault);
        let error = calls(&wrong, &choices.chosen, 0).err();
        assert_eq!(
            error.is_some_and(|error| error.contains("read after its lifetime ended")),
            fault != Fault::Twice
        );
        assert!(difference(&right, &wrong, &choices).is_some());
        // Drop insertion's check sees the same late reads, apart from a call,
        // which it does not take for a write.
        let late = expired_binding_view_read(&wrong, &build_alias_union_find(&wrong));
        let seen = [
            Fault::LateView,
            Fault::LateViewParameter,
            Fault::ViewAfterExit,
        ];
        assert_eq!(late.is_some(), seen.contains(&fault));
    }
}

/// `x = object if c else None` after a path that builds nothing; returns
/// `x`.
fn merge_with_none(writer: &mut Writer, object: ValueId) -> ValueId {
    writer.leave_early();
    let other = writer.branch();
    let join = writer.func.fresh_block();
    writer.go(join, vec![object], other);
    let none = writer.none();
    writer.go(join, vec![none], join);
    writer.parameter()
}

/// `f(t); g(x); h(t)`: the first call builds `t` on every path, so the pass
/// keeps the object virtual before it and reads the built one after.
#[test]
fn a_built_object_is_read_under_its_own_name() {
    let mut writer = Writer::new();
    let item = writer.item(7);
    let object = writer.tuple(vec![item]);
    writer.leave_early();
    writer.call(vec![object]);
    let name = merge_with_none(&mut writer, object);
    writer.call(vec![name]);
    writer.call(vec![object]);
    assert!(writer.judge("a built object").0);
}

/// `b` ends its lifetime once the tuple holds it: the tuple still does.
#[test]
fn an_object_built_late_holds_a_value_whose_lifetime_ended() {
    let mut writer = Writer::new();
    let item = writer.item(7);
    let object = writer.tuple(vec![item]);
    writer.end_lifetime(item);
    writer.leave_early();
    writer.call(vec![object]);
    assert!(writer.judge("a field whose lifetime ended").0);
}

/// A name a generated statement can use.
#[derive(Clone, Copy)]
struct Name {
    value: ValueId,
    /// Always an instance, so its field can be read and written.
    instance: bool,
}

/// A loop around a statement: where `continue` and `break` go, and whether
/// the header's parameter is always an instance.
#[derive(Clone, Copy)]
struct Loop {
    header: BlockId,
    after: BlockId,
    instance: bool,
}

struct Generator {
    writer: Writer,
    state: u64,
    loops: Vec<Loop>,
}

impl Generator {
    fn new(seed: u64) -> Self {
        let mut writer = Writer::new();
        writer.func.set_frame_locals_exposed(seed.is_multiple_of(3));
        Self {
            writer,
            state: seed << 32,
            loops: Vec::new(),
        }
    }

    fn pick(&mut self, below: usize) -> usize {
        self.state = self.state.wrapping_add(1);
        (mix(self.state) % below as u64) as usize
    }

    fn number(&mut self) -> ValueId {
        let number = self.pick(100) as i64;
        self.writer.item(number)
    }

    /// A view of an object that a slot alone holds: a number needs no owner.
    fn view(&mut self) -> ValueId {
        let item = self.writer.call(vec![]);
        let slot = 1 + self.pick(2) as i64;
        self.writer.home_view(item, slot)
    }

    /// What a store puts into a field: a number, or at times a view.
    fn stored(&mut self) -> ValueId {
        if self.pick(3) == 0 {
            self.view()
        } else {
            self.number()
        }
    }

    fn name(&mut self, names: &[Name]) -> Option<Name> {
        (!names.is_empty()).then(|| names[self.pick(names.len())])
    }

    fn instance(&mut self, names: &[Name]) -> Option<Name> {
        let instances: Vec<Name> = names.iter().copied().filter(|name| name.instance).collect();
        self.name(&instances)
    }

    /// A name, or `None` at times, as an edge passes it.
    fn passed(&mut self, names: &[Name]) -> Name {
        match self.name(names) {
            Some(name) if self.pick(4) != 0 => name,
            _ => Name {
                value: self.writer.none(),
                instance: false,
            },
        }
    }

    /// What an edge to a loop's header passes.
    fn passed_to_header(&mut self, names: &[Name], instance: bool) -> Name {
        if instance {
            self.instance(names).expect("the parameter is one")
        } else {
            self.passed(names)
        }
    }

    /// The items of a new object end their lifetime at times.
    fn maybe_end(&mut self, item: ValueId) {
        if self.pick(3) == 0 {
            self.writer.end_lifetime(item);
        }
    }

    fn statements(&mut self, depth: usize, names: &mut Vec<Name>) {
        for _ in 0..2 + self.pick(4) {
            self.statement(depth, names);
        }
    }

    fn statement(&mut self, depth: usize, names: &mut Vec<Name>) {
        match self.pick(if depth == 0 { 20 } else { 25 }) {
            0 | 1 => {
                let value = match self.name(names) {
                    Some(name) if self.pick(3) == 0 => self.writer.tuple(vec![name.value]),
                    _ => {
                        let item = self.number();
                        let value = self.writer.tuple(vec![item]);
                        self.maybe_end(item);
                        value
                    }
                };
                let instance = false;
                names.push(Name { value, instance });
            }
            2 => {
                let item = self.number();
                let mut held = match self.name(names) {
                    Some(name) if self.pick(3) == 0 => name.value,
                    _ => self.number(),
                };
                // A class of its own, which may end, or one that is a view.
                let (mut class, mut owned) = (self.writer.class, None);
                match self.pick(5) {
                    0 => held = self.view(),
                    1 => class = self.view(),
                    2 => {
                        class = self.writer.none();
                        owned = Some(class);
                    }
                    _ => {}
                }
                let value = self.writer.instance(class, [item, held]);
                self.maybe_end(item);
                if let Some(class) = owned {
                    self.maybe_end(class);
                }
                let instance = true;
                names.push(Name { value, instance });
            }
            3 | 4 => {
                let args: Vec<ValueId> = (0..1 + self.pick(2))
                    .filter_map(|_| self.name(names))
                    .map(|name| name.value)
                    .collect();
                self.writer.call(args);
            }
            5 => {
                if let Some(name) = self.instance(names) {
                    let offset = 8 * self.pick(2) as i64;
                    let read = self.writer.load(name.value, offset);
                    self.writer.call(vec![read]);
                }
            }
            6 => {
                if let Some(name) = self.instance(names) {
                    let item = self.stored();
                    self.writer.store(name.value, item);
                    // Read at once through a name that may be another of its.
                    if let Some(other) = self.instance(names).filter(|_| self.pick(2) == 0) {
                        let read = self.writer.load(other.value, 0);
                        self.writer.call(vec![read]);
                    }
                }
            }
            7 => {
                if let Some(name) = self.name(names) {
                    let slot = 1 + self.pick(2) as i64;
                    self.writer.ops.push(home_store(name.value, slot));
                    // Written again after a call that may have rebound it.
                    if self.pick(3) == 0 {
                        self.writer.call(vec![]);
                        self.writer.ops.push(home_store(name.value, slot));
                        self.writer.call(vec![]);
                    }
                }
            }
            8 => {
                let onward = self.writer.branch();
                let value = self.passed(names).value;
                self.writer.leave(value, onward);
            }
            9 => {
                let passed: Vec<ValueId> = (0..self.pick(2))
                    .filter_map(|_| self.name(names))
                    .map(|name| name.value)
                    .collect();
                let known = self.name(names);
                self.writer.check(passed, |writer, mut seen| {
                    seen.extend(known.map(|name| name.value));
                    writer.call(seen);
                });
            }
            10 => {
                let Some(&around) = self.loops.last() else {
                    return;
                };
                let onward = self.writer.branch();
                if self.pick(2) == 0 {
                    self.writer.go(around.after, vec![], onward);
                } else {
                    let next = self.passed_to_header(names, around.instance);
                    self.writer.go(around.header, vec![next.value], onward);
                }
            }
            11 => {
                let mut view = self.view();
                if self.pick(2) == 0 {
                    let next = self.writer.func.fresh_block();
                    self.writer.go(next, vec![view], next);
                    view = self.writer.parameter();
                }
                let value = self.writer.tuple(vec![view]);
                let instance = false;
                names.push(Name { value, instance });
            }
            12 => {
                // The object has no use, or one on its own line or on another:
                // the pass has nothing to defer only on its own.
                let known = self.name(names).filter(|_| self.pick(4) == 0);
                let use_ = self.pick(3);
                self.writer.unreached(|writer| {
                    let item = writer.item(7);
                    let object = writer.tuple(vec![item]);
                    if use_ == 0 {
                        return;
                    }
                    if use_ == 1 {
                        writer.leave_early();
                    }
                    let args = std::iter::once(object).chain(known.map(|name| name.value));
                    writer.call(args.collect());
                });
            }
            13 => {
                if let (Some(into), Some(held)) = (self.instance(names), self.name(names)) {
                    self.writer.store(into.value, held.value);
                }
            }
            14 => {
                if let (Some(left), Some(right)) = (self.name(names), self.name(names)) {
                    let same = self.writer.is(left.value, right.value);
                    self.writer.call(vec![same]);
                }
            }
            15 => {
                if let Some(name) = self.name(names) {
                    let value = if self.pick(2) == 0 {
                        self.writer.alias(name.value)
                    } else {
                        // An edge gives the object a second name.
                        let next = self.writer.func.fresh_block();
                        self.writer.go(next, vec![name.value], next);
                        self.writer.parameter()
                    };
                    names.push(Name { value, ..name });
                }
            }
            16 => {
                // Two checks with one handler, and a change between them.
                let Some(known) = self.name(names) else {
                    return;
                };
                let target = self.instance(names).filter(|_| self.pick(2) == 0);
                let item = self.stored();
                if let Some(name) = target.filter(|_| self.pick(2) == 0) {
                    self.writer.store(name.value, item);
                }
                let handler = self.writer.handler();
                self.writer.check_for(handler, vec![]);
                match target {
                    Some(name) => self.writer.store(name.value, item),
                    None => _ = self.writer.call(vec![known.value]),
                }
                self.writer.check_for(handler, vec![]);
                self.writer
                    .handle(handler, 0, |writer, _| _ = writer.call(vec![known.value]));
            }
            17 => {
                let slot = 1 + self.pick(2) as i64;
                let view = self.writer.value(TirType::DynBox);
                self.writer.home(OpKind::FrameHomeLoad, slot, vec![view]);
                if self.pick(2) == 0 {
                    self.writer.call(vec![view]);
                } else {
                    let value = self.writer.tuple(vec![view]);
                    let instance = false;
                    names.push(Name { value, instance });
                }
            }
            18 => {
                let slot = 1 + self.pick(2) as i64;
                self.writer.home(OpKind::FrameHomeClear, slot, vec![]);
            }
            19 => {
                let [key, item] = [self.number(), self.number()];
                let value = self.writer.container(OpKind::DictNew, vec![key, item]);
                let instance = false;
                names.push(Name { value, instance });
            }
            20..=22 => {
                let other = self.writer.branch();
                let join = self.writer.func.fresh_block();
                let count = 1 + self.pick(2);
                let mut arm = names.clone();
                self.statements(depth - 1, &mut arm);
                let first: Vec<Name> = (0..count).map(|_| self.passed(&arm)).collect();
                let values = first.iter().map(|name| name.value).collect();
                self.writer.go(join, values, other);
                let mut arm = names.clone();
                self.statements(depth - 1, &mut arm);
                let second: Vec<Name> = (0..count).map(|_| self.passed(&arm)).collect();
                let values = second.iter().map(|name| name.value).collect();
                self.writer.go(join, values, join);
                for (first, second) in first.iter().zip(&second) {
                    let value = self.writer.parameter();
                    let instance = first.instance && second.instance;
                    names.push(Name { value, instance });
                }
            }
            _ => {
                let header = self.writer.func.fresh_block();
                let first = self.passed(names);
                self.writer.go(header, vec![first.value], header);
                let value = self.writer.parameter();
                let name = Name {
                    value,
                    instance: first.instance,
                };
                names.push(name);
                let after = self.writer.branch();
                let mut body = names.clone();
                self.loops.push(Loop {
                    header,
                    after,
                    instance: name.instance,
                });
                self.statements(depth - 1, &mut body);
                self.loops.pop();
                let next = self.passed_to_header(&body, name.instance);
                self.writer.go(header, vec![next.value], after);
            }
        }
    }
}

/// Bodies of tuples, dicts, instances, aliases, merges, loops, stores of
/// numbers and objects, home writes, loads, clears and views, checks with
/// their own and with shared handlers, returns, identity tests, ended
/// lifetimes and blocks that no path reaches.
#[test]
fn generated_bodies_show_every_call_the_same_objects() {
    let mut rewritten = 0;
    for seed in 0..300 {
        let mut generator = Generator::new(seed);
        let mut names = Vec::new();
        for _ in 0..3 {
            generator.statements(2, &mut names);
        }
        rewritten += usize::from(generator.writer.judge(&format!("seed {seed}")).0);
    }
    assert!(rewritten > 30, "the pass rewrote {rewritten} bodies");
}

/// Each body has one object with a refusal known from how it is made: one
/// path stores some of its fields, another does not, and a call reads it
/// after the paths meet. The reason names the first of those fields. The
/// statements around it are of any kind.
#[test]
fn a_generated_refusal_names_the_field_that_one_path_did_not_store() {
    for seed in 0..40 {
        let mut generator = Generator::new(1000 + seed);
        let mut names = Vec::new();
        generator.statements(1, &mut names);
        let mut once: Vec<i64> = vec![0, 8];
        match generator.pick(3) {
            0 => once.retain(|&offset| offset == 0),
            1 => once.retain(|&offset| offset == 8),
            _ => {}
        }
        let item = generator.number();
        let object = generator.writer.allocation(generator.writer.class);
        for offset in [0, 8] {
            if !once.contains(&offset) {
                generator.writer.ops.push(field_store(object, item, offset));
            }
        }
        generator.statements(1, &mut names);
        let other = generator.writer.branch();
        for &offset in &once {
            generator.writer.ops.push(field_store(object, item, offset));
        }
        let join = generator.writer.func.fresh_block();
        generator.writer.go(join, vec![], other);
        generator.writer.go(join, vec![], join);
        generator.statements(1, &mut names);
        generator.writer.call(vec![object]);
        let (_, declined) = generator.writer.judge(&format!("refusal {seed}"));
        let reason = declined.iter().find(|(declined, _)| *declined == object);
        let field = once[0];
        assert_eq!(
            reason.map(|(_, refusal)| *refusal),
            Some(EscapeRefusal::PathsDisagree { field }),
            "refusal {seed}"
        );
    }
}

/// Both arms store one view into the object, and a path after them has no use
/// of it: the pass removes the object, and each arm pays for one owner.
#[test]
fn a_generated_object_leaves_the_heap_when_two_arms_store_one_view() {
    for seed in 0..40 {
        let mut generator = Generator::new(2000 + seed);
        generator.statements(0, &mut Vec::new());
        let writer = &mut generator.writer;
        let object = writer.allocation(writer.class);
        let view = generator.view();
        let writer = &mut generator.writer;
        let other = writer.branch();
        let join = writer.func.fresh_block();
        for next in [other, join] {
            writer.store(object, view);
            writer.go(join, vec![], next);
        }
        writer.leave_early();
        writer.call(vec![object]);
        let (_, declined) = generator.writer.judge(&format!("arms {seed}"));
        let kept = declined.iter().find(|(declined, _)| *declined == object);
        assert_eq!(kept, None, "arms {seed}");
    }
}
