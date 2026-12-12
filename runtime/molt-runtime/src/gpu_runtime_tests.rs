use crate::BuiltinExc;
use crate::{
    MoltObject, alloc_bytes, alloc_class_obj, alloc_string, alloc_tuple, builtin_classes,
    bytes_data, bytes_len, dec_ref_bits, dynamic_attr_name_bits, obj_from_bits, to_f64,
};
use molt_gpu_runtime::{
    molt_gpu_broadcast_binary_contiguous_attached_body, molt_gpu_buffer_to_list_attached_body,
    molt_gpu_linear_contiguous_attached_body,
    molt_gpu_linear_split_last_dim_contiguous_attached_body,
    molt_gpu_linear_squared_relu_gate_interleaved_contiguous_attached_body,
    molt_gpu_matmul_contiguous_attached_body, molt_gpu_repeat_axis_contiguous_attached_body,
    molt_gpu_rms_norm_last_axis_contiguous_attached_body,
    molt_gpu_rope_apply_contiguous_attached_body,
    molt_gpu_softmax_last_axis_contiguous_attached_body,
    molt_gpu_squared_relu_gate_interleaved_contiguous_attached_body,
    molt_gpu_tensor__tensor_data_list_attached_body, molt_gpu_tensor__tensor_linear_attached_body,
    molt_gpu_tensor__tensor_reshape_view_attached_body, molt_gpu_tensor__zeros_attached_body,
    molt_gpu_tensor_from_parts_attached_body,
};

fn f32_bytes(values: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(values.len() * 4);
    for value in values {
        out.extend_from_slice(&value.to_ne_bytes());
    }
    out
}

fn f32_values(bytes: &[u8]) -> Vec<f32> {
    let (values, trailing) = bytes.as_chunks::<4>();
    assert!(
        trailing.is_empty(),
        "{} bytes is not a whole f32 buffer",
        bytes.len()
    );
    values
        .iter()
        .map(|&value| f32::from_ne_bytes(value))
        .collect()
}

fn make_tensor_from_f32(
    _py: &crate::PyToken<'_>,
    tensor_cls_bits: u64,
    buffer_cls_bits: u64,
    values: &[f32],
    shape: &[i64],
) -> u64 {
    let data_ptr = alloc_bytes(_py, &f32_bytes(values));
    let fmt_ptr = alloc_string(_py, b"f");
    let shape_bits: Vec<u64> = shape
        .iter()
        .copied()
        .map(|dim| MoltObject::from_int(dim).bits())
        .collect();
    let shape_ptr = alloc_tuple(_py, shape_bits.as_slice());
    molt_gpu_tensor_from_parts_attached_body(
        _py.core_token(),
        tensor_cls_bits,
        buffer_cls_bits,
        MoltObject::from_ptr(data_ptr).bits(),
        builtin_classes(_py).float,
        MoltObject::from_int(values.len() as i64).bits(),
        MoltObject::from_ptr(fmt_ptr).bits(),
        MoltObject::from_ptr(shape_ptr).bits(),
        builtin_classes(_py).float,
    )
}

fn attr_bits(_py: &crate::PyToken<'_>, obj_bits: u64, name: &[u8]) -> u64 {
    let name_bits = dynamic_attr_name_bits(_py, name).expect("attr name");
    let value_bits = crate::molt_get_attr_name_attached_body(_py, obj_bits, name_bits);
    dec_ref_bits(_py, name_bits);
    value_bits
}

fn install_gpu_tensor_module(_py: &crate::PyToken<'_>, tensor_cls_bits: u64, buffer_cls_bits: u64) {
    let root_name_ptr = alloc_string(_py, b"molt");
    let gpu_name_ptr = alloc_string(_py, b"molt.gpu");
    let tensor_name_ptr = alloc_string(_py, b"molt.gpu.tensor");
    let root_name_bits = MoltObject::from_ptr(root_name_ptr).bits();
    let gpu_name_bits = MoltObject::from_ptr(gpu_name_ptr).bits();
    let tensor_name_bits_full = MoltObject::from_ptr(tensor_name_ptr).bits();
    let root_module_bits =
        crate::builtins::modules::molt_module_new_attached_body(_py, root_name_bits);
    let gpu_module_bits =
        crate::builtins::modules::molt_module_new_attached_body(_py, gpu_name_bits);
    let tensor_module_bits =
        crate::builtins::modules::molt_module_new_attached_body(_py, tensor_name_bits_full);
    assert!(!crate::exception_pending(_py));

    let gpu_attr_bits = dynamic_attr_name_bits(_py, b"gpu").expect("gpu attr");
    let tensor_attr_bits = dynamic_attr_name_bits(_py, b"tensor").expect("tensor attr");
    let tensor_name_bits = dynamic_attr_name_bits(_py, b"Tensor").expect("Tensor attr");
    let buffer_name_bits = dynamic_attr_name_bits(_py, b"Buffer").expect("Buffer attr");
    crate::builtins::modules::molt_module_set_attr_attached_body(
        _py,
        root_module_bits,
        gpu_attr_bits,
        gpu_module_bits,
    );
    crate::builtins::modules::molt_module_set_attr_attached_body(
        _py,
        gpu_module_bits,
        tensor_attr_bits,
        tensor_module_bits,
    );
    crate::builtins::modules::molt_module_set_attr_attached_body(
        _py,
        tensor_module_bits,
        tensor_name_bits,
        tensor_cls_bits,
    );
    crate::builtins::modules::molt_module_set_attr_attached_body(
        _py,
        tensor_module_bits,
        buffer_name_bits,
        buffer_cls_bits,
    );
    crate::builtins::modules::molt_module_cache_set_attached_body(
        _py,
        root_name_bits,
        root_module_bits,
    );
    crate::builtins::modules::molt_module_cache_set_attached_body(
        _py,
        gpu_name_bits,
        gpu_module_bits,
    );
    crate::builtins::modules::molt_module_cache_set_attached_body(
        _py,
        tensor_name_bits_full,
        tensor_module_bits,
    );
    for bits in [
        gpu_attr_bits,
        tensor_attr_bits,
        tensor_name_bits,
        buffer_name_bits,
        root_name_bits,
        gpu_name_bits,
        tensor_name_bits_full,
        root_module_bits,
        gpu_module_bits,
        tensor_module_bits,
    ] {
        dec_ref_bits(_py, bits);
    }
    assert!(!crate::exception_pending(_py));
}

