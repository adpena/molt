import Lean.Data.Json
set_option autoImplicit false

namespace MoltPython.Spec.TeeFrontier
open Lean

inductive Side where | leader | peer
  deriving DecidableEq, Repr

structure State where
  cached : Array Nat
  leader : Nat
  peer : Nat
  poll : Nat

inductive Choice where
  | buffered (value : Nat)
  | blocked
  | needsPoll
  deriving DecidableEq, Repr

def choice (values : Array Nat) (index : Nat) (running : Bool) : Choice :=
  match values[index]? with
  | some v => .buffered v
  | none => if running then .blocked else .needsPoll

theorem cache_precedes_guard (values : Array Nat) (i v : Nat)
    (found : values[i]? = some v) :
    choice values i true = .buffered v := by simp [choice, found]

theorem running_frontier_blocks_polling (values : Array Nat) (i : Nat)
    (missing : values[i]? = none) :
    choice values i true = .blocked := by simp [choice, missing]

private def idx (s : State) : Side → Nat
  | .leader => s.leader
  | .peer => s.peer

private def bump (s : State) : Side → State
  | .leader => {s with leader := s.leader + 1}
  | .peer => {s with peer := s.peer + 1}

private def name : Side → String
  | .leader => "leader"
  | .peer => "peer"

private def frontier : Json := toJson ["cannot re-enter the tee iterator"]

private def value (side : Side) (v : Nat) : Json :=
  .arr #[toJson (name side), toJson "value", toJson v]

private def raised (side : Side) (kind : String) (args : Json) (fromSource : Bool) : Json :=
  .arr #[toJson (name side), toJson kind, args, toJson fromSource, toJson false]

private def probe (s : State) (side : Side) : List Json × State :=
  match choice s.cached (idx s side) true with
  | .buffered n => ([.arr #[toJson "cached", toJson n]], bump s side)
  | .blocked =>
    ([.arr #[toJson (if side = .leader then "leader" else "frontier"), frontier]], s)
  | .needsPoll => ([], s)

private def step (warmup : Nat) (recover : Bool) (s : State) (side : Side) :
    List Json × State :=
  let emit := fun (state : State) (n : Nat) (events : List Json) =>
    (events ++ [value side n], bump {state with cached := state.cached.push n} side)
  match choice s.cached (idx s side) false with
  | .buffered n => ([value side n], bump s side)
  | .blocked => ([raised side "RuntimeError" frontier false], s)
  | .needsPoll =>
    let n := s.poll
    let s := {s with poll := n + 1}
    let entries := [Json.arr #[toJson "poll", toJson n]]
    if n = warmup then
      let (cached, s) := probe s .peer
      let (blocked, s) := probe s .peer
      if recover then
        let (nested, s) := probe s .leader
        emit s n (entries ++ cached ++ blocked ++ nested)
      else (entries ++ cached ++ blocked ++ [raised side "RuntimeError" frontier false], s)
    else if n = warmup + 1 then
      (entries ++ [raised side "StopIteration" (.arr #[]) false], s)
    else if n = warmup + 2 then
      (entries ++ [raised side "LookupError" (toJson ["upstream"]) true], s)
    else emit s n entries

private def row (j : Json) : Except String Json := do
  let a ← j.getArr?
  unless a.size = 2 do throw "expected positive warmup and recovery flag"
  let warmup ← a[0]!.getNat?
  unless 0 < warmup && warmup ≤ 176 do throw "outside bounded tee warmup"
  let recover : Bool ← fromJson? a[1]!
  let initial : State := ⟨(List.range warmup).toArray, warmup, warmup - 1, warmup⟩
  let (events, _) := ([Side.leader, .peer, .leader, .peer, .leader, .peer]).foldl
    (fun (out, s) side => let (more, next) := step warmup recover s side
                         (out ++ more, next)) (([] : List Json), initial)
  return toJson events

def requestOutputs (rows : List Json) : Except String (List Json) := rows.mapM row

end MoltPython.Spec.TeeFrontier
