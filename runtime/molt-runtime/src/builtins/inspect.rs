use crate::BuiltinExc;
use crate::RuntimeName;
#[cfg(test)]
use crate::dynamic_attr_name_bits;
use molt_obj_model::MoltObject;

use crate::call::function::function_code_execution_kind;
use crate::object::layout::CodeExecutionKind;
use crate::{
    TYPE_ID_FUNCTION, TYPE_ID_STRING, TYPE_ID_TYPE, alloc_dict_with_pairs, alloc_list,
    alloc_string, alloc_tuple, call_callable1, dec_ref_bits, decode_value_list, exception_pending,
    int_bits_from_i64, is_truthy, maybe_ptr_from_bits, molt_dir_builtin_attached_body,
    obj_from_bits, object_type_id, raise_exception, string_obj_to_owned, to_i64, type_of_bits,
};

fn get_attr_optional(
    _py: &crate::PyToken<'_>,
    obj_bits: u64,
    name: crate::NameId,
) -> Result<Option<u64>, u64> {
    // Internal signature inspection reads the typed binder owner, not public
    // attributes with compiler-private spellings. Wrapped objects retain their
    // normal Python observation path.
    if let Some(field) = crate::call::function::FunctionBindingField::ALL
        .into_iter()
        .find(|field| field.metadata_field().name_id() == name)
        && let Some(pointer) = obj_from_bits(obj_bits).as_ptr()
        && unsafe { object_type_id(pointer) } == TYPE_ID_FUNCTION
    {
        let value = unsafe {
            crate::object::function_metadata::metadata_bits(pointer, field.metadata_field())
        };
        if let Some(bits) = value {
            crate::inc_ref_bits(_py, bits);
        }
        return Ok(value);
    }
    let Some(name_bits) = name.owned_bits(_py) else {
        return Err(MoltObject::none().bits());
    };
    let result = crate::lookup_attribute(_py, obj_bits, name_bits).into_result();
    dec_ref_bits(_py, name_bits);
    result.map_err(|()| MoltObject::none().bits())
}

fn has_attr(_py: &crate::PyToken<'_>, obj_bits: u64, name: crate::NameId) -> Result<bool, u64> {
    match get_attr_optional(_py, obj_bits, name)? {
        Some(value_bits) => {
            if !obj_from_bits(value_bits).is_none() {
                dec_ref_bits(_py, value_bits);
            }
            Ok(true)
        }
        None => Ok(false),
    }
}

fn attr_truthy(_py: &crate::PyToken<'_>, obj_bits: u64, name: crate::NameId) -> Result<bool, u64> {
    match get_attr_optional(_py, obj_bits, name)? {
        Some(value_bits) => {
            let out = is_truthy(_py, obj_from_bits(value_bits));
            if !obj_from_bits(value_bits).is_none() {
                dec_ref_bits(_py, value_bits);
            }
            Ok(out)
        }
        None => Ok(false),
    }
}

fn code_flags_from_attr(
    _py: &crate::PyToken<'_>,
    obj_bits: u64,
    code_attr_name: crate::NameId,
) -> Result<i64, u64> {
    let Some(code_bits) = get_attr_optional(_py, obj_bits, code_attr_name)? else {
        return Ok(0);
    };
    let result = match get_attr_optional(_py, code_bits, crate::NameId::CoFlags)? {
        Some(flags_bits) => {
            let flags = to_i64(obj_from_bits(flags_bits)).unwrap_or(0);
            if !obj_from_bits(flags_bits).is_none() {
                dec_ref_bits(_py, flags_bits);
            }
            Ok(flags)
        }
        None => Ok(0),
    };
    if !obj_from_bits(code_bits).is_none() {
        dec_ref_bits(_py, code_bits);
    }
    result
}

fn callable_execution_kind(py: &crate::PyToken<'_>, obj_bits: u64) -> Option<CodeExecutionKind> {
    let class = type_of_bits(py, obj_bits);
    let classes = crate::builtin_classes(py);
    if class != classes.function && class != crate::builtins::types::method_class(py) {
        return None;
    }
    let mut ptr = maybe_ptr_from_bits(obj_bits)?;
    unsafe {
        if object_type_id(ptr) == crate::TYPE_ID_BOUND_METHOD {
            ptr = maybe_ptr_from_bits(crate::bound_method_func_bits(ptr))?;
        }
        (object_type_id(ptr) == TYPE_ID_FUNCTION)
            .then(|| function_code_execution_kind(ptr))
            .flatten()
    }
}

fn state_string(_py: &crate::PyToken<'_>, value: &[u8]) -> u64 {
    let ptr = alloc_string(_py, value);
    if ptr.is_null() {
        return MoltObject::none().bits();
    }
    MoltObject::from_ptr(ptr).bits()
}

fn frame_lasti(_py: &crate::PyToken<'_>, frame_bits: u64) -> Result<i64, u64> {
    let result = match get_attr_optional(_py, frame_bits, crate::NameId::FLasti)? {
        Some(lasti_bits) => {
            let out = to_i64(obj_from_bits(lasti_bits)).unwrap_or(-1);
            if !obj_from_bits(lasti_bits).is_none() {
                dec_ref_bits(_py, lasti_bits);
            }
            Ok(out)
        }
        None => Ok(-1),
    };
    if !obj_from_bits(frame_bits).is_none() {
        dec_ref_bits(_py, frame_bits);
    }
    result
}

fn alloc_tuple_bits(_py: &crate::PyToken<'_>, elems: &[u64]) -> u64 {
    let ptr = alloc_tuple(_py, elems);
    if ptr.is_null() {
        return MoltObject::none().bits();
    }
    MoltObject::from_ptr(ptr).bits()
}

fn alloc_empty_tuple_bits(_py: &crate::PyToken<'_>) -> u64 {
    alloc_tuple_bits(_py, &[])
}

fn alloc_empty_dict_bits(_py: &crate::PyToken<'_>) -> u64 {
    let ptr = alloc_dict_with_pairs(_py, &[]);
    if ptr.is_null() {
        return MoltObject::none().bits();
    }
    MoltObject::from_ptr(ptr).bits()
}

fn attr_i64_default(
    _py: &crate::PyToken<'_>,
    obj_bits: u64,
    name: crate::NameId,
    default: i64,
) -> Result<i64, u64> {
    let value = match get_attr_optional(_py, obj_bits, name)? {
        Some(bits) => {
            let parsed = to_i64(obj_from_bits(bits)).unwrap_or(default);
            if !obj_from_bits(bits).is_none() {
                dec_ref_bits(_py, bits);
            }
            parsed
        }
        None => default,
    };
    Ok(value)
}

