"""GPU API verification tests.

Tests the Python-side GPU infrastructure: Buffer, kernel simulation,
Tensor, DataFrame, ops, and all sub-module imports.
"""

import json
import math
from pathlib import Path
import pytest
import struct
import sys

# ── Core imports ─────────────────────────────────────────────────────────────


def _write_safetensors_fixture(path: Path) -> None:
    tensors = {
        "t0": ([1.0, 2.0], [2]),
        "t1": ([3.0, 4.0, 5.0, 6.0], [2, 2]),
    }
    payload = bytearray()
    header: dict[str, object] = {}
    offset = 0
    for name, (values, shape) in tensors.items():
        raw = struct.pack(f"<{len(values)}f", *values)
        header[name] = {
            "dtype": "F32",
            "shape": shape,
            "data_offsets": [offset, offset + len(raw)],
        }
        payload.extend(raw)
        offset += len(raw)
    header_bytes = json.dumps(header, separators=(",", ":")).encode("utf-8")
    with path.open("wb") as handle:
        handle.write(struct.pack("<Q", len(header_bytes)))
        handle.write(header_bytes)
        handle.write(payload)


def _write_f16_safetensors_fixture(path: Path) -> None:
    raw = struct.pack("<2e", 1.0, -3.5)
    header = {
        "t0": {
            "dtype": "F16",
            "shape": [2],
            "data_offsets": [0, len(raw)],
        }
    }
    header_bytes = json.dumps(header, separators=(",", ":")).encode("utf-8")
    with path.open("wb") as handle:
        handle.write(struct.pack("<Q", len(header_bytes)))
        handle.write(header_bytes)
        handle.write(raw)


def test_core_imports():
    from molt.gpu import Buffer, kernel, to_device, from_device, alloc
    from molt.gpu import thread_id, block_id, block_dim, grid_dim, barrier

    assert Buffer is not None
    assert callable(kernel)
    assert callable(to_device)
    assert callable(from_device)
    assert callable(alloc)
    assert callable(thread_id)
    assert callable(block_id)
    assert callable(block_dim)
    assert callable(grid_dim)
    assert callable(barrier)


def test_buffer_generic_subscription_is_runtime_stable():
    from molt.gpu import Buffer

    assert Buffer[float] is Buffer
    assert Buffer[int] is Buffer


def test_buffer_roundtrip_float():
    from molt.gpu import to_device, from_device

    data = [1.0, 2.0, 3.0, 4.0]
    buf = to_device(data)
    assert buf.size == 4
    assert buf.nbytes == 32
    assert buf.element_type is float
    assert from_device(buf) == data


def test_buffer_roundtrip_f32_array():
    import array
    from molt.gpu import to_device, from_device

    data = array.array("f", [1.25, 2.5, 3.75])
    buf = to_device(data)

    assert buf.element_type is float
    assert buf.format_char == "f"
    assert buf.itemsize == 4
    assert buf.nbytes == 12
    assert from_device(buf) == [1.25, 2.5, 3.75]
    assert buf[1] == 2.5


def test_buffer_roundtrip_int():
    from molt.gpu import to_device, from_device

    data = [10, 20, 30]
    buf = to_device(data)
    assert buf.size == 3
    assert buf.element_type is int
    assert from_device(buf) == data


def test_buffer_indexing():
    from molt.gpu import to_device

    buf = to_device([10.0, 20.0, 30.0])
    assert buf[0] == 10.0
    assert buf[1] == 20.0
    assert buf[2] == 30.0


def test_buffer_setitem():
    from molt.gpu import alloc

    buf = alloc(3, float)
    buf[0] = 42.0
    buf[1] = 99.0
    assert buf[0] == 42.0
    assert buf[1] == 99.0
    assert buf[2] == 0.0


def test_alloc_zeros():
    from molt.gpu import alloc, from_device

    buf = alloc(5, float)
    assert from_device(buf) == [0.0, 0.0, 0.0, 0.0, 0.0]


# ── Kernel simulation ───────────────────────────────────────────────────────


def test_kernel_simulation():
    """Kernel decorator + simulated sequential execution."""
    import molt.gpu as gpu

    @gpu.kernel
    def vector_add(a, b, c, n):
        tid = gpu.thread_id()
        if tid < n:
            c[tid] = a[tid] + b[tid]

    a = gpu.to_device([1.0, 2.0, 3.0, 4.0])
    b = gpu.to_device([10.0, 20.0, 30.0, 40.0])
    c = gpu.alloc(4, float)
    vector_add[1, 4](a, b, c, 4)
    result = gpu.from_device(c)
    assert result == [11.0, 22.0, 33.0, 44.0], f"Got {result}"


def test_kernel_scalar_multiply():
    import molt.gpu as gpu

    @gpu.kernel
    def scale(a, out, factor, n):
        tid = gpu.thread_id()
        if tid < n:
            out[tid] = a[tid] * factor

    # NOTE: factor is a plain Python float, not a Buffer
    a = gpu.to_device([2.0, 4.0, 6.0])
    out = gpu.alloc(3, float)
    scale[1, 3](a, out, 3.0, 3)
    result = gpu.from_device(out)
    assert result == [6.0, 12.0, 18.0], f"Got {result}"


def test_kernel_simulation_exposes_launch_geometry(monkeypatch):
    import molt.gpu as gpu
    from molt.gpu import thread_id as imported_thread_id

    monkeypatch.setattr(gpu, "_MOLT_GPU_KERNEL_LAUNCH", None, raising=False)
    monkeypatch.setattr(gpu, "_runtime_active", lambda: False)

    @gpu.kernel
    def capture(tids, block_ids, block_dims, grid_dims, n):
        tid = imported_thread_id()
        if tid < n:
            tids[tid] = tid
            block_ids[tid] = gpu.block_id()
            block_dims[tid] = gpu.block_dim()
            grid_dims[tid] = gpu.grid_dim()

    n = 6
    tids = gpu.alloc(n, int)
    block_ids = gpu.alloc(n, int)
    block_dims = gpu.alloc(n, int)
    grid_dims = gpu.alloc(n, int)

    capture[2, 3](tids, block_ids, block_dims, grid_dims, n)

    assert gpu.from_device(tids) == [0, 1, 2, 3, 4, 5]
    assert gpu.from_device(block_ids) == [0, 0, 0, 1, 1, 1]
    assert gpu.from_device(block_dims) == [3, 3, 3, 3, 3, 3]
    assert gpu.from_device(grid_dims) == [2, 2, 2, 2, 2, 2]


def _install_native_launch_family(monkeypatch, gpu, launch):
    family = {
        "molt_gpu_kernel_launch_python": launch,
        "molt_gpu_thread_id": lambda: 9,
        "molt_gpu_block_id": lambda: 3,
        "molt_gpu_block_dim": lambda: 3,
        "molt_gpu_grid_dim": lambda: 4,
        "molt_gpu_barrier": lambda: None,
    }
    monkeypatch.setattr(gpu, "_MOLT_GPU_KERNEL_LAUNCH", None, raising=False)
    monkeypatch.setattr(gpu, "_runtime_active", lambda: True)
    monkeypatch.setattr(gpu, "_require_intrinsic", family.__getitem__)
    for name in ("thread_id", "block_id", "block_dim", "grid_dim", "barrier"):
        monkeypatch.setattr(gpu, name, family["molt_gpu_" + name])
    return family


def test_kernel_launcher_uses_backend_intrinsic_when_available(monkeypatch):
    import molt.gpu as gpu

    executed = []
    calls = []

    @gpu.kernel
    def vector_add(a, b, c, n):
        executed.append("ran")
        tid = gpu.thread_id()
        if tid < n:
            c[tid] = a[tid] + b[tid]

    def fake_launch(func, grid, threads, args):
        calls.append((func.__name__, grid, threads, len(args)))
        return None

    _install_native_launch_family(monkeypatch, gpu, fake_launch)

    a = gpu.to_device([1.0, 2.0, 3.0, 4.0])
    b = gpu.to_device([10.0, 20.0, 30.0, 40.0])
    c = gpu.alloc(4, float)

    vector_add[2, 4](a, b, c, 4)

    assert calls == [("vector_add", 2, 4, 4)]
    assert executed == []
    assert gpu.from_device(c) == [0.0, 0.0, 0.0, 0.0]


def test_kernel_launcher_resolves_backend_intrinsic_lazily(monkeypatch):
    import molt.gpu as gpu

    executed = []
    calls = []

    @gpu.kernel
    def vector_add(a, b, c, n):
        executed.append("ran")
        tid = gpu.thread_id()
        if tid < n:
            c[tid] = a[tid] + b[tid]

    def fake_launch(func, grid, threads, args):
        calls.append((func.__name__, grid, threads, len(args)))

    loads = []
    _install_native_launch_family(monkeypatch, gpu, fake_launch)
    original_loader = gpu._require_intrinsic

    def fake_load(name):
        loads.append(name)
        return original_loader(name)

    monkeypatch.setattr(gpu, "_require_intrinsic", fake_load)
    assert loads == []

    a = gpu.to_device([1.0])
    b = gpu.to_device([2.0])
    c = gpu.alloc(1, float)
    vector_add[1, 1](a, b, c, 1)

    assert loads == ["molt_gpu_kernel_launch_python"]
    assert gpu.thread_id() == 9
    assert loads == ["molt_gpu_kernel_launch_python"]
    assert gpu.thread_id() == 9
    assert len(loads) == 1
    assert calls == [("vector_add", 1, 1, 4)]
    assert executed == []
    assert gpu.from_device(c) == [0.0]


def test_kernel_launcher_normalizes_single_int_and_dict_configs(monkeypatch):
    import molt.gpu as gpu

    calls = []

    @gpu.kernel
    def noop():
        raise AssertionError("backend launch should own execution")

    def fake_launch(func, grid, threads, args):
        calls.append((func.__name__, grid, threads, len(args)))

    _install_native_launch_family(monkeypatch, gpu, fake_launch)

    noop[7]()
    noop[{"grid": 3, "threads": 5}]()
    noop[{"threads": 11}]()

    assert calls == [
        ("noop", 7, 256, 0),
        ("noop", 3, 5, 0),
        ("noop", 256, 11, 0),
    ]


def test_kernel_launcher_config_does_not_leak_between_calls(monkeypatch):
    import molt.gpu as gpu

    calls = []

    @gpu.kernel
    def noop():
        raise AssertionError("backend launch should own execution")

    def fake_launch(func, grid, threads, args):
        calls.append((func.__name__, grid, threads, len(args)))

    _install_native_launch_family(monkeypatch, gpu, fake_launch)

    configured = noop[2, 3]
    configured()
    noop()
    noop[4]()
    noop()

    assert calls == [
        ("noop", 2, 3, 0),
        ("noop", 256, 256, 0),
        ("noop", 4, 256, 0),
        ("noop", 256, 256, 0),
    ]


@pytest.mark.parametrize(
    ("config", "exc_type", "message"),
    (
        (True, TypeError, "GPU launch grid must be a positive integer"),
        (0, ValueError, "GPU launch grid must be positive"),
        ((1, 2, 3), ValueError, "GPU launch tuple config must contain"),
        ({}, ValueError, "GPU launch config dict must set grid or threads"),
        ({"grid": 1.0}, TypeError, "GPU launch grid must be a positive integer"),
        ({"blocks": 1}, ValueError, "unknown GPU launch config field"),
        ({"grid": 1, "threads": False}, TypeError, "GPU launch threads"),
    ),
)
def test_kernel_launcher_rejects_invalid_launch_configs(config, exc_type, message):
    import molt.gpu as gpu

    @gpu.kernel
    def noop():
        raise AssertionError("invalid launch config must fail before execution")

    with pytest.raises(exc_type, match=message):
        noop[config]


