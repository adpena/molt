//! Python/codecs.c callbacks consume the current exception fields, including
//! mutations made after construction. No registry lock survives the lookup.
use crate::builtins::exceptions::{
    exception_field_is_missing, exception_is_instance, exception_typed_field_raw_bits,
    unicode_error_kind_for_class,
};
use crate::object::ops_encoding::{
    SurrogateEncoding, push_xmlcharref_ascii, unicode_escape_codepoint, unicode_name_escape,
};
use crate::*;
use molt_obj_model::ExceptionTypedField as Field;
use molt_obj_model::exception_layout::UnicodeErrorConstructor as Kind;
use molt_obj_model::text_storage::{code_points, push_backslash_bytes, push_code_point};

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Handler {
    Strict,
    Ignore,
    Replace,
    Xmlcharrefreplace,
    Backslashreplace,
    Namereplace,
    Surrogatepass,
    Surrogateescape,
}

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

enum Replacement {
    Text(Vec<u8>),
    Bytes(Vec<u8>),
}

impl Handler {
    fn decode(
        self,
        input: &[u8],
        span: Span,
        encoding: Option<SurrogateEncoding>,
    ) -> Option<(Replacement, usize)> {
        let (start, mut end) = span.adjusted(input.len());
        let mut out = Vec::new();
        let part = &input[start..end.max(start)];
        match self {
            Self::Ignore => (),
            Self::Replace => push_code_point(&mut out, 0xfffd),
            Self::Backslashreplace => push_backslash_bytes(&mut out, part),
            Self::Surrogateescape => {
                end = start;
                for &byte in part.iter().take(4).take_while(|b| **b >= 0x80) {
                    push_code_point(&mut out, 0xdc00 + u32::from(byte));
                    end += 1;
                }
                if end == start {
                    return None;
                }
            }
            Self::Surrogatepass => {
                let (point, width) = encoding?.decode(&input[start..])?;
                push_code_point(&mut out, point);
                end = start + width;
            }
            _ => return None,
        }
        Some((Replacement::Text(out), end))
    }

    fn text(
        self,
        kind: Kind,
        input: &[u8],
        span: Span,
        encoding: Option<SurrogateEncoding>,
    ) -> Option<(Replacement, usize)> {
        let (start, end) = span.adjusted(code_points(input).count());
        let mut out = Vec::new();
        if self == Self::Surrogatepass && encoding.is_none() {
            return None;
        }
        for point in code_points(input)
            .skip(start)
            .take(end.saturating_sub(start))
        {
            match self {
                Self::Ignore => break,
                Self::Replace if kind == Kind::Translate => push_code_point(&mut out, 0xfffd),
                Self::Replace => out.push(b'?'),
                Self::Backslashreplace => {
                    out.extend_from_slice(unicode_escape_codepoint(point).as_bytes())
                }
                Self::Xmlcharrefreplace => push_xmlcharref_ascii(&mut out, point),
                Self::Namereplace => out.extend_from_slice(unicode_name_escape(point).as_bytes()),
                Self::Surrogateescape if (0xdc80..=0xdcff).contains(&point) => {
                    out.push(point as u8)
                }
                Self::Surrogatepass => encoding?.encode(&mut out, point)?,
                _ => return None,
            }
        }
        let result = match self {
            Self::Surrogateescape | Self::Surrogatepass => Replacement::Bytes(out),
            _ => Replacement::Text(out),
        };
        Some((result, end))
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
        let name = type_name(py, exc);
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
        return raise_exception::<_>(py, BuiltinExc::TypeError, "object attribute not set");
    };
    let encoding = if handler == Handler::Surrogatepass {
        let Some(name) = field(Field::UnicodeEncoding)
            .filter(|b| !exception_field_is_missing(*b))
            .and_then(|b| string_obj_to_owned(obj_from_bits(b)))
        else {
            return raise_exception::<_>(
                py,
                BuiltinExc::TypeError,
                "encoding attribute must be str",
            );
        };
        SurrogateEncoding::parse(&name)
    } else {
        None
    };
    let result = if kind == Kind::Decode {
        let input = match crate::object::buffer_exports::ScopedBuffer::simple(py, object) {
            Ok(input) => input,
            Err(error) => return error.raise(py, "object attribute must be bytes"),
        };
        handler.decode(input.as_slice(), span, encoding)
    } else {
        let Some(result) = (unsafe {
            crate::object::ops_format::with_string_bytes(obj_from_bits(object), |text| {
                handler.text(kind, text, span, encoding)
            })
        }) else {
            return raise_exception::<_>(py, BuiltinExc::TypeError, "object attribute must be str");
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
    crate::builtins::codecs::codec_result(
        py,
        MoltObject::from_ptr(payload).bits(),
        end as i64,
        true,
    )
}
