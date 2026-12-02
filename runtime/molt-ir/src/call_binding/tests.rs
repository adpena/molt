use super::*;
use ParameterSource::{PositionalDefault, Supplied, VarKeyword, VarPositional};

fn names(list: &[&str]) -> Vec<String> {
    list.iter().map(|name| (*name).to_owned()).collect()
}

fn keywords(list: &[&str]) -> KeywordNames {
    KeywordNames(names(list))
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
fn signatures_and_keyword_names_round_trip_their_attribute_encoding() {
    let mut sig = mixed();
    sig.var_positional = true;
    assert_eq!(PythonSignature::decode(&sig.encode()), Some(sig.clone()));
    let mut truncated = sig.encode();
    truncated.pop();
    assert_eq!(PythonSignature::decode(&truncated), None);
    let names = keywords(&["memo", "é"]);
    assert_eq!(KeywordNames::decode(&names.encode()), Some(names));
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
