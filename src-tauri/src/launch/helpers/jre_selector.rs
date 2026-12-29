use sjmcl_types::error::BGUMCLResult;
use std::cmp::Ordering;
use std::sync::Mutex;
use tauri::{AppHandle, Manager};

use crate::instance::helpers::game_version::compare_game_versions;
use crate::instance::models::misc::Instance;
use crate::launch::models::LaunchError;
use crate::launcher_config::models::{GameJava, JavaInfo};

pub async fn select_java_runtime(
  app: &AppHandle,
  game_java: Option<&GameJava>, // None means force auto selection for some installation flows.
  instance: &Instance,
  client_json_req: i32,
  // TODO: pass client and mod loader info to calculate version with more rules, instead of passing require version
  // ref: https://github.com/Hex-Dragon/PCL2/blob/16e09c792ce8c13435fc6827e6da54170aaa3bc0/Plain%20Craft%20Launcher%202/Modules/Minecraft/ModLaunch.vb#L1130
) -> BGUMCLResult<JavaInfo> {
  let java_list = app.state::<Mutex<Vec<JavaInfo>>>().lock()?.clone();

  if let Some(game_java) = game_java.filter(|game_java| !game_java.auto) {
    return java_list
      .iter()
      .find(|j| j.exec_path == game_java.exec_path)
      .cloned()
      .ok_or_else(|| LaunchError::SelectedJavaUnavailable.into());
  }

  let min_version_req =
    get_minimum_java_version_by_game(app, instance, client_json_req, true).await;

  // LaunchWrapper-based Forge expects Java 8 and cannot use Java 9+ class loaders.
  let legacy_forge = requires_java_8(instance);
  best_runtime(
    &java_list,
    min_version_req,
    tauri_plugin_os::arch(),
    legacy_forge,
  )
  .cloned()
  .ok_or_else(|| LaunchError::NoSuitableJava.into())
}

pub fn requires_java_8(instance: &Instance) -> bool {
  matches!(
    instance.mod_loader.loader_type,
    crate::instance::models::misc::ModLoaderType::Forge
      | crate::instance::models::misc::ModLoaderType::LegacyForge
  ) && instance
    .mod_loader
    .version
    .split('.')
    .next()
    .and_then(|v| v.parse::<u32>().ok())
    .is_some_and(|v| v < 25)
}

fn best_runtime<'a>(
  javas: &'a [JavaInfo],
  minimum: i32,
  arch: &str,
  legacy_forge: bool,
) -> Option<&'a JavaInfo> {
  javas
    .iter()
    .filter(|java| java.major_version >= minimum && (!legacy_forge || java.major_version == 8))
    .min_by_key(|java| {
      (
        java.major_version,
        java.arch != arch,
        matches!(java.arch.as_str(), "x86" | "arm"),
      )
    })
}

/// Get minimum java version requirement by game client version
/// ref: https://zh.minecraft.wiki/w/Java%E7%89%88?variant=zh-cn#%E8%BD%AF%E4%BB%B6%E9%9C%80%E6%B1%82
pub async fn get_minimum_java_version_by_game(
  app: &AppHandle,
  instance: &Instance,
  client_json_req: i32,
  fallback_fetch_remote: bool,
) -> i32 {
  get_minimum_java_version_by_client(app, instance, fallback_fetch_remote)
    .await
    .max(client_json_req)
}

async fn get_minimum_java_version_by_client(
  app: &AppHandle,
  instance: &Instance,
  fallback_fetch_remote: bool,
) -> i32 {
  // only allow fallback remote fetch here in the launch process, as Java selection and command generation are used sequentially.
  // ref: https://github.com/UNIkeEN/BGUMCL/pull/799
  // 26.1(26.1-snapshot-1)+
  if compare_game_versions(
    app,
    &instance.version,
    "26.1-snapshot-1",
    fallback_fetch_remote,
  )
  .await
    >= Ordering::Equal
  {
    return 25;
  }
  // 1.20.5(24w14a)+
  if compare_game_versions(app, &instance.version, "24w14a", false).await >= Ordering::Equal {
    return 21;
  }
  // 1.18(1.18-pre2)+
  if compare_game_versions(app, &instance.version, "1.18-pre2", false).await >= Ordering::Equal {
    return 17;
  }
  // 1.17(21w19a)+
  if compare_game_versions(app, &instance.version, "21w19a", false).await >= Ordering::Equal {
    return 16;
  }
  8
}

#[cfg(test)]
mod tests {
  use super::*;
  #[test]
  fn auto_selection_prefers_required_major_and_native_arch() {
    let javas =
      [(21, "x86_64"), (17, "x86"), (17, "x86_64"), (8, "x86")].map(|(major_version, arch)| {
        JavaInfo {
          major_version,
          arch: arch.into(),
          ..Default::default()
        }
      });
    assert_eq!(
      best_runtime(&javas, 17, "x86_64", false).unwrap().arch,
      "x86_64"
    );
    assert_eq!(
      best_runtime(&javas, 18, "x86_64", false)
        .unwrap()
        .major_version,
      21
    );
    assert!(best_runtime(&javas, 25, "x86_64", false).is_none());
    assert!(best_runtime(&javas[..3], 8, "x86_64", true).is_none());
    assert_eq!(
      best_runtime(&javas, 8, "x86_64", true)
        .unwrap()
        .major_version,
      8
    );
  }
}
