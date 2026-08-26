use crate::manifest::{Action, Manifest, Task, Tier};
use crate::safety::{Guard, Verdict};
use crate::size::on_disk;
use rayon::prelude::*;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// The macOS-supplied mover. Everything destructive in this program goes
/// through it: files land in ~/.Trash with put-back metadata intact.
pub const DEFAULT_TRASH_BIN: &str = "/usr/bin/trash";

/// Overridable so the end-to-end tests can observe what would be trashed, and
/// so a user on a system without `/usr/bin/trash` can supply their own mover.
pub fn trash_bin() -> PathBuf {
    std::env::var_os("DCLEAN_TRASH_BIN")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_TRASH_BIN))
}

/// Keep each `trash` invocation well under ARG_MAX.
const TRASH_BATCH: usize = 64;

pub struct Target {
    pub path: PathBuf,
    pub bytes: u64,
}

pub struct PruneRepo {
    pub path: PathBuf,
    pub prunable: Vec<String>,
    pub before: u64,
    pub error: Option<String>,
}

pub enum Detail {
    Trash {
        targets: Vec<Target>,
        denied: Vec<(PathBuf, String)>,
        missing: Vec<PathBuf>,
    },
    Command {
        program: String,
        resolved: Option<PathBuf>,
        args: Vec<String>,
        cwd: Option<PathBuf>,
        cwd_missing: bool,
        measure: Option<PathBuf>,
        before: Option<u64>,
        timeout: Duration,
    },
    Prune {
        repos: Vec<PruneRepo>,
    },
}

pub struct Item {
    pub id: String,
    pub desc: String,
    pub tier: Tier,
    pub note: Option<String>,
    pub detail: Detail,
}

impl Item {
    /// Bytes this item is expected to reclaim. `None` when the amount cannot be
    /// known until the command has run.
    pub fn estimate(&self) -> Option<u64> {
        match &self.detail {
            Detail::Trash { targets, .. } => Some(targets.iter().map(|t| t.bytes).sum()),
            Detail::Command { before, .. } => *before,
            Detail::Prune { repos, .. } => Some(repos.iter().map(|r| r.before).sum()),
        }
    }

    /// Whether apply would actually do anything.
    pub fn actionable(&self) -> bool {
        match &self.detail {
            Detail::Trash { targets, .. } => !targets.is_empty(),
            Detail::Command {
                resolved,
                cwd_missing,
                ..
            } => resolved.is_some() && !cwd_missing,
            Detail::Prune { repos, .. } => repos.iter().any(|r| !r.prunable.is_empty()),
        }
    }

    pub fn blocked_reason(&self) -> Option<String> {
        match &self.detail {
            Detail::Trash {
                targets, denied, ..
            } if targets.is_empty() => {
                if denied.is_empty() {
                    Some("nothing left to trash".into())
                } else {
                    Some(format!("{} path(s) refused by guardrails", denied.len()))
                }
            }
            Detail::Command {
                program,
                resolved: None,
                ..
            } => Some(format!("`{program}` not on PATH")),
            Detail::Command {
                cwd_missing: true,
                cwd,
                ..
            } => Some(format!(
                "working directory {} does not exist",
                cwd.as_ref()
                    .map(|c| c.display().to_string())
                    .unwrap_or_default()
            )),
            Detail::Prune { repos } if repos.iter().all(|r| r.prunable.is_empty()) => {
                Some("no prunable worktrees".into())
            }
            _ => None,
        }
    }
}

pub struct Plan {
    pub items: Vec<Item>,
}

impl Plan {
    pub fn total(&self) -> u64 {
        self.items
            .iter()
            .filter(|i| i.actionable())
            .filter_map(|i| i.estimate())
            .sum()
    }
}

/// Resolve every selected task into concrete targets, sizing them in parallel.
/// Nothing here mutates the filesystem.
pub fn plan(manifest: &Manifest, home: &Path, selected: &[&Task]) -> Plan {
    let guard = Guard::new(home, &manifest.safety);
    let items = selected
        .par_iter()
        .map(|t| resolve(t, &guard))
        .collect::<Vec<_>>();
    Plan { items }
}

