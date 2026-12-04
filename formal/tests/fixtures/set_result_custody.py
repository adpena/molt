import json
def run():
    log=[]
    class F(frozenset):
        def __iter__(self):
            log.append("iter:frozen-subclass")
            return iter((700,))
    class S(set):
        def __iter__(self):
            log.append("iter:set-subclass")
            return iter((701,))
    class Generic:
        def __iter__(self):
            log.append("iter:generic")
            return iter((700,))

    if sorted(frozenset(Generic())) != [700] or log != ["iter:generic"]:
        raise RuntimeError("the generic iterable positive control did not call __iter__")

    ops={
        "constructor": lambda x: frozenset(x),
        "copy": lambda x: x.copy(),
        "union": lambda x: x.union(),
        "intersection": lambda x: x.intersection(),
        "difference": lambda x: x.difference(),
        "union_self": lambda x: x.union(x),
        "intersection_self": lambda x: x.intersection(x),
        "union_empty_tuple": lambda x: x.union(()),
    }
    results=[]
    for kind, cls in (("frozen",frozenset),("frozen_sub",F),("set",set),("set_sub",S)):
        if kind in ("frozen_sub", "set_sub"):
            log.clear()
            # Invoke the real override; the method cases below deliberately
            # bypass it, not because the class failed to install it.
            expected_log, expected_value = (("iter:frozen-subclass",700) if kind=="frozen_sub"
                                            else ("iter:set-subclass",701))
            if list(cls()) != [expected_value] or log != [expected_log]:
                raise RuntimeError("the subclass iterator positive control was not active")
        for nonempty in (False,True):
            x=cls((17,23) if nonempty else ())
            for name,fn in ops.items():
                log.clear()
                y=fn(x)
                # Inspect exact base result membership without calling arbitrary iterators.
                contents=list(frozenset.__iter__(y) if isinstance(y,frozenset) else set.__iter__(y))
                results.append([kind,nonempty,name,{"base":type(y).__name__,"same":y is x,
                                "contents":sorted(contents),"callbacks":list(log)}])
    return results
if __name__=="__main__":
    print(json.dumps(run(),separators=(",",":")))
