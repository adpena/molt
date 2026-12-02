"""Reference: zero-arg super reads live arg0 then the lexically marked class cell."""
from itertools import product
import json
from types import FunctionType

class Root:
    marker = 'root'

class Anchor(Root):
    def ordinary(receiver, mode):
        if mode == 'deleted':
            del receiver
        elif mode == 'none':
            receiver = None
        elif mode == 'wrong':
            receiver = 42
        return super()

    def captured(receiver, mode):
        def capture():
            return receiver
        if mode == 'deleted':
            del receiver
        elif mode == 'none':
            receiver = None
        elif mode == 'wrong':
            receiver = 42
        return super()

    def keyword(*, receiver):
        return super()

    def variadic(*receivers):
        return super()

def cell(value):
    return (lambda: value).__closure__[0]

def observe(shape, mode, class_state):
    method = getattr(Anchor, shape)
    c = cell(Anchor if class_state != 'nontype' else 7)
    if class_state == 'empty':
        del c.cell_contents
    code = method.__code__
    assert code.co_freevars == ('__class__',)
    if class_state == 'missing':
        code = code.replace(co_freevars=('_unused_class_cell',))
    method = FunctionType(code, method.__globals__, closure=(c,))
    receiver = Anchor()
    try:
        if shape == 'keyword':
            result = method(receiver=receiver)
        elif shape == 'variadic':
            result = method(receiver)
        else:
            result = method(receiver, mode)
        return ['return', result.__thisclass__.__name__, result.__self__ is receiver,
                result.__self__ is None]
    except (TypeError, RuntimeError) as e:
        return [type(e).__name__, str(e)]

def cases():
    yield from product(('ordinary','captured'), ('original','deleted','none','wrong'),
                       ('present','empty','nontype','missing'))
    yield from product(('keyword','variadic'), ('original',), ('present','empty','nontype','missing'))

if __name__ == '__main__':
    print(json.dumps([[p, observe(*p)] for p in cases()], separators=(',',':')))
