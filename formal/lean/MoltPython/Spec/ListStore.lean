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
