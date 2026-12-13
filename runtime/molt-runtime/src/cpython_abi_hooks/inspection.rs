use crate::RuntimeName;
use crate::object::code_auxiliary::{self, CodeAuxiliary, InspectionArtifact};
use crate::object::code_layout::{CodeSlotRole, project_code_slots};
use crate::object::layout::{
    CO_VARARGS, CO_VARKEYWORDS, CodeReplaceField, CodeScopeKind, code_argcount, code_firstlineno,
    code_flags, code_kwonlyargcount, code_posonlyargcount, code_publish_declaration_metadata,
    code_publish_lexical_metadata,
};
use crate::{
    BuiltinExc, MoltObject, PyToken, TYPE_ID_BYTES, TYPE_ID_CODE, TYPE_ID_TUPLE, alloc_bytes,
    alloc_code_obj, alloc_tuple, dec_ref_bits, exception_pending, object_type_id, raise_exception,
    with_gil,
};
use molt_cpython_abi::abi_types::{
    C_CODE_FAST_ARG_KW, C_CODE_FAST_ARG_POS, C_CODE_FAST_ARG_VAR, C_CODE_FAST_CELL,
    C_CODE_FAST_FREE, C_CODE_FAST_LOCAL,
};
use molt_cpython_abi::hooks::{
    BorrowedHandleResult, CodeInspectionInput, CodeInspectionPart, CodeInspectionSnapshot,
    DecodedHandleResult, FrameInspectionPart, FrameThreadIdentity, OwnedHandleResult,
    TracebackInspection,
};

pub(super) unsafe extern "C" fn hook_frame_thread_record() -> u64 {
    crate::provenance::abi::expose_address(std::ptr::from_ref(crate::state::execution_tls()))
}

pub(super) unsafe extern "C" fn hook_frame_from_thread(
    thread: *mut molt_cpython_abi::abi_types::PyThreadState,
    origin: FrameThreadIdentity,
) -> OwnedHandleResult {
    use molt_cpython_abi::api::object::{_PyThreadState_UncheckedGet, frame_thread_identity};
    with_gil(|py| {
        if origin.runtime != crate::runtime_state(py).identity() as u64 {
            raise_exception::<()>(
                py,
                BuiltinExc::RuntimeError,
                "frame observation requires its interpreter's execution context",
            );
            return OwnedHandleResult::error();
        }
        let frames = if std::ptr::eq(thread, unsafe { _PyThreadState_UncheckedGet() }) {
            crate::builtins::frames::frame_at_depth(py, 0)
        } else {
            crate::builtins::frames::frame_from_peer(py, || {
                if frame_thread_identity(thread) != Some(origin) {
                    return None;
                }
                let tls = crate::provenance::abi::mut_ptr::<crate::state::ExecutionTls>(
                    origin.record.get(),
                )?;
                // Native frame mutations and registration retirement share this GIL.
                Some(unsafe { (*tls).frame_top.get() })
            })
        };
        match frames {
            Ok(Some(frame)) => OwnedHandleResult::ok(frame),
            Ok(None) => OwnedHandleResult::missing(),
            Err(()) => OwnedHandleResult::error(),
        }
    })
}

pub(super) unsafe extern "C" fn hook_frame_create(
    code: u64,
    globals: u64,
    locals: u64,
) -> OwnedHandleResult {
    with_gil(|py| {
        match crate::builtins::frames::frame_new_for_inspection(py, code, globals, locals) {
            Some(frame) => OwnedHandleResult::ok(frame),
            None => OwnedHandleResult::error(),
        }
    })
}

