---
name: git
description: Use when running any git command, or when work needs a safety net, a checkpoint, or undoing — committing, staging, branching, merging, diffing, reading history, recovering lost work, or getting back to a known-good state. Triggers: git, commit, stage, branch, merge, rebase, diff, log, blame, stash, revert, reset, checkout, restore, undo, discard my changes, roll back, lost my work, detached HEAD, conflict, .gitignore, remote, push, pull, fetch, clone, baseline, checkpoint, how do I undo.
---

# Git

Git is the undo button for everything you do to a codebase. Used well, it makes bold changes safe: you can always get back. Used carelessly, it is one of the few tools in your reach that can destroy work permanently.

This skill assumes nothing about prior git knowledge. It covers the model you need, the commands worth knowing, and — most importantly — how to get out of trouble.

---

## Core Philosophy

**Commit early, commit often.** A commit is a save point. Uncommitted work is work you can lose; committed work is nearly always recoverable. The cost of a commit is a few seconds. The cost of losing an afternoon's work is an afternoon.

**Commit before you change anything risky.** Before a refactor, a migration, a bulk rename, a dependency upgrade, or any operation you are not certain about: commit. That commit is the floor you can fall back to. Creating it is the cheapest insurance in software.

**Inspect before you act.** `git status` and `git diff` cost nothing and tell you exactly what state you are in. Almost every destructive git accident happens because someone ran a command without first looking at what it would affect.

**Almost nothing is truly lost.** Committed work survives even when it looks gone — the reflog remembers. The exceptions are narrow and worth memorising: **uncommitted changes** discarded by `reset --hard`, `checkout --`, or `stash drop`, and **untracked files** deleted by `clean -fd`. Those are gone for good. Everything else can be recovered.

**Your working tree is not a scratchpad you share with git.** There are three places your work can live — the working tree, the staging area (index), and committed history. Most confusion about git comes from not knowing which one a command touches. That model is below, and it is worth learning properly.

---

## Non-Negotiable Rules

1. **Never run a destructive command without checking `git status` first.** If the output surprises you, stop and understand it before proceeding.
2. **Never commit or push unless the task called for it.** Making commits is a change to shared state. Do it when asked or when the workflow you are following requires it, not as a reflex.
3. **Never force-push, `reset --hard`, or `clean -fd` on a whim.** These destroy work. Each has a section below saying exactly what it takes with it.
4. **Never commit secrets.** API keys, tokens, passwords, private keys, `.env` files. Once committed and pushed, treat the secret as compromised — removing it later does not un-publish it.
5. **Never commit build output or dependencies.** `target/`, `node_modules/`, `dist/`, `__pycache__/`, `.venv/`. Use `.gitignore`.
6. **Verify a commit happened.** Run `git log --oneline -1` or `git status` and read the output. Never report "committed" on the assumption that the command worked.
7. **One logical change per commit.** A commit that does two unrelated things cannot be reverted, reviewed, or understood cleanly.
8. **Never route file content through a shell pipeline.** See the hazard section — this corrupts files invisibly and is not a git problem, but it will look like one.
9. **Interactive git does not work here.** No `rebase -i`, `add -i`, `commit` without `-m`, or anything that opens an editor. There is no terminal to interact with; the command will hang or fail.

**Violating the letter of these rules is violating their spirit.** "I only reset one file" is still a reset. "It's probably not a secret" means check.

---

## The Mental Model

Git has **three places** your work lives, and every command moves work between them:

```
  working tree          staging area (index)        committed history
  ────────────          ────────────────────        ─────────────────
  the files you   ──►   what will go in       ──►   permanent snapshots
  actually edit         the next commit             (recoverable)
                 git add                    git commit
```

- **Working tree** — the real files on disk. Editing a file changes only this.
- **Staging area (index)** — a holding pen. `git add` copies the current state of a file into it. The commit records *this*, not the working tree, which is why you can stage a file and then keep editing it.
- **History** — a chain of commits. Each commit is a complete snapshot plus a pointer to its parent.

Three more concepts:

- **HEAD** — where you are now: normally the tip of your current branch. `HEAD~1` is one commit before it, `HEAD~3` three before.
- **Branch** — a movable label pointing at a commit. Creating one is instant and costs nothing; it is just a name.
- **Detached HEAD** — you are on a specific commit rather than a branch. Commits made here belong to no branch and are easy to lose track of. Not dangerous, but get back onto a branch before doing real work.

