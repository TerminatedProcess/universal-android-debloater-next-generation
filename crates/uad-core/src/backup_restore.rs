//! Reinstall apps from an on-disk app backup.
//!
//! Folder layout (inside the backup folder chosen in Settings):
//! - `apps.tsv` — optional, `Label<TAB>Source<TAB>Package[<TAB>Category]` per
//!   line (Source is e.g. `Play`, `F-Droid`, `Galaxy`, `Sideload`). Groups are
//!   shown in the order their category first appears in the file.
//! - `apks/<package>/*.apk` — base + split APKs of each app
//!
//! Without `apps.tsv`, every `apks/<package>` folder is listed with the
//! package id as its name and an unknown source.

use crate::adb::{ACommand, PackageId};
use std::fs;
use std::path::{Path, PathBuf};

pub const APKS_DIR: &str = "apks";
pub const APPS_TSV: &str = "apps.tsv";
/// Installer recorded for Play Store apps, so Play keeps updating them.
pub const PLAY_INSTALLER: &str = "com.android.vending";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupApp {
    pub label: String,
    pub source: String,
    pub package: String,
    /// Group name; defaults to the source when `apps.tsv` has no category.
    pub category: String,
    pub apks: Vec<PathBuf>,
    pub size_bytes: u64,
}

impl BackupApp {
    #[must_use]
    pub fn is_play(&self) -> bool {
        self.source.eq_ignore_ascii_case("play")
    }
}

/// Result of a successful install.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallOutcome {
    /// Installed with the Play Store recorded as installer (auto-updates).
    PlayManaged,
    /// Installed; nothing will auto-update it.
    Plain,
}

fn apks_in(dir: &Path) -> (Vec<PathBuf>, u64) {
    let mut apks: Vec<PathBuf> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("apk")))
        .collect();
    apks.sort();
    let size = apks
        .iter()
        .filter_map(|p| fs::metadata(p).ok())
        .map(|m| m.len())
        .sum();
    (apks, size)
}

/// Lists the apps in `folder`, ordered by category (file order) then label.
/// Apps without any APK on disk are skipped.
pub fn scan_backup(folder: &Path) -> Result<Vec<BackupApp>, String> {
    let apks_root = folder.join(APKS_DIR);
    if !apks_root.is_dir() {
        return Err(format!(
            "No '{APKS_DIR}' folder in {} — set the backup folder in Settings",
            folder.display()
        ));
    }

    // label/source per package from apps.tsv (if present)
    let mut meta: Vec<(String, String, String, String)> = Vec::new();
    if let Ok(tsv) = fs::read_to_string(folder.join(APPS_TSV)) {
        for ln in tsv.lines() {
            let mut f = ln.split('\t').map(str::trim);
            if let (Some(label), Some(source), Some(pkg)) = (f.next(), f.next(), f.next()) {
                if PackageId::new(pkg).is_some() {
                    let cat = f.next().filter(|c| !c.is_empty()).unwrap_or(source);
                    meta.push((
                        label.to_string(),
                        source.to_string(),
                        pkg.to_string(),
                        cat.to_string(),
                    ));
                }
            }
        }
    }

    let mut apps: Vec<BackupApp> = Vec::new();
    for entry in fs::read_dir(&apks_root)
        .map_err(|e| e.to_string())?
        .flatten()
    {
        let Some(pkg) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if PackageId::new(&pkg).is_none() || !entry.path().is_dir() {
            continue;
        }
        let (apk_files, size_bytes) = apks_in(&entry.path());
        if apk_files.is_empty() {
            continue;
        }
        let (label, source, category) = meta.iter().find(|(_, _, p, _)| *p == pkg).map_or_else(
            || (pkg.clone(), String::from("?"), String::from("Other")),
            |(l, s, _, c)| (l.clone(), s.clone(), c.clone()),
        );
        apps.push(BackupApp {
            label,
            source,
            package: pkg,
            category,
            apks: apk_files,
            size_bytes,
        });
    }
    let mut cat_order: Vec<&str> = Vec::new();
    for (_, _, _, c) in &meta {
        if !cat_order.contains(&c.as_str()) {
            cat_order.push(c);
        }
    }
    let rank = |c: &str| cat_order.iter().position(|x| *x == c).unwrap_or(usize::MAX);
    apps.sort_by_cached_key(|a| (rank(&a.category), a.label.to_lowercase()));
    Ok(apps)
}

/// Installs (or replaces, keeping data) one backed-up app.
///
/// Play apps are installed with the Play Store as installer; if the device
/// refuses that, it retries as a plain install.
pub fn install_app(serial: &str, app: &BackupApp) -> Result<InstallOutcome, String> {
    if app.is_play() {
        match ACommand::new().install_multiple(serial, &app.apks, Some(PLAY_INSTALLER)) {
            Ok(_) => return Ok(InstallOutcome::PlayManaged),
            Err(e) if !e.to_lowercase().contains("installer") => return Err(e),
            Err(_) => {} // installer refused → plain install below
        }
    }
    ACommand::new()
        .install_multiple(serial, &app.apks, None)
        .map(|_| InstallOutcome::Plain)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_apk(dir: &Path, pkg: &str, files: &[&str]) {
        let d = dir.join(APKS_DIR).join(pkg);
        fs::create_dir_all(&d).unwrap();
        for f in files {
            fs::write(d.join(f), b"1234").unwrap();
        }
    }

    #[test]
    fn scan_with_tsv() {
        let dir = tempfile::tempdir().unwrap();
        mk_apk(
            dir.path(),
            "com.b.app",
            &["base.apk", "split_config.en.apk"],
        );
        mk_apk(dir.path(), "org.a.tool", &["base.apk"]);
        fs::write(
            dir.path().join(APPS_TSV),
            "Zed App\tPlay\tcom.b.app\tMoney\nAlpha\tF-Droid\torg.a.tool\n",
        )
        .unwrap();
        let apps = scan_backup(dir.path()).unwrap();
        assert_eq!(apps.len(), 2);
        // category order follows the file: Money first, then F-Droid (no column → source)
        assert_eq!(apps[0].label, "Zed App");
        assert_eq!(apps[0].category, "Money");
        assert!(apps[0].is_play());
        assert_eq!(apps[0].apks.len(), 2);
        assert_eq!(apps[0].size_bytes, 8);
        assert_eq!(apps[1].category, "F-Droid");
    }

    #[test]
    fn scan_without_tsv_skips_empty_and_invalid() {
        let dir = tempfile::tempdir().unwrap();
        mk_apk(dir.path(), "com.x.y", &["base.apk"]);
        mk_apk(dir.path(), "com.empty.app", &["notes.txt"]);
        mk_apk(dir.path(), "not a package", &["base.apk"]);
        let apps = scan_backup(dir.path()).unwrap();
        assert_eq!(apps.len(), 1);
        assert_eq!(apps[0].label, "com.x.y");
        assert_eq!(apps[0].source, "?");
    }

    #[test]
    fn scan_missing_apks_dir_errors() {
        let dir = tempfile::tempdir().unwrap();
        assert!(scan_backup(dir.path()).is_err());
    }
}
