/-!
Reference semantics for exact mutable lists. The value-only expression
evaluator is a snapshot, not a model of mutable object identity.
-/
namespace MoltPython.Spec

inductive ListItem where
  | int (value : Int)
  | ref (location : Nat)
  deriving DecidableEq, Repr

/-- An append-only identity space. Mutation changes only a location's contents. -/
abbrev ListStore := List (List ListItem)

namespace ListStore

def alloc (heap : ListStore) (items : List ListItem) : Nat × ListStore :=
  (heap.length, heap ++ [items])

def read (heap : ListStore) (location : Nat) : Option (List ListItem) :=
  heap[location]?

def copy (heap : ListStore) (source : Nat) : Option (Nat × ListStore) :=
  (heap.read source).map heap.alloc

def append (heap : ListStore) (location : Nat) (item : ListItem) : Option ListStore :=
  (heap.read location).map fun old => heap.set location (old ++ [item])

theorem read_alloc (heap : ListStore) (items : List ListItem) :
    (heap.alloc items).2.read (heap.alloc items).1 = some items := by
  simp [alloc, read]

theorem copy_fresh (heap : ListStore) (location : Nat) (items : List ListItem)
    (existsAt : heap.read location = some items) :
    (heap.alloc items).1 ≠ location := by
  have h : location < heap.length :=
    List.getElem?_eq_some_iff.mp existsAt |>.choose
  simp [alloc]; omega

theorem copies_keep_references (heap : ListStore) (location : Nat) (items : List ListItem)
    (existsAt : heap.read location = some items) :
    heap.copy location = some (heap.alloc items) ∧
      (heap.alloc items).2.read (heap.alloc items).1 = some items := by
  simp [copy, existsAt, read_alloc]

/-- Publish empty item storage at the same list location. -/
def clear (heap : ListStore) (location : Nat) : Option ListStore :=
  (heap.read location).map fun _ => heap.set location []

theorem clear_observed_by_alias (heap : ListStore) (location : Nat)
    (items : List ListItem) (existsAt : heap.read location = some items) :
    (heap.clear location).bind (·.read location) = some [] := by
  have h : location < heap.length := List.getElem?_eq_some_iff.mp existsAt |>.choose
  rw [clear, existsAt]
  simp [read, h]

theorem append_observed_by_alias (heap : ListStore) (location : Nat)
    (items : List ListItem) (item : ListItem) (existsAt : heap.read location = some items) :
    (heap.append location item).bind (·.read location) = some (items ++ [item]) := by
  have h : location < heap.length :=
    List.getElem?_eq_some_iff.mp existsAt |>.choose
  rw [append, existsAt]
  simp [read, h]

theorem append_does_not_change_other_container (heap : ListStore)
    (location other : Nat) (items : List ListItem) (item : ListItem)
    (existsAt : heap.read location = some items) (different : location ≠ other) :
    (heap.append location item).bind (·.read other) = heap.read other := by
  rw [append, existsAt]
  simp [read, List.getElem?_set_ne different]

end ListStore
end MoltPython.Spec

namespace MoltPython.Spec.ListSliceOwnership

/-- A single victim has no owners except the receiver and selected copy.
    This does not model GC scheduling, resurrection, or multi-victim ordering. -/
def copyOwns (positions : List Nat) (victim : Nat) (copySlice : Bool) : Bool :=
  copySlice && positions.contains victim

theorem selected_copy_owns (positions : List Nat) (victim : Nat)
    (selected : positions.contains victim = true) :
    copyOwns positions victim true = true := by simpa only [copyOwns, Bool.true_and] using selected

theorem excluded_copy_does_not_own (positions : List Nat) (victim : Nat)
    (absent : positions.contains victim = false) :
    copyOwns positions victim true = false := by simpa only [copyOwns, Bool.true_and] using absent

/-- The only modeled finalizer optionally appends after publication. Keep
    both its observed state and its reentrant edit, not a stale snapshot. -/
def releaseLastOwner (published : List String) (append : Bool) :
    List String × List String :=
  (published, if append then published ++ ["callback"] else published)

theorem release_sees_published (published : List String) (append : Bool) :
    (releaseLastOwner published append).1 = published := rfl

theorem release_preserves_reentrant_append (published : List String) :
    (releaseLastOwner published true).2 = published ++ ["callback"] := rfl

end MoltPython.Spec.ListSliceOwnership