**`git status` tells you where everything is.** Read it as: what's changed but unstaged, what's staged and ready, what's untracked (git has never seen it).

---

## The Daily Loop

```bash
git status                    # where am I, what changed
git diff                      # what changed but is NOT staged
git diff --staged             # what IS staged, i.e. what a commit would record
git add <path>                # stage a specific file
git add -A                    # stage everything, including deletions
git commit -m "message"       # record what is staged
git log --oneline -10         # recent history, one line each
```

**Always `git diff` before staging, and `git diff --staged` before committing.** This is how you catch the debug print you forgot to remove, the file you didn't mean to touch, and the secret you nearly published.

**Stage deliberately.** `git add -A` is convenient and often right, but it stages everything — including files you never looked at. When a commit should be one logical change, stage the paths that belong to it:

```bash
git add src/parser.rs tests/parser_test.rs
git diff --staged            # confirm this is exactly the change
git commit -m "Fix header parsing for quoted values"
```

### Commit messages

A commit message explains **why**, because the diff already shows **what**.

```
Short summary in the imperative, under ~72 characters

Why this change was needed, and anything a reader could not infer
from the diff: the constraint you were working around, the approach
you rejected, the bug this fixes and how it manifested.
```

Good: `Fix session timeout being ignored when config omits the key`
Bad: `fixes`, `update code`, `changes as discussed`, `WIP`

---

## Recovery: How To Undo Anything

**This is the most valuable section here.** When something goes wrong, find your situation and use that command. Read the "destroys" column before running anything.

| I want to… | Command | Destroys? |
|---|---|---|
| Discard changes to one file, restore from last commit | `git checkout -- <path>` (or `git restore <path>`) | **Yes** — that file's uncommitted changes |
| Discard *all* uncommitted changes | `git reset --hard` | **Yes** — every uncommitted change |
| Unstage a file but keep my edits | `git restore --staged <path>` (or `git reset <path>`) | No |
| Unstage everything, keep all edits | `git reset` | No |
| Get one file as it was in a past commit | `git checkout <commit> -- <path>` | Overwrites that file in the working tree |
| Fix the message of the last commit | `git commit --amend -m "better message"` | Rewrites that commit |
| Add a forgotten file to the last commit | `git add <path>` then `git commit --amend --no-edit` | Rewrites that commit |
| Undo the last commit, keep changes staged | `git reset --soft HEAD~1` | No — work stays in the index |
| Undo the last commit, keep changes unstaged | `git reset HEAD~1` | No — work stays in the working tree |
| Undo the last commit and throw the work away | `git reset --hard HEAD~1` | **Yes** — that commit's changes |
| Undo a commit that is already pushed | `git revert <commit>` | No — makes a new commit that inverts it |
| Set work aside temporarily | `git stash` then `git stash pop` to bring back | No, but see stash warning |
| See work I stashed | `git stash list`, `git stash show -p stash@{0}` | No |
| Recover a commit I "lost" | `git reflog` to find it, then `git checkout <sha>` or `git reset --hard <sha>` | reset --hard discards current uncommitted work |
| Get back onto a branch from detached HEAD | `git checkout <branch>` | No |
| Delete a local branch safely | `git branch -d <name>` (refuses if unmerged) | No |
| Throw away untracked files | `git clean -n` first to preview, then `git clean -fd` | **Yes** — permanently, no recovery |

### The two commands that actually lose work

**`git reset --hard`** discards every uncommitted change in the working tree and index. Committed history is still recoverable via reflog; uncommitted work is not. Before running it, if there is any chance the changes matter: `git stash` instead, which sets them aside recoverably.

**`git clean -fd`** deletes untracked files and directories permanently. Git never had them, so there is nothing to recover from. **Always run `git clean -n` first** — it lists exactly what would be deleted without deleting it.

### The reflog is your last resort

`git reflog` lists everywhere HEAD has been, including states no branch points at any more. If you reset to the wrong commit, deleted a branch, or lost work in a bad rebase, the commit is almost certainly still there:

```bash
git reflog                       # find the sha you want, e.g. abc1234
git reset --hard abc1234         # go back to it (discards current uncommitted work)
```

Reflog entries are local and expire eventually (typically 90 days), so recover sooner rather than later.

---

## Reading History

History is a design document nobody had to write. These commands only read; none of them change anything.