#[test]
fn gpu_tensor_from_parts_wraps_tensor_and_buffer_objects() {
    let _guard = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(_py, {
        let tensor_name_ptr = alloc_string(_py, b"Tensor");
        let buffer_name_ptr = alloc_string(_py, b"Buffer");
        let tensor_cls_ptr = alloc_class_obj(_py, MoltObject::from_ptr(tensor_name_ptr).bits());
        let buffer_cls_ptr = alloc_class_obj(_py, MoltObject::from_ptr(buffer_name_ptr).bits());
        let data_ptr = alloc_bytes(_py, &f32_bytes(&[1.0, 2.0, 3.0, 4.0]));
        let fmt_ptr = alloc_string(_py, b"f");
        let shape_ptr = alloc_tuple(
            _py,
            &[
                MoltObject::from_int(2).bits(),
                MoltObject::from_int(2).bits(),
            ],
        );

        let out_bits = molt_gpu_tensor_from_parts_attached_body(
            _py.core_token(),
            MoltObject::from_ptr(tensor_cls_ptr).bits(),
            MoltObject::from_ptr(buffer_cls_ptr).bits(),
            MoltObject::from_ptr(data_ptr).bits(),
            builtin_classes(_py).float,
            MoltObject::from_int(4).bits(),
            MoltObject::from_ptr(fmt_ptr).bits(),
            MoltObject::from_ptr(shape_ptr).bits(),
            builtin_classes(_py).float,
        );
        assert!(!crate::exception_pending(_py));
        let tensor_ptr = obj_from_bits(out_bits)
            .as_ptr()
            .expect("tensor_from_parts should return a tensor object");

        let buf_name_bits = dynamic_attr_name_bits(_py, b"_buf").expect("_buf attr");
        let shape_name_bits = dynamic_attr_name_bits(_py, b"_shape").expect("_shape attr");
        let format_name_bits =
            dynamic_attr_name_bits(_py, b"_format_char").expect("_format_char attr");
        let itemsize_name_bits = dynamic_attr_name_bits(_py, b"_itemsize").expect("_itemsize attr");

        let buffer_bits = crate::molt_get_attr_name_attached_body(_py, out_bits, buf_name_bits);
        let shape_bits = crate::molt_get_attr_name_attached_body(_py, out_bits, shape_name_bits);
        let format_bits =
            crate::molt_get_attr_name_attached_body(_py, buffer_bits, format_name_bits);
        let itemsize_bits =
            crate::molt_get_attr_name_attached_body(_py, buffer_bits, itemsize_name_bits);

        dec_ref_bits(_py, buf_name_bits);
        dec_ref_bits(_py, shape_name_bits);
        dec_ref_bits(_py, format_name_bits);
        dec_ref_bits(_py, itemsize_name_bits);

        assert_eq!(
            unsafe { crate::object_type_id(tensor_ptr) },
            crate::TYPE_ID_OBJECT
        );
        let shape_ptr = obj_from_bits(shape_bits)
            .as_ptr()
            .expect("tensor shape should be a tuple");
        let dims = unsafe {
            crate::object::seq_access::with_immutable_tuple_slice(shape_ptr, |dims| {
                assert_eq!(dims.len(), 2);
                [dims[0], dims[1]]
            })
        }
        .expect("shape tuple payload");
        assert_eq!(crate::to_i64(obj_from_bits(dims[0])), Some(2));
        assert_eq!(crate::to_i64(obj_from_bits(dims[1])), Some(2));
        assert_eq!(
            crate::string_obj_to_owned(obj_from_bits(format_bits)).as_deref(),
            Some("f")
        );
        assert_eq!(crate::to_i64(obj_from_bits(itemsize_bits)), Some(4));
    });
}

#[test]
fn gpu_repeat_axis_contiguous_f32_roundtrip() {
    let _guard = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(_py, {
        let data_ptr = alloc_bytes(_py, &f32_bytes(&[1.0, 2.0, 3.0, 4.0]));
        let fmt_ptr = alloc_string(_py, b"f");
        let shape_ptr = alloc_tuple(
            _py,
            &[
                MoltObject::from_int(1).bits(),
                MoltObject::from_int(2).bits(),
                MoltObject::from_int(2).bits(),
            ],
        );

        let out_bits = molt_gpu_repeat_axis_contiguous_attached_body(
            _py.core_token(),
            MoltObject::from_ptr(data_ptr).bits(),
            MoltObject::from_ptr(fmt_ptr).bits(),
            MoltObject::from_ptr(shape_ptr).bits(),
            MoltObject::from_int(1).bits(),
            MoltObject::from_int(3).bits(),
            MoltObject::from_ptr(fmt_ptr).bits(),
        );
        let out_ptr = obj_from_bits(out_bits)
            .as_ptr()
            .expect("repeat intrinsic should return bytes");
        let out = unsafe { std::slice::from_raw_parts(bytes_data(out_ptr), bytes_len(out_ptr)) };
        let values = f32_values(out);
        assert_eq!(
            values,
            vec![1.0, 2.0, 1.0, 2.0, 1.0, 2.0, 3.0, 4.0, 3.0, 4.0, 3.0, 4.0]
        );
    });
}

#[test]
fn gpu_buffer_to_list_f32_roundtrip() {
    let _guard = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(_py, {
        let tensor_name_ptr = alloc_string(_py, b"Tensor");
        let buffer_name_ptr = alloc_string(_py, b"Buffer");
        let tensor_cls_ptr = alloc_class_obj(_py, MoltObject::from_ptr(tensor_name_ptr).bits());
        let buffer_cls_ptr = alloc_class_obj(_py, MoltObject::from_ptr(buffer_name_ptr).bits());
        let data_ptr = alloc_bytes(_py, &f32_bytes(&[1.0, 2.0, 3.0, 4.0]));
        let fmt_ptr = alloc_string(_py, b"f");
        let shape_ptr = alloc_tuple(_py, &[MoltObject::from_int(4).bits()]);

        let tensor_bits = molt_gpu_tensor_from_parts_attached_body(
            _py.core_token(),
            MoltObject::from_ptr(tensor_cls_ptr).bits(),
            MoltObject::from_ptr(buffer_cls_ptr).bits(),
            MoltObject::from_ptr(data_ptr).bits(),
            builtin_classes(_py).float,
            MoltObject::from_int(4).bits(),
            MoltObject::from_ptr(fmt_ptr).bits(),
            MoltObject::from_ptr(shape_ptr).bits(),
            builtin_classes(_py).float,
        );
        assert!(!crate::exception_pending(_py));

        let buf_name_bits = dynamic_attr_name_bits(_py, b"_buf").expect("_buf attr");
        let buffer_bits = crate::molt_get_attr_name_attached_body(_py, tensor_bits, buf_name_bits);
        dec_ref_bits(_py, buf_name_bits);

        let list_bits = molt_gpu_buffer_to_list_attached_body(
            _py.core_token(),
            buffer_bits,
            MoltObject::from_int(4).bits(),
        );
        assert!(!crate::exception_pending(_py));
        let list_ptr = obj_from_bits(list_bits)
            .as_ptr()
            .expect("buffer_to_list should return a list");
        let values: Vec<f64> = unsafe {
            crate::object::seq_access::with_borrowed(list_ptr, |elems| {
                elems
                    .iter()
                    .copied()
                    .map(|bits| to_f64(obj_from_bits(bits)).expect("float element"))
                    .collect()
            })
        };
        assert_eq!(values, vec![1.0, 2.0, 3.0, 4.0]);
    });
}

