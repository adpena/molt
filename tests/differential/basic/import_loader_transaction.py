import importlib
import importlib.machinery
import sys
import types
import warnings

warnings.simplefilter("ignore", ImportWarning)
warnings.simplefilter("ignore", DeprecationWarning)


class Loader:
    def __init__(self, log, key, offers_create):
        self.log = log
        self.key = key
        self.offers_create = offers_create

    def __getattribute__(self, name):
        if name == "create_module" and not self.offers_create:
            raise AttributeError(name)
        if name in ("exec_module", "load_module"):
            self.log.append(name + (":published" if self.key in sys.modules else ":not-published"))
        return object.__getattribute__(self, name)

    def create_module(self, spec):
        self.log.append("create")
        return None

    def load_module(self, name):
        self.log.append("legacy")
        result = types.ModuleType(name)
        result.mark = "legacy"
        sys.modules[name] = result
        return result


class Modern(Loader):
    def exec_module(self, mod):
        self.log.append("exec")
        mod.mark = "modern"


class Finder:
    def __init__(self, name, loader):
        self.name, self.loader = name, loader

    def find_spec(self, fullname, path=None, target=None):
        if fullname == self.name:
            self.loader.log.append("find")
            return importlib.machinery.ModuleSpec(fullname, self.loader)
        return None


def observe(is_reload, is_modern, offers_create):
    key = "_molt_reference_loader_admission"
    assert key not in sys.modules
    log = []
    ld = (Modern if is_modern else Loader)(log, key, offers_create)
    finder = Finder(key, ld)
    sys.meta_path.insert(0, finder)
    kept = None
    if is_reload:
        kept = types.ModuleType(key)
        kept.mark = "preexisting"
        sys.modules[key] = kept
    try:
        try:
            mod = importlib.reload(kept) if is_reload else importlib.import_module(key)
        except (AttributeError, ImportError) as error:
            status = type(error).__name__
        else:
            status = getattr(mod, "mark")
        current = sys.modules.get(key)
        return (log, status, "missing" if current is None else current.mark, kept is not None and current is kept)
    finally:
        sys.meta_path.remove(finder)
        sys.modules.pop(key, None)

for is_reload in (False, True):
    for is_modern in (False, True):
        for offers_create in (False, True):
            print(is_reload, is_modern, offers_create, observe(is_reload, is_modern, offers_create))
