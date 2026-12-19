# Contributing

## Branches

| Branch | Role |
|---|---|
| `dev` | Where all work happens, and the source of truth. Open pull requests against `dev`. |
| `rc` | Release candidates. Work from `dev` is gathered here as one commit per patch and verified. |
| `main` | Released code only. It receives the verified commits from `rc` and nothing else. |

Changes flow one way: `dev` -> `rc` -> `main`. `main` is never merged back into `dev`, so its
history stays a short list of releases while `dev` keeps the full working history.

## Before opening a pull request

```powershell
cargo test
.\build.ps1
```

`build.ps1` must run through to the installer. To try your change in Explorer, see
"Building from source" in the [README](README.md).

## Releasing

A release is one patch version, and it becomes exactly one commit on `rc` and `main`.
Nothing in these steps is automated: signing needs the maintainer's hardware token, and the
installer is tried by hand.

1. **Set the version, on `dev`.** Change `version` in `Cargo.toml`, then update the lock file and
   commit both:

   ```powershell
   cargo update --workspace
   git commit -am "Bump the version to 1.2.3"
   ```

   `build.ps1` builds with `--locked` and refuses to run when the two files disagree, so a build
   never leaves a modified file behind.

2. **Build and try it, still on `dev`.**

   ```powershell
   cargo test
   .\build.ps1 -Thumbprint <thumbprint>
   ```

   Install `dist\CMScriptCaller-1.2.3-x64.msi`, use the menu, uninstall, install again. Fix what
   turns up on `dev` and repeat this step.

3. **Push `dev`.**

   ```powershell
   git push origin dev
   ```

4. **Put the release on `rc` as a single commit.** The commit is a snapshot: it makes `rc` hold
   exactly the files of `dev`, whatever happened on `dev` in between. (This is not a merge, so
   there is never a conflict to resolve.)

   ```powershell
   git switch rc                 # the very first time: git switch --orphan rc
   git restore --source=dev --staged --worktree .
   git commit -m "CMScriptCaller 1.2.3" -m "Source: dev@$(git rev-parse --short dev)"
   git diff dev rc               # must print nothing
   ```

   `rc` and `dev` share no history, so the `Source:` line is what records which `dev` commit a
   release was made from.

   Because `rc` now has the same files as the `dev` commit that was built in step 2, the
   installer from step 2 is the release build. There is nothing to rebuild.

5. **Move `main` to it, tag it, push.**

   ```powershell
   git switch main               # the very first time: git branch main rc; git switch main
   git merge --ff-only rc
   git tag v1.2.3
   git push origin rc main v1.2.3
   git switch dev
   ```

6. **Publish** the installer from step 2 as a GitHub release of that tag:

   ```powershell
   gh release create v1.2.3 dist\CMScriptCaller-1.2.3-x64.msi --title "CMScriptCaller 1.2.3" --notes "..."
   ```

## Installer languages

The texts of the installer are in `installer/loc/<culture>.wxl`; `en-US.wxl` is the reference.
The pages that come with WiX are translated by WiX itself. To add a language, add its `.wxl`
file and add it to the three lists that name the languages: `$languages` in `build.ps1`,
`LANGUAGES` and `closest_language` in `src/installer.rs`, and the language page in
`installer/Package.wxs`. Then look at every page in that language: a translation that is longer
than the English text may not fit.

## Conventions

- Comments, documentation and commit messages are written in English.
- PowerShell scripts in this repository are ASCII-only, because Windows PowerShell 5.1 misreads
  UTF-8 files that have no byte order mark.
- The version lives in `Cargo.toml` only. `build.ps1` stamps it into the package manifest and
  the installer.
