//! The S4 table: one row per sample path, the columns PLAN §9 asks for ("entries read /
//! owner-drawn / wrong; median time to the tree; invoke works"), and the timing statistics.
//! Paths are Windows paths but handled as strings here, so this is tested on Linux.

use serde::{Deserialize, Serialize};

use crate::tree::Counts;

/// The sample's type as the table names it: ".txt", "folder", "drive root", "share root",
/// "(no extension)". `is_dir` comes from the file system.
pub fn kind_of(path: &str, is_dir: bool) -> String {
    let p = path.trim_end_matches(['\\', '/']);
    let bytes = p.as_bytes();
    // "C:" or "C:\"
    if bytes.len() == 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
        return "drive root".into();
    }
    // "\\server\share"
    if let Some(rest) = p.strip_prefix(r"\\").or_else(|| p.strip_prefix("//")) {
        if !rest.starts_with(['?', '.']) && rest.split(['\\', '/']).filter(|s| !s.is_empty()).count() <= 2 {
            return "share root".into();
        }
    }
    if is_dir {
        return "folder".into();
    }
    let name = p.rsplit(['\\', '/']).next().unwrap_or(p);
    match name.rfind('.') {
        Some(i) if i > 0 && i + 1 < name.len() => name[i..].to_ascii_lowercase(),
        _ => "(no extension)".into(),
    }
}

/// The file name part, for the table.
pub fn name_of(path: &str) -> String {
    let p = path.trim_end_matches(['\\', '/']);
    if p.len() <= 2 {
        return path.to_string();
    }
    p.rsplit(['\\', '/']).next().unwrap_or(p).to_string()
}

/// The parent folder, compared the Windows way (case-insensitive, either slash).
fn parent_key(path: &str) -> Option<String> {
    let p = path.trim_end_matches(['\\', '/']);
    let i = p.rfind(['\\', '/'])?;
    Some(p[..i].replace('/', "\\").to_lowercase())
}

/// True when all `paths` share one parent folder (the shell's menu for several items needs it).
pub fn same_parent(paths: &[String]) -> bool {
    let mut keys = paths.iter().map(|p| parent_key(p));
    match keys.next() {
        None => false,
        Some(first) => first.is_some() && keys.all(|k| k == first),
    }
}

pub fn median(xs: &[f64]) -> Option<f64> {
    percentile(xs, 50.0)
}

/// Nearest-rank-with-interpolation percentile; None for no samples.
pub fn percentile(xs: &[f64], p: f64) -> Option<f64> {
    if xs.is_empty() {
        return None;
    }
    let mut v: Vec<f64> = xs.to_vec();
    v.sort_by(|a, b| a.total_cmp(b));
    let rank = (p / 100.0).clamp(0.0, 1.0) * (v.len() - 1) as f64;
    let (lo, hi) = (rank.floor() as usize, rank.ceil() as usize);
    Some(v[lo] + (v[hi] - v[lo]) * (rank - lo as f64))
}

/// One sample's result.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Row {
    pub kind: String,
    pub path: String,
    pub counts: Counts,
    /// The first build after the helper started (extensions loading).
    pub cold_ms: Option<f64>,
    /// Driver wall time before spawn through receipt of the first tree.
    #[serde(default)]
    pub first_click_ms: Option<f64>,
    /// The first attempt's elapsed wall time, including unsuccessful first clicks.
    #[serde(default)]
    pub first_attempt_ms: Option<f64>,
    /// Later builds of the same menu (helper-measured total).
    pub warm_ms: Vec<f64>,
    /// Driver round trip of each build, including the pipe and JSON.
    pub rtt_ms: Vec<f64>,
    /// Each submenu fill.
    pub expand_ms: Vec<f64>,
    /// Helper private bytes after the build minus before it.
    pub mem_delta: Option<i64>,
    pub error: Option<String>,
}

fn opt(v: Option<f64>) -> String {
    v.map(|x| format!("{x:.0}")).unwrap_or_else(|| "–".into())
}

