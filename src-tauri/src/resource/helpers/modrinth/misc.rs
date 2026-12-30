use serde::Deserialize;
use sjmcl_types::error::{BGUMCLError, BGUMCLResult};
use tauri::{AppHandle, Manager};
use tauri_plugin_http::reqwest;

use crate::resource::helpers::misc::version_pack_sort;
use crate::resource::models::{
  OtherResourceApiEndpoint, OtherResourceDependency, OtherResourceFileInfo, OtherResourceInfo,
  OtherResourceRequestType, OtherResourceSearchRes, OtherResourceSource, OtherResourceVersionPack,
  ResourceError,
};
use crate::utils::web::mcim_mirror_url;

pub async fn make_modrinth_request<T, P>(
  client: &reqwest::Client,
  url: &str,
  request_type: OtherResourceRequestType<'_, P>,
) -> BGUMCLResult<T>
where
  T: serde::de::DeserializeOwned,
  P: serde::Serialize,
{
  let mut candidates = vec![url.to_string()];
  if let Some(mirror) = mcim_mirror_url(url) {
    candidates.push(mirror);
  }
  candidates.dedup();

  let mut last_error = ResourceError::NetworkError;
  for candidate in candidates {
    for attempt in 0..2 {
      let request_builder = match request_type {
        OtherResourceRequestType::GetWithParams(params) => client.get(&candidate).query(params),
        OtherResourceRequestType::Get => client.get(&candidate),
        OtherResourceRequestType::Post(payload) => client.post(&candidate).json(payload),
      };
      let response = match request_builder.send().await {
        Ok(response) => response,
        Err(error) => {
          log::warn!(
            "Modrinth request failed (source={}, attempt={}): {}",
            if candidate == url { "official" } else { "mcim" },
            attempt + 1,
            error
          );
          last_error = ResourceError::NetworkError;
          continue;
        }
      };
      if !response.status().is_success() {
        let status = response.status();
        log::warn!(
          "Modrinth request returned HTTP {} (source={}, attempt={})",
          status,
          if candidate == url { "official" } else { "mcim" },
          attempt + 1
        );
        last_error = ResourceError::NetworkError;
        if status.is_client_error() && !matches!(status.as_u16(), 408 | 425 | 429) {
          break;
        }
        continue;
      }
      let body = match response.bytes().await {
        Ok(body) => body,
        Err(error) => {
          log::warn!(
            "Modrinth response body read failed (source={}, attempt={}): {}",
            if candidate == url { "official" } else { "mcim" },
            attempt + 1,
            error
          );
          last_error = ResourceError::ParseError;
          continue;
        }
      };
      match serde_json::from_slice::<T>(&body) {
        Ok(value) => return Ok(value),
        Err(error) => {
          log::warn!(
            "Modrinth response JSON decode failed (source={}, attempt={}, bytes={}): {}",
            if candidate == url { "official" } else { "mcim" },
            attempt + 1,
            body.len(),
            error
          );
          last_error = ResourceError::ParseError;
        }
      }
    }
  }
  Err(last_error.into())
}

pub fn get_modrinth_api(
  endpoint: OtherResourceApiEndpoint,
  param: Option<&str>,
) -> BGUMCLResult<String> {
  let base_url = "https://api.modrinth.com/v2";

  let url_str = match endpoint {
    OtherResourceApiEndpoint::Search => format!("{}/search", base_url),
    OtherResourceApiEndpoint::VersionPack => {
      let project_id = param.ok_or(ResourceError::ParseError)?;
      format!("{}/project/{}/version", base_url, project_id)
    }
    OtherResourceApiEndpoint::VersionById => {
      let id = param
        .filter(|id| {
          !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric())
        })
        .ok_or(ResourceError::ParseError)?;
      format!("{}/version/{}", base_url, id)
    }
    OtherResourceApiEndpoint::FromLocal => {
      let hash = param.ok_or(ResourceError::ParseError)?;
      format!("{}/version_file/{}", base_url, hash)
    }
    OtherResourceApiEndpoint::ById => {
      let project_id = param.ok_or(ResourceError::ParseError)?;
      format!("{}/project/{}", base_url, project_id)
    }
    OtherResourceApiEndpoint::TranslateDesc => {
      let project_id = param.ok_or(ResourceError::ParseError)?;
      format!(
        "https://mod.mcimirror.top/translate/modrinth/{}",
        project_id
      )
    }
  };

  Ok(url_str)
}

