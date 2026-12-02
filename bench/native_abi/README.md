# Native ABI benchmarks

Run from the Molt checkout using its managed development environment. Choose a
fresh output directory for each run.

```sh
uv run --no-project python tools/venv_exec.py python tools/perf_scoreboard.py instructions native-abi c-api --out /private/tmp/molt-c-api
uv run --no-project python tools/venv_exec.py python tools/perf_scoreboard.py instructions native-abi c-callback --out /private/tmp/molt-c-callback
uv run --no-project python tools/venv_exec.py python tools/perf_scoreboard.py instructions native-abi c-embedding --out /private/tmp/molt-c-embedding
uv run --no-project python tools/venv_exec.py python tools/perf_scoreboard.py instructions native-abi ctypes-call --out /private/tmp/molt-ctypes
```

The runner supports 64-bit macOS and Linux and requires Clang, the managed
CPython 3.12.16 oracle with headers, Molt's native C-extension toolchain and an
instruction counter admitted by the common instruction runner. On Linux a
Callgrind count uses its labelled instruction model. Use `--backend llvm` to
select the native LLVM cell.

The extension workloads compile the same extension source against the two runtimes'
respective headers. The CPython reference loads the freshly built native
extension in an isolated process and checks its exact file path. Molt builds a
native CPython-ABI archive through `molt extension build` and links it into a
release executable through the ordinary benchmark build entry point. The C
reference links a Clang `-O2` loop to a real shared library.

The C API cell calls a `METH_O` extension function that converts a Python
integer, runs a native kernel and constructs its result. The callback cell
invokes a compiled Python function through the extension's
`PyObject_CallOneArg` boundary. Its signed input traverses C as a Python object.
The controls reject out-of-range C API input and require the exact callback
exception to survive the C round trip. These cells measure source-built native
extension boundaries.

The embedding cell links the compiler-emitted bootstrap object and the admitted
runtime archive in one C host executable. It checks C API version, initialization,
GIL admission, signed 64-bit conversion, retain/release, wrong-type error
reporting and shutdown. Its comparison is an equivalent signed scalar loop
calling a plain C function. That reference has no runtime or ownership work.
The archive needs the generated bootstrap object to link into a C host. This
cell exercises the maintained source-build path for native embedding.

The outbound FFI cell passes the absolute path of its fixture-owned shared
library to public `ctypes.CDLL`. Isolated CPython sets the argument and return
types, calls the same exported scalar kernel as the C reference, and rejects
a deliberately missing symbol. The native Cranelift release executable built
with inline `ffi.unsafe` and exited at `ctypes.CDLL` because the attribute was
absent. The record marks this Molt cell unqualified (HF-621) and retains its
guarded diagnostic and executable digest. C and CPython samples remain
available. Pinned Imre refused the fixture at its `ctypes` import.

Extension cells count isolated CPython, Molt and C. Every sample must match an
independent arithmetic oracle. Embedding samples use an independent signed arithmetic
oracle and verify the C API's error and lifecycle controls. The reported per-call slope subtracts the N=0 instruction count for the
same executable, then divides by the number of loop iterations. It retains
loop and dispatch work. The output keeps per-sample measurements, counter
reports, controls, source and artifact digests, compiler build observation and
the C and CPython reference artifacts.