fn resolve(task: &Task, guard: &Guard) -> Item {
    let detail = match &task.action {
        Action::Trash { paths } => screen(paths.clone(), guard),
        Action::KeepLatest { pattern, keep } => {
            let mut matches: Vec<(PathBuf, std::time::SystemTime)> = glob::glob(pattern)
                .map(|it| it.filter_map(|e| e.ok()).collect::<Vec<_>>())
                .unwrap_or_default()
                .into_iter()
                .filter_map(|p| {
                    let mtime = std::fs::symlink_metadata(&p)
                        .and_then(|m| m.modified())
                        .ok()?;
                    Some((p, mtime))
                })
                .collect();
            // Newest first, then drop the ones we keep.
            matches.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            let doomed = matches.into_iter().skip(*keep).map(|(p, _)| p).collect();
            screen(doomed, guard)
        }
        Action::Command {
            program,
            args,
            cwd,
            measure,
            timeout,
        } => {
            let cwd_missing = cwd.as_ref().is_some_and(|c| !c.exists());
            Detail::Command {
                program: program.clone(),
                resolved: which(program),
                args: args.clone(),
                cwd: cwd.clone(),
                cwd_missing,
                measure: measure.clone(),
                before: measure.as_ref().map(|m| on_disk(m)),
                timeout: *timeout,
            }
        }
        Action::GitWorktreePrune { repos } => Detail::Prune {
            repos: repos.par_iter().map(|r| prune_preview(r)).collect(),
        },
    };

    Item {
        id: task.id.clone(),
        desc: task.desc.clone(),
        tier: task.tier,
        note: task.note.clone(),
        detail,
    }
}

fn screen(paths: Vec<PathBuf>, guard: &Guard) -> Detail {
    let mut allowed = Vec::new();
    let mut denied = Vec::new();
    let mut missing = Vec::new();
    for p in paths {
        match guard.check(&p) {
            Verdict::Allow => allowed.push(p),
            Verdict::Missing => missing.push(p),
            Verdict::Deny(why) => denied.push((p, why)),
        }
    }
    let targets = allowed
        .into_par_iter()
        .map(|p| {
            let bytes = on_disk(&p);
            Target { path: p, bytes }
        })
        .collect();
    Detail::Trash {
        targets,
        denied,
        missing,
    }
}

fn prune_preview(repo: &Path) -> PruneRepo {
    let admin = repo.join(".git/worktrees");
    if !repo.join(".git").exists() {
        return PruneRepo {
            path: repo.to_path_buf(),
            prunable: Vec::new(),
            before: 0,
            error: Some("not a git repository".into()),
        };
    }
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["worktree", "prune", "-n", "-v"])
        .output();
    match out {
        Ok(o) => {
            let mut text = String::from_utf8_lossy(&o.stdout).into_owned();
            text.push_str(&String::from_utf8_lossy(&o.stderr));
            PruneRepo {
                path: repo.to_path_buf(),
                prunable: text
                    .lines()
                    .filter(|l| !l.trim().is_empty())
                    .map(str::to_owned)
                    .collect(),
                before: on_disk(&admin),
                error: (!o.status.success()).then(|| format!("git exited {}", o.status)),
            }
        }
        Err(e) => PruneRepo {
            path: repo.to_path_buf(),
            prunable: Vec::new(),
            before: 0,
            error: Some(e.to_string()),
        },
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Done,
    Skipped,
    Failed,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Done => "done",
            Status::Skipped => "skip",
            Status::Failed => "FAIL",
        }
    }
}

pub struct Outcome {
    pub id: String,
    pub status: Status,
    pub reclaimed: u64,
    pub message: String,
}

