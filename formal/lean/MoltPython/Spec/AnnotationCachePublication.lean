import Lean.Data.Json
set_option autoImplicit false
namespace AnnotationCachePublication

structure State where
  cache : Option String
  evaluator : Option String
  deriving DecidableEq, Repr

inductive Outcome where
  | dictionary (identity : String)
  | raised (identity : String)
  | invalidResult
  deriving DecidableEq, Repr

inductive Read where
  | cached (identity : String)
  | invoke (evaluator : String)
  | allocateEmpty
  deriving DecidableEq, Repr

def read (state : State) : Read :=
  match state.cache, state.evaluator with
  | some identity, _ => .cached identity
  | none, some evaluator => .invoke evaluator
  | none, none => .allocateEmpty

-- Observe the state after the callback's reentrant effects, not an entry copy.
def publish (live : State) (result : Outcome) : State × Outcome :=
  match result with
  | .dictionary identity => ({live with cache := some identity}, result)
  | _ => (live, result)

theorem successKeepsLiveEvaluator (live : State) (identity : String) :
    (publish live (.dictionary identity)).1.evaluator = live.evaluator := rfl
theorem successPublishesReturnedIdentity (live : State) (identity : String) :
    read (publish live (.dictionary identity)).1 = .cached identity := rfl
theorem exceptionPreservesLiveMutation (live : State) (identity : String) :
    publish live (.raised identity) = (live, .raised identity) := rfl
theorem invalidResultPreservesLiveMutation (live : State) :
    publish live .invalidResult = (live, .invalidResult) := rfl
theorem cacheReadSkipsEvaluator (value : String) (evaluator : Option String) :
    read ⟨some value, evaluator⟩ = .cached value := rfl

def output (entry : State × Outcome) : Lean.Json :=
  let (state, out) := publish entry.1 entry.2
  let observed := match out with
    | .dictionary value => value
    | .raised error => error
    | .invalidResult => "TypeError"
  let next := match read state with
    | .cached value => "cache:" ++ value
    | .invoke evaluator => "invoke:" ++ evaluator
    | .allocateEmpty => "allocate-empty"
  Lean.toJson [observed, next, state.evaluator.getD "none"]

private def token (value : Lean.Json) : Except String String := do
  let value ← value.getStr?
  if value.isEmpty then throw "expected a nonempty identity"
  return value

private def maybeToken (value : Lean.Json) : Except String (Option String) :=
  match value with
  | .null => pure none
  | value => some <$> token value

private def parseOutcome (value : Lean.Json) : Except String Outcome := do
  let kind ← value.getObjValAs? String "kind"
  match kind with
  | "dictionary" => return .dictionary (← token (← value.getObjVal? "identity"))
  | "raised" => return .raised (← token (← value.getObjVal? "identity"))
  | "invalid_result" => pure .invalidResult
  | _ => throw "invalid annotation callback outcome"

def outputs (rows : List Lean.Json) : Except String (List Lean.Json) := do
  rows.mapM fun row => do
    let cache ← maybeToken (← row.getObjVal? "live_cache")
    let evaluator ← maybeToken (← row.getObjVal? "live_evaluator")
    let outcome ← parseOutcome (← row.getObjVal? "outcome")
    return output (⟨cache, evaluator⟩, outcome)

end AnnotationCachePublication
