use std::fs;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};

const BACKUP_PREFIX: &str = "taskpacifist-";
const BACKUP_SUFFIX: &str = ".db";

pub fn backup_database(
    database_path: &str,
    backup_dir: &Path,
    keep: usize,
) -> Result<Option<PathBuf>, String> {
    backup_database_at(database_path, backup_dir, keep, Utc::now())
}

pub fn backup_database_at(
    database_path: &str,
    backup_dir: &Path,
    keep: usize,
    timestamp: DateTime<Utc>,
) -> Result<Option<PathBuf>, String> {
    if database_path == ":memory:" {
        return Ok(None);
    }
    let source = Path::new(database_path);
    if !source.exists() {
        return Ok(None);
    }
    fs::create_dir_all(backup_dir).map_err(|e| {
        format!(
            "failed to create backup directory '{}': {e}",
            backup_dir.display()
        )
    })?;
    let stamp = timestamp.format("%Y%m%dT%H%M%S%.9fZ");
    let file_name = format!("{BACKUP_PREFIX}{stamp}{BACKUP_SUFFIX}");
    let destination = backup_dir.join(file_name);
    let temp_destination = backup_dir.join(format!(".backup-{}-{}.tmp", std::process::id(), stamp));
    fs::copy(source, &temp_destination).map_err(|e| {
        format!(
            "failed to copy database '{}' to '{}': {e}",
            source.display(),
            temp_destination.display()
        )
    })?;
    fs::rename(&temp_destination, &destination).map_err(|e| {
        let _ = fs::remove_file(&temp_destination);
        format!("failed to finalize backup '{}': {e}", destination.display())
    })?;
    if keep > 0 {
        prune_backups(backup_dir, keep)?;
    }
    Ok(Some(destination))
}

fn prune_backups(backup_dir: &Path, keep: usize) -> Result<(), String> {
    let entries = fs::read_dir(backup_dir).map_err(|e| {
        format!(
            "failed to list backup directory '{}': {e}",
            backup_dir.display()
        )
    })?;
    let mut backups: Vec<PathBuf> = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| format!("failed to read backup directory entry: {e}"))?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with(BACKUP_PREFIX) && name.ends_with(BACKUP_SUFFIX) {
            backups.push(entry.path());
        }
    }
    backups.sort();
    if backups.len() > keep {
        let remove_count = backups.len() - keep;
        for path in backups.into_iter().take(remove_count) {
            fs::remove_file(&path)
                .map_err(|e| format!("failed to prune backup '{}': {e}", path.display()))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn backup_copies_database_and_rotates_old_files() {
        let root = std::env::temp_dir().join(format!(
            "taskpacifist-backup-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let backup_dir = root.join("backups");
        fs::create_dir_all(&root).unwrap();
        let database = root.join("tasks.db");
        fs::write(&database, b"first-version").unwrap();

        let first = backup_database(database.to_str().unwrap(), &backup_dir, 2)
            .expect("first backup")
            .expect("backup path");
        std::thread::sleep(Duration::from_millis(2));
        fs::write(&database, b"second-version").unwrap();
        let second = backup_database(database.to_str().unwrap(), &backup_dir, 2)
            .expect("second backup")
            .expect("backup path");
        std::thread::sleep(Duration::from_millis(2));
        fs::write(&database, b"third-version").unwrap();
        let third = backup_database(database.to_str().unwrap(), &backup_dir, 2)
            .expect("third backup")
            .expect("backup path");

        assert!(first.exists() == false, "oldest backup should be pruned");
        assert!(second.exists());
        assert!(third.exists());
        assert_eq!(fs::read(&second).unwrap(), b"second-version");
        assert_eq!(fs::read(&third).unwrap(), b"third-version");
        assert_eq!(backup_database(":memory:", &backup_dir, 2).unwrap(), None);
        let _ = fs::remove_dir_all(&root);
    }
}
