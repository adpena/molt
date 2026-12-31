//! A hash of the whole fixed point that does not depend on the work order.
//!
//! The ids of values and objects follow the order of the work. So each one
//! gets a key from what made it: a place in a source, a cell of an object,
//! or the request for a derived value. The hash of a set is the sum of the
//! keys of its members. Two schedules of a monotone solve give equal hashes.
//!
//! The hash reads a normal form. The open value stands for each object that
//! unseen code holds, so a set that has it does not count those objects: a
//! schedule can visit a member before the open value arrives, and what that
//! visit adds is in the open value already. A value that only a request made has no row: what it
//! gives shows in the sources and in the cells. The natives that the solve
//! met are a log of its visits. Their effects have rows: the modules that
//! they load, the held objects and the import sites.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use super::{Derived, IntMap, Kind, NONE, Pass, STAR, ScalarOrigin, Solver};
use crate::flow::Literal;
use crate::value::Scalar;

/// What made a value that is no value of a source.
#[derive(Clone, Copy)]
enum Maker {
    Fixed(u32),
    Cell(u32, u32),
    Derived(Derived),
    Lookup(u32, u32),
    Special(u32, u32),
    Only(u32),
    Every(u32),
    Bases(u32),
    Metas(u32),
    Prepared(u32),
    Written(u32),
    GlobalWrite(u32),
    NamespaceWrite(u32),
    ImportSlot(super::import_calls::ImportCursor, u32),
}

/// The parts of the hash, and the part of each module by name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fingerprint {
    pub parts: Vec<(&'static str, u64)>,
    pub modules: std::collections::BTreeMap<String, u64>,
    /// Values with an object and no key. Each is a defect of this file.
    pub unkeyed: usize,
}

impl Fingerprint {
    pub fn hash(&self) -> u64 {
        mix(&(&self.parts, &self.modules, self.unkeyed))
    }
}

fn mix(value: &impl Hash) -> u64 {
    let mut state = DefaultHasher::new();
    value.hash(&mut state);
    state.finish()
}

fn constant(value: Scalar, origin: u32) -> u64 {
    let rest = mix(&(value.type_name(), Literal(value), origin));
    mix(&(Kind::Constant as u8, rest))
}

struct Keys<'s, 'a> {
    solver: &'s Solver<'a>,
    makers: IntMap<u32, Maker>,
    values: IntMap<u32, u64>,
    objects: Vec<Option<u64>>,
}

impl Keys<'_, '_> {
    fn text(&self, name: u32) -> &str {
        if name == NONE {
            return "";
        }
        self.solver.names.text(name)
    }

    fn module(&self, module: u32) -> &str {
        self.text(self.solver.modules[module as usize].name)
    }

    /// The module whose column holds `id`, for a column of ascending starts.
    fn owner(&self, id: u32, start: impl Fn(&super::Module) -> u32) -> Option<&super::Module> {
        let modules = &self.solver.modules;
        let at = modules.partition_point(|module| start(module) <= id);
        at.checked_sub(1).map(|at| &modules[at])
    }

    fn frame(&self, frame: u32) -> u64 {
        if frame == NONE {
            return 0;
        }
        let module = self.solver.frame_module[frame as usize];
        let first = self.solver.modules[module as usize].frame;
        mix(&(self.module(module), frame - first))
    }

    fn object(&mut self, object: u32) -> u64 {
        if object == NONE {
            return 0;
        }
        if let Some(key) = self.objects[object as usize] {
            return key;
        }
        let solver = self.solver;
        let (a, b) = (solver.a[object as usize], solver.b[object as usize]);
        let kind = solver.kind[object as usize];
        let rest = match kind {
            Kind::Star | Kind::Any => 0,
            Kind::Constant => {
                let key = constant(solver.literal(a).clone(), b);
                self.objects[object as usize] = Some(key);
                return key;
            }
            Kind::Text => self.value(a),
            Kind::Module => mix(&self.module(a)),
            Kind::Function | Kind::Finder => {
                let row = &solver.functions[a as usize];
                mix(&(self.module(row.module), row.local))
            }
            Kind::Class => {
                let row = &solver.classes[a as usize];
                mix(&(self.module(row.module), row.local))
            }
            Kind::Space | Kind::Instance => self.object(a),
            Kind::Container => {
                let place = self
                    .owner(object, |module| module.object)
                    .and_then(|module| {
                        let at = object - module.object;
                        (at <= module.extent.sites.len() as u32)
                            .then(|| (self.text(module.name), at))
                    });
                match place {
                    Some(place) => mix(&place),
                    None => mix(&(self.text(a), self.text(b))),
                }
            }
            Kind::Bound => {
                let parts = (self.object(a), self.value(b));
                mix(&parts)
            }
            Kind::Native => {
                let receiver = self.object(b);
                mix(&(self.text(a), receiver))
            }
            Kind::Names if object == solver.registry => 1,
            Kind::Names if object == solver.every_globals => 2,
            Kind::Names if object == solver.every_locals => 3,
            Kind::Names if solver.namespaces.stands(object) => 4,
            Kind::Names if b != NONE => mix(&(self.frame(a), self.object(b))),
            Kind::Names => self.frame(a),
            Kind::Super => {
                let parts = (self.value(a), self.value(b));
                mix(&parts)
            }
        };
        let key = mix(&(kind as u8, rest));
        self.objects[object as usize] = Some(key);
        key
    }

