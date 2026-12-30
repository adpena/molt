//! The forms in which CPython writes the name of a type in a message.
//!
//! A message picks a form by its C spelling. The form owns the byte limit, the
//! module rule and the `None` rule, so that a message states none of them.

/// How one CPython message names a type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum TypeNameForm {
    /// `%s`, `%U` or `%N` of `tp_name`: a native type shows its module.
    TpName,
    /// `%.50s` of `tp_name`.
    TpName50,
    /// `%.80s` of `tp_name`.
    TpName80,
    /// `%.100s` of `tp_name`.
    TpName100,
    /// `%.200s` of `tp_name`.
    TpName200,
    /// `%.400s` of `tp_name`.
    TpName400,
    /// `%.500s` of `tp_name`.
    TpName500,
    /// `%s` of `_PyType_Name`: the text after the last dot of `tp_name`.
    ShortName,
    /// `%.200s` of `_PyType_Name`.
    ShortName200,
    /// `_PyArg_BadArgument`: `None` for the object None, else [`Self::TpName50`].
    BadArgument,
    /// `%T`: the module and the qualified name, never cut.
    FullName,
}

impl TypeNameForm {
    const ALL: [Self; 11] = [
        Self::TpName,
        Self::TpName50,
        Self::TpName80,
        Self::TpName100,
        Self::TpName200,
        Self::TpName400,
        Self::TpName500,
        Self::ShortName,
        Self::ShortName200,
        Self::BadArgument,
        Self::FullName,
    ];

    /// The number of this form at a C boundary between two crates.
    pub const fn code(self) -> u32 {
        self as u32
    }

    /// The form of a number from [`Self::code`].
    pub fn from_code(code: u32) -> Option<Self> {
        Self::ALL.get(code as usize).copied()
    }

    /// `%T` when `modern`, else this form. Most messages with `%T` had another
    /// form in an earlier CPython.
    pub const fn or_full_name(self, modern: bool) -> Self {
        if modern { Self::FullName } else { self }
    }

    /// Whether the form drops the module of a native type's `tp_name`.
    const fn is_short(self) -> bool {
        matches!(self, Self::ShortName | Self::ShortName200)
    }

    const fn limit(self) -> usize {
        match self {
            Self::TpName | Self::ShortName | Self::FullName => usize::MAX,
            Self::TpName50 | Self::BadArgument => 50,
            Self::TpName80 => 80,
            Self::TpName100 => 100,
            Self::TpName200 | Self::ShortName200 => 200,
            Self::TpName400 => 400,
            Self::TpName500 => 500,
        }
    }

    /// Whether the text of the object None is `None` in this form.
    pub const fn spells_none(self) -> bool {
        matches!(self, Self::BadArgument)
    }

    /// The part of `tp_name` that this form shows, and whether it was cut there.
    /// The cut can split a character. [`Self::FullName`] shows the text as it is.
    pub fn part(self, tp_name: &[u8]) -> (&[u8], bool) {
        let name = match tp_name.iter().rposition(|&byte| byte == b'.') {
            Some(dot) if self.is_short() => &tp_name[dot + 1..],
            _ => tp_name,
        };
        let limit = self.limit();
        (&name[..name.len().min(limit)], name.len() >= limit)
    }
}

#[cfg(test)]
mod tests {
    use super::TypeNameForm;

    /// A form that is absent from the table, or in the wrong place, would give
    /// another crate a wrong limit.
    #[test]
    fn every_code_gives_its_own_form() {
        for (code, form) in (0..).zip(TypeNameForm::ALL) {
            assert_eq!(form.code(), code);
        }
        let end = TypeNameForm::ALL.len() as u32;
        assert_eq!(TypeNameForm::FullName.code() + 1, end);
        assert_eq!(TypeNameForm::from_code(end), None);
    }
}
