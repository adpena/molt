// Two competing writers, one shared target, a scratch-only job and a collector.
// One tick is the priority head start. Model bounded overtaking separately
// from eventual service, which requires a live poller and finite holders.
module molt_farm_admission {
  pure val post = 0
  pure val landing = 1
  pure val light = 2
  pure val writers = Set(post, landing)
  pure def floor(job: int): int = if (job == light) 1 else 2

  var tick: int
  var pending: Set[int]
  var running: Set[int]
  var room: int
  var unsafe: bool
  var overtaken: bool

  action init = all {
    tick' = 0, pending' = Set(post, light), running' = Set(),
    room' = 2, unsafe' = false, overtaken' = false
  }

  // A landing that arrives after the priority window cannot suppress post.
  pure val collector = 3
  pure def needs(job: int): int = if (job == collector) 0 else floor(job)
  val canCollect = room >= needs(collector)
  pure def priority(arrival: int, rank: int): int = arrival + rank
  val contenders = if (priority(tick, 0) <= priority(0, 1) or not(pending.contains(post)))
    pending.union(Set(landing)) else pending

  action dispatch = {
    nondet job = contenders.oneOf()
    all {
      not(running.contains(job)),
      job == light or running.intersect(writers).size() == 0,
      room >= needs(job),
      pending' = pending.exclude(Set(job)),
      running' = running.union(Set(job)),
      unsafe' = unsafe or room < floor(job),
      overtaken' = (overtaken or (job == landing and pending.contains(post) and tick > 1)),
      tick' = tick + 1, room' = room - 1
    }
  }

  action release = {
    nondet job = running.oneOf()
    all {
      tick' = tick + 1, pending' = pending, running' = running.exclude(Set(job)),
      room' = room, unsafe' = unsafe, overtaken' = overtaken
    }
  }

  // No worker lock or disk floor is required to run the collector. Successful
  // reclaim makes room, an unsuccessful pass permits no new below-floor work.
  action reclaim = all {
    room < 2, canCollect, room' = 2, running' = running, pending' = pending,
    tick' = tick + 1, unsafe' = unsafe, overtaken' = overtaken
  }

  action step = any { dispatch, release, reclaim }
  val Inv = and {
    running.intersect(writers).size() <= 1,
    not(unsafe), not(overtaken),
    (pending.contains(post) and tick > 1) implies not(contenders.contains(landing)),
    room >= 0, canCollect
  }
}
