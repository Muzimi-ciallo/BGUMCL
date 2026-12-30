use rand::Rng;
use sjmcl_types::error::BGUMCLResult;
use sjmcl_types::partial::{PartialAccess, PartialUpdate};
use std::fs;
use std::path::{MAIN_SEPARATOR, Path, PathBuf};
use std::sync::Mutex;
use tauri::path::BaseDirectory;
use tauri::{AppHandle, Manager};

use crate::launcher_config::commands::retrieve_custom_background_list;
use crate::launcher_config::models::{
  BasicInfo, BuildType, GameConfig, GameDirectory, LauncherConfig,
};
use crate::utils::fs::calculate_sha256;
use crate::utils::portable::extract_assets;
use crate::{APP_DATA_DIR, EXE_PATH, IS_PORTABLE};

impl LauncherConfig {
  pub fn setup_with_app(&mut self, app: &AppHandle) -> BGUMCLResult<()> {
    // Resolve build_type and displayed version string.
    let is_dev = cfg!(debug_assertions);
    let pkg_version = app.package_info().version.to_string();
    let build_type = option_env!("BGUMCL_BUILD_TYPE")
      .map(|s| s.parse().unwrap_or(BuildType::Dev))
      .unwrap_or(match (is_dev, pkg_version.as_str()) {
        (true, _) => BuildType::Dev,
        (false, "0.0.0") => BuildType::Nightly,
        (false, "0.0.1") => BuildType::TestBuild,
        _ => BuildType::Release,
      });
    let version = match build_type {
      BuildType::Release => pkg_version,
      _ => build_type.to_string(),
    };

    // Set the default download cache directory if unset or not writable, and create it
    if self.download.cache.directory.as_os_str().is_empty()
      || fs::create_dir_all(&self.download.cache.directory).is_err()
    {
      self.download.cache.directory = app
        .path()
        .resolve::<PathBuf>("Download".into(), BaseDirectory::AppCache)?;
      fs::create_dir_all(&self.download.cache.directory)?;
    }

    // Random pick custom background image if enabled
    if self.appearance.background.random_custom {
      let app_handle = app.clone();
      match retrieve_custom_background_list(app_handle) {
        Ok(backgrounds) if !backgrounds.is_empty() => {
          let mut rng = rand::rng();
          let random_index = rng.random_range(0..backgrounds.len());
          self.appearance.background.choice = backgrounds[random_index].clone();
        }
        _ => {
          self.appearance.background.random_custom = false;
        }
      }
    }

    // Set default local game directories
    if self.local_game_directories.is_empty() {
      let mut dirs = Vec::new();

      #[cfg(target_os = "macos")]
      {
        if let Some(app_data_dir) = APP_DATA_DIR.get() {
          let app_data_subdir = app_data_dir.join("minecraft");
          dirs.push(GameDirectory {
            name: "APP_DATA_SUBDIR".to_string(),
            dir: app_data_subdir,
          });
        }
      }

      #[cfg(not(target_os = "macos"))]
      {
        if *IS_PORTABLE || cfg!(debug_assertions) {
          dirs.push(GameDirectory {
            name: "CURRENT_DIR".to_string(),
            dir: PathBuf::new(), // place holder, will be set later
          });
        } else {
          dirs.push(GameDirectory {
            name: "APP_DATA_SUBDIR".to_string(),
            dir: APP_DATA_DIR.get().unwrap().join(".minecraft"),
          });
        }
      }

      dirs.push(get_official_minecraft_directory(app));
      self.local_game_directories = dirs;
    }

    for (dir, error) in
      initialize_managed_game_directories(&mut self.local_game_directories, &crate::EXE_DIR)
    {
      // Leave configured paths intact if they are temporarily unavailable.
      // Do not silently treat a failed initialization as a successful one.
      log::warn!(
        "Failed to initialize game directory {}: {}",
        dir.display(),
        error
      );
    }

    // Extract assets if the application is portable
    if *IS_PORTABLE {
      let _ = extract_assets(app);
    }

    self.basic_info = BasicInfo {
      launcher_version: version,
      platform: tauri_plugin_os::platform().to_string(),
      arch: tauri_plugin_os::arch().to_string(),
      os_type: tauri_plugin_os::type_().to_string(),
      platform_version: tauri_plugin_os::version().to_string(),
      exe_sha256: calculate_sha256(&EXE_PATH).unwrap_or_default(),
      is_portable: *IS_PORTABLE,
      is_exe_path_available: check_exe_path_availability(app),
      // below set to default, will be updated later in first time calling `check_full_login_availability`
      is_china_mainland_ip: false,
      allow_full_login_feature: true,
      // build metadata: compile-time constants may be injected by build.rs
      build_type,
      build_commit_sha: option_env!("BGUMCL_COMMIT_SHA").unwrap_or("").to_string(),
    };

    log::info!(
      "Launcher basic info: {}",
      serde_json::to_string(&self.basic_info).unwrap_or_else(|_| format!("{:?}", self.basic_info))
    );

    Ok(())
  }

