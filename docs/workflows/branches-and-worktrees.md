# Working with Branches and Worktrees

Elastane's ingestion follows the **currently-checked-out HEAD** of your
working tree. Branch selection happens by checkout, not by flag — there
is no `--branch` argument. This doc collects the practical implications
and gives recommended workflows for single-user, multi-worktree, and
team setups.

## What ingestion actually sees

- `ingest-commits` walks `<state>..HEAD` (or the full history on
  `--bulk` / catch-up fallback) of the repo at the path you pass.
  Whatever is checked out wins.
- `ingest-docs` walks the markdown files on disk under the directory
  you pass. Untracked changes, branch-only docs, and stashed-but-unstashed
  files are all visible if they're in the working tree.
- The catch-up state for commits is keyed per repo path and stores the
  last-ingested commit SHA. If that SHA can't be found in the repo, the
  next run re-ingests everything (see
  [getting-started.md "What `--catch-up` tracks"](../getting-started.md#what---catch-up-tracks-and-when-it-falls-back-to-bulk)).

There is no per-branch routing today. Every ingestion run writes to the
same target layer (the database's least-authoritative tier by default).

## Recommended workflows

### Single user, single repo

The default. One slug, one database. The two patterns that work well:

- **Ingest only after merge to `main`.** Run hooks/cron only on the
  `main` branch (e.g., `git checkout main` before invoking, or set up
  the post-merge hook variant). Keeps your project layer clean of
  reverted ideas and dead-end branches.
- **Use the user-tier layer for WIP.** When you want to capture an
  in-flight idea, reach for `memory_add` (via your coding agent) instead
  of ingesting commits. Notes added that way land in the `user` tier
  and don't pollute the project corpus.

### Multiple worktrees of the same repo

Worktrees that share a `.elastane.toml` share a database. That's almost
always what you want — one corpus across worktrees keeps search results
consistent regardless of which worktree the agent happens to be running
in.

Two cases where you might prefer **distinct slugs per worktree**:

- You're using worktrees as long-lived environments (e.g., `main`
  worktree for stable work, `experiments/` worktree for spikes you don't
  want bleeding into the main corpus).
- You're deliberately exploring two divergent histories and don't want
  cross-contamination.

To use distinct slugs, give each worktree its own `.elastane.toml` with
a different `[project.selectors] project = "..."` value, or run
`elastane init` separately in each worktree and accept different slugs.

### Team or org setup

When multiple people share a database (typically a remote instance):

- **Ingest only `main`.** Configure CI to run `ingest-commits --catch-up`
  on the `main` branch and disable per-developer post-commit hooks. The
  project corpus stays canonical.
- **Lean on the user tier for personal notes.** Each contributor's
  private knowledge — speculative ideas, debugging discoveries, in-flight
  WIP — belongs in the user-tier layer, which is per-identity.
- **Keep feature-branch hooks off.** A post-commit hook running on a
  shared remote will write feature-branch commits into the project
  corpus and pollute it for everyone. Either restrict hooks to a CI
  environment that only runs on `main`, or use cron-based catch-up that
  follows the deployed branch.

## Things to avoid

- **Don't run a post-commit hook on a branch you'll rebase.** Rebasing
  drops the SHA the hook just persisted; the next catch-up will fall
  back to bulk and re-ingest the rewritten history. Functionally
  correct (deterministic IDs upsert in place) but slow and noisy.
- **Don't share a slug between unrelated forks.** Forks that have
  diverged enough that their commit histories no longer reconcile
  should not share a database. See
  [getting-started.md "Choosing a slug"](../getting-started.md#choosing-a-slug)
  for the fork-vs-share rule of thumb.
- **Don't expect feature-branch knowledge to be searchable later.**
  If you ingest a feature-branch commit and then drop the branch, the
  commit may still exist in the database (depending on cleanup), but
  the upstream commit it eventually corresponds to (after squash/rebase
  to `main`) will be a different SHA and re-ingest as a separate entry.

## When in doubt

- Working alone: one slug per logical product, ingest from `main`,
  user-tier layer holds WIP.
- On a team: one slug per logical product on a shared remote, CI ingests
  `main`, contributors lean on the user tier.
- Use distinct slugs only when you actively want isolated corpora —
  long-lived divergent worktrees, sandbox experiments, downstream forks.
