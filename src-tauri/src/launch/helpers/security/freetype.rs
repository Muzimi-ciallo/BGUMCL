//! [Minecraft2Shell](https://wurst.wiki/minecraft2shell): remote code execution
//! through vulnerable FreeType builds used by Minecraft.
//!
//! Affected: Minecraft instances using vulnerable LWJGL FreeType dependencies;
//! see the advisory for the full affected range.
//!
//! Mitigation: replace FreeType Java and native JARs for LWJGL 3.4.1 and 3.4.3
//! with Mojang's patched builds and require SHA-1 validation before launch.
//!
//! - Covers Linux x86_64, macOS x86_64/ARM64, and Windows x86_64/ARM64.
//!   Windows x86 is covered for 3.4.1 only.
//! - LWJGL 3.3.3 is deferred to a separate update. Windows x86 retains
//!   the original dependencies for LWJGL 3.4.3 because no corresponding
//!   Mojang-patched native is available.
//! - Other platforms (including Linux ARM64) retain their existing library
//!   selection and are not covered by this mitigation.
//!
//! References: [HMCL #7360](https://github.com/HMCL-dev/HMCL/pull/7360)
//! and [HMCL #7370](https://github.com/HMCL-dev/HMCL/pull/7370).

use serde::Deserialize;
use sjmcl_types::error::{BGUMCLError, BGUMCLResult};
use std::collections::HashMap;
use std::path::Path;

use crate::instance::helpers::client_json::{
  DownloadsArtifact, FeaturesInfo, IsAllowed, LibrariesDownloads, LibrariesValue, McClientInfo,
};
use crate::launch::helpers::file_validator::{
  convert_library_name_to_path, get_invalid_library_files,
};
use crate::resource::helpers::misc::get_download_api;
use crate::resource::models::{ResourceType, SourceType};
use crate::tasks::PTaskParam;

const FREETYPE_COORDINATE: &str = "org.lwjgl:lwjgl-freetype:";
const FREETYPE_SECURITY_PATCHES: &str =
  include_str!("../../../../assets/game/freetype-patches.json");

#[derive(Deserialize)]
struct FreeTypePatch {
  version: String,
  artifacts: HashMap<String, (String, i64)>,
}

fn freetype_coordinate_parts(name: &str) -> Option<(&str, &str)> {
  let name = name.strip_suffix("@jar").unwrap_or(name);
  let coordinate = name.strip_prefix(FREETYPE_COORDINATE)?;
  Some(coordinate.split_once(':').unwrap_or((coordinate, "")))
}

pub(crate) fn apply_freetype_patches(
  client_info: &mut McClientInfo,
  os: &str,
  arch: &str,
) -> BGUMCLResult<Vec<LibrariesValue>> {
  if !matches!(
    (os, arch),
    ("linux", "x86_64")
      | ("macos", "x86_64" | "aarch64")
      | ("windows", "x86" | "x86_64" | "aarch64")
  ) {
    return Ok(Vec::new());
  }

  let patches: HashMap<String, FreeTypePatch> = serde_json::from_str(FREETYPE_SECURITY_PATCHES)?;
  let official = get_download_api(SourceType::Official, ResourceType::Libraries)?;
  let mut patched_libraries = Vec::new();
  let windows_x86 = os == "windows" && arch == "x86";
  if os == "windows" && !windows_x86 {
    // Some manifests still list this unpublished classifier for every Windows JVM.
    client_info.libraries.retain(|library| {
      !matches!(
        freetype_coordinate_parts(&library.name),
        Some(("3.4.3" | "3.4.3-mojang-2.15.0", "natives-windows-x86"))
      )
    });
  }

  for library in &mut client_info.libraries {
    let Some((version, classifier)) = freetype_coordinate_parts(&library.name) else {
      continue;
    };
    let Some(patch) = patches
      .get(version)
      .or_else(|| patches.values().find(|patch| patch.version == version))
    else {
      continue;
    };
    // Keep the original Java and native pair when no patched x86 native is available.
    if windows_x86 && !patch.artifacts.contains_key("natives-windows-x86") {
      continue;
    }
    if !library.is_allowed(&FeaturesInfo::default(), arch)? {
      continue;
    }
    let (sha1, size) = patch
      .artifacts
      .get(classifier)
      .filter(|_| library.natives.is_none())
      .ok_or_else(|| BGUMCLError(format!("No patched FreeType artifact for {}", library.name)))?;
    let mut name = format!("{FREETYPE_COORDINATE}{}", patch.version);
    if !classifier.is_empty() {
      name.push(':');
      name.push_str(classifier);
    }
    let path = convert_library_name_to_path(&name, None)?;
    let url = official.join(&path)?.into();

    // Keep the original rules and classifier, but use only the pinned patched artifact.
    library.name = name;
    library.downloads = Some(LibrariesDownloads {
      artifact: Some(DownloadsArtifact {
        path,
        url,
        sha1: sha1.clone(),
        size: *size,
      }),
      ..Default::default()
    });
    patched_libraries.push(library.clone());
  }

  Ok(patched_libraries)
}

