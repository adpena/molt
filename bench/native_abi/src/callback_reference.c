#include <stdio.h>
#include <stdlib.h>

long abi_probe_step_signed(long value);

int main(int argc, char **argv) {
    if (argc != 2) {
        return 2;
    }
    unsigned long n = strtoul(argv[1], NULL, 10);
    long long total = 0;
    for (unsigned long i = 0; i < n; i++) {
        total += abi_probe_step_signed((long)(i & 65535) - 32768);
    }
    printf("%lld\n", total);
    return 0;
}
