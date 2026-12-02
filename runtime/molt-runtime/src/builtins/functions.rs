use crate::BuiltinExc;
const THIS_ENCODED: &str = concat!(
    "NoErapgvbaf sbe perngvat naq znavchyngvat P-glcr pbqrf.",
    " Gur P zbqhyr cebivqrf sbezhynf sbe qrpbqvat, rapbqvat,",
    " naq genafyngvat fcrpvsvp punenpgre rapbqvatf.",
);

use crate::audit::{AuditArgs, audit_capability_decision};
use crate::builtins::callable::is_callable_impl;
use crate::builtins::functions_re::this_build_rot13_text;
use crate::object::layout::{
    code_freevars_bits, code_name_bits, function_mutation_version, function_set_code_bits,
};
use molt_obj_model::MoltObject;
use std::collections::HashSet;
use std::fs;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};

use crate::builtins::numbers::optional_index_ssize_from_obj;
use crate::object::ops_compare::{CompareBoolOutcome, CompareOp, rich_compare_op_bool};
use crate::{
    FunctionCallAbi, PyToken, TYPE_ID_BOUND_METHOD, TYPE_ID_CODE, TYPE_ID_FUNCTION, TYPE_ID_MODULE,
    TYPE_ID_STRING, TYPE_ID_TUPLE, alloc_bound_method_obj, alloc_code_obj, alloc_dict_with_pairs,
    alloc_function_obj, alloc_list_with_capacity, alloc_string, alloc_tuple,
    bound_method_func_bits, builtin_classes, call_callable1, call_callable2, dec_ref_bits,
    dict_get_in_place, dynamic_attr_name_bits, ensure_function_code_bits, exception_pending,
    function_globals_bits, function_set_closure_bits, function_set_globals_bits,
    function_set_trampoline_ptr, inc_ref_bits, index_ssize_from_obj, int_bits_from_i64, is_truthy,
    missing_bits, module_dict_bits, molt_getattr_builtin_attached_body,
    molt_getitem_method_attached_body, molt_iter_attached_body, obj_from_bits, object_class_bits,
    object_type_id, raise_exception, string_obj_to_owned, to_i64, type_name,
};
mod compile_codeop;
mod function_abi;
pub(crate) use function_abi::explicit_bound_method_new;
pub(crate) mod native_callable;
mod opcode_payload;
mod runtime_callables_generated;
mod tokenize;

pub use compile_codeop::*;
pub use function_abi::*;
pub use native_callable::molt_native_callable_reduce;
pub use opcode_payload::*;
pub use tokenize::*;

pub(crate) use runtime_callables_generated::{
    BuiltinBindingPolicy, PYTHON_BUILTIN_FUNCTIONS, RuntimeCallable, RuntimeCallableRef,
    targets as runtime_callable_targets,
};
#[cfg(test)]
pub(crate) use runtime_callables_generated::{
    python_builtin_function_info, resolve_test_python_builtin_symbol,
};

fn enum_set_attr(
    _py: &crate::concurrency::gil::PyToken<'_>,
    target_bits: u64,
    name: &[u8],
    value_bits: u64,
) -> bool {
    let Some(name_bits) = dynamic_attr_name_bits(_py, name) else {
        return false;
    };
    let _ = crate::molt_set_attr_name_attached_body(_py, target_bits, name_bits, value_bits);
    !exception_pending(_py)
}

pub(crate) fn molt_enum_init_member_attached_body(
    _py: &crate::PyToken<'_>,
    member_bits: u64,
    name_bits: u64,
    value_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        if !enum_set_attr(_py, member_bits, b"_name_", name_bits)
            || !enum_set_attr(_py, member_bits, b"_value_", value_bits)
        {
            return MoltObject::none().bits();
        }
        MoltObject::none().bits()
    })
}

fn shlex_is_safe(s: &str) -> bool {
    s.bytes().all(|b| {
        matches!(
            b,
            b'a'..=b'z'
                | b'A'..=b'Z'
                | b'0'..=b'9'
                | b'_'
                | b'@'
                | b'%'
                | b'+'
                | b'='
                | b':'
                | b','
                | b'.'
                | b'/'
                | b'-'
        )
    })
}

fn shlex_quote_impl(input: &str) -> String {
    if input.is_empty() {
        return "''".to_string();
    }
    if shlex_is_safe(input) {
        return input.to_string();
    }
    let escaped = input.replace('\'', "'\"'\"'");
    format!("'{escaped}'")
}

pub(super) fn iterable_to_string_vec(
    _py: &crate::PyToken<'_>,
    values_bits: u64,
) -> Result<Vec<String>, u64> {
    let iter_bits = molt_iter_attached_body(_py, values_bits);
    let iterator_owner = unsafe {
        molt_runtime_core::OwnedRuntimeValue::from_owned_bits(_py.core_token(), iter_bits)
    };
    if exception_pending(_py) {
        return Err(MoltObject::none().bits());
    }
    let mut out: Vec<String> = Vec::new();
    loop {
        let Some(item_owner) =
            molt_runtime_core::iter_next_owned(_py.core_token(), &iterator_owner)
                .map_err(|_| MoltObject::none().bits())?
        else {
            break;
        };
        let item_bits = item_owner.bits();
        let Some(item) = string_obj_to_owned(obj_from_bits(item_bits)) else {
            return Err(raise_exception::<_>(
                _py,
                BuiltinExc::TypeError,
                "expected str item",
            ));
        };
        out.push(item);
    }
    Ok(out)
}

