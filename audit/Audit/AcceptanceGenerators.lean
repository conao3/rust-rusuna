import Audit.Generators

open Plausible model

instance : Arbitrary Table := ⟨do
  let table ← genTable "t" "u"
  let body ← genBody
  pure { table with body }⟩
instance : Shrinkable Table := ⟨fun _ => []⟩

instance : Arbitrary Order := ⟨do
  pure { field := (← genOf ["a", "b", "c", "missing"]), direction := (← Arbitrary.arbitrary) }⟩
instance : Shrinkable Order := ⟨fun _ => []⟩
