"""Purpose: the SyntaxWarning of the lexer, and the SyntaxError that a filter makes of it."""

import _tokenize
import warnings

SOURCES = (
    "f'\\{x}'\n", "f'''\n\\}}'''\n", "rf'\\{x}'\n", "f'{x:\\{y}}'\n", "f'\\d'\n", "'\\d'\n",
    "f'\\{x}' f'\\{x}'\n", "1if x\n", "0x1for x\n", "0o1and 2\n", "0b1or 2\n", "\n\xe9=1.5is x\n",
    "1jin x\n",
)

for source in SOURCES:
    for extra in (True, False):
        for action in ("default", "error"):
            print(ascii(source), extra, action)
            with warnings.catch_warnings(record=True) as caught:
                warnings.simplefilter(action)
                lines = iter(source.splitlines(True)).__next__
                try:
                    count = len(list(_tokenize.TokenizerIter(lines, extra_tokens=extra)))
                    print("  ", count)
                except SyntaxError as error:
                    print("  ", type(error).__name__, ascii(error.args), error.__context__)
            for item in caught:
                print("  ", item.category.__name__, item.message, item.filename, item.lineno)
