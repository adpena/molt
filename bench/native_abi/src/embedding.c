#include <inttypes.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#ifdef ABI_PROBE_REFERENCE
int64_t abi_probe_signed_identity(int64_t value);
#else
#include "molt/molt.h"

static int check_rejected_input(void) {
    const int64_t edge_values[] = {INT64_MIN + 7, -1, INT64_MAX - 7};
    for (size_t i = 0; i < sizeof(edge_values) / sizeof(edge_values[0]); ++i) {
        MoltHandle value = molt_int_from_i64(edge_values[i]);
        molt_handle_incref(value);
        molt_handle_decref(value);
        int64_t recovered = molt_int_as_i64(value);
        molt_handle_decref(value);
        if (recovered != edge_values[i] || molt_err_pending()) {
            return 1;
        }
    }

    int64_t rejected = molt_int_as_i64(molt_none());
    if (rejected != -1 || !molt_err_pending() || molt_err_clear() != 0) {
        return 1;
    }
    return molt_err_pending() != 0;
}
#endif

int main(int argc, char **argv) {
    if (argc != 2) {
        return 2;
    }
#ifndef ABI_PROBE_REFERENCE
    if (molt_c_api_version() != MOLT_C_API_VERSION || molt_init() != 0) {
        return 3;
    }
    if (molt_gil_acquire() != 0) {
        (void)molt_shutdown();
        return 4;
    }
    int success = 1;
    if (strcmp(argv[1], "--negative") == 0) {
        success = check_rejected_input() == 0;
        if (success) {
            puts("rejected");
        }
    } else {
#endif
        unsigned long n = strtoul(argv[1], NULL, 10);
        int64_t total = 0;
        const int64_t magnitude = INT64_C(36028797018963968);
        for (unsigned long i = 0; i < n; ++i) {
            int64_t value = (i & 1) ? -magnitude + (int64_t)i : magnitude - (int64_t)i;
#ifdef ABI_PROBE_REFERENCE
            int64_t recovered = abi_probe_signed_identity(value);
#else
            MoltHandle handle = molt_int_from_i64(value);
            int64_t recovered = molt_int_as_i64(handle);
            molt_handle_decref(handle);
            if (recovered != value || molt_err_pending()) {
                success = 0;
                break;
            }
#endif
            total += recovered;
        }
        printf("%" PRId64 "\n", total);
#ifndef ABI_PROBE_REFERENCE
    }
    int release = molt_gil_release();
    int shutdown = molt_shutdown();
    if (!success || release != 0 || shutdown != 0) {
        return 5;
    }
#endif
    return 0;
}
