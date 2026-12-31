//! What an operation gives: never nothing without a proof.
//!
//! A value has three levels: no object, a set, and `STAR`. A transfer of a
//! reached operation says which value it gave to, or why the operation
//! raises. A transfer that says neither gives `STAR` ([`Solver::apply`]).
//! After the fixed point one check reads each live operation again, without
//! the transfers: a result with no object needs a proof from the final state.

use super::{Derived, Kind, Known, Module, Operator, Solver, SourceId, package_relative_name};
use crate::flow::extent::{FromSource, Inputs, Op, Pass, ResultKind, Run, Site};
use crate::flow::{IntSet, NONE};
use crate::tree::NodeId;
use crate::value::Scalar;

/// The value that a write reached.
#[derive(Clone, Copy)]
pub(super) struct Given(u32);

impl Given {
    pub(super) fn to(value: u32) -> Self {
        Self(value)
    }
}

/// The closed list of transfers that give nothing: the operation raises.
#[derive(Clone, Copy, Debug)]
pub(super) enum Raise {
    /// Only a type has definitions.
    NoType,
    /// The operands cannot bind to the callable's signature.
    Arguments,
    /// A required formal whose default could still be assigned.
    Missing(u32),
    NoText,
    InvalidAnchor,
    /// `super(C, x)` refuses an `x` that is no instance of `C`.
    NoInstance,
}

/// What a transfer says of the result of its constraint.
#[must_use]
pub(super) enum Flow {
    Given(Given),
    Raises(#[allow(dead_code)] Raise),
    /// The constraint already met this object.
    Before,
    /// Only for a constraint with no result: else it means no rule.
    Effect,
}

impl From<Given> for Flow {
    fn from(given: Given) -> Self {
        Flow::Given(given)
    }
}

impl Flow {
    pub(super) fn reaches(&self, dst: u32) -> bool {
        self.unreached(|| Some(dst)).is_none()
    }

    /// A repeated transfer or a proved exception discharges the result
    /// without looking up the destination at its call site.
    pub(super) fn unreached(&self, destination: impl FnOnce() -> Option<u32>) -> Option<u32> {
        match self {
            Flow::Raises(_) | Flow::Before => None,
            Flow::Given(given) => destination().filter(|&dst| given.0 != dst),
            Flow::Effect => destination(),
        }
    }
}

/// A reached operation that lost its result, and its place in the source.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bottom {
    pub source: SourceId,
    pub node: NodeId,
    pub kind: ResultKind,
}

/// Original operands survive implicit dispatch through a callable object.
#[derive(Clone, Copy)]
struct CallSite<'a> {
    module: &'a Module,
    arguments: Run,
}

/// A settled mapping can supply any name unless every contributing
/// dictionary is known and its unknown entries are provably empty.
enum Mappings {
    Open,
    Direct(Option<u32>),
    Union {
        remaining: Vec<(u32, u32)>,
        present: IntSet<u32>,
    },
}

impl Mappings {
    /// Probe a nonempty row directly while paying for at most one more
    /// cell of its index per query. Retire a dictionary as soon as the
    /// index covers it. Work per object is bounded by the smaller of the
    /// requested name count and the number of cells it actually carries.
    fn missing(&mut self, solver: &Solver<'_>, name: Option<u32>) -> bool {
        let Some(name) = name else {
            return !matches!(self, Self::Open);
        };
        let has = |object| {
            solver
                .cells
                .get(&(object, name))
                .is_some_and(|&cell| !solver.nothing(cell))
        };
        match self {
            Self::Open => false,
            Self::Direct(object) => !object.is_some_and(has),
            Self::Union { remaining, present } => {
                if present.contains(&name) {
                    return false;
                }
                let mut found = false;
                remaining.retain_mut(|(object, at)| {
                    let (key, cell, next) = solver.cell_rows[*at as usize];
                    if key != solver.words.rest && !solver.nothing(cell) {
                        present.insert(key);
                    }
                    *at = next;
                    if next != NONE && !found {
                        found = has(*object);
                    }
                    next != NONE
                });
                !found && !present.contains(&name)
            }
        }
    }
}