fn dec_owned_bits(_py: &crate::PyToken<'_>, owned: &[u64]) {
    molt_cpython_abi::api::errors::with_preserved_error(|| {
        for bits in owned {
            dec_ref_bits(_py, *bits);
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn make_signature_payload(
    _py: &crate::PyToken<'_>,
    arg_names_bits: u64,
    posonly: i64,
    kwonly_names_bits: u64,
    vararg_bits: u64,
    varkw_bits: u64,
    defaults_bits: u64,
    kwdefaults_bits: u64,
) -> u64 {
    let posonly_bits = int_bits_from_i64(_py, posonly.max(0));
    if obj_from_bits(posonly_bits).is_none() {
        return MoltObject::none().bits();
    }
    let out = alloc_tuple_bits(
        _py,
        &[
            arg_names_bits,
            posonly_bits,
            kwonly_names_bits,
            vararg_bits,
            varkw_bits,
            defaults_bits,
            kwdefaults_bits,
        ],
    );
    dec_ref_bits(_py, posonly_bits);
    out
}

fn signature_payload_from_molt(
    _py: &crate::PyToken<'_>,
    obj_bits: u64,
    arg_names_bits: u64,
) -> Result<u64, u64> {
    let mut owned: Vec<u64> = vec![arg_names_bits];

    let posonly = match attr_i64_default(_py, obj_bits, crate::NameId::DunderMoltPosonly, 0) {
        Ok(value) => value,
        Err(err) => {
            dec_owned_bits(_py, &owned);
            return Err(err);
        }
    };

    let kwonly_names_bits =
        match get_attr_optional(_py, obj_bits, crate::NameId::DunderMoltKwonlyNames) {
            Ok(Some(bits)) if !obj_from_bits(bits).is_none() => bits,
            Ok(Some(bits)) => {
                let _ = bits;
                alloc_empty_tuple_bits(_py)
            }
            Ok(None) => alloc_empty_tuple_bits(_py),
            Err(err) => {
                dec_owned_bits(_py, &owned);
                return Err(err);
            }
        };
    if obj_from_bits(kwonly_names_bits).is_none() {
        dec_owned_bits(_py, &owned);
        return Ok(MoltObject::none().bits());
    }
    owned.push(kwonly_names_bits);

    let vararg_bits = match get_attr_optional(_py, obj_bits, crate::NameId::DunderMoltVararg) {
        Ok(Some(bits)) => {
            if !obj_from_bits(bits).is_none() {
                owned.push(bits);
            }
            bits
        }
        Ok(None) => MoltObject::none().bits(),
        Err(err) => {
            dec_owned_bits(_py, &owned);
            return Err(err);
        }
    };

    let varkw_bits = match get_attr_optional(_py, obj_bits, crate::NameId::DunderMoltVarkw) {
        Ok(Some(bits)) => {
            if !obj_from_bits(bits).is_none() {
                owned.push(bits);
            }
            bits
        }
        Ok(None) => MoltObject::none().bits(),
        Err(err) => {
            dec_owned_bits(_py, &owned);
            return Err(err);
        }
    };

    let defaults_bits = match get_attr_optional(_py, obj_bits, crate::NameId::DunderDefaults) {
        Ok(Some(bits)) if !obj_from_bits(bits).is_none() => bits,
        Ok(Some(bits)) => {
            let _ = bits;
            alloc_empty_tuple_bits(_py)
        }
        Ok(None) => alloc_empty_tuple_bits(_py),
        Err(err) => {
            dec_owned_bits(_py, &owned);
            return Err(err);
        }
    };
    if obj_from_bits(defaults_bits).is_none() {
        dec_owned_bits(_py, &owned);
        return Ok(MoltObject::none().bits());
    }
    owned.push(defaults_bits);

    let kwdefaults_bits = match get_attr_optional(_py, obj_bits, crate::NameId::DunderKwdefaults) {
        Ok(Some(bits)) if !obj_from_bits(bits).is_none() => bits,
        Ok(Some(bits)) => {
            let _ = bits;
            alloc_empty_dict_bits(_py)
        }
        Ok(None) => alloc_empty_dict_bits(_py),
        Err(err) => {
            dec_owned_bits(_py, &owned);
            return Err(err);
        }
    };
    if obj_from_bits(kwdefaults_bits).is_none() {
        dec_owned_bits(_py, &owned);
        return Ok(MoltObject::none().bits());
    }
    owned.push(kwdefaults_bits);

    let out = make_signature_payload(
        _py,
        arg_names_bits,
        posonly,
        kwonly_names_bits,
        vararg_bits,
        varkw_bits,
        defaults_bits,
        kwdefaults_bits,
    );
    dec_owned_bits(_py, &owned);
    Ok(out)
}

fn signature_payload_from_code(
    _py: &crate::PyToken<'_>,
    obj_bits: u64,
    code_bits: u64,
) -> Result<Option<u64>, u64> {
    let mut owned: Vec<u64> = Vec::new();
    let posonly = attr_i64_default(_py, code_bits, crate::NameId::CoPosonlyargcount, 0)?;
    let argcount = attr_i64_default(_py, code_bits, crate::NameId::CoArgcount, 0)?;
    let kwonly = attr_i64_default(_py, code_bits, crate::NameId::CoKwonlyargcount, 0)?;
    let flags = attr_i64_default(_py, code_bits, crate::NameId::CoFlags, 0)?;

    let varnames_bits = match get_attr_optional(_py, code_bits, crate::NameId::CoVarnames) {
        Ok(Some(bits)) if !obj_from_bits(bits).is_none() => bits,
        Ok(Some(bits)) => {
            let _ = bits;
            alloc_empty_tuple_bits(_py)
        }
        Ok(None) => alloc_empty_tuple_bits(_py),
        Err(err) => return Err(err),
    };
    if obj_from_bits(varnames_bits).is_none() {
        return Ok(None);
    }
    owned.push(varnames_bits);

    let Some(varnames) = decode_value_list(_py, obj_from_bits(varnames_bits)) else {
        dec_owned_bits(_py, &owned);
        return if exception_pending(_py) {
            Err(MoltObject::none().bits())
        } else {
            Ok(None)
        };
    };

    let total_pos = argcount.max(0) as usize;
    let kwonly_count = kwonly.max(0) as usize;
    if total_pos > varnames.len() {
        dec_owned_bits(_py, &owned);
        return Ok(None);
    }
    let posonly_clamped = posonly.clamp(0, argcount.max(0));

    let arg_names_bits = alloc_tuple_bits(_py, &varnames[..total_pos]);
    if obj_from_bits(arg_names_bits).is_none() {
        dec_owned_bits(_py, &owned);
        return Ok(None);
    }
    owned.push(arg_names_bits);

    let mut offset = total_pos;
    let vararg_bits = if (flags & 0x04) != 0 {
        let Some(bits) = varnames.get(offset).copied() else {
            dec_owned_bits(_py, &owned);
            return Ok(None);
        };
        offset += 1;
        bits
    } else {
        MoltObject::none().bits()
    };

    let Some(kw_end) = offset.checked_add(kwonly_count) else {
        dec_owned_bits(_py, &owned);
        return Ok(None);
    };
    if kw_end > varnames.len() {
        dec_owned_bits(_py, &owned);
        return Ok(None);
    }
    let kwonly_names_bits = alloc_tuple_bits(_py, &varnames[offset..kw_end]);
    if obj_from_bits(kwonly_names_bits).is_none() {
        dec_owned_bits(_py, &owned);
        return Ok(None);
    }
    owned.push(kwonly_names_bits);
    offset = kw_end;

    let varkw_bits = if (flags & 0x08) != 0 {
        let Some(bits) = varnames.get(offset).copied() else {
            dec_owned_bits(_py, &owned);
            return Ok(None);
        };
        bits
    } else {
        MoltObject::none().bits()
    };

    let defaults_bits = match get_attr_optional(_py, obj_bits, crate::NameId::DunderDefaults) {
        Ok(Some(bits)) if !obj_from_bits(bits).is_none() => bits,
        Ok(Some(bits)) => {
            let _ = bits;
            alloc_empty_tuple_bits(_py)
        }
        Ok(None) => alloc_empty_tuple_bits(_py),
        Err(err) => {
            dec_owned_bits(_py, &owned);
            return Err(err);
        }
    };
    if obj_from_bits(defaults_bits).is_none() {
        dec_owned_bits(_py, &owned);
        return Ok(None);
    }
    owned.push(defaults_bits);

    let kwdefaults_bits = match get_attr_optional(_py, obj_bits, crate::NameId::DunderKwdefaults) {
        Ok(Some(bits)) if !obj_from_bits(bits).is_none() => bits,
        Ok(Some(bits)) => {
            let _ = bits;
            alloc_empty_dict_bits(_py)
        }
        Ok(None) => alloc_empty_dict_bits(_py),
        Err(err) => {
            dec_owned_bits(_py, &owned);
            return Err(err);
        }
    };
    if obj_from_bits(kwdefaults_bits).is_none() {
        dec_owned_bits(_py, &owned);
        return Ok(None);
    }
    owned.push(kwdefaults_bits);

    let out = make_signature_payload(
        _py,
        arg_names_bits,
        posonly_clamped,
        kwonly_names_bits,
        vararg_bits,
        varkw_bits,
        defaults_bits,
        kwdefaults_bits,
    );
    dec_owned_bits(_py, &owned);
    if obj_from_bits(out).is_none() {
        return Ok(None);
    }
    Ok(Some(out))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TextParamKind {
    PositionalOrKeyword,
    KeywordOnly,
}

enum TextDefaultValue {
    None,
    Bool(bool),
    Ellipsis,
    EmptyTuple,
    Int(i64),
    Float(f64),
    String(String),
}

struct TextParamSpec {
    name: String,
    kind: TextParamKind,
    default: Option<TextDefaultValue>,
    /// The signature declares a default, representable or not
    /// (`sep=<unrepresentable>`).
    declares_default: bool,
}

#[derive(Default)]
struct ParsedTextSignature {
    params: Vec<TextParamSpec>,
    vararg: Option<String>,
    varkw: Option<String>,
    posonly_cut: usize,
    implicit_receiver: bool,
}

impl ParsedTextSignature {
    /// Argument Clinic's `$` marker declares an implicit receiver. Whether it
    /// is removed comes from the callable's actual binding, never its spelling.
    fn bind_receiver(&mut self, bound: bool) {
        if !self.implicit_receiver {
            return;
        }
        if bound {
            self.params.remove(0);
            self.posonly_cut = self.posonly_cut.saturating_sub(1);
        } else {
            self.posonly_cut = self.posonly_cut.max(1);
        }
        self.implicit_receiver = false;
    }
}

fn split_text_signature_tokens(payload: &str) -> Option<Vec<String>> {
    let mut tokens: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut depth: i64 = 0;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for ch in payload.chars() {
        if let Some(active_quote) = quote {
            current.push(ch);
            if escaped {
                escaped = false;
                continue;
            }
            if ch == '\\' {
                escaped = true;
                continue;
            }
            if ch == active_quote {
                quote = None;
            }
            continue;
        }

        if ch == '\'' || ch == '"' {
            quote = Some(ch);
            current.push(ch);
            continue;
        }
        match ch {
            '(' | '[' | '{' => {
                depth += 1;
                current.push(ch);
            }
            ')' | ']' | '}' => {
                depth = (depth - 1).max(0);
                current.push(ch);
            }
            ',' if depth == 0 => {
                let token = current.trim();
                if !token.is_empty() {
                    tokens.push(token.to_string());
                }
                current.clear();
            }
            _ => current.push(ch),
        }
    }
    if quote.is_some() || depth != 0 {
        return None;
    }
    let tail = current.trim();
    if !tail.is_empty() {
        tokens.push(tail.to_string());
    }
    Some(tokens)
}

fn parse_text_default(value: &str) -> Option<TextDefaultValue> {
    let trimmed = value.trim();
    match trimmed {
        "None" => return Some(TextDefaultValue::None),
        "True" => return Some(TextDefaultValue::Bool(true)),
        "False" => return Some(TextDefaultValue::Bool(false)),
        "..." => return Some(TextDefaultValue::Ellipsis),
        "()" => return Some(TextDefaultValue::EmptyTuple),
        _ => {}
    }

    fn unescape_text_sig_string(value: &str) -> String {
        // Best-effort unescape for CPython `__text_signature__` string literals.
        // This is intentionally minimal: it covers the escapes we rely on for parity
        // in builtin defaults (notably `print(end='\\n')`).
        let mut out = String::with_capacity(value.len());
        let mut chars = value.chars();
        while let Some(ch) = chars.next() {
            if ch != '\\' {
                out.push(ch);
                continue;
            }
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('r') => out.push('\r'),
                Some('a') => out.push('\x07'),
                Some('b') => out.push('\x08'),
                Some('f') => out.push('\x0c'),
                Some('v') => out.push('\x0b'),
                Some('\\') => out.push('\\'),
                Some('\'') => out.push('\''),
                Some('\"') => out.push('\"'),
                Some(other) => {
                    // Preserve unknown escapes as literal.
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        }
        out
    }

    if let Some(inner) = trimmed
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
    {
        return Some(TextDefaultValue::String(unescape_text_sig_string(inner)));
    }
    if let Some(inner) = trimmed
        .strip_prefix('\'')
        .and_then(|rest| rest.strip_suffix('\''))
    {
        return Some(TextDefaultValue::String(unescape_text_sig_string(inner)));
    }

    if trimmed.chars().any(|ch| matches!(ch, '.' | 'e' | 'E'))
        && let Ok(value) = trimmed.parse::<f64>()
    {
        return Some(TextDefaultValue::Float(value));
    }
    if let Ok(value) = trimmed.parse::<i64>() {
        return Some(TextDefaultValue::Int(value));
    }
    None
}

fn parse_text_signature(text: &str) -> Option<ParsedTextSignature> {
    let trimmed = text.trim();
    if trimmed.is_empty() || !trimmed.starts_with('(') || !trimmed.ends_with(')') {
        return None;
    }
    let inner = trimmed[1..trimmed.len().saturating_sub(1)].trim();
    if inner.is_empty() {
        return Some(ParsedTextSignature::default());
    }

    let tokens = split_text_signature_tokens(inner)?;
    let mut parsed = ParsedTextSignature::default();
    let mut saw_posonly_marker = false;
    let mut kwonly = false;
    for token in tokens {
        if token == "/" {
            if saw_posonly_marker {
                return None;
            }
            saw_posonly_marker = true;
            parsed.posonly_cut = parsed.params.len();
            continue;
        }
        if token == "*" {
            kwonly = true;
            continue;
        }
        if let Some(name) = token.strip_prefix("**") {
            let normalized = name.trim();
            if normalized.is_empty() {
                return None;
            }
            parsed.varkw = Some(normalized.to_string());
            continue;
        }
        if let Some(name) = token.strip_prefix('*') {
            let normalized = name.trim();
            if normalized.is_empty() {
                return None;
            }
            parsed.vararg = Some(normalized.to_string());
            kwonly = true;
            continue;
        }

        let (name, default, declares_default) = if let Some((head, tail)) = token.split_once('=') {
            (head.trim(), parse_text_default(tail), true)
        } else {
            (token.trim(), None, false)
        };
        if name.is_empty() {
            return None;
        }
        let name = if let Some(receiver) = name.strip_prefix('$') {
            if receiver.is_empty()
                || !parsed.params.is_empty()
                || kwonly
                || saw_posonly_marker
                || parsed.implicit_receiver
            {
                return None;
            }
            parsed.implicit_receiver = true;
            receiver
        } else {
            name
        };
        if name.contains('$') {
            return None;
        }
        let kind = if kwonly {
            TextParamKind::KeywordOnly
        } else {
            TextParamKind::PositionalOrKeyword
        };
        parsed.params.push(TextParamSpec {
            name: name.to_string(),
            kind,
            default,
            declares_default,
        });
    }
    Some(parsed)
}

/// The Argument Clinic parameters of a native method descriptor, read from
/// its declared `__text_signature__`: one name per ABI slot, the `$self`
/// receiver and every positional-only parameter empty (CPython's
/// `_PyArg_Parser` keyword list), and one default per trailing parameter
/// that declares one. Owned defaults are released on drop.
pub(crate) struct DeclaredMethodParameters<'a, 'py> {
    py: &'a crate::PyToken<'py>,
    pub(crate) names: Vec<Vec<u8>>,
    pub(crate) defaults: Vec<u64>,
    owned: Vec<u64>,
}

impl Drop for DeclaredMethodParameters<'_, '_> {
    fn drop(&mut self) {
        dec_owned_bits(self.py, &self.owned);
    }
}

/// The named binding a method descriptor's text signature declares, when the
/// signature has a `$self` receiver, `arity` ABI slots, at least one
/// parameter a caller may pass by keyword, and no keyword-only, `*args` or
/// `**kwargs` parameter. A default comes from `declared` (the constructor's
/// trailing defaults, which may hold the missing sentinel the body expects),
/// else from the signature, else the missing sentinel for a default the
/// signature cannot spell (`sep=<unrepresentable>`). `Ok(None)`: the
/// signature declares no such binding. `Err`: an allocation failed and an
/// exception is pending.
pub(crate) fn declared_method_parameters<'a, 'py>(
    py: &'a crate::PyToken<'py>,
    text: &str,
    arity: usize,
    declared: &[u64],
) -> Result<Option<DeclaredMethodParameters<'a, 'py>>, ()> {
    let Some(parsed) = parse_text_signature(text) else {
        return Ok(None);
    };
    if !parsed.implicit_receiver
        || parsed.vararg.is_some()
        || parsed.varkw.is_some()
        || parsed.params.len() != arity
        || parsed.posonly_cut >= arity
        || declared.len() >= arity
        || parsed
            .params
            .iter()
            .any(|param| param.kind != TextParamKind::PositionalOrKeyword)
    {
        return Ok(None);
    }
    let declared_start = arity - declared.len();
    let signature_start = parsed
        .params
        .iter()
        .rposition(|param| !param.declares_default)
        .map_or(0, |index| index + 1);
    if signature_start == 0 {
        // The receiver never has a default.
        return Ok(None);
    }
    let mut binding = DeclaredMethodParameters {
        py,
        names: Vec::with_capacity(arity),
        defaults: Vec::new(),
        owned: Vec::new(),
    };
    for (index, param) in parsed.params.iter().enumerate() {
        binding
            .names
            .push(if index == 0 || index < parsed.posonly_cut {
                Vec::new()
            } else {
                param.name.as_bytes().to_vec()
            });
    }
    for (index, param) in parsed
        .params
        .iter()
        .enumerate()
        .skip(signature_start.min(declared_start))
    {
        let bits = if index >= declared_start {
            declared[index - declared_start]
        } else if let Some(default) = &param.default {
            default_value_bits(py, default, &mut binding.owned).ok_or(())?
        } else {
            crate::missing_bits(py)
        };
        binding.defaults.push(bits);
    }
    Ok(Some(binding))
}

fn alloc_owned_string_bits(
    _py: &crate::PyToken<'_>,
    value: &str,
    owned: &mut Vec<u64>,
) -> Option<u64> {
    let ptr = alloc_string(_py, value.as_bytes());
    if ptr.is_null() {
        return None;
    }
    let bits = MoltObject::from_ptr(ptr).bits();
    owned.push(bits);
    Some(bits)
}

fn alloc_owned_tuple_bits(
    _py: &crate::PyToken<'_>,
    elems: &[u64],
    owned: &mut Vec<u64>,
) -> Option<u64> {
    let bits = alloc_tuple_bits(_py, elems);
    if obj_from_bits(bits).is_none() {
        return None;
    }
    owned.push(bits);
    Some(bits)
}

fn alloc_owned_dict_bits(
    _py: &crate::PyToken<'_>,
    pairs: &[u64],
    owned: &mut Vec<u64>,
) -> Option<u64> {
    let ptr = alloc_dict_with_pairs(_py, pairs);
    if ptr.is_null() {
        return None;
    }
    let bits = MoltObject::from_ptr(ptr).bits();
    owned.push(bits);
    Some(bits)
}

fn default_value_bits(
    _py: &crate::PyToken<'_>,
    default: &TextDefaultValue,
    owned: &mut Vec<u64>,
) -> Option<u64> {
    match default {
        TextDefaultValue::None => Some(MoltObject::none().bits()),
        TextDefaultValue::Bool(value) => Some(MoltObject::from_bool(*value).bits()),
        TextDefaultValue::Ellipsis => {
            let bits = crate::ellipsis_bits(_py);
            if obj_from_bits(bits).is_none() {
                None
            } else {
                Some(bits)
            }
        }
        TextDefaultValue::EmptyTuple => {
            let bits = alloc_empty_tuple_bits(_py);
            if obj_from_bits(bits).is_none() {
                None
            } else {
                owned.push(bits);
                Some(bits)
            }
        }
        TextDefaultValue::Int(value) => Some(int_bits_from_i64(_py, *value)),
        TextDefaultValue::Float(value) => Some(MoltObject::from_float(*value).bits()),
        TextDefaultValue::String(value) => alloc_owned_string_bits(_py, value, owned),
    }
}

fn signature_payload_from_parsed_text(
    _py: &crate::PyToken<'_>,
    parsed: ParsedTextSignature,
) -> Option<u64> {
    let mut owned: Vec<u64> = Vec::new();

    let positional_params: Vec<&TextParamSpec> = parsed
        .params
        .iter()
        .filter(|param| param.kind == TextParamKind::PositionalOrKeyword)
        .collect();
    let kwonly_params: Vec<&TextParamSpec> = parsed
        .params
        .iter()
        .filter(|param| param.kind == TextParamKind::KeywordOnly)
        .collect();

    let mut arg_name_bits: Vec<u64> = Vec::with_capacity(positional_params.len());
    for param in &positional_params {
        let Some(bits) = alloc_owned_string_bits(_py, &param.name, &mut owned) else {
            dec_owned_bits(_py, &owned);
            return None;
        };
        arg_name_bits.push(bits);
    }
    let mut kwonly_name_bits: Vec<u64> = Vec::with_capacity(kwonly_params.len());
    for param in &kwonly_params {
        let Some(bits) = alloc_owned_string_bits(_py, &param.name, &mut owned) else {
            dec_owned_bits(_py, &owned);
            return None;
        };
        kwonly_name_bits.push(bits);
    }

    let vararg_bits = if let Some(name) = parsed.vararg.as_deref() {
        let Some(bits) = alloc_owned_string_bits(_py, name, &mut owned) else {
            dec_owned_bits(_py, &owned);
            return None;
        };
        bits
    } else {
        MoltObject::none().bits()
    };
    let varkw_bits = if let Some(name) = parsed.varkw.as_deref() {
        let Some(bits) = alloc_owned_string_bits(_py, name, &mut owned) else {
            dec_owned_bits(_py, &owned);
            return None;
        };
        bits
    } else {
        MoltObject::none().bits()
    };

    let mut positional_defaults: Vec<Option<u64>> = Vec::with_capacity(positional_params.len());
    for param in &positional_params {
        let Some(default) = param.default.as_ref() else {
            positional_defaults.push(None);
            continue;
        };
        let Some(bits) = default_value_bits(_py, default, &mut owned) else {
            dec_owned_bits(_py, &owned);
            return None;
        };
        positional_defaults.push(Some(bits));
    }
    let mut defaults_bits_vec: Vec<u64> = Vec::new();
    if let Some(default_start) = positional_defaults.iter().position(Option::is_some) {
        if positional_defaults[default_start..]
            .iter()
            .any(Option::is_none)
        {
            dec_owned_bits(_py, &owned);
            return None;
        }
        defaults_bits_vec.extend(
            positional_defaults[default_start..]
                .iter()
                .filter_map(|value| *value),
        );
    }

    let mut kwdefault_pairs: Vec<u64> = Vec::new();
    for (index, param) in kwonly_params.iter().enumerate() {
        let Some(default) = param.default.as_ref() else {
            continue;
        };
        let Some(default_bits) = default_value_bits(_py, default, &mut owned) else {
            dec_owned_bits(_py, &owned);
            return None;
        };
        kwdefault_pairs.push(kwonly_name_bits[index]);
        kwdefault_pairs.push(default_bits);
    }

    let Some(arg_names_bits) = alloc_owned_tuple_bits(_py, &arg_name_bits, &mut owned) else {
        dec_owned_bits(_py, &owned);
        return None;
    };
    let posonly = parsed.posonly_cut.min(positional_params.len()) as i64;
    let Some(kwonly_names_bits) = alloc_owned_tuple_bits(_py, &kwonly_name_bits, &mut owned) else {
        dec_owned_bits(_py, &owned);
        return None;
    };
    let Some(defaults_bits) = alloc_owned_tuple_bits(_py, &defaults_bits_vec, &mut owned) else {
        dec_owned_bits(_py, &owned);
        return None;
    };
    let Some(kwdefaults_bits) = alloc_owned_dict_bits(_py, &kwdefault_pairs, &mut owned) else {
        dec_owned_bits(_py, &owned);
        return None;
    };

    let out = make_signature_payload(
        _py,
        arg_names_bits,
        posonly,
        kwonly_names_bits,
        vararg_bits,
        varkw_bits,
        defaults_bits,
        kwdefaults_bits,
    );
    dec_owned_bits(_py, &owned);
    if obj_from_bits(out).is_none() {
        None
    } else {
        Some(out)
    }
}

fn signature_payload_from_text_attr(
    _py: &crate::PyToken<'_>,
    obj_bits: u64,
    attr_name: crate::NameId,
) -> Result<Option<u64>, u64> {
    let Some(attr_bits) = get_attr_optional(_py, obj_bits, attr_name)? else {
        return Ok(None);
    };
    if obj_from_bits(attr_bits).is_none() {
        return Ok(None);
    }
    let Some(text) = string_obj_to_owned(obj_from_bits(attr_bits)) else {
        dec_ref_bits(_py, attr_bits);
        return Ok(None);
    };
    dec_ref_bits(_py, attr_bits);
    let Some(mut parsed) = parse_text_signature(&text) else {
        return Ok(None);
    };
    if parsed.implicit_receiver {
        let receiver = get_attr_optional(_py, obj_bits, crate::NameId::DunderSelf)?;
        let bound = receiver.is_some_and(|bits| !obj_from_bits(bits).is_none());
        if let Some(bits) = receiver {
            dec_ref_bits(_py, bits);
        }
        parsed.bind_receiver(bound);
    }
    Ok(signature_payload_from_parsed_text(_py, parsed))
}

fn inspect_cleandoc_text(text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    let mut expanded = String::with_capacity(text.len());
    let mut col: usize = 0;
    for ch in text.chars() {
        if ch == '\t' {
            let spaces = 8 - (col % 8);
            for _ in 0..spaces {
                expanded.push(' ');
            }
            col += spaces;
        } else if ch == '\r' || ch == '\n' {
            expanded.push(ch);
            col = 0;
        } else {
            expanded.push(ch);
            col += 1;
        }
    }

    let mut lines: Vec<&str> = expanded.lines().collect();
    while !lines.is_empty() && lines.first().is_some_and(|line| line.trim().is_empty()) {
        lines.remove(0);
    }
    while !lines.is_empty() && lines.last().is_some_and(|line| line.trim().is_empty()) {
        lines.pop();
    }
    if lines.is_empty() {
        return String::new();
    }

    let mut indent: Option<usize> = None;
    for line in &lines {
        let stripped = line.trim_start();
        if stripped.is_empty() {
            continue;
        }
        let margin = line.len() - stripped.len();
        indent = Some(match indent {
            Some(current) => current.min(margin),
            None => margin,
        });
    }
    let indent = indent.unwrap_or(0);
    let mut out = String::new();
    for (idx, line) in lines.iter().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        if indent >= line.len() {
            continue;
        }
        out.push_str(&line[indent..]);
    }
    out
}

fn inspect_cleandoc_impl(_py: &crate::PyToken<'_>, doc_bits: u64) -> u64 {
    if !is_truthy(_py, obj_from_bits(doc_bits)) {
        return state_string(_py, b"");
    }
    let Some(ptr) = maybe_ptr_from_bits(doc_bits) else {
        return raise_exception(
            _py,
            BuiltinExc::TypeError,
            "inspect.cleandoc() argument must be str",
        );
    };
    unsafe {
        if crate::object_type_id(ptr) != TYPE_ID_STRING {
            return raise_exception(
                _py,
                BuiltinExc::TypeError,
                "inspect.cleandoc() argument must be str",
            );
        }
    }
    let Some(bytes) = string_obj_to_owned(obj_from_bits(doc_bits)) else {
        return raise_exception(
            _py,
            BuiltinExc::TypeError,
            "inspect.cleandoc() argument must be str",
        );
    };
    let cleaned = inspect_cleandoc_text(&bytes);
    state_string(_py, cleaned.as_bytes())
}

pub(crate) fn molt_inspect_signature_data_attached_body(
    _py: &crate::PyToken<'_>,
    obj_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let builtins = crate::builtins::classes::builtin_classes(_py);
        let is_builtin_fn = builtins.is_native_callable_class(type_of_bits(_py, obj_bits));

        // Prefer `__text_signature__` when present (CPython parity), but only for objects where
        // CPython uses it for signature discovery (builtin functions and types). Avoid inheriting
        // `object.__text_signature__` across arbitrary instances.
        if let Some(ptr) = maybe_ptr_from_bits(obj_bits) {
            let type_id = unsafe { object_type_id(ptr) };
            if is_builtin_fn || type_id == TYPE_ID_FUNCTION || type_id == TYPE_ID_TYPE {
                let sig_from_text = match signature_payload_from_text_attr(
                    _py,
                    obj_bits,
                    crate::NameId::DunderTextSignature,
                ) {
                    Ok(value) => value,
                    Err(err) => return err,
                };
                if let Some(sig_bits) = sig_from_text {
                    return sig_bits;
                }
            }
        }

        if is_builtin_fn {
            return raise_exception(
                _py,
                BuiltinExc::ValueError,
                "no signature found for builtin callable",
            );
        }

        // For Molt-defined (non-builtin) functions, prefer compiler-provided signature metadata.
        // For runtime-created builtins, do not use Molt metadata or `__code__` fallbacks.
        if !is_builtin_fn {
            let molt_args =
                match get_attr_optional(_py, obj_bits, crate::NameId::DunderMoltArgNames) {
                    Ok(value) => value,
                    Err(err) => return err,
                };
            if let Some(arg_names_bits) = molt_args
                && !obj_from_bits(arg_names_bits).is_none()
            {
                return match signature_payload_from_molt(_py, obj_bits, arg_names_bits) {
                    Ok(bits) => bits,
                    Err(err) => err,
                };
            }
        }

        let code_bits_opt = match get_attr_optional(_py, obj_bits, crate::NameId::DunderCode) {
            Ok(value) => value,
            Err(err) => return err,
        };
        if let Some(code_bits) = code_bits_opt
            && !obj_from_bits(code_bits).is_none()
        {
            if !is_builtin_fn {
                let out = match signature_payload_from_code(_py, obj_bits, code_bits) {
                    Ok(Some(bits)) => bits,
                    Ok(None) => MoltObject::none().bits(),
                    Err(err) => err,
                };
                dec_ref_bits(_py, code_bits);
                if !obj_from_bits(out).is_none() {
                    return out;
                }
            } else {
                dec_ref_bits(_py, code_bits);
            }
        }

        MoltObject::none().bits()
    })
}

pub(crate) fn molt_inspect_cleandoc_attached_body(_py: &crate::PyToken<'_>, doc_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, { inspect_cleandoc_impl(_py, doc_bits) })
}

pub(crate) fn molt_inspect_currentframe_attached_body(_py: &crate::PyToken<'_>) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        // The runtime intrinsic has no Python frame. Skip only the compiled
        // inspect.currentframe wrapper; an absent caller maps to None, while
        // materialization errors remain pending.
        match crate::builtins::frames::frame_at_depth(_py, 1) {
            Ok(Some(bits)) => bits,
            Ok(None) | Err(()) => MoltObject::none().bits(),
        }
    })
}

pub(crate) fn molt_inspect_getdoc_attached_body(_py: &crate::PyToken<'_>, obj_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let Some(doc_bits) = (match get_attr_optional(_py, obj_bits, crate::NameId::DunderDoc) {
            Ok(value) => value,
            Err(err) => return err,
        }) else {
            return MoltObject::none().bits();
        };
        if obj_from_bits(doc_bits).is_none() {
            return MoltObject::none().bits();
        }
        let out = inspect_cleandoc_impl(_py, doc_bits);
        dec_ref_bits(_py, doc_bits);
        out
    })
}

