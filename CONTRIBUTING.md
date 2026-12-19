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

## Conventions

- Comments, documentation and commit messages are written in English.
- PowerShell scripts in this repository are ASCII-only, because Windows PowerShell 5.1 misreads
  UTF-8 files that have no byte order mark.
- The version lives in `Cargo.toml` only. `build.ps1` stamps it into the package manifest and
  the installer.
