use std::future::Future;

use serde::{Deserialize, Serialize};
use sjmcl_types::error::{BGUMCLError, BGUMCLResult};
use tauri_plugin_http::reqwest::{self, Url};

use crate::resource::models::{ResourceError, SourceType};

#[derive(Serialize, Deserialize, Default)]
struct MetaGameVersionItem {
  pub version: String,
}

/// Fetch the game versions listed by a Fabric or Quilt meta API (`versions/game`).
pub async fn fetch_meta_game_versions(
  client: &reqwest::Client,
  url: Url,
) -> BGUMCLResult<Vec<String>> {
  let response = client
    .get(url)
    .send()
    .await
    .map_err(|_| ResourceError::NetworkError)?;
  if !response.status().is_success() {
    return Err(ResourceError::NetworkError.into());
  }

  let items = response
    .json::<Vec<MetaGameVersionItem>>()
    .await
    .map_err(|_| ResourceError::ParseError)?;
  Ok(items.into_iter().map(|item| item.version).collect())
}

/// Fetch loader versions for a game version from the sources in priority order.
/// Designed for Fabric and Quilt, whose meta APIs respond with an error instead of an empty list
/// for unsupported game versions.
///
/// - Returns the loader versions of the first source that succeeds.
/// - If a source fails, checks its game version list to see if the game version is supported.
/// - Returns an empty list if all sources fail and a fetched game version list lacks the version.
/// - Otherwise returns the last error.
pub async fn fetch_loader_versions_with_fallback<T, L, LF, G, GF>(
  priority_list: &[SourceType],
  game_version: &str,
  fetch_loader_versions: L,
  fetch_game_versions: G,
) -> BGUMCLResult<Vec<T>>
where
  L: Fn(SourceType) -> LF,
  LF: Future<Output = BGUMCLResult<Vec<T>>>,
  G: Fn(SourceType) -> GF,
  GF: Future<Output = BGUMCLResult<Vec<String>>>,
{
  let mut version_unsupported = false;
  let mut last_error: Option<BGUMCLError> = None;

  for source_type in priority_list.iter().copied() {
    match fetch_loader_versions(source_type).await {
      Ok(loader_versions) => return Ok(loader_versions),
      Err(e) => {
        if !version_unsupported && let Ok(game_versions) = fetch_game_versions(source_type).await {
          version_unsupported = !game_versions.iter().any(|version| version == game_version);
        }
        last_error = Some(e);
      }
    }
  }

  if version_unsupported {
    return Ok(Vec::new());
  }

  Err(last_error.unwrap_or_else(|| ResourceError::NetworkError.into()))
}

#[cfg(test)]
mod tests {
  use super::*;

  #[tokio::test]
  async fn unsupported_and_network_failure_are_distinct() {
    let sources = [SourceType::Official, SourceType::BMCLAPIMirror];
    let fail = |_| async { Err::<Vec<String>, _>(ResourceError::NetworkError.into()) };
    let versions = |_| async { Ok(vec!["1.21".into()]) };
    assert!(
      fetch_loader_versions_with_fallback(&sources, "1.5.2", fail, versions)
        .await
        .unwrap()
        .is_empty()
    );
    assert!(
      fetch_loader_versions_with_fallback(&sources, "1.21", fail, versions)
        .await
        .is_err()
    );
    let retry = |src| async move {
      if src == SourceType::Official {
        Err(ResourceError::NetworkError.into())
      } else {
        Ok(vec![1])
      }
    };
    assert_eq!(
      fetch_loader_versions_with_fallback(&sources, "1.5.2", retry, versions)
        .await
        .unwrap(),
      vec![1]
    );
  }
}