pub(super) fn alloc_string_list(_py: &crate::PyToken<'_>, values: &[String]) -> u64 {
    let mut item_bits: Vec<u64> = Vec::with_capacity(values.len());
    for value in values {
        let ptr = alloc_string(_py, value.as_bytes());
        if ptr.is_null() {
            for bits in item_bits {
                dec_ref_bits(_py, bits);
            }
            return MoltObject::none().bits();
        }
        item_bits.push(MoltObject::from_ptr(ptr).bits());
    }
    let list_ptr = alloc_list_with_capacity(_py, item_bits.as_slice(), item_bits.len());
    for bits in item_bits {
        dec_ref_bits(_py, bits);
    }
    if list_ptr.is_null() {
        MoltObject::none().bits()
    } else {
        MoltObject::from_ptr(list_ptr).bits()
    }
}

fn shlex_split_impl(
    input: &str,
    whitespace: &str,
    posix: bool,
    comments: bool,
    commenters: &str,
    _whitespace_split: bool,
    punctuation_chars: &str,
) -> Result<Vec<String>, String> {
    let mut tokens: Vec<String> = Vec::new();
    let mut buf = String::new();
    let mut quote_char: Option<char> = None;
    let mut escape = false;
    let mut it = input.chars().peekable();
    while let Some(ch) = it.next() {
        if escape {
            buf.push(ch);
            escape = false;
            continue;
        }
        if let Some(q) = quote_char {
            if ch == q {
                quote_char = None;
            } else if ch == '\\' && (q != '\'' || !posix) {
                escape = true;
            } else {
                buf.push(ch);
            }
            continue;
        }
        if comments && commenters.contains(ch) {
            while let Some(next) = it.peek() {
                if *next == '\n' || *next == '\r' {
                    break;
                }
                it.next();
            }
            if !buf.is_empty() {
                tokens.push(std::mem::take(&mut buf));
            }
            continue;
        }
        if !punctuation_chars.is_empty() && punctuation_chars.contains(ch) {
            if !buf.is_empty() {
                tokens.push(std::mem::take(&mut buf));
            }
            let mut punct = String::new();
            punct.push(ch);
            while let Some(next) = it.peek() {
                if punctuation_chars.contains(*next) {
                    punct.push(*next);
                    it.next();
                } else {
                    break;
                }
            }
            tokens.push(punct);
            continue;
        }
        if ch == '\\' {
            escape = true;
            continue;
        }
        if ch == '\'' || ch == '"' {
            quote_char = Some(ch);
            continue;
        }
        if whitespace.contains(ch) {
            if !buf.is_empty() {
                tokens.push(std::mem::take(&mut buf));
            }
            continue;
        }
        buf.push(ch);
    }
    if quote_char.is_some() {
        return Err("No closing quotation".to_string());
    }
    if escape {
        if posix {
            return Err("No escaped character".to_string());
        }
        buf.push('\\');
    }
    if !buf.is_empty() {
        tokens.push(buf);
    }
    Ok(tokens)
}

fn shlex_join_impl(parts: &[String]) -> String {
    parts
        .iter()
        .map(|item| shlex_quote_impl(item))
        .collect::<Vec<String>>()
        .join(" ")
}

fn raise_os_error_from_io(_py: &crate::PyToken<'_>, err: std::io::Error) -> u64 {
    let msg = err.to_string();
    match err.kind() {
        ErrorKind::NotFound => raise_exception::<_>(_py, BuiltinExc::FileNotFoundError, &msg),
        ErrorKind::PermissionDenied => raise_exception::<_>(_py, BuiltinExc::PermissionError, &msg),
        ErrorKind::AlreadyExists => raise_exception::<_>(_py, BuiltinExc::FileExistsError, &msg),
        ErrorKind::NotADirectory => raise_exception::<_>(_py, BuiltinExc::NotADirectoryError, &msg),
        ErrorKind::IsADirectory => raise_exception::<_>(_py, BuiltinExc::IsADirectoryError, &msg),
        _ => raise_exception::<_>(_py, BuiltinExc::OSError, &msg),
    }
}

fn absolutize_path(path: &str) -> String {
    let p = Path::new(path);
    if p.is_absolute() {
        return p.to_string_lossy().into_owned();
    }
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    cwd.join(p).to_string_lossy().into_owned()
}

pub(super) fn alloc_string_bits(_py: &crate::PyToken<'_>, value: &str) -> Option<u64> {
    let ptr = alloc_string(_py, value.as_bytes());
    if ptr.is_null() {
        None
    } else {
        Some(MoltObject::from_ptr(ptr).bits())
    }
}

// ─── logging filter intrinsics ──────────────────────────────────────────────

pub(crate) fn molt_logging_filter_check_attached_body(
    _py: &crate::PyToken<'_>,
    filter_name_bits: u64,
    record_name_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let filter_name = string_obj_to_owned(obj_from_bits(filter_name_bits)).unwrap_or_default();
        let record_name = string_obj_to_owned(obj_from_bits(record_name_bits)).unwrap_or_default();
        let result = filter_name.is_empty()
            || record_name == filter_name
            || record_name.starts_with(&format!("{}.", filter_name));
        MoltObject::from_int(if result { 1 } else { 0 }).bits()
    })
}

