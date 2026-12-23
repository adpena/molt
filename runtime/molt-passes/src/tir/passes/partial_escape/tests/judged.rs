//! The reference interpreter judges the pass: a body and its rewrite must
//! show every call the same objects. "The same" is identity, contents and
//! what the home slots hold, on every path the choices take.

use super::*;
use crate::tir::function::TirModule;
use crate::tir::op_kinds_generated::SccpConstantSeedRule;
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
    objects: Vec<Object>,
    homes: BTreeMap<Option<usize>, Word>,
    /// The booleans that take the next choice.
    chosen: &'a HashSet<ValueId>,
    choices: std::vec::IntoIter<bool>,
    /// Each object's number, by first sight.
    seen: HashMap<usize, usize>,
    calls: Vec<String>,
}

impl Heap<'_> {
    fn allocate(&mut self, instance: bool, words: &[Word]) -> Word {
        self.objects.push(Object {
            instance,
            fields: (0..).zip(words.iter().cloned()).collect(),
        });
        Word::Object(self.objects.len() - 1)
    }

    fn show(&mut self, word: &Word) -> String {
        match word {
            Word::Constant(value) => format!("{value:?}"),
            Word::Object(at) => {
                let next = self.seen.len();
                let number = *self.seen.entry(*at).or_insert(next);
                let fields = self.objects[*at].fields.clone();
                let fields: Vec<String> = fields.values().map(|word| self.show(word)).collect();
                format!("#{number}({})", fields.join(", "))
            }
        }
    }

    fn write_into(&mut self, word: &Word, value: i64) {
        if let Word::Object(at) = word {
            for held in self.objects[*at].fields.clone().values() {
                self.write_into(held, value);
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
            self.write_into(word, value);
        }
        Word::Constant(ConstVal::Int(value))
    }
}