def test_kernel_launcher_runtime_active_missing_intrinsic_refuses(monkeypatch):
    import molt.gpu as gpu

    executed = []

    @gpu.kernel
    def vector_add(a, b, c, n):
        executed.append("ran")
        tid = gpu.thread_id()
        if tid < n:
            c[tid] = a[tid] + b[tid]

    monkeypatch.setattr(gpu, "_MOLT_GPU_KERNEL_LAUNCH", None, raising=False)
    monkeypatch.setattr(gpu, "_runtime_active", lambda: True)
    monkeypatch.setattr(
        gpu,
        "_require_intrinsic",
        lambda name: (_ for _ in ()).throw(
            RuntimeError(f"intrinsic unavailable: {name}")
        ),
    )

    a = gpu.to_device([1.0])
    b = gpu.to_device([2.0])
    c = gpu.alloc(1, float)

    with pytest.raises(
        RuntimeError, match="intrinsic unavailable: molt_gpu_kernel_launch_python"
    ):
        vector_add[1, 1](a, b, c, 1)
    assert executed == []
    assert gpu.from_device(c) == [0.0]


def test_kernel_simulation_restores_thread_id_after_kernel_error(monkeypatch):
    import molt.gpu as gpu

    original_thread_id = gpu.thread_id
    original_block_id = gpu.block_id
    original_block_dim = gpu.block_dim
    original_grid_dim = gpu.grid_dim
    monkeypatch.setattr(gpu, "_MOLT_GPU_KERNEL_LAUNCH", None, raising=False)
    monkeypatch.setattr(gpu, "_runtime_active", lambda: False)

    @gpu.kernel
    def explode():
        assert gpu.thread_id() == 0
        assert gpu.block_id() == 0
        assert gpu.block_dim() == 2
        assert gpu.grid_dim() == 1
        raise RuntimeError("boom")

    with pytest.raises(RuntimeError, match="boom"):
        explode[1, 2]()

    assert gpu.thread_id is original_thread_id
    assert gpu.block_id is original_block_id
    assert gpu.block_dim is original_block_dim
    assert gpu.grid_dim is original_grid_dim
    assert gpu.thread_id() == 0
    assert gpu.block_id() == 0
    assert gpu.block_dim() == 1
    assert gpu.grid_dim() == 1


# ── Tensor ───────────────────────────────────────────────────────────────────


def test_kernel_simulation_propagates_out_of_bounds_index(monkeypatch):
    import molt.gpu as gpu

    original_thread_id = gpu.thread_id
    original_block_id = gpu.block_id
    original_block_dim = gpu.block_dim
    original_grid_dim = gpu.grid_dim
    monkeypatch.setattr(gpu, "_MOLT_GPU_KERNEL_LAUNCH", None, raising=False)
    monkeypatch.setattr(gpu, "_runtime_active", lambda: False)

    @gpu.kernel
    def unguarded_write(out):
        out[gpu.thread_id()] = 1.0

    out = gpu.alloc(1, float)

    with pytest.raises(IndexError, match=r"Buffer index 1 out of range"):
        unguarded_write[1, 2](out)

    assert gpu.thread_id is original_thread_id
    assert gpu.block_id is original_block_id
    assert gpu.block_dim is original_block_dim
    assert gpu.grid_dim is original_grid_dim
    assert gpu.thread_id() == 0
    assert gpu.block_id() == 0
    assert gpu.block_dim() == 1
    assert gpu.grid_dim() == 1
    assert gpu.from_device(out) == [1.0]


def test_tensor_create_and_shape():
    from molt.gpu.tensor import Tensor

    t = Tensor([[1, 2, 3], [4, 5, 6]])
    assert t.shape == (2, 3)
    assert t.ndim == 2
    assert t.size == 6


def test_tensor_matmul():
    from molt.gpu.tensor import Tensor

    a = Tensor([[1, 2], [3, 4]])
    b = Tensor([[5, 6], [7, 8]])
    c = a @ b
    assert c.to_list() == [[19.0, 22.0], [43.0, 50.0]]


def test_tensor_matmul_preserves_f32_output_layout():
    import array
    from molt.gpu import to_device
    from molt.gpu.tensor import Tensor

    a = Tensor(to_device(array.array("f", [1.0, 2.0, 3.0, 4.0])), shape=(2, 2))
    b = Tensor(to_device(array.array("f", [5.0, 6.0, 7.0, 8.0])), shape=(2, 2))

    out = a @ b

    assert out.shape == (2, 2)
    assert out.to_list() == [[19.0, 22.0], [43.0, 50.0]]
    assert out._buf.format_char == "f"
    assert out._buf.itemsize == 4


def test_tensor_linear_split_last_dim_preserves_f32_output_layout():
    import array
    from molt.gpu import to_device
    from molt.gpu.tensor import Tensor

    x = Tensor(to_device(array.array("f", [1.0, 2.0, 3.0, 4.0])), shape=(2, 2))
    w = Tensor(
        to_device(array.array("f", [1.0, 0.0, 0.0, 1.0, 1.0, 1.0, 2.0, 0.0, 0.0, 2.0])),
        shape=(5, 2),
    )

    left, right = x.linear_split_last_dim(w, (2, 3))

    assert left.shape == (2, 2)
    assert right.shape == (2, 3)
    assert left.to_list() == [[1.0, 2.0], [3.0, 4.0]]
    assert right.to_list() == [[3.0, 2.0, 4.0], [7.0, 6.0, 8.0]]
    assert left._buf.format_char == "f"
    assert right._buf.format_char == "f"


def test_tensor_linear_squared_relu_gate_interleaved_preserves_f32_output_layout():
    import array
    from molt.gpu import to_device
    from molt.gpu.tensor import Tensor

    x = Tensor(to_device(array.array("f", [1.0, 2.0, 3.0, 4.0])), shape=(2, 2))
    w = Tensor(
        to_device(array.array("f", [1.0, 0.0, 0.0, 1.0, 1.0, 1.0, 2.0, 0.0])),
        shape=(4, 2),
    )

    out = x.linear_squared_relu_gate_interleaved(w)

    assert out.shape == (2, 2)
    assert out.to_list() == [[2.0, 18.0], [36.0, 294.0]]
    assert out._buf.format_char == "f"
    assert out._buf.itemsize == 4


def test_tensor_functional_linear_family_preserves_f32_output_layout():
    import array
    from molt.gpu import to_device
    from molt.gpu.tensor import (
        Tensor,
        tensor_linear,
        tensor_linear_split_last_dim,
        tensor_linear_squared_relu_gate_interleaved,
    )

    x = Tensor(to_device(array.array("f", [1.0, 2.0, 3.0, 4.0])), shape=(2, 2))
    split_weight = Tensor(
        to_device(array.array("f", [1.0, 0.0, 0.0, 1.0, 1.0, 1.0, 2.0, 0.0, 0.0, 2.0])),
        shape=(5, 2),
    )
    gate_weight = Tensor(
        to_device(array.array("f", [1.0, 0.0, 0.0, 1.0, 1.0, 1.0, 2.0, 0.0])),
        shape=(4, 2),
    )

    proj = tensor_linear(x, split_weight)
    left, right = tensor_linear_split_last_dim(x, split_weight, (2, 3))
    gated = tensor_linear_squared_relu_gate_interleaved(x, gate_weight)

    assert proj._buf.format_char == "f"
    assert left._buf.format_char == "f"
    assert right._buf.format_char == "f"
    assert gated._buf.format_char == "f"
    assert proj.to_list() == [[1.0, 2.0, 3.0, 2.0, 4.0], [3.0, 4.0, 7.0, 6.0, 8.0]]
    assert left.to_list() == [[1.0, 2.0], [3.0, 4.0]]
    assert right.to_list() == [[3.0, 2.0, 4.0], [7.0, 6.0, 8.0]]
    assert gated.to_list() == [[2.0, 18.0], [36.0, 294.0]]


def test_tensor_linear_split_last_dim_prefers_contiguous_intrinsic(
    monkeypatch,
):
    import array
    from molt.gpu import to_device
    import molt.gpu.tensor as tensor_mod
    from molt.gpu.tensor import Tensor, tensor_linear_split_last_dim

    x = Tensor(to_device(array.array("f", [1.0, 2.0, 3.0, 4.0])), shape=(2, 2))
    w = Tensor(
        to_device(array.array("f", [1.0, 0.0, 0.0, 1.0, 1.0, 1.0, 2.0, 0.0, 0.0, 2.0])),
        shape=(5, 2),
    )

    calls = []

    def fake_contiguous(
        x_data, x_format, w_data, w_format, outer, in_features, sizes_arg, out_format
    ):
        calls.append((x.shape, w.shape, tuple(sizes_arg)))
        del x_data, x_format, w_data, w_format, outer, in_features, out_format
        left = array.array("f", [1.0, 2.0, 3.0, 4.0]).tobytes()
        right = array.array("f", [3.0, 2.0, 4.0, 7.0, 6.0, 8.0]).tobytes()
        return (left, right)

    monkeypatch.setattr(
        tensor_mod,
        "_MOLT_GPU_LINEAR_SPLIT_LAST_DIM_CONTIGUOUS",
        fake_contiguous,
    )
    monkeypatch.setattr(
        tensor_mod,
        "_MOLT_GPU_TENSOR_LINEAR_SPLIT_LAST_DIM",
        lambda *_args, **_kwargs: (_ for _ in ()).throw(
            AssertionError(
                "tensor-level split intrinsic should not be used when contiguous primitive is available"
            )
        ),
    )

    left, right = tensor_linear_split_last_dim(x, w, (2, 3))

    assert calls == [((2, 2), (5, 2), (2, 3))]
    assert left.to_list() == [[1.0, 2.0], [3.0, 4.0]]
    assert right.to_list() == [[3.0, 2.0, 4.0], [7.0, 6.0, 8.0]]


def test_tensor_scaled_dot_product_attention_matches_manual_path():
    import array
    from molt.gpu import to_device
    from molt.gpu.tensor import (
        Tensor,
        tensor_data_list,
        tensor_permute_dims,
        tensor_scaled_dot_product_attention,
        tensor_softmax_last_axis,
    )

    q = Tensor(to_device(array.array("f", [1.0, 0.0, 0.0, 1.0])), shape=(1, 1, 2, 2))
    k = Tensor(to_device(array.array("f", [1.0, 0.0, 0.0, 1.0])), shape=(1, 1, 2, 2))
    v = Tensor(to_device(array.array("f", [10.0, 1.0, 2.0, 20.0])), shape=(1, 1, 2, 2))
    mask = Tensor(
        to_device(array.array("f", [0.0, -1.0e9, -1.0e9, 0.0])),
        shape=(1, 1, 2, 2),
    )

    out = tensor_scaled_dot_product_attention(q, k, v, mask, 1.0)
    manual = (
        tensor_softmax_last_axis(
            (q @ tensor_permute_dims(k, (0, 1, 3, 2))) * 1.0 + mask
        )
        @ v
    )

    assert out.shape == (1, 1, 2, 2)
    assert out._buf.format_char == manual._buf.format_char
    assert tensor_data_list(out) == tensor_data_list(manual)
    assert out.to_list() == [[[[10.0, 1.0], [2.0, 20.0]]]]


