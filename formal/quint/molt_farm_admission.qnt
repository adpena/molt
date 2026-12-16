// Two numbered writers that may overlap, delayed growth and a collector.
// A writer is admitted now and writes its declared growth later, one unit
// per step, so free space at admission overstates the room a peer leaves.
// One tick is the priority head start. Model bounded overtaking separately
// from eventual service, which requires a live poller and finite holders.
// Assumption: declared growth bounds what a run writes (proof_build_gb).
// Target-free work takes no numbered slot and is outside this accounting.
module molt_farm_admission {
  pure val post = 0
  pure val landing = 1
  pure val writers = Set(post, landing)
  pure val capacity = 6
  pure val floor = 2
  pure def growth(job: int): int = 2

  var tick: int
  var pending: Set[int]
  var running: Set[int]
  // Declared growth a running writer has not written yet.
  var owed: int -> int
  var free: int
  var overtaken: bool

  pure def sumOwed(jobs: Set[int], debt: int -> int): int =
    jobs.fold(0, (total, job) => total + debt.get(job))
  val committed = sumOwed(running, owed)

  action init = all {
    tick' = 0, pending' = Set(post), running' = Set(),
    owed' = writers.mapBy(job => 0), free' = capacity, overtaken' = false
  }

  // A landing that arrives after the priority window cannot suppress post.
  pure def cost(job: int): int = if (job == post) 3 else 1
  pure def priority(arrival: int, rank: int, job: int): int = arrival + rank + cost(job)
  pure val window = 1 + cost(post) - cost(landing)
  val contenders = if (priority(tick, 0, landing) < priority(0, 1, post) or not(pending.contains(post)))
    pending.union(Set(landing)) else pending

  // tools/trunk_loop.py _acquire_worker_slot: a lone writer may proceed to
  // collection; an overlapping one needs the floor plus its own growth
  // beyond every busy slot's declared growth.
  action dispatch = {
    nondet job = contenders.oneOf()
    all {
      not(running.contains(job)),
      running.size() == 0 or free - committed >= floor + growth(job),
      pending' = pending.exclude(Set(job)),
      running' = running.union(Set(job)),
      owed' = owed.set(job, growth(job)),
      free' = free,
      overtaken' = (overtaken or (job == landing and pending.contains(post) and tick >= window)),
      tick' = tick + 1
    }
  }

  // Cargo writes part of the declared growth after admission.
  action write = {
    nondet job = running.oneOf()
    all {
      owed.get(job) > 0, free > 0,
      owed' = owed.set(job, owed.get(job) - 1), free' = free - 1,
      tick' = tick + 1, pending' = pending, running' = running, overtaken' = overtaken
    }
  }

  // The reservation dies with the run's slot lock; written bytes remain.
  action release = {
    nondet job = running.oneOf()
    all {
      running' = running.exclude(Set(job)), owed' = owed.set(job, 0), free' = free,
      tick' = tick + 1, pending' = pending, overtaken' = overtaken
    }
  }

  // No worker lock or disk floor is required to run the collector.
  action reclaim = all {
    running.size() == 0, free < capacity, free' = capacity,
    running' = running, owed' = owed, pending' = pending,
    tick' = tick + 1, overtaken' = overtaken
  }

  action step = any { dispatch, write, release, reclaim }

  // Free space never falls below the floor once declared growth is written,
  // while writers overlap. A lone writer is exempt so it can reach collection.
  val Inv = and {
    running.size() >= 2 implies free - committed >= floor,
    not(overtaken),
    (pending.contains(post) and tick >= window) implies not(contenders.contains(landing)),
    committed >= 0
  }
}