pub(crate) fn molt_inspect_getmembers_attached_body(
    _py: &crate::PyToken<'_>,
    obj_bits: u64,
    predicate_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let names_bits = molt_dir_builtin_attached_body(_py, obj_bits);
        if exception_pending(_py) {
            return MoltObject::none().bits();
        }
        let Some(names) = decode_value_list(_py, obj_from_bits(names_bits)) else {
            if !obj_from_bits(names_bits).is_none() {
                dec_ref_bits(_py, names_bits);
            }
            if exception_pending(_py) {
                return MoltObject::none().bits();
            }
            return raise_exception(
                _py,
                BuiltinExc::TypeError,
                "dir() did not return a sequence",
            );
        };
        let mut pairs: Vec<u64> = Vec::new();
        let mut owned_pairs: Vec<u64> = Vec::new();
        for &name_bits in names.iter() {
            let value_bits = match crate::lookup_attribute(_py, obj_bits, name_bits) {
                crate::AttributeLookup::Found(bits) => bits,
                crate::AttributeLookup::Missing => continue,
                crate::AttributeLookup::Error => {
                    for bits in owned_pairs {
                        dec_ref_bits(_py, bits);
                    }
                    dec_ref_bits(_py, names_bits);
                    return MoltObject::none().bits();
                }
            };
            let mut keep = true;
            if !obj_from_bits(predicate_bits).is_none() {
                let pred_bits = unsafe { call_callable1(_py, predicate_bits, value_bits) };
                if exception_pending(_py) {
                    if !obj_from_bits(value_bits).is_none() {
                        dec_ref_bits(_py, value_bits);
                    }
                    for bits in owned_pairs {
                        dec_ref_bits(_py, bits);
                    }
                    if !obj_from_bits(names_bits).is_none() {
                        dec_ref_bits(_py, names_bits);
                    }
                    return MoltObject::none().bits();
                }
                keep = is_truthy(_py, obj_from_bits(pred_bits));
                if !obj_from_bits(pred_bits).is_none() {
                    dec_ref_bits(_py, pred_bits);
                }
            }
            if keep {
                let pair_ptr = alloc_tuple(_py, &[name_bits, value_bits]);
                if pair_ptr.is_null() {
                    if !obj_from_bits(value_bits).is_none() {
                        dec_ref_bits(_py, value_bits);
                    }
                    for bits in owned_pairs {
                        dec_ref_bits(_py, bits);
                    }
                    if !obj_from_bits(names_bits).is_none() {
                        dec_ref_bits(_py, names_bits);
                    }
                    return MoltObject::none().bits();
                }
                let pair_bits = MoltObject::from_ptr(pair_ptr).bits();
                pairs.push(pair_bits);
                owned_pairs.push(pair_bits);
            }
            if !obj_from_bits(value_bits).is_none() {
                dec_ref_bits(_py, value_bits);
            }
        }
        let list_ptr = alloc_list(_py, &pairs);
        for bits in owned_pairs {
            dec_ref_bits(_py, bits);
        }
        if !obj_from_bits(names_bits).is_none() {
            dec_ref_bits(_py, names_bits);
        }
        if list_ptr.is_null() {
            MoltObject::none().bits()
        } else {
            MoltObject::from_ptr(list_ptr).bits()
        }
    })
}

