use cafebabe::constant_pool::{ConstantPoolItem, LiteralConstant};
use serde::{Deserialize, Serialize};
use sjmcl_types::error::BGUMCLResult;
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use tauri::AppHandle;
use url::Url;
use zip::ZipArchive;

use crate::instance::helpers::client_json::{
  DownloadsArtifact, DownloadsValue, LibrariesDownloads, LibrariesValue, McClientInfo,
  reset_fields_from_patches,
};
use crate::instance::helpers::loader::common::add_library_entry;
use crate::instance::helpers::misc::get_instance_subdir_paths;
use crate::instance::models::misc::{
  Instance, InstanceError, InstanceSubdirType, ModLoader, ModLoaderStatus,
};
use crate::launch::helpers::file_validator::convert_library_name_to_path;
use crate::resource::helpers::loader_meta::forge::get_legacy_forge_file;
use crate::resource::helpers::misc::get_download_api;
use crate::resource::models::{ResourceType, SourceType};
use crate::tasks::PTaskParam;
use crate::tasks::commands::schedule_progressive_task_group;
use crate::tasks::download::DownloadParam;

pub(crate) const LEGACY_ARCHIVE: &str = "legacyForgeArchive";

// The existing downloader derives mirror candidates from the official Maven URL.
fn forge_file_url(
  game: &str,
  loader: &ModLoader,
  category: &str,
  format: &str,
) -> BGUMCLResult<Url> {
  let version = [
    game,
    &loader.version,
    loader.branch.as_deref().unwrap_or(""),
  ]
  .into_iter()
  .filter(|s| !s.is_empty())
  .collect::<Vec<_>>()
  .join("-");
  if !version
    .bytes()
    .all(|c| c.is_ascii_alphanumeric() || b".-_+".contains(&c))
  {
    return Err(InstanceError::InvalidSourcePath.into());
  }
  Ok(
    get_download_api(SourceType::Official, ResourceType::ForgeInstall)?
      .join(&format!("{version}/forge-{version}-{category}.{format}"))?,
  )
}

// Additional client dependencies listed by the first Forge 1.6.1 installer (8.9.0.753).
const EARLY_FORGE_LAUNCHWRAPPER_LIBRARIES: &[(&str, ResourceType, i64, &str)] = &[
  (
    "net.minecraft:launchwrapper:1.3",
    ResourceType::Libraries,
    17357,
    "78049b4cc4611e812a8d2e27c08a295d15df1fba",
  ),
  (
    "org.ow2.asm:asm-all:4.1",
    ResourceType::Libraries,
    214592,
    "054986e962b88d8660ae4566475658469595ef58",
  ),
  (
    "lzma:lzma:0.0.1",
    ResourceType::Libraries,
    5762,
    "521616dc7487b42bef0e803bd2fa3faf668101d7",
  ),
  (
    "org.scala-lang:scala-library:2.10.2",
    ResourceType::ForgeMavenNew,
    7121818,
    "6ba65d12cd09d441083262d6f73d2257fec7c663",
  ),
  (
    "org.scala-lang:scala-compiler:2.10.2",
    ResourceType::ForgeMavenNew,
    14411577,
    "64c8b1380cc53d6850823d6e4e7ae984aa44ef9c",
  ),
];

fn legacy_forge_coordinate(game_version: &str, loader: &ModLoader, category: &str) -> String {
  format!(
    "net.minecraftforge:forge:{}-{}:{}@zip",
    game_version, loader.version, category
  )
}