#[derive(Clone)]
struct PkgutilModuleInfo {
    module_finder: String,
    name: String,
    ispkg: bool,
}

fn pkgutil_join(base: &str, name: &str) -> String {
    if base.is_empty() {
        return name.to_string();
    }
    Path::new(base).join(name).to_string_lossy().into_owned()
}

fn pkgutil_iter_modules_in_path(path: &str, prefix: &str) -> Vec<PkgutilModuleInfo> {
    let entries = match fs::read_dir(path) {
        Ok(read_dir) => read_dir,
        Err(_) => return Vec::new(),
    };

    let mut names: Vec<String> = entries
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();

    let mut yielded: HashSet<String> = HashSet::new();
    let mut results: Vec<PkgutilModuleInfo> = Vec::new();
    for entry in names {
        if entry == "__pycache__" {
            continue;
        }
        let full = pkgutil_join(path, &entry);
        if !entry.contains('.') {
            if let Ok(dir_entries) = fs::read_dir(&full) {
                let mut ispkg = false;
                for item in dir_entries.flatten() {
                    if item.file_name().to_string_lossy() == "__init__.py" {
                        ispkg = true;
                        break;
                    }
                }
                if ispkg && yielded.insert(entry.clone()) {
                    results.push(PkgutilModuleInfo {
                        module_finder: path.to_string(),
                        name: format!("{prefix}{entry}"),
                        ispkg: true,
                    });
                }
            }
            continue;
        }
        if !entry.ends_with(".py") {
            continue;
        }
        let modname = &entry[..entry.len().saturating_sub(3)];
        if modname.is_empty() || modname == "__init__" || modname.contains('.') {
            continue;
        }
        if yielded.insert(modname.to_string()) {
            results.push(PkgutilModuleInfo {
                module_finder: path.to_string(),
                name: format!("{prefix}{modname}"),
                ispkg: false,
            });
        }
    }
    results
}

fn pkgutil_iter_modules_impl(paths: &[String], prefix: &str) -> Vec<PkgutilModuleInfo> {
    let mut yielded: HashSet<String> = HashSet::new();
    let mut out: Vec<PkgutilModuleInfo> = Vec::new();
    for path in paths {
        for info in pkgutil_iter_modules_in_path(path, prefix) {
            if yielded.insert(info.name.clone()) {
                out.push(info);
            }
        }
    }
    out
}

fn pkgutil_walk_packages_impl(paths: &[String], prefix: &str) -> Vec<PkgutilModuleInfo> {
    let mut out: Vec<PkgutilModuleInfo> = Vec::new();
    let infos = pkgutil_iter_modules_impl(paths, prefix);
    for info in infos {
        out.push(info.clone());
        if !info.ispkg {
            continue;
        }
        let mut pkg_name = info.name.clone();
        if !prefix.is_empty() && pkg_name.starts_with(prefix) {
            pkg_name = pkg_name[prefix.len()..].to_string();
        }
        let subdir = pkgutil_join(&info.module_finder, &pkg_name);
        let subprefix = format!("{}.", info.name);
        let nested = pkgutil_walk_packages_impl(&[subdir], &subprefix);
        out.extend(nested);
    }
    out
}

fn alloc_pkgutil_module_info_list(_py: &crate::PyToken<'_>, values: &[PkgutilModuleInfo]) -> u64 {
    let mut tuple_bits: Vec<u64> = Vec::with_capacity(values.len());
    for entry in values {
        let finder_ptr = alloc_string(_py, entry.module_finder.as_bytes());
        if finder_ptr.is_null() {
            for bits in tuple_bits {
                dec_ref_bits(_py, bits);
            }
            return MoltObject::none().bits();
        }
        let name_ptr = alloc_string(_py, entry.name.as_bytes());
        if name_ptr.is_null() {
            let finder_bits = MoltObject::from_ptr(finder_ptr).bits();
            dec_ref_bits(_py, finder_bits);
            for bits in tuple_bits {
                dec_ref_bits(_py, bits);
            }
            return MoltObject::none().bits();
        }
        let finder_bits = MoltObject::from_ptr(finder_ptr).bits();
        let name_bits = MoltObject::from_ptr(name_ptr).bits();
        let ispkg_bits = MoltObject::from_bool(entry.ispkg).bits();
        let tuple_ptr = alloc_tuple(_py, &[finder_bits, name_bits, ispkg_bits]);
        dec_ref_bits(_py, finder_bits);
        dec_ref_bits(_py, name_bits);
        if tuple_ptr.is_null() {
            for bits in tuple_bits {
                dec_ref_bits(_py, bits);
            }
            return MoltObject::none().bits();
        }
        tuple_bits.push(MoltObject::from_ptr(tuple_ptr).bits());
    }
    let list_ptr = alloc_list_with_capacity(_py, tuple_bits.as_slice(), tuple_bits.len());
    for bits in tuple_bits {
        dec_ref_bits(_py, bits);
    }
    if list_ptr.is_null() {
        MoltObject::none().bits()
    } else {
        MoltObject::from_ptr(list_ptr).bits()
    }
}