// A unified struct for both search projects and get project by id responses
#[derive(Deserialize, Debug)]
pub struct ModrinthProject {
  #[serde(alias = "id")]
  pub project_id: String,
  pub project_type: String,
  pub slug: String,
  pub title: String,
  pub description: String,
  pub categories: Vec<String>,
  pub downloads: u64,
  pub icon_url: Option<String>,
  #[serde(alias = "updated")]
  pub date_modified: String,
  pub author: Option<String>,
}

#[derive(Deserialize, Debug)]
pub struct ModrinthSearchRes {
  pub hits: Vec<ModrinthProject>,
  pub total_hits: u64,
  pub offset: u32,
  pub limit: u32,
}

structstruck::strike! {
#[strikethrough[derive(Deserialize, Debug)]]
  pub struct ModrinthFileInfo {
    pub url: String,
    pub filename: String,
    #[serde(default)]
    pub primary: bool,
    pub hashes: pub struct {
      pub sha1: String,
    },
  }
}

structstruck::strike! {
#[strikethrough[derive(Deserialize, Debug)]]
  pub struct ModrinthVersionPack {
    #[serde(default)]
    pub id: Option<String>,
    pub project_id: String,
    pub dependencies: Vec<pub struct {
      pub project_id: Option<String>,
      pub version_id: Option<String>,
      pub file_name: Option<String>,
      pub dependency_type: String,
    }>,
    pub game_versions: Vec<String>,
    pub loaders: Vec<String>,
    pub name: String,
    pub date_published: String,
    pub downloads: u64,
    pub version_type: String,
    pub files: Vec<ModrinthFileInfo>,
  }
}

#[derive(Deserialize, Debug)]
pub struct ModrinthTranslationRes {
  pub translated: String,
}

fn normalize_modrinth_loader(loader: &str) -> Option<String> {
  if loader.is_empty() || loader == "minecraft" {
    None
  } else {
    match loader.to_lowercase().as_str() {
      "forge" => Some("Forge".to_string()),
      "fabric" => Some("Fabric".to_string()),
      "quilt" => Some("Quilt".to_string()),
      "neoforge" => Some("NeoForge".to_string()),
      "vanilla" => Some("Vanilla".to_string()),
      "iris" => Some("Iris".to_string()),
      "canvas" => Some("Canvas".to_string()),
      "optifine" => Some("OptiFine".to_string()),
      _ => Some(loader.to_string()),
    }
  }
}

pub fn map_modrinth_file_to_version_pack(
  res: Vec<ModrinthVersionPack>,
  resource_type: &str,
) -> Vec<OtherResourceVersionPack> {
  map_modrinth_version_packs(res, resource_type, false)
}

// Do not drop an exact version in case it uses a new/unsupported loader:
// the caller still needs its project ID to explain the incompatibility.
pub fn map_pinned_modrinth_version(
  version: ModrinthVersionPack,
  resource_type: &str,
) -> Vec<OtherResourceVersionPack> {
  map_modrinth_version_packs(vec![version], resource_type, true)
}

fn map_modrinth_version_packs(
  res: Vec<ModrinthVersionPack>,
  resource_type: &str,
  include_all_loaders: bool,
) -> Vec<OtherResourceVersionPack> {
  let mut version_packs = std::collections::HashMap::new();
  let is_modpack = resource_type == "modpack";

  for version in res {
    let game_versions = if version.game_versions.is_empty() {
      vec!["".to_string()]
    } else {
      version.game_versions.clone()
    };

    const ALLOWED_LOADERS: &[&str] = &[
      "forge",
      "fabric",
      "quilt",
      "neoforge",
      "vanilla",
      "iris",
      "canvas",
      "optifine",
      "minecraft",
    ];

    let loaders = if version.loaders.is_empty() {
      vec!["".to_string()]
    } else {
      version
        .loaders
        .iter()
        .filter(|loader| include_all_loaders || ALLOWED_LOADERS.contains(&loader.as_str()))
        .cloned()
        .collect::<Vec<_>>()
    };

    for game_version in &game_versions {
      if is_modpack {
        let file = version
          .files
          .iter()
          .find(|file| file.primary)
          .or_else(|| version.files.first());

        if let Some(file) = file {
          version_packs
            .entry(game_version.clone())
            .or_insert_with(|| OtherResourceVersionPack {
              name: game_version.clone(),
              items: Vec::new(),
            })
            .items
            .push((&version, file, None).into());
        }
      } else {
        for loader in &loaders {
          let file_infos = version
            .files
            .iter()
            .map(|file| (&version, file, normalize_modrinth_loader(loader)).into())
            .collect::<Vec<_>>();

          version_packs
            .entry(game_version.clone())
            .or_insert_with(|| OtherResourceVersionPack {
              name: game_version.clone(),
              items: Vec::new(),
            })
            .items
            .extend(file_infos);
        }
      }
    }
  }

  let mut list: Vec<OtherResourceVersionPack> = version_packs.into_values().collect();
  list.sort_by(version_pack_sort);

  list
}