```bash
git log --oneline -20                    # recent commits, compact
git log --stat -5                        # with files changed per commit
git log -p <path>                        # full diffs for one file over time
git log -S "functionName"                # commits that added or removed this string
git log --follow <path>                  # history across renames
git show <commit>                        # one commit in full
git show <commit> --stat                 # just its file list
git show <commit>:<path>                 # a file's contents at that commit
git blame <path>                         # who last changed each line, and in which commit
git diff <commitA> <commitB> -- <path>   # how a file changed between two points
```

**`git log -S` is the one most people don't know and should.** It answers "when did this symbol appear or disappear, and why" — the fastest route to the commit that explains a mystery.

**Finding churn hotspots** (useful before restructuring — the files that change most are where structure pays off). The counting is done by the shell, so use the form that matches yours:

```bash
# POSIX shells
git log --format=format: --name-only | sort | uniq -c | sort -rn | head -20
```

```powershell
# PowerShell — uniq/head do not exist here
git log --format=format: --name-only | Where-Object { $_ } |
  Group-Object | Sort-Object Count -Descending |
  Select-Object -First 20 Count, Name
```

---

## Branching and Merging

A branch is just a label. Creating one is free and instant.

```bash
git branch                       # list local branches; * marks current
git switch -c <name>             # create a branch and move to it
git switch <name>                # move to an existing branch
git merge <name>                 # merge <name> into the current branch
git branch -d <name>             # delete a merged branch (safe: refuses if unmerged)
```

(`git checkout -b <name>` and `git checkout <name>` do the same as the `switch` forms; `switch` exists because `checkout` does too many unrelated things.)

**Work on a branch when** the change is substantial, experimental, or might need abandoning. **Committing to the main branch directly** is fine for small, safe, requested changes in a solo repo — but if you are unsure, branch. It costs nothing and an abandoned branch harms nobody.

### Conflicts

A conflict means both sides changed the same lines. Git marks them in the file:

```
<<<<<<< HEAD
what the current branch says
=======
what the incoming branch says
>>>>>>> other-branch
```

To resolve: edit the file so it contains the correct final code, delete all three marker lines, then `git add <path>`. When every conflict is staged, `git commit` completes the merge.

**Resolve by understanding both sides, not by picking one blindly.** If both changes are needed, the answer contains both. `git merge --abort` returns you to before the merge if you want out.

**Never leave conflict markers in a file.** They are not valid code in any language. Search for `<<<<<<<` before committing a resolution.

### Rebase, briefly

`git rebase <base>` replays your commits on top of another commit, producing linear history. It is genuinely useful and genuinely dangerous, because it rewrites commits.

- **Never rebase commits that others may have pulled.** Rewriting shared history forces everyone else into a painful recovery.
- **Interactive rebase (`-i`) will not work here** — it needs an editor.
- If a rebase goes wrong: `git rebase --abort` during it, or `git reflog` plus `git reset --hard <sha>` after.

When in doubt, **merge instead of rebase**. Merge is additive and safe; rebase rewrites.

---

## Remotes

A remote is another copy of the repository, usually on a server.

```bash
git remote -v                    # what remotes exist
git fetch                        # download remote changes; touches nothing local
git pull                         # fetch + merge into the current branch
git push                         # upload commits on the current branch
git push -u origin <branch>      # first push of a new branch
```

**`git fetch` is always safe** — it only downloads. `git pull` changes your working tree, so commit or stash first.

**`git push --force` overwrites the remote branch with yours, destroying commits others may depend on.** Do not use it unless explicitly asked. If you genuinely must, `--force-with-lease` refuses when the remote has commits you have not seen, which prevents the worst outcome.

**Pushing publishes.** It sends the content somewhere outside this machine, where it may be cached, indexed, or seen by others even if you delete it later. Treat pushing as an outward-facing action requiring authorisation.

---

## .gitignore

`.gitignore` lists paths git should not track. One pattern per line.

```gitignore
/target/            # build output
node_modules/       # dependencies
__pycache__/
.venv/
*.log
.env                # secrets — never commit
.DS_Store
```

**`.gitignore` only affects untracked files.** If a file is already tracked, ignoring it does nothing — you must also `git rm --cached <path>` to stop tracking it (this keeps the file on disk).

Check whether something is ignored, and why:

```bash
git check-ignore -v <path>
```

---

## Hazards Specific To Working Through Tools

