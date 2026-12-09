use super::*;
use ParameterSource::{PositionalDefault, Supplied, VarKeyword, VarPositional};

fn names(list: &[&str]) -> Vec<String> {
    list.iter().map(|name| (*name).to_owned()).collect()
}

fn keywords(list: &[&str]) -> KeywordNames {
    KeywordNames(names(list))
}

fn bind_static_call(
    signature: &PythonSignature,
    positional: usize,
    keywords: &KeywordNames,
) -> Result<Vec<ParameterSource>, BindingRefusal<String>> {
    let mut names = TirNameInterner::default();
    let signature = signature.map_names(|name| names.intern(name));
    let arguments = keywords.map_names(|name| names.intern(name));
    super::bind_static_call(&signature, positional, &arguments.0).map_err(|reason| {
        let spelling = |name| names.resolve(name).to_owned();
        match reason {
            BindingRefusal::UnknownKeyword(name) => BindingRefusal::UnknownKeyword(spelling(name)),
            BindingRefusal::PositionalOnlyKeyword(name) => {
                BindingRefusal::PositionalOnlyKeyword(spelling(name))
            }
            BindingRefusal::Duplicate(name) => BindingRefusal::Duplicate(spelling(name)),
            BindingRefusal::Missing(name) => BindingRefusal::Missing(spelling(name)),
            BindingRefusal::Surplus => BindingRefusal::Surplus,
        }
    })
}

/// `def f(a, b, /, c, d=4, *, e, g=7)`.
fn mixed() -> PythonSignature {
    PythonSignature {
        positional: names(&["a", "b", "c", "d"]),
        positional_only: 2,
        keyword_only: names(&["e", "g"]),
        positional_defaults: 1,
        keyword_only_defaults: names(&["g"]),
        var_positional: false,
        var_keyword: false,
    }
}

/// `def two_args(x, memo)`.
fn two_args() -> PythonSignature {
    PythonSignature {
        positional: names(&["x", "memo"]),
        positional_only: 0,
        keyword_only: Vec::new(),
        positional_defaults: 0,
        keyword_only_defaults: Vec::new(),
        var_positional: false,
        var_keyword: false,
    }
}

#[test]
fn keywords_bind_in_parameter_order_whatever_their_source_order() {
    // two_args(i, memo=None): the keyword value is argument 1.
    assert_eq!(
        bind_static_call(&two_args(), 1, &keywords(&["memo"])),
        Ok(vec![Supplied(0), Supplied(1)])
    );
    // two_args(memo=None, x=i): evaluated memo first, bound x first.
    assert_eq!(
        bind_static_call(&two_args(), 0, &keywords(&["memo", "x"])),
        Ok(vec![Supplied(1), Supplied(0)])
    );
}

#[test]
fn keyword_only_parameters_bind_after_the_positional_ones() {
    // f(1, 2, 3, g=9, e=8): d takes its default; e and g swap.
    assert_eq!(
        bind_static_call(&mixed(), 3, &keywords(&["g", "e"])),
        Ok(vec![
            Supplied(0),
            Supplied(1),
            Supplied(2),
            PositionalDefault(1),
            Supplied(4),
            Supplied(3),
        ])
    );
}

#[test]
fn every_call_cpython_rejects_is_refused() {
    let sig = mixed();
    // f(1, b=2, c=3, e=5): `b` is positional-only.
    assert_eq!(
        bind_static_call(&sig, 1, &keywords(&["b", "c", "e"])),
        Err(BindingRefusal::PositionalOnlyKeyword("b".into()))
    );
    // f(1, 2, 3, c=3, e=5): `c` twice.
    assert_eq!(
        bind_static_call(&sig, 3, &keywords(&["c", "e"])),
        Err(BindingRefusal::Duplicate("c".into()))
    );
    // f(1, 2, 3, z=1, e=5): no parameter `z`.
    assert_eq!(
        bind_static_call(&sig, 3, &keywords(&["z", "e"])),
        Err(BindingRefusal::UnknownKeyword("z".into()))
    );
    // f(1, 2, e=5): `c` has no default.
    assert_eq!(
        bind_static_call(&sig, 2, &keywords(&["e"])),
        Err(BindingRefusal::Missing("c".into()))
    );
    // f(1, 2, 3, d=4): keyword-only `e` has no default.
    assert_eq!(
        bind_static_call(&sig, 3, &keywords(&["d"])),
        Err(BindingRefusal::Missing("e".into()))
    );
    // f(1, 2, 3, 4, 5, e=5): five positional values for four parameters.
    assert_eq!(
        bind_static_call(&sig, 5, &keywords(&["e"])),
        Err(BindingRefusal::Surplus)
    );
}

#[test]
fn omitted_defaults_name_live_metadata_slots() {
    // f(1, 2, 3, e=5): `g` would read `__kwdefaults__`, a mutable dict.
    assert_eq!(
        bind_static_call(&mixed(), 3, &keywords(&["e"])),
        Ok(vec![
            Supplied(0),
            Supplied(1),
            Supplied(2),
            PositionalDefault(1),
            Supplied(3),
            ParameterSource::KeywordOnlyDefault(1)
        ])
    );
}

