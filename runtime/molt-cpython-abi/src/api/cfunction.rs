//! The C method calling-convention authority shared by ABI objects and runtime closures.
//!
//! Inputs preserve their public carrier: an existing tuple/dictionary, or a
//! borrowed vectorcall span. Only vector ingress to tuple-based conventions
//! allocates argument containers. Callers own the input views and validate/translate the
//! returned C result at their execution boundary.

use crate::abi_types::{
    METH_CLASS, METH_COEXIST, METH_FASTCALL, METH_KEYWORDS, METH_METHOD, METH_NOARGS, METH_O,
    METH_STATIC, METH_VARARGS, Py_ssize_t, PyCFunction, PyCFunctionFast,
    PyCFunctionFastWithKeywords, PyCFunctionWithKeywords, PyCMethod, PyObject, PyTypeObject,
};
use crate::hooks::ForeignExecutionGuard;
use std::os::raw::c_int;
use std::ptr;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CFunctionConvention {
    NoArgs,
    OneObject,
    VarArgs,
    VarArgsKeywords,
    FastCall,
    FastCallKeywords,
    Method,
}

/// Pure admission shared by C entry transport and promoted fixed module functions.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CFunctionArgumentError {
    NoKeywords,
    NoArguments { given: usize },
    OneArgument { given: usize },
}

impl CFunctionArgumentError {
    pub fn message(self, name: &[u8]) -> Vec<u8> {
        let suffix = match self {
            Self::NoKeywords => "() takes no keyword arguments".to_owned(),
            Self::NoArguments { given } => format!("() takes no arguments ({given} given)"),
            Self::OneArgument { given } => format!("() takes exactly one argument ({given} given)"),
        };
        [name, suffix.as_bytes()].concat()
    }
}

pub struct VectorcallArguments<'a> {
    pub values: &'a [*mut PyObject],
    pub positional_count: usize,
    pub kwnames: *mut PyObject,
}

/// A dictionary call and a vectorcall have different observable contracts.
/// Mapping ingress is used only by tuple-based C conventions and preserves the
/// caller's containers; vector ingress constructs them only when required.
pub enum CFunctionArguments<'a> {
    Mapping {
        positional: *mut PyObject,
        keywords: *mut PyObject,
    },
    Vector(VectorcallArguments<'a>),
}

impl CFunctionConvention {
    pub fn from_flags(flags: c_int) -> Option<Self> {
        if flags & (METH_CLASS | METH_STATIC) == (METH_CLASS | METH_STATIC) {
            return None;
        }
        let convention = flags & !(METH_CLASS | METH_STATIC | METH_COEXIST);
        match convention {
            METH_NOARGS => Some(Self::NoArgs),
            METH_O => Some(Self::OneObject),
            METH_VARARGS => Some(Self::VarArgs),
            METH_FASTCALL => Some(Self::FastCall),
            value if value == METH_VARARGS | METH_KEYWORDS => Some(Self::VarArgsKeywords),
            value if value == METH_FASTCALL | METH_KEYWORDS => Some(Self::FastCallKeywords),
            value if value == METH_METHOD | METH_FASTCALL | METH_KEYWORDS => Some(Self::Method),
            _ => None,
        }
    }

    /// An explicit fixed positional declaration, independent of executable identity.
    pub fn from_fixed_positional_count(count: u64) -> Option<Self> {
        match count {
            0 => Some(Self::NoArgs),
            1 => Some(Self::OneObject),
            _ => None,
        }
    }

    pub fn argument_error(
        self,
        positional: usize,
        keywords: usize,
    ) -> Option<CFunctionArgumentError> {
        if keywords != 0
            && !matches!(
                self,
                Self::VarArgsKeywords | Self::FastCallKeywords | Self::Method
            )
        {
            return Some(CFunctionArgumentError::NoKeywords);
        }
        match self {
            Self::NoArgs if positional != 0 => {
                Some(CFunctionArgumentError::NoArguments { given: positional })
            }
            Self::OneObject if positional != 1 => {
                Some(CFunctionArgumentError::OneArgument { given: positional })
            }
            _ => None,
        }
    }

    pub fn arity(self) -> u64 {
        u64::from(self == Self::OneObject)
    }

    pub fn is_variadic(self) -> bool {
        !matches!(self, Self::NoArgs | Self::OneObject)
    }