    /// The key of a value by the id that its maker got. 0: no key.
    fn value(&mut self, value: u32) -> u64 {
        if let Some(&key) = self.values.get(&value) {
            return key;
        }
        let place = self.owner(value, |module| module.value).and_then(|module| {
            let at = value - module.value;
            (at < module.extent.values).then(|| mix(&(self.text(module.name), at)))
        });
        let key = match (place, self.makers.get(&value).copied()) {
            (Some(key), _) => key,
            (None, Some(maker)) => self.made(maker),
            (None, None) => 0,
        };
        self.values.insert(value, key);
        key
    }

    fn made(&mut self, maker: Maker) -> u64 {
        match maker {
            Maker::Fixed(at) => mix(&(0u8, at)),
            Maker::Cell(object, name) => {
                let object = self.object(object);
                mix(&(1u8, object, self.solver.names.spelling(name)))
            }
            Maker::Derived(row) => self.derived(row),
            Maker::Lookup(class, name) => {
                let class = self.object(class);
                mix(&(2u8, class, self.text(name)))
            }
            Maker::Special(object, name) => {
                let object = self.object(object);
                mix(&(3u8, object, self.text(name)))
            }
            Maker::Only(object) => mix(&(4u8, self.object(object))),
            Maker::Every(object) => mix(&(5u8, self.object(object))),
            Maker::Bases(class) => mix(&(6u8, self.object(class))),
            Maker::Metas(class) => mix(&(7u8, self.object(class))),
            Maker::Prepared(class) => mix(&(8u8, self.object(class))),
            Maker::Written(name) => mix(&(9u8, self.solver.names.spelling(name))),
            Maker::GlobalWrite(name) => mix(&(10u8, self.solver.names.spelling(name))),
            Maker::NamespaceWrite(name) => mix(&(12u8, self.solver.names.spelling(name))),
            Maker::ImportSlot(cursor, index) => {
                let call = self.solver.import_calls.call(cursor);
                mix(&(
                    11u8,
                    call.signature.parameter_names,
                    call.signature.behavior as u8,
                    self.frame(call.from),
                    self.value(call.dst),
                    cursor.next,
                    cursor.width,
                    index,
                ))
            }
        }
    }

    /// Does a source make `object`? A visit makes the others for itself: a
    /// method bound to a member, a view of a namespace, the text of an
    /// attribute or the result of a method of a constant.
    fn written(&self, object: u32) -> bool {
        match self.solver.kind[object as usize] {
            Kind::Module | Kind::Function | Kind::Class | Kind::Instance => true,
            Kind::Container => self
                .owner(object, |module| module.object)
                .is_some_and(|module| object - module.object <= module.extent.sites.len() as u32),
            _ => false,
        }
    }

    /// Does the open value stand for `object`?
    fn covered(&self, object: u32) -> bool {
        let at = object as usize;
        self.solver.held[at] && self.solver.kind[at] != Kind::Star
    }