/// `def g(a, /, b, *args, c, **kw)`.
fn variadic() -> PythonSignature {
    PythonSignature {
        positional: names(&["a", "b"]),
        positional_only: 1,
        keyword_only: names(&["c"]),
        positional_defaults: 0,
        keyword_only_defaults: Vec::new(),
        var_positional: true,
        var_keyword: true,
    }
}

#[test]
fn unmatched_keywords_collect_into_the_kwargs_dict_in_source_order() {
    // g(1, 2, z=3, c=4, y=5): entry (a, b, *args, c, **kw).
    assert_eq!(
        bind_static_call(&variadic(), 2, &keywords(&["z", "c", "y"])),
        Ok(vec![
            Supplied(0),
            Supplied(1),
            VarPositional(2..2),
            Supplied(3),
            VarKeyword(vec![2, 4]),
        ])
    );
    // g(1, b=2, a=3, c=4): positional-only `a` named by keyword lands in
    // **kw (PEP 570); every keyword-named parameter binds; empty *args.
    assert_eq!(
        bind_static_call(&variadic(), 1, &keywords(&["b", "a", "c"])),
        Ok(vec![
            Supplied(0),
            Supplied(1),
            VarPositional(1..1),
            Supplied(3),
            VarKeyword(vec![2]),
        ])
    );
}

#[test]
fn surplus_positional_arguments_collect_into_the_args_tuple() {
    // g(1, 2, 3, 4, c=5): *args = (3, 4); **kw empty.
    assert_eq!(
        bind_static_call(&variadic(), 4, &keywords(&["c"])),
        Ok(vec![
            Supplied(0),
            Supplied(1),
            VarPositional(2..4),
            Supplied(4),
            VarKeyword(Vec::new()),
        ])
    );
}

#[test]
fn variadic_callees_still_refuse_what_cpython_rejects() {
    // g(1, 2, b=3, c=4): `b` twice even with **kw.
    assert_eq!(
        bind_static_call(&variadic(), 2, &keywords(&["b", "c"])),
        Err(BindingRefusal::Duplicate("b".into()))
    );
    // g(1, 2, z=3): keyword-only `c` missing.
    assert_eq!(
        bind_static_call(&variadic(), 2, &keywords(&["z"])),
        Err(BindingRefusal::Missing("c".into()))
    );
    // two_args with **kw only: `def h(x, memo, **kw)`; h(1, 2, 3, k=4).
    let mut sig = two_args();
    sig.var_keyword = true;
    assert_eq!(
        bind_static_call(&sig, 3, &keywords(&["k"])),
        Err(BindingRefusal::Surplus)
    );
}

#[test]
fn signatures_and_keyword_names_reintern_at_the_cache_boundary() {
    use crate::function_table::FunctionRowKind;
    use crate::tir::blocks::Terminator;
    use crate::tir::function::TirFunction;
    use crate::tir::ops::OpCode;
    use crate::tir::serialize::{deserialize_tir_function, serialize_tir_function};
    use crate::tir::types::TirType;
    use crate::tir::values::ValueId;

    let mut function = TirFunction::new(
        "caller".into(),
        vec![TirType::DynBox; 3],
        TirType::DynBox,
        crate::FunctionReturnAbi::Value,
    );
    function.intern_name("unused");
    let mut signature = two_args();
    signature.positional[1] = "é".into();
    let signature = signature.map_names(|name| function.intern_name(name));
    let keyword = function.intern_name("é");
    let result = function.fresh_value();
    let mut call = TirOp::new(
        OpCode::Call,
        vec![ValueId(0), ValueId(1), ValueId(2)],
        vec![result],
    )
    .with_origin(Some(crate::OpKind::CallKeywords))
    .with_callee(crate::FunctionId(0));
    call.set_proven_target(true);
    call.set_python_signature(Some(&signature));
    call.set_keyword_names(Some(KeywordNames(vec![keyword])));
    call.set_argument_custody(&[crate::ParameterCustody::Transferred; 3]);
    let block = function.block_mut(function.entry_block);
    block.ops.push(call);
    block.terminator = Terminator::Return {
        values: vec![result],
    };
    let table = crate::FunctionTable::from_rows([("two_args", FunctionRowKind::Extern)]);
    let encoded = serialize_tir_function(&function, &table).unwrap();
    let restored = deserialize_tir_function(&encoded, &|_| Some(crate::FunctionId(0))).unwrap();
    let call = &restored.block(restored.entry_block).ops[0];
    let keywords = call.keyword_names().unwrap();
    assert_eq!(restored.names().resolve(keywords.0[0]), "é");
    assert_ne!(
        keywords.0[0], keyword,
        "the cache stores content instead of indices"
    );
    assert_eq!(
        super::bind_static_call(call.python_signature().unwrap(), 1, &keywords.0),
        Ok(vec![Supplied(0), Supplied(1)])
    );
}

#[test]
fn well_formedness_rejects_repeated_names_and_impossible_counts() {
    assert!(mixed().is_well_formed());
    let mut repeated = mixed();
    repeated.keyword_only.push("a".into());
    assert!(!repeated.is_well_formed());
    let mut counts = two_args();
    counts.positional_defaults = 3;
    assert!(!counts.is_well_formed());
    assert!(!keywords(&["x", "x"]).is_well_formed());
    assert!(!keywords(&[]).is_well_formed());
}