pub(crate) fn molt_inspect_isfunction_attached_body(
    _py: &crate::PyToken<'_>,
    obj_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        MoltObject::from_bool(type_of_bits(_py, obj_bits) == crate::builtin_classes(_py).function)
            .bits()
    })
}

pub(crate) fn molt_inspect_isclass_attached_body(_py: &crate::PyToken<'_>, obj_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let has_mro = match has_attr(_py, obj_bits, crate::NameId::DunderMro) {
            Ok(value) => value,
            Err(err) => return err,
        };
        MoltObject::from_bool(has_mro).bits()
    })
}

pub(crate) fn molt_inspect_ismodule_attached_body(_py: &crate::PyToken<'_>, obj_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let has_dict = match has_attr(_py, obj_bits, crate::NameId::DunderDict) {
            Ok(value) => value,
            Err(err) => return err,
        };
        if !has_dict {
            return MoltObject::from_bool(false).bits();
        }
        let has_name = match has_attr(_py, obj_bits, crate::NameId::DunderName) {
            Ok(value) => value,
            Err(err) => return err,
        };
        MoltObject::from_bool(has_name).bits()
    })
}

pub(crate) fn molt_inspect_iscoroutine_attached_body(
    _py: &crate::PyToken<'_>,
    obj_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        MoltObject::from_bool(crate::async_rt::generators::is_native_coroutine_bits(
            obj_bits,
        ))
        .bits()
    })
}