def test_tensor_scaled_dot_product_attention_method_matches_free_function():
    import math

    from molt.gpu.tensor import Tensor, tensor_scaled_dot_product_attention

    q = Tensor([1.0, 0.0, 0.0, 1.0], shape=(1, 1, 2, 2))
    k = Tensor([1.0, 0.0, 0.0, 1.0], shape=(1, 1, 2, 2))
    v = Tensor([10.0, 1.0, 2.0, 20.0], shape=(1, 1, 2, 2))
    mask = Tensor([0.0, -1.0e9, -1.0e9, 0.0], shape=(1, 1, 2, 2))

    method_out = q.scaled_dot_product_attention(
        k,
        v,
        attn_mask=mask,
        scale=None,
        is_causal=False,
    )
    free_out = tensor_scaled_dot_product_attention(
        q,
        k,
        v,
        mask,
        1.0 / math.sqrt(q.shape[-1]),
    )

    assert method_out.shape == free_out.shape
    assert method_out.to_list() == free_out.to_list()


def test_tensor_scaled_dot_product_attention_method_supports_causal_mask():
    from molt.gpu.tensor import Tensor

    q = Tensor([1.0, 0.0, 0.0, 1.0], shape=(1, 1, 2, 2))
    k = Tensor([-2.0e9, 0.0, 0.0, 1.0], shape=(1, 1, 2, 2))
    v = Tensor([10.0, 1.0, 2.0, 20.0], shape=(1, 1, 2, 2))

    out = q.scaled_dot_product_attention(k, v, is_causal=True)

    assert out.shape == (1, 1, 2, 2)
    assert out.to_list()[0][0][0] == [10.0, 1.0]


def test_tensor_cast_accepts_tinygrad_dtype_aliases():
    from tinygrad.dtypes import dtypes
    from molt.gpu.tensor import Tensor

    t = Tensor([1, 2], shape=(2,), dtype=int)

    as_float = t.cast(dtypes.float32)
    as_int = as_float.cast(dtypes.int32)

    assert as_float.to_list() == [1.0, 2.0]
    assert as_float._buf.format_char in {"f", "d"}
    assert as_int.to_list() == [1, 2]


def test_tensor_cast_to_bool_uses_nonzero_semantics():
    from tinygrad.dtypes import dtypes
    from molt.gpu.tensor import Tensor

    values = Tensor([0.5, -0.5, 0.0, -0.0, 2.0, float("nan")])

    as_bool = values.cast(dtypes.bool_)

    assert as_bool.to_list() == [True, True, False, False, True, True]
    assert as_bool.dtype == dtypes.bool_


def test_tinygrad_tensor_explicit_dtype_uses_matching_storage():
    from tinygrad import Tensor
    from tinygrad.dtypes import dtypes

    int_tensor = Tensor([1, 2], dtype=dtypes.int32)
    bool_tensor = Tensor([True, False], dtype=dtypes.bool)

    assert int_tensor.to_list() == [1, 2]
    assert int_tensor._buf.element_type is int
    assert int_tensor._buf.format_char == "i"
    assert int_tensor.dtype == dtypes.int32
    assert bool_tensor.to_list() == [True, False]
    assert bool_tensor._buf.element_type is int
    assert bool_tensor._buf.format_char == "?"
    assert bool_tensor.dtype == dtypes.bool


def test_tinygrad_tensor_where_broadcasts_and_promotes_branch_storage():
    from tinygrad import Tensor
    from tinygrad.dtypes import dtypes

    cond = Tensor([1, 0], shape=(2, 1), dtype=dtypes.int32)
    branch = Tensor([1.5, 2.5, 3.5], shape=(1, 3))

    out = cond.where(5, branch)

    assert out.shape == (2, 3)
    assert out.to_list() == [[5.0, 5.0, 5.0], [1.5, 2.5, 3.5]]
    assert out._buf.element_type is float
    assert out._buf.format_char == "d"
    assert out.dtype == dtypes.float64


def test_tinygrad_tensor_where_descriptor_preserves_integer_storage():
    from tinygrad import Tensor
    from tinygrad.dtypes import dtypes

    cond = Tensor([2, 0], shape=(2, 1), dtype=dtypes.int32)
    out = Tensor.where(
        cond,
        Tensor([7], dtype=dtypes.int32),
        Tensor([1, 2, 3], shape=(1, 3), dtype=dtypes.int32),
    )

    assert out.shape == (2, 3)
    assert out.to_list() == [[7, 7, 7], [1, 2, 3]]
    assert out._buf.element_type is int
    assert out._buf.format_char == "i"
    assert out.dtype == dtypes.int32


def test_tinygrad_tensor_movement_views_match_upstream_and_preserve_storage():
    import array
    from tinygrad import Tensor
    from tinygrad.dtypes import dtypes
    from molt.gpu import to_device

    base = Tensor(
        to_device(array.array("f", [1.0, 2.0, 3.0, 4.0, 5.0, 6.0])),
        shape=(2, 3),
    )

    out = base.pad((1, 0, 0, 1)).shrink(((1, 3), (1, 3))).flip(1).contiguous()

    assert out.shape == (2, 2)
    assert out.to_list() == [[5.0, 4.0], [0.0, 0.0]]
    assert out.dtype == dtypes.float32
    assert out._buf.format_char == "f"
    assert out._buf.itemsize == 4
    assert out._buf is not base._buf


def test_tinygrad_tensor_integer_binary_promotion_uses_widest_branch_storage():
    from tinygrad import Tensor
    from tinygrad.dtypes import dtypes

    left = Tensor([1, 2], dtype=dtypes.int32)
    right = Tensor([3, 4], dtype=dtypes.int64)

    out = left + right

    assert out.to_list() == [4, 6]
    assert out._buf.element_type is int
    assert out._buf.format_char == "q"
    assert out.dtype == dtypes.int64


def test_zeros_uses_intrinsic_when_available(monkeypatch):
    import molt.gpu.tensor as tensor_mod
    from molt.gpu.tensor import Tensor, zeros

    calls = []

    def fake_intrinsic(shape_arg, dtype_arg):
        calls.append((tuple(shape_arg), dtype_arg))
        return Tensor([0.0, 0.0], shape=(2,), dtype=dtype_arg)

    monkeypatch.setattr(tensor_mod, "_MOLT_GPU_TENSOR_ZEROS", fake_intrinsic)

    out = zeros(2)

    assert calls == [((2,), float)]
    assert out.to_list() == [0.0, 0.0]


def test_tensor_scaled_dot_product_attention_uses_intrinsic_when_available(
    monkeypatch,
):
    import molt.gpu.tensor as tensor_mod
    from molt.gpu.tensor import Tensor, tensor_scaled_dot_product_attention

    calls = []

    def fake_intrinsic(q_arg, k_arg, v_arg, mask_arg, scale_arg):
        calls.append((q_arg.shape, k_arg.shape, v_arg.shape, mask_arg.shape, scale_arg))
        return Tensor([10.0, 1.0, 2.0, 20.0], shape=(1, 1, 2, 2), dtype=float)

    monkeypatch.setattr(
        tensor_mod,
        "_MOLT_GPU_TENSOR_SCALED_DOT_PRODUCT_ATTENTION",
        fake_intrinsic,
    )
    monkeypatch.setenv("MOLT_GPU_BACKEND", " WEBGPU ")

    q = Tensor([1.0, 0.0, 0.0, 1.0], shape=(1, 1, 2, 2), dtype=float)
    k = Tensor([1.0, 0.0, 0.0, 1.0], shape=(1, 1, 2, 2), dtype=float)
    v = Tensor([10.0, 1.0, 2.0, 20.0], shape=(1, 1, 2, 2), dtype=float)
    mask = Tensor([0.0, -1.0e9, -1.0e9, 0.0], shape=(1, 1, 2, 2), dtype=float)

    out = tensor_scaled_dot_product_attention(q, k, v, mask, 1.0)

    assert calls == [((1, 1, 2, 2), (1, 1, 2, 2), (1, 1, 2, 2), (1, 1, 2, 2), 1.0)]
    assert out.to_list() == [[[[10.0, 1.0], [2.0, 20.0]]]]


def test_tensor_scaled_dot_product_attention_uses_composed_path_without_gpu_backend(
    monkeypatch,
):
    import molt.gpu.tensor as tensor_mod
    from molt.gpu.tensor import Tensor, tensor_scaled_dot_product_attention

    monkeypatch.delenv("MOLT_GPU_BACKEND", raising=False)
    monkeypatch.setattr(
        tensor_mod,
        "_MOLT_GPU_TENSOR_SCALED_DOT_PRODUCT_ATTENTION",
        lambda *_args, **_kwargs: (_ for _ in ()).throw(
            AssertionError(
                "fused attention intrinsic should not be used without explicit GPU backend"
            )
        ),
    )

    q = Tensor([1.0, 0.0, 0.0, 1.0], shape=(1, 1, 2, 2), dtype=float)
    k = Tensor([1.0, 0.0, 0.0, 1.0], shape=(1, 1, 2, 2), dtype=float)
    v = Tensor([10.0, 1.0, 2.0, 20.0], shape=(1, 1, 2, 2), dtype=float)
    mask = Tensor([0.0, -1.0e9, -1.0e9, 0.0], shape=(1, 1, 2, 2), dtype=float)

    out = tensor_scaled_dot_product_attention(q, k, v, mask, 1.0)

    assert out.to_list() == [[[[10.0, 1.0], [2.0, 20.0]]]]


def test_tensor_functional_permute_and_softmax_last_axis_preserve_f32_layout():
    import array
    from molt.gpu import to_device
    from molt.gpu.tensor import Tensor, tensor_permute_dims, tensor_softmax_last_axis

    t = Tensor(
        to_device(array.array("f", [1.0, 2.0, 3.0, 4.0])),
        shape=(1, 2, 1, 2),
    )
    permuted = tensor_permute_dims(t, (0, 2, 1, 3))
    softmaxed = tensor_softmax_last_axis(
        Tensor(to_device(array.array("f", [1.0, 2.0, 3.0, 4.0])), shape=(2, 2))
    )

    assert permuted.to_list() == [[[[1.0, 2.0], [3.0, 4.0]]]]
    assert permuted._buf.format_char == "f"
    assert softmaxed._buf.format_char == "f"
    rows = softmaxed.to_list()
    for row in rows:
        assert abs(sum(row) - 1.0) < 1e-6


def test_tensor_functional_reshape_and_data_list_preserve_layout():
    import array
    from molt.gpu import to_device
    from molt.gpu.tensor import Tensor, tensor_data_list, tensor_reshape_view

    t = Tensor(to_device(array.array("f", [1.0, 2.0, 3.0, 4.0])), shape=(4,))
    reshaped = tensor_reshape_view(t, (2, 2))

    assert reshaped.to_list() == [[1.0, 2.0], [3.0, 4.0]]
    assert reshaped._buf.format_char == "f"
    assert tensor_data_list(reshaped) == [1.0, 2.0, 3.0, 4.0]


def test_tensor_functional_take_rows_preserves_layout():
    import array
    from molt.gpu import to_device
    from molt.gpu.tensor import Tensor, tensor_take_rows

    weight = Tensor(
        to_device(array.array("f", [1.0, 2.0, 3.0, 4.0, 5.0, 6.0])),
        shape=(3, 2),
    )

    out = tensor_take_rows(weight, [2, 0])

    assert out.shape == (2, 2)
    assert out.to_list() == [[5.0, 6.0], [1.0, 2.0]]
    assert out._buf.format_char == "f"


