use anyhow::{bail, Context, Result};
use serde::Deserialize;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, clap::ValueEnum)]
pub enum Tier {
    Safe,
    Ask,
}

impl Tier {
    pub fn parse(s: &str) -> Result<Tier> {
        match s {
            "safe" => Ok(Tier::Safe),
            "ask" => Ok(Tier::Ask),
            other => bail!("unknown tier {other:?} (expected \"safe\" or \"ask\")"),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Tier::Safe => "safe",
            Tier::Ask => "ask",
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawManifest {
    #[serde(default)]
    safety: RawSafety,
    #[serde(default, rename = "task")]
    tasks: Vec<RawTask>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSafety {
    #[serde(default)]
    roots: Vec<String>,
    #[serde(default)]
    protect: Vec<String>,
    min_depth_below_home: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTask {
    id: String,
    desc: String,
    kind: String,
    #[serde(default = "default_tier")]
    tier: String,
    #[serde(default = "default_true")]
    enabled: bool,
    #[serde(default)]
    note: Option<String>,
    #[serde(default)]
    paths: Vec<String>,
    #[serde(default)]
    glob: Option<String>,
    #[serde(default)]
    keep: Option<usize>,
    #[serde(default)]
    program: Option<String>,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    measure: Option<String>,
    #[serde(default)]
    timeout_secs: Option<u64>,
    #[serde(default)]
    repos: Vec<String>,
}

/// A cleanup command that has not finished in five minutes is wedged, not slow.
pub const DEFAULT_TIMEOUT_SECS: u64 = 300;

fn default_tier() -> String {
    "safe".into()
}

fn default_true() -> bool {
    true
}

#[derive(Debug)]
pub struct Manifest {
    pub safety: Safety,
    pub tasks: Vec<Task>,
}

#[derive(Debug)]
pub struct Safety {
    pub roots: Vec<PathBuf>,
    pub protect: Vec<PathBuf>,
    pub min_depth_below_home: usize,
}

#[derive(Debug)]
pub struct Task {
    pub id: String,
    pub desc: String,
    pub tier: Tier,
    pub enabled: bool,
    pub note: Option<String>,
    pub action: Action,
}

#[derive(Debug)]
pub enum Action {
    /// Move a fixed set of paths to the Trash.
    Trash { paths: Vec<PathBuf> },
    /// Keep the `keep` most recently modified matches, trash the rest.
    KeepLatest { pattern: String, keep: usize },
    /// Run an external command; reclaim measured by sizing `measure` before/after.
    Command {
        program: String,
        args: Vec<String>,
        cwd: Option<PathBuf>,
        measure: Option<PathBuf>,
        timeout: std::time::Duration,
    },
    /// `git worktree prune` across a set of repos.
    GitWorktreePrune { repos: Vec<PathBuf> },
}

/// Expand a leading `~` and reject anything still relative.
pub fn expand(raw: &str, home: &Path) -> Result<PathBuf> {
    let p = if raw == "~" {
        home.to_path_buf()
    } else if let Some(rest) = raw.strip_prefix("~/") {
        home.join(rest)
    } else {
        PathBuf::from(raw)
    };
    if !p.is_absolute() {
        bail!("path {raw:?} is not absolute (use an absolute path or a leading ~/)");
    }
    Ok(p)
}

impl Manifest {
    pub fn parse(text: &str, home: &Path) -> Result<Manifest> {
        let raw: RawManifest = toml::from_str(text).context("parsing manifest TOML")?;

        let roots = if raw.safety.roots.is_empty() {
            default_roots(home)
        } else {
            raw.safety
                .roots
                .iter()
                .map(|r| expand(r, home))
                .collect::<Result<_>>()?
        };
        let mut protect = default_protect(home);
        for p in &raw.safety.protect {
            protect.push(expand(p, home)?);
        }
        // A root grants access to its children, never to itself. Declaring
        // `~/src` as a root must not make `~/src` trashable.
        protect.extend(roots.iter().cloned());

        let mut tasks = Vec::with_capacity(raw.tasks.len());
        for t in raw.tasks {
            tasks.push(compile(t, home)?);
        }

        let mut seen = std::collections::HashSet::new();
        for t in &tasks {
            if !seen.insert(t.id.clone()) {
                bail!("duplicate task id {:?}", t.id);
            }
        }

        Ok(Manifest {
            safety: Safety {
                roots,
                protect,
                min_depth_below_home: raw.safety.min_depth_below_home.unwrap_or(2),
            },
            tasks,
        })
    }
}

fn compile(t: RawTask, home: &Path) -> Result<Task> {
    let ctx = format!("task {:?}", t.id);
    let action = match t.kind.as_str() {
        "trash" => {
            if t.paths.is_empty() {
                bail!("{ctx}: kind=\"trash\" requires a non-empty `paths`");
            }
            Action::Trash {
                paths: t
                    .paths
                    .iter()
                    .map(|p| expand(p, home))
                    .collect::<Result<_>>()
                    .context(ctx.clone())?,
            }
        }
        "keep_latest" => {
            let pattern = t
                .glob
                .as_deref()
                .with_context(|| format!("{ctx}: kind=\"keep_latest\" requires `glob`"))?;
            let keep = t.keep.unwrap_or(1);
            if keep == 0 {
                bail!("{ctx}: `keep` must be >= 1 (use kind=\"trash\" to remove everything)");
            }
            Action::KeepLatest {
                pattern: expand(pattern, home)?.to_string_lossy().into_owned(),
                keep,
            }
        }
        "command" => {
            let program = t
                .program
                .clone()
                .with_context(|| format!("{ctx}: kind=\"command\" requires `program`"))?;
            Action::Command {
                program,
                args: t.args.clone(),
                cwd: t.cwd.as_deref().map(|c| expand(c, home)).transpose()?,
                measure: t.measure.as_deref().map(|m| expand(m, home)).transpose()?,
                timeout: std::time::Duration::from_secs(
                    t.timeout_secs.unwrap_or(DEFAULT_TIMEOUT_SECS),
                ),
            }
        }
        "git_worktree_prune" => {
            if t.repos.is_empty() {
                bail!("{ctx}: kind=\"git_worktree_prune\" requires a non-empty `repos`");
            }
            Action::GitWorktreePrune {
                repos: t
                    .repos
                    .iter()
                    .map(|p| expand(p, home))
                    .collect::<Result<_>>()?,
            }
        }
        other => bail!("{ctx}: unknown kind {other:?}"),
    };

    Ok(Task {
        tier: Tier::parse(&t.tier).context(ctx)?,
        id: t.id,
        desc: t.desc,
        enabled: t.enabled,
        note: t.note,
        action,
    })
}

fn default_roots(home: &Path) -> Vec<PathBuf> {
    [
        "Library/Caches",
        "Library/Logs",
        "Library/Developer",
        "Library/Application Support/Caches",
        "Downloads",
        ".cache",
        ".npm",
        ".bun",
        ".cargo",
        ".rustup",
    ]
    .iter()
    .map(|r| home.join(r))
    .collect()
}

/// Exact paths that may never be trashed, even though their children are in-root.
fn default_protect(home: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = [
        "Library",
        "Library/Caches",
        "Library/Developer",
        "Library/Application Support",
        "Downloads",
        "Documents",
        "Desktop",
        "Movies",
        "Music",
        "Pictures",
        ".cache",
        ".config",
        ".ssh",
        ".gnupg",
        ".cargo",
        ".rustup",
        ".npm",
        ".bun",
    ]
    .iter()
    .map(|r| home.join(r))
    .collect();
    v.push(home.to_path_buf());
    v.extend(
        [
            "/",
            "/System",
            "/Users",
            "/Applications",
            "/Library",
            "/usr",
            "/var",
            "/etc",
            "/opt",
        ]
        .iter()
        .map(PathBuf::from),
    );
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home() -> PathBuf {
        PathBuf::from("/Users/tester")
    }

    fn parse(text: &str) -> Result<Manifest> {
        Manifest::parse(text, &home())
    }

    #[test]
    fn the_shipped_manifest_parses() {
        let m = parse(include_str!("../tasks.default.toml")).expect("built-in manifest is valid");
        assert!(m.tasks.len() > 10);
        assert!(m.tasks.iter().any(|t| t.id == "xcode-deriveddata"));

        // The shipped manifest must stay generic: nothing in it may name a
        // path that only exists on the machine it was written on.
        for t in &m.tasks {
            if let Action::Trash { paths } = &t.action {
                for p in paths {
                    assert!(
                        p.starts_with(home()),
                        "task {:?} escapes $HOME: {}",
                        t.id,
                        p.display()
                    );
                }
            }
        }

        // A task shipped disabled has to explain itself, or nobody can tell
        // whether enabling it is safe.
        for t in m.tasks.iter().filter(|t| !t.enabled) {
            assert!(t.note.is_some(), "disabled task {:?} has no note", t.id);
        }

        // Anything destructive enough to need opting into is on the ask tier.
        let erase = m.tasks.iter().find(|t| t.id == "sim-erase-all").unwrap();
        assert_eq!(erase.tier, Tier::Ask);
        assert!(!erase.enabled);
    }

    #[test]
    fn expands_a_leading_tilde() {
        let m = parse(
            r#"
            [[task]]
            id = "a"
            desc = "d"
            kind = "trash"
            paths = ["~/Library/Caches/thing"]
            "#,
        )
        .unwrap();
        match &m.tasks[0].action {
            Action::Trash { paths } => {
                assert_eq!(paths[0], home().join("Library/Caches/thing"))
            }
            other => panic!("wrong action: {other:?}"),
        }
    }

    #[test]
    fn rejects_a_relative_path() {
        let err = parse(
            r#"
            [[task]]
            id = "a"
            desc = "d"
            kind = "trash"
            paths = ["Library/Caches/thing"]
            "#,
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("not absolute"), "{err:#}");
    }

    #[test]
    fn rejects_an_unknown_kind() {
        let err = parse(
            r#"
            [[task]]
            id = "a"
            desc = "d"
            kind = "nuke"
            "#,
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("unknown kind"), "{err:#}");
    }

    #[test]
    fn rejects_a_misspelled_field_instead_of_ignoring_it() {
        let err = parse(
            r#"
            [[task]]
            id = "a"
            desc = "d"
            kind = "trash"
            path = ["~/Library/Caches/thing"]
            "#,
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("unknown field"), "{err:#}");
    }

    #[test]
    fn rejects_duplicate_task_ids() {
        let err = parse(
            r#"
            [[task]]
            id = "a"
            desc = "d"
            kind = "trash"
            paths = ["~/Library/Caches/one"]
            [[task]]
            id = "a"
            desc = "d"
            kind = "trash"
            paths = ["~/Library/Caches/two"]
            "#,
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("duplicate task id"), "{err:#}");
    }

    #[test]
    fn rejects_keep_latest_with_keep_zero() {
        let err = parse(
            r#"
            [[task]]
            id = "a"
            desc = "d"
            kind = "keep_latest"
            glob = "~/Library/Caches/v-*"
            keep = 0
            "#,
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("must be >= 1"), "{err:#}");
    }

    #[test]
    fn rejects_an_empty_trash_task() {
        let err = parse(
            r#"
            [[task]]
            id = "a"
            desc = "d"
            kind = "trash"
            "#,
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("non-empty"), "{err:#}");
    }

    #[test]
    fn rejects_an_unknown_tier() {
        let err = parse(
            r#"
            [[task]]
            id = "a"
            desc = "d"
            kind = "trash"
            tier = "yolo"
            paths = ["~/Library/Caches/thing"]
            "#,
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("unknown tier"), "{err:#}");
    }

    #[test]
    fn every_declared_root_is_protected_from_being_trashed_itself() {
        let m = parse(
            r#"
            [safety]
            roots = ["~/src", "~/Library/Caches"]

            [[task]]
            id = "a"
            desc = "d"
            kind = "trash"
            paths = ["~/src/project/target"]
            "#,
        )
        .unwrap();
        assert!(m.safety.protect.contains(&home().join("src")));
        assert!(m.safety.protect.contains(&home().join("Library/Caches")));
    }

    #[test]
    fn protects_home_and_its_top_level_directories_by_default() {
        let m = parse("").unwrap();
        for p in [
            home(),
            home().join("Documents"),
            home().join("Library"),
            home().join("Library/Caches"),
            home().join("Downloads"),
            PathBuf::from("/"),
        ] {
            assert!(
                m.safety.protect.contains(&p),
                "{} not protected",
                p.display()
            );
        }
    }
}
