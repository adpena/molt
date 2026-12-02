// Finite custody model for the daemon's shared resident archive generations.
// This is not the disk cache's content-addressed build model.
module molt_resident_archive {
  pure val Keys = Set(0, 1, 2, 3)
  pure val Readers = Set(0, 1)
  pure val Generations = 0.to(7)
  pure val Limit = 6

  type Cache = {
    aliases: int -> int,
    bytes: int -> int,
    touched: int -> int,
    tick: int,
    next: int,
  }
  type State = {
    cache: Cache,
    borrowed: int -> int,
    completed: int -> int,
  }

  var state: State

  pure def owners(c: Cache, g: int): int =
    Keys.filter(k => c.aliases.get(k) == g).size()

  pure def charged(c: Cache): int =
    Generations.fold(0, (n, g) =>
      if (owners(c, g) > 0) n + c.bytes.get(g) + owners(c, g) else n)

  pure def detach(c: Cache, k: int): Cache =
    { ...c, aliases: c.aliases.set(k, -1) }

  pure def evict(c: Cache, g: int): Cache =
    { ...c, aliases: Keys.mapBy(k =>
      if (c.aliases.get(k) == g) -1 else c.aliases.get(k)) }

  pure def trimOne(c: Cache): Cache = {
    val oldest = Generations.fold(-1, (best, g) =>
      if (owners(c, g) == 0) best
      else if (best < 0) g
      else if (c.touched.get(g) < c.touched.get(best)) g else best)
    if (charged(c) > Limit) evict(c, oldest) else c
  }

  // A work request introduces at most one new generation; before insertion
  // no more than the four logical keys can own resident generations.
  pure def trim(c: Cache): Cache = trimOne(trimOne(trimOne(trimOne(c))))

  // One atomic publication may name a module and a function alias.
  // This finite model gives those aliases equal unit cost. Omitted key = -1.
  pure def publish(c: Cache, moduleKey: int, proposedFn: int, payload: int): Cache = {
    val fnKey = if (proposedFn == moduleKey) -1 else proposedFn
    val count = (if (moduleKey >= 0) 1 else 0) + (if (fnKey >= 0) 1 else 0)
    val noModule = if (moduleKey >= 0) detach(c, moduleKey) else c
    val cleared = if (fnKey >= 0) detach(noModule, fnKey) else noModule
    val joint = payload + count <= Limit
    val useM = moduleKey >= 0 and (joint or fnKey < 0)
    val useF = fnKey >= 0
    if (count == 0) c
    else if (payload + 1 > Limit) cleared
    else trim({
      ...cleared,
      aliases: Keys.mapBy(k =>
        if ((useM and k == moduleKey) or (useF and k == fnKey)) c.next
        else cleared.aliases.get(k)),
      bytes: cleared.bytes.set(c.next, payload),
      touched: cleared.touched.set(c.next, c.tick),
      tick: c.tick + 1,
      next: c.next + 1,
    })
  }

  pure def touch(c: Cache, generation: int): Cache =
    { ...c, touched: c.touched.set(generation, c.tick), tick: c.tick + 1 }

  pure val Empty: State = {
    cache: {
      aliases: Keys.mapBy(_ => -1),
      bytes: Generations.mapBy(_ => 0),
      touched: Generations.mapBy(_ => 0),
      tick: 0,
      next: 0,
    },
    borrowed: Readers.mapBy(_ => -1),
    completed: Readers.mapBy(_ => -1),
  }

  action init = state' = Empty

  action add(moduleKey: int, fnKey: int, payload: int): bool = all {
    state.cache.next < 8,
    state' = { ...state, cache: publish(state.cache, moduleKey, fnKey, payload) },
  }

  action borrow(key: int, reader: int): bool = all {
    state.borrowed.get(reader) == -1,
    state.cache.aliases.get(key) >= 0,
    val g = state.cache.aliases.get(key)
    state' = {
      ...state, cache: touch(state.cache, g), borrowed: state.borrowed.set(reader, g),
      completed: state.completed.set(reader, -1),
    },
  }

  action finish(reader: int): bool = all {
    state.borrowed.get(reader) >= 0,
    state' = { ...state, borrowed: state.borrowed.set(reader, -1),
      completed: state.completed.set(reader, state.borrowed.get(reader)) },
  }

  action step = any {
    nondet moduleKey = Keys.union(Set(-1)).oneOf()
    nondet fnKey = Keys.union(Set(-1)).oneOf()
    nondet n = Set(1, 2, 3, 5, 6).oneOf()
    add(moduleKey, fnKey, n),
    nondet key = Keys.oneOf()
    nondet reader = Readers.oneOf()
    borrow(key, reader),
    nondet reader = Readers.oneOf()
    finish(reader),
    state' = state,
  }

  val Inv = all {
    charged(state.cache) <= Limit,
    Keys.forall(k => {
      val g = state.cache.aliases.get(k)
      g == -1 or (g >= 0 and g < state.cache.next and state.cache.bytes.get(g) > 0)
    }),
    Readers.forall(r => {
      val borrowed = state.borrowed.get(r)
      val completed = state.completed.get(r)
      (borrowed == -1 or (borrowed < state.cache.next and state.cache.bytes.get(borrowed) > 0))
        and (completed == -1 or (completed < state.cache.next and state.cache.bytes.get(completed) > 0))
    }),
  }

  run aliasAndLeaseTest = init
    .then(add(0, 1, 2))
    .expect(charged(state.cache) == 4)
    .then(borrow(1, 0))
    .then(add(0, -1, 3))
    .expect(state.cache.aliases.get(1) == -1 and state.cache.aliases.get(0) == 1)
    .then(finish(0))
    .expect(state.completed.get(0) == 0)
    .expect(Inv)

  run oversizedReplacementTest = init
    .then(add(0, 1, 2))
    .then(add(0, -1, 6))
    .expect(state.cache.aliases.get(0) == -1 and state.cache.aliases.get(1) == 0)
    .expect(charged(state.cache) == 3)
    .expect(Inv)

  run jointOverflowKeepsFunctionTest = init
    .then(add(0, 1, 5))
    .expect(state.cache.aliases.get(0) == -1 and state.cache.aliases.get(1) == 0)
    .expect(charged(state.cache) == 6)
    .expect(Inv)

  run equalKeysDeduplicateTest = init
    .then(add(0, 0, 5))
    .expect(state.cache.aliases.get(0) == 0)
    .expect(charged(state.cache) == 6)
    .expect(Inv)

  run hitThroughAliasPromotesWholeGenerationTest = init
    .then(add(0, 1, 1))
    .then(add(2, -1, 1))
    .then(borrow(1, 0))
    .then(add(3, -1, 1))
    .expect(state.cache.aliases.get(2) == -1)
    .expect(state.cache.aliases.get(0) == 0 and state.cache.aliases.get(1) == 0)
    .expect(charged(state.cache) == 5)
    .expect(Inv)
}
