//! Installing a plugin: a `.noriplugin` (a zip of `plugin.wasm`, `strings/`, an icon, a README) or a folder
//! holding the same. It is checked before anything is replaced: its manifest (in the wasm), its API
//! version, and that it imports only the host interfaces this nori links.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use crate::manifest::{Manifest, Refusal};
use crate::runtime;

/// The manifest kept beside an installed plugin.
pub(crate) const MANIFEST: &str = "manifest.bin";

/// The files a package may hold.
fn kept(name: &str) -> bool {
    matches!(name, "plugin.wasm" | "icon.png" | "README.md") || (name.starts_with("strings/") && name.ends_with(".toml") && !name[8..].contains('/'))
}

/// Its files by name.
pub(crate) fn files(from: &Path) -> Result<Vec<(String, Vec<u8>)>, Refusal> {
    let unreadable = |e: std::io::Error| Refusal::Unreadable(format!("Could not read the plugin package: {e}"));
    if from.is_dir() {
        let mut out = Vec::new();
        for name in ["plugin.wasm", "icon.png", "README.md"] {
            match fs::read(from.join(name)) {
                Ok(b) => out.push((name.to_string(), b)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(Refusal::Unreadable(format!("Could not read {name} from the plugin folder: {e}"))),
            }
        }
        match fs::read_dir(from.join("strings")) {
            Ok(entries) => {
                for entry in entries {
                    let e = entry.map_err(unreadable)?;
                    let name = format!("strings/{}", e.file_name().to_string_lossy());
                    if kept(&name) {
                        out.push((name, fs::read(e.path()).map_err(unreadable)?));
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(Refusal::Unreadable(format!("Could not list plugin translations: {e}"))),
        }
        return Ok(out);
    }
    let mut zip = zip::ZipArchive::new(fs::File::open(from).map_err(unreadable)?).map_err(|e| Refusal::Unreadable(format!("Invalid plugin archive: {e}")))?;
    let mut out = Vec::new();
    for k in 0..zip.len() {
        let mut f = zip.by_index(k).map_err(|e| Refusal::Unreadable(format!("Could not read plugin archive entry {}: {e}", k + 1)))?;
        let name = f.name().to_string();
        if f.is_file() && kept(&name) {
            let mut b = Vec::new();
            f.read_to_end(&mut b).map_err(unreadable)?;
            out.push((name, b));
        }
    }
    Ok(out)
}

/// Installs the plugin at `from` into its folder under `root`, replacing an older version but its
/// store, cache and assets, once `admits` lets its manifest in.
pub(crate) fn install(from: &Path, root: &Path, admits: impl FnOnce(&Manifest) -> Result<(), Refusal>) -> Result<Manifest, Refusal> {
    stage(from, root, admits)?.promote()
}

/// What a plugin keeps across its versions.
const KEPT: [&str; 3] = ["store", "cache", "assets"];

/// A plugin written and checked beside the installed version, in a folder of its own: another install
/// of the same plugin under way stages in another. Dropped unpromoted, it is removed.
pub(crate) struct Staged {
    manifest: Manifest,
    staging: PathBuf,
    folder: PathBuf,
}

fn unwritable(e: std::io::Error) -> Refusal {
    Refusal::Unreadable(format!("Could not save the plugin files: {e}"))
}

/// Writes the plugin at `from` beside the installed version and checks it there.
pub(crate) fn stage(from: &Path, root: &Path, admits: impl FnOnce(&Manifest) -> Result<(), Refusal>) -> Result<Staged, Refusal> {
    let files = files(from)?;
    let get = |n: &str| files.iter().find(|(name, _)| name == n).map(|(_, b)| b);
    let wasm = get("plugin.wasm").ok_or_else(|| Refusal::Unreadable("The plugin package is missing plugin.wasm".into()))?;
    let section = Manifest::section(wasm)?;
    let manifest = Manifest::of_section(&section)?;
    admits(&manifest)?;
    if manifest.extends("sound-stage") && manifest.stage.is_none() {
        return Err(Refusal::Unreadable("The plugin manifest is missing the sound stage slot".into()));
    }
    fs::create_dir_all(root).map_err(unwritable)?;
    let staging = (0..)
        .map(|n| root.join(format!(".{}.new-{n}", manifest.id)))
        .find_map(|at| match fs::create_dir(&at) {
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => None,
            made => Some(made.map(|()| at)),
        })
        .expect("a free name")
        .map_err(unwritable)?;
    let folder = root.join(&manifest.id);
    let staged = Staged { manifest, staging, folder };
    fs::create_dir_all(staged.staging.join("strings")).map_err(unwritable)?;
    for (name, bytes) in &files {
        fs::write(staged.staging.join(name), bytes).map_err(unwritable)?;
    }
    // Read at every start in place of the wasm.
    fs::write(staged.staging.join(MANIFEST), &section).map_err(unwritable)?;
    let missing = runtime::missing(&runtime::component(&staged.staging)?);
    if !missing.is_empty() {
        return Err(Refusal::Needs(missing));
    }
    Ok(staged)
}

impl Staged {
    /// Puts the plugin in the installed version's place with its store, cache and assets; on a failure
    /// the installed version stays as it was.
    pub(crate) fn promote(self) -> Result<Manifest, Refusal> {
        let _lock = crate::store::Store::new(&self.folder).lock().map_err(unwritable)?;
        let mut moved = Vec::new();
        let swapped = (|| {
            for kept in KEPT.into_iter().filter(|k| self.folder.join(k).exists()) {
                fs::rename(self.folder.join(kept), self.staging.join(kept))?;
                moved.push(kept);
            }
            let old = self.staging.with_file_name(format!(".{}.old", self.manifest.id));
            match fs::rename(&self.folder, &old) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
            if let Err(e) = fs::rename(&self.staging, &self.folder) {
                let _ = fs::rename(&old, &self.folder);
                return Err(e);
            }
            let _ = fs::remove_dir_all(&old);
            Ok(())
        })();
        if let Err(e) = swapped {
            for kept in moved {
                let _ = fs::rename(self.staging.join(kept), self.folder.join(kept));
            }
            return Err(unwritable(e));
        }
        Ok(self.manifest.clone())
    }
}

/// Removes what installs that never finished (nori stopped during one) left under `root`, beside a
/// plugin still installed.
pub(crate) fn sweep(root: &Path) {
    let Ok(entries) = fs::read_dir(root) else { return };
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let id = name.strip_prefix('.').and_then(|n| n.rsplit_once(".new").map(|(id, _)| id).or_else(|| n.strip_suffix(".old")));
        if id.is_some_and(|id| root.join(id).is_dir()) && e.path().is_dir() {
            let _ = fs::remove_dir_all(e.path());
        }
    }
}

impl Drop for Staged {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.staging);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{fixture, FIXTURE};

    #[test]
    fn two_installs_of_one_plugin_under_way_together_keep_it_and_its_data() {
        let root = nori_testdir::TempDir::new("plugins-two-installs");
        let from = fixture("");
        install(&from, root.path(), |_| Ok(())).unwrap();
        let folder = root.path().join(FIXTURE);
        fs::create_dir_all(folder.join("store")).unwrap();
        fs::write(folder.join("store/kept"), b"value").unwrap();
        // A local install and a repo update, both checked before either is put in place.
        let (first, second) = (stage(&from, root.path(), |_| Ok(())).unwrap(), stage(&from, root.path(), |_| Ok(())).unwrap());
        first.promote().unwrap();
        second.promote().unwrap();
        assert_eq!(fs::read(folder.join("store/kept")).unwrap(), b"value");
        assert!(folder.join("plugin.wasm").exists());
        let mut left: Vec<String> = fs::read_dir(root.path()).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        left.sort();
        assert_eq!(left, [format!(".{FIXTURE}.store.lock"), FIXTURE.to_string()], "nothing staged is left");
    }
}
