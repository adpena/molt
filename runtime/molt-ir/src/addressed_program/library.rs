//! The lowered library: the admitted bodies of many modules in one flat file.
//!
//! The bodies of a library module are a function of the compiler, the target,
//! the Python release and the module's pinned source. No program is in them, so
//! one step lowers the library and each build maps the result.
//!
//! The file is a header and sections of fixed-width little-endian words. Each
//! text is there once. A row has one operation and also what the lowering says
//! beside it: its place in the source, the location that the frame publishes
//! before it, and the handler that sees its exception. Those two are operations
//! of their own in [`OpIR`], and here they are columns.
//!
//! What admission proved is there as operation numbers. A reader copies the
//! rest of the facts from the operations and checks nothing again.

use super::CompilerBodies;
use super::builtin_loads::BuiltinLoad;
use super::facts::ProgramUses;
use crate::deterministic_hash::HashMap;
use crate::function_table::published::FunctionCellPublications;
use crate::{FunctionIR, OpIR, OpKind};
use molt_python_identity::PythonIdentity;
use std::io::{self, Write};
use std::ops::{Deref, Range};

const MAGIC: [u8; 8] = *b"MOLTLIB1";
const IDENTITY_BYTES: usize = 32;
/// No text, no line, no column.
const NONE: u32 = u32::MAX;

#[derive(Clone, Copy)]
enum Section {
    /// UTF-8 of every text, and the end of each one.
    Texts,
    TextEnds,
    /// [`Row`] for each operation, then the text of each operand.
    Rows,
    Operands,
    /// Line, column, end column, and the frame's location or [`NONE`].
    Positions,
    /// The handler's label and the line of a check.
    Checks,
    /// The values that 32 bits do not hold, as two words.
    Wide,
    /// The text of each type hint.
    Hints,
    /// MessagePack of the function headers and of the fields without a column.
    Records,
    RecordEnds,
    Bodies,
    /// The `func_new` that each store of a cell publishes, or [`NONE`].
    Creations,
    /// A load of a builtin, and its identity.
    Loads,
    Globals,
    /// In the order of the names.
    Modules,
}

const SECTIONS: usize = Section::Modules as usize + 1;
const HEADER_BYTES: usize = MAGIC.len() + IDENTITY_BYTES + SECTIONS * 8;
const ROW_WORDS: usize = 8;
const BODY_WORDS: usize = 9;
const MODULE_WORDS: usize = 8;

const HAS_VALUE: u32 = 1;
const WIDE_VALUE: u32 = 2;
const HAS_OPERANDS: u32 = 4;

/// One operation in 32 bytes. An index of 0 means none, except in `value`.
#[derive(Default)]
struct Row {
    kind: u32,
    flags: u32,
    hint: u32,
    operands: u32,
    value: u32,
    text: u32,
    out: u32,
    position: u32,
    record: u32,
    check: u32,
}

impl Row {
    fn words(&self) -> [u32; ROW_WORDS] {
        [
            self.kind | self.flags << 16,
            self.hint | self.operands << 16,
            self.value,
            self.text,
            self.out,
            self.position,
            self.record,
            self.check,
        ]
    }

    fn read(words: [u32; ROW_WORDS]) -> Self {
        let [kind, hint, value, text, out, position, record, check] = words;
        Self {
            kind: kind & 0xffff,
            flags: kind >> 16,
            hint: hint & 0xffff,
            operands: hint >> 16,
            value,
            text,
            out,
            position,
            record,
            check,
        }
    }
}

/// The facts of a module that its registry row and its bodies need.
pub struct LibraryModule {
    pub symbol: String,
    pub globals: Vec<String>,
    pub bodies: CompilerBodies,
}

/// What a file holds. `operations` is the count after the columns become
/// operations again.
#[derive(Debug, Default, serde::Serialize)]
pub struct LibrarySize {
    pub modules: usize,
    pub functions: usize,
    pub operations: usize,
    pub rows: usize,
    pub operands: usize,
    pub texts: usize,
    pub positions: usize,
    pub checks: usize,
    pub records: usize,
    /// The rows that have a record.
    pub recorded_rows: usize,
    pub bytes: usize,
}

