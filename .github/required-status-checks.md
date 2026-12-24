# Required status checks on `main`

Branch ruleset **Protect main** requires these checks before merge:

| Check name | Workflow | Meaning |
|------------|----------|---------|
| `Merge gate` | Rust CI | Format/clippy/tests/MSRV when Rust paths change |
| `Rust Security gate` | Rust Security | `cargo audit` / `cargo deny` when dependency paths change |
| `Docker gate` | Docker | Multi-arch image **build** when Docker-related paths change. Skipped on `release-plz-*` PRs (the Release workflow rebuilds after merge). PR builds use Cargo profile `ci`; publish keeps `--release`. |
| `Trivy gate` | Docker | Image vulnerability scan on PR builds (separate from build failures). Skipped together with the Docker build on `release-plz-*` PRs. |
| `Conventional Commits gate` | Conventional Commits | PR title and commit messages follow Conventional Commits (PRs to `main`) |

Gates always run on PRs to `main`. If the underlying jobs are skipped (paths unchanged), the gate reports **success**. If a required job fails, the gate fails.

Auto-label runs only on issues and on PRs targeting `main`. Conventional Commits enforcement is scoped the same way for PRs (plus a `push` check on `main`).

Add `Conventional Commits gate` to the **Protect main** ruleset required checks if it is not already listed (same place as the other gates).

`Docker gate` and `Trivy gate` are separate on purpose: a broken Dockerfile fails Docker; a vulnerable image fails Trivy.

Ruleset:
https://github.com/GiorgioReale/folio-vitae/rules/16951196