pub(crate) fn molt_inspect_iscoroutinefunction_attached_body(
    _py: &crate::PyToken<'_>,
    obj_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        if let Some(kind) = callable_execution_kind(_py, obj_bits) {
            return MoltObject::from_bool(kind == CodeExecutionKind::Coroutine).bits();
        }
        let flags = match code_flags_from_attr(_py, obj_bits, crate::NameId::DunderCode) {
            Ok(value) => value,
            Err(err) => return err,
        };
        MoltObject::from_bool((flags & 0x80) != 0).bits()
    })
}

pub(crate) fn molt_inspect_isasyncgenfunction_attached_body(
    _py: &crate::PyToken<'_>,
    obj_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        if let Some(kind) = callable_execution_kind(_py, obj_bits) {
            return MoltObject::from_bool(kind == CodeExecutionKind::AsyncGenerator).bits();
        }
        let flags = match code_flags_from_attr(_py, obj_bits, crate::NameId::DunderCode) {
            Ok(value) => value,
            Err(err) => return err,
        };
        MoltObject::from_bool((flags & 0x200) != 0).bits()
    })
}

pub(crate) fn molt_inspect_isgeneratorfunction_attached_body(
    _py: &crate::PyToken<'_>,
    obj_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        if let Some(kind) = callable_execution_kind(_py, obj_bits) {
            return MoltObject::from_bool(kind == CodeExecutionKind::Generator).bits();
        }
        let flags = match code_flags_from_attr(_py, obj_bits, crate::NameId::DunderCode) {
            Ok(value) => value,
            Err(err) => return err,
        };
        MoltObject::from_bool((flags & 0x20) != 0).bits()
    })
}

