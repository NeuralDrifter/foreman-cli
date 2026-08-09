use std::path::{Path, PathBuf};

pub(crate) const APP_DIRECTORY: &str = ".foreman-cli";
pub(crate) const LEGACY_APP_DIRECTORY: &str = ".fugue";

pub(crate) fn data_subdirectory(name: &str) -> Option<PathBuf> {
    dirs::home_dir().map(|home| subdirectory_under(&home, APP_DIRECTORY, name))
}

pub(crate) fn legacy_data_subdirectory(name: &str) -> Option<PathBuf> {
    dirs::home_dir().map(|home| subdirectory_under(&home, LEGACY_APP_DIRECTORY, name))
}

pub(crate) fn migrate_legacy_subdirectory(name: &str) -> Result<PathBuf, String> {
    let home = dirs::home_dir().ok_or_else(|| "Home directory is unavailable.".to_string())?;
    migrate_subdirectory_under(&home, name)
}

fn migrate_subdirectory_under(home: &Path, name: &str) -> Result<PathBuf, String> {
    let destination = subdirectory_under(home, APP_DIRECTORY, name);
    if destination.exists() {
        return Ok(destination);
    }
    let legacy = subdirectory_under(home, LEGACY_APP_DIRECTORY, name);
    if legacy.exists() {
        if let Some(parent) = destination.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| format!("Could not create foreman-cli data directory: {error}"))?;
        }
        if std::fs::rename(&legacy, &destination).is_ok() {
            return Ok(destination);
        }
        return Ok(legacy);
    }
    std::fs::create_dir_all(&destination)
        .map_err(|error| format!("Could not create foreman-cli data directory: {error}"))?;
    Ok(destination)
}

fn subdirectory_under(home: &Path, application_directory: &str, name: &str) -> PathBuf {
    home.join(application_directory).join(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

    #[test]
    fn new_and_legacy_directories_are_distinct() {
        let home = Path::new("C:/Users/example");
        assert_eq!(
            subdirectory_under(home, APP_DIRECTORY, "skills"),
            home.join(".foreman-cli").join("skills")
        );
        assert_eq!(
            subdirectory_under(home, LEGACY_APP_DIRECTORY, "skills"),
            home.join(".fugue").join("skills")
        );
    }

    #[test]
    fn legacy_subdirectory_is_migrated_without_losing_files() {
        let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let home = std::env::temp_dir().join(format!(
            "foreman_cli_path_migration_{}_{}",
            std::process::id(),
            sequence
        ));
        let legacy = subdirectory_under(&home, LEGACY_APP_DIRECTORY, "history");
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(legacy.join("session.json"), "[]").unwrap();

        let migrated = migrate_subdirectory_under(&home, "history").unwrap();

        assert_eq!(migrated, home.join(APP_DIRECTORY).join("history"));
        assert!(migrated.join("session.json").is_file());
        assert!(!legacy.exists());
        std::fs::remove_dir_all(home).unwrap();
    }
}
