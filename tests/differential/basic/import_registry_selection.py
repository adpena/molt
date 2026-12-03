"""Public importlib and the builtin's retained registry have distinct lifetimes."""

import importlib
import importlib.machinery
import sys
import types


name = "_molt_test_import_registry_selection"
retained = sys.modules
original = types.ModuleType(name)
shadow = types.ModuleType(name)
assert name not in retained
retained[name] = original

try:
    sys.modules = {name: shadow}
    assert __import__(name) is original
    assert importlib.import_module(name) is shadow

    retained[name] = None
    assert __import__(name) is shadow
    del retained[name]
    assert __import__(name) is shadow

    retained[name] = original
    del sys.modules
    assert __import__(name) is original
    assert not hasattr(sys, "modules")
    try:
        importlib.import_module(name)
    except AttributeError:
        assert not hasattr(sys, "modules")
    else:
        raise AssertionError("public import healed the deleted attribute")
finally:
    sys.modules = retained
    del retained[name]

events = []
marker = ValueError("public registry lookup failure")


class Replacement:
    def get(self, key, *default):
        assert key == name
        events.append(("replacement", len(default)))
        return shadow


class Visible:
    def __init__(self, effect):
        self.effect = effect

    def get(self, key, *default):
        assert key == name
        events.append(("visible", len(default)))
        if self.effect == "replace":
            sys.modules = Replacement()
        elif self.effect == "delete":
            del sys.modules
        else:
            raise marker
        return original


for entry in (importlib.import_module, __import__):
    for effect in ("replace", "delete", "error"):
        events.clear()
        try:
            sys.modules = Visible(effect)
            try:
                result = entry(name)
            except (AttributeError, ValueError) as error:
                if effect == "error":
                    assert error is marker
                else:
                    assert effect == "delete" and sys.version_info >= (3, 13)
                    assert isinstance(error, AttributeError)
            else:
                if sys.version_info >= (3, 13):
                    assert effect == "replace" and result is shadow
                else:
                    assert effect != "error" and result is original
            expected = [("visible", 1)]
            if effect == "replace" and sys.version_info >= (3, 13):
                expected += [("replacement", 0), ("replacement", 1), ("replacement", 0)]
            assert events == expected, events
        finally:
            sys.modules = retained

class Intermediate:
    def get(self, key, *default):
        raise AssertionError("replacement registry outlived its lookup receiver")


class RetiringRegistry:
    def get(self, key, *default):
        assert key == name
        events.append(("retiring", len(default)))
        sys.modules = Intermediate()
        return original

    def __del__(self):
        events.append(("registry.del", 0))
        sys.modules = {name: shadow}


class RetiringObservation:
    def __del__(self):
        events.append(("observation.del", 0))
        sys.modules = {name: original}


class ReplacingObserver:
    def get(self, key, *default):
        assert key == name
        events.append(("observation", len(default)))
        sys.modules = Replacement()
        return RetiringObservation()


class DelegatingRegistry(dict):
    def get(self, key, *default):
        events.append((key, len(default)))
        return retained.get(key, *default)


for entry in (importlib.import_module, __import__):
    try:
        events.clear()
        sys.modules = RetiringRegistry()
        assert entry(name) is (shadow if sys.version_info >= (3, 13) else original)
        assert events == [("retiring", 1), ("registry.del", 0)], events

        events.clear()
        sys.modules = ReplacingObserver()
        result = entry(name)
        if sys.version_info >= (3, 13):
            assert result is shadow
            assert events == [
                ("observation", 1),
                ("replacement", 0),
                ("replacement", 1),
                ("replacement", 0),
                ("observation.del", 0),
            ], events
        else:
            assert isinstance(result, RetiringObservation)
            assert events == [("observation", 1)], events
        del result

        events.clear()
        missing = name + "_absent"
        sys.modules = DelegatingRegistry()
        try:
            entry(missing)
        except ModuleNotFoundError as error:
            assert error.name == missing
        else:
            raise AssertionError("cold lookup should report the missing module")
        assert events[0] == (missing, 1), events
    finally:
        sys.modules = retained