def test_tensor_linear_weight_layout_matches_transposed_matmul():
    from molt.gpu.tensor import Tensor

    x = Tensor([[1.0, 2.0], [3.0, 4.0]])
    weight = Tensor([[5.0, 6.0], [7.0, 8.0], [9.0, 10.0]])

    expected = x @ weight.transpose()
    got = x.linear(weight)

    assert got.shape == (2, 3)
    assert got.to_list() == expected.to_list()


def test_tensor_linear_preserves_f32_output_layout():
    import array
    from molt.gpu import to_device
    from molt.gpu.tensor import Tensor

    x = Tensor(to_device(array.array("f", [1.0, 2.0, 3.0, 4.0])), shape=(2, 2))
    weight = Tensor(
        to_device(array.array("f", [5.0, 6.0, 7.0, 8.0, 9.0, 10.0])),
        shape=(3, 2),
    )

    out = x.linear(weight)

    assert out.shape == (2, 3)
    assert out.to_list() == [[17.0, 23.0, 29.0], [39.0, 53.0, 67.0]]
    assert out._buf.format_char == "f"
    assert out._buf.itemsize == 4


def test_tensor_take_rows_preserves_values_and_f32_buffer_layout():
    import array
    from molt.gpu import to_device
    from molt.gpu.tensor import Tensor

    weight = Tensor(
        to_device(array.array("f", [1.0, 2.0, 3.0, 4.0, 5.0, 6.0])), shape=(3, 2)
    )

    out = weight.take_rows([2, 0])

    assert out.shape == (2, 2)
    assert out.to_list() == [[5.0, 6.0], [1.0, 2.0]]
    assert out._buf.format_char == "f"
    assert out._buf.itemsize == 4


def test_tensor_split_last_dim_preserves_values_and_f32_layout():
    import array
    from molt.gpu import to_device
    from molt.gpu.tensor import Tensor

    t = Tensor(
        to_device(array.array("f", [1.0, 2.0, 3.0, 4.0, 5.0, 6.0])),
        shape=(1, 6),
    )

    a, b, c = t.split_last_dim((2, 2, 2))

    assert a.to_list() == [[1.0, 2.0]]
    assert b.to_list() == [[3.0, 4.0]]
    assert c.to_list() == [[5.0, 6.0]]
    assert a._buf.format_char == "f"
    assert b._buf.format_char == "f"
    assert c._buf.format_char == "f"


def test_tensor_split_last_dim_rejects_non_integral_sizes():
    import array
    from molt.gpu import to_device
    from molt.gpu.tensor import Tensor

    t = Tensor(
        to_device(array.array("f", [1.0, 2.0, 3.0, 4.0, 5.0])),
        shape=(1, 5),
    )

    with pytest.raises(TypeError, match="split sizes must be integers"):
        t.split_last_dim((1.9, 3.1))


def test_tensor_repeat_axis_preserves_values_and_f32_layout():
    import array
    from molt.gpu import to_device
    from molt.gpu.tensor import Tensor

    t = Tensor(
        to_device(array.array("f", [1.0, 2.0, 3.0, 4.0])),
        shape=(1, 2, 2),
    )

    out = t.repeat_axis(1, 3)

    assert out.shape == (1, 6, 2)
    assert out.to_list() == [
        [[1.0, 2.0], [1.0, 2.0], [1.0, 2.0], [3.0, 4.0], [3.0, 4.0], [3.0, 4.0]]
    ]
    assert out._buf.format_char == "f"
    assert out._buf.itemsize == 4


def test_tensor_repeat_axis_negative_axis_and_zero_repeats():
    from molt.gpu.tensor import Tensor

    t = Tensor([[1, 2], [3, 4]])

    out = t.repeat_axis(-1, 0)

    assert out.shape == (2, 0)
    assert out.size == 0
    assert out.to_list() == [[], []]
    assert out._buf.format_char == "d"


def test_tensor_repeat_axis_single_repeat_returns_view():
    from molt.gpu.tensor import Tensor

    t = Tensor([[1.0, 2.0, 3.0]])

    out = t.repeat_axis(1, 1)

    assert out.shape == (1, 3)
    assert out.to_list() == [[1.0, 2.0, 3.0]]
    assert out._buf is t._buf


def test_tensor_indexing_preserves_subtensor_buffer_layout():
    import array
    from molt.gpu import to_device
    from molt.gpu.tensor import Tensor

    tensor = Tensor(
        to_device(array.array("f", [1.0, 2.0, 3.0, 4.0, 5.0, 6.0])),
        shape=(3, 2),
    )

    row = tensor[1]

    assert row.shape == (2,)
    assert row.to_list() == [3.0, 4.0]
    assert row._buf.format_char == "f"
    assert row._buf.itemsize == 4


def test_tensor_batched_matmul_preserves_all_leading_dims():
    from molt.gpu.tensor import Tensor

    a = Tensor(list(range(1, 1 + 1 * 2 * 3 * 4)), shape=(1, 2, 3, 4))
    b = Tensor(list(range(1, 1 + 1 * 2 * 4 * 2)), shape=(1, 2, 4, 2))

    out = a @ b

    assert out.shape == (1, 2, 3, 2)
    assert out.to_list() == [
        [
            [[50.0, 60.0], [114.0, 140.0], [178.0, 220.0]],
            [[706.0, 764.0], [898.0, 972.0], [1090.0, 1180.0]],
        ]
    ]


def test_tensor_elementwise():
    from molt.gpu.tensor import Tensor

    a = Tensor([1.0, 2.0, 3.0])
    b = Tensor([4.0, 5.0, 6.0])
    assert (a + b).to_list() == [5.0, 7.0, 9.0]
    assert (a * 2).to_list() == [2.0, 4.0, 6.0]
    assert (a - b).to_list() == [-3.0, -3.0, -3.0]


def test_tensor_broadcast_leading_singletons():
    from molt.gpu.tensor import Tensor

    a = Tensor(list(range(1, 1 + 2 * 2 * 2)), shape=(2, 2, 2))
    b = Tensor([10.0, 20.0], shape=(1, 1, 1, 2))

    c = a + b
    assert c.shape == (1, 2, 2, 2)
    assert c.to_list() == [
        [
            [[11.0, 22.0], [13.0, 24.0]],
            [[15.0, 26.0], [17.0, 28.0]],
        ]
    ]


def test_tensor_broadcast_preserves_f32_output_layout():
    import array
    from molt.gpu import to_device
    from molt.gpu.tensor import Tensor

    a = Tensor(to_device(array.array("f", [1.0, 2.0, 3.0, 4.0])), shape=(2, 2))
    b = Tensor(to_device(array.array("f", [10.0, 20.0])), shape=(1, 2))

    out = a + b

    assert out.shape == (2, 2)
    assert out.to_list() == [[11.0, 22.0], [13.0, 24.0]]
    assert out._buf.format_char == "f"
    assert out._buf.itemsize == 4


def test_tensor_broadcast_promotes_mixed_int_and_float_to_float():
    import array
    from molt.gpu import to_device
    from molt.gpu.tensor import Tensor

    ints = Tensor(to_device(array.array("q", [1, 2])), dtype=int)
    floats = Tensor([0.5, 1.5])

    left = ints + floats
    right = floats + ints

    assert left.to_list() == [1.5, 3.5]
    assert right.to_list() == [1.5, 3.5]
    assert left._buf.format_char == "d"
    assert right._buf.format_char == "d"


def test_tensor_broadcast_promotes_int_tensor_with_float_scalar_tensor():
    import array
    from molt.gpu import to_device
    from molt.gpu.tensor import Tensor

    ints = Tensor(to_device(array.array("q", [1, 2])), dtype=int)
    scalar = Tensor([0.5], shape=(1,))

    out = ints + scalar

    assert out.to_list() == [1.5, 2.5]
    assert out._buf.format_char == "d"


def test_tensor_reshape():
    from molt.gpu.tensor import Tensor

    t = Tensor([1, 2, 3, 4, 5, 6], shape=(6,))
    t2 = t.reshape(2, 3)
    assert t2.shape == (2, 3)
    assert t2.to_list() == [[1.0, 2.0, 3.0], [4.0, 5.0, 6.0]]


def test_tensor_transpose():
    from molt.gpu.tensor import Tensor

    t = Tensor([[1, 2, 3], [4, 5, 6]])
    tt = t.T
    assert tt.shape == (3, 2)
    assert tt.to_list() == [[1.0, 4.0], [2.0, 5.0], [3.0, 6.0]]


def test_tensor_take_rows_gathers_axis0_slices():
    from molt.gpu.tensor import Tensor

    t = Tensor(
        [
            [1.0, 2.0, 3.0],
            [4.0, 5.0, 6.0],
            [7.0, 8.0, 9.0],
        ]
    )

    out = t.take_rows(Tensor([[2, 0], [1, 2]]))

    assert out.shape == (2, 2, 3)
    assert out.to_list() == [
        [[7.0, 8.0, 9.0], [1.0, 2.0, 3.0]],
        [[4.0, 5.0, 6.0], [7.0, 8.0, 9.0]],
    ]


def test_tensor_take_rows_rejects_out_of_range_indices():
    from molt.gpu.tensor import Tensor

    t = Tensor([[1.0, 2.0], [3.0, 4.0]])

    with pytest.raises(
        IndexError, match=r"Index 2 out of range for axis 0 with size 2"
    ):
        t.take_rows(Tensor([2.0]))


def test_tensor_take_rows_uses_portable_row_copy_when_intrinsic_present(monkeypatch):
    import array
    from molt.gpu import to_device
    import molt.gpu.tensor as tensor_mod
    from molt.gpu.tensor import Tensor, tensor_take_rows

    weight = Tensor(
        to_device(array.array("f", [1.0, 2.0, 3.0, 4.0, 5.0, 6.0])),
        shape=(3, 2),
    )
    calls = []

    def fake_intrinsic(x_arg, indices_arg, allow_negative_arg):
        calls.append((x_arg.shape, indices_arg.shape, allow_negative_arg))
        return Tensor(
            to_device(array.array("f", [5.0, 6.0, 1.0, 2.0])),
            shape=(2, 2),
        )

    monkeypatch.setattr(tensor_mod, "_MOLT_GPU_TENSOR_TAKE_ROWS", fake_intrinsic)

    out = tensor_take_rows(weight, [2, 0], allow_negative=False)

    assert calls == []
    assert out.to_list() == [[5.0, 6.0], [1.0, 2.0]]


def test_tensor_permute_4d_common_orders():
    from molt.gpu.tensor import Tensor

    t = Tensor(list(range(1, 17)), shape=(1, 2, 2, 4))

    shsd = t.permute(0, 2, 1, 3)
    assert shsd.shape == (1, 2, 2, 4)
    assert shsd.to_list() == [
        [
            [[1.0, 2.0, 3.0, 4.0], [9.0, 10.0, 11.0, 12.0]],
            [[5.0, 6.0, 7.0, 8.0], [13.0, 14.0, 15.0, 16.0]],
        ]
    ]

    ssdh = t.permute(0, 1, 3, 2)
    assert ssdh.shape == (1, 2, 4, 2)
    assert ssdh.to_list() == [
        [
            [[1.0, 5.0], [2.0, 6.0], [3.0, 7.0], [4.0, 8.0]],
            [[9.0, 13.0], [10.0, 14.0], [11.0, 15.0], [12.0, 16.0]],
        ]
    ]


def test_tensor_reductions():
    from molt.gpu.tensor import Tensor

    t = Tensor([1.0, 2.0, 3.0, 4.0])
    assert t.sum().item() == 10.0
    assert t.mean().item() == 2.5
    assert t.max().item() == 4.0
    assert t.min().item() == 1.0


