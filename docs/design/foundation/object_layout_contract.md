# Object layout contract

The compiler, runtime, image and source-built extensions admit one typed Python 3.15 target fact and bind to the same target and concurrency ABI. A packed fixed-width discriminant and indexed field offsets give constant-time decode and field access. Dense per-generation vectors give amortized O(1) enrollment and removal. Trial deletion walks vertices and edges in O(V + E), with O(V log V) sorting to preserve deterministic finalizer order. The boxed codec, refcount strategy, collector and aux placement remain replaceable behind the generated ABI identity.

## Current layout and admission

| Target | Physical header and alignment | Auxiliary word | Boxed payload pointer |
| --- | --- | --- | --- |
| Native 64-bit | 16 B, align 8 B | optional 64-bit class or state word | tag 4 in bits 48–50, 48-bit address |
| wasm32 | 16 B, align 8 B | optional 64-bit class or state word | same tag and 48-bit field, address must fit 32 bits |

The five header fields are physical kind, refcount, flags, size class and aux discriminator. Physical kind controls tracing and destruction. Python class identity is implied by builtin kind or carried as a boxed class edge. Both auxiliary forms precede any GC head. Boxed words preserve inline scalar values and use heap floats for colliding NaNs when their sign or payload is observable. `GeneratedObjectAbiFacts` carries the typed layout facts and fingerprints them for native link admission. `runtime/runtime_abi.toml` drives `runtime/molt-codegen-abi/src/object_layout_generated.rs` through `tools/gen_wasm_abi.py`. Consumers take shared typed accessors or generated offsets and never author layout literals.

**One address for the class edge.** The class edge is one word at one address for every aux kind that can carry a class: the word immediately before the GC head, or before the header when there is no GC head. ClassInline is that word alone. A Sidecar is that word with the sidecar body before it: `class_edge` is the sidecar's last field (`sidecar_tail` in `runtime/runtime_abi.toml`), and a compiled poll's frame record ends at it. The aux kind's class lane bit is set for exactly those two kinds. So the lane bit and one load at a fixed offset decide "exact builtin of kind K" for every aux kind, and the allocator's storage choice (size class or sidecar) does not change what a type test proves. Before revision 82 the sidecar kept the edge as its first field, 160 bytes away. Compiled arms then refused every sidecar object, so an exact tuple of 8,190 or more items (16 + 8 + 8n bytes above the 65,536-byte largest size class) took the generic read: +72 (LLVM) and +53 (Cranelift) Ir per read, molt-linux callgrind on 1314e7535a, a 4,000-item tuple at 85.0/160.0 against a 40,000-item tuple at 157.0/213.0. Every writer of the word (`object_init_class_edge_unpublished`, `replace_published_class_edge`, `object_clear_class_edge_unpublished`, `object_detach_class_edge`, and birth through `write_header_aux` or `MoltAuxSidecar::new`) reaches it through `class_edge_target`. The aux kind is fixed before publication and never changes, so a concurrent reader sees one kind and one atomic word, as before. A large object takes a sidecar only for its extent; that cost is a separate ledger row candidate. The class word's address still depends on the GC-head flag (-8 or -16 from the header), so a class read pays two instructions to select it; moving the GC head before the aux word would fix the class word at header - 8 but give every GC-head reader a header load and an aux-kind decode, and the readers are per-object hot paths (runtime `GcHead::of` in track, untrack and the swap-remove repoint of `gc/membership.rs`, and the compiled inline free's repoint of the moved member, whose kind the free never reads), so the GC head stays next to the header. Not every class-carrying object has a GC head: an `object()` instance (`ROOT_OBJECT_PLAN`, `PLAN_UNTRACKED`) stores its owned class word with no head, so no path may assume the head from the class lane alone.

**Immortals.** Admitted plain compiled retain/release reads the refcount and skips the store and runtime call on the immortal sentinel. It uses the sentinel in place of a separate flag load. Atomic, unattached and ordinary hardened paths currently call the runtime, whose immortal transition also skips the store. Proved immortal constants should erase the transition entirely. A read-only image must guarantee zero stores from all retain/release paths before publication. Linux x86-64 release ran 17 Callgrind instructions with Cranelift and 10 with LLVM per retain of the immortal empty tuple at a generic list-store site. Both executed zero runtime calls and zero count stores. The instruction counts are simulated. Hardware counters and the other profile and concurrency cells remain open. [Shared transition](../../../runtime/molt-codegen-abi/src/inline_refcount.rs).

