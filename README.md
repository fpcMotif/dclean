# dclean

macOS disk cleanup that **plans before it acts** and **trashes instead of deleting**.

A dry run is the default, not a flag. Every path is screened against a guardrail
ladder before the mover ever sees it. A task that fails is recorded and the run
keeps going. Nothing in the tool calls `rm` — everything lands in `~/.Trash` with
put-back metadata intact, so the last word on any deletion is yours.

```
$ dclean
• playwright-chromium           340.8 MiB  superseded Playwright Chromium builds
    trash  340.8 MiB  ~/Library/Caches/ms-playwright/chromium-1223
• npm-cache                      89.9 MiB  npm content-addressable cache
    trash   89.9 MiB  ~/.npm/_cacache
  homebrew-cache                        -  Homebrew downloads and stale kegs
    skip: `brew` not on PATH

estimated reclaim: 430.7 MiB

Nothing was changed. Re-run with `apply` to execute.
```

---

## Why this exists

It replaces a shell script that looked reasonable and was not. Three defects,
all found by running it rather than reading it:

```bash
set -euo pipefail
trash ~/Library/Caches/…/update.tcmrjiy   # ← this path no longer existed
trash ~/Library/Caches/…/Sparkle          # 1.8G, never reached
```

`/usr/bin/trash` exits **5** on a missing path. Under `set -e` that ends the run.
Everything after line 3 — gigabytes of it — silently never happened.

```mermaid
flowchart TD
    B1["cargo clean"] --> B2["uv cache clean"]
    B2 --> B3["trash update.tcmrjiy"]
    B3 -->|"path gone, exit 5"| BX(["set -e aborts the run"])
    BX -.->|never reached| B4["WeChat 1.8G"]
    BX -.->|never reached| B5["Playwright 531M"]
    BX -.->|never reached| B6["bun · npm · worktrees"]

    style BX fill:#7f1d1d,stroke:#ef4444,color:#fff
    style B4 stroke-dasharray: 4 4
    style B5 stroke-dasharray: 4 4
    style B6 stroke-dasharray: 4 4
```

The same list under dclean. Two tasks fail, one is skipped, and the rest still run:

```mermaid
flowchart TD
    D1["cargo clean"] --> D2["uv cache clean"]
    D2 -->|"wedged on a lock, killed at 60s"| D3["ShipIt payloads"]
    D3 -->|"already gone, skipped"| D4["WeChat 1.8G"]
    D4 --> D5["Playwright 531M"]
    D5 --> D6["bun · npm · worktrees"]
    D6 --> DR(["report: 9 done, 2 failed, nothing hidden"])

    style DR fill:#14532d,stroke:#22c55e,color:#fff
```

The other two defects were the same class of problem: a `rustup toolchain
uninstall` that removed toolchains two repos pinned in `rust-toolchain.toml`
(re-downloaded on the next build, so it reclaimed nothing lasting), and a
`cargo cache -a` line behind `|| true` that had been a silent no-op since the
tool was never installed. **A cleanup script that cannot report is a cleanup
script you cannot trust.**

---

## The idea

Three commitments, each aimed at one of those failure modes.

```mermaid
flowchart LR
    TOML["tasks.toml"] --> RES

    subgraph PLAN["plan — read-only, always runs first"]
        direction TB
        RES["resolve targets"] --> G{"guardrails"}
        G -->|allow| SZ["parallel du"]
        G -->|deny| RP["report the refusal"]
        G -->|missing| SK["skip, not an error"]
        SZ --> PL["Plan"]
        RP --> PL
        SK --> PL
    end

    PL --> OUT["stdout or --json"]
    PL ==>|"apply --yes"| AP

    subgraph APPLY["apply — one task at a time, failures isolated"]
        direction TB
        AP["per task"] --> MV["/usr/bin/trash"]
        AP --> CMD["bounded child process"]
        AP --> PR["git worktree prune"]
    end

    MV --> TR[["~/.Trash — reversible"]]
    CMD --> REP(["outcome report"])
    PR --> REP
    TR --> REP
```

**1 · Planning is not a mode.** `dclean` with no arguments produces a full plan
and touches nothing. Sizes are real (`st_blocks × 512`, matching `du`, so sparse
files and APFS compression are reported honestly), computed in parallel across
every target at once.

**2 · The guardrails sit below the tasks.** A task declares intent; it does not
get authority. A path is screened by the same ladder no matter which task asked,
and a refusal is printed rather than swallowed.

**3 · A task is a unit of failure.** One task failing, timing out, or being
refused changes nothing about the others. The exit code reflects it, the report
names it.

---

## The safety model

Every candidate path descends this ladder. `Deny` is the default for anything
surprising — a false deny costs you a skipped task, a false allow costs you a
home directory.

```mermaid
flowchart TD
    P["candidate path"] --> A{"absolute?"}
    A -->|no| DENY
    A -->|yes| B{"contains '..' ?"}
    B -->|yes| DENY
    B -->|no| C{"exists?"}
    C -->|no| MISS(["Missing — skip quietly"])
    C -->|yes| D{"is a symlink?"}
    D -->|yes| DENY
    D -->|no| E["canonicalize<br/>(resolve symlinked ancestors)"]
    E --> F{"on the protect list?"}
    F -->|yes| DENY
    F -->|no| G{"deep enough below $HOME?"}
    G -->|no| DENY
    G -->|yes| H{"inside an allowed root?"}
    H -->|no| DENY
    H -->|yes| I{"a mount point?"}
    I -->|yes| DENY
    I -->|no| OK(["Allow"])

    DENY(["Deny — reported, never trashed"])

    style DENY fill:#7f1d1d,stroke:#ef4444,color:#fff
    style OK fill:#14532d,stroke:#22c55e,color:#fff
    style MISS fill:#1e3a5f,stroke:#3b82f6,color:#fff
```

