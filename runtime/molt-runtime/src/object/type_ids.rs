pub(crate) use super::heap_kinds_generated::*;

// ---------------------------------------------------------------------------
// Size-class infrastructure for compact header size encoding
// ---------------------------------------------------------------------------

// The size-class table and its lookup are `molt_codegen_abi`'s: compiled
// allocation uses the same classes.
pub(crate) use molt_codegen_abi::SIZE_CLASS_TABLE;
pub(crate) use molt_codegen_abi::object_lifecycle::size_class_for;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heap_type_id_validator_covers_runtime_object_ids() {
        assert!(is_valid_heap_type_id(TYPE_ID_OBJECT));
        assert!(is_valid_heap_type_id(TYPE_ID_STRING));
        assert!(is_valid_heap_type_id(TYPE_ID_FLOAT));
        assert!(is_valid_heap_type_id(TYPE_ID_LIST_BOOL));
        assert!(is_valid_heap_type_id(TYPE_ID_GLOB_ITER));
        assert!(is_valid_heap_type_id(TYPE_ID_WEAK_CONTAINER_STATE));

        assert!(!is_valid_heap_type_id(0));
        assert!(!is_valid_heap_type_id(TYPE_ID_OBJECT - 1));
        assert!(!is_valid_heap_type_id(MAX_HEAP_TYPE_ID + 1));
        for retired in [205, 231] {
            assert!(!is_valid_heap_type_id(retired));
            assert!(heap_kind_descriptor(retired).is_none());
            assert!(heap_drop_policy(retired).is_none());
        }
        assert_eq!(TYPE_ID_TUPLE, 206);
        assert_eq!(TYPE_ID_FROZENSET, 232);
        for active in ALL_HEAP_TYPE_IDS {
            assert_eq!(heap_kind_descriptor(active).unwrap().type_id, active);
        }
    }
}
