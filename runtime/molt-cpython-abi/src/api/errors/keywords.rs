//! Keyword arguments of a C call: one lookup and one set of refusals for the
//! format parsers and for the entries that Argument Clinic output calls.

use super::*;
use crate::api::refcount::OwnedPyObject;
use crate::api::sequences::{PyTuple_Check, PyTuple_GetItem, PyTuple_Size};
use molt_lang_obj_model::argument_diagnostics::{ArgumentDiagnostics, calculate_suggestion};

fn name_text(name: &[u8]) -> String {
    crate::api::typeobj::native_name_bytes_with_precision(name, 200)
}

pub(super) fn type_error(message: &str) {
    let message = unsafe { crate::api::strings::unicode_from_python_bytes(message.as_bytes()) };
    let message = unsafe { OwnedPyObject::from_owned(message) };
    if !message.as_ptr().is_null() {
        unsafe {
            PyErr_SetObject(
                (&raw mut crate::abi_types::PyExc_TypeError).cast(),
                message.as_ptr(),
            )
        };
    }
}

/// The function that a refusal names, as C gave it.
#[derive(Clone, Copy)]
pub(super) struct CalledFunction<'a>(pub(super) Option<&'a [u8]>);

impl CalledFunction<'_> {
    /// Raise the text that `message` makes. An accepted call builds no text.
    pub(super) fn refuse(self, message: impl FnOnce(ArgumentDiagnostics<'_>) -> String) {
        self.refuse_with_precision(200, message);
    }

    /// `precision` is the C format's limit for the function name.
    pub(super) fn refuse_with_precision(
        self,
        precision: usize,
        message: impl FnOnce(ArgumentDiagnostics<'_>) -> String,
    ) {
        let function = self
            .0
            .map(|name| crate::api::typeobj::native_name_bytes_with_precision(name, precision));
        type_error(&message(ArgumentDiagnostics {
            function: function.as_deref(),
        }));
    }
}

/// The keywords of one call, borrowed from its caller.
#[derive(Clone, Copy)]
pub(super) enum CallKeywords {
    Dict(*mut PyObject),
    Vector {
        names: *mut PyObject,
        values: *const *mut PyObject,
    },
}

impl CallKeywords {
    /// `None` leaves the size error pending.
    pub(super) unsafe fn count(self) -> Option<usize> {
        let count = match self {
            Self::Dict(dict) if dict.is_null() => 0,
            Self::Dict(dict) => unsafe { crate::api::mapping::PyDict_Size(dict) },
            Self::Vector { names, .. } => unsafe { PyTuple_Size(names) },
        };
        usize::try_from(count).ok()
    }

    /// The borrowed value for a parameter, or null when the call has none.
    pub(super) unsafe fn get(
        self,
        parameter: &CStr,
    ) -> Result<*mut PyObject, crate::ErrorIndicatorSet> {
        match self {
            Self::Dict(dict) => {
                let key = unsafe { crate::api::strings::PyUnicode_FromString(parameter.as_ptr()) };
                let key = unsafe { OwnedPyObject::from_owned(key) };
                if key.as_ptr().is_null() {
                    return Err(crate::ErrorIndicatorSet);
                }
                unsafe {
                    crate::api::mapping::dict_get_with_hash(
                        dict,
                        key.as_ptr(),
                        crate::hooks::DictHashSource::Compute,
                        0,
                    )
                }
            }
            Self::Vector { names, values } => {
                let count = unsafe { self.count() }.ok_or(crate::ErrorIndicatorSet)?;
                for index in 0..count {
                    let name = unsafe { PyTuple_GetItem(names, index as Py_ssize_t) };
                    if name.is_null() {
                        return Err(crate::ErrorIndicatorSet);
                    }
                    if unsafe { crate::api::strings::unicode_bytes(name) }
                        == Some(parameter.to_bytes())
                    {
                        return Ok(unsafe { *values.add(index) });
                    }
                }
                Ok(ptr::null_mut())
            }
        }
    }

    unsafe fn names(self) -> Option<Vec<OwnedPyObject>> {
        match self {
            Self::Dict(dict) => unsafe { dict_keys(dict) },
            Self::Vector { names, .. } => (0..unsafe { self.count() }?)
                .map(|index| {
                    let name = unsafe { PyTuple_GetItem(names, index as Py_ssize_t) };
                    (!name.is_null()).then(|| unsafe { OwnedPyObject::from_borrowed(name) })
                })
                .collect(),
        }
    }

    /// Keywords are left after every parameter took its own. Name the first
    /// parameter that is given twice, then the first keyword that is unknown.
    /// Positional-only parameters have an empty name.
    pub(super) unsafe fn refuse_extra(
        self,
        function: CalledFunction<'_>,
        parameters: &[&CStr],
        positional: usize,
    ) {
        for (index, parameter) in parameters.iter().take(positional).enumerate() {
            if parameter.is_empty() {
                continue;
            }
            match unsafe { self.get(parameter) } {
                Err(crate::ErrorIndicatorSet) => return,
                Ok(value) if value.is_null() => {}
                Ok(_) => {
                    let name = parameter.to_string_lossy();
                    return function.refuse(|text| text.given_twice(&name, index + 1));
                }
            }
        }
        let Some(names) = (unsafe { self.names() }) else {
            return;
        };
        for name in names {
            let Some(bytes) = (unsafe { crate::api::strings::unicode_bytes(name.as_ptr()) }) else {
                return type_error("keywords must be strings");
            };
            if !parameters
                .iter()
                .any(|parameter| !parameter.is_empty() && parameter.to_bytes() == bytes)
            {
                return unsafe { refuse_unknown(function, parameters, name.as_ptr(), bytes) };
            }
        }
        // A callback removed the keyword that did not match.
        function.refuse(|text| text.invalid_keyword());
    }
}

unsafe fn refuse_unknown(
    function: CalledFunction<'_>,
    parameters: &[&CStr],
    keyword: *mut PyObject,
    bytes: &[u8],
) {
    let suggestion = std::str::from_utf8(bytes).ok().and_then(|name| {
        let candidates: Vec<&str> = parameters
            .iter()
            .filter(|parameter| !parameter.is_empty())
            .filter_map(|parameter| parameter.to_str().ok())
            .collect();
        calculate_suggestion(name, &candidates)
    });
    let hint = crate::hooks::target_python_version()
        .at_least(3, 13)
        .then_some(suggestion);
    // `%S`: the keyword renders itself, and its own error wins.
    let display = unsafe { OwnedPyObject::from_owned(crate::api::typeobj::PyObject_Str(keyword)) };
    let Some(display) = (unsafe { crate::api::strings::unicode_bytes(display.as_ptr()) }) else {
        return;
    };
    let function = function.0.map(name_text);
    let (before, after) = ArgumentDiagnostics {
        function: function.as_deref(),
    }
    .unexpected_keyword(hint);
    let message = [before.as_bytes(), display, after.as_bytes()].concat();
    let message = unsafe { crate::api::strings::unicode_from_python_bytes(&message) };
    let message = unsafe { OwnedPyObject::from_owned(message) };
    if !message.as_ptr().is_null() {
        unsafe {
            PyErr_SetObject(
                (&raw mut crate::abi_types::PyExc_TypeError).cast(),
                message.as_ptr(),
            )
        };
    }
}

/// Pin the keys of a dictionary, in its order. `None` leaves an error pending.
unsafe fn dict_keys(kwargs: *mut PyObject) -> Option<Vec<OwnedPyObject>> {
    if unsafe { crate::api::mapping::PyDict_Check(kwargs) } == 0 {
        unsafe { PyErr_BadInternalCall() };
        return None;
    }
    let mut keys = Vec::new();
    let mut position = 0;
    let mut key = ptr::null_mut();
    while unsafe {
        crate::api::mapping::PyDict_Next(kwargs, &raw mut position, &raw mut key, ptr::null_mut())
    } != 0
    {
        if keys.try_reserve(1).is_err() {
            unsafe { PyErr_NoMemory() };
            return None;
        }
        keys.push(unsafe { OwnedPyObject::from_borrowed(key) });
    }
    (!raised_error_pending()).then_some(keys)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyArg_ValidateKeywordArguments(kwargs: *mut PyObject) -> c_int {
    let kwargs = unsafe { OwnedPyObject::from_borrowed(kwargs) };
    let Some(keys) = (unsafe { dict_keys(kwargs.as_ptr()) }) else {
        return 0;
    };
    for key in keys {
        if unsafe { crate::api::strings::PyUnicode_Check(key.as_ptr()) } == 0 {
            type_error("keywords must be strings");
            return 0;
        }
    }
    1
}

/// CPython's `_PyArg_Parser`. Argument Clinic fills `keywords` and `fname`. The
/// bridge reads only those two and writes nothing: it compares a keyword with
/// the C names, so it needs no parsed form.
#[repr(C)]
pub struct PyArgParser {
    format: *const c_char,
    pub keywords: *const *const c_char,
    pub fname: *const c_char,
    custom_msg: *const c_char,
    once: u8,
    is_kwtuple_owned: c_int,
    pos: c_int,
    min: c_int,
    max: c_int,
    kwtuple: *mut PyObject,
    next: *mut PyArgParser,
}

/// Put each argument of a clinic function in its place. `args` itself is the
/// result when no keyword and no default needs one.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn _PyArg_UnpackKeywords(
    args: *const *mut PyObject,
    nargs: Py_ssize_t,
    kwargs: *mut PyObject,
    kwnames: *mut PyObject,
    parser: *mut PyArgParser,
    minpos: c_int,
    maxpos: c_int,
    minkw: c_int,
    varpos: c_int,
    buf: *mut *mut PyObject,
) -> *const *mut PyObject {
    let (Ok(mut nargs), Ok(minpos), Ok(maxpos), Ok(minkw)) = (
        usize::try_from(nargs),
        usize::try_from(minpos),
        usize::try_from(maxpos),
        usize::try_from(minkw),
    ) else {
        unsafe { PyErr_BadInternalCall() };
        return ptr::null();
    };
    let varpos = varpos != 0;
    let names_ok = kwnames.is_null() || unsafe { PyTuple_Check(kwnames) } != 0;
    if parser.is_null() || unsafe { (*parser).keywords.is_null() } || !names_ok {
        unsafe { PyErr_BadInternalCall() };
        return ptr::null();
    }
    let args = if args.is_null() && nargs == 0 {
        buf.cast_const()
    } else {
        args
    };
    let keywords = if kwargs.is_null() && !kwnames.is_null() {
        CallKeywords::Vector {
            names: kwnames,
            values: unsafe { args.add(nargs) },
        }
    } else {
        CallKeywords::Dict(kwargs)
    };
    let Some(mut remaining) = (unsafe { keywords.count() }) else {
        return ptr::null();
    };
    if remaining == 0 && minkw == 0 && minpos <= nargs && (varpos || nargs <= maxpos) {
        return args;
    }
    let mut parameters = Vec::new();
    unsafe {
        let mut entry = (*parser).keywords;
        while !(*entry).is_null() {
            parameters.push(CStr::from_ptr(*entry));
            entry = entry.add(1);
        }
    }
    let function = CalledFunction(unsafe {
        let name = (*parser).fname;
        (!name.is_null()).then(|| CStr::from_ptr(name).to_bytes())
    });
    let positional_only = parameters.iter().take_while(|name| name.is_empty()).count();
    let limit = parameters.len();
    if !varpos && nargs + remaining > limit {
        function.refuse(|text| text.too_many(limit, nargs, nargs + remaining));
        return ptr::null();
    }
    if !varpos && nargs > maxpos {
        let bound = if minpos < maxpos {
            "at most"
        } else {
            "exactly"
        };
        function.refuse(|text| text.positional_count(bound, maxpos, nargs));
        return ptr::null();
    }
    let required_positional = positional_only.min(minpos);
    if nargs < required_positional {
        let bound = if varpos || required_positional < maxpos {
            "at least"
        } else {
            "exactly"
        };
        function.refuse(|text| text.positional_count(bound, required_positional, nargs));
        return ptr::null();
    }
    if varpos {
        nargs = nargs.min(maxpos);
    }
    if nargs != 0 {
        unsafe { ptr::copy(args, buf, nargs) };
    }
    let required = if minkw == 0 { minpos } else { maxpos + minkw };
    for (index, parameter) in parameters
        .iter()
        .enumerate()
        .skip(nargs.max(positional_only))
    {
        let value = if remaining != 0 {
            match unsafe { keywords.get(parameter) } {
                Ok(value) => value,
                Err(crate::ErrorIndicatorSet) => return ptr::null(),
            }
        } else if index >= required {
            break;
        } else {
            ptr::null_mut()
        };
        unsafe { *buf.add(index) = value };
        if !value.is_null() {
            remaining -= 1;
        } else if index < minpos || (maxpos <= index && index < required) {
            let name = parameter.to_string_lossy();
            function.refuse(|text| text.missing(&name, index + 1));
            return ptr::null();
        }
    }
    if remaining != 0 {
        unsafe { keywords.refuse_extra(function, &parameters, nargs) };
        return ptr::null();
    }
    buf
}

/// The name of an argument's type as getargs.c prints it.
pub(super) unsafe fn argument_type_name(argument: *mut PyObject) -> String {
    let actual = if ptr::eq(argument, &raw mut crate::abi_types::Py_None) {
        b"None".as_slice()
    } else {
        let actual = unsafe { crate::api::object::Py_TYPE(argument) };
        if actual.is_null() || unsafe { (*actual).tp_name.is_null() } {
            b"<unknown>".as_slice()
        } else {
            unsafe { CStr::from_ptr((*actual).tp_name) }.to_bytes()
        }
    };
    crate::api::typeobj::native_name_bytes_with_precision(actual, 50)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _PyArg_BadArgument(
    fname: *const c_char,
    displayname: *const c_char,
    expected: *const c_char,
    argument: *mut PyObject,
) {
    let text = |text: *const c_char, precision| {
        crate::api::typeobj::native_name_bytes_with_precision(
            unsafe { CStr::from_ptr(text) }.to_bytes(),
            precision,
        )
    };
    type_error(&format!(
        "{}() {} must be {}, not {}",
        text(fname, 200),
        text(displayname, 200),
        text(expected, 50),
        unsafe { argument_type_name(argument) },
    ));
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _PyArg_CheckPositional(
    name: *const c_char,
    nargs: Py_ssize_t,
    min: Py_ssize_t,
    max: Py_ssize_t,
) -> c_int {
    let (bound, count) = if nargs < min {
        ("at least ", min)
    } else if nargs > max {
        ("at most ", max)
    } else {
        return 1;
    };
    let bound = if min == max { "" } else { bound };
    let plural = if count == 1 { "" } else { "s" };
    type_error(&if name.is_null() {
        format!("unpacked tuple should have {bound}{count} element{plural}, but has {nargs}")
    } else {
        let name = name_text(unsafe { CStr::from_ptr(name) }.to_bytes());
        format!("{name} expected {bound}{count} argument{plural}, got {nargs}")
    });
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _PyArg_NoKeywords(name: *const c_char, kwargs: *mut PyObject) -> c_int {
    if kwargs.is_null() {
        return 1;
    }
    if unsafe { crate::api::mapping::PyDict_CheckExact(kwargs) } == 0 {
        unsafe { PyErr_BadInternalCall() };
        return 0;
    }
    match unsafe { crate::api::mapping::PyDict_Size(kwargs) } {
        0 => 1,
        size => {
            if size > 0 {
                let name = name_text(unsafe { CStr::from_ptr(name) }.to_bytes());
                type_error(&format!("{name}() takes no keyword arguments"));
            }
            0
        }
    }
}