  pub fn replace_with_preserved(&mut self, new_config: LauncherConfig, preserved_fields: &[&str]) {
    // Preserve some fields when restore or import
    let mut backup_values = Vec::new();
    for key in preserved_fields {
      if let Ok(value) = self.access(key) {
        backup_values.push((key, value));
      }
    }

    *self = new_config;

    for (key, value) in backup_values {
      let _ = self.update(key, &value);
    }
  }
}

// Managed directories are usable immediately after first launch, including
// when an existing empty root was created by an older launcher.
fn initialize_managed_game_directories(
  directories: &mut [GameDirectory],
  exe_dir: &Path,
) -> Vec<(PathBuf, std::io::Error)> {
  let mut errors = Vec::new();
  for directory in directories {
    if directory.name == "CURRENT_DIR" {
      directory.dir = exe_dir.join(".minecraft");
    }

    // The official launcher directory and explicitly added game directories
    // are not ours to create or change during BGUMCL startup.
    if !matches!(directory.name.as_str(), "CURRENT_DIR" | "APP_DATA_SUBDIR") {
      continue;
    }

    let result = (|| -> std::io::Result<()> {
      fs::create_dir_all(&directory.dir)?;
      for subdir in ["versions", "assets", "libraries"] {
        fs::create_dir_all(directory.dir.join(subdir))?;
      }
      Ok(())
    })();
    if let Err(error) = result {
      errors.push((directory.dir.clone(), error));
    }
  }
  errors
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn fresh_launcher_initializes_managed_game_folders_without_touching_custom_dirs() {
    let root = std::env::temp_dir().join(format!("bgumcl-first-launch-{}", uuid::Uuid::new_v4()));
    let exe_dir = root.join("portable");
    let app_data = root.join("app-data").join(".minecraft");
    let official = root.join("official");
    let custom = root.join("custom");
    let mut directories = vec![
      GameDirectory {
        name: "CURRENT_DIR".into(),
        dir: PathBuf::new(),
      },
      GameDirectory {
        name: "APP_DATA_SUBDIR".into(),
        dir: app_data.clone(),
      },
      GameDirectory {
        name: "OFFICIAL_DIR".into(),
        dir: official.clone(),
      },
      GameDirectory {
        name: "CUSTOM".into(),
        dir: custom.clone(),
      },
    ];

    assert!(initialize_managed_game_directories(&mut directories, &exe_dir).is_empty());
    assert_eq!(directories[0].dir, exe_dir.join(".minecraft"));
    for managed in [&directories[0].dir, &app_data] {
      for child in ["versions", "assets", "libraries"] {
        assert!(managed.join(child).is_dir());
      }
    }
    assert!(!official.exists());
    assert!(!custom.exists());

    // Repeated launch must be idempotent and preserve existing instances.
    let existing = directories[0].dir.join("versions").join("existing.json");
    fs::write(&existing, b"existing instance").unwrap();
    assert!(initialize_managed_game_directories(&mut directories, &exe_dir).is_empty());
    assert_eq!(fs::read(&existing).unwrap(), b"existing instance");
    // If an older release only created the empty root, fill in missing folders.
    fs::remove_dir(directories[0].dir.join("assets")).unwrap();
    assert!(initialize_managed_game_directories(&mut directories, &exe_dir).is_empty());
    assert!(directories[0].dir.join("assets").is_dir());

    fs::remove_dir_all(root).unwrap();
  }

  #[test]
  fn managed_game_folder_initialization_reports_file_collision() {
    let root = std::env::temp_dir().join(format!(
      "bgumcl-first-launch-collision-{}",
      uuid::Uuid::new_v4()
    ));
    fs::create_dir_all(&root).unwrap();
    let blocked = root.join(".minecraft");
    fs::write(&blocked, b"do not overwrite").unwrap();
    let mut directories = vec![GameDirectory {
      name: "CURRENT_DIR".into(),
      dir: PathBuf::new(),
    }];
    let errors = initialize_managed_game_directories(&mut directories, &root);
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].0, blocked);
    assert_eq!(fs::read(&blocked).unwrap(), b"do not overwrite");
    fs::remove_dir_all(root).unwrap();
  }
}
fn get_official_minecraft_directory(app: &AppHandle) -> GameDirectory {
  let minecraft_dir: PathBuf;

  #[cfg(target_os = "windows")]
  {
    // Windows: {FOLDERID_RoamingAppData}\.minecraft
    minecraft_dir = app
      .path()
      .resolve::<PathBuf>(".minecraft".into(), BaseDirectory::Data)
      .unwrap_or_else(|_| PathBuf::from(r"C:\Users\Default\AppData\Roaming\.minecraft"));
  }

  #[cfg(target_os = "macos")]
  {
    // macOS: ~/Library/Application Support/minecraft
    minecraft_dir = app
      .path()
      .resolve::<PathBuf>("minecraft".into(), BaseDirectory::Data)
      .unwrap_or_else(|_| PathBuf::from("/Users/Shared/Library/Application Support/minecraft"));
  }

  #[cfg(target_os = "linux")]
  {
    // Linux: ~/.minecraft
    minecraft_dir = app
      .path()
      .resolve::<PathBuf>(".minecraft".into(), BaseDirectory::Home)
      .unwrap_or_else(|_| PathBuf::from("/home/user/.minecraft"));
  }

  GameDirectory {
    name: "OFFICIAL_DIR".to_string(),
    dir: minecraft_dir,
  }
}