    fn derived(&mut self, row: Derived) -> u64 {
        use Derived as D;
        let parts = match row {
            D::CodeResult(object) => (39u8, self.object(object), 0, 0),
            D::Default(value) => (40, self.value(value), 0, 0),
            D::Receivers(object) => (10u8, self.object(object), 0, 0),
            D::Store(name) => (24, mix(&self.solver.names.spelling(name)), 0, 0),
            D::Classes(object) => (11, self.object(object), 0, 0),
            D::Every(object, name) => (12, self.object(object), mix(&self.text(name)), 0),
            D::After(class, above, name) => (
                13,
                self.object(class),
                self.object(above),
                mix(&self.text(name)),
            ),
            D::Below(class, above) => (25, self.object(class), self.object(above), 0),
            D::Accepted(class, above) => (26, self.object(class), self.object(above), 0),
            D::Waiter(object) => (14, self.object(object), 0, 0),
            D::Namespace(object) => (15, self.object(object), 0, 0),
            D::Raw(object, name) => (16, self.object(object), mix(&self.text(name)), 0),
            D::FrameStores(value) => (36, self.value(value), 0, 0),
            D::Returned(value, dst) => (37, self.value(value), self.value(dst), 0),
            D::ReturnOperand(value, dst) => (38, self.value(value), self.value(dst), 0),
            D::Spellings(dst) => (35, self.value(dst), 0, 0),
            D::Converted(dst) => (34, self.value(dst), 0, 0),
            D::Element(value) => (17, self.value(value), 0, 0),
            D::Entries(value, frame) => (18, self.value(value), self.frame(frame), 0),
            D::Sliced(key, dst) => (19, self.value(key), self.value(dst), 0),
            D::Spread(value) => (27, self.value(value), 0, 0),
            D::UnknownEntry(object) => (29, self.object(object), 0, 0),
            D::PackHead(object) => (31, self.object(object), 0, 0),
            D::EmptyPack(object) => (32, self.object(object), 0, 0),
            D::FirstArgument(arguments, _)
            | D::ImportKeyword(arguments, _)
            | D::FirstPositional(arguments)
            | D::KeywordRest(arguments)
            | D::PositionalTail(arguments) => {
                let mut hash = DefaultHasher::new();
                for index in arguments.range() {
                    let (pass, value) = self.solver.arguments[index];
                    std::mem::discriminant(&pass).hash(&mut hash);
                    if let Pass::Keyword(key) = pass {
                        self.text(key).hash(&mut hash);
                    }
                    self.value(value).hash(&mut hash);
                }
                let inputs = hash.finish();
                match row {
                    D::FirstArgument(_, name) => (33, inputs, mix(&self.text(name)), 0),
                    D::ImportKeyword(_, name) => (45, inputs, mix(&self.text(name)), 0),
                    D::FirstPositional(_) => (42, inputs, 0, 0),
                    D::KeywordRest(_) => (43, inputs, 0, 0),
                    _ => (41, inputs, 0, 0),
                }
            }
            D::KeywordRange(first, last) => (44, self.value(first), self.value(last), 0),
            D::Keywords(value) => (28, self.value(value), 0, 0),
            D::Entry(value) => (20, self.value(value), 0, 0),
            D::Iterator(object) => (21, self.object(object), 0, 0),
            D::Hook(object, class, name) => (
                22,
                self.object(object),
                self.object(class),
                mix(&self.text(name)),
            ),
            D::Joined(object) => (23, self.object(object), 0, 0),
            D::TupleItems(object) => (46, self.object(object), 0, 0),
            D::ModuleName(object) => (47, self.object(object), 0, 0),
            D::PackagePath(object) => (48, self.object(object), 0, 0),
            D::Package(globals) => (24, self.value(globals), 0, 0),
            D::ImportArgument(value) => (25, self.value(value), 0, 0),
        };
        mix(&parts)
    }
}