pub(super) unsafe extern "C" fn hook_frame_inspection(
    frame: u64,
    part: FrameInspectionPart,
) -> OwnedHandleResult {
    with_gil(|py| {
        let is_frame = MoltObject::from_bits(frame)
            .as_ptr()
            .is_some_and(|ptr| unsafe {
                crate::object_class_bits(ptr) == crate::builtin_classes(py).frame
            });
        if !is_frame {
            raise_exception::<()>(py, BuiltinExc::TypeError, "expected a frame");
            return OwnedHandleResult::error();
        }
        let name = match part {
            FrameInspectionPart::Code => crate::NameId::FCode,
            FrameInspectionPart::Back => crate::NameId::FBack,
            FrameInspectionPart::Builtins => crate::NameId::FBuiltins,
            FrameInspectionPart::Globals => crate::NameId::FGlobals,
            FrameInspectionPart::Locals => crate::NameId::FLocals,
            FrameInspectionPart::Line => crate::NameId::FLineno,
            FrameInspectionPart::LastInstruction => crate::NameId::FLasti,
            FrameInspectionPart::Generator => {
                return match crate::builtins::frames::locals_proxy::frame_generator_for_inspection(
                    py, frame,
                ) {
                    Ok(value) if MoltObject::from_bits(value).is_none() => {
                        OwnedHandleResult::missing()
                    }
                    Ok(value) => OwnedHandleResult::ok(value),
                    Err(()) => OwnedHandleResult::error(),
                };
            }
        };
        let name = name.bits(py);
        if name == 0 {
            return OwnedHandleResult::error();
        }
        match crate::builtins::attributes::get_attr_name(py, frame, name) {
            Ok(value)
                if part == FrameInspectionPart::Back && MoltObject::from_bits(value).is_none() =>
            {
                OwnedHandleResult::missing()
            }
            Ok(value) => OwnedHandleResult::ok(value),
            Err(()) => OwnedHandleResult::error(),
        }
    })
}

pub(super) unsafe extern "C" fn hook_traceback_create(
    frame: u64,
    previous: u64,
) -> OwnedHandleResult {
    with_gil(|py| {
        let position = |part| {
            let DecodedHandleResult::Ok(value) =
                (unsafe { hook_frame_inspection(frame, part) }).decode()
            else {
                return None;
            };
            let position = MoltObject::from_bits(value).as_int();
            dec_ref_bits(py, value);
            position
        };
        let Some(line) = position(FrameInspectionPart::Line) else {
            return OwnedHandleResult::error();
        };
        let Some(lasti) = position(FrameInspectionPart::LastInstruction) else {
            return OwnedHandleResult::error();
        };
        let previous = if previous == 0 {
            MoltObject::none().bits()
        } else {
            previous
        };
        match unsafe {
            crate::builtins::frames::alloc_traceback_obj(py, frame, line, previous, lasti)
        } {
            Some(traceback) => OwnedHandleResult::ok(traceback),
            None => OwnedHandleResult::error(),
        }
    })
}

pub(super) unsafe extern "C" fn hook_traceback_inspection(
    traceback: u64,
    out: *mut TracebackInspection,
) -> i32 {
    use crate::builtins::exceptions::ExceptionValue;
    if out.is_null() {
        return -1;
    }
    with_gil(|py| {
        let attribute = |name: crate::NameId| {
            let name = name.bits(py);
            if name == 0 {
                return Err(());
            }
            crate::builtins::attributes::get_attr_name(py, traceback, name)
                .map(|value| ExceptionValue::adopt(py, value))
        };
        let position = |name| {
            let value = attribute(name)?;
            let position = MoltObject::from_bits(value.bits())
                .as_int()
                .and_then(|value| i32::try_from(value).ok());
            position.ok_or_else(|| {
                raise_exception::<()>(
                    py,
                    BuiltinExc::OverflowError,
                    "traceback position exceeds C int",
                )
            })
        };
        let collect = || {
            let frame = attribute(crate::NameId::TbFrame)?;
            let next = attribute(crate::NameId::TbNext)?;
            let lasti = position(crate::NameId::TbLasti)?;
            let lineno = position(crate::NameId::TbLineno)?;
            let next = if MoltObject::from_bits(next.bits()).is_none() {
                0
            } else {
                next.into_bits()
            };
            Ok(TracebackInspection {
                next,
                frame: frame.into_bits(),
                lasti,
                lineno,
            })
        };
        match collect() {
            Ok(snapshot) => {
                unsafe { out.write(snapshot) };
                0
            }
            Err(()) => -1,
        }
    })
}

pub(super) unsafe extern "C" fn hook_traceback_print(traceback: u64, file: u64) -> i32 {
    with_gil(|py| crate::object::ops_sys::print_c_traceback(py, traceback, file).map_or(-1, |()| 0))
}