pub async fn prepare_freetype_security_libraries(
  client_info: &mut McClientInfo,
  library_path: &Path,
  source: SourceType,
  arch: &str,
) -> BGUMCLResult<Vec<PTaskParam>> {
  let os = tauri_plugin_os::type_().to_string();
  let libraries = apply_freetype_patches(client_info, &os, arch)?;
  if libraries.is_empty() {
    return Ok(Vec::new());
  }
  let security_info = McClientInfo {
    libraries,
    ..Default::default()
  };
  get_invalid_library_files(source, library_path, &security_info, arch, true).await
}

#[cfg(test)]
mod tests {
  use super::*;
  fn client(version: &str) -> McClientInfo {
    McClientInfo {
      libraries: [
        "",
        ":natives-windows",
        ":natives-windows-x86",
        ":natives-windows-arm64",
      ]
      .map(|suffix| LibrariesValue {
        name: format!("{FREETYPE_COORDINATE}{version}{suffix}"),
        ..Default::default()
      })
      .to_vec(),
      ..Default::default()
    }
  }

  #[test]
  fn pins_java_and_matching_native_and_rechecks_patched_names() {
    for version in ["3.4.1", "3.4.3"] {
      let mut info = client(version);
      for _ in 0..2 {
        let patched = apply_freetype_patches(&mut info, "windows", "x86_64").unwrap();
        assert_eq!(patched.len(), 2);
        for lib in patched {
          let artifact = lib.downloads.unwrap().artifact.unwrap();
          assert!(artifact.path.contains("-mojang-2.15.0"));
          assert!(artifact.url.starts_with("https://libraries.minecraft.net/"));
          assert_eq!(artifact.sha1.len(), 40);
        }
      }
    }
  }

  #[test]
  fn unsupported_combinations_preserve_original_pairs() {
    for (v, os, arch) in [
      ("3.4.3", "windows", "x86"),
      ("3.3.3", "windows", "x86_64"),
      ("3.4.1", "linux", "aarch64"),
    ] {
      let mut info = client(v);
      assert!(
        apply_freetype_patches(&mut info, os, arch)
          .unwrap()
          .is_empty()
      );
      assert!(
        info
          .libraries
          .iter()
          .all(|lib| !lib.name.contains("mojang"))
      );
    }
  }

  #[tokio::test]
  async fn corrupted_patched_jar_is_queued_for_repair() {
    let mut info = client("3.4.1");
    // This test uses the x86_64 fixture on supported desktop operating systems.
    let root = std::env::temp_dir().join(format!("bgumcl-freetype-{}", uuid::Uuid::new_v4()));
    let files =
      prepare_freetype_security_libraries(&mut info, &root, SourceType::Official, "x86_64")
        .await
        .unwrap();
    let PTaskParam::Download(file) = &files[0];
    std::fs::create_dir_all(file.dest.parent().unwrap()).unwrap();
    std::fs::write(&file.dest, b"corrupt").unwrap();
    let retry =
      prepare_freetype_security_libraries(&mut info, &root, SourceType::Official, "x86_64")
        .await
        .unwrap();
    std::fs::remove_dir_all(&root).unwrap();
    assert!(
      retry
        .iter()
        .any(|PTaskParam::Download(task)| task.dest == file.dest && task.sha1.is_some())
    );
  }
}
