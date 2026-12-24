"""`_imp` publishes the constants that the pinned import bootstrap reads."""

import _imp

token = getattr(_imp, "pyc_magic_number_token", None)
print(token)
print(token is None or token.to_bytes(4, "little"))
print(_imp.check_hash_based_pycs)