pub(super) unsafe extern "C" fn hook_traceback_write_next(traceback: u64, next: u64) -> i32 {
    with_gil(|py| {
        let Some(traceback) = MoltObject::from_bits(traceback).as_ptr() else {
            return -1;
        };
        let next = if next == 0 {
            MoltObject::none().bits()
        } else {
            next
        };
        match crate::object::ops_sys::traceback_store_next(py, traceback, next) {
            Ok(retired) => {
                drop(retired);
                0
            }
            Err(()) => -1,
        }
    })
}

pub(super) unsafe extern "C" fn hook_code_class() -> BorrowedHandleResult {
    with_gil(|py| BorrowedHandleResult::ok(crate::builtin_classes(py).code))
}

pub(super) unsafe extern "C" fn hook_code_adaptive_bytes(bits: u64, size: *mut usize) -> *const u8 {
    if size.is_null() {
        return std::ptr::null();
    }
    with_gil(|_| {
        let Some(code) = MoltObject::from_bits(bits)
            .as_ptr()
            .filter(|ptr| unsafe { object_type_id(*ptr) } == TYPE_ID_CODE)
        else {
            return std::ptr::null();
        };
        let Some(artifact) = (unsafe { code_auxiliary::inspection(code) }) else {
            unsafe { size.write(0) };
            return std::ptr::NonNull::<u8>::dangling().as_ptr();
        };
        let Some(bytes) = MoltObject::from_bits(artifact.bytecode).as_ptr() else {
            return std::ptr::null();
        };
        unsafe {
            size.write(crate::bytes_len(bytes));
            crate::bytes_data(bytes)
        }
    })
}

pub(super) unsafe extern "C" fn hook_code_from_metadata(
    input: *const CodeInspectionInput,
) -> OwnedHandleResult {
    let Some(input) = (unsafe { input.as_ref() }) else {
        return OwnedHandleResult::error();
    };
    with_gil(|py| {
        let ptr_of = |bits, kind| {
            MoltObject::from_bits(bits)
                .as_ptr()
                .filter(|ptr| unsafe { object_type_id(*ptr) } == kind)
        };
        let Some(locals) = ptr_of(input.varnames, TYPE_ID_TUPLE) else {
            raise_exception::<()>(py, BuiltinExc::TypeError, "code varnames must be a tuple");
            return OwnedHandleResult::error();
        };
        let Some(bytecode) = ptr_of(input.bytecode, TYPE_ID_BYTES) else {
            raise_exception::<()>(py, BuiltinExc::TypeError, "code bytecode must be bytes");
            return OwnedHandleResult::error();
        };
        if ptr_of(input.consts, TYPE_ID_TUPLE).is_none()
            || ptr_of(input.exceptiontable, TYPE_ID_BYTES).is_none()
        {
            raise_exception::<()>(
                py,
                BuiltinExc::TypeError,
                "code consts must be a tuple and the exception table must be bytes",
            );
            return OwnedHandleResult::error();
        }
        let flags = u64::from(input.flags as u32);
        let arguments = input
            .argcount
            .checked_add(input.kwonlyargcount)
            .and_then(|count| count.checked_add(i32::from(flags & CO_VARARGS != 0)))
            .and_then(|count| count.checked_add(i32::from(flags & CO_VARKEYWORDS != 0)));
        if input.posonlyargcount < 0
            || input.posonlyargcount > input.argcount
            || input.kwonlyargcount < 0
            || input.stacksize < 0
            || arguments.is_none_or(|count| count > input.nlocals)
            || usize::try_from(input.nlocals).ok() != Some(unsafe { crate::tuple_len(locals) })
            || unsafe { crate::bytes_len(bytecode) }
                % molt_cpython_abi::abi_types::C_CODE_UNIT_BYTES
                != 0
        {
            raise_exception::<()>(py, BuiltinExc::ValueError, "invalid code metadata extents");
            return OwnedHandleResult::error();
        }
        let scope = if flags & crate::object::layout::CO_OPTIMIZED != 0 {
            CodeScopeKind::Function
        } else {
            CodeScopeKind::Module
        };
        let code = alloc_code_obj(
            py,
            scope,
            input.filename,
            input.name,
            i64::from(input.firstlineno),
            input.linetable,
            input.varnames,
            input.names,
            input.argcount as u64,
            input.posonlyargcount as u64,
            input.kwonlyargcount as u64,
        );
        if code.is_null() {
            return OwnedHandleResult::error();
        }
        let bits = MoltObject::from_ptr(code).bits();
        if !unsafe { code_publish_lexical_metadata(py, code, input.freevars, input.cellvars) }
            || unsafe {
                code_publish_declaration_metadata(
                    py,
                    code,
                    input.qualname,
                    MoltObject::none().bits(),
                )
            }
            .is_err()
        {
            dec_ref_bits(py, bits);
            return OwnedHandleResult::error();
        }
        unsafe {
            code_auxiliary::publish(
                py,
                code,
                CodeAuxiliary::Inspection(InspectionArtifact {
                    bytecode: input.bytecode,
                    consts: input.consts,
                    exceptiontable: input.exceptiontable,
                    flags: input.flags,
                    stacksize: input.stacksize,
                }),
            );
        }
        OwnedHandleResult::ok(bits)
    })
}