pub async fn install_forge_loader(
  app: &AppHandle,
  game_version: &str,
  loader: &ModLoader,
  lib_dir: PathBuf,
  client_info: &mut McClientInfo,
  task_params: &mut Vec<PTaskParam>,
) -> BGUMCLResult<()> {
  // Modern Forge always ships an installer. Avoid an additional mirror request.
  let legacy_file = if loader
    .version
    .split('.')
    .next()
    .and_then(|v| v.parse::<u32>().ok())
    .is_some_and(|v| v <= 8)
  {
    get_legacy_forge_file(app, game_version, &loader.version, loader.branch.as_deref()).await
  } else {
    None
  };
  let (category, format) = legacy_file
    .as_ref()
    .map(|file| (file.category.as_str(), file.format.as_str()))
    .unwrap_or(("installer", "jar"));
  let src = forge_file_url(game_version, loader, category, format)?;

  let installer_coord = legacy_file
    .as_ref()
    .map(|file| legacy_forge_coordinate(game_version, loader, &file.category))
    .unwrap_or_else(|| format!("net.minecraftforge:forge:{}-installer", loader.version));
  let installer_rel = convert_library_name_to_path(&installer_coord, None)?;
  let installer_path = lib_dir.join(&installer_rel);

  // Persist the selected archive across retries and restarts. A cached installer
  // from a different instance must never decide which installation path to use.
  client_info.downloads.remove(LEGACY_ARCHIVE);
  let sha1 = if let Some(file) = legacy_file {
    if file.hash.len() != 40 || !file.hash.bytes().all(|b| b.is_ascii_hexdigit()) {
      return Err(InstanceError::InstallProfileParseError.into());
    }
    let hash = file.hash.to_ascii_lowercase();
    client_info.downloads.insert(
      LEGACY_ARCHIVE.into(),
      DownloadsValue {
        url: src.to_string(),
        sha1: hash.clone(),
        ..Default::default()
      },
    );
    Some(hash)
  } else {
    None
  };
  task_params.push(PTaskParam::Download(DownloadParam {
    src,
    dest: installer_path,
    filename: None,
    sha1,
  }));
  Ok(())
}

// Forge marks bundled libraries and processor outputs with an empty URL. These
// are still classpath entries, but there is no Maven download to schedule.
fn forge_download_task(lib_dir: &Path, lib: &LibrariesValue) -> BGUMCLResult<Option<PTaskParam>> {
  let Some(artifact) = lib.downloads.as_ref().and_then(|d| d.artifact.as_ref()) else {
    return Ok(None);
  };
  if artifact.url.is_empty() {
    return Ok(None);
  }
  // Retain the installer's actual repository, so mirror fallback still works.
  Ok(Some(PTaskParam::Download(DownloadParam {
    src: Url::parse(&artifact.url)?,
    dest: lib_dir.join(convert_library_name_to_path(&lib.name, None)?),
    filename: None,
    sha1: (!artifact.sha1.is_empty()).then(|| artifact.sha1.clone()),
  })))
}

pub(crate) fn verify_forge_local_libraries(
  lib_dir: &Path,
  info: &McClientInfo,
) -> BGUMCLResult<()> {
  use crate::instance::helpers::client_json::{FeaturesInfo, IsAllowed};
  use crate::utils::fs::{normalize_relative_path, validate_sha1};
  use sjmcl_types::error::BGUMCLError;

  for lib in info
    .patches
    .iter()
    .filter(|p| p.id == "forge")
    .flat_map(|p| &p.libraries)
  {
    let Some(artifact) = lib.downloads.as_ref().and_then(|d| d.artifact.as_ref()) else {
      continue;
    };
    if !artifact.url.is_empty()
      || !lib.is_allowed(&FeaturesInfo::default(), std::env::consts::ARCH)?
    {
      continue;
    }
    let relative = convert_library_name_to_path(&lib.name, None)?;
    let path = lib_dir.join(normalize_relative_path(Path::new(&relative))?);
    let metadata = fs::metadata(&path).map_err(|err| {
      BGUMCLError(format!(
        "Missing Forge runtime library {} at {}: {err}",
        lib.name,
        path.display()
      ))
    })?;
    if !metadata.is_file()
      || metadata.len() == 0
      || (artifact.size > 0 && metadata.len() != artifact.size as u64)
    {
      return Err(BGUMCLError(format!(
        "Invalid Forge runtime library {} at {}: expected {} bytes, found {}",
        lib.name,
        path.display(),
        artifact.size,
        metadata.len()
      )));
    }
    if !artifact.sha1.is_empty() {
      validate_sha1(path, artifact.sha1.to_ascii_lowercase())?;
    }
  }
  Ok(())
}

