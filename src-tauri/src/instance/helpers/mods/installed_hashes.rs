//! Read-only fingerprints for the selected instance's enabled mod archives.
//! No project-name guesses, recursion, file writes, or remote lookups.
use std::fs;
use std::io;
use std::path::Path;

use serde::Serialize;
use sha1::{Digest, Sha1};
use sjmcl_types::error::{BGUMCLError, BGUMCLResult};

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstalledModFile {
  pub file_name: String,
  pub sha1: Option<String>,
  pub enabled: bool,
}

fn is_link(meta: &fs::Metadata) -> bool {
  #[cfg(windows)]
  {
    use std::os::windows::fs::MetadataExt;
    // Exclude junctions and other reparse points too.
    if meta.file_attributes() & 0x400 != 0 {
      return true;
    }
  }
  meta.file_type().is_symlink()
}

fn is_hidden(meta: &fs::Metadata) -> bool {
  #[cfg(windows)]
  {
    use std::os::windows::fs::MetadataExt;
    return meta.file_attributes() & 0x2 != 0;
  }
  #[cfg(not(windows))]
  {
    let _ = meta;
    false
  }
}

pub fn scan_installed_mod_files(
  mods: &Path,
  forge_style: bool,
) -> BGUMCLResult<Vec<InstalledModFile>> {
  let metadata = match fs::symlink_metadata(mods) {
    Ok(meta) => meta,
    Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
    Err(err) => return Err(err.into()),
  };
  if is_link(&metadata) || !metadata.is_dir() {
    return Err(BGUMCLError(
      "The instance's mods directory is not a regular directory".into(),
    ));
  }

  let mut result = Vec::new();
  for entry in fs::read_dir(mods)? {
    let entry = entry?;
    let file_name = entry.file_name().to_string_lossy().to_string();
    let lower = file_name.to_ascii_lowercase();
    if !lower.ends_with(".jar") && !lower.ends_with(".jar.disabled") {
      continue;
    }

    // Only exact, enabled .jar archives may satisfy dependencies. A disabled
    // archive or an unexpected entry with this name can still block overwrites.
    let metadata = fs::symlink_metadata(entry.path())?;
    let regular = !is_link(&metadata) && metadata.is_file();
    let sha1 = if regular {
      let mut file = fs::File::open(entry.path())?;
      let mut hasher = Sha1::new();
      io::copy(&mut file, &mut hasher)?;
      Some(hex::encode(hasher.finalize()))
    } else {
      None
    };
    result.push(InstalledModFile {
      file_name: file_name.clone(),
      sha1,
      enabled: regular
        && if forge_style {
          // Forge/NeoForge's ModsFolderLocator lowercases the name.
          lower.ends_with(".jar")
        } else {
          // Fabric's candidate finder checks the literal extension and visibility;
          // use the same conservative rule for the other loaders.
          file_name.ends_with(".jar") && !file_name.starts_with('.') && !is_hidden(&metadata)
        },
    });
  }
  Ok(result)
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn exact_fingerprints_and_disabled_names_without_recursion() {
    let root =
      std::env::temp_dir().join(format!("bgumcl-dependency-hash-{}", uuid::Uuid::new_v4()));
    assert!(scan_installed_mod_files(&root, true).unwrap().is_empty());
    assert!(!root.exists(), "scan must not create missing mods folders");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("different-name.jar"), b"abc").unwrap();
    fs::write(root.join("disabled.jar.disabled"), b"abc").unwrap();
    fs::write(root.join("other.jar"), b"abd").unwrap();
    fs::write(root.join("other.txt"), b"abc").unwrap();
    fs::write(root.join("uppercase.JAR"), b"abc").unwrap();
    fs::write(root.join(".hidden.jar"), b"abc").unwrap();
    fs::create_dir(root.join("collision.jar")).unwrap();
    fs::write(root.join("collision.jar").join("nested.jar"), b"abc").unwrap();

    let files = scan_installed_mod_files(&root, true).unwrap();
    assert_eq!(files.len(), 6);
    assert!(
      files
        .iter()
        .find(|f| f.file_name == "uppercase.JAR")
        .unwrap()
        .enabled
    );
    let strict = scan_installed_mod_files(&root, false).unwrap();
    assert!(
      !strict
        .iter()
        .find(|f| f.file_name == "uppercase.JAR")
        .unwrap()
        .enabled
    );
    assert!(
      !strict
        .iter()
        .find(|f| f.file_name == ".hidden.jar")
        .unwrap()
        .enabled
    );
    let exact = files
      .iter()
      .find(|f| f.file_name == "different-name.jar")
      .unwrap();
    assert!(exact.enabled);
    assert_eq!(
      exact.sha1.as_deref(),
      Some("a9993e364706816aba3e25717850c26c9cd0d89d")
    );
    let disabled = files
      .iter()
      .find(|f| f.file_name == "disabled.jar.disabled")
      .unwrap();
    assert!(!disabled.enabled);
    assert_eq!(disabled.sha1, exact.sha1);
    let other = files.iter().find(|f| f.file_name == "other.jar").unwrap();
    assert_ne!(other.sha1, exact.sha1);
    let collision = files
      .iter()
      .find(|f| f.file_name == "collision.jar")
      .unwrap();
    assert!(!collision.enabled && collision.sha1.is_none());
    // Non-recursive helper did not change any file.
    assert_eq!(fs::read(root.join("different-name.jar")).unwrap(), b"abc");

    // Fixed, verified test directory only.
    assert_eq!(root.parent(), Some(std::env::temp_dir().as_path()));
    fs::remove_dir_all(root).unwrap();
  }
}