pub(super) unsafe extern "C" fn hook_code_empty(
    filename: *const u8,
    filename_len: usize,
    name: *const u8,
    name_len: usize,
    firstlineno: i32,
) -> OwnedHandleResult {
    with_gil(|py| {
        let filename = unsafe { std::slice::from_raw_parts(filename, filename_len) };
        let name = unsafe { std::slice::from_raw_parts(name, name_len) };
        let Ok((filename, _)) =
            crate::object::ops::decode_bytes_text("utf-8", "surrogateescape", filename)
        else {
            raise_exception::<()>(py, BuiltinExc::UnicodeError, "invalid code filename");
            return OwnedHandleResult::error();
        };
        if std::str::from_utf8(name).is_err() {
            raise_exception::<()>(py, BuiltinExc::UnicodeError, "invalid code name");
            return OwnedHandleResult::error();
        }
        let filename = crate::alloc_string(py, &filename);
        if filename.is_null() {
            return OwnedHandleResult::error();
        }
        let filename = MoltObject::from_ptr(filename).bits();
        let name = crate::alloc_string(py, name);
        if name.is_null() {
            dec_ref_bits(py, filename);
            return OwnedHandleResult::error();
        }
        let name = MoltObject::from_ptr(name).bits();
        let empty = alloc_tuple(py, &[]);
        if empty.is_null() {
            dec_ref_bits(py, name);
            dec_ref_bits(py, filename);
            return OwnedHandleResult::error();
        }
        let empty = MoltObject::from_ptr(empty).bits();
        let table = alloc_bytes(py, &[]);
        if table.is_null() {
            dec_ref_bits(py, empty);
            dec_ref_bits(py, name);
            dec_ref_bits(py, filename);
            return OwnedHandleResult::error();
        }
        let table = MoltObject::from_ptr(table).bits();
        let ptr = alloc_code_obj(
            py,
            CodeScopeKind::Module,
            filename,
            name,
            i64::from(firstlineno),
            table,
            empty,
            empty,
            0,
            0,
            0,
        );
        dec_ref_bits(py, table);
        dec_ref_bits(py, empty);
        dec_ref_bits(py, name);
        dec_ref_bits(py, filename);
        if ptr.is_null() {
            OwnedHandleResult::error()
        } else {
            OwnedHandleResult::ok(MoltObject::from_ptr(ptr).bits())
        }
    })
}

pub(super) unsafe extern "C" fn hook_code_inspection(
    bits: u64,
    destination: *mut CodeInspectionSnapshot,
) -> i32 {
    if destination.is_null() {
        return -1;
    }
    with_gil(|py| {
        let Some(ptr) = MoltObject::from_bits(bits)
            .as_ptr()
            .filter(|ptr| unsafe { object_type_id(*ptr) } == TYPE_ID_CODE)
        else {
            raise_exception::<()>(py, BuiltinExc::TypeError, "expected a code object");
            return -1;
        };
        let Some(snapshot) = code_inspection(py, ptr) else {
            if !exception_pending(py) {
                raise_exception::<()>(py, BuiltinExc::SystemError, "invalid C code metadata");
            }
            return -1;
        };
        unsafe { destination.write(snapshot) };
        0
    })
}