pub async fn download_forge_libraries(
  app: &AppHandle,
  instance: &mut Instance,
  client_info: &mut McClientInfo,
) -> BGUMCLResult<()> {
  let subdirs = get_instance_subdir_paths(
    app,
    instance,
    &[&InstanceSubdirType::Root, &InstanceSubdirType::Libraries],
  )
  .ok_or(InstanceError::InvalidSourcePath)?;
  let [root_dir, lib_dir] = subdirs.as_slice() else {
    return Err(InstanceError::InvalidSourcePath.into());
  };
  if let Some(archive) = client_info.downloads.get(LEGACY_ARCHIVE).cloned() {
    let category = ["universal", "client"]
      .into_iter()
      .find(|category| {
        forge_file_url(&instance.version, &instance.mod_loader, category, "zip")
          .is_ok_and(|url| url.as_str() == archive.url)
      })
      .ok_or(InstanceError::InstallProfileParseError)?;
    let tasks = prepare_legacy_forge(
      instance,
      root_dir,
      lib_dir,
      client_info,
      category,
      &archive.sha1,
    )?;
    if tasks.is_empty() {
      instance.mod_loader.status = ModLoaderStatus::Installed;
      return Ok(());
    }
    schedule_progressive_task_group(
      app.clone(),
      format!("forge-libraries?{}", instance.id),
      tasks,
      true,
    )
    .await?;
    return Ok(());
  }
  let mut task_params = vec![];

  let installer_coord = format!(
    "net.minecraftforge:forge:{}-installer",
    instance.mod_loader.version
  );
  let installer_rel = convert_library_name_to_path(&installer_coord, None)?;
  let installer_path = lib_dir.join(&installer_rel);
  let bin_patch = lib_dir.join(convert_library_name_to_path(
    &format!(
      "net.minecraftforge:forge:{}:clientdata@lzma",
      instance.mod_loader.version
    ),
    None,
  )?);
  if !installer_path.exists() {
    return Err(InstanceError::LoaderInstallerNotFound.into());
  }
  let file = File::open(&installer_path)?;
  let mut archive = ZipArchive::new(file)?;

  // Extract maven folder contents to lib_dir
  for i in 0..archive.len() {
    let mut file = archive.by_index(i)?;
    let path = file.mangled_name()?;
    let outpath = if path.starts_with("maven/") {
      // Remove "maven/" prefix and join with lib_dir
      let relative_path = path.strip_prefix("maven/").unwrap();
      lib_dir.join(relative_path)
    } else if path == *"data/client.lzma" {
      bin_patch.clone()
    } else {
      continue;
    };

    if file.is_file() {
      // Create parent directories if they don't exist
      if let Some(p) = outpath.parent()
        && !p.exists()
      {
        fs::create_dir_all(p)?;
      }

      // Extract file
      let mut outfile = File::create(&outpath)?;
      std::io::copy(&mut file, &mut outfile)?;
    }
  }

  let (install_profile, version) = {
    let mut s = String::new();
    if let Ok(mut install_profile) = archive.by_name("install_profile.json") {
      install_profile.read_to_string(&mut s)?;
    }

    let mut t = String::new();
    if let Ok(mut version_file) = archive.by_name("version.json") {
      version_file.read_to_string(&mut t)?;
    }

    (s, t)
  };

  if install_profile.is_empty() {
    return Err(InstanceError::InstallProfileParseError.into());
  }

  if !version.is_empty() {
    // It's modern version Forge installer

    let mut profile: InstallProfile = serde_json::from_str(&install_profile)
      .map_err(|_| InstanceError::InstallProfileParseError)?;

    let mut args_map = HashMap::<String, String>::new();
    args_map.insert(
      "{MINECRAFT_JAR}".into(),
      instance
        .version_path
        .join(format!("{}.jar", instance.name))
        .to_string_lossy()
        .to_string(),
    );
    args_map.insert("{BINPATCH}".into(), bin_patch.to_string_lossy().to_string());
    args_map.insert(
      "{INSTALLER}".into(),
      installer_path.to_string_lossy().to_string(),
    );
    args_map.insert("{SIDE}".into(), "client".to_string());
    args_map.insert("{ROOT}".into(), root_dir.to_string_lossy().to_string());
    for (key, value) in profile.data.iter() {
      if args_map.contains_key(&format!("{{{key}}}")) {
        continue;
      }
      let mut value_client = value.client.clone();
      if value_client.starts_with('[') && value_client.ends_with(']') {
        value_client = value_client
          .trim_start_matches('[')
          .trim_end_matches(']')
          .to_string();
        value_client = lib_dir
          .join(convert_library_name_to_path(&value_client, None)?)
          .to_string_lossy()
          .to_string();
      }
      args_map.insert(format!("{{{key}}}"), value_client);
    }

    for processor in profile.processors.iter_mut() {
      if processor.args.contains(&"DOWNLOAD_MOJMAPS".to_string()) {
        if let Some(mojmaps) = args_map.get("{MOJMAPS}")
          && let Some(client_mappings) = client_info.downloads.get("client_mappings")
        {
          task_params.push(PTaskParam::Download(DownloadParam {
            src: client_mappings.url.parse()?,
            dest: lib_dir.join(mojmaps),
            filename: None,
            sha1: Some(client_mappings.sha1.clone()),
          }));
        }
        processor.args.clear();
        continue;
      }

      processor.jar = lib_dir
        .join(convert_library_name_to_path(&processor.jar, None)?)
        .to_string_lossy()
        .to_string();

      for class in processor.classpath.iter_mut() {
        *class = lib_dir
          .join(convert_library_name_to_path(class, None)?)
          .to_string_lossy()
          .to_string();
      }

      for arg in processor.args.iter_mut() {
        if arg.starts_with('[') && arg.ends_with(']') {
          *arg = arg
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_string();
          *arg = lib_dir
            .join(convert_library_name_to_path(arg, None)?)
            .to_string_lossy()
            .to_string();
        }
        for (key, value) in &args_map {
          *arg = arg.replace(key, value);
        }
      }
    }

    profile.processors.retain(|processor| {
      if let Some(sides) = &processor.sides {
        sides.contains(&"client".to_string())
      } else {
        !processor.args.is_empty()
      }
    });

    fs::write(
      instance.version_path.join("install_profile.json"),
      &serde_json::to_vec_pretty(&profile)?,
    )?;

    let forge_info: McClientInfo = serde_json::from_str(&version)?;
    client_info.main_class = forge_info.main_class.clone();

    let mut loader_libraries = vec![];
    for lib in forge_info.libraries.iter() {
      let name = &lib.name;
      add_library_entry(&mut client_info.libraries, name, Some(lib.clone()))?;
      add_library_entry(&mut loader_libraries, name, Some(lib.clone()))?;

      if let Some(task) = forge_download_task(lib_dir, lib)? {
        task_params.push(task);
      }
    }

    let arguments = forge_info.arguments.clone();
    let minecraft_arguments = if arguments.is_some() {
      None
    } else {
      forge_info.minecraft_arguments.clone()
    };

    client_info.patches.push(McClientInfo {
      id: "forge".to_string(),
      version: Some(forge_info.id.clone()),
      priority: Some(30000),
      inherits_from: forge_info.inherits_from.clone(),
      main_class: forge_info.main_class.clone(),
      arguments,
      minecraft_arguments,
      libraries: loader_libraries,
      ..Default::default()
    });

    for lib in profile.libraries.iter() {
      if let Some(task) = forge_download_task(lib_dir, lib)? {
        task_params.push(task);
      }
    }
  } else {
    // It's legacy version Forge installer

    let profile: LegacyInstallProfile = serde_json::from_str(&install_profile)
      .map_err(|_| InstanceError::InstallProfileParseError)?;

    let main_class = profile.version_info.main_class;
    let libraries = profile.version_info.libraries;

    client_info.main_class = Some(main_class.clone());

    let mut new_patch = McClientInfo {
      id: "forge".to_string(),
      version: Some(instance.mod_loader.version.clone()),
      priority: Some(30000),
      main_class: Some(main_class.to_string()),
      inherits_from: Some(profile.version_info.inherits_from),
      arguments: None,
      minecraft_arguments: Some(profile.version_info.minecraft_arguments.clone()),
      release_time: profile.version_info.release_time,
      time: profile.version_info.time,
      type_: profile.version_info.type_,
      assets: profile.version_info.assets,

      ..Default::default()
    };

    client_info.minecraft_arguments = Some(profile.version_info.minecraft_arguments.clone());

    let mut file = archive.by_name(&profile.install.file_path)?;
    let dest_path = lib_dir.join(convert_library_name_to_path(&profile.install.path, None)?);
    if let Some(parent) = dest_path.parent()
      && !parent.exists()
    {
      fs::create_dir_all(parent)?;
    }
    let mut output = File::create(&dest_path)?;
    std::io::copy(&mut file, &mut output)?;

    for lib in libraries.iter() {
      let name = lib.name.clone();

      add_library_entry(&mut client_info.libraries, &name, None)?;
      add_library_entry(&mut new_patch.libraries, &name, None)?;

      if name == profile.install.path {
        continue;
      }

      let url = if lib.url.is_none() {
        // Use the official repository as the stable identity when the legacy
        // installer omits its base URL. The downloader will still prefer the
        // BMCLAPI mirror and can fall back to this address.
        get_download_api(SourceType::Official, ResourceType::Libraries)?
      } else {
        Url::parse(&lib.url.clone().unwrap())?
      };

      let rel = convert_library_name_to_path(&name, None)?;
      let src = url.join(&rel)?;
      task_params.push(PTaskParam::Download(DownloadParam {
        src,
        dest: lib_dir.join(&rel),
        filename: None,
        sha1: None,
      }));
    }
    client_info.patches.push(new_patch);
  }

  reset_fields_from_patches(client_info);

  let mut seen = std::collections::HashSet::new();
  task_params.retain(|param| match param {
    PTaskParam::Download(dp) => seen.insert(dp.dest.clone()),
  });

  schedule_progressive_task_group(
    app.clone(),
    format!("forge-libraries?{}", instance.id),
    task_params,
    true,
  )
  .await?;

  Ok(())
}