impl ExecutionHost for Heap<'_> {
    type Word = Word;
    type Exception = ();
    type Witness = ();

    fn begin_step(&self, _: &TirOp, _: &[Word]) -> Result<(), String> {
        Ok(())
    }

    fn finish_step(&self, _: &TirOp, _: (), _: Option<&Word>, _: bool) -> Result<(), String> {
        Ok(())
    }

    fn materialize(&mut self, op: &TirOp, rule: SccpConstantSeedRule) -> Result<Word, String> {
        if self.chosen.contains(&op.results[0]) {
            let choice = self.choices.next().ok_or(NO_CHOICE_LEFT)?;
            return Ok(Word::Constant(ConstVal::Bool(choice)));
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
        if op.opcode == OpCode::Copy && op.origin == Some(OpKind::FrameHomeStore) {
            let slot = crate::tir::passes::frame_location_placement::home_slot(op);
            self.homes.insert(slot, args[0].clone());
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

/// What each call of `func` sees when its choices go as `choices` says.
fn calls(func: &TirFunction, chosen: &HashSet<ValueId>, choices: u64) -> Vec<String> {
    let module = TirModule::with_own_table("m", vec![func.clone()]);
    let mut heap = Heap {
        objects: Vec::new(),
        homes: BTreeMap::new(),
        chosen,
        choices: (0..CHOICES)
            .map(|at| choices >> at & 1 == 1)
            .collect::<Vec<_>>()
            .into_iter(),
        seen: HashMap::default(),
        calls: Vec::new(),
    };
    let entry = molt_ir::FunctionId::from_index(0);
    if let Err(error) = execute_with(&module, entry, &mut heap, &[], 1_000_000, |_| {}) {
        assert!(error.contains(NO_CHOICE_LEFT), "{error}\n{func:#?}");
    }
    heap.calls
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
    chosen: HashSet<ValueId>,
    class: ValueId,
    callable: ValueId,
}

impl Writer {
    fn new() -> Self {
        let mut func = TirFunction::new(
            "f".into(),
            vec![],
            TirType::None,
            molt_ir::FunctionReturnAbi::Void,
        );
        func.execution_context = ExecutionContextPolicy::Local;
        let at = func.entry_block;
        let mut writer = Self {
            func,
            at,
            args: Vec::new(),
            ops: Vec::new(),
            chosen: HashSet::default(),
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
        self.chosen.insert(value);
        value
    }

    fn tuple(&mut self, items: Vec<ValueId>) -> ValueId {
        let value = self.value(TirType::DynBox);
        let mut tuple = copy(OpKind::TupleNew, items, vec![value]);
        tuple.mark_proof(ProofKind::ReleaseUnobservable);
        self.ops.push(tuple);
        value
    }

    fn instance(&mut self, item: ValueId) -> ValueId {
        let value = self.value(TirType::DynBox);
        let allocation = quiet_allocation(self.func.names_mut(), self.class, value);
        self.ops.push(allocation);
        self.store(value, item);
        value
    }

    fn store(&mut self, object: ValueId, item: ValueId) {
        self.ops.push(field_store(object, item, 0));
    }

    fn load(&mut self, object: ValueId) -> ValueId {
        let value = self.value(TirType::DynBox);
        let mut load = op(OpCode::LoadAttr, vec![object], vec![value]);
        load.origin = Some(OpKind::Load);
        load.payload = molt_ir::tir::ops::OpPayload::FieldOffset(0);
        self.ops.push(load);
        value
    }

    /// A call the pass knows nothing of: the first operand is the callable.
    fn call(&mut self, args: Vec<ValueId>) {
        let value = self.value(TirType::DynBox);
        let operands = std::iter::once(self.callable).chain(args).collect();
        let mut call = op(OpCode::Call, operands, vec![value]);
        call.origin = Some(OpKind::CallFunc);
        self.ops.push(call);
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
        self.end(Terminator::Return { values: vec![] }, onward);
    }

    fn go(&mut self, target: BlockId, args: Vec<ValueId>, next: BlockId) {
        self.end(Terminator::Branch { target, args }, next);
    }

    /// Run the pass and compare what every call sees; whether it rewrote.
    fn judge(mut self, title: &str) -> bool {
        let unused = self.func.fresh_block();
        self.end(Terminator::Return { values: vec![] }, unused);
        let before = self.func;
        let mut after = before.clone();
        run_recording(&mut after);
        // Every outcome of a few choices, else a sample.
        let all = 2 * self.chosen.len() <= 6;
        for run in 0..64 {
            let choices = if all { run } else { mix(run) };
            // The input runs even when the pass left it alone: a body the
            // interpreter cannot run proves nothing.
            let expected = calls(&before, &self.chosen, choices);
            if after != before {
                assert_eq!(
                    calls(&after, &self.chosen, choices),
                    expected,
                    "{title}, choices {choices:b}\n{before:#?}\n{after:#?}"
                );
            }
        }
        after != before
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

/// `f(t); g(x)`, where `x` may be `t`: both calls see one object.
#[test]
fn two_names_of_one_object_are_one_object() {
    let mut writer = Writer::new();
    let item = writer.item(7);
    let object = writer.tuple(vec![item]);
    let name = merge_with_none(&mut writer, object);
    writer.call(vec![object]);
    writer.call(vec![name]);
    writer.judge("two names");
}

/// `p.x = 8; f(q.x)`, where `q` is `p` through a merge.
#[test]
fn a_store_reaches_every_name_of_the_object() {
    let mut writer = Writer::new();
    let item = writer.item(7);
    let object = writer.instance(item);
    writer.leave_early();
    let other = writer.branch();
    let join = writer.func.fresh_block();
    writer.go(join, vec![object], other);
    writer.go(join, vec![object], join);
    let name = writer.parameter();
    let item = writer.item(8);
    writer.store(object, item);
    let read = writer.load(name);
    writer.call(vec![read]);
    writer.judge("a store under another name");
}

/// `p.x = 7; while c: f(p.x); p.x = 8`: the second turn reads 8.
#[test]
fn a_loop_reads_what_its_last_turn_stored() {
    let mut writer = Writer::new();
    let item = writer.item(7);
    let object = writer.instance(item);
    let header = writer.func.fresh_block();
    writer.go(header, vec![], header);
    let after = writer.branch();
    let read = writer.load(object);
    writer.call(vec![read]);
    let item = writer.item(8);
    writer.store(object, item);
    writer.go(header, vec![], after);
    writer.judge("a store in a loop");
}

/// A name a generated statement can use.
#[derive(Clone, Copy)]
struct Name {
    value: ValueId,
    /// Always an instance, so its field can be read and written.
    instance: bool,
}

struct Generator {
    writer: Writer,
    state: u64,
}

impl Generator {
    fn pick(&mut self, below: usize) -> usize {
        self.state = self.state.wrapping_add(1);
        (mix(self.state) % below as u64) as usize
    }

    fn number(&mut self) -> ValueId {
        let number = self.pick(100) as i64;
        self.writer.item(number)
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

    fn statements(&mut self, depth: usize, names: &mut Vec<Name>) {
        for _ in 0..2 + self.pick(4) {
            self.statement(depth, names);
        }
    }

    fn statement(&mut self, depth: usize, names: &mut Vec<Name>) {
        match self.pick(if depth == 0 { 8 } else { 11 }) {
            0 | 1 => {
                let item = match self.name(names) {
                    Some(name) if self.pick(3) == 0 => name.value,
                    _ => self.number(),
                };
                let value = self.writer.tuple(vec![item]);
                let instance = false;
                names.push(Name { value, instance });
            }
            2 => {
                let item = self.number();
                let value = self.writer.instance(item);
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
                    let read = self.writer.load(name.value);
                    self.writer.call(vec![read]);
                }
            }
            6 => {
                if let Some(name) = self.instance(names) {
                    let item = self.number();
                    self.writer.store(name.value, item);
                }
            }
            7 => {
                if let Some(name) = self.name(names) {
                    let slot = 1 + self.pick(2) as i64;
                    self.writer.ops.push(home_store(name.value, slot));
                }
            }
            8 => self.writer.leave_early(),
            9 => {
                let other = self.writer.branch();
                let join = self.writer.func.fresh_block();
                let mut arm = names.clone();
                self.statements(depth - 1, &mut arm);
                let first = self.passed(&arm);
                self.writer.go(join, vec![first.value], other);
                let mut arm = names.clone();
                self.statements(depth - 1, &mut arm);
                let second = self.passed(&arm);
                self.writer.go(join, vec![second.value], join);
                let value = self.writer.parameter();
                let instance = first.instance && second.instance;
                names.push(Name { value, instance });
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
                self.statements(depth - 1, &mut body);
                let next = if name.instance {
                    self.instance(&body).expect("the parameter is one")
                } else {
                    self.passed(&body)
                };
                self.writer.go(header, vec![next.value], after);
            }
        }
    }
}

/// Bodies of tuples, instances, merges, loops, stores and home writes.
#[test]
fn generated_bodies_show_every_call_the_same_objects() {
    let mut rewritten = 0;
    for seed in 0..3000 {
        let mut generator = Generator {
            writer: Writer::new(),
            state: seed << 32,
        };
        let mut names = Vec::new();
        for _ in 0..3 {
            generator.statements(2, &mut names);
        }
        rewritten += usize::from(generator.writer.judge(&format!("seed {seed}")));
    }
    assert!(rewritten > 300, "the pass rewrote {rewritten} bodies");
}
