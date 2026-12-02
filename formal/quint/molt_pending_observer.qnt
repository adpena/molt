// Finite custody of a foreign pending-call queue, not Python exception semantics.
// Publication may race native detachment; only an attached main thread at an
// eligible safepoint consumes. This is a bounded safety model, not fairness.
module molt_pending_observer {
  type Actor = Main | Foreign
  type Site = Plain | Marked | Backedge
  type Publisher = Idle | Active | Returned
  type State = {
    attached: bool,
    publisher: Publisher,
    queue: List[int],
    completed: List[int],
    nextId: int,
    rejected: int,
    unauthorized: bool
  }

  pure val Capacity = 2
  pure val MaxIssued = 4
  var s: State

  pure def admitted(attached: bool, actor: Actor, site: Site): bool =
    attached and actor == Main and site != Plain

  action init = s' = {
    attached: true,
    publisher: Idle,
    queue: List(),
    completed: List(),
    nextId: 0,
    rejected: 0,
    unauthorized: false
  }

  action spawn = all {
    s.attached,
    s.publisher == Idle,
    s' = { ...s, publisher: Active }
  }

  action detach = all {
    s.attached,
    s.publisher != Idle,
    s' = { ...s, attached: false }
  }

  action publish = all {
    s.publisher == Active,
    s.queue.length() < Capacity,
    s.nextId < MaxIssued,
    s' = { ...s, publisher: Returned,
      queue: s.queue.append(s.nextId), nextId: s.nextId + 1 }
  }

  action rejectFull = all {
    s.publisher == Active,
    s.queue.length() == Capacity,
    s.rejected < 2,
    s' = { ...s, publisher: Returned, rejected: s.rejected + 1 }
  }

  action restoreAfterJoin = all {
    not(s.attached),
    s.publisher == Returned,
    s' = { ...s, attached: true, publisher: Idle }
  }

  // Nothing about the payload is necessary for exactly-once representation.
  // Callers cannot consume on a plain observer or an unattached/foreign path.
  action observe(actor: Actor, site: Site): bool =
    if (admitted(s.attached, actor, site) and s.queue.length() > 0)
      s' = { ...s, queue: s.queue.tail(), completed: s.completed.append(s.queue.head()),
        unauthorized: s.unauthorized or not(admitted(s.attached, actor, site)) }
    else s' = s

  action step = any {
    spawn,
    detach,
    publish,
    rejectFull,
    restoreAfterJoin,
    observe(Main, Plain),
    observe(Main, Marked),
    observe(Main, Backedge),
    observe(Foreign, Backedge),
    s' = s
  }

  val Inv = all {
    not(s.unauthorized),
    s.queue.length() <= Capacity,
    not(s.attached) implies s.publisher != Idle,
    s.completed.length() + s.queue.length() == s.nextId,
    range(0, s.nextId).indices().forall(i =>
      if (i < s.completed.length()) s.completed[i] == i
      else s.queue[i - s.completed.length()] == i)
  }

  run detachedPublisherAndPlainObserverTest =
    init.then(spawn).then(detach).then(publish)
      .expect(s.queue == List(0))
      .then(observe(Main, Backedge)).expect(s.queue == List(0))
      .then(restoreAfterJoin)
      .then(observe(Foreign, Backedge)).expect(s.queue == List(0))
      .then(observe(Main, Plain)).expect(s.queue == List(0))
      .then(observe(Main, Marked)).expect(s.completed == List(0))
      .then(observe(Main, Backedge)).expect(s.completed == List(0))

  run publisherMayFinishBeforeDetachTest =
    init.then(spawn).then(publish).then(detach).then(restoreAfterJoin)
      .then(spawn).then(detach).then(publish).then(restoreAfterJoin)
      .then(spawn).then(detach).then(rejectFull).then(restoreAfterJoin)
      .expect(s.queue == List(0, 1) and s.rejected == 1)
      .then(observe(Main, Backedge)).expect(s.completed == List(0))
      .then(observe(Main, Backedge)).expect(s.completed == List(0, 1))
      .then(observe(Main, Marked)).expect(s.completed == List(0, 1))
}