fn prepare_legacy_forge(
  instance: &Instance,
  root_dir: &Path,
  lib_dir: &Path,
  client_info: &mut McClientInfo,
  category: &str,
  sha1: &str,
) -> BGUMCLResult<Vec<PTaskParam>> {
  let name = legacy_forge_coordinate(&instance.version, &instance.mod_loader, category);
  let path = convert_library_name_to_path(&name, None)?;
  let archive_path = lib_dir.join(&path);
  if !archive_path.is_file() {
    return Err(InstanceError::LoaderInstallerNotFound.into());
  }
  crate::utils::fs::validate_sha1(archive_path.clone(), sha1.to_string())?;
  let mut archive = ZipArchive::new(File::open(&archive_path)?)?;
  let url = forge_file_url(&instance.version, &instance.mod_loader, category, "zip")?;

  let mut patch = McClientInfo {
    id: "forge".to_string(),
    version: Some(instance.mod_loader.version.clone()),
    priority: Some(30000),
    inherits_from: Some(instance.version.clone()),
    libraries: vec![LibrariesValue {
      name,
      downloads: Some(LibrariesDownloads {
        artifact: Some(DownloadsArtifact {
          path,
          url: url.to_string(),
          sha1: sha1.to_string(),
          size: fs::metadata(&archive_path)?.len() as i64,
        }),
        ..Default::default()
      }),
      ..Default::default()
    }],
    ..Default::default()
  };
  let tasks = if archive
    .index_for_name("cpw/mods/fml/common/launcher/FMLTweaker.class")
    .is_some()
  {
    // Early 1.6.1 archives use LaunchWrapper and bundle their deobfuscation data.
    let arguments = client_info
      .minecraft_arguments
      .as_deref()
      .ok_or(InstanceError::InstallProfileParseError)?;
    patch.main_class = Some("net.minecraft.launchwrapper.Launch".into());
    patch.minecraft_arguments = Some(format!(
      "{arguments} --tweakClass cpw.mods.fml.common.launcher.FMLTweaker"
    ));
    let mut tasks = Vec::new();
    // Archives without an installer profile need these dependencies added explicitly.
    for &(name, resource_type, size, sha1) in EARLY_FORGE_LAUNCHWRAPPER_LIBRARIES {
      let path = convert_library_name_to_path(name, None)?;
      let url = get_download_api(SourceType::Official, resource_type)?.join(&path)?;
      patch.libraries.push(LibrariesValue {
        name: name.to_string(),
        downloads: Some(LibrariesDownloads {
          artifact: Some(DownloadsArtifact {
            path: path.clone(),
            url: url.to_string(),
            sha1: sha1.to_string(),
            size,
          }),
          ..Default::default()
        }),
        ..Default::default()
      });
      tasks.push(PTaskParam::Download(DownloadParam {
        src: url,
        dest: lib_dir.join(path),
        filename: None,
        sha1: Some(sha1.to_string()),
      }));
    }
    tasks
  } else {
    // Pre-LaunchWrapper Forge overrides vanilla classes directly through the classpath.
    get_legacy_fml_library_tasks(&mut archive, root_dir)?
  };
  client_info.patches.retain(|old| old.id != "forge");
  client_info.patches.push(patch);
  reset_fields_from_patches(client_info);

  Ok(tasks)
}

