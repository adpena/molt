// HF-938: a negative filesystem observation can change the identity of a
// child even when both module source files remain unchanged. Two search
// portions, no custom import hooks, and one child. See PEP 420.
module molt_discovery_premises {
  type World = { earlyInit: bool, lateInit: bool, earlyChild: bool, lateChild: bool }

  var fs: World
  var premise: World
  var cached: int

  // -1 is absent, 0 is the earlier child, 1 the later child.
  // The first regular package wins, discarding namespace portions.
  pure def fresh(w: World): int =
    if (w.earlyInit) (if (w.earlyChild) 0 else -1)
    else if (w.lateInit) (if (w.lateChild) 1 else -1)
    else if (w.earlyChild) 0
    else if (w.lateChild) 1
    else -1

  pure val initial = { earlyInit: false, lateInit: false, earlyChild: true, lateChild: false }
  pure val shadow = { earlyInit: false, lateInit: true, earlyChild: true, lateChild: false }
  pure val missing = { earlyInit: false, lateInit: false, earlyChild: false, lateChild: false }
  pure val bothChildren = { earlyInit: false, lateInit: false, earlyChild: true, lateChild: true }
  pure val lateWinner = { earlyInit: false, lateInit: true, earlyChild: true, lateChild: true }

  action init = all {
    fs' = initial,
    premise' = initial,
    cached' = 0,
  }

  action query(nextFs: World): bool = all {
    fs' = nextFs,
    premise' = nextFs,
    cached' = if (premise == nextFs) cached else fresh(nextFs),
  }

  action step = {
    nondet a = Set(true, false).oneOf()
    nondet b = Set(true, false).oneOf()
    nondet c = Set(true, false).oneOf()
    nondet d = Set(true, false).oneOf()
    query({ earlyInit: a, lateInit: b, earlyChild: c, lateChild: d })
  }

  val Inv = all {
    premise == fs,
    cached == fresh(fs),
    // Omitting the absent initializer premise retains a stale positive hit.
    fresh(initial) == 0,
    fresh(shadow) == -1,
    // Retaining a negative lookup after a child is created is also stale.
    fresh(missing) == -1,
    // Comparing only the existence of the child misses an identity change.
    fresh(bothChildren) == 0,
    fresh(lateWinner) == 1,
  }

  run precedenceAndNegativeLookupTest =
    init
      .then(query(shadow)).expect(cached == -1)
      .then(query(initial)).expect(cached == 0)
      .then(query(missing)).expect(cached == -1)
      .then(query(bothChildren)).expect(cached == 0)
      .then(query(lateWinner)).expect(cached == 1)
}
