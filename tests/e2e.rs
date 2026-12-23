//! End-to-end tests. Every one of these drives the real binary against a
//! throwaway HOME, with a stub mover substituted for /usr/bin/trash so the
//! machine's actual Trash is never touched.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn bin() -> PathBuf {
    std::env::var_os("DCLEAN_BIN")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_dclean")))
}

struct Sandbox {
    _dir: tempfile::TempDir,
    home: PathBuf,
    trashcan: PathBuf,
    mover: PathBuf,
    manifest: PathBuf,
}

fn write(path: &Path, bytes: &[u8]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, bytes).unwrap();
}

fn git(repo: &Path, args: &[&str]) -> Output {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args([
            "-c",
            "user.email=t@example.invalid",
            "-c",
            "user.name=tester",
        ])
        .args(args)
        .output()
        .expect("git must be installed to run the e2e suite");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    out
}

impl Sandbox {
    fn build() -> Sandbox {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let home = root.join("home");
        let trashcan = root.join("trashcan");
        std::fs::create_dir_all(&trashcan).unwrap();

        // Two cache trees: one plain, one whose sibling path does not exist.
        write(&home.join("Library/Caches/wechat/update.bin"), &[7u8; 4096]);
        write(
            &home.join("Library/Caches/sparkle/payload.bin"),
            &[7u8; 8192],
        );

        // Versioned builds, oldest first so mtime order is unambiguous.
        for v in ["build-1", "build-2", "build-3"] {
            write(
                &home.join("Library/Caches/versioned").join(v).join("bin"),
                &[1u8; 2048],
            );
            std::thread::sleep(std::time::Duration::from_millis(25));
        }

        write(&home.join("Downloads/installer.dmg"), &[3u8; 16384]);
        write(&home.join("Documents/precious.txt"), b"do not touch");
        write(&home.join("work/target/artifact.o"), &[9u8; 32768]);

        // A repo with a worktree whose directory has been deleted underneath
        // it: exactly the state `git worktree prune` exists to clean up.
        let repo = home.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q"]);
        git(&repo, &["commit", "-q", "--allow-empty", "-m", "root"]);
        git(&repo, &["worktree", "add", "-q", "-b", "wt", "../wt"]);
        std::fs::remove_dir_all(home.join("wt")).unwrap();

        // Stub mover: same contract as /usr/bin/trash, observable afterwards.
        let mover = root.join("stub-trash.sh");
        std::fs::write(
            &mover,
            format!(
                "#!/bin/sh\nset -e\nfor f in \"$@\"; do mv \"$f\" '{}/' || exit 5; done\n",
                trashcan.display()
            ),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&mover, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        let manifest = root.join("tasks.toml");
        std::fs::write(&manifest, manifest_text(&home)).unwrap();

        Sandbox {
            _dir: dir,
            home,
            trashcan,
            mover,
            manifest,
        }
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(bin())
            .args(args)
            .arg("--manifest")
            .arg(&self.manifest)
            .env("HOME", &self.home)
            .env("DCLEAN_TRASH_BIN", &self.mover)
            .output()
            .unwrap()
    }

    fn trashed(&self) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(&self.trashcan)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }
}

/// Task order is deliberate: `broken-command` sits between two working tasks so
/// the suite proves a mid-run failure does not abort the ones after it — the
/// exact defect in the shell script this tool replaces.
fn manifest_text(home: &Path) -> String {
    let target = home.join("work/target");
    format!(
        r#"
[safety]
roots = ["~/Library/Caches", "~/Downloads", "~/work"]
min_depth_below_home = 2

[[task]]
id = "wechat"
desc = "plain trash"
kind = "trash"
paths = ["~/Library/Caches/wechat"]

[[task]]
id = "half-missing"
desc = "one real path, one already gone"
kind = "trash"
paths = ["~/Library/Caches/sparkle", "~/Library/Caches/does-not-exist"]

[[task]]
id = "out-of-bounds"
desc = "target outside every root"
kind = "trash"
paths = ["~/Documents/precious.txt"]

[[task]]
id = "versioned"
desc = "keep only the newest build"
kind = "keep_latest"
glob = "~/Library/Caches/versioned/build-*"
keep = 1

[[task]]
id = "broken-command"
desc = "a command that fails"
kind = "command"
program = "/bin/sh"
args = ["-c", "echo boom >&2; exit 3"]

[[task]]
id = "clean-target"
desc = "command that reclaims a measured directory"
kind = "command"
program = "/bin/rm"
args = ["-rf", "{target}"]
measure = "~/work/target"

[[task]]
id = "worktrees"
desc = "prune stale worktree records"
kind = "git_worktree_prune"
repos = ["~/repo"]

[[task]]
id = "missing-program"
desc = "program that is not installed"
kind = "command"
program = "definitely-not-a-real-program-xyz"

[[task]]
id = "ask-only"
desc = "should not run at the safe tier"
tier = "ask"
kind = "trash"
paths = ["~/Downloads/installer.dmg"]

[[task]]
id = "disabled"
desc = "should not run unless explicitly included"
enabled = false
kind = "trash"
paths = ["~/Downloads/installer.dmg"]
"#,
        target = target.display()
    )
}

