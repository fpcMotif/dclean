mod manifest;
mod run;
mod safety;
mod size;

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use manifest::{Action, Manifest, Task, Tier};
use run::{Detail, Status};
use size::human;
use std::io::Write as _;
use std::path::{Path, PathBuf};

const DEFAULT_MANIFEST: &str = include_str!("../tasks.default.toml");

#[derive(Parser)]
#[command(
    name = "dclean",
    about = "macOS disk cleanup that plans before it acts and trashes instead of deleting",
    version
)]
struct Cli {
    #[command(subcommand)]
    cmd: Option<Cmd>,

    /// Manifest to use (default: ~/.config/dclean/tasks.toml, else built-in)
    #[arg(long, global = true, value_name = "FILE")]
    manifest: Option<PathBuf>,

    /// Tiers to include (repeat or comma-separate)
    #[arg(long, global = true, value_delimiter = ',', default_value = "safe")]
    tier: Vec<Tier>,

    /// Run only these task ids
    #[arg(long, global = true, value_delimiter = ',', value_name = "ID")]
    only: Vec<String>,

    /// Exclude these task ids
    #[arg(long, global = true, value_delimiter = ',', value_name = "ID")]
    skip: Vec<String>,

    /// Include tasks marked `enabled = false`
    #[arg(long, global = true)]
    include_disabled: bool,

    /// Emit machine-readable JSON
    #[arg(long, global = true)]
    json: bool,
}

#[derive(Subcommand)]
enum Cmd {
    /// Show what would be reclaimed. Touches nothing. (default)
    Plan,
    /// Execute the plan.
    Apply {
        /// Do not prompt for confirmation
        #[arg(long, short)]
        yes: bool,
    },
    /// List every task in the manifest.
    List,
    /// Check that required tools and paths are present.
    Doctor,
    /// Write the built-in manifest to ~/.config/dclean/tasks.toml for editing.
    Init {
        #[arg(long)]
        force: bool,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let home = home_dir()?;

    let (text, source) = load_manifest(cli.manifest.as_deref(), &home)?;
    let manifest = Manifest::parse(&text, &home)
        .with_context(|| format!("in manifest {}", source.display()))?;

    match cli.cmd.as_ref().unwrap_or(&Cmd::Plan) {
        Cmd::Init { force } => return init(&home, *force),
        Cmd::List => return list(&manifest, cli.json),
        Cmd::Doctor => return doctor(&manifest, &home, &source),
        Cmd::Plan => {
            let selected = select(&manifest, &cli)?;
            let plan = run::plan(&manifest, &home, &selected);
            if cli.json {
                println!("{}", plan_json(&plan));
            } else {
                print_plan(&plan, &source);
                println!("\nNothing was changed. Re-run with `apply` to execute.");
            }
        }
        Cmd::Apply { yes } => {
            let mover = run::trash_bin();
            if !mover.is_file() {
                bail!(
                    "{} not found; refusing to run without a trash mover",
                    mover.display()
                );
            }
            let selected = select(&manifest, &cli)?;
            let plan = run::plan(&manifest, &home, &selected);
            if !cli.json {
                print_plan(&plan, &source);
            }
            let actionable = plan.items.iter().filter(|i| i.actionable()).count();
            if actionable > 0 && !yes && !confirm(actionable, plan.total())? {
                println!("Aborted.");
                return Ok(());
            }

            // Every task still goes through apply even when none is actionable,
            // so the report (and --json) always accounts for all of them.
            if !cli.json {
                println!("\n== applying ==");
            }
            let mut outcomes = Vec::new();
            for item in &plan.items {
                let out = run::apply(item);
                if !cli.json {
                    let bytes = if out.reclaimed > 0 {
                        format!(" {:>10}", human(out.reclaimed))
                    } else {
                        " ".repeat(11)
                    };
                    let msg = if out.message.is_empty() {
                        String::new()
                    } else {
                        format!("  {}", out.message)
                    };
                    println!("[{}]{bytes}  {}{msg}", out.status.as_str(), out.id);
                    std::io::stdout().flush().ok();
                }
                outcomes.push(out);
            }

            let reclaimed: u64 = outcomes.iter().map(|o| o.reclaimed).sum();
            let failed = outcomes
                .iter()
                .filter(|o| o.status == Status::Failed)
                .count();

            if cli.json {
                println!("{}", outcome_json(&outcomes, reclaimed));
            } else {
                println!("\n== result ==");
                if actionable == 0 {
                    println!("nothing was actionable");
                }
                println!("reclaimed  {}", human(reclaimed));
                println!("failed     {failed}");
                let trash = home.join(".Trash");
                println!("\n~/.Trash now holds {}.", human(size::on_disk(&trash)));
                println!("Those bytes are still on disk until you empty it in Finder.");
                println!("Nothing here used `rm`; every item can be put back.");
            }
            if failed > 0 {
                std::process::exit(1);
            }
        }
    }
    Ok(())
}

fn select<'a>(manifest: &'a Manifest, cli: &Cli) -> Result<Vec<&'a Task>> {
    for id in cli.only.iter().chain(cli.skip.iter()) {
        if !manifest.tasks.iter().any(|t| &t.id == id) {
            bail!("no task with id {id:?}");
        }
    }
    let picked: Vec<&Task> = manifest
        .tasks
        .iter()
        .filter(|t| cli.include_disabled || t.enabled)
        .filter(|t| cli.only.is_empty() || cli.only.contains(&t.id))
        .filter(|t| !cli.skip.contains(&t.id))
        // An explicit --only overrides tier filtering; otherwise honour tiers.
        .filter(|t| !cli.only.is_empty() || cli.tier.contains(&t.tier))
        .collect();
    Ok(picked)
}

