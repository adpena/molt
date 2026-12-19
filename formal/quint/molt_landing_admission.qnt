// One admission decision on a captured base. Each step supplies new evidence.
// Gate names stand for exact test or gate identities, including the cell.
module molt_landing_admission {
  pure val ordinary = Set("format", "try")
  pure val deferred = Set("audit")
  pure val history = Set("retire", "other", "audit")
  pure val universe = ordinary.union(deferred).union(history)
  var owed: Set[str]
  var late: Set[str]
  var passed: Set[str]
  var failed: Set[str]
  var stable: bool

  action init = all {
    owed' = Set("retire"), late' = Set(), passed' = ordinary.union(Set("retire")),
    failed' = Set("audit"), stable' = true,
  }
  action step = {
    nondet red = history.powerset().oneOf()
    nondet arrival = history.powerset().oneOf()
    nondet green = universe.powerset().oneOf()
    nondet failures = universe.powerset().oneOf()
    nondet same = Set(true, false).oneOf()
    all {
      owed' = red, late' = arrival, passed' = green,
      failed' = failures.exclude(green), stable' = same,
    }
  }

  val debt = owed.union(late)
  val required = ordinary.union(debt)
  val complete = stable and required.exclude(passed.union(failed)).size() == 0
  val remaining = required.intersect(failed)
  val greenRun = complete and remaining.size() == 0

  // Counterexample for the former selection. A failure discovered only
  // by promoting a deferred gate can block a complete retirement repair.
  val legacy = greenRun and (owed.size() == 0 or deferred.exclude(passed).size() == 0)
  val repaired = stable and debt.size() > 0 and required.forall(g => passed.contains(g))
  val LegacyProgress = repaired implies legacy

  // Replay promotes even a deferred gate when a verdict names it.
  val selected = ordinary.union(owed)
  val replay = late.exclude(selected)
  val Inv = and {
    greenRun implies (stable and required.forall(g => passed.contains(g))),
    repaired implies greenRun,
    selected.union(replay) == required,
    selected.intersect(replay) == Set(),
    greenRun implies debt.intersect(failed) == Set(),
    greenRun implies deferred.intersect(debt).subseteq(passed),
  }
}
