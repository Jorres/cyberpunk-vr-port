# Building the VR port on this PC (local notes, not in git)

Ignored through `cyberpunk-vr-port-full\.git\info\exclude`, so it never lands in a commit or PR.

## Folders

| What | Where |
|---|---|
| Source of the installed version (0.2.8.5) + our local fixes | `C:\Users\jorres\Tools\src\cvr-0.2.8.5` (branch `local/menu-beam-between-buttons`) |
| Full clone (all tags, remotes `origin` = dariulone, `fork` = Jorres) | `C:\Users\jorres\Tools\src\cyberpunk-vr-port-full` |
| PR worktrees (off upstream 0.3.0) | `C:\Users\jorres\Tools\src\cvr-pr-menu-beam`, `C:\Users\jorres\Tools\src\cvr-pr-camera-hide` |
| Build tree for 0.2.8.5 | `C:\Users\jorres\Tools\build\cvr-0.2.8.5` |
| Built DLL | `C:\Users\jorres\Tools\build\cvr-0.2.8.5\bin\red4ext\plugins\cyberpunkvrport\Release\cyberpunkvrport.dll` |

## Tools

- Rust 1.93.0 (pinned by `rust\rust-toolchain.toml`) via rustup in `C:\Users\jorres\.cargo`. **Not on PATH**: add it per shell.
- VS 2022 Build Tools with its bundled CMake 3.31. The port's own `cargo xtask build` expects **VS 2026**
  (`Visual Studio 18 2026`, hard-coded in `rust\crates\xtask\src\release.rs`), so on this PC CMake is configured by hand
  with the VS 2022 generator. Installing the VS 2026 Build Tools would make `cargo xtask build --config Release` work as is.

Each new PowerShell window first:

```powershell
$env:Path = "$env:USERPROFILE\.cargo\bin;C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\Common7\IDE\CommonExtensions\Microsoft\CMake\CMake\bin;$env:Path"
```

## Everyday: rebuild after a source change (incremental, a few minutes)

```powershell
cmake --build C:\Users\jorres\Tools\build\cvr-0.2.8.5 --config Release --target cyberpunkvrport_stereo --parallel -- -v:minimal
```

Only the plugin DLL is built. The loader `bin\x64\XINPUT9_1_0.dll` and the DLSS helper are not; the installed ones stay.
(From Git Bash, MSBuild's `/m` gets turned into a path: use `--parallel` and `-v:minimal` as above.)

## Quick compile check without a full build (any worktree, ~30 s)

```powershell
cd C:\Users\jorres\Tools\src\cvr-pr-camera-hide\rust
cargo check -p cvr-ffi --release --target-dir C:\Users\jorres\Tools\build\cvr-pr-check
```

A fresh worktree needs its C submodules first (minhook is compiled by `cvr-engine`'s build script):

```powershell
git submodule update --init --depth 50 externals/minhook externals/wrpuppets-fbt-ik externals/cp2077_debug_draw
```

## From scratch (new version or a deleted build tree, ~30 min, mostly downloads)

```powershell
cd C:\Users\jorres\Tools\src\cvr-0.2.8.5
git submodule update --init --depth 50 externals/minhook externals/wrpuppets-fbt-ik externals/cp2077_debug_draw
cd rust
cargo xtask sdk C:\Users\jorres\Tools\build\cvr-0.2.8.5\framework-src\RED4ext.SDK
cmake -S C:\Users\jorres\Tools\src\cvr-0.2.8.5 -B C:\Users\jorres\Tools\build\cvr-0.2.8.5 -G "Visual Studio 17 2022" -A x64 -DCVR_RUST_VRIK=ON -DCVR_RUST_PROFILE=release -DCVR_RED4EXT_SDK_DIR=C:\Users\jorres\Tools\build\cvr-0.2.8.5\framework-src\RED4ext.SDK
cmake --build C:\Users\jorres\Tools\build\cvr-0.2.8.5 --config Release --target cyberpunkvrport_stereo --parallel -- -v:minimal
```

`cargo xtask sdk` clones the RED4ext SDK at the pinned commit and applies the port's patches
(`externals\patches\RED4ext.SDK`); it checks the result against the pinned tree hash. The CMake configure fetches
OpenXR, ImGui, FidelityFX, the DLSS SDK, redscript and more (~13 min the first time).
For another version, use a new worktree and a new build folder, e.g.
`git -C C:\Users\jorres\Tools\src\cyberpunk-vr-port-full worktree add ..\cvr-0.3.0 0.3.0`.

## Installing into the game

Never copy by hand over the game's DLL: use the game folder's
`_vr_patches\20-menu-beam-between-buttons` scripts (they keep dariulone's original in `original\` and refuse while the
game runs). Copy the new build into that folder's `bin\`, then run `Menu-Beam.cmd`. Undo: `Menu-Beam-Restore.cmd`.
