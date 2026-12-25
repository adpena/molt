use super::*;

pub(crate) fn molt_typing_private_payload_attached_body(
    _py: &crate::PyToken<'_>,
    typing_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let mut owned: Vec<u64> = Vec::new();
        let mut values: Vec<(&[u8], u64)> = Vec::with_capacity(7);

        let generic_bits = match importlib_required_attribute(
            _py,
            typing_bits,
            crate::NameId::Generic,
            "typing",
        ) {
            Ok(bits) => bits,
            Err(err) => {
                for bits in owned {
                    dec_ref_bits(_py, bits);
                }
                return err;
            }
        };
        owned.push(generic_bits);
        values.push((b"Generic", generic_bits));

        let param_spec_bits = match importlib_required_attribute(
            _py,
            typing_bits,
            crate::NameId::ParamSpec,
            "typing",
        ) {
            Ok(bits) => bits,
            Err(err) => {
                for bits in owned {
                    dec_ref_bits(_py, bits);
                }
                return err;
            }
        };
        owned.push(param_spec_bits);
        values.push((b"ParamSpec", param_spec_bits));

        let param_spec_args_bits = match importlib_required_attribute(
            _py,
            typing_bits,
            crate::NameId::ParamSpecArgs,
            "typing",
        ) {
            Ok(bits) => bits,
            Err(err) => {
                for bits in owned {
                    dec_ref_bits(_py, bits);
                }
                return err;
            }
        };
        owned.push(param_spec_args_bits);
        values.push((b"ParamSpecArgs", param_spec_args_bits));

        let param_spec_kwargs_bits = match importlib_required_attribute(
            _py,
            typing_bits,
            crate::NameId::ParamSpecKwargs,
            "typing",
        ) {
            Ok(bits) => bits,
            Err(err) => {
                for bits in owned {
                    dec_ref_bits(_py, bits);
                }
                return err;
            }
        };
        owned.push(param_spec_kwargs_bits);
        values.push((b"ParamSpecKwargs", param_spec_kwargs_bits));

        let type_alias_type_bits = match importlib_required_attribute(
            _py,
            typing_bits,
            crate::NameId::TypeAliasType,
            "typing",
        ) {
            Ok(bits) => bits,
            Err(err) => {
                for bits in owned {
                    dec_ref_bits(_py, bits);
                }
                return err;
            }
        };
        owned.push(type_alias_type_bits);
        values.push((b"TypeAliasType", type_alias_type_bits));

        let type_var_bits = match importlib_required_attribute(
            _py,
            typing_bits,
            crate::NameId::TypeVar,
            "typing",
        ) {
            Ok(bits) => bits,
            Err(err) => {
                for bits in owned {
                    dec_ref_bits(_py, bits);
                }
                return err;
            }
        };
        owned.push(type_var_bits);
        values.push((b"TypeVar", type_var_bits));

        let type_var_tuple_bits = match importlib_required_attribute(
            _py,
            typing_bits,
            crate::NameId::TypeVarTuple,
            "typing",
        ) {
            Ok(bits) => bits,
            Err(err) => {
                for bits in owned {
                    dec_ref_bits(_py, bits);
                }
                return err;
            }
        };
        owned.push(type_var_tuple_bits);
        values.push((b"TypeVarTuple", type_var_tuple_bits));

        let mut pairs: Vec<u64> = Vec::with_capacity(values.len() * 2);
        for (key, value_bits) in values {
            let key_ptr = alloc_string(_py, key);
            if key_ptr.is_null() {
                for bits in owned {
                    dec_ref_bits(_py, bits);
                }
                return crate::builtins::exceptions::ExceptionSentinel::exception_sentinel();
            }
            let key_bits = MoltObject::from_ptr(key_ptr).bits();
            pairs.push(key_bits);
            pairs.push(value_bits);
            owned.push(key_bits);
        }

        let dict_ptr = alloc_dict_with_pairs(_py, &pairs);
        for bits in owned {
            dec_ref_bits(_py, bits);
        }
        if dict_ptr.is_null() {
            return crate::builtins::exceptions::ExceptionSentinel::exception_sentinel();
        }
        MoltObject::from_ptr(dict_ptr).bits()
    })
}

