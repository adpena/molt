// Async generator awaitable custody across one internal suspension.
// Python values, callbacks and errors stay in the executable Lean spec.
// The independent histories below are ghost state for ownership assertions.
module molt_async_generator_custody {
  pure val ids = Set(0, 1)
  pure val none = -1
  var owner: int
  var spent: Set[int]
  var admitted: Set[int]
  var refused: Set[int]
  var returned: Set[int]

  action init = all {
    owner' = none,
    spent' = Set(),
    admitted' = Set(),
    refused' = Set(),
    returned' = Set(),
  }

  action poll(id: int): bool = all {
    ids.contains(id),
    if (spent.contains(id)) {
      all {
        owner' = owner,
        spent' = spent,
        admitted' = admitted,
        refused' = refused,
        returned' = returned,
      }
    } else if (owner == none) {
      all {
        owner' = id,
        spent' = spent,
        admitted' = admitted.union(Set(id)),
        refused' = refused,
        returned' = returned,
      }
    } else if (owner == id) {
      all {
        owner' = none,
        spent' = spent.union(Set(id)),
        admitted' = admitted,
        refused' = refused,
        returned' = returned.union(Set(id)),
      }
    } else {
      // The refused competitor is consumed; the owner is untouched.
      all {
        owner' = owner,
        spent' = spent.union(Set(id)),
        admitted' = admitted,
        refused' = refused.union(Set(id)),
        returned' = returned,
      }
    },
  }

  action step = {
    nondet id = ids.oneOf()
    poll(id)
  }

  // Fixed trace shared with the CPython custody witness: park owner,
  // refuse rival, complete owner, and prove rival reuse still stutters.
  action contendedStep =
    if (not(admitted.contains(0))) poll(0)
    else if (not(refused.contains(1))) poll(1)
    else if (owner == 0) poll(0)
    else poll(1)

  val Inv = all {
    returned.subseteq(admitted),
    admitted.intersect(refused) == Set(),
    spent == returned.union(refused),
    spent.subseteq(ids),
    admitted.subseteq(ids),
    admitted.exclude(returned) == (if (owner == none) Set() else Set(owner)),
    not(spent.contains(owner)),
  }
}
