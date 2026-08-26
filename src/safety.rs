use crate::manifest::Safety;
use std::collections::HashSet;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};

/// Outcome of screening one candidate path.
#[derive(Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Safe to trash.
    Allow,
    /// Nothing to do — not an error (already gone).
    Missing,
    /// Refused by a guardrail. Never trashed, always reported.
    Deny(String),
}

pub struct Guard {
    home: PathBuf,
    roots: Vec<PathBuf>,
    protect: HashSet<PathBuf>,
    min_depth: usize,
}

/// Resolve symlinked ancestors so comparisons are made on real paths. On macOS
/// this matters constantly: `/tmp` is a symlink to `/private/tmp`, and a home
/// directory can sit behind a firmlink.
fn real(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

impl Guard {
    pub fn new(home: &Path, safety: &Safety) -> Guard {
        Guard {
            home: real(home),
            roots: safety.roots.iter().map(|r| real(r)).collect(),
            protect: safety
                .protect
                .iter()
                .flat_map(|p| [real(p), p.clone()])
                .collect(),
            min_depth: safety.min_depth_below_home,
        }
    }

    /// Screen a path before it is handed to the trash. Deny is the default for
    /// anything surprising: the cost of a false deny is a skipped task, the cost
    /// of a false allow is somebody's home directory.
    pub fn check(&self, path: &Path) -> Verdict {
        if !path.is_absolute() {
            return Verdict::Deny("not an absolute path".into());
        }
        if path.components().any(|c| matches!(c, Component::ParentDir)) {
            return Verdict::Deny("contains `..`".into());
        }

        let md = match std::fs::symlink_metadata(path) {
            Ok(md) => md,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Verdict::Missing,
            Err(e) => return Verdict::Deny(format!("cannot stat: {e}")),
        };
        // Trashing a symlink would silently spare the real payload, and a
        // symlink pointing outside the roots is exactly how an allowed path
        // smuggles in a forbidden one.
        if md.file_type().is_symlink() {
            return Verdict::Deny("is a symlink".into());
        }

        let resolved = match path.canonicalize() {
            Ok(r) => r,
            Err(e) => return Verdict::Deny(format!("cannot canonicalize: {e}")),
        };

        if self.protect.contains(&resolved) || self.protect.contains(path) {
            return Verdict::Deny("protected path".into());
        }

        if let Some(depth) = depth_below(&self.home, &resolved) {
            if depth < self.min_depth {
                return Verdict::Deny(format!(
                    "only {depth} level(s) below home, minimum is {}",
                    self.min_depth
                ));
            }
        }

        if !self.roots.iter().any(|r| resolved.starts_with(r)) {
            return Verdict::Deny("outside every allowed root".into());
        }

        // A separate device means a mount point (external disk, network share,
        // firmlink). Those are never regenerable caches.
        if let Some(parent) = resolved.parent() {
            if let (Ok(a), Ok(b)) = (std::fs::metadata(&resolved), std::fs::metadata(parent)) {
                if a.dev() != b.dev() {
                    return Verdict::Deny("is a mount point".into());
                }
            }
        }

        Verdict::Allow
    }
}

fn depth_below(home: &Path, path: &Path) -> Option<usize> {
    path.strip_prefix(home).ok().map(|r| r.components().count())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture {
        _dir: tempfile::TempDir,
        home: PathBuf,
        guard: Guard,
    }

    /// A home directory with one allowed root (`Library/Caches`) and one
    /// off-limits neighbour (`Documents`).
    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().to_path_buf();
        std::fs::create_dir_all(home.join("Library/Caches/app/inner")).unwrap();
        std::fs::create_dir_all(home.join("Documents")).unwrap();
        std::fs::write(home.join("Documents/precious.txt"), b"keep me").unwrap();
        std::fs::write(home.join("Library/Caches/app/inner/blob"), b"junk").unwrap();

        let safety = Safety {
            roots: vec![home.join("Library/Caches")],
            protect: vec![
                home.clone(),
                home.join("Library/Caches"),
                home.join("Documents"),
            ],
            min_depth_below_home: 2,
        };
        let guard = Guard::new(&home, &safety);
        Fixture {
            _dir: dir,
            home,
            guard,
        }
    }

    fn denied(v: Verdict) -> String {
        match v {
            Verdict::Deny(why) => why,
            other => panic!("expected Deny, got {other:?}"),
        }
    }

    #[test]
    fn allows_a_cache_directory_inside_a_root() {
        let f = fixture();
        assert_eq!(
            f.guard.check(&f.home.join("Library/Caches/app")),
            Verdict::Allow
        );
    }

    #[test]
    fn refuses_the_home_directory_itself() {
        let f = fixture();
        assert_eq!(denied(f.guard.check(&f.home)), "protected path");
    }

    #[test]
    fn refuses_a_protected_root_even_though_its_children_are_allowed() {
        let f = fixture();
        assert_eq!(
            denied(f.guard.check(&f.home.join("Library/Caches"))),
            "protected path"
        );
    }

    #[test]
    fn refuses_paths_outside_every_root() {
        let f = fixture();
        assert_eq!(
            denied(f.guard.check(&f.home.join("Documents/precious.txt"))),
            "outside every allowed root"
        );
        std::fs::create_dir_all(f.home.join("Elsewhere/deep")).unwrap();
        assert_eq!(
            denied(f.guard.check(&f.home.join("Elsewhere/deep"))),
            "outside every allowed root"
        );
    }

    #[test]
    fn refuses_a_symlink_rather_than_trashing_the_link() {
        let f = fixture();
        let link = f.home.join("Library/Caches/link");
        std::os::unix::fs::symlink(f.home.join("Documents"), &link).unwrap();
        assert_eq!(denied(f.guard.check(&link)), "is a symlink");
    }

    #[test]
    fn refuses_a_path_that_escapes_its_root_through_a_symlinked_parent() {
        let f = fixture();
        // Library/Caches/escape -> Documents, so escape/precious.txt looks
        // in-root by string but resolves outside it.
        std::os::unix::fs::symlink(
            f.home.join("Documents"),
            f.home.join("Library/Caches/escape"),
        )
        .unwrap();
        let sneaky = f.home.join("Library/Caches/escape/precious.txt");
        assert_eq!(denied(f.guard.check(&sneaky)), "outside every allowed root");

        // The symlink itself is refused on its own terms, so neither the link
        // nor anything behind it can be reached.
        assert_eq!(
            denied(f.guard.check(&f.home.join("Library/Caches/escape"))),
            "is a symlink"
        );
        assert!(f.home.join("Documents/precious.txt").exists());
    }

    #[test]
    fn refuses_parent_dir_traversal() {
        let f = fixture();
        let sneaky = f.home.join("Library/Caches/../../Documents");
        assert_eq!(denied(f.guard.check(&sneaky)), "contains `..`");
    }

    #[test]
    fn refuses_relative_paths() {
        let f = fixture();
        assert_eq!(
            denied(f.guard.check(Path::new("Library/Caches/app"))),
            "not an absolute path"
        );
    }

    #[test]
    fn enforces_minimum_depth_below_home() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().to_path_buf();
        std::fs::create_dir_all(home.join("Shallow")).unwrap();
        let safety = Safety {
            roots: vec![home.clone()],
            protect: vec![],
            min_depth_below_home: 2,
        };
        let guard = Guard::new(&home, &safety);
        assert!(denied(guard.check(&home.join("Shallow"))).starts_with("only 1 level"));
    }

    #[test]
    fn reports_absent_paths_as_missing_not_as_failure() {
        let f = fixture();
        assert_eq!(
            f.guard.check(&f.home.join("Library/Caches/never-existed")),
            Verdict::Missing
        );
    }
}
