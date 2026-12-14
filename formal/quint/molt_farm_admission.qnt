// Two writers with reserved slot filesystems. One tick is the priority
// head start. Progress requires a live poller and finite holders.
module molt_farm_admission {
  pure val post = 0
  pure val landing = 1
  pure val writers = Set(post, landing)
  pure val device = 8
  pure val store = 2
  pure val reserve = 2
  pure val limit = 2

  var tick: int
  var pending: Set[int]
  var running: Set[int]
  var used: int -> int
  var overtaken: bool

  action init = all {
    tick' = 0, pending' = Set(post), running' = Set(),
    used' = writers.mapBy(job => 0), overtaken' = false
  }

  // A landing that arrives after the priority window cannot suppress post.
  pure def priority(arrival: int, rank: int): int = arrival + rank
  val contenders = if (priority(tick, 0) <= priority(0, 1) or not(pending.contains(post)))
    pending.union(Set(landing)) else pending

  action dispatch = {
    nondet job = contenders.oneOf()
    all {
      not(running.contains(job)),
      running.size() < writers.size(),
      pending' = pending.exclude(Set(job)),
      running' = running.union(Set(job)),
      used' = used,
      overtaken' = (overtaken or (job == landing and pending.contains(post) and tick > 1)),
      tick' = tick + 1
    }
  }

  action write = {
    nondet job = running.oneOf()
    all {
      used.get(job) < limit,
      used' = used.set(job, used.get(job) + 1),
      tick' = tick + 1, pending' = pending, running' = running, overtaken' = overtaken
    }
  }

  // The owner closes on normal completion or on a full slot.
  action release = {
    nondet job = running.oneOf()
    all {
      running' = running.exclude(Set(job)), used' = used.set(job, 0),
      tick' = tick + 1, pending' = pending, overtaken' = overtaken
    }
  }

  action step = any { dispatch, write, release }

  val Inv = and {
    store + reserve + writers.size() * limit <= device,
    writers.forall(job => used.get(job) >= 0 and used.get(job) <= limit),
    writers.exclude(running).forall(job => used.get(job) == 0),
    not(overtaken),
    (pending.contains(post) and tick > 1) implies not(contenders.contains(landing))
  }
}