fn json(out: &Output) -> serde_json::Value {
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "expected JSON on stdout: {e}\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    })
}

fn item<'a>(v: &'a serde_json::Value, id: &str) -> &'a serde_json::Value {
    v["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["id"] == id)
        .unwrap_or_else(|| panic!("no item {id} in plan"))
}

fn outcome<'a>(v: &'a serde_json::Value, id: &str) -> &'a serde_json::Value {
    v["outcomes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["id"] == id)
        .unwrap_or_else(|| panic!("no outcome {id}"))
}

#[test]
fn plan_reports_targets_without_touching_anything() {
    let s = Sandbox::build();
    let out = s.run(&["plan", "--json"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v = json(&out);

    assert!(item(&v, "wechat")["actionable"].as_bool().unwrap());
    assert!(item(&v, "wechat")["estimate_bytes"].as_u64().unwrap() >= 4096);

    // Refused, and the reason is reported rather than swallowed.
    let oob = item(&v, "out-of-bounds");
    assert!(!oob["actionable"].as_bool().unwrap());
    assert!(oob["blocked"].as_str().unwrap().contains("refused"));

    // Missing program is a skip, not a crash.
    assert!(item(&v, "missing-program")["blocked"]
        .as_str()
        .unwrap()
        .contains("not on PATH"));

    // Tier and enabled filtering applied.
    assert!(v["items"]
        .as_array()
        .unwrap()
        .iter()
        .all(|i| i["id"] != "ask-only"));
    assert!(v["items"]
        .as_array()
        .unwrap()
        .iter()
        .all(|i| i["id"] != "disabled"));

    // Nothing moved.
    assert!(s.trashed().is_empty());
    assert!(s.home.join("Library/Caches/wechat").exists());
    assert!(s.home.join("work/target/artifact.o").exists());
    assert!(s.home.join("Documents/precious.txt").exists());
}

#[test]
fn apply_completes_every_task_even_when_one_fails() {
    let s = Sandbox::build();
    let out = s.run(&["apply", "--yes", "--json"]);
    let v = json(&out);

    // Non-zero exit because a task failed, but the run went to completion.
    assert_eq!(out.status.code(), Some(1));

    assert_eq!(outcome(&v, "wechat")["status"], "done");
    assert_eq!(outcome(&v, "half-missing")["status"], "done");
    assert_eq!(outcome(&v, "out-of-bounds")["status"], "skip");
    assert_eq!(outcome(&v, "versioned")["status"], "done");
    assert_eq!(outcome(&v, "broken-command")["status"], "FAIL");
    // The three tasks after the failure still ran — this is the regression.
    assert_eq!(outcome(&v, "clean-target")["status"], "done");
    assert_eq!(outcome(&v, "worktrees")["status"], "done");
    assert_eq!(outcome(&v, "missing-program")["status"], "skip");

    assert!(v["reclaimed_bytes"].as_u64().unwrap() > 32768);
}

#[test]
fn apply_moves_the_right_files_and_leaves_the_rest_alone() {
    let s = Sandbox::build();
    s.run(&["apply", "--yes", "--json"]);

    // Trashed: both cache trees, and the two older versioned builds.
    let trashed = s.trashed();
    assert!(trashed.contains(&"wechat".to_string()), "{trashed:?}");
    assert!(trashed.contains(&"sparkle".to_string()), "{trashed:?}");
    assert!(trashed.contains(&"build-1".to_string()), "{trashed:?}");
    assert!(trashed.contains(&"build-2".to_string()), "{trashed:?}");

    // Kept: the newest build, the out-of-bounds file, the ask-tier download.
    assert!(!trashed.contains(&"build-3".to_string()), "{trashed:?}");
    assert!(s.home.join("Library/Caches/versioned/build-3").exists());
    assert!(s.home.join("Documents/precious.txt").exists());
    assert!(s.home.join("Downloads/installer.dmg").exists());

    // The measured command actually reclaimed its directory.
    assert!(!s.home.join("work/target").exists());

    // The stale worktree record is gone from git's admin area.
    assert!(!s.home.join("repo/.git/worktrees/wt").exists());
}

#[test]
fn a_guardrail_violation_never_reaches_the_mover() {
    let s = Sandbox::build();
    // Point a task at HOME itself; the mover must never be invoked for it.
    let evil = s.home.join("..").join("evil.toml");
    std::fs::write(
        &evil,
        r#"
[safety]
roots = ["~"]
min_depth_below_home = 0

[[task]]
id = "burn-it-all"
desc = "trash the home directory"
kind = "trash"
paths = ["~"]

[[task]]
id = "burn-documents"
desc = "trash a protected top-level directory"
kind = "trash"
paths = ["~/Documents"]
"#,
    )
    .unwrap();

    let out = Command::new(bin())
        .args(["apply", "--yes", "--json", "--manifest"])
        .arg(&evil)
        .env("HOME", &s.home)
        .env("DCLEAN_TRASH_BIN", &s.mover)
        .output()
        .unwrap();
    let v = json(&out);

    assert_eq!(outcome(&v, "burn-it-all")["status"], "skip");
    assert_eq!(outcome(&v, "burn-documents")["status"], "skip");
    assert!(
        s.trashed().is_empty(),
        "mover was invoked: {:?}",
        s.trashed()
    );
    assert!(s.home.join("Documents/precious.txt").exists());
    assert!(s.home.join("Library/Caches/wechat").exists());
}

#[test]
fn only_and_skip_select_individual_tasks() {
    let s = Sandbox::build();
    let out = s.run(&["--only", "wechat", "plan", "--json"]);
    let v = json(&out);
    assert_eq!(v["items"].as_array().unwrap().len(), 1);
    assert_eq!(v["items"][0]["id"], "wechat");

    let out = s.run(&["--skip", "wechat", "plan", "--json"]);
    let v = json(&out);
    assert!(v["items"]
        .as_array()
        .unwrap()
        .iter()
        .all(|i| i["id"] != "wechat"));

    // --only reaches past the tier filter, so an ask-tier task can be named.
    let out = s.run(&["--only", "ask-only", "plan", "--json"]);
    assert_eq!(json(&out)["items"][0]["id"], "ask-only");
}

#[test]
fn an_unknown_task_id_is_an_error_not_a_silent_no_op() {
    let s = Sandbox::build();
    let out = s.run(&["--only", "nope", "plan"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("no task with id"));
}

#[test]
fn apply_refuses_to_start_without_a_working_mover() {
    let s = Sandbox::build();
    let out = Command::new(bin())
        .args(["apply", "--yes", "--manifest"])
        .arg(&s.manifest)
        .env("HOME", &s.home)
        .env("DCLEAN_TRASH_BIN", s.home.join("no-such-mover"))
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("refusing to run"));
    assert!(s.home.join("Library/Caches/wechat").exists());
}

/// The failure that motivated the timeout: `uv cache clean` blocks forever on a
/// cache lock held by a long-running `uvx` process. A wedged child must be
/// killed and reported, and the tasks behind it must still run.
#[test]
fn a_wedged_command_is_killed_at_its_timeout_and_does_not_stall_the_run() {
    let s = Sandbox::build();
    let evil = s.home.join("timeout.toml");
    std::fs::write(
        &evil,
        r#"
[safety]
roots = ["~/Library/Caches"]

[[task]]
id = "wedged"
desc = "blocks far longer than its ceiling"
kind = "command"
program = "/bin/sh"
args = ["-c", "sleep 60"]
timeout_secs = 1

[[task]]
id = "prompts-on-stdin"
desc = "would block forever if stdin were a live pipe"
kind = "command"
program = "/bin/sh"
args = ["-c", "read line; echo \"got $line\""]
timeout_secs = 20

[[task]]
id = "after"
desc = "must still run"
kind = "trash"
paths = ["~/Library/Caches/wechat"]
"#,
    )
    .unwrap();

    let started = std::time::Instant::now();
    let out = Command::new(bin())
        .args(["apply", "--yes", "--json", "--manifest"])
        .arg(&evil)
        .env("HOME", &s.home)
        .env("DCLEAN_TRASH_BIN", &s.mover)
        .output()
        .unwrap();
    let elapsed = started.elapsed();
    let v = json(&out);

    assert_eq!(outcome(&v, "wedged")["status"], "FAIL");
    assert!(
        outcome(&v, "wedged")["message"]
            .as_str()
            .unwrap()
            .contains("timed out"),
        "{:?}",
        outcome(&v, "wedged")["message"]
    );
    // stdin is /dev/null, so `read` gets EOF and the command finishes at once
    // instead of waiting on input nobody will supply. The elapsed-time bound
    // below is what proves it never blocked.
    assert_eq!(outcome(&v, "prompts-on-stdin")["status"], "done");
    // And the task queued behind both of them completed.
    assert_eq!(outcome(&v, "after")["status"], "done");
    assert!(s.trashed().contains(&"wechat".to_string()));
    // The 60s sleep and the 20s ceiling were both cut short.
    assert!(elapsed.as_secs() < 15, "run took {elapsed:?}");
}

#[test]
fn doctor_and_list_run_against_the_built_in_manifest() {
    let dir = tempfile::tempdir().unwrap();
    for cmd in ["doctor", "list"] {
        let out = Command::new(bin())
            .arg(cmd)
            .env("HOME", dir.path())
            .output()
            .unwrap();
        assert!(out.status.success(), "{cmd} failed");
        assert!(!out.stdout.is_empty(), "{cmd} produced no output");
    }
}

#[test]
fn init_writes_a_manifest_that_parses_back() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let out = Command::new(bin())
        .arg("init")
        .env("HOME", home)
        .output()
        .unwrap();
    assert!(out.status.success());
    let written = home.join(".config/dclean/tasks.toml");
    assert!(written.exists());

    // A second init must not clobber without --force.
    let out = Command::new(bin())
        .arg("init")
        .env("HOME", home)
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("already exists"));

    // And the written file is the one subsequently picked up.
    let out = Command::new(bin())
        .args(["list", "--json"])
        .env("HOME", home)
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(json(&out)
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["id"] == "xcode-deriveddata"));
}
