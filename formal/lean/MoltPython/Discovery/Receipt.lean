import MoltPython.Discovery.Reachability

/-!
# Executable discovery receipt checker

The trusted input is a complete resolved graph and its roots, not a graph from
the producer of the receipt. A receipt is a topologically ordered derivation
(of reachability, not of the graph itself): a module is a root or names an
earlier module and a real edge. Cycles in the graph are allowed. Cycles in the
support witnesses cannot start themselves. This reference checker uses lists
for transparency; it does not run on Molt's fast path.
-/

namespace MoltPython.Discovery

abbrev Graph := List (Nat × Nat)

structure ReceiptRow where
  node : Nat
  parent : Option Nat
  deriving Repr

def checkRow (roots : List Nat) (edges : Graph) (seen : List Nat)
    (row : ReceiptRow) : Bool :=
  decide (row.node ∉ seen) &&
    match row.parent with
    | none => decide (row.node ∈ roots)
    | some p => decide (p ∈ seen ∧ (p, row.node) ∈ edges)

def readRows (roots : List Nat) (edges : Graph) :
    List Nat → List ReceiptRow → Option (List Nat)
  | seen, [] => some seen
  | seen, row :: rest =>
    if checkRow roots edges seen row then
      readRows roots edges (row.node :: seen) rest
    else none

def checkClosure (roots : List Nat) (edges : Graph) (nodes : List Nat) : Bool :=
  roots.all (fun n => decide (n ∈ nodes)) &&
    edges.all (fun e => decide (e.1 ∈ nodes → e.2 ∈ nodes))

def checkReceipt (roots : List Nat) (edges : Graph) (rows : List ReceiptRow) : Bool :=
  match readRows roots edges [] rows with
  | none => false
  | some nodes => checkClosure roots edges nodes

abbrev GraphReach (roots : List Nat) (edges : Graph) :=
  Reach (fun n => n ∈ roots) (fun u v => (u, v) ∈ edges)

theorem checkRow_sound {roots : List Nat} {edges : Graph} {seen : List Nat}
    {row : ReceiptRow} (hok : checkRow roots edges seen row = true)
    (hseen : ∀ n, n ∈ seen → GraphReach roots edges n) :
    GraphReach roots edges row.node := by
  have hs : (match row.parent with
      | none => decide (row.node ∈ roots)
      | some p => decide (p ∈ seen ∧ (p, row.node) ∈ edges)) = true :=
    (Bool.and_eq_true_iff.mp hok).2
  cases hp : row.parent with
  | none => exact .seed (of_decide_eq_true (by simpa [hp] using hs))
  | some p =>
      have he : p ∈ seen ∧ (p, row.node) ∈ edges :=
        of_decide_eq_true (by simpa [hp] using hs)
      exact .step (hseen p he.1) he.2

theorem readRows_sound {roots : List Nat} {edges : Graph}
    {rows : List ReceiptRow} {seen nodes : List Nat}
    (hok : readRows roots edges seen rows = some nodes)
    (hseen : ∀ n, n ∈ seen → GraphReach roots edges n) :
    ∀ n, n ∈ nodes → GraphReach roots edges n := by
  induction rows generalizing seen with
  | nil =>
      have he : seen = nodes := Option.some.inj hok
      subst nodes
      exact hseen
  | cons row rest ih =>
      by_cases hrow : checkRow roots edges seen row = true
      · have hrest := by simpa [readRows, hrow] using hok
        apply ih hrest
        intro n hn
        rcases List.mem_cons.mp hn with h | h
        · subst n
          exact checkRow_sound hrow hseen
        · exact hseen n h
      · simp [readRows, hrow] at hok

theorem checkedNodes_exact {roots : List Nat} {edges : Graph} {rows : List ReceiptRow}
    {nodes : List Nat} (hr : readRows roots edges [] rows = some nodes)
    (hc : checkClosure roots edges nodes = true) (n : Nat) :
    n ∈ nodes ↔ GraphReach roots edges n := by
  obtain ⟨hroots, hedges⟩ := Bool.and_eq_true_iff.mp hc
  refine replay_iff_fresh ?_ ?_ (readRows_sound hr (by simp)) n
  · intro v hv
    have h := List.all_eq_true.mp hroots v hv
    exact of_decide_eq_true h
  · intro u v hu he
    have h := List.all_eq_true.mp hedges (u, v) he
    exact (of_decide_eq_true h) hu

/-- An accepted receipt names exactly the reachable set in the trusted graph. -/
theorem checkReceipt_sound {roots : List Nat} {edges : Graph} {rows : List ReceiptRow}
    (accepted : checkReceipt roots edges rows = true) :
    ∃ nodes, readRows roots edges [] rows = some nodes ∧
      ∀ n, n ∈ nodes ↔ GraphReach roots edges n := by
  cases h : readRows roots edges [] rows with
  | none => simp [checkReceipt, h] at accepted
  | some nodes =>
      exact ⟨nodes, rfl, checkedNodes_exact h (by simpa [checkReceipt, h] using accepted)⟩

theorem readRows_content {roots : List Nat} {edges : Graph}
    {rows : List ReceiptRow} {seen nodes : List Nat}
    (hr : readRows roots edges seen rows = some nodes) :
    nodes = rows.reverse.map ReceiptRow.node ++ seen := by
  induction rows generalizing seen with
  | nil => simpa using (Option.some.inj hr).symm
  | cons row rest ih =>
      by_cases hrow : checkRow roots edges seen row = true
      · have hrest : readRows roots edges (row.node :: seen) rest = some nodes := by
          simpa [readRows, hrow] using hr
        simpa [List.reverse_cons, List.map_append, List.append_assoc] using ih hrest
      · simp [readRows, hrow] at hr

/-- The receipt itself contains exactly the clean result, not just a subset. -/
theorem checkedReceipt_exact {roots : List Nat} {edges : Graph}
    {rows : List ReceiptRow} (accepted : checkReceipt roots edges rows = true) (n : Nat) :
    n ∈ rows.map ReceiptRow.node ↔ GraphReach roots edges n := by
  obtain ⟨nodes, read, exactNodes⟩ := checkReceipt_sound accepted
  simpa [readRows_content read, List.map_reverse] using exactNodes n

-- A reachable cycle is legal. Reject its unsupported counterpart, missing
-- roots/edges in the result, a duplicate row, and a fictitious parent edge.
private def cycle : Graph := [(0, 1), (1, 0), (1, 2)]
example : checkReceipt [0] cycle [⟨0, none⟩, ⟨1, some 0⟩, ⟨2, some 1⟩] = true := rfl
example : checkReceipt [] cycle [⟨0, some 1⟩, ⟨1, some 0⟩] = false := rfl
example : checkReceipt [0] cycle [] = false := rfl
example : checkReceipt [0] cycle [⟨0, none⟩, ⟨1, some 0⟩] = false := rfl
example : checkReceipt [0] cycle [⟨0, none⟩, ⟨0, none⟩] = false := rfl
example : checkReceipt [0] cycle [⟨0, none⟩, ⟨2, some 0⟩] = false := rfl

end MoltPython.Discovery