def test_tensor_mean_keepdim_preserves_reduced_axis():
    from molt.gpu.tensor import Tensor

    t = Tensor([1.0, 2.0, 3.0, 4.0], shape=(1, 2, 2))
    m = t.mean(axis=-1, keepdim=True)

    assert m.shape == (1, 2, 1)
    assert m.to_list() == [[[1.5], [3.5]]]


def test_tensor_activations():
    from molt.gpu.tensor import Tensor

    t = Tensor([-1.0, 0.0, 1.0, 2.0])
    relu = t.relu().to_list()
    assert relu == [0.0, 0.0, 1.0, 2.0]
    sig = t.sigmoid().to_list()
    assert 0.26 < sig[0] < 0.28  # sigmoid(-1) ~ 0.2689
    assert sig[1] == 0.5  # sigmoid(0) = 0.5
    sm = t.softmax().to_list()
    assert abs(sum(sm) - 1.0) < 1e-6  # softmax sums to 1


def test_tensor_softmax_preserves_f32_output_layout():
    import array
    from molt.gpu import to_device
    from molt.gpu.tensor import Tensor

    t = Tensor(to_device(array.array("f", [1.0, 2.0, 3.0, 4.0])), shape=(2, 2))
    out = t.softmax(axis=-1)

    rows = out.to_list()
    assert out.shape == (2, 2)
    assert len(rows) == 2
    assert out._buf.format_char == "f"
    assert out._buf.itemsize == 4


def test_tensor_rms_norm_preserves_f32_output_layout():
    import array
    from molt.gpu import to_device
    from molt.gpu.tensor import Tensor

    t = Tensor(to_device(array.array("f", [3.0, 4.0, 0.0, 5.0])), shape=(2, 2))

    out = t.rms_norm(0.0)

    assert out.shape == (2, 2)
    assert [[round(v, 6) for v in row] for row in out.to_list()] == [
        [0.848528, 1.131371],
        [0.0, 1.414214],
    ]
    assert out._buf.format_char == "f"
    assert out._buf.itemsize == 4


def test_tensor_squared_relu_gate_interleaved_preserves_f32_output_layout():
    import array
    from molt.gpu import to_device
    from molt.gpu.tensor import Tensor

    t = Tensor(
        to_device(array.array("f", [1.0, 10.0, -2.0, 20.0, 3.0, 30.0, 4.0, 40.0])),
        shape=(1, 8),
    )

    out = t.squared_relu_gate_interleaved()

    assert out.shape == (1, 4)
    assert out.to_list() == [[10.0, 0.0, 270.0, 640.0]]
    assert out._buf.format_char == "f"
    assert out._buf.itemsize == 4


def test_tensor_constructors():
    from molt.gpu.tensor import zeros, ones, randn

    z = zeros(3, 4)
    assert z.shape == (3, 4)
    assert z.sum().item() == 0.0
    o = ones(2, 2)
    assert o.sum().item() == 4.0
    r = randn(10, seed=42)
    assert r.shape == (10,)


# ── DataFrame ────────────────────────────────────────────────────────────────


def test_dataframe_create():
    from molt.gpu.dataframe import DataFrame

    df = DataFrame(
        {
            "price": [10.5, 20.3, 15.7],
            "name": ["a", "b", "c"],
        }
    )
    assert df.shape == (3, 2)
    assert df.columns == ["price", "name"]


def test_dataframe_filter():
    from molt.gpu.dataframe import DataFrame

    df = DataFrame({"x": [1.0, 2.0, 3.0, 4.0, 5.0]})
    filtered = df.filter(df["x"] > 3.0)
    assert len(filtered) == 2


def test_dataframe_groupby():
    from molt.gpu.dataframe import DataFrame

    df = DataFrame(
        {
            "cat": ["A", "B", "A", "B"],
            "val": [10.0, 20.0, 30.0, 40.0],
        }
    )
    result = df.group_by("cat").agg(total=("val", "sum"))
    d = result.to_dict()
    # Order may vary
    assert set(d["cat"]) == {"A", "B"}
    totals = dict(zip(d["cat"], d["total"]))
    assert totals["A"] == 40.0
    assert totals["B"] == 60.0


def test_dataframe_sort():
    from molt.gpu.dataframe import DataFrame

    df = DataFrame({"x": [3.0, 1.0, 2.0]})
    sorted_df = df.sort("x")
    assert sorted_df["x"].to_list() == [1.0, 2.0, 3.0]


# ── Ops ──────────────────────────────────────────────────────────────────────


def test_ops_reduce():
    from molt.gpu import to_device
    from molt.gpu.ops import reduce

    buf = to_device([1.0, 2.0, 3.0, 4.0, 5.0])
    assert reduce(buf, "sum") == 15.0
    assert reduce(buf, "max") == 5.0
    assert reduce(buf, "min") == 1.0
    assert reduce(buf, "mean") == 3.0


def test_ops_map():
    from molt.gpu import to_device, from_device
    from molt.gpu.ops import map

    buf = to_device([1.0, 2.0, 3.0])
    result = map(lambda x: x * 2.0, buf)
    assert from_device(result) == [2.0, 4.0, 6.0]


def test_ops_filter():
    from molt.gpu import to_device, from_device
    from molt.gpu.ops import filter

    buf = to_device([1.0, 2.0, 3.0, 4.0, 5.0])
    result = filter(lambda x: x > 3.0, buf)
    assert from_device(result)[: result.size] == [4.0, 5.0]


def test_ops_scan():
    from molt.gpu import to_device, from_device
    from molt.gpu.ops import scan

    buf = to_device([1.0, 2.0, 3.0, 4.0])
    result = scan(buf, "sum")
    assert from_device(result) == [1.0, 3.0, 6.0, 10.0]


def test_ops_dot():
    from molt.gpu import to_device
    from molt.gpu.ops import dot

    a = to_device([1.0, 2.0, 3.0])
    b = to_device([4.0, 5.0, 6.0])
    assert dot(a, b) == 32.0


def test_ops_norm():
    from molt.gpu import to_device
    from molt.gpu.ops import norm

    buf = to_device([3.0, 4.0])
    assert norm(buf, 2) == 5.0


# ── Sub-module imports ───────────────────────────────────────────────────────


def test_submodule_nn():
    from molt.gpu.nn import Linear, ReLU, Sequential, LayerNorm, Conv2d, Embedding
    from molt.gpu.tensor import Tensor, randn

    assert all(
        obj is not None
        for obj in (ReLU, Sequential, LayerNorm, Conv2d, Embedding, Tensor)
    )
    linear = Linear(4, 2)
    x = randn(1, 4, seed=1)
    out = linear(x)
    assert out.shape == (1, 2)


def test_nn_linear_uses_tensor_linear(monkeypatch):
    from molt.gpu.nn import Linear
    from molt.gpu.tensor import Tensor

    linear = Linear(2, 3, bias=False)
    x = Tensor([[1.0, 2.0]])
    sentinel = Tensor([[7.0, 8.0, 9.0]])
    seen = {}

    def fake_linear(self, weight):
        seen["shape"] = self.shape
        seen["weight"] = weight
        return sentinel

    monkeypatch.setattr(Tensor, "linear", fake_linear)
    out = linear(x)
    assert out is sentinel
    assert seen["shape"] == (1, 2)
    assert seen["weight"] is linear.weight


def test_nn_conv2d_uses_tensor_conv2d(monkeypatch):
    from molt.gpu.nn import Conv2d
    from molt.gpu.tensor import Tensor

    conv = Conv2d(
        2,
        4,
        (3, 2),
        stride=(2, 1),
        padding=(1, 0),
        dilation=(2, 1),
        groups=2,
        bias=False,
    )
    x = Tensor.arange(16).reshape(1, 1, 4, 4).float()
    sentinel = Tensor([1.0], shape=(1, 1, 1, 1))
    seen = {}

    def fake_conv2d(
        self, weight, bias=None, groups=1, stride=1, dilation=1, padding=0, dtype=None
    ):
        seen["weight"] = weight
        seen["bias"] = bias
        seen["groups"] = groups
        seen["stride"] = stride
        seen["dilation"] = dilation
        seen["padding"] = padding
        seen["dtype"] = dtype
        return sentinel

    monkeypatch.setattr(Tensor, "conv2d", fake_conv2d)
    out = conv(x)
    assert out is sentinel
    assert seen["weight"] is conv.weight
    assert seen["bias"] is None
    assert seen["groups"] == 2
    assert seen["stride"] == conv.stride
    assert seen["dilation"] == conv.dilation
    assert seen["padding"] == conv.padding
    assert seen["dtype"] is None


def test_nn_layernorm_uses_tensor_layernorm(monkeypatch):
    from molt.gpu.nn import LayerNorm
    from molt.gpu.tensor import Tensor

    layer = LayerNorm(3)
    x = Tensor.arange(6).reshape(2, 3).float()
    sentinel = Tensor([[1.0, 2.0, 3.0], [1.0, 2.0, 3.0]])
    seen = {}

    def fake_layernorm(self, axis=-1, eps=1e-5):
        seen["axis"] = axis
        seen["eps"] = eps
        return sentinel

    monkeypatch.setattr(Tensor, "layernorm", fake_layernorm)
    out = layer(x)
    assert out.to_list() == [[1.0, 2.0, 3.0], [1.0, 2.0, 3.0]]
    assert seen["axis"] == (-1,)
    assert seen["eps"] == layer.eps


# ── conv padding / conv_transpose2d / norm-layer parity (tinygrad contract) ──


def _flat(values):
    out = []

    def _walk(node):
        if isinstance(node, list):
            for item in node:
                _walk(item)
        else:
            out.append(node)

    _walk(values)
    return out


def test_tensor_conv2d_explicit_4tuple_padding_does_not_crash():
    # Regression: tinygrad conv2d accepts a 2N-tuple explicit padding
    # (left, right, top, bottom). This previously raised
    # "ValueError: too many values to unpack (expected 2)".
    from molt.gpu.tensor import Tensor

    x = Tensor.arange(16).reshape(1, 1, 4, 4).float()
    w = Tensor.ones(1, 1, 2, 2)
    # (pl, pr, pt, pb) = (1, 1, 2, 2) -> H pads (2, 2), W pads (1, 1)
    out = x.conv2d(w, padding=(1, 1, 2, 2))
    assert out.shape == (1, 1, 7, 5)
    # asymmetric explicit padding
    out2 = x.conv2d(w, padding=(1, 0, 2, 3))
    assert out2.shape == (1, 1, 8, 4)