/// The table in Markdown, ready to paste into docs/spikes/s4-menu.md. "Wrong" is left as "?":
/// only a person comparing with Explorer's own menu can fill it.
pub fn table(rows: &[Row]) -> String {
    let mut s = String::new();
    s.push_str("| Type | Sample | Entries read | Owner-drawn | Other unreadable | Wrong | Submenus (late-filled / not opened) | Icons (read / callback / failed) | Dup. of mdfile verbs | Cold ms | Median warm ms | Median expand ms | Δ private KB | Error |\n");
    s.push_str("|---|---|---|---|---|---|---|---|---|---|---|---|---|---|\n");
    for r in rows {
        let c = &r.counts;
        s.push_str(&format!(
            "| {} | {} | {} / {} | {} | {} | ? | {} ({} / {}) | {} / {} / {} | {} | {} | {} | {} | {} | {} |\n",
            r.kind,
            name_of(&r.path).replace('|', "\\|"),
            c.readable,
            c.entries,
            c.owner_drawn,
            c.bitmap_only + c.empty + c.unreadable,
            c.submenus,
            c.late_filled,
            c.submenus_unread,
            c.icons,
            c.icon_callbacks,
            c.icon_errors,
            c.duplicates,
            opt(r.cold_ms),
            opt(median(&r.warm_ms)),
            opt(median(&r.expand_ms)),
            r.mem_delta.map(|d| format!("{}", d / 1024)).unwrap_or_else(|| "–".into()),
            r.error.as_deref().unwrap_or("").replace('|', "\\|"),
        ));
    }
    s
}