#[test]
fn gpu_module_tensor_linear_wrapper_roundtrip() {
    let _guard = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(_py, {
        let tensor_name_ptr = alloc_string(_py, b"Tensor");
        let buffer_name_ptr = alloc_string(_py, b"Buffer");
        let tensor_cls_ptr = alloc_class_obj(_py, MoltObject::from_ptr(tensor_name_ptr).bits());
        let buffer_cls_ptr = alloc_class_obj(_py, MoltObject::from_ptr(buffer_name_ptr).bits());
        let tensor_cls_bits = MoltObject::from_ptr(tensor_cls_ptr).bits();
        let buffer_cls_bits = MoltObject::from_ptr(buffer_cls_ptr).bits();

        let x_bits = make_tensor_from_f32(
            _py,
            tensor_cls_bits,
            buffer_cls_bits,
            &[1.0, 2.0, 3.0, 4.0],
            &[2, 2],
        );
        let weight_bits = make_tensor_from_f32(
            _py,
            tensor_cls_bits,
            buffer_cls_bits,
            &[5.0, 6.0, 7.0, 8.0, 9.0, 10.0],
            &[3, 2],
        );

        let out_bits =
            molt_gpu_tensor__tensor_linear_attached_body(_py.core_token(), x_bits, weight_bits);
        assert!(!crate::exception_pending(_py));

        let out_shape_bits = attr_bits(_py, out_bits, b"_shape");
        let out_shape_ptr = obj_from_bits(out_shape_bits).as_ptr().expect("shape tuple");
        let out_dims = unsafe {
            crate::object::seq_access::with_immutable_tuple_slice(out_shape_ptr, |dims| {
                [dims[0], dims[1]]
            })
        }
        .expect("shape tuple payload");
        assert_eq!(crate::to_i64(obj_from_bits(out_dims[0])), Some(2));
        assert_eq!(crate::to_i64(obj_from_bits(out_dims[1])), Some(3));

        let out_buf_bits = attr_bits(_py, out_bits, b"_buf");
        let list_bits = molt_gpu_buffer_to_list_attached_body(
            _py.core_token(),
            out_buf_bits,
            MoltObject::from_int(6).bits(),
        );
        let list_ptr = obj_from_bits(list_bits).as_ptr().expect("list");
        let values: Vec<f64> = unsafe {
            crate::object::seq_access::with_borrowed(list_ptr, |elems| {
                elems
                    .iter()
                    .copied()
                    .map(|bits| to_f64(obj_from_bits(bits)).expect("float element"))
                    .collect()
            })
        };
        assert_eq!(values, vec![17.0, 23.0, 29.0, 39.0, 53.0, 67.0]);
    });
}

#[test]
fn gpu_module_tensor_reshape_view_wrapper_reuses_buffer() {
    let _guard = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(_py, {
        let tensor_name_ptr = alloc_string(_py, b"Tensor");
        let buffer_name_ptr = alloc_string(_py, b"Buffer");
        let tensor_cls_ptr = alloc_class_obj(_py, MoltObject::from_ptr(tensor_name_ptr).bits());
        let buffer_cls_ptr = alloc_class_obj(_py, MoltObject::from_ptr(buffer_name_ptr).bits());
        let tensor_cls_bits = MoltObject::from_ptr(tensor_cls_ptr).bits();
        let buffer_cls_bits = MoltObject::from_ptr(buffer_cls_ptr).bits();
        install_gpu_tensor_module(_py, tensor_cls_bits, buffer_cls_bits);

        let tensor_bits = make_tensor_from_f32(
            _py,
            tensor_cls_bits,
            buffer_cls_bits,
            &[1.0, 2.0, 3.0, 4.0],
            &[4],
        );
        let shape_ptr = alloc_tuple(
            _py,
            &[
                MoltObject::from_int(2).bits(),
                MoltObject::from_int(2).bits(),
            ],
        );

        let reshaped_bits = molt_gpu_tensor__tensor_reshape_view_attached_body(
            _py.core_token(),
            tensor_bits,
            MoltObject::from_ptr(shape_ptr).bits(),
        );
        assert!(!crate::exception_pending(_py));

        let original_buf_bits = attr_bits(_py, tensor_bits, b"_buf");
        let reshaped_buf_bits = attr_bits(_py, reshaped_bits, b"_buf");
        assert_eq!(reshaped_buf_bits, original_buf_bits);

        let reshaped_shape_bits = attr_bits(_py, reshaped_bits, b"_shape");
        let reshaped_shape_ptr = obj_from_bits(reshaped_shape_bits)
            .as_ptr()
            .expect("shape tuple");
        let dims = unsafe {
            crate::object::seq_access::with_immutable_tuple_slice(reshaped_shape_ptr, |dims| {
                [dims[0], dims[1]]
            })
        }
        .expect("shape tuple payload");
        assert_eq!(crate::to_i64(obj_from_bits(dims[0])), Some(2));
        assert_eq!(crate::to_i64(obj_from_bits(dims[1])), Some(2));
    });
}

