use std::io::Write as _;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, SystemTime};

fn bin() -> PathBuf {
    std::env::var_os("DCLEAN_BIN")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_dclean")))
}

struct Lab {
    _dir: tempfile::TempDir,
    home: PathBuf,
    calls: PathBuf,
    mover: PathBuf,
    manifest: PathBuf,
}

fn put(path: &Path, bytes: &[u8]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, bytes).unwrap();
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

impl Lab {
    fn new(manifest: &str) -> Lab {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        put(&home.join("Library/Caches/app/inner/blob"), b"junk");
        put(&home.join("Documents/precious.txt"), b"keep me");
        let calls = dir.path().join("calls");
        std::fs::create_dir_all(&calls).unwrap();
        let mover = dir.path().join("mover.sh");
        std::fs::write(
            &mover,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"{}/$$\"\n",
                calls.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&mover, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = dir.path().join("tasks.toml");
        std::fs::write(&path, manifest).unwrap();
        Lab {
            _dir: dir,
            home,
            calls,
            mover,
            manifest: path,
        }
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(bin());
        cmd.args(args)
            .arg("--manifest")
            .arg(&self.manifest)
            .env("HOME", &self.home)
            .env("DCLEAN_TRASH_BIN", &self.mover);
        cmd
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    fn plan(&self) -> String {
        let out = self.run(&["plan", "--include-disabled"]);
        assert!(out.status.success(), "{}", text(&out.stderr));
        text(&out.stdout)
    }

    fn moved(&self) -> Vec<Vec<String>> {
        let mut all: Vec<Vec<String>> = std::fs::read_dir(&self.calls)
            .unwrap()
            .map(|e| {
                std::fs::read_to_string(e.unwrap().path())
                    .unwrap()
                    .lines()
                    .map(str::to_owned)
                    .collect()
            })
            .collect();
        all.sort();
        all
    }
}

fn trash(path: &str) -> String {
    format!(
        "[safety]\nroots = [\"~/Library/Caches\"]\n\n[[task]]\nid = \"a\"\ndesc = \"d\"\nkind = \"trash\"\npaths = [\"{path}\"]\n"
    )
}

fn refused(manifest: &str) -> String {
    let lab = Lab::new(manifest);
    let out = lab.run(&["plan"]);
    assert_eq!(out.status.code(), Some(1), "accepted: {manifest}");
    assert!(out.stdout.is_empty(), "{}", text(&out.stdout));
    text(&out.stderr)
}

fn denied(lab: &Lab, why: &str) {
    let plan = lab.plan();
    assert!(
        plan.lines()
            .any(|l| l.starts_with("    DENY") && l.ends_with(&format!(" — {why}"))),
        "expected a refusal ending in {why:?}:\n{plan}"
    );
    let out = lab.run(&["apply", "--yes", "--include-disabled"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(lab.moved().is_empty(), "{:?}", lab.moved());
}

fn one(kind_and_fields: &str) -> String {
    format!("[[task]]\nid = \"a\"\ndesc = \"d\"\n{kind_and_fields}\n")
}

#[test]
fn bad_manifests_are_refused_with_a_reason() {
    let twice = one("kind = \"trash\"\npaths = [\"~/Library/Caches/x\"]").repeat(2);
    for (manifest, why) in [
        (
            one("kind = \"trash\"\npaths = [\"Library/x\"]"),
            "path \"Library/x\" is not absolute",
        ),
        (one("kind = \"nuke\""), "task \"a\": unknown kind \"nuke\""),
        (
            one("kind = \"trash\"\npath = [\"~/x\"]"),
            "unknown field `path`",
        ),
        (
            "[safety]\nroot = [\"~/x\"]\n".to_string(),
            "unknown field `root`",
        ),
        ("tasks = []\n".to_string(), "unknown field `tasks`"),
        (twice, "duplicate task id \"a\""),
        (
            one("kind = \"keep_latest\"\nglob = \"~/x-*\"\nkeep = 0"),
            "`keep` must be >= 1",
        ),
        (
            one("kind = \"keep_latest\""),
            "kind=\"keep_latest\" requires `glob`",
        ),
        (
            one("kind = \"trash\""),
            "kind=\"trash\" requires a non-empty `paths`",
        ),
        (
            one("kind = \"command\""),
            "kind=\"command\" requires `program`",
        ),
        (
            one("kind = \"git_worktree_prune\""),
            "requires a non-empty `repos`",
        ),
        (
            one("kind = \"trash\"\ntier = \"yolo\"\npaths = [\"~/x\"]"),
            "unknown tier \"yolo\"",
        ),
        (
            one("kind = \"trash\"\npaths = \"~/x\""),
            "parsing manifest TOML",
        ),
        (
            one("kind = \"trash\"\npaths = [\"~/x\"]\nenabled = \"yes\""),
            "parsing manifest TOML",
        ),
        (
            "[[task]]\nid = \"a\"\nkind = \"trash\"\n".to_string(),
            "missing field `desc`",
        ),
        ("[[task]\n".to_string(), "parsing manifest TOML"),
    ] {
        let stderr = refused(&manifest);
        assert!(stderr.starts_with("Error: in manifest "), "{stderr}");
        assert!(stderr.contains(why), "wanted {why:?} in:\n{stderr}");
    }
}

#[test]
fn a_missing_manifest_file_is_an_error() {
    let lab = Lab::new("");
    std::fs::remove_file(&lab.manifest).unwrap();
    let out = lab.run(&["list"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("No such file or directory (os error 2)"));
}

#[test]
fn a_relative_home_is_an_error() {
    let out = Command::new(bin())
        .arg("list")
        .env("HOME", "home")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("HOME is not set to an absolute path"));
}

#[test]
fn a_cache_folder_inside_a_root_is_moved() {
    let lab = Lab::new(&trash("~/Library/Caches/app"));
    let out = lab.run(&["apply", "--yes"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let want = lab.home.join("Library/Caches/app").display().to_string();
    assert_eq!(lab.moved(), vec![vec![want]]);
}

#[test]
fn an_absent_path_is_missing_and_not_a_failure() {
    let lab = Lab::new(&trash("~/Library/Caches/never-existed"));
    let plan = lab.plan();
    assert!(
        plan.contains("    gone  1 path(s) already absent\n"),
        "{plan}"
    );
    assert!(plan.contains("    skip: nothing left to trash\n"), "{plan}");
}

#[test]
fn protected_folders_are_refused() {
    for path in [
        "~",
        "~/Library",
        "~/Library/Caches",
        "~/Library/Caches/",
        "~/Library/./Caches",
        "/",
    ] {
        denied(&Lab::new(&trash(path)), "protected path");
    }
}

#[test]
fn a_declared_root_is_protected_from_being_trashed_itself() {
    let lab = Lab::new(
        "[safety]\nroots = [\"~/deep/src\"]\n[[task]]\nid = \"a\"\ndesc = \"d\"\nkind = \"trash\"\npaths = [\"~/deep/src\"]\n",
    );
    put(&lab.home.join("deep/src/project/file"), b"x");
    denied(&lab, "protected path");
}

#[test]
fn a_manifest_can_protect_more_paths() {
    let lab = Lab::new(
        "[safety]\nroots = [\"~/Library/Caches\"]\nprotect = [\"~/Library/Caches/app\"]\n[[task]]\nid = \"a\"\ndesc = \"d\"\nkind = \"trash\"\npaths = [\"~/Library/Caches/app\"]\n",
    );
    denied(&lab, "protected path");
}

#[test]
fn a_protected_folder_is_refused_in_any_letter_case() {
    let lab = Lab::new(
        "[safety]\nroots = [\"~/library\"]\n[[task]]\nid = \"a\"\ndesc = \"d\"\nkind = \"trash\"\npaths = [\"~/library/caches\"]\n",
    );
    if !lab.home.join("library/caches").exists() {
        return;
    }
    denied(&lab, "protected path");
}

#[test]
fn paths_outside_every_root_are_refused() {
    let lab = Lab::new(&trash("~/Documents/precious.txt"));
    denied(&lab, "outside every allowed root");
    let lab = Lab::new(&trash("~/Library/CachesOther/deep"));
    put(&lab.home.join("Library/CachesOther/deep/file"), b"x");
    denied(&lab, "outside every allowed root");
}

#[test]
fn another_mount_path_to_an_allowed_folder_is_refused() {
    let lab = Lab::new("");
    let real = lab.home.canonicalize().unwrap();
    let alias = format!("/System/Volumes/Data{}/Library/Caches/app", real.display());
    if !Path::new(&alias).exists() {
        return;
    }
    std::fs::write(&lab.manifest, trash(&alias)).unwrap();
    denied(&lab, "outside every allowed root");
}

#[test]
fn symlinks_are_refused_and_cannot_smuggle_a_path_into_a_root() {
    let lab = Lab::new(&trash("~/Library/Caches/link"));
    symlink(
        lab.home.join("Documents"),
        lab.home.join("Library/Caches/link"),
    )
    .unwrap();
    denied(&lab, "is a symlink");
    let lab = Lab::new(&trash("~/Library/Caches/link/precious.txt"));
    symlink(
        lab.home.join("Documents"),
        lab.home.join("Library/Caches/link"),
    )
    .unwrap();
    denied(&lab, "outside every allowed root");
    assert!(lab.home.join("Documents/precious.txt").exists());
}

#[test]
fn parent_folder_steps_are_refused() {
    let lab = Lab::new(&trash("~/Library/Caches/../../Documents"));
    denied(&lab, "contains `..`");
}

#[test]
fn minimum_depth_below_home_is_enforced() {
    let lab = Lab::new(
        "[safety]\nroots = [\"~\"]\n[[task]]\nid = \"a\"\ndesc = \"d\"\nkind = \"trash\"\npaths = [\"~/Shallow\"]\n",
    );
    put(&lab.home.join("Shallow/file"), b"x");
    denied(&lab, "only 1 level(s) below home, minimum is 2");
}

fn aged(path: &Path, seconds: u64) {
    std::fs::File::open(path)
        .unwrap()
        .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000 + seconds))
        .unwrap();
}

fn doomed(glob: &str, keep: u64) -> Vec<String> {
    let lab = Lab::new(&format!(
        "[safety]\nroots = [\"~/Library/Caches\"]\n[[task]]\nid = \"a\"\ndesc = \"d\"\nkind = \"keep_latest\"\nglob = \"~/Library/Caches/v/{glob}\"\nkeep = {keep}\n"
    ));
    let base = lab.home.join("Library/Caches/v");
    for (i, name) in ["b-1", "b-2", "b-3", ".b-4", "c/b-5", "c/d/b-6", "e[1]"]
        .iter()
        .enumerate()
    {
        put(&base.join(name).join("bin"), b"x");
        aged(&base.join(name), i as u64);
    }
    for name in ["same-b", "same-a", "same-c"] {
        put(&base.join(name), b"x");
        aged(&base.join(name), 50);
    }
    let out = lab.run(&["plan", "--json"]);
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    v["items"][0]["targets"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| {
            let p = Path::new(t["path"].as_str().unwrap()).to_path_buf();
            p.strip_prefix(&base).unwrap().display().to_string()
        })
        .collect()
}

#[test]
fn keep_latest_drops_the_newest_and_lists_the_rest_newest_first() {
    assert_eq!(doomed("b-*", 1), ["b-2", "b-1"]);
    assert_eq!(doomed("b-*", 2), ["b-1"]);
    assert_eq!(doomed("b-*", 9), Vec::<String>::new());
    assert_eq!(doomed("same-?", 1), ["same-b", "same-c"]);
}

#[test]
fn keep_latest_understands_the_same_patterns() {
    assert_eq!(doomed("b-[12]", 1), ["b-1"]);
    assert_eq!(doomed("b-[!12]", 1), Vec::<String>::new());
    assert_eq!(doomed("b-[1-3]", 1), ["b-2", "b-1"]);
    assert_eq!(doomed("*b-*", 1), ["b-3", "b-2", "b-1"]);
    assert_eq!(doomed("**/b-*", 1), ["c/b-5", "b-3", "b-2", "b-1"]);
    assert_eq!(doomed("*/b-?", 1), Vec::<String>::new());
    assert_eq!(doomed("c/**/b-*", 1), ["c/b-5"]);
    assert_eq!(doomed("e[[]1]", 1), Vec::<String>::new());
    assert_eq!(doomed("b-[", 1), Vec::<String>::new());
    assert_eq!(doomed("b**", 1), Vec::<String>::new());
    assert_eq!(doomed("same-a", 1), Vec::<String>::new());
}

#[test]
fn sizes_count_allocated_blocks_of_the_whole_tree() {
    let lab = Lab::new(&trash("~/Library/Caches/app"));
    let app = lab.home.join("Library/Caches/app");
    for i in 0..300u32 {
        put(
            &app.join(format!("d{}/e{}/f{i}", i % 7, i % 40)),
            &vec![1u8; (i * 37) as usize],
        );
    }
    std::fs::hard_link(app.join("inner/blob"), app.join("again")).unwrap();
    symlink("/usr", app.join("elsewhere")).unwrap();
    std::fs::File::create(app.join("sparse"))
        .unwrap()
        .set_len(50_000_000)
        .unwrap();
    fn blocks(p: &Path) -> u64 {
        use std::os::unix::fs::MetadataExt;
        let md = std::fs::symlink_metadata(p).unwrap();
        let mut n = md.blocks() * 512;
        if md.is_dir() {
            for e in std::fs::read_dir(p).unwrap() {
                n += blocks(&e.unwrap().path());
            }
        }
        n
    }
    let out = lab.run(&["plan", "--json"]);
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["total_bytes"], blocks(&app));
}

#[test]
fn the_mover_gets_at_most_64_paths_at_a_time() {
    let mut names = Vec::new();
    for i in 0..130 {
        names.push(format!("\"~/Library/Caches/many/n{i:03}\""));
    }
    let lab = Lab::new(&format!(
        "[safety]\nroots = [\"~/Library/Caches\"]\n[[task]]\nid = \"a\"\ndesc = \"d\"\nkind = \"trash\"\npaths = [{}]\n",
        names.join(", ")
    ));
    for i in 0..130 {
        put(&lab.home.join(format!("Library/Caches/many/n{i:03}")), b"x");
    }
    let out = lab.run(&["apply", "--yes"]);
    assert!(text(&out.stdout).contains("130 item(s) trashed"));
    let sizes: Vec<usize> = lab.moved().iter().map(Vec::len).collect();
    assert_eq!(sizes, [64, 64, 2]);
}

fn command(script: &str, extra: &str) -> Lab {
    Lab::new(&one(&format!(
        "kind = \"command\"\nprogram = \"/bin/sh\"\nargs = [\"-c\", '{script}']\n{extra}"
    )))
}

#[test]
fn a_timeout_still_reports_what_the_command_said() {
    let lab = command("echo waiting for the lock >&2; sleep 5", "timeout_secs = 1");
    let out = lab.run(&["apply", "--yes"]);
    assert_eq!(out.status.code(), Some(1));
    let shown = text(&out.stdout);
    assert!(
        shown.contains("timed out after 1s and was killed: waiting for the lock"),
        "{shown}"
    );
    assert!(shown.contains("failed     1\n"), "{shown}");
}

#[test]
fn a_chatty_command_does_not_block() {
    let lab = command(
        "yes | head -c 4000000; yes | head -c 4000000 >&2",
        "timeout_secs = 30",
    );
    let out = lab.run(&["apply", "--yes"]);
    assert!(out.status.success(), "{}", text(&out.stdout));
}

#[test]
fn a_command_runs_in_its_folder_or_is_skipped() {
    let lab = command("test -d inner", "cwd = \"~/Library/Caches/app\"");
    assert!(lab.run(&["apply", "--yes"]).status.success());
    let lab = command("true", "cwd = \"~/gone\"");
    let plan = lab.plan();
    let want = format!(
        "    skip: working directory {} does not exist\n",
        lab.home.join("gone").display()
    );
    assert!(plan.contains(&want), "{plan}");
}

#[test]
fn a_failing_command_reports_its_first_error_line() {
    let lab = command("echo; echo first >&2; echo second >&2; exit 3", "");
    let shown = text(&lab.run(&["apply", "--yes"]).stdout);
    assert!(shown.contains("[FAIL]             a  first\n"), "{shown}");
}

#[test]
fn a_folder_that_is_not_a_repository_is_reported() {
    let lab = Lab::new(&one(
        "kind = \"git_worktree_prune\"\nrepos = [\"~/Documents\"]",
    ));
    let plan = lab.plan();
    assert!(plan.contains(" — not a git repository\n"), "{plan}");
    assert!(plan.contains("    skip: no prunable worktrees\n"), "{plan}");
}

#[test]
fn apply_asks_first_and_only_yes_goes_ahead() {
    for (answer, goes) in [
        ("y\n", true),
        ("Y\n", true),
        ("yes\n", true),
        ("n\n", false),
        ("\n", false),
        ("", false),
        ("YES\n", false),
    ] {
        let lab = Lab::new(&trash("~/Library/Caches/app"));
        let mut child = lab
            .command(&["apply"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(answer.as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
        let shown = text(&out.stdout);
        assert!(
            shown.contains("\nApply 1 task(s), ~4.0 KiB to the Trash? [y/N] "),
            "{shown}"
        );
        assert_eq!(!lab.moved().is_empty(), goes, "answer {answer:?}");
        assert_eq!(shown.contains("Aborted.\n"), !goes, "answer {answer:?}");
    }
}

#[test]
fn options_work_before_and_after_the_command() {
    let lab = Lab::new(&trash("~/Library/Caches/app"));
    let after = lab.run(&["list", "--json"]);
    let before = lab.run(&["--json", "list"]);
    assert!(after.status.success() && before.status.success());
    assert_eq!(after.stdout, before.stdout);
}

#[test]
fn a_bad_command_line_exits_with_2() {
    let lab = Lab::new("");
    for args in [
        &["bogus"][..],
        &["plan", "--tier", "bogus"],
        &["plan", "--bogus"],
        &["plan", "--yes"],
        &["list", "--force"],
    ] {
        let out = lab.run(args);
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(out.stdout.is_empty(), "{args:?}");
        assert!(
            text(&out.stderr).starts_with("error: "),
            "{args:?}: {}",
            text(&out.stderr)
        );
    }
}

#[test]
fn the_built_in_manifest_is_generic_and_explains_what_it_disables() {
    let home = tempfile::tempdir().unwrap();
    let out = Command::new(bin())
        .args(["init"])
        .env("HOME", home.path())
        .output()
        .unwrap();
    assert!(out.status.success());
    let written = std::fs::read(home.path().join(".config/dclean/tasks.toml")).unwrap();
    assert_eq!(text(&written), include_str!("../tasks.default.toml"));
}