fn get_legacy_fml_library_tasks(
  archive: &mut ZipArchive<File>,
  root_dir: &Path,
) -> BGUMCLResult<Vec<PTaskParam>> {
  let mut bytes = Vec::new();
  match archive.by_name("cpw/mods/fml/relauncher/CoreFMLLibraries.class") {
    Ok(mut file) => {
      file.read_to_end(&mut bytes)?;
    }
    Err(zip::result::ZipError::FileNotFound) => return Ok(Vec::new()),
    Err(error) => return Err(error.into()),
  }
  let class = cafebabe::parse_class(&bytes).map_err(|_| InstanceError::InstallProfileParseError)?;
  let strings = class
    .constantpool_iter()
    .filter_map(|item| match item {
      ConstantPoolItem::LiteralConstant(LiteralConstant::String(value)) => Some(value.into_owned()),
      _ => None,
    })
    .collect::<Vec<_>>();

  // CoreFMLLibraries declares parallel filename/hash arrays in constant-pool order.
  let names = strings
    .iter()
    .filter(|value| value.ends_with(".jar") || value.ends_with(".zip"))
    .cloned()
    .collect::<Vec<_>>();
  let hashes = strings
    .iter()
    .filter(|value| value.len() == 40 && value.bytes().all(|byte| byte.is_ascii_hexdigit()))
    .cloned()
    .collect::<Vec<_>>();
  if names.len() != hashes.len() {
    return Err(InstanceError::InstallProfileParseError.into());
  }
  let mut libraries = names.into_iter().zip(hashes).collect::<Vec<_>>();
  let properties = java_properties::read(archive.by_name("fmlversion.properties")?)?;
  if let Some(hash) = properties.get("fmlbuild.deobfuscation.hash") {
    let version = properties
      .get("fmlbuild.mcversion")
      .ok_or(InstanceError::InstallProfileParseError)?;
    libraries.push((format!("deobfuscation_data_{version}.zip"), hash.clone()));
  }

  let base_url = get_download_api(SourceType::Official, ResourceType::ForgeFmlLibraries)?;
  libraries
    .into_iter()
    .map(|(name, hash)| {
      if !name
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
        || hash.len() != 40
        || !hash.bytes().all(|byte| byte.is_ascii_hexdigit())
      {
        return Err(InstanceError::InstallProfileParseError.into());
      }
      Ok(PTaskParam::Download(DownloadParam {
        src: base_url.join(&name)?,
        dest: root_dir.join("lib").join(name),
        filename: None,
        sha1: Some(hash),
      }))
    })
    .collect()
}