impl From<ModrinthProject> for OtherResourceInfo {
  fn from(project: ModrinthProject) -> Self {
    Self {
      id: project.project_id,
      mcmod_id: 0,
      _type: project.project_type,
      name: project.title,
      slug: project.slug.to_string(),
      description: project.description,
      icon_src: project.icon_url.unwrap_or_default(),
      website_url: format!("https://modrinth.com/mod/{}", project.slug),
      tags: project.categories,
      last_updated: project.date_modified,
      downloads: project.downloads,
      source: OtherResourceSource::Modrinth,
      translated_name: None,
      translated_description: None,
      author: project.author,
    }
  }
}

impl From<(&ModrinthVersionPack, &ModrinthFileInfo, Option<String>)> for OtherResourceFileInfo {
  fn from(
    (version, file, loader): (&ModrinthVersionPack, &ModrinthFileInfo, Option<String>),
  ) -> Self {
    Self {
      resource_id: version.project_id.clone(),
      name: version.name.clone(),
      release_type: version.version_type.clone(),
      downloads: version.downloads,
      file_date: version.date_published.clone(),
      download_url: file.url.clone(),
      sha1: file.hashes.sha1.clone(),
      file_name: file.filename.clone(),
      dependencies: version
        .dependencies
        .iter()
        .map(|d| OtherResourceDependency {
          resource_id: d.project_id.clone().unwrap_or_default(),
          relation: d.dependency_type.clone(),
          version_id: d.version_id.clone(),
          file_name: d.file_name.clone(),
        })
        .collect(),
      loader,
      version_id: version.id.clone(),
      primary: Some(file.primary),
      loaders: Some(
        version
          .loaders
          .iter()
          .map(|loader| normalize_modrinth_loader(loader).unwrap_or_else(|| loader.clone()))
          .collect(),
      ),
    }
  }
}

impl From<ModrinthSearchRes> for OtherResourceSearchRes {
  fn from(res: ModrinthSearchRes) -> Self {
    let list = res.hits.into_iter().map(OtherResourceInfo::from).collect();

    Self {
      list,
      total: res.total_hits,
      page: res.offset / res.limit,
      page_size: res.limit,
    }
  }
}

pub async fn translate_description_modrinth(
  app: &AppHandle,
  resource_id: &str,
) -> BGUMCLResult<Option<String>> {
  let result = async {
    let url = get_modrinth_api(OtherResourceApiEndpoint::TranslateDesc, Some(resource_id))?;
    let client = app.state::<reqwest::Client>();

    let translation_res = client
      .get(&url)
      .send()
      .await?
      .json::<ModrinthTranslationRes>()
      .await?;

    Ok::<_, BGUMCLError>(translation_res.translated)
  }
  .await;

  // Only return Ok(None) when translation fails, to avoid blocking major functionality
  Ok(result.ok())
}

#[cfg(test)]
mod dependency_metadata_tests {
  use super::*;

