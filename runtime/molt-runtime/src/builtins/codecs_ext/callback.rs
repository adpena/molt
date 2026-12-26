//! Python/codecs.c callbacks consume the current exception fields, including
//! mutations made after construction. No registry lock survives the lookup.
use crate::TypeNameForm;
use crate::builtins::exceptions::{
    FieldFault, exception_field_is_missing, exception_is_instance, exception_typed_field_raw_bits,
    refuse_unicode_field, unicode_error_kind_for_class,
};
use crate::builtins::type_names::{full_name_from, object_type_name};
use crate::object::ops_encoding::SurrogateEncoding;
use crate::object::text_codec::{Handler, Replacement};
use crate::*;
use molt_obj_model::ExceptionTypedField as Field;
use molt_obj_model::exception_layout::UnicodeErrorConstructor as Kind;
use molt_obj_model::text_storage::code_points;

struct Span {
    start: isize,
    end: isize,
}

impl Span {
    // Objects/exceptions.c, _PyUnicodeError_GetParams. These aren't slice indices.
    fn adjusted(&self, len: usize) -> (usize, usize) {
        (
            (self.start.max(0) as usize).min(len.saturating_sub(1)),
            (self.end.max(1) as usize).min(len),
        )
    }
}

pub(super) fn apply(py: &PyToken<'_>, bits: u64, handler: Handler) -> u64 {
    let exc = obj_from_bits(bits);
    if handler == Handler::Strict {
        if exception_is_instance(py, bits) {
            return crate::molt_raise_attached_body(py, bits);
        }
        return raise_exception::<_>(
            py,
            BuiltinExc::TypeError,
            "codec must pass exception instance",
        );
    }
    let wrong_type = || {
        let name = object_type_name(
            py,
            full_name_from(py, 14, TypeNameForm::TpName200),
            exc.bits(),
        );
        raise_exception::<u64>(
            py,
            BuiltinExc::TypeError,
            &format!("don't know how to handle {name} in error callback"),
        )
    };
    let Some(ptr) = exc
        .as_ptr()
        .filter(|p| unsafe { object_type_id(*p) == TYPE_ID_EXCEPTION })
    else {
        return wrong_type();
    };
    let Some(kind) = unicode_error_kind_for_class(unsafe { object_class_bits(ptr) }) else {
        return wrong_type();
    };
    if (kind != Kind::Encode
        && matches!(handler, Handler::Xmlcharrefreplace | Handler::Namereplace))
        || (kind == Kind::Translate
            && matches!(handler, Handler::Surrogatepass | Handler::Surrogateescape))
    {
        return wrong_type();
    }
    let field = |id| unsafe { exception_typed_field_raw_bits(ptr, id) };
    let span = Span {
        start: field(Field::UnicodeStart).unwrap_or_default() as isize,
        end: field(Field::UnicodeEnd).unwrap_or_default() as isize,
    };
    let Some(object) = field(Field::UnicodeObject).filter(|b| !exception_field_is_missing(*b))
    else {
        return refuse_unicode_field(py, "object", FieldFault::Unset);
    };
    let encoding = if handler == Handler::Surrogatepass {
        let name = field(Field::UnicodeEncoding).filter(|bits| !exception_field_is_missing(*bits));
        let Some(name) = name else {
            return refuse_unicode_field(py, "encoding", FieldFault::Unset);
        };
        let Some(name) = string_obj_to_owned(obj_from_bits(name)) else {
            return refuse_unicode_field(py, "encoding", FieldFault::TextRequired);
        };
        SurrogateEncoding::parse(&name)
    } else {
        None
    };
    let result = if kind == Kind::Decode {
        let input = match crate::object::buffer_exports::ScopedBuffer::simple(py, object) {
            Ok(input) => input,
            Err(_) if exception_pending(py) => return MoltObject::none().bits(),
            Err(_) => return refuse_unicode_field(py, "object", FieldFault::BytesRequired),
        };
        let input = input.as_slice();
        let (start, end) = span.adjusted(input.len());
        handler
            .decode(input, start, end, encoding)
            .map(|(text, end)| (Replacement::Text(text), end))
    } else {
        let Some(result) = (unsafe {
            crate::object::ops_format::with_string_bytes(obj_from_bits(object), |text| {
                let (start, end) = span.adjusted(code_points(text).count());
                let points = code_points(text)
                    .skip(start)
                    .take(end.saturating_sub(start));
                handler
                    .encode(kind == Kind::Translate, points, encoding)
                    .map(|replacement| (replacement, end))
            })
        }) else {
            return refuse_unicode_field(py, "object", FieldFault::TextRequired);
        };
        result
    };
    let Some((replacement, end)) = result else {
        return crate::molt_raise_attached_body(py, bits);
    };
    let payload = match replacement {
        Replacement::Text(data) => alloc_string(py, &data),
        Replacement::Bytes(data) => alloc_bytes(py, &data),
    };
    if payload.is_null() {
        return MoltObject::none().bits();
    }
    crate::builtins::codecs::codec_result(py, MoltObject::from_ptr(payload).bits(), end)
}
