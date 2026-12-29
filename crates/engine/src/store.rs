//! The settings on disk.
//!
//! A file is replaced as a whole or not at all, so a crash or a full disk
//! leaves the old one. A file that makes no sense is put aside, not deleted.

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sluice_protocol::Model;

/// Goes up when old settings can no longer be read as they are.
const VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Saved {
    version: u32,
    pub model: Model,
    /// The chosen device, or `None` to follow the system's.
    #[serde(default)]
    pub output: Option<String>,
    #[serde(default)]
    pub route_all: bool,
    /// The default device to go back to.
    #[serde(default)]
    pub default_before: Option<String>,
}

impl Saved {
    pub fn new(model: Model) -> Self {
        Self {
            version: VERSION,
            model,
            output: None,
            route_all: false,
            default_before: None,
        }
    }
}

pub struct Store {
    path: PathBuf,
}

impl Store {
    /// The user's own settings.
    pub fn open() -> io::Result<Self> {
        let variable = |name| {
            std::env::var_os(name)
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
        };
        let folder = variable("XDG_CONFIG_HOME")
            .or_else(|| variable("HOME").map(|home| home.join(".config")))
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "HOME is not set"))?;
        Ok(Self {
            path: folder.join("sluice/engine.json"),
        })
    }

    /// The saved settings, in range. `Ok(None)` means there are none yet.
    fn read(&self) -> io::Result<Option<Saved>> {
        let bytes = match fs::read(&self.path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let saved: Saved = serde_json::from_slice(&bytes)?;
        if saved.version != VERSION {
            return Err(io::Error::other(format!(
                "these settings are from another version ({})",
                saved.version
            )));
        }
        Ok(Some(Saved {
            model: saved.model.clamped(),
            ..saved
        }))
    }

    /// The saved settings, or neutral ones if they cannot be used.
    pub fn load(&self) -> Saved {
        match self.read() {
            Ok(Some(saved)) => saved,
            Ok(None) => Saved::new(Model::neutral()),
            Err(error) => {
                let aside = self.path.with_extension("json.broken");
                eprintln!(
                    "sluice engine: could not read {}: {error}. Starting afresh; the file is kept as {}",
                    self.path.display(),
                    aside.display()
                );
                if let Err(error) = fs::rename(&self.path, &aside) {
                    eprintln!("sluice engine: could not keep it: {error}");
                }
                Saved::new(Model::neutral())
            }
        }
    }

    pub fn save(&self, saved: &Saved) -> io::Result<()> {
        let folder = self.path.parent().unwrap_or(Path::new("."));
        fs::create_dir_all(folder)?;
        let temporary = self.path.with_extension("json.new");
        let mut file = File::create(&temporary)?;
        serde_json::to_writer_pretty(&mut file, saved)?;
        file.write_all(b"\n")?;
        // The contents must be on disk before the name points to them.
        file.sync_all()?;
        fs::rename(&temporary, &self.path)?;
        File::open(folder)?.sync_all()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sluice_dsp::{Settings, StageId};

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let name = format!("sluice-store-{}-{name}", std::process::id());
            let path = std::env::temp_dir().join(name);
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn store(&self) -> Store {
            Store {
                path: self.0.join("deeper/engine.json"),
            }
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn settings_survive() {
        let folder = Folder::new("survive");
        let store = folder.store();
        assert_eq!(store.load(), Saved::new(Model::neutral()));
        let mut saved = Saved::new(Model::neutral());
        saved.model.stages.swap(0, 2);
        saved.route_all = true;
        saved.default_before = Some("speakers".into());
        store.save(&saved).unwrap();
        store.save(&saved).unwrap();
        assert_eq!(store.load(), saved);
        let left = fs::read_dir(store.path.parent().unwrap()).unwrap().count();
        assert_eq!(left, 1, "no temporary files stay behind");
    }

    #[test]
    fn broken_files_are_put_aside() {
        let folder = Folder::new("broken");
        let store = folder.store();
        store.save(&Saved::new(Model::default())).unwrap();
        let good = fs::read(&store.path).unwrap();
        let newer = String::from_utf8_lossy(&good).replace("\"version\": 1", "\"version\": 99");
        for broken in [&good[..good.len() / 2], b"", b"\xff\xfe", newer.as_bytes()] {
            fs::write(&store.path, broken).unwrap();
            assert_eq!(store.load(), Saved::new(Model::neutral()));
            assert!(!store.path.exists());
            let aside = store.path.with_extension("json.broken");
            assert_eq!(fs::read(aside).unwrap(), broken);
        }
    }

    #[test]
    fn settings_out_of_range_are_corrected() {
        let folder = Folder::new("range");
        let store = folder.store();
        store.save(&Saved::new(Model::neutral())).unwrap();
        let text = fs::read_to_string(&store.path).unwrap();
        fs::write(
            &store.path,
            text.replace("\"ceiling_db\": -1.0", "\"ceiling_db\": 90"),
        )
        .unwrap();
        let model = store.load().model;
        let limiter = &model.stages[model.index(StageId(2)).unwrap()];
        let Settings::Limiter(settings) = &limiter.settings else {
            panic!("the last stage is a limiter");
        };
        assert_eq!(settings.ceiling_db, 0.0);
    }
}