#[test]
fn gpu_module_tensor_data_list_and_zeros_wrappers_roundtrip() {
    let _guard = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(_py, {
        let tensor_name_ptr = alloc_string(_py, b"Tensor");
        let buffer_name_ptr = alloc_string(_py, b"Buffer");
        let tensor_cls_ptr = alloc_class_obj(_py, MoltObject::from_ptr(tensor_name_ptr).bits());
        let buffer_cls_ptr = alloc_class_obj(_py, MoltObject::from_ptr(buffer_name_ptr).bits());
        let tensor_cls_bits = MoltObject::from_ptr(tensor_cls_ptr).bits();
        let buffer_cls_bits = MoltObject::from_ptr(buffer_cls_ptr).bits();
        install_gpu_tensor_module(_py, tensor_cls_bits, buffer_cls_bits);

        let tensor_bits = make_tensor_from_f32(
            _py,
            tensor_cls_bits,
            buffer_cls_bits,
            &[1.0, 2.0, 3.0, 4.0],
            &[2, 2],
        );
        let list_bits =
            molt_gpu_tensor__tensor_data_list_attached_body(_py.core_token(), tensor_bits);
        assert!(!crate::exception_pending(_py));
        let list_ptr = obj_from_bits(list_bits).as_ptr().expect("list");
        let values: Vec<f64> = unsafe {
            crate::object::seq_access::with_borrowed(list_ptr, |elems| {
                elems
                    .iter()
                    .copied()
                    .map(|bits| to_f64(obj_from_bits(bits)).expect("float element"))
                    .collect()
            })
        };
        assert_eq!(values, vec![1.0, 2.0, 3.0, 4.0]);

        let zero_shape_ptr = alloc_tuple(
            _py,
            &[
                MoltObject::from_int(2).bits(),
                MoltObject::from_int(3).bits(),
            ],
        );
        let zeros_bits = molt_gpu_tensor__zeros_attached_body(
            _py.core_token(),
            MoltObject::from_ptr(zero_shape_ptr).bits(),
            builtin_classes(_py).float,
        );
        assert!(!crate::exception_pending(_py));
        let zero_shape_bits = attr_bits(_py, zeros_bits, b"_shape");
        let zero_shape_ptr = obj_from_bits(zero_shape_bits)
            .as_ptr()
            .expect("shape tuple");
        let zero_dims = unsafe {
            crate::object::seq_access::with_immutable_tuple_slice(zero_shape_ptr, |dims| {
                [dims[0], dims[1]]
            })
        }
        .expect("shape tuple payload");
        assert_eq!(crate::to_i64(obj_from_bits(zero_dims[0])), Some(2));
        assert_eq!(crate::to_i64(obj_from_bits(zero_dims[1])), Some(3));

        let zero_buf_bits = attr_bits(_py, zeros_bits, b"_buf");
        let zero_list_bits = molt_gpu_buffer_to_list_attached_body(
            _py.core_token(),
            zero_buf_bits,
            MoltObject::from_int(6).bits(),
        );
        let zero_list_ptr = obj_from_bits(zero_list_bits).as_ptr().expect("zero list");
        let zero_values: Vec<f64> = unsafe {
            crate::object::seq_access::with_borrowed(zero_list_ptr, |elems| {
                elems
                    .iter()
                    .copied()
                    .map(|bits| to_f64(obj_from_bits(bits)).expect("float element"))
                    .collect()
            })
        };
        assert_eq!(zero_values, vec![0.0; 6]);
    });
}

#[test]
fn gpu_linear_contiguous_f32_roundtrip() {
    let _guard = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(_py, {
        let x_ptr = alloc_bytes(_py, &f32_bytes(&[1.0, 2.0, 3.0, 4.0]));
        let w_ptr = alloc_bytes(_py, &f32_bytes(&[5.0, 6.0, 7.0, 8.0, 9.0, 10.0]));
        let fmt_ptr = alloc_string(_py, b"f");
        assert!(!x_ptr.is_null());
        assert!(!w_ptr.is_null());
        assert!(!fmt_ptr.is_null());

        let out_bits = molt_gpu_linear_contiguous_attached_body(
            _py.core_token(),
            MoltObject::from_ptr(x_ptr).bits(),
            MoltObject::from_ptr(fmt_ptr).bits(),
            MoltObject::from_ptr(w_ptr).bits(),
            MoltObject::from_ptr(fmt_ptr).bits(),
            MoltObject::from_int(2).bits(),
            MoltObject::from_int(2).bits(),
            MoltObject::from_int(3).bits(),
            MoltObject::from_ptr(fmt_ptr).bits(),
        );
        let out_ptr = obj_from_bits(out_bits)
            .as_ptr()
            .expect("linear intrinsic should return bytes");
        let out = unsafe { std::slice::from_raw_parts(bytes_data(out_ptr), bytes_len(out_ptr)) };
        let values = f32_values(out);
        assert_eq!(values, vec![17.0, 23.0, 29.0, 39.0, 53.0, 67.0]);
    });
}

#[test]
fn gpu_linear_split_last_dim_contiguous_f32_roundtrip() {
    let _guard = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(_py, {
        let x_ptr = alloc_bytes(_py, &f32_bytes(&[1.0, 2.0, 3.0, 4.0]));
        let w_ptr = alloc_bytes(
            _py,
            &f32_bytes(&[1.0, 0.0, 0.0, 1.0, 1.0, 1.0, 2.0, 0.0, 0.0, 2.0]),
        );
        let fmt_ptr = alloc_string(_py, b"f");
        let sizes_ptr = alloc_tuple(
            _py,
            &[
                MoltObject::from_int(2).bits(),
                MoltObject::from_int(3).bits(),
            ],
        );

        let out_bits = molt_gpu_linear_split_last_dim_contiguous_attached_body(
            _py.core_token(),
            MoltObject::from_ptr(x_ptr).bits(),
            MoltObject::from_ptr(fmt_ptr).bits(),
            MoltObject::from_ptr(w_ptr).bits(),
            MoltObject::from_ptr(fmt_ptr).bits(),
            MoltObject::from_int(2).bits(),
            MoltObject::from_int(2).bits(),
            MoltObject::from_ptr(sizes_ptr).bits(),
            MoltObject::from_ptr(fmt_ptr).bits(),
        );
        let out_ptr = obj_from_bits(out_bits)
            .as_ptr()
            .expect("linear split intrinsic should return tuple");
        let parts = unsafe {
            crate::object::seq_access::with_immutable_tuple_slice(out_ptr, |parts| {
                assert_eq!(parts.len(), 2);
                [parts[0], parts[1]]
            })
        }
        .expect("linear split tuple payload");

        let left_ptr = obj_from_bits(parts[0]).as_ptr().expect("left bytes");
        let left = unsafe { std::slice::from_raw_parts(bytes_data(left_ptr), bytes_len(left_ptr)) };
        let right_ptr = obj_from_bits(parts[1]).as_ptr().expect("right bytes");
        let right =
            unsafe { std::slice::from_raw_parts(bytes_data(right_ptr), bytes_len(right_ptr)) };

        let left_values = f32_values(left);
        let right_values = f32_values(right);

        assert_eq!(left_values, vec![1.0, 2.0, 3.0, 4.0]);
        assert_eq!(right_values, vec![3.0, 2.0, 4.0, 7.0, 6.0, 8.0]);
    });
}