  // Modrinth API Iris 1.7.6 (version s5eFLITc): a pinned Sodium dependency.
  const IRIS: &str = r#"{
    "id": "s5eFLITc",
    "project_id": "YL57xq9U",
    "name": "Iris 1.7.6 for Minecraft 1.20.1",
    "game_versions": ["1.20.1"],
    "loaders": ["fabric", "quilt"],
    "date_published": "2025-03-03T00:22:55.778804Z",
    "downloads": 12236578,
    "version_type": "release",
    "files": [{
      "hashes": {"sha1": "880c0b9ce38bb4997645793407c1801df83f4233"},
      "url": "https://cdn.modrinth.com/data/YL57xq9U/versions/s5eFLITc/iris-1.7.6%2Bmc1.20.1.jar",
      "filename": "iris-1.7.6+mc1.20.1.jar",
      "primary": true
    }],
    "dependencies": [{
      "version_id": "ryOMVRuG",
      "project_id": "AANobbMI",
      "file_name": null,
      "dependency_type": "required"
    }]
  }"#;

  #[test]
  fn modrinth_pinned_dependency_and_multiloader_project_to_renderer() {
    let payload: ModrinthVersionPack = serde_json::from_str(IRIS).unwrap();
    let packs = map_modrinth_file_to_version_pack(vec![payload], "mod");
    assert_eq!(packs.len(), 1);
    assert_eq!(packs[0].name, "1.20.1");
    assert_eq!(packs[0].items.len(), 2); // Existing one-row-per-loader behavior
    for item in &packs[0].items {
      let json = serde_json::to_value(item).unwrap();
      assert_eq!(json["versionId"], "s5eFLITc");
      assert_eq!(json["primary"], true);
      assert_eq!(json["loaders"], serde_json::json!(["Fabric", "Quilt"]));
      assert_eq!(json["dependencies"][0]["resourceId"], "AANobbMI");
      assert_eq!(json["dependencies"][0]["versionId"], "ryOMVRuG");
      assert_eq!(json["dependencies"][0]["relation"], "required");
    }
  }

  #[test]
  fn pinned_version_with_unsupported_loader_still_reports_project() {
    let mut value: serde_json::Value = serde_json::from_str(IRIS).unwrap();
    value["loaders"] = serde_json::json!(["unrecognized-loader"]);
    let regular: ModrinthVersionPack = serde_json::from_value(value.clone()).unwrap();
    assert!(map_modrinth_file_to_version_pack(vec![regular], "mod").is_empty());
    let pinned: ModrinthVersionPack = serde_json::from_value(value).unwrap();
    let packs = map_pinned_modrinth_version(pinned, "mod");
    let file = &packs[0].items[0];
    assert_eq!(file.resource_id, "YL57xq9U");
    assert_eq!(file.version_id.as_deref(), Some("s5eFLITc"));
    assert_eq!(file.loader.as_deref(), Some("unrecognized-loader"));
  }

  #[test]
  fn modrinth_retains_version_only_external_file_and_non_required_relations() {
    let mut value: serde_json::Value = serde_json::from_str(IRIS).unwrap();
    value["dependencies"] = serde_json::json!([
      {"project_id":null, "version_id":"ryOMVRuG", "dependency_type":"required"},
      {"file_name":"external.jar", "dependency_type":"required"},
      {"project_id":"example", "dependency_type":"optional"},
      {"project_id":"example", "dependency_type":"incompatible"},
      {"project_id":"example", "dependency_type":"embedded"}
    ]);
    let mut attachment = value["files"][0].clone();
    attachment["primary"] = false.into();
    attachment["filename"] = "additional.jar".into();
    value["files"].as_array_mut().unwrap().push(attachment);
    let payload: ModrinthVersionPack = serde_json::from_value(value).unwrap();
    let packs = map_modrinth_file_to_version_pack(vec![payload], "mod");
    let items = &packs[0].items;
    assert_eq!(items.len(), 4);
    assert_eq!(items.iter().filter(|f| f.primary == Some(true)).count(), 2);
    let deps = &items[0].dependencies;
    assert_eq!(deps[0].resource_id, "");
    assert_eq!(deps[0].version_id.as_deref(), Some("ryOMVRuG"));
    assert_eq!(deps[1].file_name.as_deref(), Some("external.jar"));
    assert_eq!(deps[2].relation, "optional");
    assert_eq!(deps[3].relation, "incompatible");
    assert_eq!(deps[4].relation, "embedded");
    assert_eq!(
      get_modrinth_api(OtherResourceApiEndpoint::VersionById, Some("ryOMVRuG")).unwrap(),
      "https://api.modrinth.com/v2/version/ryOMVRuG"
    );
    assert!(get_modrinth_api(OtherResourceApiEndpoint::VersionById, Some("../project")).is_err());
  }
}