pub(crate) fn molt_importlib_metadata_types_payload_attached_body(
    _py: &crate::PyToken<'_>,
    typing_bits: u64,
    abc_bits: u64,
    contextlib_bits: u64,
    _itertools_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let mut owned: Vec<u64> = Vec::new();
        let mut values: Vec<(&[u8], u64)> = Vec::with_capacity(11);

        let any_bits =
            match importlib_required_attribute(_py, typing_bits, crate::NameId::Any, "typing") {
                Ok(bits) => bits,
                Err(err) => {
                    for bits in owned {
                        dec_ref_bits(_py, bits);
                    }
                    return err;
                }
            };
        owned.push(any_bits);
        values.push((b"Any", any_bits));

        let dict_bits =
            match importlib_required_attribute(_py, typing_bits, crate::NameId::Dict, "typing") {
                Ok(bits) => bits,
                Err(err) => {
                    for bits in owned {
                        dec_ref_bits(_py, bits);
                    }
                    return err;
                }
            };
        owned.push(dict_bits);
        values.push((b"Dict", dict_bits));

        let iterator_bits =
            match importlib_required_attribute(_py, typing_bits, crate::NameId::Iterator, "typing")
            {
                Ok(bits) => bits,
                Err(err) => {
                    for bits in owned {
                        dec_ref_bits(_py, bits);
                    }
                    return err;
                }
            };
        owned.push(iterator_bits);
        values.push((b"Iterator", iterator_bits));

        let list_bits =
            match importlib_required_attribute(_py, typing_bits, crate::NameId::List, "typing") {
                Ok(bits) => bits,
                Err(err) => {
                    for bits in owned {
                        dec_ref_bits(_py, bits);
                    }
                    return err;
                }
            };
        owned.push(list_bits);
        values.push((b"List", list_bits));

        let mapping_bits = dict_bits;
        inc_ref_bits(_py, mapping_bits);
        owned.push(mapping_bits);
        values.push((b"Mapping", mapping_bits));

        let optional_bits =
            match importlib_required_attribute(_py, typing_bits, crate::NameId::Optional, "typing")
            {
                Ok(bits) => bits,
                Err(err) => {
                    for bits in owned {
                        dec_ref_bits(_py, bits);
                    }
                    return err;
                }
            };
        owned.push(optional_bits);
        values.push((b"Optional", optional_bits));

        let protocol_bits =
            match importlib_required_attribute(_py, typing_bits, crate::NameId::Protocol, "typing")
            {
                Ok(bits) => bits,
                Err(err) => {
                    for bits in owned {
                        dec_ref_bits(_py, bits);
                    }
                    return err;
                }
            };
        owned.push(protocol_bits);
        values.push((b"Protocol", protocol_bits));

        let type_var_bits = match importlib_required_attribute(
            _py,
            typing_bits,
            crate::NameId::TypeVar,
            "typing",
        ) {
            Ok(bits) => bits,
            Err(err) => {
                for bits in owned {
                    dec_ref_bits(_py, bits);
                }
                return err;
            }
        };
        owned.push(type_var_bits);
        values.push((b"TypeVar", type_var_bits));

        let union_bits =
            match importlib_required_attribute(_py, typing_bits, crate::NameId::Union, "typing") {
                Ok(bits) => bits,
                Err(err) => {
                    for bits in owned {
                        dec_ref_bits(_py, bits);
                    }
                    return err;
                }
            };
        owned.push(union_bits);
        values.push((b"Union", union_bits));

        let overload_bits =
            match importlib_required_attribute(_py, typing_bits, crate::NameId::Overload, "typing")
            {
                Ok(bits) => bits,
                Err(err) => {
                    for bits in owned {
                        dec_ref_bits(_py, bits);
                    }
                    return err;
                }
            };
        owned.push(overload_bits);
        values.push((b"overload", overload_bits));

        let meta_path_finder_bits = match importlib_required_attribute(
            _py,
            abc_bits,
            crate::NameId::MetaPathFinder,
            "importlib.abc",
        ) {
            Ok(bits) => bits,
            Err(err) => {
                for bits in owned {
                    dec_ref_bits(_py, bits);
                }
                return err;
            }
        };
        owned.push(meta_path_finder_bits);
        values.push((b"MetaPathFinder", meta_path_finder_bits));

        let suppress_bits = match importlib_required_attribute(
            _py,
            contextlib_bits,
            crate::NameId::Suppress,
            "contextlib",
        ) {
            Ok(bits) => bits,
            Err(err) => {
                for bits in owned {
                    dec_ref_bits(_py, bits);
                }
                return err;
            }
        };
        owned.push(suppress_bits);
        values.push((b"suppress", suppress_bits));

        let mut pairs: Vec<u64> = Vec::with_capacity(values.len() * 2);
        for (key, value_bits) in values {
            let key_ptr = alloc_string(_py, key);
            if key_ptr.is_null() {
                for bits in owned {
                    dec_ref_bits(_py, bits);
                }
                return crate::builtins::exceptions::ExceptionSentinel::exception_sentinel();
            }
            let key_bits = MoltObject::from_ptr(key_ptr).bits();
            pairs.push(key_bits);
            pairs.push(value_bits);
            owned.push(key_bits);
        }

        let dict_ptr = alloc_dict_with_pairs(_py, &pairs);
        for bits in owned {
            dec_ref_bits(_py, bits);
        }
        if dict_ptr.is_null() {
            return crate::builtins::exceptions::ExceptionSentinel::exception_sentinel();
        }
        MoltObject::from_ptr(dict_ptr).bits()
    })
}

include!("../../attached_exports_generated/builtins/platform_importlib_ffi/payloads.rs");
