use rayon::prelude::*;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// On-disk bytes, matching `du`: allocated blocks rather than logical length,
/// so sparse files and APFS compression are reported honestly. Symlinks are
/// counted but never followed. Unreadable entries contribute zero instead of
/// aborting the walk.
pub fn on_disk(path: &Path) -> u64 {
    let md = match std::fs::symlink_metadata(path) {
        Ok(md) => md,
        Err(_) => return 0,
    };
    let here = md.blocks() * 512;
    if !md.is_dir() {
        return here;
    }
    let children: Vec<PathBuf> = match std::fs::read_dir(path) {
        Ok(rd) => rd.filter_map(|e| e.ok()).map(|e| e.path()).collect(),
        Err(_) => return here,
    };
    here + children.par_iter().map(|c| on_disk(c)).sum::<u64>()
}

pub fn human(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut v = bytes as f64;
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    format!("{v:.1} {}", UNITS[i])
}
