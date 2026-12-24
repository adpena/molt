//! The refusals of `Python/getargs.c` through the C entries, on a dict call, a
//! vectorcall and a format parse. The expected texts are CPython's own.

use crate::concurrency::gil::with_gil;
use molt_cpython_abi::abi_types::{Py_ssize_t, PyObject};
use molt_cpython_abi::api::{
    errors, mapping, numbers, refcount::OwnedPyObject, sequences, strings,
};
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::ptr;

unsafe fn owned(object: *mut PyObject) -> OwnedPyObject {
    assert!(!object.is_null());
    unsafe { OwnedPyObject::from_owned(object) }
}

unsafe fn raised_text() -> String {
    unsafe {
        let raised = owned(errors::PyErr_GetRaisedException());
        let text = owned(molt_cpython_abi::api::typeobj::PyObject_Str(
            raised.as_ptr(),
        ));
        CStr::from_ptr(strings::PyUnicode_AsUTF8(text.as_ptr()))
            .to_str()
            .unwrap()
            .to_owned()
    }
}

/// `f(a, /, first, second=None)` as Argument Clinic declares it.
unsafe fn unpack(positional: usize, keywords: &[&CStr], vector: bool) -> Result<Vec<i64>, String> {
    unsafe {
        let names = [
            c"".as_ptr(),
            c"first".as_ptr(),
            c"second".as_ptr(),
            ptr::null(),
        ];
        let mut parser: errors::PyArgParser = std::mem::zeroed();
        parser.keywords = names.as_ptr();
        parser.fname = c"f".as_ptr();
        let values: Vec<_> = (0..positional + keywords.len())
            .map(|value| owned(numbers::PyLong_FromLong(value as _)))
            .collect();
        let args: Vec<_> = values.iter().map(OwnedPyObject::as_ptr).collect();
        let tuple = owned(sequences::PyTuple_New(keywords.len() as Py_ssize_t));
        let dict = owned(mapping::PyDict_New());
        for (index, keyword) in keywords.iter().enumerate() {
            let name = strings::PyUnicode_FromString(keyword.as_ptr());
            assert_eq!(
                mapping::PyDict_SetItem(dict.as_ptr(), name, args[positional + index]),
                0
            );
            assert_eq!(
                sequences::PyTuple_SetItem(tuple.as_ptr(), index as Py_ssize_t, name),
                0
            );
        }
        let (kwargs, kwnames) = if vector {
            (ptr::null_mut(), tuple.as_ptr())
        } else {
            (dict.as_ptr(), ptr::null_mut())
        };
        let mut buffer = [ptr::null_mut(); 3];
        let bound = errors::_PyArg_UnpackKeywords(
            args.as_ptr(),
            positional as Py_ssize_t,
            kwargs,
            kwnames,
            &raw mut parser,
            2,
            3,
            0,
            0,
            buffer.as_mut_ptr(),
        );
        if bound.is_null() {
            return Err(raised_text());
        }
        assert!(errors::PyErr_Occurred().is_null());
        let count = positional + keywords.len();
        Ok((0..3)
            .map(|index| {
                // CPython returns `args` itself when it had no work to do.
                if keywords.is_empty() && index >= count {
                    return -1;
                }
                match *bound.add(index) {
                    value if value.is_null() => -1,
                    value => numbers::PyLong_AsLong(value) as i64,
                }
            })
            .collect())
    }
}

/// `PyArg_ParseTupleAndKeywords(args, kwargs, "OO|O:f", {"", "first", "second"})`.
unsafe fn parse(positional: usize, keywords: &[&CStr]) -> Result<(), String> {
    unsafe { parse_as(c"OO|O:f", [c"", c"first", c"second"], positional, keywords) }
}

unsafe fn parse_as<const N: usize>(
    format: &CStr,
    names: [&CStr; N],
    positional: usize,
    keywords: &[&CStr],
) -> Result<(), String> {
    unsafe {
        let args = owned(sequences::PyTuple_New(positional as Py_ssize_t));
        for index in 0..positional {
            let value = numbers::PyLong_FromLong(index as _);
            assert_eq!(
                sequences::PyTuple_SetItem(args.as_ptr(), index as Py_ssize_t, value),
                0
            );
        }
        let dict = owned(mapping::PyDict_New());
        for keyword in keywords {
            let value = owned(numbers::PyLong_FromLong(7));
            assert_eq!(
                mapping::PyDict_SetItemString(dict.as_ptr(), keyword.as_ptr(), value.as_ptr()),
                0
            );
        }
        let mut names: Vec<*mut c_char> = names
            .iter()
            .map(|name| name.as_ptr().cast_mut())
            .chain([ptr::null_mut()])
            .collect();
        let mut outputs = [ptr::null_mut::<PyObject>(); N];
        let mut addresses = outputs
            .each_mut()
            .map(|output| ptr::from_mut(output).cast::<c_void>());
        let parsed: c_int = errors::molt_pyarg_parse_tuple_keywords_inner(
            args.as_ptr(),
            dict.as_ptr(),
            format.as_ptr(),
            names.as_mut_ptr(),
            addresses.as_mut_ptr(),
            N as c_int,
        );
        if parsed == 0 {
            Err(raised_text())
        } else {
            Ok(())
        }
    }
}

