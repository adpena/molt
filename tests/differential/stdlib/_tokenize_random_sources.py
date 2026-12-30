"""Purpose: the tokens, warnings and faults of `_tokenize.TokenizerIter` for 60,000 generated sources.

Each source runs with and without extra tokens: 120,000 cases. A line of the output has the number of
its first source and one checksum for each of ten sources. The sources come from a fixed seed. Give
source numbers as arguments to print those sources and their results in full.

CPython 3.12 has a fault in its record of an f-string field with a `=` token over more than one line:
some closing braces raise SystemError or UnicodeDecodeError (HF-1595). `without_fault` keeps that shape
out on 3.12. It takes out a `=` only after the first brace of an f-string, only if a line ends after
that brace, and never from `:=` or `!=`. It also takes the null bytes out of a source with more than
one line, because 3.12 does not always give the same error for one that ends a block. 3.13 and later
get every source unchanged.

3.12 and 3.13 have no stable answer for an indented line in a field that `)` or `]` closed: the columns
change from run to run. No source of this seed is one of these. Check that again for a new seed: run the
program with PYTHONMALLOC=malloc and with PYTHONMALLOC=pymalloc_debug, and compare the outputs.
"""

import _tokenize
import binascii
import sys
import warnings

COUNT = 60_000
SEED = 20261230
# fmt: off
ANY = (
    "a", "\xe9", "_b1", "async", "if", " ", "  ", "\t", "\n", "\n", "\r\n", "\r", "\\\n", "\\", "#c",
    "'", '"', "'''", '"""', "f'", 'f"', "f'''", "t'", 't"', "rf'", "b'", "u'", 'rb"', "{", "}", "{{",
    "}}", "{", "}", "(", ")", "[", "]", ":", "!", "!r", "=", ":=", "1", "0", "0x1f", "1_0", "1.5",
    "1e5", "2j", ".", "...", "**", "->", "<>", "!=", "\\N{", "\\'", "\\{", "$", "\0", "\x0c", "0b1",
    "08", "\u20ac", "\u200b", "for", "lambda x:", "; ", ",", "\\\r\n",
    "\u0434\u043b\u0438\u043d\u0430", "\u4e2d\u6587\u540d\u5b57", "e\u0301", "\ufb01",
    "\U0001f600", "\u2460",
)
OPENERS = ("f'", 'f"', "f'''", 'f"""', "t'", "t'''", "rf'", "Tr'")
FORMATTED = (
    "{", "{", "}", "}", "{x", "{x:", "{x:", "[f\"{x:\"", "[", "]", "{{", "}}", "}}", "{y}",
    "{y}", "{x!r", "{x!r:", "a", "\xe9", "\u0434\u043b\u0438\u043d\u0430", ":", "\\\n", "f\"", "'", '"',
    "'''", "\n", "\\\n", "\\N{", "\\{", "\\", " ", "=", "(", ")", "f'", "#",
)
LETTERS = "brufBRUFtTx"
# fmt: on


class Random:
    """The `random` module is not needed for this, and its sequence is no part of the test."""

    def __init__(self, seed):
        self.state = seed

    def below(self, limit):
        self.state = self.state * 48271 % 2147483647
        return self.state % limit

    def join(self, pieces, count):
        return "".join([pieces[self.below(len(pieces))] for _ in range(count)])


def make_source(random):
    source = join_source(random)
    return source if sys.version_info >= (3, 13) else without_fault(source)


def without_fault(source):
    if "\n" in source or "\r" in source:
        source = source.replace("\0", "")
    folded = source.lower()
    starts = [folded.find(opener) for opener in ("f'", 'f"', "fr'", 'fr"')]
    starts = [start for start in starts if start >= 0]
    brace = source.find("{", min(starts)) if starts else -1
    if brace < 0 or not any(end in source[brace:] for end in "\n\r\f"):
        return source
    kept = [source[:brace]]
    for index in range(brace, len(source)):
        if source[index] != "=" or source[index - 1] in ":!":
            kept.append(source[index])
    return "".join(kept)


def join_source(random):
    if random.below(100) == 0:
        return at_limit(random)
    shape = random.below(10)
    if shape < 5:
        return random.join(ANY, 1 + random.below(14))
    if shape < 9:
        opener = OPENERS[random.below(len(OPENERS))]
        end = opener.lstrip("fFtTrR") if random.below(4) else ""
        return opener + random.join(FORMATTED, 1 + random.below(12)) + end
    quote = "'\""[random.below(2)]
    return random.join(LETTERS, 1 + random.below(5)) + quote + random.join(ANY, 1) + quote


def at_limit(random):
    """100 blocks, 200 brackets and 149 formatted strings are the most that CPython takes."""
    near = random.below(5) - 2
    shape = random.below(3)
    if shape == 0:
        return "".join([" " * depth + "if x:\n" for depth in range(100 + near)])
    if shape == 1:
        return "([{"[random.below(3)] * (200 + near)
    return OPENERS[random.below(2)].join([""] + ["{"] * (149 + near))


def make_lines(random, source):
    shape = random.below(10)
    if shape == 0:
        return [source]
    if shape < 4:
        return [line + "\n" for line in source.split("\n")]
    if shape < 7:
        lines = [line + "\n" for line in source.split("\n")]
        lines[-1] = lines[-1][:-1]
        return [line for line in lines if line]
    return source.splitlines(True)


def scan(lines, extra, caught):
    found = []
    try:
        for token in _tokenize.TokenizerIter(iter(lines).__next__, extra_tokens=extra):
            found.append(token)
    except SyntaxError as error:
        place = (error.lineno, error.offset, error.text, error.end_lineno, error.end_offset)
        found.append((type(error).__name__, error.args, error.filename, place))
    except Exception as error:
        found.append((type(error).__name__, error.args))
    for item in caught:
        found.append((item.category.__name__, str(item.message), item.filename, item.lineno))
    caught.clear()
    return found


def main():
    wanted = [int(argument) for argument in sys.argv[1:]]
    random = Random(SEED)
    row = []
    with warnings.catch_warnings(record=True) as caught:
        warnings.simplefilter("always")
        for number in range(COUNT):
            lines = make_lines(random, make_source(random))
            if wanted and number not in wanted:
                continue
            results = [scan(lines, extra, caught) for extra in (True, False)]
            if wanted:
                print(number, ascii(lines))
                for result in results:
                    print(*map(ascii, result), sep="\n  ")
                continue
            row.append("%08x" % binascii.crc32(ascii((lines, results)).encode("ascii")))
            if len(row) == 10:
                print(number - 9, *row)
                row.clear()


main()