fn compileall_compile_file_impl(fullname: &str) -> bool {
    let mut handle = match fs::File::open(fullname) {
        Ok(handle) => handle,
        Err(_) => return false,
    };
    let mut one = [0u8; 1];
    handle.read(&mut one).is_ok()
}

fn compileall_compile_dir_impl(dir: &str, maxlevels: i64) -> bool {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(_) => return false,
    };
    let mut names: Vec<String> = entries
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    let mut success = true;
    for entry in names {
        if entry == "__pycache__" {
            continue;
        }
        let full = pkgutil_join(dir, &entry);
        if entry.ends_with(".py") {
            if !compileall_compile_file_impl(&full) {
                success = false;
            }
            continue;
        }
        if maxlevels <= 0 {
            continue;
        }
        if fs::read_dir(&full).is_err() {
            continue;
        }
        if !compileall_compile_dir_impl(&full, maxlevels - 1) {
            success = false;
        }
    }
    success
}

pub(crate) fn molt_shlex_quote_attached_body(_py: &crate::PyToken<'_>, text_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let Some(text) = string_obj_to_owned(obj_from_bits(text_bits)) else {
            return raise_exception::<_>(
                _py,
                BuiltinExc::TypeError,
                "shlex.quote argument must be str",
            );
        };
        let out = shlex_quote_impl(&text);
        let out_ptr = alloc_string(_py, out.as_bytes());
        if out_ptr.is_null() {
            return MoltObject::none().bits();
        }
        MoltObject::from_ptr(out_ptr).bits()
    })
}

#[allow(
    clippy::too_many_arguments,
    reason = "the body takes the intrinsic ABI's parameters one for one"
)]
pub(crate) fn molt_shlex_split_ex_attached_body(
    _py: &crate::PyToken<'_>,
    text_bits: u64,
    whitespace_bits: u64,
    posix_bits: u64,
    comments_bits: u64,
    whitespace_split_bits: u64,
    commenters_bits: u64,
    punctuation_chars_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let Some(text) = string_obj_to_owned(obj_from_bits(text_bits)) else {
            return raise_exception::<_>(
                _py,
                BuiltinExc::TypeError,
                "shlex.split argument must be str",
            );
        };
        let Some(whitespace) = string_obj_to_owned(obj_from_bits(whitespace_bits)) else {
            return raise_exception::<_>(
                _py,
                BuiltinExc::TypeError,
                "shlex.split whitespace must be str",
            );
        };
        let Some(commenters) = string_obj_to_owned(obj_from_bits(commenters_bits)) else {
            return raise_exception::<_>(
                _py,
                BuiltinExc::TypeError,
                "shlex.split commenters must be str",
            );
        };
        let Some(punctuation_chars) = string_obj_to_owned(obj_from_bits(punctuation_chars_bits))
        else {
            return raise_exception::<_>(
                _py,
                BuiltinExc::TypeError,
                "shlex.split punctuation_chars must be str",
            );
        };
        let posix = is_truthy(_py, obj_from_bits(posix_bits));
        let comments = is_truthy(_py, obj_from_bits(comments_bits));
        let whitespace_split = is_truthy(_py, obj_from_bits(whitespace_split_bits));
        let parts = match shlex_split_impl(
            &text,
            &whitespace,
            posix,
            comments,
            &commenters,
            whitespace_split,
            &punctuation_chars,
        ) {
            Ok(parts) => parts,
            Err(msg) => return raise_exception::<_>(_py, BuiltinExc::ValueError, &msg),
        };
        alloc_string_list(_py, &parts)
    })
}

pub(crate) fn molt_shlex_join_attached_body(_py: &crate::PyToken<'_>, words_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let parts = match iterable_to_string_vec(_py, words_bits) {
            Ok(parts) => parts,
            Err(bits) => return bits,
        };
        let out = shlex_join_impl(&parts);
        let out_ptr = alloc_string(_py, out.as_bytes());
        if out_ptr.is_null() {
            return MoltObject::none().bits();
        }
        MoltObject::from_ptr(out_ptr).bits()
    })
}

