"""Purpose: differential coverage for socket.CMSG_LEN, CMSG_SPACE, has_dualstack_ipv6."""

import socket

has_cmsg = hasattr(socket, "CMSG_LEN") and hasattr(socket, "CMSG_SPACE")
print("has_cmsg", has_cmsg)

if not has_cmsg:
    result = socket.has_dualstack_ipv6()
    print(isinstance(result, bool))
    raise SystemExit(0)

# CMSG_LEN and CMSG_SPACE return integers
cmsg_len_4 = socket.CMSG_LEN(4)
cmsg_space_4 = socket.CMSG_SPACE(4)
print(isinstance(cmsg_len_4, int))
print(isinstance(cmsg_space_4, int))
print(cmsg_len_4 > 0)
print(cmsg_space_4 >= cmsg_len_4)

# Zero-length
cmsg_len_0 = socket.CMSG_LEN(0)
cmsg_space_0 = socket.CMSG_SPACE(0)
print(cmsg_len_0 > 0)
print(cmsg_space_0 >= cmsg_len_0)

# A representable integer can still overflow the native socket length.
for helper in (socket.CMSG_LEN, socket.CMSG_SPACE):
    try:
        helper(2**31 - 1)
    except OverflowError:
        print("ancillary length overflow")
    else:
        raise AssertionError("an unrepresentable ancillary extent was accepted")

# has_dualstack_ipv6 returns a bool
result = socket.has_dualstack_ipv6()
print(isinstance(result, bool))