    pub fn uses_tuple_arguments(self) -> bool {
        matches!(self, Self::VarArgs | Self::VarArgsKeywords)
    }

    /// Invoke a validated C method target without duplicating convention policy.
    ///
    /// # Safety
    /// The target must have the signature selected by `self`. All objects in
    /// the chosen carrier, `self_obj`, and `defining_class` must remain alive
    /// through reentry. Vector values contain positional then keyword values;
    /// names are NULL or a tuple of unique strings. Mapping input contains a
    /// positional tuple and NULL or the caller's actual keyword dictionary.
    pub unsafe fn invoke(
        self,
        meth_target: *const (),
        self_obj: *mut PyObject,
        defining_class: *mut PyTypeObject,
        arguments: CFunctionArguments<'_>,
        name: impl Fn() -> String,
    ) -> *mut PyObject {
        let _foreign = ForeignExecutionGuard::capture();
        unsafe { self.invoke_target(meth_target, self_obj, defining_class, arguments, name) }
    }

    /// Invoke using the ingress's execution custody, checking it before and after the call.
    ///
    /// # Safety
    /// The requirements of `invoke` apply. The guard must be the current
    /// ingress's capture and remain live through completion and cleanup.
    #[doc(hidden)]
    pub unsafe fn invoke_with_custody(
        self,
        custody: &ForeignExecutionGuard,
        meth_target: *const (),
        self_obj: *mut PyObject,
        defining_class: *mut PyTypeObject,
        arguments: CFunctionArguments<'_>,
        name: impl Fn() -> String,
    ) -> *mut PyObject {
        custody.validate();
        let result =
            unsafe { self.invoke_target(meth_target, self_obj, defining_class, arguments, name) };
        custody.validate();
        result
    }

    unsafe fn invoke_target(
        self,
        meth_target: *const (),
        self_obj: *mut PyObject,
        defining_class: *mut PyTypeObject,
        arguments: CFunctionArguments<'_>,
        name: impl Fn() -> String,
    ) -> *mut PyObject {
        if meth_target.is_null() || (self == Self::Method) == defining_class.is_null() {
            unsafe { crate::api::errors::PyErr_BadInternalCall() };
            return ptr::null_mut();
        }
        let arguments = match arguments {
            CFunctionArguments::Mapping {
                positional,
                keywords,
            } => {
                if !self.uses_tuple_arguments() {
                    unsafe { crate::api::errors::PyErr_BadInternalCall() };
                    return ptr::null_mut();
                }
                if unsafe { crate::api::sequences::PyTuple_Size(positional) } < 0 {
                    return ptr::null_mut();
                }
                let count = if keywords.is_null() {
                    0
                } else {
                    unsafe { crate::api::mapping::PyDict_Size(keywords) }
                };
                if count < 0 {
                    return ptr::null_mut();
                }
                if let Some(error) = self.argument_error(0, count as usize) {
                    return unsafe { type_error(error.message(name().as_bytes())) };
                }
                return unsafe {
                    if self == Self::VarArgs {
                        let call: PyCFunction = std::mem::transmute(meth_target);
                        call(self_obj, positional)
                    } else {
                        let call: PyCFunctionWithKeywords = std::mem::transmute(meth_target);
                        call(self_obj, positional, keywords)
                    }
                };
            }
            CFunctionArguments::Vector(arguments) => arguments,
        };
        let VectorcallArguments {
            values: args,
            positional_count,
            kwnames,
        } = arguments;
        let Some(keyword_count) = (unsafe { validate_arguments(args, positional_count, kwnames) })
        else {
            return ptr::null_mut();
        };
        if let Some(error) = self.argument_error(positional_count, keyword_count) {
            return unsafe { type_error(error.message(name().as_bytes())) };
        }
        let args_ptr = if args.is_empty() {
            ptr::null()
        } else {
            args.as_ptr()
        };
        // An empty names tuple is semantically no keywords, on every path.
        let names = if keyword_count == 0 {
            ptr::null_mut()
        } else {
            kwnames
        };
        unsafe {
            match self {
                Self::NoArgs => {
                    let call: PyCFunction = std::mem::transmute(meth_target);
                    call(self_obj, ptr::null_mut())
                }
                Self::OneObject => {
                    let call: PyCFunction = std::mem::transmute(meth_target);
                    call(self_obj, args[0])
                }
                Self::VarArgs | Self::VarArgsKeywords => {
                    let Some(packed) =
                        TupleDictArguments::from_vector(args, positional_count, names)
                    else {
                        return ptr::null_mut();
                    };
                    if self == Self::VarArgs {
                        let call: PyCFunction = std::mem::transmute(meth_target);
                        call(self_obj, packed.tuple)
                    } else {
                        let call: PyCFunctionWithKeywords = std::mem::transmute(meth_target);
                        call(self_obj, packed.tuple, packed.dict)
                    }
                }
                Self::FastCall => {
                    let call: PyCFunctionFast = std::mem::transmute(meth_target);
                    call(self_obj, args_ptr, positional_count as Py_ssize_t)
                }
                Self::FastCallKeywords => {
                    let call: PyCFunctionFastWithKeywords = std::mem::transmute(meth_target);
                    call(self_obj, args_ptr, positional_count as Py_ssize_t, names)
                }
                Self::Method => {
                    let call: PyCMethod = std::mem::transmute(meth_target);
                    call(
                        self_obj,
                        defining_class,
                        args_ptr,
                        positional_count as Py_ssize_t,
                        names,
                    )
                }
            }
        }
    }
}

