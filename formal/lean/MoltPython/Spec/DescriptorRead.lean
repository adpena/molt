import Lean.Data.Json

/-! Instance read precedence for the generic Python attribute accessor. -/
set_option autoImplicit false

namespace MoltPython.Spec

private inductive DescriptorKind where
  | absent | plain | nondata | setData | deleteData | setOnly | nullGet
  deriving DecidableEq

private def DescriptorKind.parse : String → Except String DescriptorKind
  | "absent" => pure .absent
  | "plain" => pure .plain
  | "nondata" => pure .nondata
  | "set-data" => pure .setData
  | "delete-data" => pure .deleteData
  | "set-only" => pure .setOnly
  | "null-get" => pure .nullGet
  | _ => throw "unknown descriptor kind"

private def DescriptorKind.isReadData : DescriptorKind → Bool
  | .setData | .deleteData => true
  | _ => false

private def DescriptorKind.hasGet : DescriptorKind → Bool
  | .nondata | .setData | .deleteData | .nullGet => true
  | _ => false

private inductive Selection where
  | missing | instance | invoke (label : String) (kind : DescriptorKind)
  | raw (label : String) (kind : DescriptorKind)
  deriving DecidableEq

private def select (kind : DescriptorKind) (label : String) (hasInstance : Bool) : Selection :=
  if kind.isReadData then .invoke label kind
  else if hasInstance then .instance
  else if kind.hasGet then .invoke label kind
  else if kind == .absent then .missing
  else .raw label kind

private theorem data_descriptor_preempts_instance (kind : DescriptorKind)
    (label : String) (present : Bool) (isData : kind.isReadData = true) :
    select kind label present = .invoke label kind := by
  simp [select, isData]

private theorem nondata_never_hides_instance (kind : DescriptorKind)
    (label : String) (notData : kind.isReadData = false) :
    select kind label true = .instance := by
  simp [select, notData]

private def theDefinition (nearest inherited : DescriptorKind) : DescriptorKind × String :=
  if nearest == .absent then (inherited, "base") else (nearest, "nearest")

private theorem nearest_wins_before_descriptor_classification (nearest inherited : DescriptorKind)
    (present : nearest ≠ .absent) : theDefinition nearest inherited = (nearest, "nearest") := by
  simp [theDefinition, present]

private def observedRead (plan : Selection) (fallback : Bool) (action : String) : Lean.Json :=
  let ret (value : String) := Lean.toJson ["return", value]
  let err (name : String) := Lean.toJson ["raise", name]
  let noGet (events : Array Lean.Json) :=
    if fallback then (events.push (Lean.Json.arr #[Lean.toJson "fallback", Lean.toJson "x",
      Lean.toJson true]), ret "fallback")
    else (events, err "AttributeError")
  let (events, result) :=
    match plan with
    | .missing => noGet #[]
    | .instance => (#[], ret "instance")
    | .raw label kind =>
      (#[], ret ((if kind == .plain then "plain-" else "raw-") ++ label))
    | .invoke label kind =>
      if kind == .nullGet then (#[], err "TypeError")
      else
        let seen := #[Lean.Json.arr #[Lean.toJson "get", Lean.toJson label,
          Lean.toJson true, Lean.toJson true]]
        if action == "missing" then noGet seen
        else if action == "fail" then (seen, err "RuntimeError")
        else (seen, ret ("descriptor-" ++ label))
  Lean.Json.arr #[Lean.Json.arr events, result]

private def classSelect (metaKind localClass : DescriptorKind) (label : String) : Selection :=
  if metaKind.isReadData then .invoke "meta" metaKind
  else if localClass != .absent then select localClass label false
  else select metaKind "meta" false

private theorem metaclass_data_preempts_class (metaKind localClass : DescriptorKind)
    (label : String) (isData : metaKind.isReadData = true) :
    classSelect metaKind localClass label = .invoke "meta" metaKind := by
  simp [classSelect, isData]

private theorem class_definition_preempts_nondata_metaclass (metaKind localClass : DescriptorKind)
    (label : String) (notData : metaKind.isReadData = false) (present : localClass ≠ .absent) :
    classSelect metaKind localClass label = select localClass label false := by
  simp [classSelect, notData, present]

private def probe (row : Lean.Json) : Except String Lean.Json := do
  let nearest ← row.getObjValAs? String "nearest" >>= DescriptorKind.parse
  let inherited ← row.getObjValAs? String "inherited" >>= DescriptorKind.parse
  let instancePresent ← row.getObjValAs? Bool "instance"
  let fallback ← row.getObjValAs? Bool "fallback"
  let action ← row.getObjValAs? String "action"
  if !["return", "missing", "fail"].contains action then throw "unknown getter result"
  let (kind, label) := theDefinition nearest inherited
  let first := observedRead (select kind label instancePresent) fallback action
  let mutation ← row.getObjValAs? String "mutation"
  let next ← match mutation, nearest with
    | "keep", _ => pure none
    | "add-set", .nondata => pure (some DescriptorKind.setData)
    | "drop-set", .setData => pure (some DescriptorKind.nondata)
    | _, _ => throw "unmodeled descriptor mutation"
  return Lean.Json.arr (match next with
    | none => #[first]
    | some current => #[first, observedRead (select current "nearest" instancePresent) fallback action])

def descriptorReadOutputs (inputs : List Lean.Json) : Except String (List Lean.Json) :=
  inputs.mapM probe

private def classProbe (row : Lean.Json) : Except String Lean.Json := do
  let metaKind ← row.getObjValAs? String "meta" >>= DescriptorKind.parse
  let nearest ← row.getObjValAs? String "nearest" >>= DescriptorKind.parse
  let inherited ← row.getObjValAs? String "inherited" >>= DescriptorKind.parse
  let fallback ← row.getObjValAs? Bool "fallback"
  let action ← row.getObjValAs? String "action"
  if !["return", "missing", "fail"].contains action then throw "unknown getter result"
  let (kind, label) := theDefinition nearest inherited
  return observedRead (classSelect metaKind kind label) fallback action

def classDescriptorReadOutputs (inputs : List Lean.Json) : Except String (List Lean.Json) :=
  inputs.mapM classProbe

end MoltPython.Spec