fn code_inspection(py: &PyToken<'_>, ptr: *mut u8) -> Option<CodeInspectionSnapshot> {
    let mut roles = Vec::new();
    let layout = match unsafe {
        project_code_slots(py, ptr, |index, role| {
            if index == roles.len() {
                roles.push(role);
            } else {
                roles[index] = role;
            }
        })
    } {
        Ok(layout) => layout,
        Err(message) => {
            if !exception_pending(py) {
                raise_exception::<()>(py, BuiltinExc::SystemError, message);
            }
            return None;
        }
    };
    let flags = unsafe { code_flags(ptr) };
    let argcount = i32::try_from(unsafe { code_argcount(ptr) }).ok()?;
    let posonlyargcount = i32::try_from(unsafe { code_posonlyargcount(ptr) }).ok()?;
    let kwonlyargcount = i32::try_from(unsafe { code_kwonlyargcount(ptr) }).ok()?;
    let positional = argcount as usize;
    let pos_only = posonlyargcount as usize;
    let positional_and_keyword = positional + kwonlyargcount as usize;
    let varkw_index = positional_and_keyword + usize::from(flags & CO_VARARGS != 0);
    let mut nlocals = 0;
    let mut ncellvars = 0;
    let mut nfreevars = 0;
    let mut kinds = Vec::with_capacity(roles.len());
    for (index, role) in roles.into_iter().enumerate() {
        let (kind, local, cell, free) = match role {
            CodeSlotRole::Local => (C_CODE_FAST_LOCAL, true, false, false),
            CodeSlotRole::Cell => (C_CODE_FAST_CELL, false, true, false),
            CodeSlotRole::LocalCell => (C_CODE_FAST_LOCAL | C_CODE_FAST_CELL, true, true, false),
            CodeSlotRole::Free => (C_CODE_FAST_FREE, false, false, true),
        };
        let argument = if !local {
            0
        } else if index < pos_only {
            C_CODE_FAST_ARG_POS
        } else if index < positional {
            C_CODE_FAST_ARG_POS | C_CODE_FAST_ARG_KW
        } else if index < positional_and_keyword {
            C_CODE_FAST_ARG_KW
        } else if index == positional_and_keyword && flags & CO_VARARGS != 0 {
            C_CODE_FAST_ARG_POS | C_CODE_FAST_ARG_VAR
        } else if index == varkw_index && flags & CO_VARKEYWORDS != 0 {
            C_CODE_FAST_ARG_KW | C_CODE_FAST_ARG_VAR
        } else {
            0
        };
        nlocals += usize::from(local);
        ncellvars += usize::from(cell);
        nfreevars += usize::from(free);
        kinds.push(kind | argument);
    }
    let artifact = unsafe { code_auxiliary::inspection(ptr) };
    let scalar_flags = artifact.map_or(flags as i32, |state| state.flags);
    let firstlineno = i32::try_from(unsafe { code_firstlineno(ptr) }).ok()?;
    let nlocals = i32::try_from(nlocals).ok()?;
    let nlocalsplus = i32::try_from(layout.names.len()).ok()?;
    let ncellvars = i32::try_from(ncellvars).ok()?;
    let nfreevars = i32::try_from(nfreevars).ok()?;

    let mut objects = [0; CodeInspectionPart::METADATA.len()];
    for slot in CodeInspectionPart::METADATA {
        let value = match slot {
            CodeInspectionPart::LocalsPlusNames => {
                Some(MoltObject::from_ptr(alloc_tuple(py, &layout.names)).bits())
            }
            CodeInspectionPart::LocalsPlusKinds => {
                Some(MoltObject::from_ptr(alloc_bytes(py, &kinds)).bits())
            }
            other => unsafe { code_field(other).read(py, ptr) }.ok(),
        };
        let Some(value) = value.filter(|bits| MoltObject::from_bits(*bits).as_ptr().is_some())
        else {
            for owned in objects {
                dec_ref_bits(py, owned);
            }
            return None;
        };
        objects[slot.index()] = value;
    }
    Some(CodeInspectionSnapshot {
        objects,
        flags: scalar_flags,
        argcount,
        posonlyargcount,
        kwonlyargcount,
        firstlineno,
        stacksize: artifact.map_or(0, |state| state.stacksize),
        nlocals,
        nlocalsplus,
        ncellvars,
        nfreevars,
    })
}

