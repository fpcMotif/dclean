# dclean in Blood

The same program as the Rust one in the folder above, written in [Blood](https://github.com/anomalyco/blood). It is a trial: Blood is pre-alpha and the Rust version is still the one to use. Nothing here changes the Rust code.

```
blood build dclean.main --release -o ./dclean   # needs Blood 0.0.22
blood test                                      # 35 unit tests
tools/e2e.sh                                    # the Rust end-to-end tests, run against this program
```

## What the compiler checks here

Reading and acting are two separate services in `src/services.blood`:

- `Probe` and `GitPreview` can look at the disk and ask git what is stale.
- `Actions` can move files to the Trash, run a command, or prune worktrees.

`plan` asks only for the first two, and `apply` is the only function that asks for `Actions`. A plan that tries to trash something does not compile. Tests replace the services with an in-memory disk and a recorder, so they never touch real files.

## Where things are

| File | Job |
| --- | --- |
| `src/guard.blood` | Decides whether a path may be trashed |
| `src/manifest.blood` | Reads the task file and refuses mistakes in it |
| `src/plan.blood`, `src/size.blood` | Works out what would be reclaimed |
| `src/apply.blood` | Carries out one planned item |
| `src/main.blood`, `src/report.blood` | Command line and output |
| `src/default_tasks.blood` | Copy of `../tasks.default.toml`; run `tools/sync-default-tasks.sh` after changing that file |

## Differences from the Rust version

- A command's time limit also stops the programs that command started. In the Rust version a leftover child can hold the run open past the limit.
- When a command times out, the message does not include what it had printed.
- Some error messages are worded differently, mainly for command-line mistakes.
- Files whose names are not valid UTF-8 are left out of sizes and are never matched by a pattern.

It has only been run on Linux, with a stand-in for `/usr/bin/trash`. It has not been run on macOS.