fn print_plan(plan: &run::Plan, source: &Path) {
    println!("manifest: {}", source.display());
    println!();
    for item in &plan.items {
        let est = match item.estimate() {
            Some(b) if item.actionable() => human(b),
            Some(_) => "-".into(),
            None => "?".into(),
        };
        let mark = if item.actionable() { "•" } else { " " };
        println!("{mark} {:<28} {:>10}  {}", item.id, est, item.desc);

        if let Some(note) = &item.note {
            println!("    note: {note}");
        }
        if let Some(reason) = item.blocked_reason() {
            println!("    skip: {reason}");
        }
        match &item.detail {
            Detail::Trash {
                targets,
                denied,
                missing,
            } => {
                for t in targets {
                    println!("    trash {:>10}  {}", human(t.bytes), t.path.display());
                }
                for (p, why) in denied {
                    println!("    DENY  {:>10}  {} — {why}", "", p.display());
                }
                if !missing.is_empty() {
                    println!("    gone  {} path(s) already absent", missing.len());
                }
            }
            Detail::Command {
                program,
                args,
                cwd,
                measure,
                before,
                ..
            } => {
                let cwd = cwd
                    .as_ref()
                    .map(|c| format!(" (in {})", c.display()))
                    .unwrap_or_default();
                println!("    run   {program} {}{cwd}", args.join(" "));
                if let (Some(m), Some(b)) = (measure, before) {
                    println!("    watch {:>10}  {}", human(*b), m.display());
                }
            }
            Detail::Prune { repos } => {
                for r in repos {
                    if let Some(e) = &r.error {
                        println!("    ERR   {} — {e}", r.path.display());
                    } else if r.prunable.is_empty() {
                        println!("    clean {}", r.path.display());
                    } else {
                        println!(
                            "    prune {} ({} record(s))",
                            r.path.display(),
                            r.prunable.len()
                        );
                    }
                }
            }
        }
        println!();
    }
    println!("estimated reclaim: {}", human(plan.total()));
}

fn confirm(count: usize, bytes: u64) -> Result<bool> {
    print!(
        "\nApply {count} task(s), ~{} to the Trash? [y/N] ",
        human(bytes)
    );
    std::io::stdout().flush()?;
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    Ok(matches!(line.trim(), "y" | "Y" | "yes"))
}

fn list(manifest: &Manifest, json: bool) -> Result<()> {
    if json {
        let arr: Vec<_> = manifest
            .tasks
            .iter()
            .map(|t| {
                serde_json::json!({
                    "id": t.id,
                    "tier": t.tier.as_str(),
                    "enabled": t.enabled,
                    "desc": t.desc,
                    "kind": kind_name(&t.action),
                })
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&arr)?);
        return Ok(());
    }
    for t in &manifest.tasks {
        let flag = if t.enabled { " " } else { "-" };
        println!(
            "{flag} {:<28} {:<5} {:<18} {}",
            t.id,
            t.tier.as_str(),
            kind_name(&t.action),
            t.desc
        );
        if let Some(n) = &t.note {
            println!("      {n}");
        }
    }
    Ok(())
}

