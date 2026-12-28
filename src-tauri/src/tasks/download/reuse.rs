//! Reuse exact artifacts from other instances in this game directory.
//! Only the download job writes the new file. No links, persistent cache or
//! changes to the source instance, and no extra trust in local filenames.

use super::DownloadParam;
use sha1::{Digest, Sha1};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::io::AsyncWriteExt;
use tokio::sync::{OnceCell, Semaphore};

static READERS: Semaphore = Semaphore::const_new(2);
const MAX_BYTES: u64 = 128 * 1024 * 1024;

#[derive(Default)]
pub(super) struct LocalFiles {
  siblings: OnceCell<(PathBuf, Arc<Vec<PathBuf>>)>,
}

fn regular(path: &Path, directory: bool) -> bool {
  let Ok(meta) = fs::symlink_metadata(path) else {
    return false;
  };
  #[cfg(windows)]
  {
    use std::os::windows::fs::MetadataExt;
    // Skip junctions and other reparse points as well as symbolic links.
    if meta.file_attributes() & 0x400 != 0 {
      return false;
    }
  }
  if directory {
    meta.is_dir()
  } else {
    meta.is_file()
  }
}

fn instances(root: &Path, target: &Path) -> Vec<PathBuf> {
  let mut dirs = Vec::new();
  if let Ok(entries) = fs::read_dir(root) {
    for entry in entries.flatten() {
      let path = entry.path();
      if path != target && regular(&path, true) {
        dirs.push(path);
      }
    }
  }
  dirs
}

fn verified_bytes(path: &Path, hash: &str) -> Option<Vec<u8>> {
  if !regular(path, false) {
    return None;
  }
  let input = fs::File::open(path).ok()?;
  let size = input.metadata().ok()?.len();
  if size == 0 || size > MAX_BYTES {
    return None;
  }
  let mut data = Vec::with_capacity(size as usize);
  input.take(size + 1).read_to_end(&mut data).ok()?;
  (data.len() as u64 == size && hex::encode(Sha1::digest(&data)).eq_ignore_ascii_case(hash))
    .then_some(data)
}

impl LocalFiles {
  pub(super) async fn try_copy(&self, param: &DownloadParam, dest: &Path) -> Option<i64> {
    let hash = param.sha1.as_ref()?;
    if hash.len() != 40
      || !hash.bytes().all(|c| c.is_ascii_hexdigit())
      || !matches!(
        param.src.host_str(),
        Some("mod.mcimirror.top" | "cdn.modrinth.com")
      )
      || !param.src.path().starts_with("/data/")
    {
      return None;
    }
    let folder = dest.parent()?;
    let instance = folder.parent()?;
    let root = instance.parent()?;
    let category = folder.file_name()?.to_str()?;
    let name = dest.file_name()?.to_str()?;
    if root.file_name()? != "versions"
      || name.contains(':')
      || !matches!(
        (category, dest.extension()?.to_str()?),
        ("mods", "jar") | ("resourcepacks" | "shaderpacks", "zip")
      )
    {
      return None;
    }
    let (base, candidates) = self
      .siblings
      .get_or_init(|| async {
        let parent = root.to_owned();
        let target = instance.to_owned();
        let dirs = tokio::task::spawn_blocking(move || instances(&parent, &target))
          .await
          .unwrap_or_default();
        (root.to_owned(), Arc::new(dirs))
      })
      .await;
    if base != root || candidates.is_empty() {
      return None;
    }
    let _permit = READERS.acquire().await.ok()?;
    let dirs = candidates.clone();
    let relative = Path::new(category).join(name);
    let hash = hash.clone();
    let target = dest.to_owned();
    let data = tokio::task::spawn_blocking(move || {
      if target.exists() || !regular(target.parent()?, true) {
        return None;
      }
      dirs.iter().find_map(|dir| {
        let source = dir.join(&relative);
        if !regular(source.parent()?, true) {
          return None;
        }
        verified_bytes(&source, &hash)
      })
    })
    .await
    .ok()??;

    let mut out = tokio::fs::OpenOptions::new()
      .write(true)
      .create_new(true)
      .open(dest)
      .await
      .ok()?;
    if out.write_all(&data).await.is_err() || out.flush().await.is_err() {
      drop(out);
      let _ = tokio::fs::remove_file(dest).await;
      return None;
    }
    Some(data.len() as i64)
  }
}
