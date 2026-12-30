//! A field owns one private set. Its members are converted fragments
//! until a live reader needs their full spellings. For fixed ends the
//! two sets are in one-to-one correspondence, including duplicates
//! from different inputs such as 1 and "1".

use super::*;
use crate::facts::text::{joined_size, joined_text};

/// Solver scalar indices for the literal ends of one field.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct Affixes {
    pub prefix: u32,
    pub suffix: u32,
}

#[derive(Clone, Copy)]
enum Storage {
    Fragments,
    Terminal,
}

pub(super) struct Row {
    affixes: Affixes,
    storage: Storage,
}

impl Affixes {
    fn parts<'a>(self, solver: &'a Solver<'_>, middle: &'a PythonString) -> [&'a PythonString; 3] {
        [
            solver.string(self.prefix),
            middle,
            solver.string(self.suffix),
        ]
    }

    pub(super) fn is_empty(self, solver: &Solver<'_>) -> bool {
        solver.string(self.prefix).is_empty() && solver.string(self.suffix).is_empty()
    }

    pub(super) fn admits(self, solver: &Solver<'_>, middle: &PythonString) -> bool {
        let parts = self.parts(solver, middle);
        joined_size(parts.into_iter().map(Some), &mut |_| true).is_some()
    }

    fn render(self, solver: &Solver<'_>, object: u32) -> PythonString {
        let middle = solver.string(solver.a[object as usize]);
        let parts = self.parts(solver, middle);
        joined_text(parts.into_iter().map(Some), &mut |_| true)
            .expect("immutable fragments already admitted for this field")
    }
}

impl Solver<'_> {
    fn string(&self, index: u32) -> &PythonString {
        let Scalar::Str(text) = self.literal(index) else {
            unreachable!("format fragments are strings")
        };
        text
    }

    /// Only the public group escapes this producer. The fragment ID is
    /// the literal table's first object, regardless of input provenance.
    pub(super) fn group_text(&mut self, field: u32, affixes: Affixes, fragment: u32) -> Given {
        let (members, fresh) = self.derive(Derived::Spellings(field));
        let row = self.spellings.entry(members).or_insert(Row {
            affixes,
            storage: Storage::Fragments,
        });
        assert_eq!(row.affixes, affixes, "a field has one pair of literal ends");
        let member = match row.storage {
            Storage::Fragments => fragment,
            Storage::Terminal => self.terminal_text(affixes.render(self, fragment)),
        };
        self.join(members, &[sets::singleton(member)]);
        if !fresh {
            return Given::to(field);
        }
        let group = self.object(Kind::Text, field, members);
        self.add(field, group)
    }

    /// The first reader may arrive between two deliveries. Relabel its
    /// private set in place, keeping the queue position and seen boundary.
    /// No fragment can be copied or delivered to a reader before this.
    pub(super) fn materialize_text(&mut self, members: u32) {
        let row = self
            .spellings
            .get_mut(&members)
            .expect("private spelling row");
        if matches!(row.storage, Storage::Terminal) {
            return;
        }
        row.storage = Storage::Terminal;
        let affixes = row.affixes;
        debug_assert_eq!(self.root(members), members);
        debug_assert_eq!(self.watchers[members as usize], NONE);
        debug_assert!(self.edges.targets(members).is_empty());
        let (mut seen, queued) = self.sets.drain_partition(members);
        let mut inputs = Vec::new();
        let mut install = |solver: &mut Self, batch: &[Chunk]| {
            sets::members(batch, &mut inputs);
            for &object in &inputs {
                let text = solver.terminal_text(affixes.render(solver, object));
                solver.sets.join(members, &[sets::singleton(text)]);
            }
        };
        install(self, &seen);
        self.sets.take_delta(members, &mut seen);
        install(self, &queued);
    }

    /// Read a logical set without installing a subscription or changing
    /// its delivery history. The solver's final proofs may short circuit.
    pub(super) fn spelling_set(
        &self,
        members: u32,
        mut proof: impl FnMut(&PythonString) -> bool,
    ) -> bool {
        let row = &self.spellings[&members];
        let mut objects = Vec::new();
        self.sets.full(members).members(&mut objects);
        objects.into_iter().all(|object| match row.storage {
            Storage::Fragments => proof(&row.affixes.render(self, object)),
            Storage::Terminal => proof(self.string(self.a[object as usize])),
        })
    }

    pub(super) fn all_text(
        &self,
        object: u32,
        mut proof: impl FnMut(&PythonString) -> bool,
    ) -> bool {
        let at = object as usize;
        match self.kind[at] {
            Kind::Text => self.spelling_set(self.b[at], proof),
            Kind::Constant => matches!(self.literal(self.a[at]), Scalar::Str(text) if proof(text)),
            _ => false,
        }
    }
}
