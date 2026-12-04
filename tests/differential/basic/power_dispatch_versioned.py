events = []
failure = ValueError("power callback")
modulus = object()
accepted = object()


class Base:
    def __pow__(self, other, *args):
        events.append(("left", len(args), bool(args) and args[0] is modulus))
        return NotImplemented


class Right(Base):
    def __rpow__(self, other, *args):
        events.append(("right", len(args), bool(args) and args[0] is modulus))
        return accepted


class Raises:
    def __rpow__(self, other, *args):
        events.append(("raises", len(args), bool(args) and args[0] is modulus))
        raise failure


class OwnSlotModulus:
    def __pow__(self, other, *args):
        events.append(("unexpected: modulus __pow__", len(args), False))
        return accepted


def observe(left, right, third):
    events.clear()
    try:
        outcome = "same return" if pow(left, right, third) is accepted else "wrong return"
    except TypeError:
        outcome = "unsupported"
    except ValueError as caught:
        outcome = "same exception" if caught is failure else "wrong exception"
    print(outcome, events)


observe(Base(), Right(), None)
observe(Base(), Right(), modulus)
observe(Base(), Raises(), modulus)
observe(Base(), Base(), OwnSlotModulus())