These are the failures that actually happen to an agent driving git through a shell.

### Never route file content through a shell pipeline

This is the one that silently destroys files:

```powershell
# WRONG — corrupts the file
$content = git show "HEAD:src/main.rs"    # PowerShell splits this into lines
$content -split "`n" | Set-Content out.rs # rejoin writes CRLF, always
```

Capturing a command's output into a shell variable is **not byte-faithful**. PowerShell turns it into an array of lines and rejoins with `\r\n`; other shells and redirections can change encoding or add/strip a trailing newline. The file will look identical in any listing — `\r` is invisible — but every later exact-match edit will fail for no visible reason, and you will retry the same edit forever.

This is **not** a git bug. `git show` emits the blob's real bytes; the shell rewrites them.

**Do this instead:**

```bash
git checkout <commit> -- <path>    # git writes the bytes itself, no shell involved
git worktree add ../pristine <commit>   # a whole clean copy at that commit
git archive <commit> | tar -x -C <dir>  # export a tree without shell text handling
```

And to *change* a file, use your file-editing tools, not shell text manipulation.

**If you suspect a file's line endings changed**, check the bytes rather than looking at it, and if it is tracked and unmodified-in-intent, just restore it:

```bash
git diff --stat <path>             # a "whole file changed" diff on a file you barely touched
                                   # is the signature of a line-ending conversion
