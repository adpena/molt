# Molt Bench Summary

## Inputs
- Native: `bench/results/full_native_refresh_20260522_tracked_vec.json`; git_rev=d1dfea1e2e5f864fe830b63295eed46049476ce9; created_at=2026-05-23T00:19:56.674455+00:00; timing_mode=warm_throughput, warmup=1, samples=3, requested_profile=unbound, observed_profiles=unbound; system=cpu_count=18, load_avg=[4.6904296875, 5.2109375, 5.55322265625], machine=arm64, platform=macOS-26.4-arm64-arm-64bit, python=3.12.13
- WASM: `bench/results/bench_wasm_20260522_tracked_vec.json`; git_rev=d1dfea1e2e5f864fe830b63295eed46049476ce9; created_at=2026-05-23T00:46:16.865341+00:00; timing_mode=legacy-unknown, warmup=0, samples=1, requested_profile=unbound, observed_profiles=unbound; system=cpu_count=18, load_avg=[11.31298828125, 11.22021484375, 9.830078125], machine=arm64, platform=macOS-26.4-arm64-arm-64bit, python=3.12.13

## Summary
- Benchmarks: 56 total; native ok 56/56; wasm ok 53/56.
- Median native speedup vs CPython: -.
- Median wasm speedup vs CPython: -.
- Median wasm/native ratio: -.
- No native benchmarks qualified for comparison with CPython.
- Comparator coverage: PyPy 0/56, Codon 0/56, Nuitka 0/56, Pyodide 0/56.

## Regressions (Native < 1.0x)
| Benchmark | Speedup | Molt s | CPython s |
| --- | --- | --- | --- |
| - | - | - | - |

## WASM vs Native (Slowest)
| Benchmark | WASM s | Native s | WASM/Native |
| --- | --- | --- | --- |
| - | - | - | - |

## Molt vs PyPy (Both OK)
| Benchmark | Molt s | Comparator s | Molt/Comparator |
| --- | --- | --- | --- |
| - | - | - | - |

## Molt vs Codon (Both OK)
| Benchmark | Molt s | Comparator s | Molt/Comparator |
| --- | --- | --- | --- |
| - | - | - | - |

## Molt vs Nuitka (Both OK)
| Benchmark | Molt s | Comparator s | Molt/Comparator |
| --- | --- | --- | --- |
| - | - | - | - |

## Molt vs Pyodide (Both OK)
| Benchmark | Molt s | Comparator s | Molt/Comparator |
| --- | --- | --- | --- |
| - | - | - | - |