fn code_field(slot: CodeInspectionPart) -> CodeReplaceField {
    match slot {
        CodeInspectionPart::Bytecode => CodeReplaceField::Code,
        CodeInspectionPart::Consts => CodeReplaceField::Consts,
        CodeInspectionPart::Names => CodeReplaceField::Names,
        CodeInspectionPart::ExceptionTable => CodeReplaceField::Exceptiontable,
        CodeInspectionPart::Filename => CodeReplaceField::Filename,
        CodeInspectionPart::Name => CodeReplaceField::Name,
        CodeInspectionPart::Qualname => CodeReplaceField::Qualname,
        CodeInspectionPart::LineTable => CodeReplaceField::Linetable,
        CodeInspectionPart::VarNames => CodeReplaceField::Varnames,
        CodeInspectionPart::CellVars => CodeReplaceField::Cellvars,
        CodeInspectionPart::FreeVars => CodeReplaceField::Freevars,
        CodeInspectionPart::LocalsPlusNames | CodeInspectionPart::LocalsPlusKinds => {
            unreachable!("localsplus fields share a separate runtime projection")
        }
    }
}

#[cfg(test)]
mod tests {
    use molt_cpython_abi::abi_types::{C_CODE_UNIT_BYTES, PyCodeObject, PyObject};
    use molt_cpython_abi::api::{object, refcount::OwnedPyObject, strings};

    #[test]
    fn c_code_inspection_retains_metadata_and_variable_tail() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        assert!(super::super::register_cpython_hooks());
        crate::with_gil_entry_nopanic!(_py, {
            unsafe {
                let empty =
                    OwnedPyObject::from_owned(molt_cpython_abi::api::sequences::PyTuple_New(0));
                let filename = OwnedPyObject::from_owned(strings::PyUnicode_FromString(
                    c"inspection.py".as_ptr(),
                ));
                let name =
                    OwnedPyObject::from_owned(strings::PyUnicode_FromString(c"inspect".as_ptr()));
                let source = [0u8, 1, 0, 2];
                let bytecode = OwnedPyObject::from_owned(strings::PyBytes_FromStringAndSize(
                    source.as_ptr().cast(),
                    source.len() as isize,
                ));
                let table =
                    OwnedPyObject::from_owned(strings::PyBytes_FromStringAndSize(c"".as_ptr(), 0));
                let code = OwnedPyObject::from_owned(
                    object::PyUnstable_Code_NewWithPosOnlyArgs(
                        0,
                        0,
                        0,
                        0,
                        3,
                        0,
                        bytecode.as_ptr(),
                        empty.as_ptr(),
                        empty.as_ptr(),
                        empty.as_ptr(),
                        empty.as_ptr(),
                        empty.as_ptr(),
                        filename.as_ptr(),
                        name.as_ptr(),
                        name.as_ptr(),
                        41,
                        table.as_ptr(),
                        table.as_ptr(),
                    )
                    .cast::<PyObject>(),
                );
                let view = code.as_ptr().cast::<PyCodeObject>();
                assert!(!view.is_null());
                assert_eq!(object::PyCode_Check(code.as_ptr()), 1);
                assert_eq!(
                    (*view).ob_base.ob_size,
                    (source.len() / C_CODE_UNIT_BYTES) as isize
                );
                assert_eq!((*view).co_firstlineno, 41);
                assert_eq!((*view).co_stacksize, 3);
                drop(bytecode);
                drop(filename);
                let file = OwnedPyObject::from_owned(object::PyCode_GetFileName(view));
                let bytes = OwnedPyObject::from_owned(object::PyCode_GetCode(view));
                assert!(!file.as_ptr().is_null());
                assert!(!bytes.as_ptr().is_null());
                let embedded = &raw const (*view).co_code_adaptive;
                let data = strings::PyBytes_AsString(bytes.as_ptr());
                let file_data = strings::PyUnicode_AsUTF8(file.as_ptr());
                assert!(!data.is_null());
                assert!(!file_data.is_null());
                assert_eq!(
                    std::slice::from_raw_parts(embedded.cast::<u8>(), source.len()),
                    source
                );
                assert_eq!(
                    std::slice::from_raw_parts(data.cast::<u8>(), source.len()),
                    source
                );
                assert_eq!(std::ffi::CStr::from_ptr(file_data), c"inspection.py");
            }
        });
    }
}