pub(crate) fn molt_this_payload_attached_body(_py: &crate::PyToken<'_>) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let Some(s_bits) = alloc_string_bits(_py, THIS_ENCODED) else {
            return MoltObject::none().bits();
        };

        let mut pairs: Vec<u64> = Vec::with_capacity(52 * 2);
        let mut owned_pairs: Vec<u64> = Vec::with_capacity(52 * 2);
        for base in *b"Aa" {
            for idx in 0u8..26u8 {
                let key = [(base + idx) as char];
                let value = [(base + ((idx + 13) % 26)) as char];
                let key_text: String = key.into_iter().collect();
                let value_text: String = value.into_iter().collect();
                let Some(key_bits) = alloc_string_bits(_py, &key_text) else {
                    dec_ref_bits(_py, s_bits);
                    for bits in owned_pairs {
                        dec_ref_bits(_py, bits);
                    }
                    return MoltObject::none().bits();
                };
                let Some(value_bits) = alloc_string_bits(_py, &value_text) else {
                    dec_ref_bits(_py, s_bits);
                    dec_ref_bits(_py, key_bits);
                    for bits in owned_pairs {
                        dec_ref_bits(_py, bits);
                    }
                    return MoltObject::none().bits();
                };
                pairs.push(key_bits);
                pairs.push(value_bits);
                owned_pairs.push(key_bits);
                owned_pairs.push(value_bits);
            }
        }
        let dict_ptr = alloc_dict_with_pairs(_py, &pairs);
        if dict_ptr.is_null() {
            dec_ref_bits(_py, s_bits);
            for bits in owned_pairs {
                dec_ref_bits(_py, bits);
            }
            return MoltObject::none().bits();
        }
        let dict_bits = MoltObject::from_ptr(dict_ptr).bits();
        for bits in owned_pairs {
            dec_ref_bits(_py, bits);
        }

        let zen_text = this_build_rot13_text();
        let Some(zen_bits) = alloc_string_bits(_py, &zen_text) else {
            dec_ref_bits(_py, s_bits);
            dec_ref_bits(_py, dict_bits);
            return MoltObject::none().bits();
        };

        let payload_ptr = alloc_tuple(
            _py,
            &[
                s_bits,
                dict_bits,
                zen_bits,
                MoltObject::from_int(97).bits(),
                MoltObject::from_int(25).bits(),
            ],
        );
        dec_ref_bits(_py, s_bits);
        dec_ref_bits(_py, dict_bits);
        dec_ref_bits(_py, zen_bits);
        if payload_ptr.is_null() {
            return MoltObject::none().bits();
        }
        MoltObject::from_ptr(payload_ptr).bits()
    })
}

fn bisect_parse_bounds(py: &crate::PyToken<'_>, lo_bits: u64, hi_bits: u64) -> Option<(i64, i64)> {
    let lo = index_ssize_from_obj(py, lo_bits);
    if exception_pending(py) {
        return None;
    }
    // 3.15 validates lo in its converter, before converting hi or calling key.
    if lo < 0 && crate::object::ops_sys::runtime_target_minor(py) >= 15 {
        return raise_exception(py, BuiltinExc::ValueError, "lo cannot be negative");
    }
    Some((lo, optional_index_ssize_from_obj(py, hi_bits, -1)?))
}

fn bisect_find_index(
    py: &crate::PyToken<'_>,
    seq_bits: u64,
    x_bits: u64,
    (mut lo, mut hi): (i64, i64),
    key_bits: u64,
    left: bool,
) -> Option<i64> {
    if lo < 0 {
        return raise_exception(py, BuiltinExc::ValueError, "lo must be non-negative");
    }
    if hi == -1 {
        let len_bits = crate::molt_len_attached_body(py, seq_bits);
        if exception_pending(py) {
            return None;
        }
        let len = to_i64(obj_from_bits(len_bits));
        dec_ref_bits(py, len_bits);
        let Some(len) = len else {
            return raise_exception(
                py,
                BuiltinExc::TypeError,
                "object has no usable length for bisect",
            );
        };
        hi = len;
    }
    let has_key = !obj_from_bits(key_bits).is_none();
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let mid_bits = int_bits_from_i64(py, mid);
        if exception_pending(py) {
            return None;
        }
        let item_bits = molt_getitem_method_attached_body(py, seq_bits, mid_bits);
        dec_ref_bits(py, mid_bits);
        if exception_pending(py) {
            return None;
        }

        let value_bits = if has_key {
            let value = unsafe { call_callable1(py, key_bits, item_bits) };
            dec_ref_bits(py, item_bits);
            if exception_pending(py) {
                return None;
            }
            value
        } else {
            item_bits
        };

        let (lhs, rhs) = if left {
            (value_bits, x_bits)
        } else {
            (x_bits, value_bits)
        };
        let outcome =
            rich_compare_op_bool(py, obj_from_bits(lhs), obj_from_bits(rhs), CompareOp::Lt);
        dec_ref_bits(py, value_bits);
        let less = match outcome {
            CompareBoolOutcome::True => true,
            CompareBoolOutcome::False => false,
            CompareBoolOutcome::Error | CompareBoolOutcome::NotComparable => return None,
        };
        if less == left {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    Some(lo)
}

fn bisect_insert_at(py: &crate::PyToken<'_>, seq_bits: u64, pos: i64, x_bits: u64) -> u64 {
    let none = MoltObject::none().bits();
    let Some(insert_name_bits) = crate::NameId::Insert.owned_bits(py) else {
        return none;
    };
    let insert_bits =
        molt_getattr_builtin_attached_body(py, seq_bits, insert_name_bits, missing_bits(py));
    dec_ref_bits(py, insert_name_bits);
    if exception_pending(py) {
        return none;
    }
    let pos_bits = int_bits_from_i64(py, pos);
    if !exception_pending(py) {
        let out_bits = unsafe { call_callable2(py, insert_bits, pos_bits, x_bits) };
        dec_ref_bits(py, out_bits);
    }
    dec_ref_bits(py, pos_bits);
    dec_ref_bits(py, insert_bits);
    none
}

fn bisect_search(
    py: &crate::PyToken<'_>,
    seq_bits: u64,
    x_bits: u64,
    lo_bits: u64,
    hi_bits: u64,
    key_bits: u64,
    left: bool,
) -> u64 {
    bisect_parse_bounds(py, lo_bits, hi_bits)
        .and_then(|bounds| bisect_find_index(py, seq_bits, x_bits, bounds, key_bits, left))
        .map_or_else(
            || MoltObject::none().bits(),
            |pos| int_bits_from_i64(py, pos),
        )
}

fn bisect_insort(
    py: &crate::PyToken<'_>,
    seq_bits: u64,
    x_bits: u64,
    lo_bits: u64,
    hi_bits: u64,
    key_bits: u64,
    left: bool,
) -> u64 {
    let none = MoltObject::none().bits();
    let Some(bounds) = bisect_parse_bounds(py, lo_bits, hi_bits) else {
        return none;
    };
    let has_key = !obj_from_bits(key_bits).is_none();
    let search_x_bits = if has_key {
        let bits = unsafe { call_callable1(py, key_bits, x_bits) };
        if exception_pending(py) {
            return none;
        }
        bits
    } else {
        x_bits
    };
    let pos = bisect_find_index(py, seq_bits, search_x_bits, bounds, key_bits, left);
    if has_key {
        dec_ref_bits(py, search_x_bits);
    }
    pos.map_or(none, |pos| bisect_insert_at(py, seq_bits, pos, x_bits))
}

pub(crate) fn molt_bisect_left_attached_body(
    _py: &crate::PyToken<'_>,
    seq_bits: u64,
    x_bits: u64,
    lo_bits: u64,
    hi_bits: u64,
    key_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        bisect_search(_py, seq_bits, x_bits, lo_bits, hi_bits, key_bits, true)
    })
}