/// The native portion of inspect.isawaitable. The stdlib owns the live
/// collections.abc.Awaitable check, including registered virtual subclasses.
pub(crate) fn molt_inspect_isnativeawaitable_attached_body(
    _py: &crate::PyToken<'_>,
    obj_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        MoltObject::from_bool(
            crate::async_rt::generators::is_native_python_awaitable_bits(obj_bits),
        )
        .bits()
    })
}

pub(crate) fn molt_inspect_getgeneratorstate_attached_body(
    _py: &crate::PyToken<'_>,
    gen_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let running = match attr_truthy(_py, gen_bits, crate::NameId::GiRunning) {
            Ok(value) => value,
            Err(err) => return err,
        };
        if running {
            return state_string(_py, b"GEN_RUNNING");
        }
        // CPython reads the frame state through `gi_suspended`; only a
        // generator that is neither running nor suspended needs its frame.
        match attr_truthy(_py, gen_bits, crate::NameId::GiSuspended) {
            Ok(true) => return state_string(_py, b"GEN_SUSPENDED"),
            Ok(false) => {}
            Err(err) => return err,
        }
        let frame_bits = match get_attr_optional(_py, gen_bits, crate::NameId::GiFrame) {
            Ok(value) => value,
            Err(err) => return err,
        };
        match frame_bits {
            Some(frame_bits) if !obj_from_bits(frame_bits).is_none() => {
                dec_ref_bits(_py, frame_bits);
                state_string(_py, b"GEN_CREATED")
            }
            _ => state_string(_py, b"GEN_CLOSED"),
        }
    })
}