pub fn get_global_game_config(app: &AppHandle) -> GameConfig {
  app
    .state::<Mutex<LauncherConfig>>()
    .lock()
    .unwrap()
    .global_game_config
    .clone()
}

// Check if the executable is running from a temporary or non-persistent path
pub fn check_exe_path_availability(app: &AppHandle) -> bool {
  let exe_str = &*EXE_PATH.to_string_lossy();

  if app
    .path()
    .resolve::<PathBuf>("".into(), BaseDirectory::Temp)
    .is_ok_and(|temp| exe_str.starts_with(&*temp.to_string_lossy()))
  {
    return false;
  }

  // generic keywords and OS-specific hard rules
  // modified from: https://github.com/HMCL-dev/HMCL/blob/0a0476b6d32ccd689c7166d25326c1a81cf64564/HMCL/src/main/java/org/jackhuang/hmcl/Launcher.java#L192
  let exe_lower = exe_str.to_lowercase();
  let keywords = ["temp", "cache", "caches", ".cache"];
  for k in keywords {
    let needle = format!("{sep}{k}{sep}", sep = MAIN_SEPARATOR);
    if exe_lower.contains(&needle) {
      return false;
    }
  }

  #[cfg(target_os = "windows")]
  {
    !(exe_str.contains("\\Temporary Internet Files\\")
      || exe_str.contains("\\INetCache\\")
      || exe_str.contains("\\$Recycle.Bin\\"))
  }

  #[cfg(target_os = "linux")]
  {
    !(exe_str.starts_with("/tmp/")
      || exe_str.starts_with("/var/tmp/")
      || exe_str.starts_with("/var/cache/")
      || exe_str.starts_with("/dev/shm/")
      // /run is tmpfs, while /run/media is a common mount point on some Linux distributions.
      || (exe_str.starts_with("/run/") && !exe_str.starts_with("/run/media/"))
      || exe_str.contains("/Trash/"))
  }

  #[cfg(target_os = "macos")]
  {
    !(exe_str.starts_with("/var/folders/")
      || exe_str.starts_with("/private/var/folders/")
      || exe_str.starts_with("/tmp/")
      || exe_str.starts_with("/var/tmp/")
      || exe_str.starts_with("/private/tmp/")
      || exe_str.starts_with("/private/var/tmp/")
      || exe_str.contains("/.Trash/"))
  }
}
