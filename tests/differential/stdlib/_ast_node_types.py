"""Purpose: every `_ast` node type and the constructor protocol of `AST`."""

import _ast
import _warnings
import copy
import sys

# `warnings` needs `re`. A filter makes each warning an exception.
_warnings.filters.insert(0, ("error", None, DeprecationWarning, None, 0))


def attempt(label, action):
    try:
        result = action()
    except (Exception, Warning) as error:
        print(label, type(error).__name__, error)
    else:
        shown = repr(result) if sys.version_info >= (3, 14) else type(result).__name__
        print(label, shown)


print(sorted((name, type(value).__name__) for name, value in vars(_ast.AST).items()))
attempt("new ignores arguments", lambda: type(_ast.AST.__new__(_ast.Name, 1, x=2)))
attempt("new of int", lambda: _ast.AST.__new__(int))
attempt("new of nothing", lambda: _ast.AST.__new__())
# HF-1421 owns the `_molt` names that every compiled module holds.
names = [name for name in vars(_ast) if name[:2] != "__" and name[:5] != "_molt"]
print(len(names), sorted(names))
for name in names:
    value = getattr(_ast, name)
    if not isinstance(value, type):
        if isinstance(value, int):
            print(name, value)
        continue
    print(name, value.__module__, value.__qualname__, value.__mro__)
    for field in ("_fields", "__match_args__", "_attributes", "_field_types", "__doc__"):
        print("   ", field, getattr(value, field, None), field in vars(value))
    print("   ", sorted(k for k, v in vars(value).items() if v is None))

if sys.version_info >= (3, 13):
    print(_ast.Name.__annotations__ is _ast.Name._field_types)
# HF-1420 owns `__weakrefoffset__`.
print(_ast.AST.__flags__ & (1 << 8 | 1 << 10))

attempt("name", lambda: _ast.Name("x"))
attempt("name keyword", lambda: _ast.Name(id="x", lineno=3))
attempt("name twice", lambda: _ast.Name("x", id="y"))
attempt("too many", lambda: _ast.Name("x", _ast.Load(), 3))
attempt("no fields", lambda: _ast.Pass(1))
attempt("unknown", lambda: _ast.Name("x", other=1))
attempt("missing one", lambda: _ast.Attribute(_ast.Name("x")))
if sys.version_info >= (3, 15):
    attempt("missing two", lambda: _ast.BinOp(_ast.Name("x")))
    attempt("missing three", lambda: _ast.BinOp())
else:
    # CPython warns for the absent fields in the order of a set of strings.
    # The first warning ends the call, so its field can be any absent field.
    for absent, action in (
        (("op", "right"), lambda: _ast.BinOp(_ast.Name("x"))),
        (("left", "op", "right"), lambda: _ast.BinOp()),
    ):
        try:
            print("missing", type(action()).__name__)
        except DeprecationWarning as error:
            print("missing", {str(error).replace(repr(name), "a field") for name in absent if repr(name) in str(error)})
attempt("abstract", lambda: _ast.expr())
attempt("base", lambda: _ast.AST())
attempt("lists", lambda: _ast.Module())

name = _ast.Name("x")
call = _ast.Call(name)
function = _ast.FunctionDef("f", _ast.arguments())
# CPython adds the absent fields in the order of a set of strings.
print(sorted(vars(name)), sorted(vars(call)), sorted(vars(function)), function.returns)
if sys.version_info >= (3, 13):
    print(name.ctx is _ast.Name("y").ctx, type(name.ctx))
    print(call.args, call.keywords, call.args is _ast.Call(name).args, function.type_params)
try:
    name.lineno
except AttributeError as error:
    print(error)
name.end_lineno = 4
print(name.end_lineno, _ast.Name.end_lineno)


class Listed(_ast.AST):
    _fields = ("a", "b")


class Typed(_ast.AST):
    _fields = ("a", "b", "c")
    _field_types = {"a": int | None, "b": list[int]}
    a = None


class Named(_ast.Name):
    def __init__(self, value):
        super().__init__(value)
        self.extra = 1


attempt("listed", lambda: vars(Listed(1)))
attempt("typed", lambda: vars(Typed(c=2)))
attempt("typed missing", lambda: vars(Typed()))
attempt("named", lambda: sorted(vars(Named("n"))))


class Text(str):
    def __eq__(self, other):
        raise LookupError("compared")

    __hash__ = str.__hash__


class Broken(_ast.AST):
    _fields = (Text("a"),)


attempt("failing name", lambda: Broken(b=1))

tree = _ast.BinOp(_ast.Name("x"), _ast.Add(), _ast.Constant(1), lineno=1, col_offset=0)
print(tree.__reduce__()[1], sorted(tree.__reduce__()[2]))
for other in (copy.copy(tree), copy.deepcopy(tree)):
    print(type(other), other.left is tree.left, other.left.id, other.right.value, other.lineno)

if sys.version_info >= (3, 14):
    attempt("replace", lambda: vars(copy.replace(tree, lineno=9))["lineno"])
    attempt("replace field", lambda: copy.replace(tree, right=_ast.Constant(2)))
    attempt("replace unknown", lambda: copy.replace(tree, other=2))
    attempt("replace positional", lambda: tree.__replace__(1))
    attempt("replace base", lambda: _ast.AST().__replace__(other=2))

    def without(node, *names):
        for name in names:
            delattr(node, name)
        return node

    def plus():
        return _ast.BinOp(_ast.Name("x"), _ast.Add(), _ast.Name("y"))

    def call():
        return _ast.Call(_ast.Name("f"), [], [])

    class Both(_ast.AST):
        _fields = ("z", "k", "m")
        _attributes = ("k",)
        _field_types = {"z": int, "k": int, "m": int | None}

    for label, action in (
        ("one", lambda: without(plus(), "left").__replace__()),
        ("two", lambda: without(plus(), "op", "left").__replace__()),
        ("two, one given", lambda: without(plus(), "op", "left").__replace__(op=None)),
        ("one and unknown", lambda: without(plus(), "left").__replace__(other=1)),
        ("list", lambda: without(call(), "args", "func").__replace__()),
        ("context", lambda: without(_ast.Name("x"), "ctx").__replace__()),
        ("optional", lambda: _ast.arg("n").__replace__(annotation=plus())),
        ("attribute", lambda: _ast.Pass().__replace__(lineno=3)),
        ("field and attribute", lambda: Both(z=1, k=2).__replace__(z=3)),
    ):
        attempt("replace " + label, lambda action=action: sorted(vars(action())))
    items = [_ast.Constant(value) for value in range(4)]
    for count in range(5):
        print(_ast.List(items[:count]))
    print(_ast.Tuple(tuple(items)))
    nested = _ast.Constant(0)
    for _ in range(5):
        nested = _ast.UnaryOp(_ast.Not(), nested)
    print(nested)
    loop = _ast.Expr(name)
    loop.value = loop
    print(loop)
if sys.version_info >= (3, 15):
    print(_ast._is_abstract(_ast.expr), _ast._is_abstract(_ast.Name), _ast._is_abstract(3))
    print(_ast._is_abstract, _ast._is_abstract.__module__)

match _ast.Name("found"):
    case _ast.Name(id):
        print(id)