pub(crate) fn molt_inspect_getasyncgenstate_attached_body(
    _py: &crate::PyToken<'_>,
    agen_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let running = match attr_truthy(_py, agen_bits, crate::NameId::AgRunning) {
            Ok(value) => value,
            Err(err) => return err,
        };
        if running {
            return state_string(_py, b"AGEN_RUNNING");
        }
        match attr_truthy(_py, agen_bits, crate::NameId::AgSuspended) {
            Ok(true) => return state_string(_py, b"AGEN_SUSPENDED"),
            Ok(false) => {}
            Err(err) => return err,
        }
        let frame_bits = match get_attr_optional(_py, agen_bits, crate::NameId::AgFrame) {
            Ok(value) => value,
            Err(err) => return err,
        };
        match frame_bits {
            Some(frame_bits) if !obj_from_bits(frame_bits).is_none() => {
                dec_ref_bits(_py, frame_bits);
                state_string(_py, b"AGEN_CREATED")
            }
            _ => state_string(_py, b"AGEN_CLOSED"),
        }
    })
}

pub(crate) fn molt_inspect_getcoroutinestate_attached_body(
    _py: &crate::PyToken<'_>,
    coro_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        // A native coroutine answers from its lifecycle, as CPython's
        // `getcoroutinestate` reads `cr_running`, `cr_suspended` and
        // `cr_frame`: a coroutine that never ran is created, whatever its
        // frame's location word holds.
        if crate::async_rt::generators::is_native_coroutine_bits(coro_bits) {
            let ptr = obj_from_bits(coro_bits)
                .as_ptr()
                .expect("a native coroutine is an object");
            let flags = unsafe { (*crate::header_from_obj_ptr(ptr)).load_synchronized_flags() };
            let state: &[u8] = if flags & crate::object::HEADER_FLAG_CORO_RUNNING != 0 {
                b"CORO_RUNNING"
            } else if crate::object::object_poll_fn(ptr) == 0
                || flags & crate::object::HEADER_FLAG_TASK_DONE != 0
            {
                b"CORO_CLOSED"
            } else if flags & crate::object::HEADER_FLAG_CORO_STARTED != 0 {
                b"CORO_SUSPENDED"
            } else {
                b"CORO_CREATED"
            };
            return state_string(_py, state);
        }
        let running = match attr_truthy(_py, coro_bits, crate::NameId::CrRunning) {
            Ok(value) => value,
            Err(err) => return err,
        };
        if running {
            return state_string(_py, b"CORO_RUNNING");
        }

        let frame_bits = match get_attr_optional(_py, coro_bits, crate::NameId::CrFrame) {
            Ok(value) => value,
            Err(err) => return err,
        };

        let selected_frame = if let Some(frame_bits) = frame_bits {
            if obj_from_bits(frame_bits).is_none() {
                None
            } else {
                Some(frame_bits)
            }
        } else {
            let gi_running = match attr_truthy(_py, coro_bits, crate::NameId::GiRunning) {
                Ok(value) => value,
                Err(err) => return err,
            };
            if gi_running {
                return state_string(_py, b"CORO_RUNNING");
            }
            match get_attr_optional(_py, coro_bits, crate::NameId::GiFrame) {
                Ok(value) => value,
                Err(err) => return err,
            }
            .filter(|&bits| !obj_from_bits(bits).is_none())
        };

        let Some(frame_bits) = selected_frame else {
            return state_string(_py, b"CORO_CLOSED");
        };
        let lasti = match frame_lasti(_py, frame_bits) {
            Ok(value) => value,
            Err(err) => return err,
        };
        if lasti == -1 {
            return state_string(_py, b"CORO_CREATED");
        }
        state_string(_py, b"CORO_SUSPENDED")
    })
}

#[cfg(test)]
mod text_signature_tests {
    use super::*;

    #[test]
    fn clinic_receiver_binding_preserves_cpython_parameter_boundaries() {
        // CPython 3.12/3.13/3.14 observations: module-bound builtins,
        // bound methods and unbound descriptors use the same Clinic marker.
        for (text, bound, names, posonly) in [
            (
                "($module, source, globals=None, locals=None, /)",
                true,
                vec!["source", "globals", "locals"],
                3,
            ),
            (
                "($module, source, /, globals=None, locals=None)",
                true,
                vec!["source", "globals", "locals"],
                1,
            ),
            (
                "($module, /, base, exp, mod=None)",
                true,
                vec!["base", "exp", "mod"],
                0,
            ),
            ("($self, object, /)", true, vec!["object"], 1),
            ("($self, object, /)", false, vec!["self", "object"], 2),
            (
                "($type, iterable, value=None, /)",
                true,
                vec!["iterable", "value"],
                2,
            ),
            ("($self, value)", false, vec!["self", "value"], 1),
            ("(self, value)", true, vec!["self", "value"], 0),
        ] {
            let mut parsed = parse_text_signature(text).unwrap();
            parsed.bind_receiver(bound);
            assert_eq!(
                parsed
                    .params
                    .iter()
                    .map(|p| p.name.as_str())
                    .collect::<Vec<_>>(),
                names
            );
            assert_eq!(parsed.posonly_cut, posonly);
        }
        let mut variadic = parse_text_signature("($module, /, *args, **kws)").unwrap();
        variadic.bind_receiver(true);
        assert!(variadic.params.is_empty());
        assert_eq!(variadic.posonly_cut, 0);
        assert_eq!(variadic.vararg.as_deref(), Some("args"));
        assert_eq!(variadic.varkw.as_deref(), Some("kws"));
        for malformed in ["($)", "(x, $self)", "($self, $other)", "(*, $self)"] {
            assert!(parse_text_signature(malformed).is_none(), "{malformed}");
        }
    }

    #[test]
    fn declared_method_parameters_follow_the_clinic_signature() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let missing = crate::missing_bits(py);
            let none = MoltObject::none().bits();
            let minus_one = MoltObject::from_int(-1).bits();
            let names = |binding: &DeclaredMethodParameters<'_, '_>| -> Vec<String> {
                binding
                    .names
                    .iter()
                    .map(|name| String::from_utf8(name.clone()).unwrap())
                    .collect()
            };
            // The constructor's trailing default wins; the signature fills
            // the rest; an unspellable default is the missing sentinel.
            let split = declared_method_parameters(
                py,
                "($self, /, sep=None, maxsplit=-1)",
                3,
                &[minus_one],
            )
            .unwrap()
            .unwrap();
            assert_eq!(names(&split), ["", "sep", "maxsplit"]);
            assert_eq!(split.defaults, [none, minus_one]);
            let translate =
                declared_method_parameters(py, "($self, table, /, delete=b'')", 3, &[missing])
                    .unwrap()
                    .unwrap();
            assert_eq!(names(&translate), ["", "", "delete"]);
            assert_eq!(translate.defaults, [missing]);
            let hex = declared_method_parameters(
                py,
                "($self, /, sep=<unrepresentable>, bytes_per_sep=1)",
                3,
                &[],
            )
            .unwrap()
            .unwrap();
            assert_eq!(names(&hex), ["", "sep", "bytes_per_sep"]);
            assert_eq!(hex.defaults, [missing, MoltObject::from_int(1).bits()]);
            // No keyword-capable parameter, a keyword-only or variadic one, a
            // module function or an ABI that differs from the signature.
            for (text, arity) in [
                ("($self, table, /)", 2),
                ("($self, /, length=1, byteorder='big', *, signed=False)", 4),
                ("($self, /, *args, **kwargs)", 1),
                ("($module, /, sep=None)", 1),
                ("($self, /, format, shape=<unrepresentable>)", 4),
            ] {
                assert!(
                    declared_method_parameters(py, text, arity, &[])
                        .unwrap()
                        .is_none(),
                    "{text}"
                );
            }
        });
    }
}