#[derive(Default)]
pub struct LibraryWriter {
    sections: [Vec<u8>; SECTIONS],
    texts: HashMap<Box<str>, u32>,
    records: HashMap<Box<[u8]>, u32>,
    positions: HashMap<[u32; 4], u32>,
    checks: HashMap<[u32; 2], u32>,
    hints: HashMap<u32, u32>,
    names: Vec<(String, [u32; MODULE_WORDS])>,
    size: LibrarySize,
}

fn narrow(number: usize) -> Result<u32, String> {
    (u32::try_from(number).ok())
        .filter(|number| *number != NONE)
        .ok_or_else(|| "a lowered library is too large for its index".to_owned())
}

/// A line or a column. Outer `None`: it has no 32-bit form.
fn place(number: Option<i64>) -> Option<u32> {
    match number {
        None => Some(NONE),
        Some(number) => u32::try_from(number).ok().filter(|number| *number != NONE),
    }
}

fn placed(word: u32) -> Option<i64> {
    (word != NONE).then_some(i64::from(word))
}

fn position(op: &OpIR) -> Option<[u32; 3]> {
    Some([
        place(op.source_line)?,
        place(op.col_offset)?,
        place(op.end_col_offset)?,
    ])
}

fn set_position(op: &mut OpIR, [line, column, end]: [u32; 3]) {
    op.source_line = placed(line);
    op.col_offset = placed(column);
    op.end_col_offset = placed(end);
}

/// The operation that publishes `location` before one at `position`.
fn location_operation(location: u32, position: [u32; 3]) -> OpIR {
    let mut op = OpIR::new(OpKind::FrameSetLocation);
    op.value = Some(i64::from(location));
    set_position(&mut op, position);
    op
}

fn check_operation([label, line]: [u32; 2]) -> OpIR {
    let mut op = OpIR::new(OpKind::CheckException);
    op.value = Some(i64::from(label));
    op.source_line = placed(line);
    op
}

/// The location column of `next`, if `op` says nothing more than one.
fn as_location(op: &OpIR, next: &OpIR) -> Option<u32> {
    let location = place(Some(op.value?))?;
    (*op == location_operation(location, position(next)?)).then_some(location)
}

/// The check column of the operation before `op`, in the same way.
fn as_check(op: &OpIR) -> Option<[u32; 2]> {
    let check = [place(Some(op.value?))?, place(op.source_line)?];
    (*op == check_operation(check)).then_some(check)
}

impl LibraryWriter {
    fn words(&mut self, section: Section, words: &[u32]) {
        let bytes = words.iter().flat_map(|word| word.to_le_bytes());
        self.sections[section as usize].extend(bytes);
    }

    fn len(&self, section: Section, words: usize) -> Result<u32, String> {
        narrow(self.sections[section as usize].len() / (4 * words))
    }

    fn text(&mut self, text: &str) -> Result<u32, String> {
        if let Some(index) = self.texts.get(text) {
            return Ok(*index);
        }
        let index = narrow(self.texts.len())?;
        self.sections[Section::Texts as usize].extend(text.as_bytes());
        let end = narrow(self.sections[Section::Texts as usize].len())?;
        self.words(Section::TextEnds, &[end]);
        self.texts.insert(text.into(), index);
        Ok(index)
    }

    fn some_text(&mut self, text: Option<String>) -> Result<u32, String> {
        text.map_or(Ok(0), |text| Ok(self.text(&text)? + 1))
    }

    fn record(&mut self, value: &impl serde::Serialize) -> Result<u32, String> {
        let bytes = rmp_serde::to_vec_named(value).map_err(|error| error.to_string())?;
        if let Some(index) = self.records.get(&*bytes) {
            return Ok(*index);
        }
        let index = narrow(self.records.len())?;
        self.sections[Section::Records as usize].extend(&bytes);
        let end = narrow(self.sections[Section::Records as usize].len())?;
        self.words(Section::RecordEnds, &[end]);
        self.records.insert(bytes.into(), index);
        Ok(index)
    }