**Header cost.** Moving the inline aux word out of Molt's former 24 B header gives an 8 B gross saving per allocation before paying for optional state. Its fixed prefix now matches the conventional 16 B 64-bit GIL CPython prefix in size. Heap and arena allocations retain the size class and aux discriminator in the fixed header, reserve an eight-byte word only for an inline aux kind, and derive any embedded sidecar from the prefix geometry.

The 24 B baseline's Linux x86-64 LLVM release stdout matched pinned CPython 3.15.2. SQLGlot allocated 441,989 objects and 43,725,216 bytes, yielding 3,535,912 raw and 3,786,448 gross rebucketed bytes in the 16 B model. pprint allocated 19,548 objects and 2,226,696 bytes, yielding 156,384 raw and 184,568 gross rebucketed bytes. These totals count allocation events, including existing GC and aux prefixes and any oversized requests. The gross model re-buckets the traced requests with the smaller header. The compact build's measured aux charges, instruction count and peak RSS remain open.

| Workload | Size class (B) / count / allocated bytes |
| --- | --- |
| SQLGlot | 24/4/112 · 32/30186/1205832 · 40/37559/1762592 · 48/136327/7539720 · 56/42483/2600696 · 64/36835/2526776 · 72/12178/950504 · 80/48737/4273840 · 88/1351/125320 · 96/3266/336488 |
| ↳ | 104/9921/1462208 · 112/7674/1973424 · 120/18357/3183752 · 128/628/125472 · 144/2346/365240 · 160/1661/274624 · 176/2424/440920 · 192/956/236640 · 208/6460/1355112 · 224/2503/569488 |
| ↳ | 240/337/81232 · 256/32808/8659584 · 288/918/265984 · 320/1646/527040 · 352/813/286328 · 384/835/331496 · 416/511/212888 · 448/310/138968 · 480/268/128808 · 512/176/90160 |
| ↳ | 576/279/160872 · 640/204/130656 · 704/178/125416 · 768/125/96088 · 832/97/80712 · 896/94/84264 · 960/49/47064 · 1024/79/80944 · 1152/92/106048 · 1280/72/92208 |
| ↳ | 1408/36/50688 · 1536/30/46088 · 1664/30/49944 · 1792/27/48440 · 1920/12/23040 · 2048/8/16384 · 2304/19/43784 · 2560/8/20480 · 2816/25/70536 · 3072/7/21512 |
| ↳ | 3328/5/16648 · 3584/4/14336 · 3840/6/23048 · 4096/5/20480 · 4608/5/23040 · 5120/4/20496 · 5632/3/16896 · 6144/1/6144 · 7168/1/7176 · 9216/1/9224 |
| ↳ | 14336/1/14336 · 20480/3/61440 · 65536/1/65536 |
| pprint | 24/3/80 · 32/142/5584 · 40/3013/139824 · 48/3930/209400 · 56/2108/124032 · 64/1749/114408 · 72/679/50472 · 80/2310/198224 · 88/157/14432 · 96/117/11592 |
| ↳ | 104/133/14528 · 112/76/8672 · 120/119/15016 · 128/41/5384 · 144/129/19040 · 160/123/19760 · 176/461/83656 · 192/179/34392 · 208/153/31888 · 224/137/30752 |
| ↳ | 240/90/21624 · 256/3318/875400 · 288/97/27968 · 320/57/18248 · 352/34/11992 · 384/29/11160 · 416/26/10832 · 448/18/8072 · 480/18/8656 · 512/10/5128 |
| ↳ | 576/15/8664 · 640/13/8336 · 704/10/7056 · 768/6/4608 · 832/9/7496 · 896/4/3584 · 960/4/3840 · 1024/5/5120 · 1152/5/5776 · 1408/3/4224 |
| ↳ | 1536/3/4616 · 1664/4/6656 · 1792/5/8968 · 1920/1/1920 · 2304/1/2304 · 2816/2/5632 · 3840/2/7680 |

**Cycle collection.** The GIL build uses an 8 B preceding `GcHead` on trackable managed objects. Its atomic word carries tracked, generation and dense vector position. The per-runtime generation vectors hold slots and deterministic ordinals, with no intrusive prev/next links. Header flags carry GC custody, and trial counts live in collection scratch. Foreign C nodes have registry entries. The current free-threaded build uses the same membership representation and serializes membership writes under the runtime GIL, with relaxed atomic head reads available outside it. A genuinely concurrent collector needs a synchronized snapshot of edges, ownership and membership. [Membership](../../../runtime/molt-runtime/src/object/gc/membership.rs), [Collection](../../../runtime/molt-runtime/src/object/gc.rs).

