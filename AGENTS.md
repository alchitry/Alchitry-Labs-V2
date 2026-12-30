# Agent Instructions

This repository uses the **Agent Review Queue** workflow (via custom Git refs under `refs/review/*`) so multiple remote agents can work in parallel without spamming GitHub branches, draft PRs, or 4-OS CI runs.

## Publishing Work for Desktop Review

Unless the user explicitly asks you to open a PR or push to a normal branch, **do NOT push to `refs/heads/*` and do NOT open a GitHub PR.**

Instead:

1. **Base your work** on the latest `origin/master` (or the branch specified in the task).
2. **Move your ref to `wip/` while working on it:**
   - As soon as you begin working on an existing review ref (such as `refs/review/rework/<slug>` or `refs/review/ready/<slug>`), immediately move it into `refs/review/wip/<slug>` so the Agent Review Queue shows it as in progress and other agents do not pick it up:
     ```bash
     git push -f origin HEAD:refs/review/wip/<slug> :refs/review/<old-status>/<slug>
     ```
     *(e.g., `:refs/review/rework/<slug>` or `:refs/review/ready/<slug>`)*
   - When starting a new task or checkpointing while still iterating, push to `refs/review/wip/<short-task-slug>`:
     ```bash
     git push -f origin HEAD:refs/review/wip/<short-task-slug>
     ```