class LockedProbe:
    def get(self, key, *default):
        assert key == name and len(default) == 1
        events.append(("locked probe", len(default)))
        if len(events) == 1:
            return default[0]
        raise marker


class LockedDictProbe(LockedProbe, dict):
    pass


class Loader:
    def create_module(self, spec):
        return None

    def exec_module(self, module):
        assert sys.modules is after and after[name] is module
        assert name not in before
        module.executed = True


class RebindingFinder:
    def find_spec(self, fullname, path, target):
        assert fullname == name and path is None and target is None
        sys.modules = after
        return importlib.machinery.ModuleSpec(fullname, Loader())


for entry in (importlib.import_module, __import__):
    for mapping in (LockedProbe, LockedDictProbe):
        for retained_value in (None, original):
            if entry is __import__ and retained_value is original:
                continue
            events.clear()
            retained[name] = retained_value
            try:
                sys.modules = mapping()
                try:
                    entry(name)
                except ValueError as error:
                    assert error is marker
                else:
                    raise AssertionError("the locked probe did not raise")
                assert events == [("locked probe", 1), ("locked probe", 1)], events
            finally:
                sys.modules = retained
                del retained[name]

    before, after = {}, {}
    meta_path = sys.meta_path
    try:
        sys.modules = before
        sys.meta_path = [RebindingFinder()]
        result = entry(name)
        assert result is after[name] and result.executed
        assert name not in before and name not in retained
    finally:
        sys.meta_path = meta_path
        sys.modules = retained

busy = types.ModuleType(name)
busy.__spec__ = types.SimpleNamespace(_initializing=True)


class VanishingBusy(dict):
    def get(self, key, *default):
        assert key == name and len(default) == 1
        events.append(("busy", len(default)))
        if len(events) == 1:
            return busy
        if len(events) == 2:
            return default[0]
        raise marker


class SecondProbe:
    def __init__(self, value):
        self.value = value

    def get(self, key, *default):
        assert key == name and len(default) == 1
        events.append(("second probe", 1))
        return default[0] if len(events) == 1 else self.value


class RegistryCustody:
    def __del__(self):
        events.append(("displaced registry", 0))


class CustodyLoader(Loader):
    def exec_module(self, module):
        assert sys.modules is after and after[name] is module
        assert events == [("displaced registry", 0)], events
        module.executed = True


class CustodyFinder:
    def find_spec(self, fullname, path, target):
        assert fullname == name and path is None and target is None
        sys.modules = after
        assert events == [("displaced registry", 0)], events
        return importlib.machinery.ModuleSpec(fullname, CustodyLoader())


for entry in (importlib.import_module, __import__):
    meta_path = sys.meta_path
    try:
        events.clear()
        sys.meta_path = []
        sys.modules = VanishingBusy()
        try:
            entry(name)
        except ModuleNotFoundError as error:
            assert sys.version_info < (3, 15) and error.name == name
            assert events == [("busy", 1)] * 2, events
        except ValueError as error:
            assert sys.version_info >= (3, 15) and error is marker
            assert events == [("busy", 1)] * 3, events
        else:
            raise AssertionError("an initializing observation vanished")

        for second in (shadow, None):
            events.clear()
            sys.modules = SecondProbe(second)
            try:
                assert entry(name) is shadow and second is shadow
            except ModuleNotFoundError as error:
                assert second is None and error.name == name
            assert events == [("second probe", 1)] * 2, events

        events.clear()
        after = {}
        sys.modules = {"_custody_witness": RegistryCustody()}
        sys.meta_path = [CustodyFinder()]
        result = entry(name)
        assert result is after[name] and result.executed
    finally:
        sys.meta_path = meta_path
        sys.modules = retained

print("import registry selection matched")
