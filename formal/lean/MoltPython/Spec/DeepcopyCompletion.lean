import Lean.Data.Json

/- Callback custody after deepcopy's entry dispatch. Does not model the
   entry probe, recursive graph construction or hash-table implementation. -/
namespace MoltPython.Spec.DeepcopyCompletion

inductive Phase where
  | tupleAfterChildren | keepAlive
  deriving DecidableEq, Repr

inductive RaisedKind where
  | keyError | keyErrorSubclass | other
  deriving DecidableEq, Repr

abbrev Identity := Nat

structure Raised where
  identity : Identity
  kind : RaisedKind
  deriving DecidableEq, Repr

inductive Decision where
  | keepResult | replace (handled : Raised) | propagate (error : Raised)
  deriving DecidableEq, Repr

/-- The phase owns whether recovery may install a handled exception for work.
    A failed entry probe does not call this function. -/
def recover (phase : Phase) (error : Raised) : Decision :=
  match error.kind with
  | .other => .propagate error
  | .keyError | .keyErrorSubclass =>
    match phase with
    | .tupleAfterChildren => .keepResult
    | .keepAlive => .replace error

inductive Completion where
  | retained
  | replaced (handled : Identity)
  | thrown (exception : Identity) (observedHandled : Option Identity)
  deriving DecidableEq, Repr

/-- The replacement assignment may call Python equality: the original caught
    identity remains handled during that assignment, even if it raises. -/
def complete (decision : Decision) (replacementFailure : Option Identity) : Completion :=
  match decision with
  | .keepResult => .retained
  | .propagate error => .thrown error.identity none
  | .replace handled =>
    match replacementFailure with
    | none => .replaced handled.identity
    | some next => .thrown next (some handled.identity)

theorem non_key_error_propagates_by_identity (phase : Phase) (id : Identity)
    (replacementFailure : Option Identity) :
    complete (recover phase ⟨id, .other⟩) replacementFailure = .thrown id none := rfl

theorem tuple_key_error_has_no_replacement (id : Identity) (kind : RaisedKind)
    (h : kind ≠ .other) (replacementFailure : Option Identity) :
    complete (recover .tupleAfterChildren ⟨id, kind⟩) replacementFailure = .retained := by
  cases kind <;> simp_all [recover, complete]

theorem keep_alive_write_runs_in_exact_handler (id next : Identity) (kind : RaisedKind)
    (h : kind ≠ .other) :
    complete (recover .keepAlive ⟨id, kind⟩) (some next) = .thrown next (some id) := by
  cases kind <;> simp_all [recover, complete]

def receipt (completion : Completion) : Lean.Json :=
  let obj := Lean.Json.mkObj
  match completion with
  | .retained => obj [("outcome", Lean.toJson "retained")]
  | .replaced _ => obj [("outcome", Lean.toJson "replaced")]
  | .thrown error handled =>
    obj [("outcome", Lean.toJson "thrown"), ("error", Lean.toJson error), ("handled", Lean.toJson handled)]

/-- Read and validate one scenario. The selected boundaries have the same
    observable contract across these pinned minors. -/
private def output (row : Lean.Json) : Except String Lean.Json := do
  let minor ← row.getObjValAs? Nat "minor"
  if !([12, 13, 14, 15] : List Nat).contains minor then
    throw "unsupported deepcopy completion minor"
  let phase ← match ← row.getObjValAs? String "phase" with
    | "tuple-post-child" => pure Phase.tupleAfterChildren
    | "keepalive" => pure Phase.keepAlive
    | _ => throw "unknown deepcopy completion phase"
  let kind ← match ← row.getObjValAs? String "error" with
    | "key-error" => pure RaisedKind.keyError
    | "key-error-subclass" => pure RaisedKind.keyErrorSubclass
    | "other" => pure RaisedKind.other
    | _ => throw "unknown deepcopy completion error kind"
  let failWrite ← row.getObjValAs? Bool "fail_write"
  if failWrite && (phase != .keepAlive || kind == .other) then
    throw "only a keepalive KeyError can enter the replacement assignment"
  return receipt (complete (recover phase ⟨11, kind⟩) (if failWrite then some 22 else none))

def outputs (inputs : List Lean.Json) : Except String (List Lean.Json) :=
  inputs.mapM output

end MoltPython.Spec.DeepcopyCompletion
