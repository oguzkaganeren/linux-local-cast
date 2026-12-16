---
name: deliver
description: >-
  Use this skill whenever the user says "deliver" (or "/deliver") to deliver
  completed work: stage and commit changes, push the current branch to origin,
  and if not already on main/master, merge the branch into main/master and push
  main/master in the final step.
---

# Deliver Workflow (`deliver`)

Execute this exact git delivery sequence whenever the user says **`deliver`**.

## Rules

- Never use `git push --force` unless the user explicitly asks for it.
- Never commit secrets, keystores, credentials, or local config files (e.g., `*.jks`, `keystore.properties`, `local.properties`, `.env`).
- If merge conflicts or rejected pushes occur, stop immediately and report them clearly to the user instead of overwriting history.
- Keep git commands direct and prefix-matchable (avoid unnecessary wrappers).

## Steps

### 1. Inspect Repository State & Detect Default Branch

Run:
- `git status --short --branch`
- `git branch --show-current`

Determine the repository's default branch (`<default>`):
- Prefer `main` if `refs/heads/main` or `refs/remotes/origin/main` exists; otherwise `master` if `refs/heads/master` or `refs/remotes/origin/master` exists.

### 2. Review & Commit Uncommitted Changes

If `git status --short` is non-empty:
1. Review `git diff --stat` and untracked files to ensure no secrets or stray build artifacts are included.
2. Stage intended changes: `git add -A` (unstage any unintended file if needed).
3. Create a clear Conventional Commit message summarizing the actual changes:
   `git commit -m "<type>(<scope>): <concise summary>"`

If the working tree is already clean, skip creating an empty commit and continue to step 3.

### 3. Push Current Branch

Push the active branch `<branch>` to `origin`:
- `git push -u origin <branch>`

### 4. Merge Into `main` / `master` (Only If `<branch>` != `<default>`)

If the current branch `<branch>` is **not** `main` or `master`:
1. Fetch remote refs:
   `git fetch origin`
2. Switch to `<default>` and fast-forward it:
   `git checkout <default>`
   `git pull --ff-only origin <default>`
3. Merge `<branch>` into `<default>`:
   `git merge <branch>`
4. Push `<default>` to `origin`:
   `git push origin <default>`

### 5. Verify & Report

Run:
- `git status --short --branch`
- `git log -n 3 --oneline`

Report concisely to the user:
- Commit hash and message
- Branch(es) pushed
- Whether a merge into `main`/`master` was performed (or skipped because already on `main`/`master`)
