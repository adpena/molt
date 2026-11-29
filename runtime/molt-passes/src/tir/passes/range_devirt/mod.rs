//! Range loop devirtualization pass.
//!
//! Transforms `for i in range(...)` iterator protocol into direct while-loop
//! arithmetic, eliminating:
//!   - range object heap allocation
//!   - range_iterator heap allocation
//!   - per-iteration `__next__` call + StopIteration check
//!   - boxing/unboxing of the induction variable
//!
//! Pattern matched (in TIR), by producer rather than by syntax
//! ([`super::iterator_loop::StepLoop`]):
//! ```text
//!   range_obj = CallBuiltin("range", start, stop, step)
//!   iter_val  = GetIter(range_obj)          // or its frontend carrier
//!   ...
//!   (elem, done) = IterNextUnboxed(iter_val)   // once per iteration
//!   CondBranch(done, exit, body)
//! ```
//!
//! The iterator may reach the step through copies and header arguments, and
//! the step need not sit in the header, as in a fused generator body.
//! Transformed to:
//! ```text
//!   Branch -> header(start, ...)            // every loop entry
//!   header(..., elem):
//!     ...
//!     done = Lt(elem, stop)                 // Gt for a negative step
//!     CondBranch(done, body, exit)
//!   body:
//!     ... uses elem ...
//!     next = Add(elem, step)
//!     Branch -> header(..., next)           // every latch
//! ```
//!
//! This runs early in the pipeline and records the scalar facts it synthesizes
//! directly in `TirFunction.value_types`; downstream passes and backends must
//! read those facts rather than SimpleIR transport hints.
//!
//! Admission. `range_new`'s operands are `range()`'s converted bounds, exact
//! ints by construction (the frontend converts every bound it cannot prove an
//! exact int through `operator_index`), so its own conversions are identities
//! and the induction variable is a semantic `int`. A range never changes, and
//! the step is the iterator's only consumer (`iterator_loop`, fact 4), so the
//! range object and its iterator may keep other uses (a tuple or a frame
//! binding that holds the range, a frame state that binds the hidden
//! iterator): the pass keeps them, and removes each only once nothing reads
//! it. It requires a nonzero constant step: the step's sign picks the
//! comparison, and a zero step must raise `range()`'s ValueError.

mod candidate;
mod engine;
mod transform;

#[cfg(test)]
mod tests;

pub use engine::run;