impl Solver<'_> {
    pub fn fingerprint(&self) -> Fingerprint {
        let mut makers = IntMap::default();
        let fixed = [
            self.void,
            self.allocated,
            self.held_values,
            self.raised,
            self.unknown,
        ];
        makers.extend(fixed.into_iter().zip((0..).map(Maker::Fixed)));
        makers.extend(
            self.cells
                .iter()
                .map(|(&(object, name), &value)| (value, Maker::Cell(object, name))),
        );
        makers.extend(
            self.derived
                .iter()
                .map(|(&row, &value)| (value, Maker::Derived(row))),
        );
        makers.extend(
            self.lookups
                .iter()
                .map(|(&(class, name), &value)| (value, Maker::Lookup(class, name))),
        );
        makers.extend(
            self.bound_lookups
                .iter()
                .map(|(&(object, name), &value)| (value, Maker::Special(object, name))),
        );
        makers.extend(
            self.singles
                .iter()
                .map(|(&object, &value)| (value, Maker::Only(object))),
        );
        makers.extend(
            self.broadcasts
                .sources
                .iter()
                .map(|(&name, &value)| (value, Maker::GlobalWrite(name))),
        );
        makers.extend(
            self.namespaces
                .writes
                .iter()
                .map(|(&name, &value)| (value, Maker::NamespaceWrite(name))),
        );
        makers.extend(
            self.local_writes
                .iter()
                .map(|(&name, &value)| (value, Maker::Written(name))),
        );
        for object in 0..self.kind.len() as u32 {
            let a = self.a[object as usize];
            if self.kind[object as usize] == Kind::Class {
                let row = &self.classes[a as usize];
                makers.insert(self.every[object as usize], Maker::Every(object));
                makers.insert(row.bases, Maker::Bases(object));
                makers.insert(row.metas, Maker::Metas(object));
                makers.insert(row.prepared, Maker::Prepared(object));
            }
        }
        for (&cursor, &start) in &self.import_calls.prefixes {
            for index in 0..cursor.width {
                makers.insert(start + index, Maker::ImportSlot(cursor, index));
            }
        }
        let mut keys = Keys {
            solver: self,
            makers,
            values: IntMap::default(),
            objects: vec![None; self.kind.len()],
        };
        let sinks = [self.held_values, self.allocated].map(|sink| self.root(sink));
        let mut members = Vec::new();
        let mut sums: IntMap<u32, (u64, bool)> = IntMap::default();
        let (mut of_sources, mut of_state, mut unkeyed) = (0u64, 0u64, 0);
        let mut modules = std::collections::BTreeMap::new();
        for value in 0..self.parent.len() as u32 {
            let root = self.root(value);
            if self.sets.is_empty(root) {
                continue;
            }
            match keys.makers.get(&value) {
                // A text group has a stable field identity. Include the
                // payload too, even if all of its readers are open.
                Some(Maker::Derived(Derived::Spellings(_))) => {
                    let key = keys.value(value);
                    if key == 0 {
                        unkeyed += 1;
                        continue;
                    }
                    let mut sum = 0u64;
                    self.spelling_set(value, |text| {
                        sum = sum.wrapping_add(constant(
                            Scalar::Str(text.clone()),
                            ScalarOrigin::Terminal as u32,
                        ));
                        true
                    });
                    of_state = of_state.wrapping_add(mix(&(key, sum)));
                    continue;
                }
                Some(
                    Maker::Derived(_) | Maker::Lookup(..) | Maker::Special(..) | Maker::Only(_),
                ) => continue,
                _ => {}
            }
            let key = keys.value(value);
            if key == 0 {
                unkeyed += 1;
                continue;
            }
            let (sum, open_alone) = match sums.get(&root) {
                Some(&row) => row,
                None => {
                    self.sets.full(root).members(&mut members);
                    if self.sets.contains(root, STAR) {
                        members.retain(|&object| !keys.covered(object));
                    }
                    if sinks.contains(&root) {
                        members.retain(|&object| keys.written(object));
                    }
                    let sum = (members.iter())
                        .fold(0u64, |sum, &object| sum.wrapping_add(keys.object(object)));
                    let row = (sum, members == [STAR]);
                    sums.insert(root, row);
                    row
                }
            };
            let row = mix(&(key, sum));
            let owner = keys.owner(value, |module| module.value);
            match owner.filter(|module| value - module.value < module.extent.values) {
                // A cell with the open value alone says what an absent cell
                // of a held object says.
                None if open_alone => {}
                Some(module) => {
                    let sum: &mut u64 = modules
                        .entry(self.names.text(module.name).to_owned())
                        .or_default();
                    *sum = sum.wrapping_add(row);
                    of_sources = of_sources.wrapping_add(row);
                }
                None => of_state = of_state.wrapping_add(row),
            }
        }
        let mut live = 0u64;
        for module in &self.modules {
            for region in 0..module.extent.regions.len() - 1 {
                if self.live[module.region as usize + region] {
                    live = live.wrapping_add(mix(&(self.names.text(module.name), region)));
                }
            }
        }
        let mut held = 0u64;
        for object in 0..self.kind.len() as u32 {
            let at = object as usize;
            if keys.written(object) && (self.held[at] || self.cells_held[at]) {
                let row = (keys.object(object), self.held[at], self.cells_held[at]);
                held = held.wrapping_add(mix(&row));
            }
        }
        // Fingerprint exactly the same causes that the image publishes.
        let sites = self.effects.sites().fold(0u64, |sum, (site, cause)| {
            let site = site.map(|(module, at)| (keys.module(module), at));
            sum.wrapping_add(mix(&(site, cause)))
        });
        let known = self.by_name.iter().fold(0u64, |sum, (&name, known)| {
            let known = match known {
                super::Known::Module(_) => 0u8,
                // No module. A visit asks for more of these than another.
                super::Known::Absent => return sum,
                super::Known::Invalid => 2,
                super::Known::Excluded => 3,
            };
            sum.wrapping_add(mix(&(self.names.text(name), known)))
        });
        Fingerprint {
            parts: vec![
                ("regions", live),
                ("source values", of_sources),
                ("state values", of_state),
                ("held", held),
                ("import sites", sites),
                ("module names", known),
            ],
            modules,
            unkeyed,
        }
    }
}