def test_tensor_conv2d_padding_orderings_match_explicit_pad_reference():
    # int / per-dim / 2N padding must all resolve like upstream
    # flat_to_grouped(resolve_pool_pads(...)).
    from molt.gpu.tensor import Tensor

    def ref(xN, wN, pads):
        (h0, h1), (w0, w1) = pads
        H, W = len(xN[0][0]), len(xN[0][0][0])
        KH, KW = len(wN[0][0]), len(wN[0][0][0])
        OH = H + h0 + h1 - (KH - 1) - 1 + 1
        OW = W + w0 + w1 - (KW - 1) - 1 + 1
        out = [[[[0.0] * OW for _ in range(OH)] for _ in range(1)] for _ in range(1)]
        for oh in range(OH):
            for ow in range(OW):
                acc = 0.0
                for fh in range(KH):
                    ih = oh - h0 + fh
                    if ih < 0 or ih >= H:
                        continue
                    for fw in range(KW):
                        iw = ow - w0 + fw
                        if iw < 0 or iw >= W:
                            continue
                        acc += xN[0][0][ih][iw] * wN[0][0][fh][fw]
                out[0][0][oh][ow] = acc
        return out

    xN = [[[[float(i * 4 + j) for j in range(4)] for i in range(4)]]]
    wN = [[[[1.0, 2.0], [3.0, 4.0]]]]
    x = Tensor(xN)
    w = Tensor(wN)

    # per-dim (pad_H, pad_W) = (1, 2) -> H (1,1), W (2,2)
    assert _flat(x.conv2d(w, padding=(1, 2)).tolist()) == pytest.approx(
        _flat(ref(xN, wN, ((1, 1), (2, 2))))
    )
    # 2N explicit (pl, pr, pt, pb) = (2, 0, 1, 3) -> H (1,3), W (2,0)
    assert _flat(x.conv2d(w, padding=(2, 0, 1, 3)).tolist()) == pytest.approx(
        _flat(ref(xN, wN, ((1, 3), (2, 0))))
    )
    # scalar 1 -> H (1,1), W (1,1)
    assert _flat(x.conv2d(w, padding=1).tolist()) == pytest.approx(
        _flat(ref(xN, wN, ((1, 1), (1, 1))))
    )


def test_tensor_conv_transpose2d_matches_canonical_tinygrad_sample():
    # Canonical example from the tinygrad ConvTranspose2d docstring.
    from molt.gpu.tensor import Tensor

    x = Tensor.arange(9).reshape(1, 1, 3, 3).float()
    w = Tensor.ones(1, 1, 2, 2)
    assert x.conv_transpose2d(w).tolist() == [
        [
            [
                [0.0, 1.0, 3.0, 2.0],
                [3.0, 8.0, 12.0, 7.0],
                [9.0, 20.0, 24.0, 13.0],
                [6.0, 13.0, 15.0, 8.0],
            ]
        ]
    ]


def test_tensor_conv_transpose2d_stride_padding_output_padding():
    from molt.gpu.tensor import Tensor

    x = Tensor.arange(9).reshape(1, 1, 3, 3).float()
    w = Tensor.ones(1, 1, 2, 2)
    # out = (in-1)*stride - (pB+pA) + dilation*(k-1) + output_padding + 1
    # stride=2, output_padding=1: (3-1)*2 - 0 + 1*(2-1) + 1 + 1 = 7
    out = x.conv_transpose2d(w, stride=2, output_padding=1)
    assert out.shape == (1, 1, 7, 7)
    # stride=2, padding=1: (3-1)*2 - 2 + 1 + 0 + 1 = 4
    out2 = x.conv_transpose2d(w, stride=2, padding=1)
    assert out2.shape == (1, 1, 4, 4)


def test_nn_conv2d_supports_groups_and_dilation_and_same_padding():
    # Regression: tinygrad Conv2d (both surfaces) must accept groups != 1,
    # dilation != 1, and padding='same' (non-strided).
    from molt.gpu.nn import Conv2d
    from molt.gpu.tensor import Tensor

    x = Tensor.arange(2 * 5 * 5).reshape(1, 2, 5, 5).float()
    conv = Conv2d(2, 4, 3, padding="same", dilation=2, groups=2)
    assert conv(x).shape == (1, 4, 5, 5)
    assert conv.weight.shape == (4, 1, 3, 3)


def test_nn_conv_transpose2d_layer_forwards_and_inits_weight_shape():
    from molt.gpu.nn import ConvTranspose2d
    from molt.gpu.tensor import Tensor

    layer = ConvTranspose2d(2, 6, (3, 2), stride=2, groups=2, output_padding=1)
    # weight layout (in_channels, out_channels // groups, kH, kW)
    assert layer.weight.shape == (2, 3, 3, 2)

    seen = {}

    def fake_ct(
        self,
        weight,
        bias=None,
        groups=1,
        stride=1,
        dilation=1,
        padding=0,
        output_padding=0,
    ):
        seen.update(
            weight=weight,
            bias=bias,
            groups=groups,
            stride=stride,
            dilation=dilation,
            padding=padding,
            output_padding=output_padding,
        )
        return self

    import molt.gpu.tensor as tensor_mod

    orig = tensor_mod.Tensor.conv_transpose2d
    tensor_mod.Tensor.conv_transpose2d = fake_ct
    try:
        x = Tensor.arange(2 * 4 * 4).reshape(1, 2, 4, 4).float()
        layer(x)
    finally:
        tensor_mod.Tensor.conv_transpose2d = orig
    assert seen["weight"] is layer.weight
    assert seen["groups"] == 2
    assert seen["output_padding"] == 1


def test_nn_groupnorm_matches_reference_math():
    import math

    from molt.gpu.nn import GroupNorm
    from molt.gpu.tensor import Tensor

    xN = [
        [[[float((c * 6 + h * 3 + w))] for w in range(3)] for h in range(2)]
        for c in range(4)
    ]
    xN = [xN]  # (1, 4, 2, 3)
    gamma = [1.0, 1.5, -1.0, 0.5]
    beta = [0.0, 1.0, 2.0, -2.0]
    gn = GroupNorm(2, 4, eps=1e-5)
    gn.weight = Tensor(gamma)
    gn.bias = Tensor(beta)
    got = _flat(gn(Tensor(xN)).tolist())

    # reference: normalize each (group of 2 channels) jointly over spatial
    cpg = 2
    ref = []
    flat_x = xN[0]
    for g in range(2):
        vals = []
        for c in range(g * cpg, (g + 1) * cpg):
            for h in range(2):
                for w in range(3):
                    vals.append(flat_x[c][h][w][0])
        m = sum(vals) / len(vals)
        v = sum((t - m) ** 2 for t in vals) / len(vals)
        inv = 1.0 / math.sqrt(v + 1e-5)
        for c in range(g * cpg, (g + 1) * cpg):
            for h in range(2):
                for w in range(3):
                    ref.append((flat_x[c][h][w][0] - m) * inv * gamma[c] + beta[c])
    assert got == pytest.approx(ref, abs=1e-5)


def test_nn_groupnorm_affine_false_is_pure_normalization():
    from molt.gpu.nn import GroupNorm
    from molt.gpu.tensor import Tensor

    x = Tensor.arange(16).reshape(1, 4, 2, 2).float()
    norm = GroupNorm(2, 4, affine=False)
    expected = x.reshape(1, 2, -1).layernorm(eps=norm.eps).reshape(*x.shape)
    assert _flat(norm(x).tolist()) == pytest.approx(_flat(expected.tolist()))


def test_nn_instancenorm_equals_groupnorm_per_channel():
    from molt.gpu.nn import GroupNorm, InstanceNorm
    from molt.gpu.tensor import Tensor

    x = Tensor.arange(2 * 3 * 2 * 2).reshape(2, 3, 2, 2).float()
    inn = InstanceNorm(3, affine=False)
    gn = GroupNorm(3, 3, affine=False)  # num_groups == num_channels
    assert _flat(inn(x).tolist()) == pytest.approx(_flat(gn(x).tolist()))


def test_nn_batchnorm2d_inference_uses_running_stats():
    import math

    from molt.gpu.nn import BatchNorm2d
    from molt.gpu.tensor import Tensor

    x = Tensor.arange(2 * 2 * 2).reshape(1, 2, 2, 2).float()
    bn = BatchNorm2d(2, eps=1e-5)
    bn.load_weights(
        weight=Tensor([2.0, 0.5]),
        bias=Tensor([1.0, -1.0]),
        running_mean=Tensor([1.0, 3.0]),
        running_var=Tensor([4.0, 1.0]),
    )
    got = _flat(bn(x).tolist())
    gamma = [2.0, 0.5]
    beta = [1.0, -1.0]
    rm = [1.0, 3.0]
    rv = [4.0, 1.0]
    ref = []
    for c in range(2):
        inv = 1.0 / math.sqrt(rv[c] + 1e-5)
        for h in range(2):
            for w in range(2):
                val = x.tolist()[0][c][h][w]
                ref.append((val - rm[c]) * inv * gamma[c] + beta[c])
    assert got == pytest.approx(ref, abs=1e-5)
    assert BatchNorm2d is __import__("molt.gpu.nn", fromlist=["BatchNorm"]).BatchNorm


def test_nn_layernorm2d_normalizes_channel_dim():
    from molt.gpu.nn import LayerNorm, LayerNorm2d
    from molt.gpu.tensor import Tensor

    x = Tensor.arange(1 * 3 * 2 * 2).reshape(1, 3, 2, 2).float()
    ln2d = LayerNorm2d(3)
    base = LayerNorm(3)
    expected = base(x.permute(0, 2, 3, 1)).permute(0, 3, 1, 2)
    assert _flat(ln2d(x).tolist()) == pytest.approx(_flat(expected.tolist()))


def test_transformer_multihead_attention_uses_tensor_sdpa(monkeypatch):
    import molt.gpu.transformer as transformer_mod
    from molt.gpu.tensor import Tensor

    attn = transformer_mod.MultiHeadAttention(embed_dim=4, num_heads=2, causal=True)
    attn.q_proj = lambda x: x
    attn.k_proj = lambda x: x
    attn.v_proj = lambda x: x
    attn.out_proj = lambda x: x

    seen = {}

    def fake_sdpa(q, k, v, mask, scale):
        seen["q_shape"] = q.shape
        seen["k_shape"] = k.shape
        seen["v_shape"] = v.shape
        seen["mask"] = mask
        seen["scale"] = scale
        return q

    monkeypatch.setattr(
        transformer_mod, "tensor_scaled_dot_product_attention", fake_sdpa
    )

    x = Tensor([[1.0, 2.0, 3.0, 4.0], [5.0, 6.0, 7.0, 8.0]])
    out = attn(x)

    assert out.shape == (2, 4)
    assert seen["q_shape"] == (1, 2, 2, 2)
    assert seen["k_shape"] == (1, 2, 2, 2)
    assert seen["v_shape"] == (1, 2, 2, 2)
    assert seen["scale"] == attn.scale
    assert seen["mask"].shape == (1, 1, 2, 2)
    assert seen["mask"].to_list() == [[[[0.0, float("-inf")], [0.0, 0.0]]]]


def test_tensor_cat_nonzero_dim_routes_through_tensor_ops(monkeypatch):
    import molt.gpu.tensor as tensor_mod
    from molt.gpu.tensor import Tensor

    x = Tensor([[1.0, 2.0], [3.0, 4.0]])
    y = Tensor([[5.0], [6.0]])
    x.to_list = lambda: (_ for _ in ()).throw(
        AssertionError("cat(dim!=0) should not materialize lhs via to_list")
    )
    y.to_list = lambda: (_ for _ in ()).throw(
        AssertionError("cat(dim!=0) should not materialize rhs via to_list")
    )

    x_perm = Tensor([[1.0, 3.0], [2.0, 4.0]])
    y_perm = Tensor([[5.0, 6.0]])
    concat_perm = Tensor([[1.0, 3.0], [2.0, 4.0], [5.0, 6.0]])
    final = Tensor([[1.0, 2.0, 5.0], [3.0, 4.0, 6.0]])
    seen = []

    def fake_permute(tensor, dims):
        seen.append(("permute", tensor.shape, tuple(dims)))
        if tensor is x:
            assert tuple(dims) == (1, 0)
            return x_perm
        if tensor is y:
            assert tuple(dims) == (1, 0)
            return y_perm
        if tensor is concat_perm:
            assert tuple(dims) == (1, 0)
            return final
        raise AssertionError(f"unexpected tensor passed to permute: {tensor.shape}")

    def fake_concat(tensors):
        seen.append(("concat", tuple(tensor.shape for tensor in tensors)))
        assert tensors == (x_perm, y_perm)
        return concat_perm

    monkeypatch.setattr(tensor_mod, "tensor_permute_dims", fake_permute)
    monkeypatch.setattr(tensor_mod, "tensor_concat_first_dim", fake_concat)

    out = x.cat(y, dim=1)

    assert out.to_list() == [[1.0, 2.0, 5.0], [3.0, 4.0, 6.0]]
    assert seen == [
        ("permute", (2, 2), (1, 0)),
        ("permute", (2, 1), (1, 0)),
        ("concat", ((2, 2), (1, 2))),
        ("permute", (3, 2), (1, 0)),
    ]


