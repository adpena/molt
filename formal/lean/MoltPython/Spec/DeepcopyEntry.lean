import Lean.Data.Json

/- A bounded executable entry semantics for the deepcopy memo boundary.
   A decision to descend/reconstruct is deliberately outside this model. -/
namespace MoltPython.Spec.DeepcopyEntry

inductive Version where
  | py312 | py313 | py314 | py315
  deriving DecidableEq, Repr

inductive ValueKind where
  | builtinAtomic
  | tracedSubclass
  | classWithCustomMetaclass
  deriving DecidableEq, Repr

inductive Memo where
  | absent | override | legacySentinel | error
  deriving DecidableEq, Repr

inductive Event where
  | classHash | get | contains | item | hook
  deriving DecidableEq, Repr

inductive Outcome where
  | same | override | memoError
  deriving DecidableEq, Repr

def hasAtomicAdmission : Version → Bool
  | .py312 | .py313 => false
  | .py314 | .py315 => true

def dispatch (value : ValueKind) : List Event :=
  match value with
  | .tracedSubclass => [.classHash, .hook]
  | _ => []

def memoStart (version : Version) : Event :=
  if version = .py315 then .contains else .get

def memoHitTail (version : Version) : List Event :=
  if version = .py315 then [.item] else []

/-- Observe supplied memo access through the first user hook. Class-hash
    events identify the traced subclass in this bounded reference family. -/
def observe (version : Version) (value : ValueKind) (memo : Memo) :
    Outcome × List Event :=
  let modern := hasAtomicAdmission version
  if modern && (value == .builtinAtomic) then
    (.same, [])
  else
    let admission := if modern && (value == .tracedSubclass) then [.classHash] else []
    let look := admission ++ [memoStart version]
    match memo with
    | .error => (.memoError, look)
    | .override => (.override, look ++ memoHitTail version)
    | .legacySentinel =>
      if version = .py315 then
        (.override, look ++ memoHitTail version)
      else
        (.same, look ++ dispatch value)
    | .absent => (.same, look ++ dispatch value)

theorem modern_builtin_ignores_memo (v : Version) (m : Memo)
    (h : hasAtomicAdmission v = true) : observe v .builtinAtomic m = (.same, []) := by
  cases v <;> cases m <;> simp_all [hasAtomicAdmission, observe]

theorem modern_custom_meta_is_not_builtin (m : Memo) :
    observe .py315 .classWithCustomMetaclass m =
      match m with
      | .absent => (.same, [.contains])
      | .error => (.memoError, [.contains])
      | _ => (.override, [.contains, .item]) := by
  cases m <;> rfl

theorem admitted_subclass_hash_precedes_memo_failure :
    observe .py315 .tracedSubclass .error = (.memoError, [.classHash, .contains]) := rfl


private def eventName : Event → String
  | .classHash => "class_hash"
  | .get => "get"
  | .contains => "contains"
  | .item => "item"
  | .hook => "hook"

inductive ExactHit where
  | keepsMatch | losesMatch | callbackError
  deriving DecidableEq, Repr

/-- Exact dict identity does not forbid a preseeded key from observing
    equality separately during membership and subscription. -/
def exactMemoHit (version : Version) (atomic : Bool) (hit : ExactHit) :
    String × List String :=
  if hasAtomicAdmission version && atomic then
    ("same", [])
  else if (memoHitTail version).isEmpty then
    ("override", ["equal"])
  else
    let status := match hit with
      | .keepsMatch => "override"
      | .losesMatch => "key-error-id"
      | .callbackError => "same-error"
    (status, ["equal", "equal"])

theorem py315_exact_dict_can_lose_hit :
    exactMemoHit .py315 false .losesMatch = ("key-error-id", ["equal", "equal"]) := rfl

theorem py315_atomic_bypasses_exact_dict (hit : ExactHit) :
    exactMemoHit .py315 true hit = ("same", []) := rfl

private def collisionScenario (row : Lean.Json) (version : Version)
    (kind : String) (hit : ExactHit) : Except String Lean.Json := do
  let placement ← row.getObjValAs? String "placement"
  if !["root", "list-child", "dict-child"].contains placement then
    throw "unsupported deepcopy placement"
  let atomic ← match kind with
    | "exact-integer" => pure true
    | "exact-list" | "hook" => pure false
    | _ => throw "unsupported collision value"
  let (result, trace) := exactMemoHit version atomic hit
  return .arr #[Lean.toJson result, Lean.toJson trace]

private def scenario (row : Lean.Json) : Except String Lean.Json := do
  let ver ← row.getObjValAs? Nat "minor"
  let version ← match ver with
    | 12 => pure Version.py312
    | 13 => pure .py313
    | 14 => pure .py314
    | 15 => pure .py315
    | _ => throw "unsupported deepcopy target version"
  let kind ← row.getObjValAs? String "value"
  let mode ← row.getObjValAs? String "memo"
  if mode == "exact-dict-hit" then return ← collisionScenario row version kind .keepsMatch
  if mode == "exact-dict-lost-hit" then return ← collisionScenario row version kind .losesMatch
  if mode == "exact-dict-second-error" then return ← collisionScenario row version kind .callbackError
  let value ← match kind with
    | "builtin-type" => pure ValueKind.builtinAtomic
    | "subclass-instance" => pure .tracedSubclass
    | "custom-class" => pure .classWithCustomMetaclass
    | _ => throw "unsupported deepcopy value"
  let memo ← match mode with
    | "miss" => pure Memo.absent
    | "hit" => pure .override
    | "error" => pure .error
    | "sentinel" =>
      if version == .py315 then throw "target has no legacy sentinel parameter"
      else pure .legacySentinel
    | _ => throw "unsupported deepcopy memo"
  let (out, events) := observe version value memo
  let status := match out with
    | .same => "same"
    | .override => "override"
    | .memoError => "same-error"
  return .arr #[Lean.toJson status, Lean.toJson (events.map eventName)]

def outputs (rows : List Lean.Json) : Except String (List Lean.Json) :=
  rows.mapM scenario

end MoltPython.Spec.DeepcopyEntry