    /// Each field goes to its column. A field without one stays in the record.
    fn row(
        &mut self,
        op: &OpIR,
        location: Option<u32>,
        check: Option<[u32; 2]>,
    ) -> Result<(), String> {
        let mut rest = op.clone();
        let mut row = Row {
            kind: op.kind as u32,
            text: self.some_text(rest.s_value.take())?,
            out: self.some_text(rest.out.take())?,
            ..Row::default()
        };
        if let Some(value) = rest.value.take() {
            row.flags |= HAS_VALUE;
            row.value = if let Ok(value) = i32::try_from(value) {
                value.cast_unsigned()
            } else {
                row.flags |= WIDE_VALUE;
                let index = self.len(Section::Wide, 2)?;
                let value = value.cast_unsigned();
                self.words(Section::Wide, &[value as u32, (value >> 32) as u32]);
                index
            };
        }
        if (rest.args.as_ref()).is_some_and(|args| args.len() <= usize::from(u16::MAX)) {
            let args = rest.args.take().unwrap_or_default();
            row.flags |= HAS_OPERANDS;
            row.operands = args.len() as u32;
            for arg in &args {
                let text = self.text(arg)?;
                self.words(Section::Operands, &[text]);
            }
        }
        if let Some(place) = position(&rest) {
            set_position(&mut rest, [NONE; 3]);
            let [line, column, end] = place;
            let place = [line, column, end, location.unwrap_or(NONE)];
            if place != [NONE; 4] {
                let next = narrow(self.positions.len())?;
                let index = *self.positions.entry(place).or_insert(next);
                if index == next {
                    self.words(Section::Positions, &place);
                }
                row.position = index + 1;
            }
        }
        if let Some(hint) = rest.type_hint.take() {
            let hint = self.text(&hint)?;
            let next = narrow(self.hints.len())?;
            let index = *self.hints.entry(hint).or_insert(next);
            if index == next {
                self.words(Section::Hints, &[hint]);
            }
            row.hint = index + 1;
            if row.hint > u32::from(u16::MAX) {
                return Err("a lowered library has too many type hints".to_owned());
            }
        }
        if let Some(check) = check {
            let next = narrow(self.checks.len())?;
            let index = *self.checks.entry(check).or_insert(next);
            if index == next {
                self.words(Section::Checks, &check);
            }
            row.check = index + 1;
        }
        if rest != OpIR::new(op.kind) {
            row.record = self.record(&rest)? + 1;
            self.size.recorded_rows += 1;
        }
        self.words(Section::Rows, &row.words());
        Ok(())
    }

    fn body(&mut self, function: &FunctionIR, uses: &ProgramUses) -> Result<(), String> {
        let header = self.record(&function.declaration())?;
        let rows = self.len(Section::Rows, ROW_WORDS)?;
        let operands = self.len(Section::Operands, 1)?;
        let mut rest = function.ops.as_slice();
        while let Some((first, tail)) = rest.split_first() {
            let next = tail.first();
            let location = next.and_then(|next| Some((next, as_location(first, next)?)));
            let (op, tail, location) = match location {
                Some((op, location)) => (op, &tail[1..], Some(location)),
                None => (first, tail, None),
            };
            let check = tail.first().and_then(as_check);
            self.row(op, location, check)?;
            rest = &tail[usize::from(check.is_some())..];
        }
        let creations = self.len(Section::Creations, 1)?;
        for creation in uses.publications().creations() {
            let creation = creation.map_or(Ok(NONE), narrow)?;
            self.words(Section::Creations, &[creation]);
        }
        let loads = self.len(Section::Loads, 2)?;
        for load in uses.builtin_loads() {
            let index = narrow(load.index)?;
            self.words(Section::Loads, &[index, load.identity as u32]);
        }
        let body = [
            header,
            rows,
            self.len(Section::Rows, ROW_WORDS)?,
            operands,
            narrow(function.ops.len())?,
            creations,
            self.len(Section::Creations, 1)?,
            loads,
            self.len(Section::Loads, 2)?,
        ];
        self.words(Section::Bodies, &body);
        self.size.operations += function.ops.len();
        Ok(())
    }