pub(crate) fn molt_bisect_right_attached_body(
    _py: &crate::PyToken<'_>,
    seq_bits: u64,
    x_bits: u64,
    lo_bits: u64,
    hi_bits: u64,
    key_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        bisect_search(_py, seq_bits, x_bits, lo_bits, hi_bits, key_bits, false)
    })
}

pub(crate) fn molt_bisect_insort_left_attached_body(
    _py: &crate::PyToken<'_>,
    seq_bits: u64,
    x_bits: u64,
    lo_bits: u64,
    hi_bits: u64,
    key_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        bisect_insort(_py, seq_bits, x_bits, lo_bits, hi_bits, key_bits, true)
    })
}

pub(crate) fn molt_bisect_insort_right_attached_body(
    _py: &crate::PyToken<'_>,
    seq_bits: u64,
    x_bits: u64,
    lo_bits: u64,
    hi_bits: u64,
    key_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        bisect_insort(_py, seq_bits, x_bits, lo_bits, hi_bits, key_bits, false)
    })
}

pub(crate) fn molt_pkgutil_iter_modules_attached_body(
    _py: &crate::PyToken<'_>,
    path_bits: u64,
    prefix_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let allowed = crate::has_capability(_py, "fs.read");
        audit_capability_decision("pkgutil.iter.modules", "fs.read", AuditArgs::None, allowed);
        if !allowed {
            return raise_exception::<_>(
                _py,
                BuiltinExc::PermissionError,
                "missing fs.read capability",
            );
        }
        let Some(prefix) = string_obj_to_owned(obj_from_bits(prefix_bits)) else {
            return raise_exception::<_>(_py, BuiltinExc::TypeError, "prefix must be str");
        };
        let paths = if obj_from_bits(path_bits).is_none() {
            Vec::new()
        } else {
            match iterable_to_string_vec(_py, path_bits) {
                Ok(paths) => paths,
                Err(bits) => return bits,
            }
        };
        let out = pkgutil_iter_modules_impl(&paths, &prefix);
        alloc_pkgutil_module_info_list(_py, &out)
    })
}

pub(crate) fn molt_pkgutil_walk_packages_attached_body(
    _py: &crate::PyToken<'_>,
    path_bits: u64,
    prefix_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let allowed = crate::has_capability(_py, "fs.read");
        audit_capability_decision("pkgutil.walk.packages", "fs.read", AuditArgs::None, allowed);
        if !allowed {
            return raise_exception::<_>(
                _py,
                BuiltinExc::PermissionError,
                "missing fs.read capability",
            );
        }
        let Some(prefix) = string_obj_to_owned(obj_from_bits(prefix_bits)) else {
            return raise_exception::<_>(_py, BuiltinExc::TypeError, "prefix must be str");
        };
        let paths = if obj_from_bits(path_bits).is_none() {
            Vec::new()
        } else {
            match iterable_to_string_vec(_py, path_bits) {
                Ok(paths) => paths,
                Err(bits) => return bits,
            }
        };
        let out = pkgutil_walk_packages_impl(&paths, &prefix);
        alloc_pkgutil_module_info_list(_py, &out)
    })
}

pub(crate) fn molt_shutil_copyfile_attached_body(
    _py: &crate::PyToken<'_>,
    src_bits: u64,
    dst_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        if let Err(error) =
            crate::require_operation(_py, crate::OperationId::ShutilCopyfile, AuditArgs::None)
        {
            return error;
        }
        let Some(src) = string_obj_to_owned(obj_from_bits(src_bits)) else {
            return raise_exception::<_>(_py, BuiltinExc::TypeError, "src must be str");
        };
        let Some(dst) = string_obj_to_owned(obj_from_bits(dst_bits)) else {
            return raise_exception::<_>(_py, BuiltinExc::TypeError, "dst must be str");
        };
        if let Err(err) = fs::copy(&src, &dst) {
            return raise_os_error_from_io(_py, err);
        }
        let out_ptr = alloc_string(_py, dst.as_bytes());
        if out_ptr.is_null() {
            MoltObject::none().bits()
        } else {
            MoltObject::from_ptr(out_ptr).bits()
        }
    })
}