3. **Run local verification checks** (see [Local Verification Checks](#local-verification-checks)).
4. **Run an automatic independent review** using a fresh `pro`-tier reviewer subagent (see [Pre-Publish Independent Review](#pre-publish-independent-review)) and address any blocking findings before publishing.
5. **Commit your changes cleanly with the expected Git identity and structured trailers:**
   - **Git identity:** Always author and commit as `Justin Rajewski <Justin@alchitry.com>` so commits are attributed to `@alchitry` on GitHub (never use `noreply@github.com`, which GitHub attributes to `@web-flow`). Configure repo-local Git identity before committing:
     ```bash
     git config user.name "Justin Rajewski"
     git config user.email "Justin@alchitry.com"
     ```
     If `GIT_AUTHOR_NAME`, `GIT_AUTHOR_EMAIL`, `GIT_COMMITTER_NAME`, or `GIT_COMMITTER_EMAIL` are set in the environment, unset or override them to `Justin Rajewski` / `Justin@alchitry.com` when committing, and verify with `git log -1 --format='%an <%ae> | %cn <%ce>'`.
   - **Structured Git trailers:** Include these at the end of your tip commit message (separated by a blank line) so the RustRover Agent Review Queue plugin displays them:
     ```text
     Short imperative summary of the change

     Brief explanation of what changed and why.

     Agent: <your-agent-name-or-role>
     Checks-Passed: <exact commands you ran and passed>
     Manual-Test: <concise steps for what to verify on desktop>
     Reviewed-By: alchitry-reviewer (pro) - <APPROVE | approved after fix pass>
     ```
6. **Publish to `ready/` when done:**
   - Move the ref from `wip/` to `ready/` in a single push:
     ```bash
     git push -f origin HEAD:refs/review/ready/<short-task-slug> :refs/review/wip/<short-task-slug>
     ```
     *(If no `wip/` ref exists yet, omit `:refs/review/wip/<short-task-slug>`. If a `rework/` ref still exists for the same task, remove it in the same push.)*
7. **Handling rework:** When asked to rework `refs/review/rework/<slug>` (or to check for pending rework via `git ls-remote origin 'refs/review/rework/*'`), fetch the ref, read the reviewer's notes, and immediately move the ref to `wip/` before editing:
   ```bash
   git fetch origin refs/review/rework/<slug> && git checkout --detach FETCH_HEAD
   git log -n 5 --stat
   git push -f origin HEAD:refs/review/wip/<slug> :refs/review/rework/<slug>
   ```
   - The RustRover Agent Review Queue plugin attaches reviewer feedback as one or more empty `Rework requested: <slug>` commits (with a `Rework-Reason:` trailer) on top of the rework ref. Read every consecutive `Rework requested:` commit at the tip before making changes.
   - Before committing your fixes, drop those empty `Rework requested:` note commits (e.g., `git reset --soft HEAD~1` for each empty rework-note commit at the tip) so they do not pollute the final commit history.
   - Re-run all local verification checks and the automatic independent review, commit with updated `Agent:`, `Checks-Passed:`, `Manual-Test:`, and `Reviewed-By:` trailers, and move the ref from `wip/` back to `ready/`:
     ```bash
     git push -f origin HEAD:refs/review/ready/<slug> :refs/review/wip/<slug>
     ```
8. **Approved refs (`refs/review/approved/*`):** Refs under `refs/review/approved/` have been signed off by the reviewer and are queued for batch integration. Do not modify or delete `approved/*` refs unless explicitly asked to integrate or clean them up.

## Local Verification Checks

Run the checks matching `.github/workflows/ci.yml` before publishing to `refs/review/ready/*`:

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

## Pre-Publish Independent Review

Whenever a change (or rework) is "done" and local verification checks pass, **automatically trigger an independent review by a fresh `pro`-tier agent** (targeting Gemini Neon High on eligible plans) before pushing to `refs/review/ready/<slug>` or finishing the task:

1. **Invoke the reviewer subagent:** Call `invoke_subagent` with `TypeName: "alchitry-reviewer"` (defined in `.agents/agents/alchitry-reviewer.md`) and `Model: "pro"`.
   - Always start a **fresh** subagent invocation (never reuse an older subagent conversation) so the reviewer inspects the diff with a clean context window.
   - If `alchitry-reviewer` is not available in the current session's subagent list, define a fresh read-only subagent via `define_subagent` (with a distinct name such as `fresh-reviewer` and `enable_write_tools: false`) or invoke `research`, using `Model: "pro"` and the checklist in `.agents/agents/alchitry-reviewer.md`. Include `git status`, `git diff`, and paths/contents of any untracked files in the prompt so it can review without shell access, and record the actual reviewer name in `Reviewed-By:`.
2. **Provide neutral context:** Pass the task requirements, the base ref (default `origin/master`), the list of changed and untracked files, and the exact verification commands that passed. Let the reviewer read `git diff` and the repository files directly rather than steering its conclusion.
3. **Handle the verdict:**
   - **`APPROVE`:** Proceed to commit (recording the review in the `Reviewed-By:` trailer) and publish.
   - **`CHANGES_REQUESTED`:** Fix all valid blocking issues, re-run the relevant local verification checks, and invoke a **fresh** `alchitry-reviewer` (`Model: "pro"`) pass on the updated diff. If you believe a blocking finding is a false positive, verify it in code and note your concrete rationale when launching pass 2 so the fresh reviewer can evaluate it independently.
   - **Loop cap:** Run at most **3 review passes** (initial review + 2 re-review after fixes). If any blocking issue remains unresolved after 3 passes, do not mark `APPROVE` or push to `refs/review/ready/*`—report the remaining findings (and any disputed rationale) to the user.
4. **Exceptions & recursion guard:**
   - Intermediate `refs/review/wip/<slug>` checkpoints do not require an independent review; the review is required before marking work ready (`refs/review/ready/<slug>`) or completing a local-only change, unless the user explicitly opts out.
   - This step applies **only** to the implementing agent. Any subagent acting as a reviewer must never spawn another reviewer, edit files, or push Git refs.

## Guidelines

- Keep changes focused on your assigned scope to minimize merge conflicts with other agents.
- Avoid modifying build scripts (`Cargo.toml`, `build.rs`, `.cargo/config.toml`, `.github/workflows/*`, shell scripts) unless required by the task; if you do, explain why in the commit body.

## Mac Testing

If running locally (not a remote agent), to build or test on macOS (Apple Silicon), run ./scripts/mac-run.sh cargo check --all-targets or ./scripts/mac-run.sh cargo test. Do not run cargo clean unless necessary.