def test_tensor_stack_nonzero_dim_routes_through_tensor_ops(monkeypatch):
    import molt.gpu.tensor as tensor_mod
    from molt.gpu.tensor import Tensor

    left = Tensor([[1.0, 2.0], [3.0, 4.0]])
    right = Tensor([[5.0, 6.0], [7.0, 8.0]])
    third = Tensor([[9.0, 10.0], [11.0, 12.0]])
    left_u = Tensor([[[1.0], [2.0]], [[3.0], [4.0]]])
    right_u = Tensor([[[5.0], [6.0]], [[7.0], [8.0]]])
    third_u = Tensor([[[9.0], [10.0]], [[11.0], [12.0]]])
    left_p = Tensor([[[1.0, 3.0], [2.0, 4.0]]])
    right_p = Tensor([[[5.0, 7.0], [6.0, 8.0]]])
    third_p = Tensor([[[9.0, 11.0], [10.0, 12.0]]])
    concat_p = Tensor(
        [
            [[1.0, 3.0], [2.0, 4.0]],
            [[5.0, 7.0], [6.0, 8.0]],
            [[9.0, 11.0], [10.0, 12.0]],
        ]
    )
    final = Tensor(
        [
            [[1.0, 5.0, 9.0], [2.0, 6.0, 10.0]],
            [[3.0, 7.0, 11.0], [4.0, 8.0, 12.0]],
        ]
    )
    seen = []

    def fake_unsqueeze(self, dim):
        seen.append(("unsqueeze", self.shape, dim))
        if self is left:
            assert dim == 2
            return left_u
        if self is right:
            assert dim == 2
            return right_u
        if self is third:
            assert dim == 2
            return third_u
        raise AssertionError(f"unexpected tensor passed to unsqueeze: {self.shape}")

    def fake_permute(tensor, dims):
        seen.append(("permute", tensor.shape, tuple(dims)))
        if tensor is left_u:
            assert tuple(dims) == (2, 0, 1)
            return left_p
        if tensor is right_u:
            assert tuple(dims) == (2, 0, 1)
            return right_p
        if tensor is third_u:
            assert tuple(dims) == (2, 0, 1)
            return third_p
        if tensor is concat_p:
            assert tuple(dims) == (1, 2, 0)
            return final
        raise AssertionError(f"unexpected tensor passed to permute: {tensor.shape}")

    def fake_concat(tensors):
        seen.append(("concat", tuple(tensor.shape for tensor in tensors)))
        assert tensors == (left_p, right_p, third_p)
        return concat_p

    monkeypatch.setattr(Tensor, "unsqueeze", fake_unsqueeze)
    monkeypatch.setattr(tensor_mod, "tensor_permute_dims", fake_permute)
    monkeypatch.setattr(tensor_mod, "tensor_concat_first_dim", fake_concat)

    out = Tensor.stack(left, right, third, dim=-1)

    assert out.to_list() == [
        [[1.0, 5.0, 9.0], [2.0, 6.0, 10.0]],
        [[3.0, 7.0, 11.0], [4.0, 8.0, 12.0]],
    ]
    assert seen == [
        ("unsqueeze", (2, 2), 2),
        ("unsqueeze", (2, 2), 2),
        ("unsqueeze", (2, 2), 2),
        ("permute", (2, 2, 1), (2, 0, 1)),
        ("permute", (2, 2, 1), (2, 0, 1)),
        ("permute", (2, 2, 1), (2, 0, 1)),
        ("concat", ((1, 2, 2), (1, 2, 2), (1, 2, 2))),
        ("permute", (3, 2, 2), (1, 2, 0)),
    ]


def test_embedding_lookup_avoids_full_weight_materialization(monkeypatch):
    from molt.gpu.nn import Embedding
    from molt.gpu.tensor import Tensor

    emb = Embedding(3, 2)
    emb.load_weights(Tensor([[1.0, 2.0], [3.0, 4.0], [5.0, 6.0]]))
    monkeypatch.setattr(
        emb.weight,
        "_data_list",
        lambda: (_ for _ in ()).throw(
            AssertionError("embedding lookup should not flatten full weight")
        ),
    )

    out = emb(Tensor([2, 0]))

    assert out.shape == (2, 2)
    assert out.to_list() == [[5.0, 6.0], [1.0, 2.0]]


def test_submodule_transformer():
    from molt.gpu.transformer import TransformerBlock

    assert TransformerBlock is not None


def test_submodule_quantize():
    from molt.gpu.quantize import QuantizedTensor, QuantizedLinear

    assert QuantizedTensor is not None
    assert QuantizedLinear is not None


def test_submodule_gguf():
    from molt.gpu.gguf import load_gguf, GGUFModel

    assert callable(load_gguf)
    assert GGUFModel is not None


def test_submodule_hub():
    from molt.gpu.hub import download_model, list_files

    assert callable(download_model)
    assert callable(list_files)


def test_submodule_interop():
    from molt.gpu.interop import load_safetensors

    assert callable(load_safetensors)


def test_load_safetensors_materializes_tensors_on_demand(tmp_path, monkeypatch):
    import molt.gpu.interop as interop
    from molt.gpu import from_device

    safetensors_path = tmp_path / "weights.safetensors"
    _write_safetensors_fixture(safetensors_path)

    materialized: list[tuple[list[float], tuple[int, ...]]] = []

    class FakeTensor:
        def __init__(self, data, shape=None, dtype=float):
            if hasattr(data, "element_type") and hasattr(data, "size"):
                values = from_device(data)
            else:
                values = list(data)
            materialized.append((values, tuple(shape or ())))
            self.shape = tuple(shape or ())
            self.dtype = dtype

    monkeypatch.setattr(interop, "Tensor", FakeTensor)

    weights = interop.load_safetensors(str(safetensors_path))

    assert len(weights) == 2
    assert materialized == []

    first = weights["t0"]
    assert isinstance(first, FakeTensor)
    assert materialized == [([1.0, 2.0], (2,))]
    assert weights["t0"] is first

    second = weights.get("t1")
    assert isinstance(second, FakeTensor)
    assert materialized == [
        ([1.0, 2.0], (2,)),
        ([3.0, 4.0, 5.0, 6.0], (2, 2)),
    ]
    assert weights.get("missing", "fallback") == "fallback"


def test_load_safetensors_bytes_materializes_tensors_on_demand(tmp_path, monkeypatch):
    import molt.gpu.interop as interop
    from molt.gpu import from_device

    safetensors_path = tmp_path / "weights_bytes.safetensors"
    _write_safetensors_fixture(safetensors_path)
    payload = safetensors_path.read_bytes()

    materialized: list[tuple[list[float], tuple[int, ...]]] = []

    class FakeTensor:
        def __init__(self, data, shape=None, dtype=float):
            if hasattr(data, "element_type") and hasattr(data, "size"):
                values = from_device(data)
            else:
                values = list(data)
            materialized.append((values, tuple(shape or ())))
            self.shape = tuple(shape or ())
            self.dtype = dtype

    monkeypatch.setattr(interop, "Tensor", FakeTensor)

    weights = interop.load_safetensors_bytes(payload)

    assert len(weights) == 2
    assert materialized == []

    first = weights["t0"]
    assert isinstance(first, FakeTensor)
    assert materialized == [([1.0, 2.0], (2,))]
    assert weights["t0"] is first


def test_load_safetensors_f32_entries_stay_f32_buffer_backed(tmp_path):
    from molt.gpu.interop import load_safetensors
    from molt.gpu import from_device

    safetensors_path = tmp_path / "weights_f32.safetensors"
    _write_safetensors_fixture(safetensors_path)

    weights = load_safetensors(str(safetensors_path))
    tensor = weights["t0"]

    assert tensor._buf.format_char == "f"
    assert tensor._buf.itemsize == 4
    assert from_device(tensor._buf) == [1.0, 2.0]