#[derive(Serialize, Deserialize, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct InstallProfileData {
  pub client: String,
  pub server: String,
}

#[derive(Serialize, Deserialize, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct ProcessorsValue {
  pub sides: Option<Vec<String>>,
  pub jar: String,
  pub classpath: Vec<String>,
  pub args: Vec<String>,
  pub outputs: Option<HashMap<String, String>>,
}

#[derive(Serialize, Deserialize, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct InstallProfile {
  pub spec: u64,
  pub profile: String,
  pub version: String,
  pub path: Option<String>,
  pub minecraft: String,
  pub data: HashMap<String, InstallProfileData>,
  pub processors: Vec<ProcessorsValue>,
  pub libraries: Vec<LibrariesValue>,
  pub json: String,
}

structstruck::strike! {
#[strikethrough[derive(Debug, Serialize, Deserialize, Default)]]
#[strikethrough[serde(rename_all = "camelCase", default)]]
pub struct LegacyInstallProfile {
  pub install: struct {
    pub path: String,
    pub version: String,
    pub file_path: String,
  },
  pub version_info: struct {
    pub id: String,
    pub time: String,
    pub release_time: String,
    #[serde(rename = "type")]
    pub type_: String,
    pub minecraft_arguments: String,
    pub main_class: String,
    pub minimum_launcher_version: i32,
    pub assets: String,
    pub inherits_from: String,
    pub jar: String,
    pub libraries: Vec<LegacyLibrariesValue>
  }
}
}

