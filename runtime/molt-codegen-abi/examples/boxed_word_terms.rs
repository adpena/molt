//! Interpret the shipping word generators as Lean bitvector expressions.
//! The independent consumer owns the required operations and their semantics.

use molt_codegen_abi::boxed_word::{
    BoxTag, generate_box_inline_int, generate_has_tag, generate_inline_int_fits, generate_is_float,
    generate_lacks_tag, generate_unbox_bool, generate_unbox_inline_int,
};
use molt_codegen_abi::word::{WordBuilder, WordComparison};

#[derive(Clone, Copy)]
struct Word(usize);
#[derive(Clone, Copy)]
struct Predicate(usize);

struct Terms(Vec<String>);

impl Terms {
    fn save(&mut self, term: String) -> usize {
        let index = self.0.len();
        self.0.push(term);
        index
    }
}

impl WordBuilder for Terms {
    type Word = Word;
    type Predicate = Predicate;

    fn constant(&mut self, value: u64) -> Word {
        Word(self.save(format!("{value}#64")))
    }

    fn and(&mut self, value: Word, mask: u64) -> Word {
        Word(self.save(format!("({} &&& {mask}#64)", self.0[value.0])))
    }

    fn or(&mut self, value: Word, bits: u64) -> Word {
        Word(self.save(format!("({} ||| {bits}#64)", self.0[value.0])))
    }

    fn shift_left(&mut self, value: Word, amount: u32) -> Word {
        assert!(amount < 64, "out-of-range machine shift");
        Word(self.save(format!("({} <<< {amount})", self.0[value.0])))
    }

    fn shift_right_arithmetic(&mut self, value: Word, amount: u32) -> Word {
        assert!(amount < 64, "out-of-range machine shift");
        Word(self.save(format!("(BitVec.sshiftRight {} {amount})", self.0[value.0])))
    }

    fn add_immediate(&mut self, value: Word, delta: i64) -> Word {
        Word(self.save(format!("({} + {}#64)", self.0[value.0], delta as u64)))
    }

    fn compare(&mut self, comparison: WordComparison, left: Word, right: Word) -> Predicate {
        let op = match comparison {
            WordComparison::Equal => "==",
            WordComparison::NotEqual => "!=",
            WordComparison::UnsignedLessThan => "<",
        };
        Predicate(self.save(format!("({} {op} {})", self.0[left.0], self.0[right.0])))
    }

    fn both(&mut self, left: Predicate, right: Predicate) -> Predicate {
        Predicate(self.save(format!("({} && {})", self.0[left.0], self.0[right.0])))
    }
}

// The same mapping drives enumeration and the exhaustive Rust match. Lean
// independently checks exhaustiveness of the emitted match on its own Tag.
macro_rules! tag_cases {
    ($($variant:ident => $name:literal),+ $(,)?) => {
        const TAGS: &[BoxTag] = &[$(BoxTag::$variant),+];
        fn tag_constructor(tag: BoxTag) -> &'static str {
            match tag { $(BoxTag::$variant => $name),+ }
        }
    };
}

tag_cases!(Int => "int", Bool => "bool", None => "none", Ptr => "ptr", Pending => "pending");

fn main() {
    let mut terms = Terms(vec!["x".into()]);
    let x = Word(0);
    println!("import MoltTIR.Runtime.BoxedWordContract");
    println!("open MoltTIR.Runtime.BoxedWordContract");
    println!("def production : Operations := {{");
    for (name, predicate) in [
        (
            "hasTag",
            generate_has_tag::<Terms> as fn(&mut Terms, Word, BoxTag) -> Predicate,
        ),
        ("lacksTag", generate_lacks_tag::<Terms>),
    ] {
        println!("  {name} := fun tag x => match tag with");
        for &tag in TAGS {
            let result = predicate(&mut terms, x, tag);
            println!("    | .{} => {}", tag_constructor(tag), terms.0[result.0]);
        }
    }
    let unpack = generate_unbox_inline_int(&mut terms, x);
    let fits = generate_inline_int_fits(&mut terms, x);
    let truth = generate_unbox_bool(&mut terms, x);
    let float = generate_is_float(&mut terms, x);
    let pack = generate_box_inline_int(&mut terms, x);
    for (name, index) in [
        ("unpack", unpack.0),
        ("fits", fits.0),
        ("truth", truth.0),
        ("isFloat", float.0),
        ("pack", pack.0),
    ] {
        println!("  {name} := fun x => {}", terms.0[index]);
    }
    println!("}}");
}
