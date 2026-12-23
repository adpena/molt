//! Well-known names share a single identity across compiler and runtime consumers.

include!("names_generated.rs");

impl NameId {
    /// CPython omits the module prefix for builtins and the program entry.
    pub fn qualifies_type_name(module: &[u8]) -> bool {
        module != Self::Builtins.as_c_str().to_bytes()
            && module != Self::DunderMain.as_c_str().to_bytes()
    }

    /// Select a short bucket by sampling the byte window. Equality against
    /// the canonical spelling is the membership test, including collisions.
    #[inline]
    pub fn from_bytes(name: &[u8]) -> Option<Self> {
        let len = name.len();
        let sample = match name {
            [] => return None,
            [a] => u32::from(*a),
            [a, b] => u32::from(u16::from_le_bytes([*a, *b])),
            [a, b, c] => u32::from_le_bytes([*a, *b, *c, 0]),
            [a, b, c, d, ..] if len <= NAME_MAX_BYTES => {
                let middle = (len - 4) / 2;
                let center = u32::from_le_bytes(name[middle..middle + 4].try_into().unwrap());
                let suffix = u32::from_le_bytes(name[len - 4..].try_into().unwrap());
                u32::from_le_bytes([*a, *b, *c, *d])
                    ^ center.rotate_left(11)
                    ^ suffix.rotate_left(23)
            }
            _ => return None,
        };
        let hash = (sample ^ ((len as u32) << 24)).wrapping_mul(NAME_BUCKET_FACTOR);
        let bucket = (hash >> (32 - NAME_BUCKET_BITS)) as usize;
        let range = u64::from(NAME_BUCKETS[bucket]);
        let count = (range & ((1 << NAME_COUNT_BITS) - 1)) as usize;
        let start = (range >> NAME_COUNT_BITS) as usize;
        for &row in &NAME_ROWS[start..start + count] {
            let candidate = Self::ALL[usize::from(row)];
            if candidate.as_c_str().to_bytes() == name {
                return Some(candidate);
            }
        }
        None
    }
}

/// Public class slots installed as a unit by the runtime. Both the initializer
/// and the provider's export proof consume the same target-relative rows.
macro_rules! runtime_class_exports {
    (
        $($owner:ident::$slot:ident,)*
        @since($major:literal, $minor:literal) { $( $added_owner:ident::$added:ident, )+ }
    ) => {
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        pub enum RuntimeClassExport { $($slot,)* $($added,)+ }
        impl RuntimeClassExport {
            pub fn entries(at_least: impl FnOnce(i64, i64) -> bool) -> impl Iterator<Item = (NameId, Self)> {
                [$(($owner::$slot, Self::$slot),)*].into_iter().chain(
                    at_least($major, $minor)
                        .then_some([$(($added_owner::$added, Self::$added),)+])
                        .into_iter()
                        .flatten()
                )
            }
        }
    };
}

runtime_class_exports! {
    NameId::AsyncGeneratorType,
    NameId::BuiltinFunctionType,
    NameId::BuiltinMethodType,
    NameId::CapsuleType,
    NameId::CellType,
    NameId::ClassMethodDescriptorType,
    NameId::CodeType,
    NameId::CoroutineType,
    NameId::EllipsisType,
    NameId::FrameType,
    NameId::FunctionType,
    NameId::GeneratorType,
    NameId::MappingProxyType,
    NameId::MethodType,
    NameId::MethodDescriptorType,
    NameId::MethodWrapperType,
    NameId::ModuleType,
    NameId::NoneType,
    NameId::NotImplementedType,
    NameId::GenericAlias,
    NameId::GetSetDescriptorType,
    NameId::LambdaType,
    NameId::MemberDescriptorType,
    NameId::SimpleNamespace,
    NameId::TracebackType,
    NameId::UnionType,
    NameId::WrapperDescriptorType,
    @since(3, 15) {
        NameId::FrameLocalsProxyType,
        NameId::LazyImportType,
    }
}

impl RuntimeClassExport {
    pub fn publishes_in(provider: Option<NameId>) -> bool {
        provider == Some(NameId::TypesProvider)
    }
}

#[cfg(test)]
mod tests {
    use super::NameId;

    #[test]
    fn lookup_validates_every_name_and_rejects_nearby_byte_sequences() {
        assert_eq!(NameId::from_bytes(b""), None);
        for name in NameId::ALL {
            let spelling = name.as_str().as_bytes();
            assert_eq!(NameId::from_bytes(spelling), Some(name));
            let mut miss = spelling.to_vec();
            miss[0] = 0xff;
            assert_eq!(NameId::from_bytes(&miss), None);
        }
        // Length and all three sample windows match a real name, so the
        // candidate check must reject this miss using the unsampled bytes.
        assert_eq!(
            NameId::from_bytes(b"__getattribute__"),
            Some(NameId::DunderGetattribute)
        );
        assert_eq!(NameId::from_bytes(b"__geZattribute__"), None);
    }
}