#[test]
fn c_argument_refusals_have_the_texts_and_order_of_cpython() {
    let transaction = crate::test_support::RuntimeTestTransaction::new();
    with_gil(|py| unsafe {
        let accepted: [(usize, &[&CStr], [i64; 3]); 4] = [
            (3, &[], [0, 1, 2]),
            (2, &[], [0, 1, -1]),
            (1, &[c"first"], [0, 1, -1]),
            (1, &[c"second", c"first"], [0, 2, 1]),
        ];
        let refused: [(usize, &[&CStr], &str); 8] = [
            (4, &[], "f() takes at most 3 arguments (4 given)"),
            (3, &[c"second"], "f() takes at most 3 arguments (4 given)"),
            (
                0,
                &[c"first"],
                "f() takes at least 1 positional argument (0 given)",
            ),
            (1, &[], "f() missing required argument 'first' (pos 2)"),
            (
                1,
                &[c"second"],
                "f() missing required argument 'first' (pos 2)",
            ),
            (
                2,
                &[c"first"],
                "argument for f() given by name ('first') and position (2)",
            ),
            (
                2,
                &[c"secnd"],
                "f() got an unexpected keyword argument 'secnd'. Did you mean 'second'?",
            ),
            (2, &[c"zz"], "f() got an unexpected keyword argument 'zz'"),
        ];
        transaction.with_target_python_minor(py, 15, || {
            for (positional, keywords, bound) in accepted {
                for vector in [false, true] {
                    assert_eq!(unpack(positional, keywords, vector), Ok(bound.to_vec()));
                }
                assert_eq!(parse(positional, keywords), Ok(()));
            }
            for (positional, keywords, text) in refused {
                for vector in [false, true] {
                    assert_eq!(unpack(positional, keywords, vector), Err(text.to_owned()));
                }
                assert_eq!(parse(positional, keywords), Err(text.to_owned()));
            }
            // `|` and `$` each move the bound that CPython names.
            let bounds: [(&CStr, &CStr, usize, &[&CStr], &str); 4] = [
                (
                    c"O$O:f",
                    c"a",
                    2,
                    &[],
                    "exactly 1 positional argument (2 given)",
                ),
                (
                    c"O|$O:f",
                    c"a",
                    2,
                    &[],
                    "at most 1 positional argument (2 given)",
                ),
                (
                    c"O$O:f",
                    c"",
                    0,
                    &[c"b"],
                    "exactly 1 positional argument (0 given)",
                ),
                (
                    c"OO:f",
                    c"",
                    0,
                    &[c"b"],
                    "at least 1 positional argument (0 given)",
                ),
            ];
            // A keyword parse takes the name after `:` even inside a message.
            assert_eq!(
                parse_as(c"OO;why:g", [c"a", c"b"], 1, &[]),
                Err("g() missing required argument 'b' (pos 2)".to_owned())
            );
            // A keyword parse cuts the function name at 200 and no parameter
            // name. A tuple parse cuts the function name at 150.
            let long = |length: usize| "n".repeat(length);
            let format = CString::new(format!("OO:{}", long(201))).unwrap();
            let parameter = CString::new(long(201)).unwrap();
            assert_eq!(
                parse_as(&format, [c"a", &parameter], 1, &[]),
                Err(format!(
                    "{}() missing required argument '{}' (pos 2)",
                    long(200),
                    long(201)
                ))
            );
            let empty = owned(sequences::PyTuple_New(0));
            let mut outputs = [ptr::null_mut::<PyObject>(); 2];
            let mut addresses = outputs
                .each_mut()
                .map(|output| ptr::from_mut(output).cast::<c_void>());
            assert_eq!(
                errors::molt_pyarg_parse_tuple_inner(
                    empty.as_ptr(),
                    format.as_ptr(),
                    addresses.as_mut_ptr(),
                    2,
                ),
                0
            );
            assert_eq!(
                raised_text(),
                format!("{}() takes exactly 2 arguments (0 given)", long(150))
            );
            // The first extra keyword decides, before a later key's type.
            let kwargs = owned(mapping::PyDict_New());
            let one = owned(numbers::PyLong_FromLong(1));
            for key in [
                owned(strings::PyUnicode_FromString(c"zz".as_ptr())),
                owned(numbers::PyLong_FromLong(5)),
            ] {
                assert_eq!(
                    mapping::PyDict_SetItem(kwargs.as_ptr(), key.as_ptr(), one.as_ptr()),
                    0
                );
            }
            let mut names = [
                c"a".as_ptr().cast_mut(),
                c"b".as_ptr().cast_mut(),
                ptr::null_mut(),
            ];
            assert_eq!(
                errors::molt_pyarg_parse_tuple_keywords_inner(
                    empty.as_ptr(),
                    kwargs.as_ptr(),
                    c"|OO:f".as_ptr(),
                    names.as_mut_ptr(),
                    addresses.as_mut_ptr(),
                    2,
                ),
                0
            );
            assert_eq!(raised_text(), "f() got an unexpected keyword argument 'zz'");
            // `$` without `|` makes a keyword-only parameter that is required.
            assert_eq!(parse_as(c"O$O:f", [c"a", c"b"], 1, &[c"b"]), Ok(()));
            assert_eq!(
                parse_as(c"O$O:f", [c"a", c"b"], 1, &[]),
                Err("f() missing required argument 'b' (pos 2)".to_owned())
            );
            for (format, first, positional, keywords, text) in bounds {
                assert_eq!(
                    parse_as(format, [first, c"b"], positional, keywords),
                    Err(format!("f() takes {text}"))
                );
            }
        });
        transaction.with_target_python_minor(py, 12, || {
            assert_eq!(
                parse(2, &[c"secnd"]),
                Err("'secnd' is an invalid keyword argument for f()".to_owned())
            );
        });
    });
}