#[test]
fn gpu_linear_split_last_dim_contiguous_f32_three_way_wider_roundtrip() {
    let _guard = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(_py, {
        let x_ptr = alloc_bytes(_py, &f32_bytes(&[1.0, 2.0, 3.0]));
        let w_ptr = alloc_bytes(
            _py,
            &f32_bytes(&[
                1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0, 2.0, 0.0, 1.0, 0.0,
                2.0, 1.0,
            ]),
        );
        let fmt_ptr = alloc_string(_py, b"f");
        let sizes_ptr = alloc_tuple(
            _py,
            &[
                MoltObject::from_int(2).bits(),
                MoltObject::from_int(1).bits(),
                MoltObject::from_int(3).bits(),
            ],
        );

        let out_bits = molt_gpu_linear_split_last_dim_contiguous_attached_body(
            _py.core_token(),
            MoltObject::from_ptr(x_ptr).bits(),
            MoltObject::from_ptr(fmt_ptr).bits(),
            MoltObject::from_ptr(w_ptr).bits(),
            MoltObject::from_ptr(fmt_ptr).bits(),
            MoltObject::from_int(1).bits(),
            MoltObject::from_int(3).bits(),
            MoltObject::from_ptr(sizes_ptr).bits(),
            MoltObject::from_ptr(fmt_ptr).bits(),
        );
        let out_ptr = obj_from_bits(out_bits)
            .as_ptr()
            .expect("linear split intrinsic should return tuple");
        let parts = unsafe {
            crate::object::seq_access::with_immutable_tuple_slice(out_ptr, |parts| {
                assert_eq!(parts.len(), 3);
                [parts[0], parts[1], parts[2]]
            })
        }
        .expect("linear split tuple payload");

        let decode = |bits: u64| {
            let ptr = obj_from_bits(bits).as_ptr().expect("bytes");
            let bytes = unsafe { std::slice::from_raw_parts(bytes_data(ptr), bytes_len(ptr)) };
            f32_values(bytes)
        };

        assert_eq!(decode(parts[0]), vec![1.0, 2.0]);
        assert_eq!(decode(parts[1]), vec![3.0]);
        assert_eq!(decode(parts[2]), vec![6.0, 5.0, 7.0]);
    });
}

#[test]
fn gpu_linear_squared_relu_gate_interleaved_contiguous_f32_roundtrip() {
    let _guard = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(_py, {
        let x_ptr = alloc_bytes(_py, &f32_bytes(&[1.0, 2.0, 3.0, 4.0]));
        let w_ptr = alloc_bytes(_py, &f32_bytes(&[1.0, 0.0, 0.0, 1.0, 1.0, 1.0, 2.0, 0.0]));
        let fmt_ptr = alloc_string(_py, b"f");

        let out_bits = molt_gpu_linear_squared_relu_gate_interleaved_contiguous_attached_body(
            _py.core_token(),
            MoltObject::from_ptr(x_ptr).bits(),
            MoltObject::from_ptr(fmt_ptr).bits(),
            MoltObject::from_ptr(w_ptr).bits(),
            MoltObject::from_ptr(fmt_ptr).bits(),
            MoltObject::from_int(2).bits(),
            MoltObject::from_int(2).bits(),
            MoltObject::from_ptr(fmt_ptr).bits(),
        );
        let out_ptr = obj_from_bits(out_bits)
            .as_ptr()
            .expect("linear squared relu gate intrinsic should return bytes");
        let out = unsafe { std::slice::from_raw_parts(bytes_data(out_ptr), bytes_len(out_ptr)) };
        let values = f32_values(out);
        assert_eq!(values, vec![2.0, 18.0, 36.0, 294.0]);
    });
}

#[test]
fn gpu_linear_squared_relu_gate_interleaved_contiguous_f32_wide_roundtrip() {
    let _guard = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(_py, {
        let x_ptr = alloc_bytes(_py, &f32_bytes(&[2.0, 3.0]));
        let w_ptr = alloc_bytes(
            _py,
            &f32_bytes(&[
                1.0, 0.0, 0.0, 1.0, 2.0, 0.0, 0.0, 1.0, 3.0, 0.0, 0.0, 1.0, 4.0, 0.0, 0.0, 1.0,
                5.0, 0.0, 0.0, 1.0,
            ]),
        );
        let fmt_ptr = alloc_string(_py, b"f");

        let out_bits = molt_gpu_linear_squared_relu_gate_interleaved_contiguous_attached_body(
            _py.core_token(),
            MoltObject::from_ptr(x_ptr).bits(),
            MoltObject::from_ptr(fmt_ptr).bits(),
            MoltObject::from_ptr(w_ptr).bits(),
            MoltObject::from_ptr(fmt_ptr).bits(),
            MoltObject::from_int(1).bits(),
            MoltObject::from_int(2).bits(),
            MoltObject::from_ptr(fmt_ptr).bits(),
        );
        let out_ptr = obj_from_bits(out_bits)
            .as_ptr()
            .expect("linear squared relu gate intrinsic should return bytes");
        let out = unsafe { std::slice::from_raw_parts(bytes_data(out_ptr), bytes_len(out_ptr)) };
        let values = f32_values(out);
        assert_eq!(values, vec![12.0, 48.0, 108.0, 192.0, 300.0]);
    });
}

#[test]
fn gpu_linear_squared_relu_gate_interleaved_contiguous_f32_wider_roundtrip() {
    let _guard = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(_py, {
        let x_ptr = alloc_bytes(_py, &f32_bytes(&[2.0, 3.0]));
        let w_ptr = alloc_bytes(
            _py,
            &f32_bytes(&[
                1.0, 0.0, 0.0, 1.0, 2.0, 0.0, 0.0, 1.0, 3.0, 0.0, 0.0, 1.0, 4.0, 0.0, 0.0, 1.0,
                5.0, 0.0, 0.0, 1.0, 6.0, 0.0, 0.0, 1.0, 7.0, 0.0, 0.0, 1.0, 8.0, 0.0, 0.0, 1.0,
                9.0, 0.0, 0.0, 1.0,
            ]),
        );
        let fmt_ptr = alloc_string(_py, b"f");

        let out_bits = molt_gpu_linear_squared_relu_gate_interleaved_contiguous_attached_body(
            _py.core_token(),
            MoltObject::from_ptr(x_ptr).bits(),
            MoltObject::from_ptr(fmt_ptr).bits(),
            MoltObject::from_ptr(w_ptr).bits(),
            MoltObject::from_ptr(fmt_ptr).bits(),
            MoltObject::from_int(1).bits(),
            MoltObject::from_int(2).bits(),
            MoltObject::from_ptr(fmt_ptr).bits(),
        );
        let out_ptr = obj_from_bits(out_bits)
            .as_ptr()
            .expect("linear squared relu gate intrinsic should return bytes");
        let out = unsafe { std::slice::from_raw_parts(bytes_data(out_ptr), bytes_len(out_ptr)) };
        let values = f32_values(out);
        assert_eq!(
            values,
            vec![12.0, 48.0, 108.0, 192.0, 300.0, 432.0, 588.0, 768.0, 972.0]
        );
    });
}