Two rungs are subtler than they look:

- **Canonicalize, then re-screen.** `~/Library/Caches/escape/x` looks in-root as
  a string. If `escape` is a symlink to `~/Documents`, it is not. The check runs
  on the resolved path, so a symlinked ancestor cannot smuggle a target past the
  root test.
- **`roots` and `protect` are different questions.** `~/Library/Caches` is a root
  *and* protected: its children may be trashed, the directory itself may not.

---

## Bounded execution

The bug that motivated this: `uv cache clean` blocking forever on a cache lock
held by a long-running `uvx` process, at 3:17 elapsed and 0.01s of CPU. A
cleanup tool must never be hostage to a child that will not finish.

```mermaid
stateDiagram-v2
    [*] --> Spawned
    Spawned --> Draining: stdin is /dev/null
    Draining --> Polling: stdout and stderr drained on threads
    Polling --> Polling: sleep 50ms
    Polling --> Exited: try_wait returned a status
    Polling --> Killed: deadline passed
    Exited --> Done: exit code 0
    Exited --> Failed: nonzero exit
    Killed --> Failed: timed out after N seconds
    Done --> [*]
    Failed --> [*]
```

All three parts are load-bearing. Stdin is `/dev/null`, so a command that decides
to prompt gets EOF instead of waiting on input nobody will supply. Both output
pipes are drained on their own threads, so a chatty command cannot deadlock by
filling a pipe buffer while the parent waits. And the wait is a poll against a
deadline, so a child blocked on a lock it will never get is killed and reported.

---

## Spec

### Commands

| Command | Effect |
| --- | --- |
| `dclean` / `dclean plan` | Resolve and size everything. Touches nothing. **Default.** |
| `dclean apply` | Execute. Prompts unless `--yes`. |
| `dclean list` | Every task in the manifest, with tier and kind. |
| `dclean doctor` | Mover, roots, and required programs — what's present, what isn't. |
| `dclean init` | Write the built-in manifest to `~/.config/dclean/tasks.toml`. |

### Flags

| Flag | Effect |
| --- | --- |
| `--tier safe\|ask` | Which tiers to include. Default `safe`. Comma-separated. |
| `--only ID,…` | Just these tasks. Overrides the tier filter. |
| `--skip ID,…` | Everything except these. |
| `--include-disabled` | Include tasks marked `enabled = false`. |
| `--manifest FILE` | Use a specific manifest. |
| `--json` | Machine-readable output, for `plan` and `apply` alike. |

Manifest resolution: `--manifest` → `~/.config/dclean/tasks.toml` → built-in.
`apply` exits **1** if any task failed, so it drops straight into CI or a cron job.

### Task kinds

| `kind` | Does | Key fields |
| --- | --- | --- |
| `trash` | Moves fixed paths to the Trash | `paths` |
| `keep_latest` | Keeps the `keep` newest glob matches, trashes the rest | `glob`, `keep` |
| `command` | Runs a program under a timeout; reclaim measured before/after | `program`, `args`, `cwd`, `measure`, `timeout_secs` |
| `git_worktree_prune` | Drops worktree records git has already orphaned | `repos` |

Common to all: `id`, `desc`, `tier` (`safe` \| `ask`, default `safe`),
`enabled` (default `true`), `note`. Unknown fields are a parse **error**, not a
shrug — a typo'd `path` for `paths` should never be a silent no-op.

### `[safety]`

| Field | Meaning |
| --- | --- |
| `roots` | A path outside every root is refused, whatever a task claims. |
| `protect` | Exact paths that may never be trashed, even though their children may. Defaults cover `$HOME`, its top-level directories, and the system roots. |
| `min_depth_below_home` | Minimum components below `$HOME`. Default `2`. |

```toml
[[task]]
id = "playwright-chromium"
tier = "safe"
kind = "keep_latest"
desc = "superseded Playwright Chromium builds"
glob = "~/Library/Caches/ms-playwright/chromium-*"
keep = 1
```

---

## Install

```bash
cargo install --path .
```

Needs `/usr/bin/trash` (macOS 14+). Point `DCLEAN_TRASH_BIN` at another mover if
you have one; `apply` refuses to start without a working one rather than falling
back to `rm`.

---

## Tests

30 tests: 20 unit, 10 end-to-end. The e2e suite drives the real binary against a
throwaway `$HOME` with a stub mover substituted for `/usr/bin/trash`, so it can
assert on exactly what *would* have been trashed without touching a real Trash.

```mermaid
flowchart LR
    subgraph U["unit — 20"]
        U1["guardrail ladder<br/>symlink escape, traversal,<br/>protect, depth, roots"]
        U2["manifest parsing<br/>unknown kind, typo'd field,<br/>duplicate id, bad tier"]
    end
    subgraph E["e2e — 10, real binary"]
        E1["plan mutates nothing"]
        E2["one task fails,<br/>the rest still run"]
        E3["guardrail violation<br/>never reaches the mover"]
        E4["wedged child killed<br/>at its timeout"]
    end
```

The load-bearing ones are `apply_completes_every_task_even_when_one_fails`,
which is the original `set -e` defect encoded as a regression test, and
`a_guardrail_violation_never_reaches_the_mover`, which points a manifest at
`$HOME` and asserts the mover was never invoked.

```bash
cargo test && cargo clippy --all-targets -- -D warnings
```