#[derive(Debug, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct LegacyLibrariesValue {
  pub name: String,
  pub url: Option<String>,
}

#[cfg(test)]
mod modern_tests {
  use super::*;

  // Real Forge 1.21.1-52.1.22 version.json: install_profile's PATCHED client
  // coordinate is written by the binarypatcher processor, not hosted on Maven.
  fn patched_client() -> LibrariesValue {
    serde_json::from_str(
      r#"{
      "name":"net.minecraftforge:forge:1.21.1-52.1.22:client",
      "downloads":{"artifact":{
        "path":"net/minecraftforge/forge/1.21.1-52.1.22/forge-1.21.1-52.1.22-client.jar",
        "url":"","sha1":"1a83ce5acc826f5d71c7f7ce29a3908df7251049","size":28056424
      }}
    }"#,
    )
    .unwrap()
  }

  #[test]
  fn generated_client_is_not_downloaded_but_remains_on_classpath() {
    let lib = patched_client();
    let root = Path::new("libraries");
    assert!(forge_download_task(root, &lib).unwrap().is_none());
    let mut patch = McClientInfo {
      id: "forge".into(),
      priority: Some(30000),
      ..Default::default()
    };
    add_library_entry(&mut patch.libraries, &lib.name, Some(lib.clone())).unwrap();
    let mut info = McClientInfo {
      patches: vec![McClientInfo::default(), patch],
      ..Default::default()
    };
    reset_fields_from_patches(&mut info);
    assert!(info.libraries.iter().any(|entry| entry.name == lib.name
      && entry.downloads.as_ref().unwrap().artifact == lib.downloads.as_ref().unwrap().artifact));
    let mut remote = lib;
    let artifact = remote
      .downloads
      .as_mut()
      .unwrap()
      .artifact
      .as_mut()
      .unwrap();
    let hash = artifact.sha1.clone();
    artifact.url = "https://maven.minecraftforge.net/example.jar".into();
    let Some(PTaskParam::Download(task)) = forge_download_task(root, &remote).unwrap() else {
      panic!("remote dependency was lost")
    };
    assert_eq!(
      task.src.as_str(),
      "https://maven.minecraftforge.net/example.jar"
    );
    assert_eq!(task.sha1.as_deref(), Some(hash.as_str()));
    remote
      .downloads
      .as_mut()
      .unwrap()
      .artifact
      .as_mut()
      .unwrap()
      .url = "relative/path.jar".into();
    assert!(forge_download_task(root, &remote).is_err());
  }

  #[test]
  fn generated_client_must_exist_and_match_size_and_hash() {
    let root = std::env::temp_dir().join(format!("bgumcl-modern-forge-{}", uuid::Uuid::new_v4()));
    let mut lib = patched_client();
    let dest = root.join(convert_library_name_to_path(&lib.name, None).unwrap());
    let artifact = lib.downloads.as_mut().unwrap().artifact.as_mut().unwrap();
    artifact.size = 3;
    artifact.sha1 = "a9993e364706816aba3e25717850c26c9cd0d89d".into(); // SHA1("abc")
    let info = McClientInfo {
      patches: vec![McClientInfo {
        id: "forge".into(),
        libraries: vec![lib],
        ..Default::default()
      }],
      ..Default::default()
    };
    fs::create_dir_all(dest.parent().unwrap()).unwrap();
    assert!(verify_forge_local_libraries(&root, &info).is_err());
    fs::write(&dest, b"a").unwrap();
    assert!(verify_forge_local_libraries(&root, &info).is_err());
    fs::write(&dest, b"abd").unwrap();
    assert!(verify_forge_local_libraries(&root, &info).is_err());
    fs::write(&dest, b"abc").unwrap();
    assert!(verify_forge_local_libraries(&root, &info).is_ok());
    fs::remove_dir_all(root).unwrap();
  }
}