/// Execute one item. A failure is recorded and returned — it never aborts the
/// run, which is the single biggest difference from the shell script this
/// replaces.
pub fn apply(item: &Item) -> Outcome {
    let id = item.id.clone();
    if let Some(reason) = item.blocked_reason() {
        return Outcome {
            id,
            status: Status::Skipped,
            reclaimed: 0,
            message: reason,
        };
    }

    match &item.detail {
        Detail::Trash { targets, .. } => {
            let mut reclaimed = 0;
            let mut errors = Vec::new();
            let mover = trash_bin();
            for chunk in targets.chunks(TRASH_BATCH) {
                let out = Command::new(&mover)
                    .args(chunk.iter().map(|t| &t.path))
                    .output();
                match out {
                    Ok(o) if o.status.success() => {
                        reclaimed += chunk.iter().map(|t| t.bytes).sum::<u64>()
                    }
                    Ok(o) => errors.push(first_line(&String::from_utf8_lossy(&o.stderr))),
                    Err(e) => errors.push(e.to_string()),
                }
            }
            if errors.is_empty() {
                Outcome {
                    id,
                    status: Status::Done,
                    reclaimed,
                    message: format!("{} item(s) trashed", targets.len()),
                }
            } else {
                Outcome {
                    id,
                    status: Status::Failed,
                    reclaimed,
                    message: errors.join("; "),
                }
            }
        }

        Detail::Command {
            resolved,
            args,
            cwd,
            measure,
            before,
            timeout,
            ..
        } => {
            let program = resolved.as_ref().expect("blocked_reason covers None");
            let mut cmd = Command::new(program);
            cmd.args(args);
            if let Some(dir) = cwd {
                cmd.current_dir(dir);
            }
            match bounded_output(&mut cmd, *timeout) {
                Ok(o) => {
                    let after = measure.as_ref().map(|m| on_disk(m));
                    let reclaimed = match (before, after) {
                        (Some(b), Some(a)) => b.saturating_sub(a),
                        _ => 0,
                    };
                    if o.timed_out {
                        Outcome {
                            id,
                            status: Status::Failed,
                            reclaimed,
                            message: format!(
                                "timed out after {}s and was killed{}",
                                timeout.as_secs(),
                                match first_line(&o.stderr) {
                                    m if m == "(no output)" => String::new(),
                                    m => format!(": {m}"),
                                }
                            ),
                        }
                    } else if o.status.is_some_and(|s| s.success()) {
                        Outcome {
                            id,
                            status: Status::Done,
                            reclaimed,
                            message: String::new(),
                        }
                    } else {
                        Outcome {
                            id,
                            status: Status::Failed,
                            reclaimed,
                            message: first_line(&o.stderr),
                        }
                    }
                }
                Err(e) => Outcome {
                    id,
                    status: Status::Failed,
                    reclaimed: 0,
                    message: e.to_string(),
                },
            }
        }

        Detail::Prune { repos } => {
            let mut reclaimed = 0;
            let mut errors = Vec::new();
            let mut pruned = 0;
            for repo in repos {
                if repo.prunable.is_empty() {
                    continue;
                }
                let out = Command::new("git")
                    .arg("-C")
                    .arg(&repo.path)
                    .args(["worktree", "prune", "-v"])
                    .output();
                match out {
                    Ok(o) if o.status.success() => {
                        pruned += repo.prunable.len();
                        reclaimed += repo
                            .before
                            .saturating_sub(on_disk(&repo.path.join(".git/worktrees")));
                    }
                    Ok(o) => errors.push(first_line(&String::from_utf8_lossy(&o.stderr))),
                    Err(e) => errors.push(e.to_string()),
                }
            }
            Outcome {
                id,
                status: if errors.is_empty() {
                    Status::Done
                } else {
                    Status::Failed
                },
                reclaimed,
                message: if errors.is_empty() {
                    format!("{pruned} worktree record(s) pruned")
                } else {
                    errors.join("; ")
                },
            }
        }
    }
}

pub struct Bounded {
    pub status: Option<std::process::ExitStatus>,
    pub stderr: String,
    pub timed_out: bool,
}

/// Run a child with a wall-clock ceiling.
///
/// Three things here are load-bearing. Stdin is `/dev/null`, so a command that
/// decides to prompt gets EOF instead of blocking forever. Both output pipes
/// are drained on their own threads, so a chatty command cannot deadlock by
/// filling a pipe buffer while we wait. And the wait is a poll against a
/// deadline, so a child blocked on a lock it will never get — `uv cache clean`
/// waiting on a running MCP server, say — is killed and reported rather than
/// hanging the whole cleanup.
fn bounded_output(cmd: &mut Command, timeout: Duration) -> std::io::Result<Bounded> {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;

    let mut out = child.stdout.take();
    let mut err = child.stderr.take();
    let drain_out = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(p) = out.as_mut() {
            let _ = p.read_to_end(&mut buf);
        }
        buf
    });
    let drain_err = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(p) = err.as_mut() {
            let _ = p.read_to_end(&mut buf);
        }
        buf
    });

    let deadline = Instant::now() + timeout;
    let mut timed_out = false;
    let status = loop {
        match child.try_wait()? {
            Some(status) => break Some(status),
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                timed_out = true;
                break None;
            }
            None => std::thread::sleep(Duration::from_millis(50)),
        }
    };

    // Killing the child closes both pipes, so the drain threads always finish.
    let stderr_bytes = drain_err.join().unwrap_or_default();
    let _ = drain_out.join();

    Ok(Bounded {
        status,
        stderr: String::from_utf8_lossy(&stderr_bytes).into_owned(),
        timed_out,
    })
}

fn first_line(s: &str) -> String {
    s.lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("(no output)")
        .trim()
        .to_string()
}

/// Resolve a program name against PATH without spawning a shell.
pub fn which(program: &str) -> Option<PathBuf> {
    if program.contains('/') {
        let p = PathBuf::from(program);
        return p.is_file().then_some(p);
    }
    std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths).find_map(|dir| {
            let cand = dir.join(program);
            cand.is_file().then_some(cand)
        })
    })
}
