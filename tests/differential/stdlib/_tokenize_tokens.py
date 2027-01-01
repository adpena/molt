"""Purpose: the tokens and the faults of `_tokenize.TokenizerIter` for many short sources."""

import _tokenize

SOURCES = (
    # Lines, comments and line ends.
    "", "\n", "  ", "# c", "# c\n\n", "a", "a\r\nb\r\n", "a \\\n b\n", "a\\\n", "a \\ b\n", "\\\n",
    "(a,\n\n # c\n b)\n", "x=1;\\\n y\n", "\x0c a\n", "a\0\n", "if x:\n a\0\n", "\r\r\n",
    "a\rb\n", "'a\rb' c\n", "# a\rb\n", "if a:\n  \x0c b\n", "if a:\n  b\n\x0c  c\n", "a\x0cb\n",
    # Blocks.
    "if a:\n  if b:\n    c\nd\n", "if a:\n\n  # c\n\n  b\n # d\nc\n", "if a:\n  b", "  a\nb\n",
    "if a:\n  b\n c\n", "if a:\n\tb\n        c\n", "if a:\n        b\n\tc\n",
    "if x:\n  \\\n   a\n", "".join(" " * i + "if x:\n" for i in range(101)),
    # Names.
    "\xe9\u0301 \u2118 \xaa\n", "a\u20acb\n", "a\xa0b\n", "\xb7a\n", "x\xb2\n", "\U0001f600\n",
    "async def f(): await g\n", "\ufeffa\n",
    # Numbers.
    "0 00 0_0 1_000 0x_1F 0O17 0b1_0 1. .5 1.5e-3 1E5J 0_7.5 00.5j 1e5\n",
    "01\n", "\xe9=01\n", "0_\n", "1__0\n", "0x\n", "0xg\n", "0o8\n", "0b12\n", "0b1a\n", "1_a\n",
    "1.5_\n", "1e+\n", "1e_5\n", "1abc\n", "1\xe9\n", "1.real\n",
    # Strings.
    "'a' \"b\" '' '''c''' ''''d''' rb'e' Br'' u'f' Rb\"g\"\n", "'''a\n\xe9''' + b\n", "'a\\\nb' c\n",
    "'a\\\r\nb'\r\n", "'a\n", "'a", "'a\\'\n", "'''a\nb\n", "'''a''", "bu'x'\n", "rr'x'\n", "ur'x'\n",
    "bruf'x'\n", "Brut'x'\n", "buft''\n", "TfuRb'x'\n", "bubu'x'\n", "bruftx'x'\n",
    # Formatted strings.
    "f''\n", "f'a{x}b{y!r}c{z:>5}d'\n", "f'{x:{w}.{p}}' rf'\\{x}'\n", "f'{{a}} {{{b}}}'\n",
    "f'{f'{f'{x}'}'}'\n", "f'''a\n{x\n}\xe9\n{y:\nz}''' \xe9\n", "f'\\N{DASH}{x}'\n", "f'{x=!s:a}'\n",
    "f'{x:=5}' f'{(y:=5)}' f'{lambda x: 1}'\n", "f'{x!=y}' f'{a[1:2]}' f'{ {1: 2} }'\n",
    "f'a{'b' \"c\"}d'\n", "t'{x}' tr'\\d{y!r:z}'\n", "f'{x:a\n}'\n", "f'}'\n", "f'{x)}'\n", "f'{x]'\n",
    "f'{(x}'\n", "f'{x\n", "f'{x", "f'a", "f'''a{x}\nb\n", "f'{\n\"a\n}'\n", "f'{a:{b:{c:{d}}}}'\n",
    "f'{'a\n", "f'''{'''a\n", "t'a\n", "f'{\n'a\n", "f'{" * 150,
    # Fields in a format spec, with doubled braces after them.
    "f'{{{x:{y}}}}'\n", "f'{x:{y}}}}'\n", "t'{{{x:{y}}}}'\n", "t'{x:{y}}}}'\n", "f'{x:{y}{{}}}'\n",
    "f'{x:{y}}} b'\n", "f'{a:b{c:d{e:f{g}}}}'\n", "t'{a:b{c:d{e:f{g}}}}'\n", "f'{a:b{c:{d}}}'\n",
    # A bracket after an inner string that ended inside its own field.
    "f'''{[f\"{x:\"]]}'''\n", "f'''{[f\"{x:\"})}'''\n", "f'''{f\"{x:\"]}'''\n",
    # The line of the open field, also when brackets are closed one time too often.
    "f'''{\n[\nf\"{x:\"]]a\n'''\n", "f'''{\n[\nf\"{x:\"})\n'''\n",
    "f'''{\n(\na'''\n", "f'''{\nf\"{x:\\\n\"\n'''\n", "f'''{\n[f\"\\\n{x:\" \n'''\n",
    # Operators.
    "a**=b//=c>>=d<<=e|=f&=g^=h%=i@=j:=k->l!=n<=o>=p==q\n", "a<>b\n", "... .. . ~a!b $ ? `\n",
    "()[]{}\n", "(]\n", "(\n]\n", ")\n", "(\n", "(" * 201, "a\x1fb\n", "\x7f\n",
)


def fault(error):
    if len(error.args) == 1:
        # The place of this error is not in its arguments.
        place = (error.filename, error.lineno, error.offset, error.text, error.end_lineno)
        return type(error).__name__, error.args, place, error.end_offset
    return type(error).__name__, error.args


def lines(source):
    # `splitlines` also ends a line at a carriage return and at a form feed.
    found = [line + "\n" for line in source.split("\n")]
    found[-1] = found[-1][:-1]
    return [line for line in found if line]


for source in SOURCES:
    for extra in (True, False):
        print(ascii(source[:40]), len(source), extra)
        tokens = _tokenize.TokenizerIter(iter(lines(source)).__next__, extra_tokens=extra)
        line = None
        try:
            for kind, text, start, end, now in tokens:
                shown = "same line" if now == line else ascii(now)
                line = now
                print("  ", kind, ascii(text), start, end, shown)
        except SyntaxError as error:
            print("  ", *map(ascii, fault(error)))