    /// Add one module, read it back and compare it with what came in. A file
    /// that says something else than the lowering is never complete.
    pub fn module(
        &mut self,
        name: &str,
        filename: &str,
        builtin: bool,
        module: &LibraryModule,
    ) -> Result<(), String> {
        let globals = self.len(Section::Globals, 1)?;
        for global in &module.globals {
            let global = self.text(global)?;
            self.words(Section::Globals, &[global]);
        }
        let bodies = self.len(Section::Bodies, BODY_WORDS)?;
        let CompilerBodies {
            functions,
            uses,
            callables,
        } = &module.bodies;
        for (function, uses) in functions.iter().zip(uses) {
            self.body(function, uses)?;
        }
        let row = [
            self.text(name)?,
            self.text(&module.symbol)?,
            self.text(filename)?,
            u32::from(builtin),
            globals,
            self.len(Section::Globals, 1)?,
            bodies,
            self.len(Section::Bodies, BODY_WORDS)?,
        ];
        let read = self.view().module(&row).ok_or_else(|| damaged(name))?;
        let same = read.symbol == module.symbol
            && read.globals == module.globals
            && read.bodies.uses == *uses
            && read.bodies.callables == *callables
            && read.bodies.functions.len() == functions.len()
            && (read.bodies.functions.iter().zip(functions)).all(|(read, function)| {
                read.ops == function.ops
                    && rmp_serde::to_vec_named(&read.declaration()).ok()
                        == rmp_serde::to_vec_named(&function.declaration()).ok()
            });
        if !same {
            return Err(format!("the lowered library changes the module `{name}`"));
        }
        self.names.push((name.to_owned(), row));
        Ok(())
    }

    fn view(&self) -> View<'_> {
        View(std::array::from_fn(|index| self.sections[index].as_slice()))
    }

    /// Write the file of `identity`, which names each input of the lowering.
    pub fn finish(
        mut self,
        identity: &[u8; IDENTITY_BYTES],
        output: &mut impl Write,
    ) -> io::Result<LibrarySize> {
        let mut modules = std::mem::take(&mut self.names);
        modules.sort_unstable();
        for (_, row) in &modules {
            self.words(Section::Modules, row);
        }
        output.write_all(&MAGIC)?;
        output.write_all(identity)?;
        for section in &self.sections {
            output.write_all(&(section.len() as u64).to_le_bytes())?;
        }
        for section in &self.sections {
            output.write_all(section)?;
        }
        let bytes = self.sections.iter().map(Vec::len).sum::<usize>();
        let count =
            |section: Section, words: usize| self.sections[section as usize].len() / (4 * words);
        Ok(LibrarySize {
            modules: modules.len(),
            functions: count(Section::Bodies, BODY_WORDS),
            rows: count(Section::Rows, ROW_WORDS),
            operands: count(Section::Operands, 1),
            texts: self.texts.len(),
            positions: self.positions.len(),
            checks: self.checks.len(),
            records: self.records.len(),
            bytes: HEADER_BYTES + bytes,
            ..self.size
        })
    }
}

fn damaged(name: &str) -> String {
    format!("the lowered library is damaged at the module `{name}`")
}

/// A complete file, mapped or in memory.
pub struct Library<B> {
    bytes: B,
    sections: [Range<usize>; SECTIONS],
}

impl<B: Deref<Target = [u8]>> Library<B> {
    /// Admit the file of `identity`. Any other one is an error: the caller
    /// names the file by the step that made it, so it is the wrong product.
    pub fn open(bytes: B, identity: &[u8; IDENTITY_BYTES]) -> Result<Self, String> {
        let header = (bytes.strip_prefix(&MAGIC))
            .ok_or("the file is not a lowered library of this format")?;
        let sizes = (header.strip_prefix(identity))
            .ok_or("the lowered library is of another compiler, target or Python")?;
        let mut end = HEADER_BYTES;
        let mut sections = [const { 0..0 }; SECTIONS];
        for (section, size) in sections.iter_mut().zip(sizes.chunks_exact(8)) {
            let size = u64::from_le_bytes(size.try_into().expect("eight bytes"));
            let start = end;
            end = (usize::try_from(size).ok())
                .and_then(|size| start.checked_add(size))
                .ok_or("the lowered library has a section without an end")?;
            *section = start..end;
        }
        if end != bytes.len() {
            return Err("the lowered library is not complete".to_owned());
        }
        Ok(Self { bytes, sections })
    }

