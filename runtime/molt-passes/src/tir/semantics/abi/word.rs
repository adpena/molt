/// The result carrier is part of the primitive definition. Builders supply
/// integer instructions. Float conversion and reinterpretation are distinct.
pub enum WordResult<W, P> {
    Predicate(P),
    Integer(W),
    Boxed(W),
    FloatBits(W),
    IntToFloat(W),
    FloatSqrt(W),
}

#[inline]
pub fn generate_word<B: molt_codegen_abi::word::WordBuilder>(
    b: &mut B,
    action: molt_ir::tir::op_kinds_generated::WordOperation,
    input: B::Word,
) -> WordResult<B::Word, B::Predicate> {
    use WordResult::*;
    use molt_codegen_abi::boxed_word::{self as word, BoxTag};
    use molt_ir::tir::op_kinds_generated::WordOperation as Op;
    match action {
        Op::TestInt => Predicate(word::generate_has_tag(b, input, BoxTag::Int)),
        Op::TestBool => Predicate(word::generate_has_tag(b, input, BoxTag::Bool)),
        Op::TestFloat => Predicate(word::generate_is_float(b, input)),
        Op::ReadInt => Integer(word::generate_unbox_inline_int(b, input)),
        Op::ReadBool => Predicate(word::generate_unbox_bool(b, input)),
        Op::ReadFloat => FloatBits(input),
        Op::IntToFloat => IntToFloat(input),
        Op::FloatSqrt => FloatSqrt(input),
        Op::BoxInt => Boxed(word::generate_box_inline_int(b, input)),
        Op::None => unreachable!("missing word operation"),
    }
}