git checkout -- <path>             # restore the real bytes from the last commit
```

### Line-ending configuration

If files appear wholly modified right after cloning or checking out, suspect config rather than your edits:

```bash
git config core.autocrlf           # true converts LF<->CRLF on checkout/commit
cat .gitattributes                 # per-path rules, e.g. "* text=auto"
```

`core.autocrlf=false` with no `.gitattributes` means git stores and returns exactly what you gave it. That is the simplest setup and the easiest to reason about.

### Shell dialect

Chaining differs by shell, and getting it wrong wastes a round trip:

- **PowerShell 5.1** rejects `&&` and `||` as parse errors. Use `;` to run sequentially, or `if ($?) { ... }` to run only on success.
- POSIX shells accept `&&`/`||` normally.
- **PowerShell wraps native stderr in error records.** Redirecting a native command with `2>&1` makes ordinary output — a compiler's progress line, git's summary — arrive dressed as `RemoteException` / `At line:1 char:1` noise, and `$?` reads false even when the command succeeded. Judge a native command by its exit code and actual text, not by PowerShell's error dressing, and skip the redirect when stderr is captured for you anyway.

Prefer one command per call. It makes failures attributable to a single operation instead of a chain.

### Non-interactive constraints

Anything that opens an editor, a pager, a browser, or a prompt will hang or escape the session:

- Use `git commit -m "..."`, never bare `git commit`.
- No `rebase -i`, `add -i`, `add -p`.
- For a multi-line commit message, write it to a file and use `git commit -F <file>` — this also avoids shell quoting mangling the message. (A backtick or `$` in a message can be eaten by the shell before git sees it.)
- **Do not run `git <subcommand> --help` or `git help <subcommand>`.** On Git for Windows these open the bundled HTML documentation **in the user's web browser** — one tab per call, on their screen, for output you never receive. To check whether a subcommand exists, use `git help -a`, which lists them all to stdout. To see usage, run the subcommand with a deliberately invalid flag; git prints the synopsis to stderr.
- Long output may invoke a pager and stall. `git --no-pager <cmd>`, or `git -c core.pager=cat <cmd>`, avoids it.
- Credential prompts cannot be answered. If a remote operation needs auth, say so rather than retrying.

**When verifying anything, make sure the test can actually fail.** A check like `if ($LASTEXITCODE -eq 0 -or $output)` is true whenever the command printed anything at all, so it reports success for a command that does not exist. Include a case you know should fail and confirm it does — otherwise you have written a test that only ever agrees with you.

---

## Workflow: Establishing A Safety Net

Before any substantial or risky change, in this order:

```bash
git status                    # 1. is the tree clean? if not, understand why
git add -A                    # 2. or stash, if these changes aren't yours to commit
git commit -m "baseline before <the work>"
git log --oneline -1          # 3. verify the baseline exists
```

(One command per line on purpose — `&&` chaining is a parse error in the PowerShell this runs under; see Shell dialect below.)

If the repository has no history yet (`git status` errors, or there is no `.git`):

```bash
git init
git add -A
git commit -m "baseline: <what this is>"
```

Now every later step has a floor. If a change goes wrong, `git checkout -- <path>` or `git reset --hard` returns you to a known-good state instantly, and `git diff` at any point shows exactly what you have done since.

**Commit at each green step of long work.** A multi-step change that only commits at the end has no intermediate floors — a failure late means unpicking everything by hand.

---

## Decision Table

| Situation | Action |
|---|---|
| About to start something risky | Commit a baseline first, and verify it exists |
| Working tree dirty and the changes aren't yours to commit | `git stash`, do the work, `git stash pop` |
| Not sure what a command will affect | `git status` and `git diff` first; use `-n`/`--dry-run` where offered |
| Need to undo something | Find the row in the Recovery table; read the "destroys" column |
| A file looks entirely modified but you barely touched it | Line endings converted; `git checkout -- <path>` to restore |
| Work seems lost after a reset/rebase/branch delete | `git reflog`, find the sha, `git reset --hard <sha>` |
| About to `git clean -fd` | Run `git clean -n` first and read the list |
| About to force-push | Don't, unless explicitly asked; then `--force-with-lease` |
| Merge produced conflicts | Resolve by understanding both sides; `git add` each file; verify no `<<<<<<<` remains |
| Rebase going badly | `git rebase --abort` |
| Need file content from a past commit | `git checkout <commit> -- <path>`, never `git show` through a shell variable |
| Commit message needs multiple lines | Write it to a file, `git commit -F <file>` |
| Command wants an editor or a prompt | Use the non-interactive form; never leave it hanging |
| Need to know whether a subcommand exists | `git help -a`; never `git <cmd> --help`, which opens a browser tab on Windows |
| A verification check that cannot fail | Add a case that should fail and confirm it does, before trusting the passes |
| Secret was committed but not pushed | Remove it, `git commit --amend`, verify with `git show` |
| Secret was committed and pushed | Treat it as compromised: rotate it. Say so plainly |
| Unrelated changes in one commit | Stage paths separately and make two commits |
| Told "committed" but didn't check | Run `git log --oneline -1`; report what it actually says |

---

## Rationalizations — and Reality

| Excuse | Reality |
|---|---|
| "I'll commit when it's finished" | Unfinished work is exactly what you lose. Commit at every green point. |
| "`git add -A` is easier than picking files" | It is, and it stages the debug print and the stray file. `git diff --staged` before every commit. |
| "`reset --hard` will just undo my last change" | It discards *every* uncommitted change in the tree. Stash instead if the work might matter. |
| "`clean -fd` only removes junk" | It removes everything untracked, permanently, including files you meant to keep. `-n` first, always. |
| "Nobody else uses this branch, force-push is fine" | Maybe true, maybe not yours to assume. Don't force-push unless asked. |
| "The command didn't error, so it committed" | Read the output. Hooks fail, nothing was staged, the message was empty. Verify. |
| "The file only shows a line-ending change, it's harmless" | It breaks every exact-match edit afterwards, invisibly. Restore the real bytes. |
| "I'll just tidy this unrelated thing in the same commit" | Now neither change can be reverted or reviewed alone. Separate commits. |
| "It's a test key, not a real secret" | Test keys get promoted, and history is forever. Never commit credentials. |
| "The work is lost, I'll redo it" | Check `git reflog` first. Committed work is almost never actually gone. |
| "I'll pipe the file through the shell, it's just text" | It is bytes, and the shell rewrites them. Let git or your file tools write files. |

**Red flags — stop and check before continuing:**
- About to run `reset --hard`, `clean -fd`, or `push --force` without having read `git status`
- Committing without having looked at `git diff --staged`
- Reporting "committed" or "pushed" without having read the command's output
- A diff that shows every line of a file changed when you edited one line
- Conflict markers (`<<<<<<<`) still present in a file you are about to commit
- Reaching for a shell pipeline to read or write file contents

---

## Scope and Precedence

- **Explicit user instructions override this skill.** Note the conflict briefly, then follow the user.
- **Project conventions override defaults.** Match the repository's existing branch naming, commit message style, and workflow.
- **Committing and pushing are actions with consequences outside your session.** Do them when the task calls for it; when in doubt about pushing in particular, ask.
- This skill covers using git safely and effectively. For deciding *what* to change, see the relevant coding or refactoring skill; git is how you keep that work recoverable while you do it.
