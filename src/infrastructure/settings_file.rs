//! The settings in `settings.json` in the data folder.

use crate::application::settings::SettingsStore;
use crate::domain::settings::Settings;
use crate::infrastructure::files;
use std::path::{Path, PathBuf};

const FILE_NAME: &str = "settings.json";

pub struct SettingsFile {
    path: PathBuf,
}

impl SettingsFile {
    pub fn new(data_dir: &Path) -> SettingsFile {
        SettingsFile { path: data_dir.join(FILE_NAME) }
    }

    /// Read only, before the settings service starts; any error gives `None`.
    pub fn peek(&self) -> Option<Settings> {
        self.load().ok().flatten()
    }
}

impl SettingsStore for SettingsFile {
    fn load(&self) -> Result<Option<Settings>, String> {
        files::load(&self.path).map_err(|e| format!("cannot read {}: {e}", self.path.display()))
    }

    fn save(&self, settings: &Settings) -> Result<(), String> {
        if files::save(&self.path, settings) {
            Ok(())
        } else {
            Err(format!("cannot write {}", self.path.display()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("mediadeck-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn saved_settings_load_again() {
        let dir = temp_dir("settings");
        let file = SettingsFile::new(&dir);
        assert_eq!(file.load(), Ok(None));
        let s = Settings { name: "Kitchen".into(), ..Default::default() };
        file.save(&s).unwrap();
        assert_eq!(file.load(), Ok(Some(s)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_broken_file_is_kept_aside() {
        let dir = temp_dir("broken");
        std::fs::write(dir.join(FILE_NAME), "{ not json").unwrap();
        assert_eq!(SettingsFile::new(&dir).load(), Ok(None));
        let kept = std::fs::read_dir(&dir).unwrap().flatten().any(|e| e.file_name().to_string_lossy().contains("bad"));
        assert!(kept);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
