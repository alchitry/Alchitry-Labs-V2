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
5. **Handling rework:** If a reviewer moves your ref to `refs/review/rework/<slug>` or pushes local tweaks back to your ref, fetch it before continuing:
   ```bash
   git fetch origin refs/review/rework/<slug> && git checkout --detach FETCH_HEAD
   ```
   Once updated and re-verified, push back to `refs/review/ready/<slug>` and delete `refs/review/rework/<slug>`.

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