unsafe fn type_error(message: impl AsRef<[u8]>) -> *mut PyObject {
    if let Ok(message) = std::ffi::CString::new(message.as_ref()) {
        unsafe {
            crate::api::errors::PyErr_SetString(
                (&raw mut crate::abi_types::PyExc_TypeError).cast(),
                message.as_ptr(),
            );
        }
    } else {
        unsafe { crate::api::errors::PyErr_BadInternalCall() };
    }
    ptr::null_mut()
}

pub(crate) unsafe fn keyword_count(kwnames: *mut PyObject) -> Option<usize> {
    if kwnames.is_null() {
        return Some(0);
    }
    let count = unsafe { crate::api::sequences::PyTuple_Size(kwnames) };
    usize::try_from(count).ok()
}

unsafe fn validate_arguments(
    args: &[*mut PyObject],
    positional_count: usize,
    kwnames: *mut PyObject,
) -> Option<usize> {
    let count = unsafe { keyword_count(kwnames) }?;
    if positional_count.checked_add(count) != Some(args.len())
        || positional_count > Py_ssize_t::MAX as usize
        || args.iter().any(|arg| arg.is_null())
    {
        unsafe { crate::api::errors::PyErr_BadInternalCall() };
        return None;
    }
    for index in 0..count {
        let key = unsafe { crate::api::sequences::PyTuple_GetItem(kwnames, index as Py_ssize_t) };
        if key.is_null() {
            return None;
        }
        if unsafe { crate::api::strings::PyUnicode_Check(key) } == 0 {
            unsafe { type_error("keywords must be strings") };
            return None;
        }
    }
    Some(count)
}

/// The sole vector-to-tuple/dict adapter, also used by generic tp_call fallback.
pub(crate) struct TupleDictArguments {
    custody: crate::hooks::ForeignExecutionGuard,
    pub tuple: *mut PyObject,
    pub dict: *mut PyObject,
}

impl TupleDictArguments {
    pub(crate) unsafe fn from_vector(
        args: &[*mut PyObject],
        positional_count: usize,
        kwnames: *mut PyObject,
    ) -> Option<Self> {
        let count = unsafe { validate_arguments(args, positional_count, kwnames) }?;
        let tuple = unsafe { crate::api::sequences::native_call_args(&args[..positional_count]) };
        if tuple.is_null() {
            return None;
        }
        let mut packed = Self {
            custody: crate::hooks::ForeignExecutionGuard::capture(),
            tuple,
            dict: ptr::null_mut(),
        };
        if count != 0 {
            packed.dict = unsafe { crate::api::mapping::PyDict_New() };
            if packed.dict.is_null() {
                return None;
            }
            for index in 0..count {
                let key =
                    unsafe { crate::api::sequences::PyTuple_GetItem(kwnames, index as Py_ssize_t) };
                if unsafe {
                    crate::api::mapping::PyDict_SetItem(
                        packed.dict,
                        key,
                        args[positional_count + index],
                    )
                } != 0
                {
                    return None;
                }
            }
        }
        Some(packed)
    }
}

impl Drop for TupleDictArguments {
    fn drop(&mut self) {
        self.custody.validate();
        unsafe {
            for &object in &[self.tuple, self.dict] {
                crate::api::refcount::Py_XDECREF(object);
            }
        };
    }
}