/// The summary lines under the table: the medians the plan's "done when" asks for.
pub fn summary(rows: &[Row]) -> String {
    let cold: Vec<f64> = rows.iter().filter_map(|r| r.cold_ms).collect();
    let first_click: Vec<f64> = rows.iter().filter_map(|r| r.first_click_ms).collect();
    let no_tree: Vec<f64> = rows.iter().filter(|r| r.first_click_ms.is_none()).filter_map(|r| r.first_attempt_ms).collect();
    let warm: Vec<f64> = rows.iter().flat_map(|r| r.warm_ms.iter().copied()).collect();
    let rtt: Vec<f64> = rows.iter().flat_map(|r| r.rtt_ms.iter().copied()).collect();
    let expand: Vec<f64> = rows.iter().flat_map(|r| r.expand_ms.iter().copied()).collect();
    let total = rows.iter().fold(Counts::default(), |mut a, r| {
        a.entries += r.counts.entries;
        a.readable += r.counts.readable;
        a.owner_drawn += r.counts.owner_drawn;
        a.late_filled += r.counts.late_filled;
        a.submenus += r.counts.submenus;
        a
    });
    let line = |name: &str, v: &[f64]| {
        format!(
            "- {name}: median {} ms, p90 {} ms, max {} ms (n = {})\n",
            opt(median(v)),
            opt(percentile(v, 90.0)),
            opt(percentile(v, 100.0)),
            v.len()
        )
    };
    let mut s = String::new();
    s.push_str(&line("Time to the tree, cold (first build in a fresh helper)", &cold));
    s.push_str(&line("First click (driver wall time, fresh helper through receipt)", &first_click));
    if !no_tree.is_empty() {
        s.push_str(&line("First click without a tree (driver wall time through failure)", &no_tree));
    }
    s.push_str(&line("Time to the tree, warm (helper-measured)", &warm));
    s.push_str(&line("Round trip as the driver saw it (warm)", &rtt));
    s.push_str(&line("Submenu fill", &expand));
    s.push_str(&format!(
        "- Entries: {} of {} readable; {} owner-drawn; {} of {} submenus filled late\n- Errors: {} of {} samples\n",
        total.readable,
        total.entries,
        total.owner_drawn,
        total.late_filled,
        total.submenus,
        rows.iter().filter(|r| r.error.is_some()).count(),
        rows.len()
    ));
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn types_of_windows_paths() {
        assert_eq!(kind_of(r"C:\Users\k\a.TXT", false), ".txt");
        assert_eq!(kind_of(r"C:\Users\k\archive.tar.gz", false), ".gz");
        assert_eq!(kind_of(r"C:\Users\k\.gitignore", false), "(no extension)");
        assert_eq!(kind_of(r"C:\Users\k\Makefile", false), "(no extension)");
        assert_eq!(kind_of(r"C:\Users\k\trailing.", false), "(no extension)");
        assert_eq!(kind_of(r"C:\Users\k\Docs", true), "folder");
        assert_eq!(kind_of(r"C:\Users\k\v1.2", true), "folder");
        assert_eq!(kind_of(r"C:\", true), "drive root");
        assert_eq!(kind_of("D:", true), "drive root");
        assert_eq!(kind_of(r"\\nas\photos", true), "share root");
        assert_eq!(kind_of(r"\\nas\photos\", true), "share root");
        assert_eq!(kind_of(r"\\nas\photos\2024", true), "folder");
        assert_eq!(kind_of(r"\\?\C:\x\a.zip", false), ".zip");
    }

    #[test]
    fn names_and_parents() {
        assert_eq!(name_of(r"C:\a\b.txt"), "b.txt");
        assert_eq!(name_of(r"C:\a\dir\"), "dir");
        assert_eq!(name_of(r"C:\"), r"C:\");
        assert!(same_parent(&[r"C:\A\x.txt".into(), r"c:\a\y.txt".into(), "C:/a/z".into()]));
        assert!(!same_parent(&[r"C:\A\x.txt".into(), r"C:\B\y.txt".into()]));
        assert!(same_parent(&[r"C:\A\x.txt".into()]));
        assert!(!same_parent(&[]));
        assert!(!same_parent(&["C:".into()]), "a drive root has no parent folder in this sense");
    }

    #[test]
    fn medians_and_percentiles() {
        assert_eq!(median(&[]), None);
        assert_eq!(median(&[5.0]), Some(5.0));
        assert_eq!(median(&[3.0, 1.0, 2.0]), Some(2.0));
        assert_eq!(median(&[4.0, 1.0, 2.0, 3.0]), Some(2.5));
        assert_eq!(percentile(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0], 90.0), Some(9.1));
        assert_eq!(percentile(&[1.0, 9.0], 100.0), Some(9.0));
        assert_eq!(percentile(&[1.0, 9.0], 0.0), Some(1.0));
    }

    #[test]
    fn the_table_has_the_plans_columns() {
        let rows = vec![
            Row {
                kind: ".zip".into(),
                path: r"C:\s\s4-test.zip".into(),
                counts: Counts {
                    entries: 20,
                    readable: 18,
                    owner_drawn: 1,
                    empty: 1,
                    submenus: 3,
                    late_filled: 2,
                    icons: 5,
                    duplicates: 6,
                    ..Counts::default()
                },
                cold_ms: Some(410.0),
                first_click_ms: None,
                first_attempt_ms: None,
                warm_ms: vec![120.0, 100.0, 140.0],
                rtt_ms: vec![125.0],
                expand_ms: vec![10.0],
                mem_delta: Some(3 * 1024 * 1024),
                error: None,
            },
            Row {
                kind: "drive root".into(),
                path: r"C:\".into(),
                error: Some("bind | failed".into()),
                ..Row::default()
            },
        ];
        let t = table(&rows);
        let lines: Vec<&str> = t.lines().collect();
        assert_eq!(lines.len(), 4);
        let cols = |l: &str| l.matches(" | ").count();
        assert_eq!(cols(lines[0]), cols(lines[2]), "{t}");
        assert!(
            lines[2].starts_with("| .zip | s4-test.zip | 18 / 20 | 1 | 1 | ? | 3 (2 / 0) | 5 / 0 / 0 | 6 | 410 | 120 | 10 | 3072 |  |"),
            "{}",
            lines[2]
        );
        assert!(lines[3].contains(r"bind \| failed"));
        let s = summary(&rows);
        assert!(s.contains("Time to the tree, cold (first build in a fresh helper): median 410 ms"), "{s}");
        assert!(s.contains("warm (helper-measured): median 120 ms"));
        assert!(s.contains("18 of 20 readable; 1 owner-drawn; 2 of 3 submenus filled late"));
        assert!(s.contains("Errors: 1 of 2 samples"));
    }
}