/// Calls of a hook of a hook. Deeper is no proof.
const DEPTH: u8 = 4;

impl Solver<'_> {
    pub(super) fn check_results(&mut self) {
        self.report.bottom.clear();
        self.report.raising = 0;
        if self.report.unfinished {
            return;
        }
        let (mut bottom, mut raising) = (Vec::new(), 0);
        for module in &self.modules {
            let Some((_, source)) = &module.origin else {
                continue;
            };
            let extent = &module.extent;
            let present = |value| !self.nothing(module.value + value);
            let ready = |run: Run| {
                let rows = &extent.arguments[run.range()];
                rows.iter().all(|&(_, value)| present(value))
            };
            for (region, bounds) in extent.regions.windows(2).enumerate() {
                if !self.live[module.region as usize + region] {
                    continue;
                }
                for at in bounds[0] as usize..bounds[1] as usize {
                    let Some((kind, outputs, inputs)) = extent.ops[at].result() else {
                        continue;
                    };
                    let ran = match inputs {
                        Inputs::None => true,
                        Inputs::One(value) => present(value),
                        Inputs::Pair(a, b) => present(a) && present(b),
                        Inputs::Call(callee, arguments) => present(callee) && ready(arguments),
                        Inputs::Arguments(arguments) => ready(arguments),
                    };
                    if !ran {
                        continue;
                    }
                    // An empty target pattern still checks arity. Count
                    // a failed operation once, regardless of its width.
                    if outputs.length != 0 && outputs.range().all(|i| present(i as u32)) {
                        continue;
                    }
                    // A fixed display can be waiting on a producer
                    // that raised. Diagnose that producer at its own site.
                    if let Op::Unpack { src, .. } = extent.ops[at]
                        && self.all(module.value + src, |object| {
                            self.incomplete_sequence(object)
                        })
                    {
                        continue;
                    }
                    if self.raises(module, extent.ops[at]) {
                        raising += 1;
                    } else if outputs.length != 0 {
                        bottom.push(Bottom {
                            source: *source,
                            node: extent.op_nodes[at],
                            kind,
                        });
                    }
                }
            }
        }
        self.report.bottom = bottom;
        self.report.raising = raising;
    }

    // ---- the proofs ---------------------------------------------------------

    fn incomplete_sequence(&self, object: u32) -> bool {
        let Some((module, initial)) = self.unpack_items(object) else {
            return false;
        };
        let row = &self.modules[module];
        initial
            .range()
            .any(|i| self.nothing(row.value + row.extent.elements[i]))
    }

    pub(super) fn nothing(&self, value: u32) -> bool {
        self.sets.is_empty(self.root(value))
    }

    fn objects(&self, value: u32) -> impl Iterator<Item = u32> + '_ {
        self.sets.full(self.root(value)).objects()
    }

    fn all(&self, value: u32, proof: impl Fn(u32) -> bool) -> bool {
        self.objects(value).all(proof)
    }

    fn unbound(&self, object: u32, name: u32) -> bool {
        [name, self.words.rest]
            .into_iter()
            .all(|name| match self.cells.get(&(object, name)) {
                Some(&cell) => self.nothing(cell),
                None if self.kind[object as usize] == Kind::Module => self
                    .broadcasts
                    .sources
                    .get(&name)
                    .is_none_or(|&writes| !self.stored(object) && self.nothing(writes)),
                None => true,
            })
    }

    /// Only at convergence can every alternative prove an expansion empty.
    fn positional_spread(&self, CallSite { module, arguments }: CallSite<'_>) -> bool {
        module.extent.arguments[arguments.range()]
            .iter()
            .any(|&(pass, value)| match pass {
                Pass::Each => true,
                Pass::Star => !self.all(module.value + value, |object| self.empty(object)),
                _ => false,
            })
    }

    /// Query each distinct source once and retain distinct objects only.
    /// Repeated expansions and overlapping rows never multiply storage.
    fn mapping_spread(&self, CallSite { module, arguments }: CallSite<'_>) -> Mappings {
        let mut roots = IntSet::default();
        let mut dictionaries = IntSet::default();
        for &(pass, value) in &module.extent.arguments[arguments.range()] {
            match pass {
                Pass::Each => return Mappings::Open,
                Pass::Mapping => {}
                _ => continue,
            }
            let root = self.root(module.value + value);
            if !roots.insert(root) {
                continue;
            }
            for object in self.sets.full(root).objects() {
                if let Some((_, Site::Pairs(..) | Site::Kwargs(..))) = self.display(object) {
                    if dictionaries.insert(object)
                        && !self
                            .derived
                            .get(&Derived::UnknownEntry(object))
                            .is_some_and(|&rest| self.nothing(rest))
                    {
                        return Mappings::Open;
                    }
                } else if !self.empty(object) {
                    return Mappings::Open;
                }
            }
        }
        if dictionaries.len() <= 1 {
            return Mappings::Direct(dictionaries.into_iter().next());
        }
        let remaining = dictionaries
            .into_iter()
            .filter_map(|object| {
                let at = self.object_cells[object as usize];
                (at != NONE).then_some((object, at))
            })
            .collect();
        Mappings::Union {
            remaining,
            present: IntSet::default(),
        }
    }

    fn rejects_arguments(&self, callee: u32, site: CallSite<'_>) -> bool {
        let arguments = &site.module.extent.arguments[site.arguments.range()];
        if self.kind[callee as usize] == Kind::Native
            && self.rejects_import(
                self.a[callee as usize],
                Run {
                    start: site.module.argument + site.arguments.start,
                    length: site.arguments.length,
                },
            )
        {
            return true;
        }
        if self.finder(callee).is_some() {
            let name = self.names.find(molt_codegen_abi::NameId::Name.as_str());
            if arguments.iter().any(|&(pass, _)| {
                pass == Pass::Positional || matches!(pass, Pass::Keyword(key) if Some(key) == name)
            }) {
                return false;
            }
            return !self.positional_spread(site) && self.mapping_spread(site).missing(self, name);
        }
        let (object, receiver) = match self.kind[callee as usize] {
            Kind::Function => (callee, false),
            Kind::Bound => (self.a[callee as usize], true),
            _ => return false,
        };
        let function = self.a[object as usize];
        if self
            .derived
            .get(&Derived::CodeResult(object))
            .is_some_and(|&changed| !self.nothing(changed))
        {
            return false;
        }
        let (module, extent, local) = self.function(function);
        let base = self.modules[module as usize].value;
        let mut star = None;
        let mut mappings = None;
        super::calls::bind(
            &extent.functions[local],
            receiver,
            |slot| self.has_default(base + slot),
            arguments,
            |positional, name| {
                !(positional && *star.get_or_insert_with(|| self.positional_spread(site)))
                    && name.is_none_or(|key| {
                        mappings
                            .get_or_insert_with(|| self.mapping_spread(site))
                            .missing(self, Some(key))
                    })
            },
        )
        .is_err()
    }

    /// The operation has its operands and gives nothing: it raises for each
    /// object of its operands.
    fn raises(&self, module: &Module, op: Op) -> bool {
        let v = module.value;
        match op {
            Op::Global { name, .. } => {
                self.unbound(module.object, name)
                    && (self.builtins != NONE && self.unbound(self.builtins, name))
            }
            // The next place of the name has an operation of its own.
            Op::ClassName { class, name, .. } => {
                let object = module.object + 1 + class;
                let row = &self.classes[self.a[object as usize] as usize];
                self.unbound(object, name) && self.nothing(row.prepared)
            }
            Op::Attribute { object, name, .. } => {
                self.all(v + object, |object| self.no_attribute(object, name))
            }
            Op::Item { object, key, .. } => {
                self.all(v + object, |object| self.no_item(object, v + key))
            }
            Op::Unpack { src, plan } => {
                self.all(v + src, |object| match self.unpack_items(object) {
                    Some((_, initial)) => {
                        self.incomplete_sequence(object) || !plan.accepts(initial.length)
                    }
                    _ => {
                        plan.outputs.length > u32::from(plan.star.is_some())
                            && self.no_element(object)
                    }
                })
            }
            Op::Contents { src, .. } | Op::Iterate { src, .. } => {
                self.all(v + src, |object| self.no_element(object))
            }
            Op::Slot {
                object,
                name,
                arguments,
                ..
            } => {
                let site = CallSite { module, arguments };
                self.all(v + object, |object| {
                    self.no_slot_call(object, name, DEPTH, Some(site))
                })
            }
            Op::Call {
                callee, arguments, ..
            } => self.all(v + callee, |callee| {
                self.no_return(callee, DEPTH, Some(CallSite { module, arguments }))
            }),
            Op::Import { name, level, .. }
            | Op::ImportFrom {
                source: FromSource::Registry { name, level, .. },
                ..
            } => self.no_module(module, name, level),
            Op::Binary {
                operator:
                    Operator::Arithmetic {
                        forward,
                        reflected,
                        in_place,
                    },
                left,
                right,
                ..
            } => {
                self.all(v + left, |left| {
                    self.no_slot(left, forward, DEPTH)
                        && (in_place == NONE || self.no_slot(left, in_place, DEPTH))
                }) && self.all(v + right, |right| self.no_slot(right, reflected, DEPTH))
            }
            Op::Await { src, .. } => self.all(v + src, |object| {
                self.empty(object)
                    || self.no_hook(object, self.words.await_, Derived::Waiter(object))
            }),
            _ => false,
        }
    }

    /// The import machinery raises for the name: its source does not parse,
    /// or the search keeps it out.
    fn no_module(&self, module: &Module, name: u32, level: u32) -> bool {
        let Some((_, id)) = module.origin.as_ref() else {
            return false;
        };
        let access = self.sources.access(super::Use::Import(*id));
        let raises = |name: &str| {
            let known = self
                .names
                .find(name)
                .and_then(|name| self.requests.get(&(name, access)));
            matches!(known, Some(Known::Invalid | Known::Excluded))
        };
        let tail = self.names.text(name);
        if level == 0 {
            return raises(tail);
        }
        let package = self.cells.get(&(module.object, self.words.package));
        package.is_some_and(|&package| {
            !self.nothing(package)
                && self.all(package, |object| {
                    if self.kind[object as usize] == Kind::Constant
                        && !matches!(
                            self.literal(self.a[object as usize]),
                            Scalar::Str(_) | Scalar::None
                        )
                    {
                        return true;
                    }
                    self.all_text(object, |text| {
                        text.as_utf8().is_none_or(|package| {
                            package_relative_name(package, level as usize, tail)
                                .is_none_or(|full| raises(&full))
                        })
                    })
                })
        })
    }

    /// A container that no store reached.
    fn empty(&self, object: u32) -> bool {
        // Nobody can change the items of a tuple, so its display has them
        // also when unseen code holds it. `iterate` reads the same items.
        if let Some((module, Site::Tuple(_, items))) = self.display(object) {
            let row = &self.modules[module];
            let mut items = items.range().map(|i| row.extent.elements[i]);
            return items.all(|item| self.nothing(row.value + item));
        }
        self.kind[object as usize] == Kind::Container && self.unbound(object, self.words.rest)
    }

    fn no_element(&self, object: u32) -> bool {
        self.empty(object)
            || self.no_hook(object, self.words.iter, Derived::Iterator(object))
                && self.no_slot(object, self.words.getitem, DEPTH)
    }

    /// `hook` of the object gives no object with a next value.
    fn no_hook(&self, object: u32, hook: u32, given: Derived) -> bool {
        self.no_slot(object, hook, DEPTH)
            || self.derived.get(&given).is_some_and(|&given| {
                !self.nothing(given)
                    && self.all(given, |object| {
                        self.empty(object) || self.no_slot(object, self.words.next, DEPTH)
                    })
            })
    }

    fn no_item(&self, object: u32, key: u32) -> bool {
        match self.kind[object as usize] {
            Kind::Container => self.empty(object),
            Kind::Space => self.all(key, |key| {
                self.all_text(key, |text| {
                    text.as_utf8()
                        .and_then(|text| self.names.find(text))
                        .is_some_and(|name| self.unbound(self.a[object as usize], name))
                })
            }),
            Kind::Instance => self.no_slot(object, self.words.getitem, DEPTH),
            Kind::Class => {
                self.no_slot(object, self.words.getitem, DEPTH)
                    && self.undefined(object, self.words.class_getitem, NONE)
            }
            _ => false,
        }
    }

    fn no_attribute(&self, object: u32, name: u32) -> bool {
        match self.kind[object as usize] {
            Kind::Instance | Kind::Class => {
                let own = if self.kind[object as usize] == Kind::Class {
                    self.undefined(object, name, NONE)
                } else {
                    self.unbound(object, name)
                };
                own && self.no_type_defines(object, name)
                    && self.no_slot(object, self.words.getattr, DEPTH)
                    && self.no_slot(object, self.words.getattribute, DEPTH)
            }
            Kind::Super => {
                let above =
                    (self.cell_class.get(&self.a[object as usize])).map_or(NONE, |&row| row);
                self.all(self.b[object as usize], |receiver| {
                    let after = |class| {
                        self.no_instance(class, above) || self.undefined(class, name, above)
                    };
                    let native = !matches!(
                        self.kind[receiver as usize],
                        Kind::Star | Kind::Module | Kind::Instance | Kind::Class
                    );
                    if native && above != NONE {
                        return true;
                    }
                    self.types(receiver)
                        .is_some_and(|types| self.all(types, after))
                        && (self.kind[receiver as usize] != Kind::Class || after(receiver))
                })
            }
            _ => false,
        }
    }

    /// `super()` of a method of `above` refuses each object of `class`.
    fn no_instance(&self, class: u32, above: u32) -> bool {
        above != NONE
            && match self.kind[class as usize] {
                Kind::Native => true,
                Kind::Class => (self.derived.get(&Derived::Accepted(class, above)))
                    .is_some_and(|&accepted| self.nothing(accepted)),
                _ => false,
            }
    }

    /// The classes of an object that a lookup through its types reads.
    fn types(&self, object: u32) -> Option<u32> {
        if self.kind[object as usize] == Kind::Class {
            return Some(self.classes[self.a[object as usize] as usize].metas);
        }
        self.derived.get(&Derived::Classes(object)).copied()
    }

    fn no_type_defines(&self, object: u32, name: u32) -> bool {
        self.types(object).is_some_and(|types| {
            !self.nothing(types) && self.all(types, |class| self.undefined(class, name, NONE))
        })
    }

    /// No class in the search order of `class` defines `name`; with `above`,
    /// no class that can come after it.
    fn undefined(&self, class: u32, name: u32, above: u32) -> bool {
        let (mut seen, mut pending) = (IntSet::default(), vec![class]);
        while let Some(class) = pending.pop() {
            if !seen.insert(class) {
                continue;
            }
            let a = self.a[class as usize];
            match self.kind[class as usize] {
                Kind::Class => {
                    let before = above != NONE
                        && (self.orders.get(&(class, above)))
                            .is_some_and(|&order| order != super::Order::Free);
                    if !before && !self.unbound(class, name) {
                        return false;
                    }
                    pending.extend(self.objects(self.classes[a as usize].bases));
                }
                // Imported native declarations are positive only.
                Kind::Native | Kind::Star => return false,
                // No type.
                _ => {}
            }
        }
        true
    }

    /// The type of `object` has no such slot, or no call of it returns.
    fn no_slot(&self, object: u32, name: u32, depth: u8) -> bool {
        self.no_slot_call(object, name, depth, None)
    }

    fn no_slot_call(&self, object: u32, name: u32, depth: u8, site: Option<CallSite<'_>>) -> bool {
        if !matches!(self.kind[object as usize], Kind::Instance | Kind::Class) {
            return false;
        }
        match self.bound_lookups.get(&(object, name)) {
            Some(&found) if !self.nothing(found) => {
                depth > 0 && self.all(found, |callee| self.no_return(callee, depth - 1, site))
            }
            _ => self.no_type_defines(object, name),
        }
    }

    /// Binding fails at this call or no statement of the callee returns.
    fn no_return(&self, callee: u32, depth: u8, site: Option<CallSite<'_>>) -> bool {
        if site.is_some_and(|site| self.rejects_arguments(callee, site)) {
            return true;
        }
        let function = match self.kind[callee as usize] {
            Kind::Function => self.a[callee as usize],
            Kind::Bound => self.a[self.a[callee as usize] as usize],
            Kind::Instance => return self.no_slot_call(callee, self.words.call, depth, site),
            _ => return false,
        };
        let (module, extent, local) = self.function(function);
        let function = &extent.functions[local];
        function.generator == NONE
            && self.nothing(self.modules[module as usize].value + function.result)
    }
}