    fn view(&self) -> View<'_> {
        View(std::array::from_fn(|index| {
            &self.bytes[self.sections[index].clone()]
        }))
    }

    /// The module `name`, or `None` if the library has none. `filename` and
    /// `builtin` are inputs of the lowering that the build chooses again.
    pub fn module(
        &self,
        name: &str,
        filename: &str,
        builtin: bool,
    ) -> Result<Option<LibraryModule>, String> {
        let view = self.view();
        let (mut low, mut high) = (
            0,
            view.0[Section::Modules as usize].len() / (4 * MODULE_WORDS),
        );
        while low < high {
            let middle = low + (high - low) / 2;
            let row = view.row::<MODULE_WORDS>(Section::Modules, middle);
            let row = row.ok_or_else(|| damaged(name))?;
            let found = view.text(row[0]).ok_or_else(|| damaged(name))?;
            match found.cmp(name) {
                std::cmp::Ordering::Less => low = middle + 1,
                std::cmp::Ordering::Greater => high = middle,
                std::cmp::Ordering::Equal => {
                    if view.text(row[2]) != Some(filename) || row[3] != u32::from(builtin) {
                        return Err(format!(
                            "the lowered library has the module `{name}` of another place"
                        ));
                    }
                    return view.module(&row).map(Some).ok_or_else(|| damaged(name));
                }
            }
        }
        Ok(None)
    }
}

/// The sections of a complete file, or of one that a writer still fills. Each
/// read stays inside its section, and an index without an entry gives `None`.
struct View<'a>([&'a [u8]; SECTIONS]);

impl<'a> View<'a> {
    fn row<const WORDS: usize>(&self, section: Section, index: usize) -> Option<[u32; WORDS]> {
        let size = 4 * WORDS;
        let start = index.checked_mul(size)?;
        let bytes = self.0[section as usize].get(start..start.checked_add(size)?)?;
        let mut words = bytes.chunks_exact(4);
        Some(std::array::from_fn(|_| {
            let word = words.next().expect("the row has its size");
            u32::from_le_bytes(word.try_into().expect("four bytes"))
        }))
    }

    fn rows<const WORDS: usize>(
        &self,
        section: Section,
        [start, end]: [u32; 2],
    ) -> impl Iterator<Item = Option<[u32; WORDS]>> {
        (start as usize..end as usize).map(move |index| self.row(section, index))
    }