#[test]
fn gpu_broadcast_binary_contiguous_f32_roundtrip() {
    let _guard = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(_py, {
        let a_ptr = alloc_bytes(_py, &f32_bytes(&[1.0, 2.0, 3.0, 4.0]));
        let b_ptr = alloc_bytes(_py, &f32_bytes(&[10.0, 20.0]));
        let fmt_ptr = alloc_string(_py, b"f");
        let a_shape_ptr = alloc_tuple(
            _py,
            &[
                MoltObject::from_int(2).bits(),
                MoltObject::from_int(2).bits(),
            ],
        );
        let b_shape_ptr = alloc_tuple(
            _py,
            &[
                MoltObject::from_int(1).bits(),
                MoltObject::from_int(2).bits(),
            ],
        );

        let out_bits = molt_gpu_broadcast_binary_contiguous_attached_body(
            _py.core_token(),
            MoltObject::from_ptr(a_ptr).bits(),
            MoltObject::from_ptr(fmt_ptr).bits(),
            MoltObject::from_ptr(a_shape_ptr).bits(),
            MoltObject::from_ptr(b_ptr).bits(),
            MoltObject::from_ptr(fmt_ptr).bits(),
            MoltObject::from_ptr(b_shape_ptr).bits(),
            MoltObject::from_int(0).bits(),
            MoltObject::from_ptr(fmt_ptr).bits(),
        );
        let out_ptr = obj_from_bits(out_bits)
            .as_ptr()
            .expect("broadcast intrinsic should return bytes-like");
        let out = unsafe { std::slice::from_raw_parts(bytes_data(out_ptr), bytes_len(out_ptr)) };
        let values = f32_values(out);
        assert_eq!(values, vec![11.0, 22.0, 13.0, 24.0]);
    });
}

#[test]
fn gpu_matmul_contiguous_f32_roundtrip() {
    let _guard = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(_py, {
        let a_ptr = alloc_bytes(_py, &f32_bytes(&[1.0, 2.0, 3.0, 4.0]));
        let b_ptr = alloc_bytes(_py, &f32_bytes(&[5.0, 6.0, 7.0, 8.0]));
        let fmt_ptr = alloc_string(_py, b"f");
        let a_shape_ptr = alloc_tuple(
            _py,
            &[
                MoltObject::from_int(2).bits(),
                MoltObject::from_int(2).bits(),
            ],
        );
        let b_shape_ptr = alloc_tuple(
            _py,
            &[
                MoltObject::from_int(2).bits(),
                MoltObject::from_int(2).bits(),
            ],
        );

        let out_bits = molt_gpu_matmul_contiguous_attached_body(
            _py.core_token(),
            MoltObject::from_ptr(a_ptr).bits(),
            MoltObject::from_ptr(fmt_ptr).bits(),
            MoltObject::from_ptr(a_shape_ptr).bits(),
            MoltObject::from_ptr(b_ptr).bits(),
            MoltObject::from_ptr(fmt_ptr).bits(),
            MoltObject::from_ptr(b_shape_ptr).bits(),
            MoltObject::from_ptr(fmt_ptr).bits(),
        );
        let out_ptr = obj_from_bits(out_bits)
            .as_ptr()
            .expect("matmul intrinsic should return bytes");
        let out = unsafe { std::slice::from_raw_parts(bytes_data(out_ptr), bytes_len(out_ptr)) };
        let values = f32_values(out);
        assert_eq!(values, vec![19.0, 22.0, 43.0, 50.0]);
    });
}

#[test]
fn gpu_rope_apply_contiguous_f32_roundtrip() {
    let _guard = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(_py, {
        let x_ptr = alloc_bytes(_py, &f32_bytes(&[1.0, 2.0, 3.0, 4.0]));
        let cos_ptr = alloc_bytes(_py, &f32_bytes(&[0.0, 1.0]));
        let sin_ptr = alloc_bytes(_py, &f32_bytes(&[1.0, 0.0]));
        let fmt_ptr = alloc_string(_py, b"f");

        let out_bits = molt_gpu_rope_apply_contiguous_attached_body(
            _py.core_token(),
            MoltObject::from_ptr(x_ptr).bits(),
            MoltObject::from_ptr(fmt_ptr).bits(),
            MoltObject::from_ptr(cos_ptr).bits(),
            MoltObject::from_ptr(sin_ptr).bits(),
            MoltObject::from_int(2).bits(),
            MoltObject::from_int(1).bits(),
            MoltObject::from_int(1).bits(),
            MoltObject::from_int(1).bits(),
            MoltObject::from_int(4).bits(),
            MoltObject::from_int(1).bits(),
            MoltObject::from_ptr(fmt_ptr).bits(),
        );
        let out_ptr = obj_from_bits(out_bits)
            .as_ptr()
            .expect("rope intrinsic should return bytes-like");
        let out = unsafe { std::slice::from_raw_parts(bytes_data(out_ptr), bytes_len(out_ptr)) };
        let values = f32_values(out);
        assert_eq!(values, vec![-3.0, 2.0, 1.0, 4.0]);
    });
}