def test_load_safetensors_f16_fallback_special_values(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    import molt.gpu.interop as interop

    monkeypatch.setattr(interop, "_MOLT_GPU_INTEROP_DECODE_F16_BYTES_TO_F32", None)
    bits = (0x3C00, 0x0001, 0x8000, 0x7C00, 0xFC00, 0x7E00, 0xFC01)
    raw = struct.pack("<7H", *bits)
    header = json.dumps(
        {"weights": {"dtype": "F16", "shape": [7], "data_offsets": [0, len(raw)]}}
    ).encode()
    path = tmp_path / "half.safetensors"
    path.write_bytes(struct.pack("<Q", len(header)) + header + raw)

    values = interop.load_safetensors(str(path))["weights"].to_list()
    assert values[:5] == [1.0, 2**-24, -0.0, math.inf, -math.inf]
    assert math.copysign(1.0, values[2]) == -1.0
    assert all(math.isnan(value) for value in values[5:])


def test_load_safetensors_f16_fallback_rejects_incomplete_element(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    import molt.gpu.interop as interop

    monkeypatch.setattr(interop, "_MOLT_GPU_INTEROP_DECODE_F16_BYTES_TO_F32", None)
    header = b'{"weights":{"dtype":"F16","shape":[1],"data_offsets":[0,3]}}'
    raw = b"\x00\x3c\x00"
    weights = interop.load_safetensors_bytes(
        struct.pack("<Q", len(header)) + header + raw
    )

    with pytest.raises(struct.error, match="at offset 2"):
        weights["weights"]


def test_load_safetensors_f16_entries_use_intrinsic_when_available(
    tmp_path, monkeypatch
):
    import molt.gpu.interop as interop
    from molt.gpu import from_device

    safetensors_path = tmp_path / "weights_f16.safetensors"
    _write_f16_safetensors_fixture(safetensors_path)

    monkeypatch.setattr(
        interop,
        "_MOLT_GPU_INTEROP_DECODE_F16_BYTES_TO_F32",
        lambda raw: struct.pack("<2f", 1.0, -3.5),
    )

    weights = interop.load_safetensors_bytes(safetensors_path.read_bytes())
    tensor = weights["t0"]

    assert tensor._buf.format_char == "f"
    assert tensor._buf.itemsize == 4
    assert from_device(tensor._buf) == [1.0, -3.5]


def test_tensor_concat_first_dim_preserves_f32_layout():
    from molt.gpu import Buffer, from_device
    from molt.gpu.tensor import Tensor, tensor_concat_first_dim

    a = Tensor(
        Buffer(struct.pack("<2f", 1.0, 2.0), float, 2, format_char="f"),
        shape=(1, 2),
        dtype=float,
    )
    b = Tensor(
        Buffer(struct.pack("<4f", 3.0, 4.0, 5.0, 6.0), float, 4, format_char="f"),
        shape=(2, 2),
        dtype=float,
    )

    out = tensor_concat_first_dim((a, b))

    assert out.shape == (3, 2)
    assert out._buf.format_char == "f"
    assert out._buf.itemsize == 4
    assert from_device(out._buf) == [1.0, 2.0, 3.0, 4.0, 5.0, 6.0]


def test_tensor_scatter_rows_preserves_f32_layout():
    from molt.gpu import Buffer, from_device
    from molt.gpu.tensor import Tensor, tensor_scatter_rows

    base = Tensor(
        Buffer(
            struct.pack("<6f", 0.0, 0.0, 0.0, 0.0, 0.0, 0.0), float, 6, format_char="f"
        ),
        shape=(3, 2),
        dtype=float,
    )
    updates = Tensor(
        Buffer(struct.pack("<4f", 7.0, 8.0, 9.0, 10.0), float, 4, format_char="f"),
        shape=(2, 2),
        dtype=float,
    )

    out = tensor_scatter_rows(base, [0, 2], updates)

    assert out.shape == (3, 2)
    assert out._buf.format_char == "f"
    assert out._buf.itemsize == 4
    assert from_device(out._buf) == [7.0, 8.0, 0.0, 0.0, 9.0, 10.0]


def test_tensor_scatter_rows_rejects_out_of_range_indices_with_integer_message():
    from molt.gpu.tensor import Tensor, tensor_scatter_rows

    base = Tensor([[0.0, 0.0], [1.0, 1.0]])
    updates = Tensor([[7.0, 8.0]])

    with pytest.raises(
        IndexError, match=r"Index 2 out of range for axis 0 with size 2"
    ):
        tensor_scatter_rows(base, Tensor([2.0]), updates)


def test_tensor_gather_and_scatter_methods_cover_falcon_axis0_patterns():
    from molt.gpu.tensor import Tensor

    table = Tensor([[10.0, 11.0], [20.0, 21.0], [30.0, 31.0]])
    gathered = table.gather(0, Tensor([2, 0]))
    assert gathered.shape == (2, 2)
    assert gathered.to_list() == [[30.0, 31.0], [10.0, 11.0]]

    base = Tensor([[0.0, 0.0], [1.0, 1.0], [2.0, 2.0]])
    updates = Tensor([[7.0, 7.0], [8.0, 8.0]])
    scattered = base.scatter(0, Tensor([0, 2]), updates)
    assert scattered.shape == (3, 2)
    assert scattered.to_list() == [[7.0, 7.0], [1.0, 1.0], [8.0, 8.0]]


def test_tensor_dot_and_tolist_aliases_match_tinygrad_surface():
    from molt.gpu.tensor import Tensor

    out = Tensor([[1.0, 2.0], [3.0, 4.0]]).dot(Tensor([[5.0, 6.0], [7.0, 8.0]]))

    assert out.tolist() == [[19.0, 22.0], [43.0, 50.0]]


def test_submodule_numpy_io():
    from molt.gpu.numpy_io import load_numpy, load_npz

    assert callable(load_numpy)
    assert callable(load_npz)


def test_submodule_fusion():
    from molt.gpu.fusion import FusedPipeline, fused_map_reduce

    assert FusedPipeline is not None
    assert callable(fused_map_reduce)


def test_submodule_distributed():
    from molt.gpu.distributed import Cluster, Worker

    assert Cluster is not None
    assert Worker is not None


def test_submodule_generate():
    from molt.gpu.generate import greedy_decode, top_k_sample

    assert callable(greedy_decode)
    assert callable(top_k_sample)


def test_submodule_dflash():
    from molt.gpu.dflash import (
        DFlashAdapterSpec,
        DFlashConditioning,
        build_dflash_runtime,
        require_dflash_conditioning,
    )

    assert all(
        obj is not None
        for obj in (
            DFlashAdapterSpec,
            DFlashConditioning,
        )
    )
    assert callable(build_dflash_runtime)
    assert callable(require_dflash_conditioning)


def test_submodule_speculative():
    from molt.gpu.speculative import (
        SpeculativeConditioning,
        SpeculativeDraftRequest,
        SpeculativeDraftResult,
        SpeculativeVerifyRequest,
        SpeculativeVerifyResult,
        speculative_decode_greedy,
        speculative_decode_greedy_conditioned,
    )

    assert all(
        obj is not None
        for obj in (
            SpeculativeConditioning,
            SpeculativeDraftRequest,
            SpeculativeDraftResult,
            SpeculativeVerifyRequest,
            SpeculativeVerifyResult,
        )
    )
    assert callable(speculative_decode_greedy)
    assert callable(speculative_decode_greedy_conditioned)


def test_submodule_kv_cache():
    from molt.gpu.kv_cache import DenseKVCache, TurboQuantAttentionKVCache

    assert DenseKVCache is not None
    assert TurboQuantAttentionKVCache is not None


def test_submodule_turboquant():
    from molt.gpu.turboquant import (
        TurboQuantCodec,
        TurboQuantConfig,
        TurboQuantKVCache,
        TurboQuantMSEVector,
        TurboQuantProdVector,
    )

    assert all(
        obj is not None
        for obj in (
            TurboQuantCodec,
            TurboQuantConfig,
            TurboQuantKVCache,
            TurboQuantMSEVector,
            TurboQuantProdVector,
        )
    )


if __name__ == "__main__":
    # Run all tests manually
    import traceback

    passed = 0
    failed = 0
    for name, func in sorted(globals().items()):
        if name.startswith("test_") and callable(func):
            try:
                func()
                print(f"  PASS  {name}")
                passed += 1
            except Exception as e:
                print(f"  FAIL  {name}: {e}")
                traceback.print_exc()
                failed += 1
    print(f"\n{passed} passed, {failed} failed")
    sys.exit(1 if failed else 0)


def test_kernel_reference_context_is_lazy_and_isolated(monkeypatch):
    import molt.gpu as gpu
    from concurrent.futures import ThreadPoolExecutor
    from threading import Barrier

    monkeypatch.setattr(gpu, "_runtime_active", lambda: False)
    monkeypatch.delattr(gpu, "_MOLT_GPU_REFERENCE_CONTEXT", raising=False)
    assert gpu.thread_id() == 0
    assert not hasattr(gpu, "_MOLT_GPU_REFERENCE_CONTEXT")
    rendezvous = Barrier(2)

    @gpu.kernel
    def capture(expected, result):
        rendezvous.wait(timeout=10)
        result.append((gpu.thread_id(), gpu.block_dim(), gpu.grid_dim()))
        rendezvous.wait(timeout=10)
        assert gpu.grid_dim() == expected

    def run(grid):
        result = []

        # First callback overlaps; later callbacks need no rendezvous.
        @gpu.kernel
        def outer():
            if gpu.thread_id() == 0:
                capture._func(grid, result)

        outer[grid, 1]()
        assert gpu.thread_id() == 0
        return result

    with ThreadPoolExecutor(max_workers=2) as pool:
        first, second = pool.submit(run, 1), pool.submit(run, 2)
        assert first.result() == [(0, 1, 1)]
        assert second.result() == [(0, 1, 2)]


def _load_gpu_with_runtime(monkeypatch, *, active, symbols, loads):
    # Execute the actual module against the existing intrinsic import boundary,
    # fresh and under its own name (CPython's import_fresh_module pattern), then
    # restore the host binding so unrelated GPU tests keep their CPython API and
    # the process never holds a second module identity (HF-223).
    import importlib
    import types
    import molt
    import molt.gpu as gpu

    def require(name):
        loads.append(name)
        if name not in symbols:
            raise RuntimeError("intrinsic unavailable: " + name)
        return symbols[name]

    provider = types.ModuleType("_intrinsics")
    provider.runtime_active = lambda: active
    provider.require_intrinsic = require
    with monkeypatch.context() as local:
        local.setitem(sys.modules, "_intrinsics", provider)
        # Record the host bindings; the context restores them on exit.
        local.setitem(sys.modules, "molt.gpu", gpu)
        local.setattr(molt, "gpu", gpu)
        del sys.modules["molt.gpu"]
        module = importlib.import_module("molt.gpu")
    assert module is not gpu and sys.modules["molt.gpu"] is gpu
    return module


def test_gpu_import_publishes_native_queries_and_keeps_launch_lazy(monkeypatch):
    names = ("thread_id", "block_id", "block_dim", "grid_dim", "barrier")
    calls = []
    symbols = {"molt_gpu_" + name: (lambda: 19) for name in names}
    symbols["molt_gpu_kernel_launch_python"] = lambda *args: calls.append(args)
    loads = []
    gpu = _load_gpu_with_runtime(monkeypatch, active=True, symbols=symbols, loads=loads)
    assert loads == ["molt_gpu_" + name for name in names]
    assert not hasattr(gpu, "_reference_launch")
    assert not hasattr(gpu, "_reference_geometry")
    assert not hasattr(gpu, "_MOLT_GPU_REFERENCE_CONTEXT")
    for name in names:
        assert getattr(gpu, name) is symbols["molt_gpu_" + name]
        assert getattr(gpu, name)() == 19
    assert len(loads) == 5

    @gpu.kernel
    def body():
        raise AssertionError("active Molt must never enter a host reference body")

    body[1, 2]()
    body[2, 1]()
    assert loads == ["molt_gpu_" + name for name in names] + [
        "molt_gpu_kernel_launch_python"
    ]
    assert calls == [(body._func, 1, 2, ()), (body._func, 2, 1, ())]


@pytest.mark.parametrize(
    "missing",
    [
        "molt_gpu_kernel_launch_python",
        "molt_gpu_thread_id",
        "molt_gpu_block_id",
        "molt_gpu_block_dim",
        "molt_gpu_grid_dim",
        "molt_gpu_barrier",
    ],
)
def test_kernel_missing_native_intrinsic_does_not_enter_reference(monkeypatch, missing):
    calls = []
    symbols = {
        "molt_gpu_" + name: (lambda: 0)
        for name in ("thread_id", "block_id", "block_dim", "grid_dim", "barrier")
    }
    symbols["molt_gpu_kernel_launch_python"] = lambda *args: calls.append(args)
    del symbols[missing]
    with pytest.raises(RuntimeError, match="intrinsic unavailable: " + missing):
        gpu = _load_gpu_with_runtime(
            monkeypatch, active=True, symbols=symbols, loads=[]
        )

        @gpu.kernel
        def body():
            calls.append("reference")

        body[1, 1]()
    assert calls == []


def test_inactive_gpu_import_does_not_materialize_native_or_reference_context(
    monkeypatch,
):
    loads = []
    gpu = _load_gpu_with_runtime(monkeypatch, active=False, symbols={}, loads=loads)
    assert loads == []
    assert not hasattr(gpu, "_MOLT_GPU_REFERENCE_CONTEXT")
    assert (gpu.thread_id(), gpu.block_id(), gpu.block_dim(), gpu.grid_dim()) == (
        0,
        0,
        1,
        1,
    )
    seen = []

    @gpu.kernel
    def body():
        seen.append(gpu.thread_id())

    body[1, 2]()
    assert seen == [0, 1]
    assert loads == []


def test_kernel_launch_semantics_reference(capsys, monkeypatch):
    import molt.gpu as gpu
    import runpy

    monkeypatch.setattr(gpu, "_runtime_active", lambda: False)
    runpy.run_path(str(Path(__file__).parent / "fixtures" / "gpu_launch_semantics.py"))
    assert capsys.readouterr().out == "[11.0, 22.0, 33.0, 44.0]\nlaunch semantics ok\n"