    /// Entry `index` of a section whose ends are in another one.
    fn entry(&self, section: Section, ends: Section, index: u32) -> Option<&'a [u8]> {
        let index = index as usize;
        let start = match index.checked_sub(1) {
            Some(before) => self.row::<1>(ends, before)?[0],
            None => 0,
        };
        let [end] = self.row::<1>(ends, index)?;
        self.0[section as usize].get(start as usize..end as usize)
    }

    fn text(&self, index: u32) -> Option<&'a str> {
        std::str::from_utf8(self.entry(Section::Texts, Section::TextEnds, index)?).ok()
    }

    /// Outer `None`: the file is damaged.
    fn some_text(&self, index: u32) -> Option<Option<String>> {
        match index.checked_sub(1) {
            Some(index) => Some(Some(self.text(index)?.to_owned())),
            None => Some(None),
        }
    }

    fn record<T: serde::de::DeserializeOwned>(&self, index: u32) -> Option<T> {
        let bytes = self.entry(Section::Records, Section::RecordEnds, index)?;
        rmp_serde::from_slice(bytes).ok()
    }

    fn operation(&self, row: Row, operands: &mut u32, ops: &mut Vec<OpIR>) -> Option<()> {
        let mut op = match row.record.checked_sub(1) {
            Some(record) => self.record(record)?,
            None => OpIR::new(*OpKind::ALL.get(row.kind as usize)?),
        };
        if row.flags & HAS_VALUE != 0 {
            op.value = Some(if row.flags & WIDE_VALUE != 0 {
                let [low, high] = self.row(Section::Wide, row.value as usize)?;
                (u64::from(low) | u64::from(high) << 32).cast_signed()
            } else {
                i64::from(row.value.cast_signed())
            });
        }
        if row.flags & HAS_OPERANDS != 0 {
            let end = operands.checked_add(row.operands)?;
            let mut args = Vec::with_capacity(row.operands as usize);
            for text in self.rows::<1>(Section::Operands, [*operands, end]) {
                args.push(self.text(text?[0])?.to_owned());
            }
            op.args = Some(args);
            *operands = end;
        }
        op.s_value = self.some_text(row.text)?;
        op.out = self.some_text(row.out)?;
        if let Some(hint) = row.hint.checked_sub(1) {
            let [hint] = self.row(Section::Hints, hint as usize)?;
            op.type_hint = Some(self.text(hint)?.to_owned());
        }
        if let Some(position) = row.position.checked_sub(1) {
            let [line, column, end, location] = self.row(Section::Positions, position as usize)?;
            let position = [line, column, end];
            if location != NONE {
                ops.push(location_operation(location, position));
            }
            set_position(&mut op, position);
        }
        ops.push(op);
        if let Some(check) = row.check.checked_sub(1) {
            ops.push(check_operation(self.row(Section::Checks, check as usize)?));
        }
        Some(())
    }

    fn body(&self, index: u32) -> Option<(FunctionIR, ProgramUses)> {
        let [
            header,
            row_start,
            row_end,
            mut operands,
            operations,
            creation_start,
            creation_end,
            load_start,
            load_end,
        ] = self.row::<BODY_WORDS>(Section::Bodies, index as usize)?;
        let mut function: FunctionIR = self.record(header)?;
        // The rows in the file bound the count, so a damaged one asks for no
        // more memory than they fill.
        let rows = row_end.checked_sub(row_start)? as usize;
        let operations = operations as usize;
        let held = self.0[Section::Rows as usize].len() / (4 * ROW_WORDS);
        if row_end as usize > held || operations > 3 * rows {
            return None;
        }
        function.ops.reserve_exact(operations);
        for row in self.rows(Section::Rows, [row_start, row_end]) {
            self.operation(Row::read(row?), &mut operands, &mut function.ops)?;
        }
        if function.ops.len() != operations {
            return None;
        }
        let creations = self
            .rows::<1>(Section::Creations, [creation_start, creation_end])
            .map(|row| row.map(|[index]| (index != NONE).then_some(index as usize)))
            .collect::<Option<Vec<_>>>()?;
        let loads = self
            .rows(Section::Loads, [load_start, load_end])
            .map(|row| {
                let [index, identity] = row?;
                let index = index as usize;
                let op = function.ops.get(index)?;
                (op.kind == OpKind::ModuleGetGlobal).then_some(())?;
                Some(BuiltinLoad {
                    index,
                    identity: *PythonIdentity::ALL.get(identity as usize)?,
                })
            })
            .collect::<Option<Vec<_>>>()?;
        let publications = FunctionCellPublications::proven(&function, creations.into_iter());
        let uses = ProgramUses::with(&function, publications, loads);
        Some((function, uses))
    }

    fn module(&self, row: &[u32; MODULE_WORDS]) -> Option<LibraryModule> {
        let [
            _,
            symbol,
            _,
            _,
            global_start,
            global_end,
            body_start,
            body_end,
        ] = *row;
        let globals = self
            .rows::<1>(Section::Globals, [global_start, global_end])
            .map(|global| Some(self.text(global?[0])?.to_owned()))
            .collect::<Option<_>>()?;
        let mut bodies = CompilerBodies::default();
        for index in body_start..body_end {
            let (function, uses) = self.body(index)?;
            (bodies.callables).push(super::FunctionCallableFacts::of(&function));
            bodies.functions.push(function);
            bodies.uses.push(uses);
        }
        Some(LibraryModule {
            symbol: self.text(symbol)?.to_owned(),
            globals,
            bodies,
        })
    }
}

#[cfg(test)]
mod tests;
