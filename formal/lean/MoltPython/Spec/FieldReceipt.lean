import Lean.Data.Json

/-! A dependency-scoped receipt for the inferred-field read path, not writes. -/
set_option autoImplicit false

namespace MoltPython.Spec

private structure Node where
  address : Nat
  birth : Nat
  target : Option Nat
  getattribute : Option Nat
  getattr : Option Nat
  unrelated : Nat
  deriving DecidableEq

private structure Request where
  address : Nat
  birth : Nat
  name : String
  slot : Option Nat
  ordinary : Bool
  mro : List Node
  epoch : Nat

private structure Dependency where
  address : Nat
  birth : Nat
  target : Option Nat
  getattribute : Option Nat
  getattr : Option Nat
  deriving DecidableEq

private structure FieldReceipt where
  address : Nat
  birth : Nat
  name : String
  slot : Nat
  mro : List Dependency
  deriving DecidableEq

private structure Live where
  dictionary : Bool
  words : List (Option Nat)

private def footprint (node : Node) : Dependency :=
  ⟨node.address, node.birth, node.target, node.getattribute, node.getattr⟩

private def PythonFieldSlot (r : Request) : Option Nat :=
  if r.ordinary && (r.mro.findSome? Node.target).isNone &&
     (r.mro.findSome? Node.getattr).isNone &&
     (r.mro.findSome? Node.getattribute == some 0) then r.slot else none

private def mintFieldReceipt (r : Request) : Option FieldReceipt :=
  (PythonFieldSlot r).map fun slot => ⟨r.address,r.birth,r.name,slot,r.mro.map footprint⟩

private def loadField (slot : Nat) (live : Live) : Option Nat :=
  if live.dictionary then none else (live.words[slot]?).join

private def referenceRead (world : Request) (live : Live) : Option Nat :=
  (PythonFieldSlot world).bind (fun slot => loadField slot live)

private def replay (receipt : FieldReceipt) (world : Request) (live : Live) : Option Nat :=
  if mintFieldReceipt world = some receipt then loadField receipt.slot live else none

private theorem receipt_guard_sound (receipt : FieldReceipt) (world : Request)
    (live : Live) (hit : mintFieldReceipt world = some receipt) :
    replay receipt world live = referenceRead world live := by
  cases h : PythonFieldSlot world with
  | none => simp [mintFieldReceipt, h] at hit
  | some slot =>
    have identities := Option.some.inj (show some
      (⟨world.address, world.birth, world.name, slot, world.mro.map footprint⟩ : FieldReceipt)
        = some receipt by simpa [mintFieldReceipt, h] using hit)
    have offset := congrArg FieldReceipt.slot identities
    change slot = receipt.slot at offset
    simp [replay, hit, referenceRead, h, ← offset]

private theorem dictionary_forces_fallback (slot : Nat) (live : Live)
    (occupied : live.dictionary = true) : loadField slot live = none := by
  simp [loadField, occupied]

private def tweakIrrelevant (n : Node) : Node := { n with unrelated := n.unrelated + 1 }

private theorem first_unaffected {α : Type} (nodes : List Node) (lookup : Node → Option α)
    (same : ∀ n, lookup (tweakIrrelevant n) = lookup n) :
    (nodes.map tweakIrrelevant).findSome? lookup = nodes.findSome? lookup := by
  induction nodes with
  | nil => rfl
  | cons first rest ih => simp [List.findSome?, same first, ih]

private theorem ignore_unrelated_name_mutation (w : Request) :
    mintFieldReceipt {w with epoch := w.epoch + 1, mro := w.mro.map tweakIrrelevant} =
      mintFieldReceipt w := by
  have keepTarget := first_unaffected w.mro Node.target (fun _ => rfl)
  have keepGetattribute := first_unaffected w.mro Node.getattribute (fun _ => rfl)
  have keepGetattr := first_unaffected w.mro Node.getattr (fun _ => rfl)
  have keepFootprint : (w.mro.map tweakIrrelevant).map footprint = w.mro.map footprint := by
    rw [List.map_map]
    rfl
  simp [mintFieldReceipt, PythonFieldSlot, keepTarget, keepGetattribute, keepGetattr, keepFootprint]

private def readNode (j : Lean.Json) : Except String Node := do
  return ⟨← j.getObjValAs? Nat "address", ← j.getObjValAs? Nat "birth",
    ← j.getObjValAs? (Option Nat) "target", ← j.getObjValAs? (Option Nat) "getattribute",
    ← j.getObjValAs? (Option Nat) "getattr", ← j.getObjValAs? Nat "unrelated"⟩

private def readRequest (j : Lean.Json) : Except String Request := do
  let rows ← j.getObjValAs? (List Lean.Json) "mro"
  if rows.isEmpty then throw "expected a nonempty MRO"
  let name ← j.getObjValAs? String "name"
  if name.isEmpty then throw "expected a field name"
  return ⟨← j.getObjValAs? Nat "address", ← j.getObjValAs? Nat "birth", name,
    ← j.getObjValAs? (Option Nat) "slot", ← j.getObjValAs? Bool "ordinary",
    ← rows.mapM readNode, ← j.getObjValAs? Nat "epoch"⟩

private def trial (row : Lean.Json) : Except String Lean.Json := do
  let before ← row.getObjVal? "before" >>= readRequest
  let after ← row.getObjVal? "after" >>= readRequest
  let live : Live := ⟨← row.getObjValAs? Bool "dictionary",
    ← row.getObjValAs? (List (Option Nat)) "words"⟩
  let initial := mintFieldReceipt before
  let admitted := match initial with
    | none => false
    | some receipt => decide (mintFieldReceipt after = some receipt)
  let result := initial.bind (fun receipt => replay receipt after live)
  let reference := referenceRead after live
  return Lean.Json.arr #[Lean.toJson initial.isSome, Lean.toJson admitted,
    Lean.toJson (before.epoch == after.epoch && admitted), Lean.toJson result, Lean.toJson reference]

def fieldReceiptOutputs (inputs : List Lean.Json) : Except String (List Lean.Json) :=
  inputs.mapM trial

end MoltPython.Spec
