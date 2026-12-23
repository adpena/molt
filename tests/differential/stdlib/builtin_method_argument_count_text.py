"""Purpose: a method of a builtin type rejects a wrong number of arguments with
the text of its pinned C parser.

The text depends on the parser, not on the signature: METH_NOARGS and METH_O
name the class, `_PyArg_CheckPositional` names the bare method.
"""


def show(label, function, *arguments):
    try:
        function(*arguments)
    except TypeError as error:
        print(label, len(arguments), error)
    else:
        print(label, len(arguments), "accepted")


# Receiver, methods without arguments, methods that need or limit arguments.
# Every method here has the same parser on 3.12.16 and 3.15.2.
METHODS = (
    ([], 'clear copy reverse', 'append count extend index insert pop remove'),
    ({}, 'clear copy items keys popitem values', 'fromkeys get pop setdefault'),
    (set(), 'clear copy pop', 'add discard isdisjoint issubset issuperset remove symmetric_difference symmetric_difference_update'),
    (frozenset(), 'copy', 'isdisjoint issubset issuperset symmetric_difference'),
    ((), '', 'count index'),
    ("", 'capitalize casefold isalnum isalpha isascii isdecimal isdigit isidentifier islower isnumeric isprintable isspace istitle isupper lower swapcase title upper', 'center format_map join ljust lstrip maketrans partition removeprefix removesuffix rjust rpartition rstrip strip translate zfill'),
    (b"", 'capitalize isalnum isalpha isascii isdigit islower isspace istitle isupper lower swapcase title upper', 'fromhex join lstrip maketrans partition removeprefix removesuffix rpartition rstrip strip'),
    (bytearray(), 'capitalize clear copy isalnum isalpha isascii isdigit islower isspace istitle isupper lower reverse swapcase title upper', 'append extend fromhex insert join lstrip maketrans partition pop remove removeprefix removesuffix rpartition rstrip strip'),
    (0, 'as_integer_ratio bit_count bit_length conjugate is_integer', ''),
    (0.0, 'as_integer_ratio conjugate hex is_integer', 'fromhex'),
    (0j, 'conjugate', ''),
    (range(0), '', 'count index'),
    (slice(0), '', 'indices'),
)
NINE = (None,) * 9

for receiver, without, limited in METHODS:
    kind = type(receiver)
    for name in without.split():
        show(kind.__name__ + "." + name, getattr(receiver, name), None)
        show("descriptor " + name, getattr(kind, name), receiver, None, None)
    for name in limited.split():
        show(kind.__name__ + "." + name, getattr(receiver, name), *NINE)
        show("descriptor " + name, getattr(kind, name), receiver, *NINE)


class Items(list):
    pass


# A bound call names the type of its receiver; a method call names the class
# that declares the method.
items = Items()
bound = items.append
show("bound subclass", bound)
show("declaring class", list.append, items)
for call in (
    lambda: items.append(),
    lambda: items.copy(1),
    lambda: items.insert(1),
    lambda: {}.get(),
    lambda: {}.pop(),
    lambda: {}.setdefault(1, 2, 3),
    lambda: dict.fromkeys(),
    lambda: [].pop(1, 2),
    lambda: bytearray().pop(1, 2),
    lambda: {1}.add(),
    lambda: "".join(),
    lambda: (1).bit_length(2),
):
    show("call", call)