#[test]
fn implicit_calls_preserve_the_argument_run_but_an_open_target_prevents_refusal() {
    use super::{STAR, SolveOptions, WorkOrder, image::tests::Program};
    for order in [WorkOrder::Oldest, WorkOrder::Newest] {
        let mut sources =
            Program("class Pick:\n    def __call__(self, name): return name\np=Pick()\np('value')");
        let mut solver = Solver::new(&mut sources, &[], SolveOptions { order, limit: None });
        solver.solve(&["__main__".into()]);
        let index = solver
            .modules
            .iter()
            .position(|m| solver.names.text(m.name) == "__main__")
            .unwrap();
        let supplied = solver.modules[index]
            .extent
            .ops
            .iter()
            .find_map(|op| match *op {
                Op::Call { arguments, .. } if arguments.length == 1 => Some(arguments),
                _ => None,
            })
            .unwrap();
        let (&key, &lookup) = solver
            .bound_lookups
            .iter()
            .find(|&(&(obj, name), _)| {
                name == solver.words.call && solver.kind[obj as usize] == Kind::Instance
            })
            .unwrap();
        // Separate the bound method from the open alternative in its
        // lookup. The shared body already returned a value for p('value').
        let method = solver
            .objects(lookup)
            .find(|&o| solver.kind[o as usize] == Kind::Bound)
            .unwrap();
        let targets = solver.value();
        solver.add(targets, method);
        solver.bound_lookups.insert(key, targets);
        let rejects = |s: &Solver<'_>, arguments| {
            s.no_return(
                key.0,
                DEPTH,
                Some(CallSite {
                    module: &s.modules[index],
                    arguments,
                }),
            )
        };
        assert!(!solver.no_return(key.0, DEPTH, None));
        assert!(!rejects(&solver, supplied));
        assert!(rejects(&solver, Run::default()));
        solver.add(targets, STAR);
        assert!(!rejects(&solver, Run::default()));
    }
}

