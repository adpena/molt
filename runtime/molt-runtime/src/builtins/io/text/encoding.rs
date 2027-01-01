use super::*;
use molt_stdlib_text::codec_registry::{EncodingKind, normalize_encoding};

pub(in crate::builtins::io) fn warn_default_text_encoding(
    py: &PyToken<'_>,
    encoding: Option<&str>,
) -> bool {
    encoding.is_some()
        || !crate::builtins::platform::startup_encoding(py).warn_default_encoding
        || crate::builtins::warnings_ext::emit_runtime_warning(
            py,
            "'encoding' argument not specified",
            crate::BuiltinExc::EncodingWarning,
        )
}

/// The codec that an `encoding` argument selects, and its name as the program
/// or the locale spelled it.
pub(in crate::builtins::io) fn selected_text_encoding(
    py: &PyToken<'_>,
    encoding: Option<&str>,
) -> Result<(EncodingKind, String), String> {
    let label = match encoding {
        Some("locale") => crate::builtins::platform::locale_encoding()?,
        Some(label) => label.to_owned(),
        None if crate::builtins::platform::startup_encoding(py).utf8_mode => "utf-8".to_owned(),
        None => crate::builtins::platform::locale_encoding()?,
    };
    Ok((text_encoding(&label)?, label))
}

pub(in crate::builtins::io) fn text_encoding(encoding: &str) -> Result<EncodingKind, String> {
    normalize_encoding(encoding)
        .filter(|kind| kind.text_class().is_some())
        .ok_or_else(|| format!("unknown encoding: {encoding}"))
}
