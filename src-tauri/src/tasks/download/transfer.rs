use super::{build_stream_client, is_curseforge_or_modrinth_url};
use crate::launcher_config::models::ProxyConfig;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use tauri::Url;
use tauri_plugin_http::reqwest;

// Small files can share a pool. Each segmented file gets its own pool so a
// congested HTTP/2 connection cannot serialize the entire group of large MODs.
pub(super) struct DownloadClients {
  plain: reqwest::Client,
  proxy: ProxyConfig,
  proxied: OnceLock<reqwest::Client>,
}

impl DownloadClients {
  // A pack can contain hundreds of small files from the same CDN. Distribute
  // them over a few reusable pools so a single lossy HTTP/2 socket cannot
  // stall the entire queue. The existing group and global permits still apply.
  pub fn for_modrinth(proxy: ProxyConfig) -> Self {
    static POOLS: [OnceLock<reqwest::Client>; 4] = [const { OnceLock::new() }; 4];
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let index = NEXT.fetch_add(1, Ordering::Relaxed) % POOLS.len();
    Self {
      plain: POOLS[index]
        .get_or_init(|| build_stream_client(None))
        .clone(),
      proxy,
      proxied: OnceLock::new(),
    }
  }

  pub fn shared(proxy: ProxyConfig) -> Self {
    static SHARED: OnceLock<reqwest::Client> = OnceLock::new();
    Self {
      plain: SHARED.get_or_init(|| build_stream_client(None)).clone(),
      proxy,
      proxied: OnceLock::new(),
    }
  }

  pub fn isolated(&self) -> Self {
    Self {
      plain: build_stream_client(None),
      proxy: self.proxy.clone(),
      proxied: OnceLock::new(),
    }
  }

  pub fn for_candidate(&self, candidate: &str) -> reqwest::Client {
    if self.proxy.enabled
      && Url::parse(candidate)
        .ok()
        .as_ref()
        .is_some_and(is_curseforge_or_modrinth_url)
    {
      self
        .proxied
        .get_or_init(|| build_stream_client(Some(&self.proxy)))
        .clone()
    } else {
      self.plain.clone()
    }
  }
}

const WINDOW: Duration = Duration::from_secs(6);

pub(super) struct SpeedWatch {
  since: Instant,
  bytes: i64,
  remaining: i64,
  threshold: i64,
  slow: bool,
}

impl SpeedWatch {
  pub fn new(remaining: i64, segmented: bool) -> Self {
    Self {
      since: Instant::now(),
      bytes: 0,
      remaining,
      threshold: if segmented { 128 * 1024 } else { 384 * 1024 },
      slow: false,
    }
  }

  pub fn reset(&mut self) {
    self.since = Instant::now();
    self.bytes = 0;
    self.slow = false;
  }

  pub fn should_reconnect(&mut self, bytes: i64, now: Instant) -> bool {
    self.remaining -= bytes;
    self.bytes += bytes;
    let elapsed = now.duration_since(self.since);
    if elapsed < WINDOW || self.remaining < 1024 * 1024 {
      return false;
    }
    let slow = (self.bytes as f64) < self.threshold as f64 * elapsed.as_secs_f64();
    let reconnect = self.slow && slow;
    self.slow = slow;
    self.since = now;
    self.bytes = 0;
    reconnect
  }
}