#[cfg(test)]
mod legacy_tests {
  use super::*;

  #[test]
  fn legacy_coordinates_include_game_and_classifier() {
    let loader = ModLoader {
      version: "6.6.0.491".into(),
      ..Default::default()
    };
    let coord = legacy_forge_coordinate("1.4.7", &loader, "universal");
    let path = convert_library_name_to_path(&coord, None).unwrap();
    assert_eq!(
      path,
      "net/minecraftforge/forge/1.4.7-6.6.0.491/forge-1.4.7-6.6.0.491-universal.zip"
    );
    assert_eq!(
      forge_file_url("1.4.7", &loader, "universal", "zip")
        .unwrap()
        .path(),
      format!("/{path}")
    );
  }

  #[test]
  fn archives_without_an_installer_use_their_own_launch_mode() {
    use sha1::{Digest, Sha1};
    for tweaker in [false, true] {
      let root = std::env::temp_dir().join(format!("bgumcl-legacy-forge-{}", uuid::Uuid::new_v4()));
      let mut instance = Instance::default();
      instance.version = "1.6.1".into();
      instance.mod_loader.version = "8.9.0.750".into();
      let coord = legacy_forge_coordinate(&instance.version, &instance.mod_loader, "universal");
      let dest = root.join(convert_library_name_to_path(&coord, None).unwrap());
      fs::create_dir_all(dest.parent().unwrap()).unwrap();
      let mut zip = zip::ZipWriter::new(File::create(&dest).unwrap());
      let entry = if tweaker {
        "cpw/mods/fml/common/launcher/FMLTweaker.class"
      } else {
        "forge.class"
      };
      zip
        .start_file(entry, zip::write::SimpleFileOptions::default())
        .unwrap();
      drop(zip.finish().unwrap());
      let hash = hex::encode(Sha1::digest(fs::read(&dest).unwrap()));
      let mut client = McClientInfo {
        minecraft_arguments: Some("--username user".into()),
        ..Default::default()
      };
      client.patches.push(client.clone());
      assert!(
        prepare_legacy_forge(&instance, &root, &root, &mut client, "universal", "wrong").is_err()
      );
      let tasks =
        prepare_legacy_forge(&instance, &root, &root, &mut client, "universal", &hash).unwrap();
      fs::remove_dir_all(&root).unwrap();
      assert_eq!(client.libraries[0].name, coord);
      assert_eq!(tasks.len(), if tweaker { 5 } else { 0 });
      assert_eq!(
        client.minecraft_arguments.unwrap().contains("FMLTweaker"),
        tweaker
      );
    }
  }
}