pub(crate) fn molt_shutil_which_attached_body(
    _py: &crate::PyToken<'_>,
    files_bits: u64,
    directories_bits: u64,
    mode_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        if let Err(error) = crate::require_operation::<u64>(
            py,
            crate::OperationId::ShutilWhichExplicitPath,
            AuditArgs::None,
        ) {
            return error;
        }
        let snapshot = |bits| {
            let pointer = obj_from_bits(bits)
                .as_ptr()
                .filter(|pointer| unsafe {
                    matches!(
                        object_type_id(*pointer),
                        crate::TYPE_ID_LIST | TYPE_ID_TUPLE
                    )
                })
                .ok_or_else(|| {
                    raise_exception::<u64>(
                        py,
                        BuiltinExc::TypeError,
                        "which search inputs must be lists or tuples",
                    )
                })?;
            unsafe { crate::object::seq_access::snapshot(py, pointer, "which search inputs") }
                .ok_or(MoltObject::none().bits())
        };
        let files = match snapshot(files_bits) {
            Ok(value) => value,
            Err(error) => return error,
        };
        let directories = match snapshot(directories_bits) {
            Ok(value) => value,
            Err(error) => return error,
        };
        let exact_path = |bits: u64| {
            let Some(pointer) = obj_from_bits(bits).as_ptr() else {
                return false;
            };
            let class = unsafe { object_class_bits(pointer) };
            unsafe {
                match object_type_id(pointer) {
                    TYPE_ID_STRING => class == 0 || class == builtin_classes(py).str,
                    crate::TYPE_ID_BYTES => class == 0 || class == builtin_classes(py).bytes,
                    _ => false,
                }
            }
        };
        let mut parsed_files = Vec::with_capacity(files.len());
        for &file in files.iter() {
            let parsed = if exact_path(file) {
                match crate::builtins::io::path_from_bits_with_flavor(py, file) {
                    Ok(value) => Some(value),
                    Err(error) => return error,
                }
            } else {
                None
            };
            parsed_files.push((file, parsed));
        }
        for &directory_bits in directories.iter() {
            let directory = if exact_path(directory_bits) {
                match crate::builtins::io::path_from_bits(py, directory_bits) {
                    Ok(value) => Some(value),
                    Err(error) => return error,
                }
            } else {
                None
            };
            for (file_bits, file) in &parsed_files {
                if let (Some(directory), Some((file, flavor))) = (directory.as_ref(), file.as_ref())
                {
                    let candidate = directory.join(file);
                    if !candidate.exists() {
                        continue;
                    }
                    // Conversion repeats at every CPython os.access observation.
                    let Some(mode) = crate::builtins::numbers::index_c_int_from_obj(py, mode_bits)
                    else {
                        return MoltObject::none().bits();
                    };
                    if molt_runtime_platform::path_text::path_access(&candidate, mode)
                        && !candidate.is_dir()
                    {
                        return crate::builtins::io::path_result_bits(py, &candidate, *flavor);
                    }
                } else {
                    // Dynamic path objects use the same Python join/access
                    // authority as the public facade, including callback order
                    // and exact returned-object identity. Exact paths pay none
                    // of this dispatch or per-miss Python allocation.
                    let path = match crate::builtins::functions_pickle::pickle_resolve_global_bits(
                        py, "os", "path",
                    ) {
                        Ok(value) => value,
                        Err(error) => return error,
                    };
                    let path = unsafe {
                        molt_runtime_core::OwnedRuntimeValue::from_owned_bits(py.core_token(), path)
                    };
                    let name_ptr = alloc_string(py, b"join");
                    if name_ptr.is_null() {
                        return MoltObject::none().bits();
                    }
                    let name = unsafe {
                        molt_runtime_core::OwnedRuntimeValue::from_owned_bits(
                            py.core_token(),
                            MoltObject::from_ptr(name_ptr).bits(),
                        )
                    };
                    let join =
                        crate::molt_object_getattribute_attached_body(py, path.bits(), name.bits());
                    let join = unsafe {
                        molt_runtime_core::OwnedRuntimeValue::from_owned_bits(py.core_token(), join)
                    };
                    if exception_pending(py) {
                        return MoltObject::none().bits();
                    }
                    let candidate =
                        unsafe { call_callable2(py, join.bits(), directory_bits, *file_bits) };
                    let candidate = unsafe {
                        molt_runtime_core::OwnedRuntimeValue::from_owned_bits(
                            py.core_token(),
                            candidate,
                        )
                    };
                    if exception_pending(py) {
                        return MoltObject::none().bits();
                    }
                    let check = match crate::builtins::functions_pickle::pickle_resolve_global_bits(
                        py,
                        "shutil",
                        "_access_check",
                    ) {
                        Ok(value) => value,
                        Err(error) => return error,
                    };
                    let check = unsafe {
                        molt_runtime_core::OwnedRuntimeValue::from_owned_bits(
                            py.core_token(),
                            check,
                        )
                    };
                    let result =
                        unsafe { call_callable2(py, check.bits(), candidate.bits(), mode_bits) };
                    let result = unsafe {
                        molt_runtime_core::OwnedRuntimeValue::from_owned_bits(
                            py.core_token(),
                            result,
                        )
                    };
                    if exception_pending(py) {
                        return MoltObject::none().bits();
                    }
                    let accepted = is_truthy(py, obj_from_bits(result.bits()));
                    if exception_pending(py) {
                        return MoltObject::none().bits();
                    }
                    if accepted {
                        return candidate.into_bits();
                    }
                }
            }
        }
        MoltObject::none().bits()
    })
}

