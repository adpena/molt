/- Run from formal/lean after building the project's model library. -/
import Init.System.IO

open System

private def checked (process : IO.Process.SpawnArgs) : IO String := do
  let result ← IO.Process.output process
  unless result.exitCode == 0 do
    throw <| IO.userError s!"{process.cmd} exited {result.exitCode}\n{result.stdout}{result.stderr}"
  return result.stdout

def main (args : List String) : IO Unit := do
  match args with
  | [] => IO.FS.withTempDir fun dir => do
    -- rustc and Lean ship different LLVM libraries on macOS. Run Cargo in
    -- its original environment, then verify in Lake's project environment.
    -- A shared Cargo target can contain a different checkout with older source
    -- timestamps. Build this dependency-free emitter against the current tree.
    let target := (dir / "cargo").toString
    let source ← checked {
      cmd := "cargo"
      env := #[("CARGO_BUILD_BUILD_DIR", some target)]
      args := #["run", "--quiet", "--locked", "--target-dir", target,
        "-p", "molt-codegen-abi", "--example", "boxed_word_terms"] }
    IO.FS.writeFile (dir / "GeneratedBoxedWords.lean") source
    discard <| checked { cmd := "lake", args := #["env", "lean", "--run",
      "checks/RunBoxedWords.lean", dir.toString] }
  | [directory] =>
    let dir : FilePath := directory
    let projectPath := SearchPath.parse ((← IO.getEnv "LEAN_PATH").getD "")
    let verify := fun (args : Array String) => checked {
      cmd := "lean"
      env := #[("LEAN_PATH", some (SearchPath.toString (dir :: projectPath)))]
      args := #["-DwarningAsError=true"] ++ args }
    discard <| verify #[s!"--root={dir}", "-o", (dir / "GeneratedBoxedWords.olean").toString,
      (dir / "GeneratedBoxedWords.lean").toString]
    discard <| verify #["--root=checks", "-o", (dir / "BoxedWords.olean").toString,
      "checks/BoxedWords.lean"]
    discard <| verify #["checks/RequireBoxedWords.lean"]
  | _ => throw <| IO.userError "expected the formal check's temporary directory"
