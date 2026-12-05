def run(mode):
    dst = bytearray(b"A")
    events = []
    failure = LookupError("hint")
    ex = LookupError("iterable")
    class Item:
        def __index__(self):
            events.append("index")
            if mode == "item_fault":
                raise ValueError("convert")
            return 66
    class Cursor:
        i = 0
        def __iter__(self):
            events.append("cursor.iter")
            return self
        def __length_hint__(self):
            events.append("cursor.hint")
            raise AssertionError("wrong object")
        def __next__(self):
            events.append("next" + str(self.i))
            self.i += 1
            if self.i == 1:
                return Item()
            if mode == "next_fault":
                raise ex
            raise StopIteration
    class Iterable:
        def __iter__(self):
            events.append("source.iter")
            if mode == "iter_fault":
                raise ex
            return Cursor()
        def __len__(self):
            events.append("source.len")
            if mode in ("len_value", "len_value_borrowed"):
                return 1
            if mode == "len_lookup":
                raise failure
            if mode == "len_negative":
                return -1
            raise TypeError("fallback")
        def __length_hint__(self):
            events.append("source.hint")
            if mode == "hint_lookup":
                raise failure
            if mode == "hint_negative":
                return -1
            if mode == "hint_notimpl":
                return NotImplemented
            if mode == "hint_bad":
                return "x"
            if mode == "hint_mutate":
                dst.append(88)
            return 1
    source = Cursor() if mode == "self_cursor" else Iterable()
    if mode == "self_cursor":
        def actual_hint(self):
            events.append("cursor.hint")
            return 1
        Cursor.__length_hint__ = actual_hint
    view = memoryview(dst) if mode == "len_value_borrowed" else None
    try:
        dst.extend(source)
    except Exception as e:
        result = "hint-id" if e is failure else "source-id" if e is ex else type(e).__name__
    else:
        result = "ok"
    if view is not None:
        assert bytes(view) == b"A"
        view.release()
    return result, bytes(dst).decode("ascii"), events

expected = {
    "len_value": ("ok", "AB", ["source.iter","source.len","next0","index","next1"]),
    "len_value_borrowed": ("BufferError","A", ["source.iter","source.len","next0","index","next1"]),
    "len_lookup": ("hint-id","A",["source.iter","source.len"]),
    "len_negative": ("ValueError","A",["source.iter","source.len"]),
    "hint_lookup": ("hint-id","A",["source.iter","source.len","source.hint"]),
    "hint_negative": ("ValueError","A",["source.iter","source.len","source.hint"]),
    "hint_bad": ("TypeError","A",["source.iter","source.len","source.hint"]),
    "hint_notimpl": ("ok","AB",["source.iter","source.len","source.hint","next0","index","next1"]),
    "hint_mutate": ("ok","AXB",["source.iter","source.len","source.hint","next0","index","next1"]),
    "item_fault": ("ValueError","A",["source.iter","source.len","source.hint","next0","index"]),
    "next_fault": ("source-id","A",["source.iter","source.len","source.hint","next0","index","next1"]),
    "iter_fault": ("source-id","A",["source.iter"]),
    "self_cursor": ("ok","AB",["cursor.iter","cursor.hint","next0","index","next1"]),
}
for mode, oracle in expected.items():
    got=run(mode)
    assert got == oracle, (mode,got,oracle)
    print(mode,*got)