**Free threading.** First eliminate refcount traffic with ownership proofs. A biased count keeps O(1) owner-local updates and adds publication, shared atomic updates and merge state. Compare the current single atomic count against owner-local plus shared counts on an eight-thread shared-object retain/release workload, with one thread as a control and parallel SQLGlot and pprint jobs as held-out workloads. Record throughput, retired instructions per transition, failed CAS per 1,000 transitions and peak process RSS. Adopt the split count only after five interleaved pairs show at least a 10% median gain on shared throughput and no more than 2% median regression in either held-out workload's throughput or RSS. Keep the current count until a true concurrent baseline and correctness proof exist. [CPython biased reference counting](https://peps.python.org/pep-0703/#biased-reference-counting), [Perceus](https://www.microsoft.com/en-us/research/publication/perceus-garbage-free-reference-counting-with-reuse/).

**C boundary.** Keep the public `PyObject`/`PyVarObject` field sequence, target-specific widths, slot signatures and ownership contract for admitted C extensions. Stable C views have managed-count bias. Foreign-native pointers retain their deallocation custody. A count snapshot grants neither ownership nor uniqueness. Borrowing requires a live backing owner, critical section or explicit buffer export. Generated C layout assertions check the Rust C-view types. [Layout generator](../../../tools/gen_cpython_abi_layout.py), [PyPy cpyext](https://pypy.org/posts/2018/09/inside-cpyext-why-emulating-cpython-c-8083064623681286567.html), [HPy](https://docs.hpyproject.org/en/latest/overview.html).

**A Python class over a C type (HF-1457).** The class is an ordinary Molt class. When its best base is a C type, or a class over one, each instance is one C object, and its `ob_type` is the C view of that class. Molt holds the instance through the same wrapper as every other C object. The base's own functions receive `self` and read their struct at that address, so the struct comes first:

| Part, in address order | Size | Owner |
| --- | --- | --- |
| `__dict__`, if the class adds it: the word before the head | 16 B reserved | the class, `tp_dictoffset` -1 |
| Object head and the base's struct | the best base's `tp_basicsize` | the base type |
| Items of a variable-size base | `tp_itemsize` each | the base type |
| Declared `__slots__`, one pointer each | 8 B per name on a 64-bit target | the class, as `tp_members` |

The space before the head belongs to `Py_TPFLAGS_MANAGED_DICT`, as in CPython. A C type can set that flag too, and a class over it uses the same word. No struct field can reach the word: a C subtype adds its fields after `tp_basicsize`. Molt's C allocator reserves the space, and `PyObject_GC_Del` reads the type to step back over it. So a type with the flag needs `Py_TPFLAGS_HAVE_GC`, and `PyType_Ready` refuses it without that. CPython 3.15.2 refuses it too, and 3.12.16 does not. CPython reserves 16 B also for a weak-reference list. Molt does not, because weak references take no word. The class sets `Py_TPFLAGS_MANAGED_WEAKREF` and the runtime registry keeps the list.

The live `PyTypeObject` of the base gives the size, the item size and the slot policy. One function, `subtype_layout` in `molt-cpython-abi`, computes the tail. The sealed class rows and the C view read its result; `subtype_traverse`, `subtype_clear` and `subtype_dealloc` read the C view. `PyType_GenericAlloc` makes the instance and `PyObject_GC_Del` frees it, as `type_new_alloc` in CPython 3.12.16 and 3.15.2 orders for every Python class: the class does not inherit the base's `tp_alloc` and `tp_free`. The base's `tp_new` and `tp_dealloc` do run.

The best base alone decides, as in CPython. In `class X(Mixin, C)`, where `C` adds nothing to the storage of `object`, `Mixin` is the best base and the instance is an ordinary Molt object.

*Alternatives.* A Molt object that holds the C object gives two addresses and two lifetimes, and a base method that stores or compares `self` sees the wrong one. A class that is itself a C heap type loses what the runtime keeps on a Molt class (the class cell, the seal, abstract methods). A `__dict__` word after the slots makes `__basicsize__` one word larger than in CPython, and a C subtype that takes the size of the C base writes over the word.

*Type of an instance.* The wrapper has no class word. `type_of_bits` answers from the C object for it, and it is the one function that answers. An object with a class word pays nothing: the wrapper is found only on the path where that word is zero.

*Facts.* The compiler does not own this layout. The class name, the MRO and each method target stay proven as for every sealed class. Field sites, slot sites and the allocation do not: the instance carries no Molt class word, so the layout guard misses and the site takes the general path. No diagnostic names that class or site yet: HF-1457 keeps the gap. Attributes that the compiler inferred for such a class live in `__dict__`. A change of a C type invalidates the runtime lookups of every class below it.

*Free threading.* The class, its C view and the weak-reference registry stay under the runtime lock, as for every C object today. A concurrent build needs a critical section on the C object around the tail words. The layout does not change.

*Refused, each with CPython's text:* a base that is not a type; a type without `Py_TPFLAGS_BASETYPE`; two bases whose layouts conflict. A failed `PyType_Ready` keeps its own error. `BaseRefusal` is the closed list.

*Refused, and a gap:* a C type over a class of the runtime, by what its storage lacks. `StorageLimit` is the closed list, and each reason has its own text:

- a metaclass: compiled code reads a class from its runtime record;
- an exception: the exception state is in the runtime's record;
- a root whose storage the runtime owns, such as `dict` or a plain Python class: the C struct is a view;
- a type without its own `tp_new` over a scalar such as `int`: the inherited constructor makes a Molt object.

A C type over `float` with its own `tp_new` is a base. So is a C type over `list` without one: the function that it inherits makes the C struct. `makes_c_instances` gives that answer to the layout and to the class model, from the same function that `tp_new` acts on.

*Who makes the instances.* `static_types!` in `abi_types.rs` states it once for each exposed static type: nobody, a C constructor, or the runtime. A type of the last kind has a `tp_new` of its own that calls the `__new__` of its runtime class. `instance_maker` reads the slot, so a type that inherits or copies the function has the same answer. A C type that chains to that function asks for a C struct. `list` allocates it, because a zeroed `PyListObject` is an empty list to the C API and to the runtime. Every other type refuses with the reason of its `StorageLimit`.

A C metaclass is refused too, as `BaseRefusal::NativeMetaclass`: a base whose metaclass is a C type, or a class statement that names one. CPython gives the class to that metaclass, and its instance is the metaclass's C struct. Molt keeps a class in its own record, for the same reason as the first limit. The refusal comes before the metaclass runs. These gaps are not exclusions.

**Compiled-unit entry ABI.** A Molt library callable from C, Rust or Molt needs versioned, typed entry signatures, calling convention, execution context, value transport, ownership transfer, error/unwind and initialization rules. Admit the caller and callee identities before sharing values or direct field access. Direct boxed values require the same layout, target, concurrency and runtime/heap identity. An opaque public boundary can keep internal layouts private while preserving the published calling and ownership contract.

## Migration order

1. **Boxing and fixed heap header.** Finish the shared boxed codec and header facts. Keep register/storage facts, native and LLVM lowering, Rust runtime and target projections synchronized. Any residual copies fail the typed-facts gate.
2. **Compiler-visible layout closure.** Move payload/accessor layouts first, then lifecycle/allocator/GC and frame/thread records through their shared typed generators. Preserve field/lifetime invariants and bind every consumed fact to the object ABI identity.
3. **C layout closure.** Generate and check the C shim heap prefix, tags and count domains, and close the public C-view layouts through the C generator. Qualify source-built C extensions, both native backends, wasm32 linkage and the free-threaded ABI cell.
4. **Image and concurrency.** Serialize typed relocations or relative edges for classes, aux and payload pointers. Resolve them and rebuild runtime-owned locks, counts and views before publication. Deeply immutable objects admit read-only pages after the no-store invariant holds. Preserve exact-class fast loads and invalidate on the actual writer. [GraalVM image initialization](https://www.graalvm.org/latest/reference-manual/native-image/optimizations-and-performance/ClassInitialization/).

## Future representations

| Direction | Smallest enabling change |
| --- | --- |
| Wasm GC and typed references | Add a typed-reference value/storage codec behind the ABI. Define rooting and retain linear-memory views for C. |
| MTE and CHERI | Preserve address tags or capabilities through typed storage or handles. |
| Free threading by default | Qualify shared ownership, concurrent collectors and C-extension synchronization before changing the default. |
| Moving or compacting collector | Supply precise roots and relocation for managed edges. Pin exported C addresses and explicitly borrowed buffers or keep their C views stable. |
| Different count strategy | The lifetime contract allows new count fields or side state behind the generated layout identity and preserved transitions. |