#[test]
fn gpu_rope_apply_contiguous_rejects_odd_dim() {
    let _guard = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(_py, {
        let x_ptr = alloc_bytes(_py, &f32_bytes(&[1.0, 2.0, 3.0]));
        let cos_ptr = alloc_bytes(_py, &f32_bytes(&[1.0]));
        let sin_ptr = alloc_bytes(_py, &f32_bytes(&[0.0]));
        let fmt_ptr = alloc_string(_py, b"f");

        let out_bits = molt_gpu_rope_apply_contiguous_attached_body(
            _py.core_token(),
            MoltObject::from_ptr(x_ptr).bits(),
            MoltObject::from_ptr(fmt_ptr).bits(),
            MoltObject::from_ptr(cos_ptr).bits(),
            MoltObject::from_ptr(sin_ptr).bits(),
            MoltObject::from_int(1).bits(),
            MoltObject::from_int(1).bits(),
            MoltObject::from_int(1).bits(),
            MoltObject::from_int(1).bits(),
            MoltObject::from_int(3).bits(),
            MoltObject::from_int(1).bits(),
            MoltObject::from_ptr(fmt_ptr).bits(),
        );

        assert!(crate::exception_pending(_py));
        let _ = out_bits;
        let _ = crate::molt_exception_clear_attached_body(_py);
    });
}

#[test]
fn gpu_softmax_last_axis_contiguous_f32_roundtrip() {
    let _guard = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(_py, {
        let x_ptr = alloc_bytes(_py, &f32_bytes(&[1.0, 2.0, 3.0, 4.0]));
        let fmt_ptr = alloc_string(_py, b"f");
        let shape_ptr = alloc_tuple(
            _py,
            &[
                MoltObject::from_int(2).bits(),
                MoltObject::from_int(2).bits(),
            ],
        );

        let out_bits = molt_gpu_softmax_last_axis_contiguous_attached_body(
            _py.core_token(),
            MoltObject::from_ptr(x_ptr).bits(),
            MoltObject::from_ptr(fmt_ptr).bits(),
            MoltObject::from_ptr(shape_ptr).bits(),
            MoltObject::from_ptr(fmt_ptr).bits(),
        );
        let out_ptr = obj_from_bits(out_bits)
            .as_ptr()
            .expect("softmax intrinsic should return bytes");
        let out = unsafe { std::slice::from_raw_parts(bytes_data(out_ptr), bytes_len(out_ptr)) };
        let values = f32_values(out);
        assert!((values[0] + values[1] - 1.0).abs() < 1e-6);
        assert!((values[2] + values[3] - 1.0).abs() < 1e-6);
    });
}

#[test]
fn gpu_rms_norm_last_axis_contiguous_f32_roundtrip() {
    let _guard = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(_py, {
        let x_ptr = alloc_bytes(_py, &f32_bytes(&[3.0, 4.0, 0.0, 5.0]));
        let fmt_ptr = alloc_string(_py, b"f");
        let shape_ptr = alloc_tuple(
            _py,
            &[
                MoltObject::from_int(2).bits(),
                MoltObject::from_int(2).bits(),
            ],
        );

        let out_bits = molt_gpu_rms_norm_last_axis_contiguous_attached_body(
            _py.core_token(),
            MoltObject::from_ptr(x_ptr).bits(),
            MoltObject::from_ptr(fmt_ptr).bits(),
            MoltObject::from_ptr(shape_ptr).bits(),
            MoltObject::from_float(0.0).bits(),
            MoltObject::from_ptr(fmt_ptr).bits(),
        );
        let out_ptr = obj_from_bits(out_bits)
            .as_ptr()
            .expect("rms_norm intrinsic should return bytes");
        let out = unsafe { std::slice::from_raw_parts(bytes_data(out_ptr), bytes_len(out_ptr)) };
        let values = f32_values(out);
        assert!((values[0] - 0.84852815).abs() < 1e-6);
        assert!((values[1] - 1.1313709).abs() < 1e-6);
        assert!((values[2] - 0.0).abs() < 1e-6);
        assert!((values[3] - std::f32::consts::SQRT_2).abs() < 1e-6);
    });
}

#[test]
fn gpu_squared_relu_gate_interleaved_contiguous_f32_roundtrip() {
    let _guard = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(_py, {
        let x_ptr = alloc_bytes(
            _py,
            &f32_bytes(&[1.0, 10.0, -2.0, 20.0, 3.0, 30.0, 4.0, 40.0]),
        );
        let fmt_ptr = alloc_string(_py, b"f");
        let shape_ptr = alloc_tuple(
            _py,
            &[
                MoltObject::from_int(1).bits(),
                MoltObject::from_int(8).bits(),
            ],
        );

        let out_bits = molt_gpu_squared_relu_gate_interleaved_contiguous_attached_body(
            _py.core_token(),
            MoltObject::from_ptr(x_ptr).bits(),
            MoltObject::from_ptr(fmt_ptr).bits(),
            MoltObject::from_ptr(shape_ptr).bits(),
            MoltObject::from_ptr(fmt_ptr).bits(),
        );
        let out_ptr = obj_from_bits(out_bits)
            .as_ptr()
            .expect("squared relu gate intrinsic should return bytes");
        let out = unsafe { std::slice::from_raw_parts(bytes_data(out_ptr), bytes_len(out_ptr)) };
        let values = f32_values(out);
        assert_eq!(values, vec![10.0, 0.0, 270.0, 640.0]);
    });
}