pub(crate) fn molt_py_compile_compile_attached_body(
    _py: &crate::PyToken<'_>,
    file_bits: u64,
    cfile_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        if let Err(error) =
            crate::require_operation(_py, crate::OperationId::PyCompileCompile, AuditArgs::None)
        {
            return error;
        }
        let Some(file) = string_obj_to_owned(obj_from_bits(file_bits)) else {
            return raise_exception::<_>(_py, BuiltinExc::TypeError, "file must be str");
        };
        let cfile = if obj_from_bits(cfile_bits).is_none() {
            format!("{file}c")
        } else {
            let Some(cfile) = string_obj_to_owned(obj_from_bits(cfile_bits)) else {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::TypeError,
                    "cfile must be str or None",
                );
            };
            cfile
        };

        let mut in_file = match fs::File::open(&file) {
            Ok(handle) => handle,
            Err(err) => return raise_os_error_from_io(_py, err),
        };
        let mut one = [0u8; 1];
        if let Err(err) = in_file.read(&mut one) {
            return raise_os_error_from_io(_py, err);
        }
        if let Err(err) = fs::File::create(&cfile) {
            return raise_os_error_from_io(_py, err);
        }
        let abs = absolutize_path(&cfile);
        let out_ptr = alloc_string(_py, abs.as_bytes());
        if out_ptr.is_null() {
            MoltObject::none().bits()
        } else {
            MoltObject::from_ptr(out_ptr).bits()
        }
    })
}

pub(crate) fn molt_compileall_compile_file_attached_body(
    _py: &crate::PyToken<'_>,
    fullname_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let allowed = crate::has_capability(_py, "fs.read");
        audit_capability_decision(
            "compileall.compile.file",
            "fs.read",
            AuditArgs::None,
            allowed,
        );
        if !allowed {
            return raise_exception::<_>(
                _py,
                BuiltinExc::PermissionError,
                "missing fs.read capability",
            );
        }
        let Some(fullname) = string_obj_to_owned(obj_from_bits(fullname_bits)) else {
            return raise_exception::<_>(_py, BuiltinExc::TypeError, "fullname must be str");
        };
        MoltObject::from_bool(compileall_compile_file_impl(&fullname)).bits()
    })
}

pub(crate) fn molt_compileall_compile_dir_attached_body(
    _py: &crate::PyToken<'_>,
    dir_bits: u64,
    maxlevels_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let allowed = crate::has_capability(_py, "fs.read");
        audit_capability_decision(
            "compileall.compile.dir",
            "fs.read",
            AuditArgs::None,
            allowed,
        );
        if !allowed {
            return raise_exception::<_>(
                _py,
                BuiltinExc::PermissionError,
                "missing fs.read capability",
            );
        }
        let Some(dir) = string_obj_to_owned(obj_from_bits(dir_bits)) else {
            return raise_exception::<_>(_py, BuiltinExc::TypeError, "dir must be str");
        };
        let Some(maxlevels) = to_i64(obj_from_bits(maxlevels_bits)) else {
            return raise_exception::<_>(_py, BuiltinExc::TypeError, "maxlevels must be int");
        };
        MoltObject::from_bool(compileall_compile_dir_impl(&dir, maxlevels)).bits()
    })
}

pub(crate) fn molt_compileall_compile_path_attached_body(
    _py: &crate::PyToken<'_>,
    paths_bits: u64,
    skip_curdir_bits: u64,
    maxlevels_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let allowed = crate::has_capability(_py, "fs.read");
        audit_capability_decision(
            "compileall.compile.path",
            "fs.read",
            AuditArgs::None,
            allowed,
        );
        if !allowed {
            return raise_exception::<_>(
                _py,
                BuiltinExc::PermissionError,
                "missing fs.read capability",
            );
        }
        let paths = match iterable_to_string_vec(_py, paths_bits) {
            Ok(paths) => paths,
            Err(bits) => return bits,
        };
        let skip_curdir = is_truthy(_py, obj_from_bits(skip_curdir_bits));
        let Some(maxlevels) = to_i64(obj_from_bits(maxlevels_bits)) else {
            return raise_exception::<_>(_py, BuiltinExc::TypeError, "maxlevels must be int");
        };

        let mut success = true;
        for entry in paths {
            if skip_curdir && (entry.is_empty() || entry == ".") {
                continue;
            }
            if !compileall_compile_dir_impl(&entry, maxlevels) {
                success = false;
            }
        }
        MoltObject::from_bool(success).bits()
    })
}

include!("../attached_exports_generated/builtins/functions.rs");
