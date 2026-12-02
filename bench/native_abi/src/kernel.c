unsigned long abi_probe_step_u16(unsigned long value) {
    return (13 * value + 17) & 65535;
}
