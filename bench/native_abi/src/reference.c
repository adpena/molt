#include <stdio.h>
#include <stdlib.h>

unsigned long abi_probe_step_u16(unsigned long value);

int main(int argc, char **argv) {
    if (argc != 2) {
        return 2;
    }
    unsigned long n = strtoul(argv[1], NULL, 10);
    unsigned long long total = 0;
    for (unsigned long i = 0; i < n; i++) {
        total += abi_probe_step_u16(i & 65535);
    }
    printf("%llu\n", total);
    return 0;
}
