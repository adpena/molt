// HF-938: bounded model of discovery graph reuse, not artifact hashing.
// Edge (a, b) means a reachable module a enables discovery of b.
// Three vertices bound both closures: each expanding round adds a vertex.
module molt_discovery_replay {
  type Edge = (int, int)
  pure val Nodes = Set(0, 1, 2)
  pure val Edges = Nodes.fold(Set(), (out, a) =>
    out.union(Nodes.map(b => (a, b))))

  var roots: Set[int]
  var edges: Set[Edge]
  var cached: Set[int]

  pure def extend(known: Set[int], graph: Set[Edge]): Set[int] =
    known.union(graph.filter(e => known.contains(e._1)).map(e => e._2))

  pure def close(seeds: Set[int], graph: Set[Edge]): Set[int] =
    extend(extend(extend(seeds, graph), graph), graph)

  // Independent clean oracle: a reachable node has a simple path of length
  // at most two. Do not define the oracle in terms of replay or close.
  pure def fresh(seeds: Set[int], graph: Set[Edge]): Set[int] =
    Nodes.filter(v => seeds.exists(r => or {
      r == v,
      graph.contains((r, v)),
      Nodes.exists(m => graph.contains((r, m)) and graph.contains((m, v))),
    }))

  pure def flipNode(items: Set[int], candidate: int): Set[int] =
    if (items.contains(candidate)) items.exclude(Set(candidate)) else items.union(Set(candidate))

  pure def flipEdge(items: Set[Edge], candidate: Edge): Set[Edge] =
    if (items.contains(candidate)) items.exclude(Set(candidate)) else items.union(Set(candidate))

  // Invalidate from changed roots and changed edge sources along the union of
  // old and new edges. A formerly live cycle cannot seed its own rederivation.
  action edit(nextRoots: Set[int], nextEdges: Set[Edge], changed: int): bool = all {
    roots' = nextRoots,
    edges' = nextEdges,
    cached' = close(nextRoots.union(cached.exclude(close(Set(changed), edges.union(nextEdges)))), nextEdges),
  }

  action init = all {
    roots' = Set(0, 1),
    edges' = Set((0, 1), (1, 0), (1, 2)),
    cached' = Set(0, 1, 2),
  }

  action step = any {
    nondet n = Nodes.oneOf()
    edit(flipNode(roots, n), edges, n),
    nondet e = Edges.oneOf()
    edit(roots, flipEdge(edges, e), e._1),
  }

  val Inv = all {
    cached == fresh(roots, edges),
    replayMutantsDetected,
  }

  // Contract tests pin both failure modes: monotone reuse keeps an unsupported
  // cycle; invalidation with no rederivation drops nodes that still have support.
  val replayMutantsDetected = all {
    close(Set(), Set((0, 1), (1, 0))) == Set(),
    close(Set(0, 1), Set((0, 1), (1, 0))) != fresh(Set(), Set((0, 1), (1, 0))),
    Set(1) != fresh(Set(1), Set((0, 1), (1, 0))),
  }

  run cycleLosesItsLastRootTest =
    init
      .then(edit(Set(1), edges, 0)).expect(cached == Set(0, 1, 2))
      .then(edit(Set(), edges, 1)).expect(cached == Set())
      .then(edit(Set(0), edges, 0)).expect(cached == Set(0, 1, 2))
      .then(edit(roots, Set((1, 0), (1, 2)), 0)).expect(cached == Set(0))
}