#[test]
fn gpu_descriptor_follows_code_owner_and_ignores_public_attribute() {
    let _transaction = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(py, {
        unsafe {
            let function = crate::object::builders::alloc_test_function_obj(py, 0xF00D, 0);
            assert!(!function.is_null());
            let _function_owner = crate::PtrDropGuard::preserving(py, function);
            let callable = MoltObject::from_ptr(function).bits();
            let code = obj_from_bits(crate::ensure_function_code_bits(py, function))
                .as_ptr()
                .expect("code");
            let descriptor = alloc_string(py, b"compiler-owned descriptor");
            let replacement = alloc_string(py, b"forged mutable descriptor");
            assert!(!descriptor.is_null() && !replacement.is_null());
            let _descriptor_owner = crate::PtrDropGuard::preserving(py, descriptor);
            let _replacement_owner = crate::PtrDropGuard::preserving(py, replacement);
            let descriptor_bits = MoltObject::from_ptr(descriptor).bits();
            let replacement_bits = MoltObject::from_ptr(replacement).bits();
            assert_eq!(crate::object::layout::code_gpu_descriptor_bits(code), 0);
            let setter_name = alloc_string(py, b"molt_gpu_kernel_descriptor_set");
            assert!(!setter_name.is_null());
            let _setter_name_owner = crate::PtrDropGuard::preserving(py, setter_name);
            let exposed = crate::intrinsics::registry::molt_load_intrinsic_runtime_attached_body(
                py,
                MoltObject::from_ptr(setter_name).bits(),
                MoltObject::none().bits(),
            );
            assert!(obj_from_bits(exposed).is_none());
            assert!(!crate::exception_pending(py));
            assert_eq!(crate::object::layout::code_gpu_descriptor_bits(code), 0);
            crate::gpu_bridge::molt_gpu_kernel_descriptor_set_attached_body(
                py,
                callable,
                descriptor_bits,
            );
            assert!(!crate::exception_pending(py));
            // A published descriptor alone does not admit unregistered code.
            assert_eq!(
                crate::gpu_bridge::__molt_gpu_descriptor_is_current(
                    py.attached_context(),
                    callable,
                    descriptor_bits
                ),
                0
            );
            crate::object::layout::code_set_frame_slot_id(code, 7);
            assert_eq!(
                crate::gpu_bridge::__molt_gpu_descriptor_is_current(
                    py.attached_context(),
                    callable,
                    descriptor_bits
                ),
                1
            );
            assert_eq!(
                crate::gpu_bridge::__molt_gpu_descriptor_is_current(
                    py.attached_context(),
                    callable,
                    replacement_bits
                ),
                0
            );

            let name = dynamic_attr_name_bits(py, b"__molt_gpu_descriptor__").expect("name");
            let _name_owner = crate::PtrDropGuard::preserving(
                py,
                obj_from_bits(name).as_ptr().expect("name object"),
            );
            crate::builtins::attributes::object_setattr_raw(
                py,
                function,
                crate::builtins::attributes::MutationAttribute::new(
                    name,
                    "__molt_gpu_descriptor__",
                ),
                replacement_bits,
            )
            .expect("raw descriptor metadata assignment succeeds");
            assert!(!crate::exception_pending(py));
            // The transport reports mutation completion independently of an
            // admitted incoming error; it must not turn success into failure.
            let prior_ptr = crate::builtins::exceptions::alloc_exception(
                py,
                BuiltinExc::LookupError,
                "GPU metadata transport prior",
            );
            assert!(!prior_ptr.is_null());
            let prior = crate::builtins::exceptions::ExceptionValue::adopt(
                py,
                MoltObject::from_ptr(prior_ptr).bits(),
            );
            let prior_view =
                molt_cpython_abi::bridge::GLOBAL_BRIDGE.handle_to_borrowed_pyobj(prior.bits());
            assert!(!prior_view.is_null());
            crate::record_exception(py, prior_ptr);
            let transport_status = crate::gpu_bridge::__molt_gpu_object_setattr_raw(
                py.attached_context(),
                function,
                name,
                b"__molt_gpu_descriptor__".as_ptr(),
                b"__molt_gpu_descriptor__".len(),
                replacement_bits,
            );
            let observed = molt_cpython_abi::api::refcount::OwnedPyObject::from_owned(
                molt_cpython_abi::api::errors::PyErr_GetRaisedException(),
            );
            assert_eq!(transport_status, 0);
            assert_eq!(observed.as_ptr(), prior_view);
            let selected =
                crate::gpu_bridge::__molt_gpu_kernel_descriptor(py.attached_context(), callable);
            let _selected_owner = crate::PtrDropGuard::preserving(
                py,
                obj_from_bits(selected).as_ptr().expect("descriptor"),
            );
            assert_eq!(selected, descriptor_bits);
            crate::gpu_bridge::molt_gpu_kernel_descriptor_set_attached_body(
                py,
                callable,
                replacement_bits,
            );
            assert!(crate::exception_pending(py));
            crate::clear_exception(py);
            assert_eq!(
                crate::object::layout::code_gpu_descriptor_bits(code),
                descriptor_bits
            );
            crate::bump_function_mutation_version(function);
            assert_eq!(
                crate::gpu_bridge::__molt_gpu_descriptor_is_current(
                    py.attached_context(),
                    callable,
                    descriptor_bits
                ),
                0
            );
        }
    });
}

#[test]
fn gpu_query_identity_reuses_exact_registry_materialization() {
    let _transaction = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(py, {
        let query = crate::builtins::methods::alloc_builtin_function(
            py,
            crate::builtins::functions::RuntimeCallableRef {
                key: crate::builtins::functions::RuntimeCallable::molt_gpu_thread_id.key(),
                target: molt_gpu_runtime::molt_gpu_thread_id as *const (),
            },
            0,
        );
        let ptr = obj_from_bits(query).as_ptr().expect("query");
        let _owner = crate::PtrDropGuard::preserving(py, ptr);
        assert!(
            crate::intrinsics::registry::is_named_runtime_materialization(
                py,
                query,
                "molt_gpu_thread_id"
            )
        );
        assert!(
            !crate::intrinsics::registry::is_named_runtime_materialization(
                py,
                query,
                "molt_gpu_block_id"
            )
        );
        unsafe { crate::bump_function_mutation_version(ptr) };
        assert!(
            !crate::intrinsics::registry::is_named_runtime_materialization(
                py,
                query,
                "molt_gpu_thread_id"
            )
        );
    });
}

#[test]
fn gpu_builtin_identity_admits_positional_range_publication() {
    let _transaction = crate::test_support::RuntimeTestTransaction::with_gc_isolation();
    crate::with_gil_entry_nopanic!(py, {
        unsafe {
            let name = MoltObject::from_ptr(alloc_string(py, b"gpu_builtin_fixture")).bits();
            let module = crate::molt_module_new_attached_body(py, name);
            let publish = |public_name: &str| {
                let spec = crate::builtins::functions::python_builtin_function_info(public_name)
                    .expect("generated builtin");
                crate::builtins::functions::alloc_python_builtin_function_bits(py, spec, module)
                    .expect("published builtin")
            };
            // `isinstance` carries the positional-range policy: exact-arity raw
            // calls bind without a custom binder, so the published object is
            // the admitted dependency.
            let isinstance = publish("isinstance");
            let issubclass = publish("issubclass");
            assert!(
                crate::intrinsics::registry::is_named_python_builtin_materialization(
                    py,
                    isinstance,
                    "isinstance",
                )
            );
            assert!(
                !crate::intrinsics::registry::is_named_python_builtin_materialization(
                    py,
                    issubclass,
                    "isinstance",
                )
            );
            let ptr = obj_from_bits(isinstance).as_ptr().expect("isinstance");
            crate::bump_function_mutation_version(ptr);
            assert!(
                !crate::intrinsics::registry::is_named_python_builtin_materialization(
                    py,
                    isinstance,
                    "isinstance",
                )
            );
            assert!(!crate::exception_pending(py));
            for bits in [isinstance, issubclass, module, name] {
                dec_ref_bits(py, bits);
            }
        }
    });
}