#[cfg(test)]
mod coroutine_identity_tests {
    use super::*;

    #[test]
    fn coroutine_shaped_public_attributes_do_not_make_a_native_coroutine() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(_py, {
            let function = crate::object::builders::alloc_test_function_obj(_py, 17, 0);
            assert!(!function.is_null());
            let bits = MoltObject::from_ptr(function).bits();
            unsafe {
                for name in [crate::NameId::CrCode, crate::NameId::CrFrame] {
                    assert!(crate::call::class_init::function_set_attr_name(
                        _py,
                        function,
                        name,
                        MoltObject::none().bits(),
                    ));
                }
            }
            assert_eq!(
                obj_from_bits(molt_inspect_iscoroutine_attached_body(_py, bits)).as_bool(),
                Some(false)
            );
            assert!(!exception_pending(_py));
            dec_ref_bits(_py, bits);
        });
    }
}

#[cfg(test)]
mod signature_snapshot_tests {
    use super::*;
    use crate::builtins::functions::alloc_runtime_function_obj;
    use std::sync::atomic::{AtomicU64, Ordering};

    static VARNAMES: AtomicU64 = AtomicU64::new(0);
    static VARARG: AtomicU64 = AtomicU64::new(0);
    static VARKW: AtomicU64 = AtomicU64::new(0);
    static DEFAULTS: AtomicU64 = AtomicU64::new(0);
    static KWDEFAULTS: AtomicU64 = AtomicU64::new(0);
    static FAIL: AtomicU64 = AtomicU64::new(0);
    static ERROR: AtomicU64 = AtomicU64::new(0);

    fn owners(bits: u64) -> u32 {
        unsafe {
            (*crate::object::header_from_obj_ptr(obj_from_bits(bits).as_ptr().unwrap()))
                .ref_count_snapshot()
        }
    }

    extern "C" fn signature_getattribute(__context: u64, _object: u64, name: u64) -> u64 {
        assert_eq!(
            __context,
            crate::state::molt_attached_context(),
            "Python callback context identity"
        );
        let __py = unsafe { crate::PyToken::from_attached_context(__context) };

        {
            let py = __py;
            let name = string_obj_to_owned(obj_from_bits(name)).unwrap();
            let bits = match name.as_str() {
                "co_flags" => return MoltObject::from_int(0x0c).bits(),
                "co_argcount" | "co_posonlyargcount" | "co_kwonlyargcount" => {
                    return MoltObject::from_int(0).bits();
                }
                "co_varnames" => VARNAMES.load(Ordering::SeqCst),
                "__defaults__" => {
                    crate::molt_list_clear_attached_body(py, VARNAMES.load(Ordering::SeqCst));
                    // Observer references keep a broken implementation safe to
                    // reject here, before it dereferences the remaining names.
                    assert_eq!(owners(VARARG.load(Ordering::SeqCst)), 2);
                    assert_eq!(owners(VARKW.load(Ordering::SeqCst)), 2);
                    if FAIL.load(Ordering::SeqCst) != 0 {
                        let out = raise_exception::<u64>(
                            py,
                            BuiltinExc::ValueError,
                            "signature defaults failed",
                        );
                        ERROR.store(
                            crate::exception_last_bits_noinc(py).unwrap(),
                            Ordering::SeqCst,
                        );
                        return out;
                    }
                    DEFAULTS.load(Ordering::SeqCst)
                }
                "__kwdefaults__" => KWDEFAULTS.load(Ordering::SeqCst),
                _ => {
                    return raise_exception::<u64>(
                        py,
                        BuiltinExc::AttributeError,
                        "missing signature field",
                    );
                }
            };
            crate::inc_ref_bits(py, bits);
            bits
        }
    }

    #[test]
    fn code_signature_retains_variadic_names_through_defaults_callbacks() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let name = dynamic_attr_name_bits(py, b"SignatureSnapshot").unwrap();
            let class = crate::molt_class_new_attached_body(py, name);
            crate::molt_class_set_base_attached_body(py, class, crate::builtin_classes(py).object);
            let getter_name = dynamic_attr_name_bits(py, b"__getattribute__").unwrap();
            let getter = MoltObject::from_ptr(alloc_runtime_function_obj(
                py,
                test_fn_ref!(signature_getattribute),
                2,
            ))
            .bits();
            crate::molt_set_attr_name_attached_body(py, class, getter_name, getter);
            let class_ptr = obj_from_bits(class).as_ptr().unwrap();
            unsafe {
                crate::object::class_finish_definition(py, class_ptr).unwrap();
            }
            let object = unsafe { crate::alloc_instance_for_class(py, class_ptr) };
            let vararg = MoltObject::from_ptr(alloc_string(py, b"vararg snapshot name")).bits();
            let varkw = MoltObject::from_ptr(alloc_string(py, b"varkw snapshot name")).bits();
            VARARG.store(vararg, Ordering::SeqCst);
            VARKW.store(varkw, Ordering::SeqCst);
            let defaults = alloc_empty_tuple_bits(py);
            let kwdefaults = alloc_empty_dict_bits(py);
            DEFAULTS.store(defaults, Ordering::SeqCst);
            KWDEFAULTS.store(kwdefaults, Ordering::SeqCst);
            for fail in [0, 1] {
                let names = MoltObject::from_ptr(alloc_list(py, &[vararg, varkw])).bits();
                VARNAMES.store(names, Ordering::SeqCst);
                FAIL.store(fail, Ordering::SeqCst);
                let out = signature_payload_from_code(py, object, object);
                if fail == 0 {
                    let payload = out.unwrap().unwrap();
                    assert!(!exception_pending(py));
                    let actual = unsafe {
                        crate::object::seq_access::with_immutable_tuple_slice(
                            obj_from_bits(payload).as_ptr().unwrap(),
                            |values| [values[3], values[4]],
                        )
                    }
                    .unwrap();
                    assert_eq!(actual, [vararg, varkw]);
                    assert_eq!(owners(vararg), 2, "observer plus signature payload");
                    dec_ref_bits(py, payload);
                } else {
                    assert!(out.is_err());
                    assert_eq!(
                        crate::exception_last_bits_noinc(py),
                        Some(ERROR.load(Ordering::SeqCst))
                    );
                    crate::molt_exception_clear_attached_body(py);
                }
                assert_eq!(owners(vararg), 1);
                assert_eq!(owners(varkw), 1);
                assert_eq!(owners(names), 1);
                dec_ref_bits(py, names);
            }
            // The attribute keys have already been observed above. Deny the
            // resource-accounted snapshot before any defaults callback runs.
            {
                use crate::resource::{LimitedTracker, ResourceLimits, set_tracker};
                assert!(crate::cpython_abi_hooks::register_cpython_hooks());
                let names = MoltObject::from_ptr(alloc_list(py, &[vararg, varkw])).bits();
                VARNAMES.store(names, Ordering::SeqCst);
                let reset = crate::test_support::restore_unlimited_tracker_on_drop();
                set_tracker(Box::new(LimitedTracker::new(&ResourceLimits {
                    max_allocations: Some(0),
                    ..ResourceLimits::default()
                })));
                assert!(signature_payload_from_code(py, object, object).is_err());
                crate::test_support::assert_and_clear_emergency_memory_error(py);
                drop(reset);
                dec_ref_bits(py, names);
            }
            for bits in [vararg, varkw, defaults, kwdefaults, object] {
                dec_ref_bits(py, bits);
            }
            unsafe {
                crate::object::heap_lifecycle::clear_cycle_edges(py, class_ptr);
            }
            for bits in [class, name, getter_name, getter] {
                dec_ref_bits(py, bits);
            }
            assert!(!exception_pending(py));
        });
    }
}

include!("../attached_exports_generated/builtins/inspect.rs");
