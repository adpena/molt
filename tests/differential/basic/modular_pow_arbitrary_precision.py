"""Ternary pow accepts arbitrarily large integer exponents and normalizes residues."""

wide_exponent = 1 << 64
wide_modulus = 1 << 80

print(pow(3, wide_exponent, 7))
print(pow(3, -wide_exponent, 7))
print(pow(3, wide_modulus + 1, -7))
print(pow(0, -wide_exponent, 1))
print(pow(7, 0, -wide_modulus))
print(pow(3, -(1 << 63), 7))
try:
    pow(6, -wide_exponent, 9)
except ValueError as exc:
    print(type(exc).__name__)