#[cfg(test)]
mod broadcast_tests {
    use super::super::{SolveOptions, Solver, WorkOrder, image::tests::Program};
    use crate::value::Scalar;

    #[test]
    fn frame_stores_follow_held_star_projections_without_leaking_private_values() {
        for order in [WorkOrder::Oldest, WorkOrder::Newest] {
            for (hold_first, cyclic) in [(false, false), (true, false), (false, true), (true, true)]
            {
                let mut sources = Program("");
                let mut solver =
                    Solver::new(&mut sources, &[], SolveOptions { order, limit: None });
                solver.solve(&[
                    "__main__".into(),
                    "bisect".into(),
                    "xml".into(),
                    "colorsys".into(),
                ]);
                let module = |name: &str| {
                    solver
                        .modules
                        .iter()
                        .find(|m| solver.names.text(m.name) == name)
                        .unwrap()
                        .object
                };
                let first = module("colorsys");
                let held = module("xml");
                let private = module("bisect");
                let unrelated = module("__main__");
                let name = solver.names.id("late_frame_store");
                let all = solver.any_frame(true);
                // The first escaped module already represents the common sink.
                // The next escape must still project its writes to a private importer.
                solver.hold_cells(first);
                assert!(!solver.stored(private) && !solver.stored(unrelated));
                let pending = solver.value();
                solver.write(all, name, pending);
                solver.write(all, name, pending);
                assert_eq!(solver.broadcasts.count, 2);
                assert_eq!(solver.broadcasts.sources.len(), 1);
                assert!(solver.unbound(unrelated, name));
                let unseen = solver.scalar(Scalar::Str("unseen".into()));
                let input = solver.only(unseen);
                solver.store(name, input);
                solver.settle();
                let aggregate = solver.cells[&(solver.every_globals, name)];
                assert!(solver.sets.contains(solver.root(aggregate), unseen));
                assert!(!solver.cells.contains_key(&(held, name)));
                if hold_first {
                    solver.hold_cells(held);
                }
                if cyclic {
                    solver.project_globals(private, held);
                }
                solver.project_globals(held, private);
                if !hold_first {
                    solver.hold_cells(held);
                }
                let common = solver.scalar(Scalar::Str("broadcast".into()));
                let secret = solver.scalar(Scalar::Str("local".into()));
                let hidden = solver.only(secret);
                solver.store(name, hidden);
                solver.add(pending, common);
                solver.settle();
                assert!(!solver.unbound(unrelated, name));
                assert!(!solver.cells.contains_key(&(unrelated, name)));
                // A demand here could accidentally establish the very projection under test.
                let receiver = solver.cells[&(private, name)];
                assert!(solver.sets.full(solver.root(receiver)).is_open());
                assert!(solver.sets.contains(solver.root(receiver), secret));
                assert!(solver.sets.contains(solver.root(receiver), common));
                let other = solver.cell(unrelated, name);
                solver.settle();
                assert!(solver.objects(other).eq([common]));
                let late = solver.scalar(Scalar::Str("late".into()));
                let late_source = solver.only(late);
                solver.write(all, name, late_source);
                solver.settle();
                assert!(solver.sets.contains(solver.root(other), late));
                assert!(!solver.sets.contains(solver.root(other), secret));
            }
        }
    }

    #[test]
    fn an_escaped_namespace_cannot_prove_an_unmaterialized_global_absent() {
        let mut sources = Program("");
        let mut solver = Solver::new(&mut sources, &[], SolveOptions::default());
        solver.solve(&["__main__".into(), "bisect".into()]);
        let all = solver.any_frame(true);
        let module = solver
            .modules
            .iter()
            .find(|m| solver.names.text(m.name) == "bisect")
            .unwrap()
            .object;
        let name = solver.names.id("possible_write");
        let pending = solver.value();
        solver.write(all, name, pending);
        assert!(solver.unbound(module, name));
        solver.hold_cells(solver.every_globals);
        // Escape opens the wildcard. The named slot must stay lazy until read.
        let rest = solver.cells[&(module, solver.words.rest)];
        assert!(solver.sets.full(solver.root(rest)).is_open());
        assert!(!solver.cells.contains_key(&(module, name)));
        assert!(!solver.unbound(module, name));
        let cell = solver.cell(module, name);
        assert!(solver.sets.full(solver.root(cell)).is_open());
    }
}
