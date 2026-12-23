# Agent Instructions

This repository uses the **Agent Review Queue** workflow (via custom Git refs under `refs/review/*`) so multiple remote agents can work in parallel without spamming GitHub branches, draft PRs, or 4-OS CI runs.

## Publishing Work for Desktop Review

Unless the user explicitly asks you to open a PR or push to a normal branch, **do NOT push to `refs/heads/*` and do NOT open a GitHub PR.**

Instead:

1. **Base your work** on the latest `origin/rust-v2.1.0` (or the branch specified in the task).
2. **Run local verification checks** before publishing (see below) and commit your changes cleanly.
3. **Add structured Git trailers** at the end of your tip commit message (separated by a blank line) so the RustRover Agent Review Queue plugin displays them:
   ```text
   Short imperative summary of the change

   Brief explanation of what changed and why.

   Agent: <your-agent-name-or-role>
   Checks-Passed: <exact commands you ran and passed>
   Manual-Test: <concise steps for what to verify on desktop>
   ```
4. **Push to a custom review ref:**
   - When ready for desktop review:
     ```bash
     git push -f origin HEAD:refs/review/ready/<short-task-slug>
     ```
     (If you previously pushed a `wip/` or `rework/` ref for the same task, remove it in the same push:
     `git push -f origin HEAD:refs/review/ready/<slug> :refs/review/wip/<slug>`)
   - While still iterating / checkpointing:
     ```bash
     git push -f origin HEAD:refs/review/wip/<short-task-slug>
     ```
5. **Handling rework:** When asked to rework `refs/review/rework/<slug>` (or to check for pending rework via `git ls-remote origin 'refs/review/rework/*'`), fetch the ref and read the reviewer's notes before editing:
   ```bash
   git fetch origin refs/review/rework/<slug> && git checkout --detach FETCH_HEAD
   git log -n 5 --stat
   ```
   - The RustRover Agent Review Queue plugin attaches reviewer feedback as one or more empty `Rework requested: <slug>` commits (with a `Rework-Reason:` trailer) on top of the rework ref. Read every consecutive `Rework requested:` commit at the tip before making changes.
   - Before committing your fixes, drop those empty `Rework requested:` note commits (e.g., `git reset --soft HEAD~1` for each empty rework-note commit at the tip) so they do not pollute the final commit history.
   - Re-run all local verification checks, commit with updated `Agent:`, `Checks-Passed:`, and `Manual-Test:` trailers, and push back to `ready/` while removing `rework/`:
     ```bash
     git push -f origin HEAD:refs/review/ready/<slug> :refs/review/rework/<slug>
     ```
6. **Approved refs (`refs/review/approved/*`):** Refs under `refs/review/approved/` have been signed off by the reviewer and are queued for batch integration. Do not modify or delete `approved/*` refs unless explicitly asked to integrate or clean them up.

## Local Verification Checks

Run the checks matching `.github/workflows/ci.yml` before pushing to `refs/review/ready/*`:

- **Formatting:**
  ```bash
  cargo fmt --all -- --check
  ```
- **Linting:**
  ```bash
  cargo clippy --workspace --all-targets -- -D warnings
  ```
- **Tests:**
  ```bash
  cargo test --workspace --no-fail-fast
  ```
  *(If the full FPGA toolchain is not installed in your environment, run the relevant crate tests and note exactly what was executed in the `Checks-Passed:` trailer.)*
- **VS Code extension** *(only when modifying `editors/vscode/`)*:
  ```bash
  npm --prefix editors/vscode ci && npm --prefix editors/vscode run compile
  ```

## Guidelines

- Keep changes focused on your assigned scope to minimize merge conflicts with other agents.
- Avoid modifying build scripts (`Cargo.toml`, `build.rs`, `.cargo/config.toml`, `.github/workflows/*`, shell scripts) unless required by the task; if you do, explain why in the commit body.