## Combined Table
| Benchmark | Molt OK | CPython s | PyPy s | Codon build s | Codon run s | Codon KB | Nuitka build s | Nuitka run s | Nuitka KB | Pyodide run s | Molt build s | Molt run s | Molt KB | Molt/CPython | Molt/PyPy | Molt/Codon | Molt/Nuitka | Molt/Pyodide | WASM OK | WASM s | WASM/Native | WASM/CPython |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| bench_async_await | yes | - | - | - | - | - | - | - | - | - | 12.569134 | 0.062619 | 21692.695312 | - | - | - | - | - | no | - | - | - |
| bench_attr_access | yes | - | - | - | - | - | - | - | - | - | 1.949524 | 0.032965 | 7605.539062 | - | - | - | - | - | yes | 0.420170 | - | - |
| bench_bytearray_find | yes | - | - | - | - | - | - | - | - | - | 2.039961 | 0.034802 | 7605.523438 | - | - | - | - | - | yes | 0.263587 | - | - |
| bench_bytearray_replace | yes | - | - | - | - | - | - | - | - | - | 2.236336 | 0.034134 | 7605.531250 | - | - | - | - | - | yes | 0.301103 | - | - |
| bench_bytes_find | yes | - | - | - | - | - | - | - | - | - | 2.102550 | 0.033051 | 7605.539062 | - | - | - | - | - | yes | 0.124020 | - | - |
| bench_bytes_find_only | yes | - | - | - | - | - | - | - | - | - | 2.158126 | 0.034504 | 7605.539062 | - | - | - | - | - | yes | 0.203196 | - | - |
| bench_bytes_replace | yes | - | - | - | - | - | - | - | - | - | 2.065831 | 0.034768 | 7605.523438 | - | - | - | - | - | yes | 0.172363 | - | - |
| bench_channel_throughput | yes | - | - | - | - | - | - | - | - | - | 14.723215 | 0.060747 | 24354.968750 | - | - | - | - | - | no | - | - | - |
| bench_class_hierarchy | yes | - | - | - | - | - | - | - | - | - | 2.554800 | 0.059399 | 7621.664062 | - | - | - | - | - | yes | 2.159632 | - | - |
| bench_counter_words | yes | - | - | - | - | - | - | - | - | - | 5.257597 | 0.033815 | 11930.382812 | - | - | - | - | - | yes | 0.390949 | - | - |
| bench_csv_parse | yes | - | - | - | - | - | - | - | - | - | 2.091007 | 0.038152 | 7621.664062 | - | - | - | - | - | yes | 0.377928 | - | - |
| bench_csv_parse_wide | yes | - | - | - | - | - | - | - | - | - | 2.080900 | 0.065287 | 7637.804688 | - | - | - | - | - | yes | 0.561080 | - | - |
| bench_deeply_nested_loop | yes | - | - | - | - | - | - | - | - | - | 2.130073 | 0.032833 | 7605.531250 | - | - | - | - | - | yes | 0.801145 | - | - |
| bench_descriptor_property | yes | - | - | - | - | - | - | - | - | - | 2.291096 | 0.034602 | 7605.546875 | - | - | - | - | - | yes | 0.419307 | - | - |
| bench_dict_comprehension | yes | - | - | - | - | - | - | - | - | - | 2.169325 | 0.035184 | 7605.531250 | - | - | - | - | - | yes | 0.396356 | - | - |
| bench_dict_ops | yes | - | - | - | - | - | - | - | - | - | 1.943491 | 0.034439 | 7605.515625 | - | - | - | - | - | yes | 0.154613 | - | - |
| bench_dict_views | yes | - | - | - | - | - | - | - | - | - | 1.980585 | 0.032457 | 7605.523438 | - | - | - | - | - | yes | 0.155806 | - | - |
| bench_etl_orders | yes | - | - | - | - | - | - | - | - | - | 4.940541 | 0.098573 | 11187.960938 | - | - | - | - | - | yes | 1.211991 | - | - |
| bench_exception_heavy | yes | - | - | - | - | - | - | - | - | - | 2.094477 | 0.226549 | 7605.523438 | - | - | - | - | - | yes | 3.195713 | - | - |
| bench_fib | yes | - | - | - | - | - | - | - | - | - | 3.189328 | 0.063327 | 7605.515625 | - | - | - | - | - | yes | 1.217280 | - | - |
| bench_gc_pressure | yes | - | - | - | - | - | - | - | - | - | 2.057116 | 0.330864 | 7605.523438 | - | - | - | - | - | yes | 3.938662 | - | - |
| bench_generator_iter | yes | - | - | - | - | - | - | - | - | - | 4.364602 | 0.033313 | 10542.601562 | - | - | - | - | - | yes | 0.404712 | - | - |
| bench_import_time | yes | - | - | - | - | - | - | - | - | - | 3.474034 | 0.034275 | 8993.476562 | - | - | - | - | - | yes | 0.312194 | - | - |
| bench_json_roundtrip | yes | - | - | - | - | - | - | - | - | - | 3.761391 | 0.035467 | 7718.492188 | - | - | - | - | - | yes | 0.169791 | - | - |
| bench_list_ops | yes | - | - | - | - | - | - | - | - | - | 2.032337 | 0.032953 | 7605.515625 | - | - | - | - | - | yes | 0.156600 | - | - |
| bench_list_slice | yes | - | - | - | - | - | - | - | - | - | 2.012921 | 0.033976 | 7605.523438 | - | - | - | - | - | yes | 0.160481 | - | - |
| bench_matrix_math | yes | - | - | - | - | - | - | - | - | - | 2.200941 | 0.034013 | 7605.539062 | - | - | - | - | - | yes | 0.159165 | - | - |
| bench_max_list | yes | - | - | - | - | - | - | - | - | - | 1.945954 | 0.033562 | 7605.515625 | - | - | - | - | - | yes | 0.128660 | - | - |
| bench_memoryview_tobytes | yes | - | - | - | - | - | - | - | - | - | 2.192332 | 0.034016 | 7605.531250 | - | - | - | - | - | yes | 0.220900 | - | - |
| bench_min_list | yes | - | - | - | - | - | - | - | - | - | 1.960818 | 0.033394 | 7605.515625 | - | - | - | - | - | yes | 0.129181 | - | - |
| bench_parse_msgpack | yes | - | - | - | - | - | - | - | - | - | 53.418219 | 0.039361 | 15304.929688 | - | - | - | - | - | yes | 0.213730 | - | - |
| bench_procedural_gen | yes | - | - | - | - | - | - | - | - | - | 2.513173 | 0.034344 | 7718.507812 | - | - | - | - | - | yes | 0.384965 | - | - |
| bench_prod_list | yes | - | - | - | - | - | - | - | - | - | 1.978217 | 0.037652 | 7605.523438 | - | - | - | - | - | yes | 0.136190 | - | - |
| bench_ptr_registry | yes | - | - | - | - | - | - | - | - | - | 7.974736 | 0.034933 | 15173.742188 | - | - | - | - | - | no | - | - | - |
| bench_range_iter | yes | - | - | - | - | - | - | - | - | - | 2.087621 | 0.034789 | 7605.523438 | - | - | - | - | - | yes | 0.125845 | - | - |
| bench_set_ops | yes | - | - | - | - | - | - | - | - | - | 2.084884 | 0.035918 | 7605.515625 | - | - | - | - | - | yes | 0.189184 | - | - |
| bench_startup | yes | - | - | - | - | - | - | - | - | - | 2.331754 | 0.036186 | 7605.515625 | - | - | - | - | - | yes | 0.133629 | - | - |
| bench_str_count | yes | - | - | - | - | - | - | - | - | - | 2.183134 | 0.034534 | 7605.539062 | - | - | - | - | - | yes | 0.368270 | - | - |
| bench_str_count_unicode | yes | - | - | - | - | - | - | - | - | - | 2.110646 | 0.036421 | 7605.546875 | - | - | - | - | - | yes | 0.294545 | - | - |
| bench_str_count_unicode_warm | yes | - | - | - | - | - | - | - | - | - | 2.111100 | 0.032717 | 7605.546875 | - | - | - | - | - | yes | 0.324914 | - | - |
| bench_str_endswith | yes | - | - | - | - | - | - | - | - | - | 2.078673 | 0.033200 | 7605.539062 | - | - | - | - | - | yes | 0.339258 | - | - |
| bench_str_find | yes | - | - | - | - | - | - | - | - | - | 1.992785 | 0.035382 | 7605.531250 | - | - | - | - | - | yes | 0.364311 | - | - |
| bench_str_find_unicode | yes | - | - | - | - | - | - | - | - | - | 2.197485 | 0.034528 | 7605.539062 | - | - | - | - | - | yes | 0.228159 | - | - |
| bench_str_find_unicode_warm | yes | - | - | - | - | - | - | - | - | - | 2.079984 | 0.034122 | 7605.546875 | - | - | - | - | - | yes | 0.242465 | - | - |
| bench_str_join | yes | - | - | - | - | - | - | - | - | - | 2.099292 | 0.033822 | 7605.515625 | - | - | - | - | - | yes | 0.163802 | - | - |
| bench_str_replace | yes | - | - | - | - | - | - | - | - | - | 2.177824 | 0.036231 | 7605.523438 | - | - | - | - | - | yes | 0.293608 | - | - |
| bench_str_split | yes | - | - | - | - | - | - | - | - | - | 2.076423 | 0.035239 | 7605.539062 | - | - | - | - | - | yes | 0.168187 | - | - |
| bench_str_startswith | yes | - | - | - | - | - | - | - | - | - | 2.095862 | 0.035273 | 7605.539062 | - | - | - | - | - | yes | 0.368851 | - | - |
| bench_struct | yes | - | - | - | - | - | - | - | - | - | 1.841191 | 2.793627 | 7605.515625 | - | - | - | - | - | yes | 37.599707 | - | - |
| bench_sum | yes | - | - | - | - | - | - | - | - | - | 2.292052 | 0.032669 | 7605.515625 | - | - | - | - | - | yes | 0.126216 | - | - |
| bench_sum_list | yes | - | - | - | - | - | - | - | - | - | 1.985888 | 0.033132 | 7605.531250 | - | - | - | - | - | yes | 0.131766 | - | - |
| bench_sum_list_hints | yes | - | - | - | - | - | - | - | - | - | 2.242273 | 0.032809 | 7589.398438 | - | - | - | - | - | yes | 0.155895 | - | - |
| bench_try_except | yes | - | - | - | - | - | - | - | - | - | 1.996360 | 0.037528 | 7605.523438 | - | - | - | - | - | yes | 0.241092 | - | - |
| bench_tuple_index | yes | - | - | - | - | - | - | - | - | - | 2.134287 | 0.033341 | 7605.523438 | - | - | - | - | - | yes | 0.549995 | - | - |
| bench_tuple_pack | yes | - | - | - | - | - | - | - | - | - | 2.015834 | 0.035785 | 7605.523438 | - | - | - | - | - | yes | 0.617845 | - | - |
| bench_tuple_slice | yes | - | - | - | - | - | - | - | - | - | 2.033719 | 0.036794 | 7605.523438 | - | - | - | - | - | yes | 0.163087 | - | - |

## Cold Start & Binary Size
Startup/size audit JSON not provided (`tools/output_startup_size_audit.py`); section empty.

Generated by `tools/bench_report.py`.
