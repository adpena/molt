"""Purpose: `tokenize.tokenize` and `tokenize.generate_tokens` over the native `_tokenize`."""

# The registry finds a codec by a name that it computes, so the program names
# the module of a codec that `_codecs` does not implement.
import encodings.cp1252  # noqa: F401
import io
import token
import tokenize

TEXT = """\
import os  # why
class Caf\xe9:
\tname: str = 'a' "b"

\tdef run(self, *, n=0x1F):
\t\ttotal = (n +
\t\t         1.5e3) \\
\t\t    - 2
\t\treturn f"{self.name!r:>{n}} {{}} {total:.2f}" + '''x
y'''
print(Caf\xe9)"""


def show(tokens):
    try:
        for item in tokens:
            print(token.tok_name[item.type], token.tok_name[item.exact_type], ascii(item[1:]))
    except (tokenize.TokenError, SyntaxError) as error:
        print(type(error).__name__, ascii(error.args))


show(tokenize.generate_tokens(io.StringIO(TEXT).readline))
encoded = TEXT.encode()
show(tokenize.tokenize(io.BytesIO(encoded.replace(b"\n", b"\r\n")).readline))
show(tokenize.tokenize(io.BytesIO(b"\xef\xbb\xbfa = 1\n").readline))
show(tokenize.tokenize(io.BytesIO(b"# coding: latin-1\n\xe9 = '\xe8'\n").readline))
show(tokenize.tokenize(io.BytesIO(b"\n# -*- coding: cp1252 -*-\n'\x80'").readline))
show(tokenize.tokenize(io.BytesIO(b"# coding: nope\na\n").readline))
show(tokenize.tokenize(io.BytesIO(b"a = '\xe9'\n").readline))
for source in ("'a\n", "'''a\nb\n", "(a\n", "if a:\n  b\n c\n", "f'{a", "f'{a!r:\n", "a\\\n", "01\n", "a$b\n"):
    print(ascii(source))
    show(tokenize.generate_tokens(io.StringIO(source).readline))

pairs = [(item.type, item.string) for item in tokenize.generate_tokens(io.StringIO(TEXT).readline)]
again = tokenize.untokenize(pairs)
print(pairs == [(i.type, i.string) for i in tokenize.generate_tokens(io.StringIO(again).readline)])