fn doctor(manifest: &Manifest, home: &Path, source: &Path) -> Result<()> {
    println!("manifest  {}", source.display());
    println!("home      {}", home.display());
    let mover = run::trash_bin();
    println!(
        "trash     {} {}",
        mover.display(),
        if mover.is_file() { "ok" } else { "MISSING" }
    );
    println!("\nroots allowed for trashing:");
    for r in &manifest.safety.roots {
        println!(
            "  {} {}",
            if r.exists() { "ok     " } else { "absent " },
            r.display()
        );
    }
    println!("\nprograms:");
    let mut progs: Vec<&str> = manifest
        .tasks
        .iter()
        .filter_map(|t| match &t.action {
            Action::Command { program, .. } => Some(program.as_str()),
            Action::GitWorktreePrune { .. } => Some("git"),
            _ => None,
        })
        .collect();
    progs.sort_unstable();
    progs.dedup();
    for p in progs {
        match run::which(p) {
            Some(path) => println!("  ok      {p} -> {}", path.display()),
            None => println!("  MISSING {p}"),
        }
    }
    Ok(())
}

fn init(home: &Path, force: bool) -> Result<()> {
    let dir = home.join(".config/dclean");
    let dest = dir.join("tasks.toml");
    if dest.exists() && !force {
        bail!(
            "{} already exists (use --force to overwrite)",
            dest.display()
        );
    }
    std::fs::create_dir_all(&dir)?;
    std::fs::write(&dest, DEFAULT_MANIFEST)?;
    println!("wrote {}", dest.display());
    Ok(())
}

fn load_manifest(explicit: Option<&Path>, home: &Path) -> Result<(String, PathBuf)> {
    if let Some(p) = explicit {
        let text = std::fs::read_to_string(p)
            .with_context(|| format!("reading manifest {}", p.display()))?;
        return Ok((text, p.to_path_buf()));
    }
    let user = home.join(".config/dclean/tasks.toml");
    if user.exists() {
        let text = std::fs::read_to_string(&user)?;
        return Ok((text, user));
    }
    Ok((DEFAULT_MANIFEST.to_string(), PathBuf::from("<built-in>")))
}

fn kind_name(a: &Action) -> &'static str {
    match a {
        Action::Trash { .. } => "trash",
        Action::KeepLatest { .. } => "keep_latest",
        Action::Command { .. } => "command",
        Action::GitWorktreePrune { .. } => "git_worktree_prune",
    }
}

fn plan_json(plan: &run::Plan) -> String {
    let items: Vec<_> = plan
        .items
        .iter()
        .map(|i| {
            serde_json::json!({
                "id": i.id,
                "tier": i.tier.as_str(),
                "desc": i.desc,
                "actionable": i.actionable(),
                "estimate_bytes": i.estimate(),
                "blocked": i.blocked_reason(),
                "targets": match &i.detail {
                    Detail::Trash { targets, .. } => targets
                        .iter()
                        .map(|t| serde_json::json!({"path": t.path, "bytes": t.bytes}))
                        .collect(),
                    _ => Vec::new(),
                },
            })
        })
        .collect();
    serde_json::to_string_pretty(&serde_json::json!({
        "total_bytes": plan.total(),
        "items": items,
    }))
    .unwrap_or_default()
}

fn outcome_json(outcomes: &[run::Outcome], reclaimed: u64) -> String {
    let arr: Vec<_> = outcomes
        .iter()
        .map(|o| {
            serde_json::json!({
                "id": o.id,
                "status": o.status.as_str(),
                "reclaimed_bytes": o.reclaimed,
                "message": o.message,
            })
        })
        .collect();
    serde_json::to_string_pretty(&serde_json::json!({
        "reclaimed_bytes": reclaimed,
        "outcomes": arr,
    }))
    .unwrap_or_default()
}

fn home_dir() -> Result<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .context("HOME is not set to an absolute path")
}
