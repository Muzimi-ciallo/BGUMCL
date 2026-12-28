use super::*;
use crate::launcher_config::models::ProxyConfig;
use sha1::{Digest, Sha1};
use tokio::net::TcpListener;

struct Quiet;
impl Sink for Quiet {
  fn report_progress(
    &self,
    _: u32,
    _: Option<&str>,
    _: i64,
    _: i64,
    _: u32,
    _: Option<f64>,
    _: f64,
  ) {
  }
  fn report_started(&self, _: u32, _: Option<&str>, _: i64) {}
  fn report_completion(&self, _: u32, _: Option<&str>) {}
  fn report_stopped(&self, _: u32, _: Option<&str>) {}
  fn report_cancelled(&self, _: u32, _: Option<&str>) {}
  fn report_failed(&self, _: u32, _: Option<&str>, _: String) {}
}

struct Fixture(PathBuf);

impl Fixture {
  fn new() -> Self {
    let dir = std::env::temp_dir().join(format!("bgumcl-transfer-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&dir).unwrap();
    Self(dir)
  }

  fn dest(&self) -> PathBuf {
    self.0.join("test.jar")
  }

  async fn run(
    &self,
    url: String,
    expected: &[u8],
    current: i64,
    limiter: Option<Limiter>,
    group: DownloadGroupStateHandle,
  ) -> BGUMCLResult<PStatus> {
    let interval = Duration::from_millis(250);
    let param = DownloadParam {
      src: Url::parse(&url).unwrap(),
      filename: None,
      dest: self.dest(),
      sha1: Some(hex::encode(Sha1::digest(expected))),
    };
    let mut desc = PDesc::new(
      1,
      None,
      -1,
      PTaskParam::Download(param.clone()),
      PStatus::Waiting,
    );
    desc.current = current;
    let handle = PHandle::new(
      desc,
      interval,
      self.0.join("task.json"),
      Reporter::new(-1, interval, Quiet),
    );
    let (job, handle) = DownloadTask::future_impl(
      handle,
      self.dest(),
      param,
      Mutex::new(FileSourceTracker::new(vec![url])),
      DownloadClients::shared(ProxyConfig::default()),
      limiter,
      Arc::new(Semaphore::new(2)),
      Arc::new(AsyncMutex::new(Instant::now())),
      group,
    )
    .await?;
    tokio::time::timeout(Duration::from_secs(25), job)
      .await
      .unwrap()?;
    let h = handle.read().unwrap();
    if h.status().is_completed() {
      assert_eq!(std::fs::read(self.dest()).unwrap(), expected);
      assert_eq!(h.desc.current, expected.len() as i64);
      assert_eq!(h.desc.total, expected.len() as i64);
      assert!(!DownloadTask::segment_directory(&self.dest()).exists());
    }
    Ok(h.status().clone())
  }
}

impl Drop for Fixture {
  fn drop(&mut self) {
    std::fs::remove_dir_all(&self.0).unwrap();
  }
}

async fn request(listener: &TcpListener) -> (tokio::net::TcpStream, String) {
  let (mut socket, _) = listener.accept().await.unwrap();
  let mut buf = [0u8; 4096];
  let mut n = 0;
  while !buf[..n].windows(4).any(|w| w == b"\r\n\r\n") {
    let read = socket.read(&mut buf[n..]).await.unwrap();
    assert!(read > 0);
    n += read;
  }
  let req = String::from_utf8_lossy(&buf[..n]).to_ascii_lowercase();
  let range = req
    .lines()
    .find_map(|line| line.strip_prefix("range: bytes="))
    .unwrap_or("");
  (socket, range.to_owned())
}

async fn headers(socket: &mut tokio::net::TcpStream, size: usize, range: Option<(usize, usize)>) {
  let head = match range {
    Some((start, end)) => format!(
      "206 Partial Content\r\nContent-Range: bytes {start}-{end}/{size}\r\nContent-Length: {}",
      end - start + 1
    ),
    None => format!("200 OK\r\nContent-Length: {size}"),
  };
  socket
    .write_all(
      format!("HTTP/1.1 {head}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n").as_bytes(),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn interrupted_range_keeps_sibling_and_repairs_only_missing_tail() {
  const SIZE: usize = 8 * 1024 * 1024;
  let fixture = Fixture::new();
  let expected = vec![42; SIZE];
  let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
  let url = format!("http://{}/test.jar", listener.local_addr().unwrap());
  let server = tokio::spawn(async move {
    let (mut first, range) = request(&listener).await;
    assert!(range.is_empty());
    headers(&mut first, SIZE, None).await;
    drop(first);
    let mut ranges = Vec::new();
    for _ in 0..3 {
      let (mut socket, range) = request(&listener).await;
      let (start, end) = range.split_once('-').unwrap();
      let start: usize = start.parse().unwrap();
      let end: usize = end.parse().unwrap();
      headers(&mut socket, SIZE, Some((start, end))).await;
      let sent = if start == 0 { 65536 } else { end - start + 1 };
      socket.write_all(&vec![42; sent]).await.unwrap();
      ranges.push(range);
    }
    ranges.sort();
    ranges
  });
  assert!(
    fixture
      .run(url, &expected, 0, None, Arc::default())
      .await
      .unwrap()
      .is_completed()
  );
  assert_eq!(
    server.await.unwrap(),
    ["0-4194303", "4194304-8388607", "65536-4194303"]
  );
}

#[tokio::test]
async fn slow_stream_reopens_once_at_flushed_offset() {
  const SIZE: usize = 2 * 1024 * 1024;
  let fixture = Fixture::new();
  let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
  let url = format!("http://{}/test.jar", listener.local_addr().unwrap());
  let server = tokio::spawn(async move {
    let (mut first, _) = request(&listener).await;
    headers(&mut first, SIZE, None).await;
    for _ in 0..2 {
      tokio::time::sleep(Duration::from_millis(6200)).await;
      first.write_all(&[9; 4096]).await.unwrap();
    }
    // Keep the old socket open. Only the speed watchdog can trigger a retry.
    let (mut second, range) = request(&listener).await;
    assert_eq!(range, "8192-");
    headers(&mut second, SIZE, Some((8192, SIZE - 1))).await;
    second.write_all(&vec![9; SIZE - 8192]).await.unwrap();
    drop(first);
  });
  assert!(
    fixture
      .run(url, &vec![9; SIZE], 0, None, Arc::default())
      .await
      .unwrap()
      .is_completed()
  );
  server.await.unwrap();
}

#[tokio::test]
async fn limited_download_ignores_ranges_and_bad_digest_is_retried_cleanly() {
  let fixture = Fixture::new();
  let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
  let url = format!("http://{}/test.jar", listener.local_addr().unwrap());
  let size = 8 * 1024 * 1024;
  let server = tokio::spawn(async move {
    for byte in [3, 4] {
      let (mut socket, range) = request(&listener).await;
      assert!(range.is_empty());
      headers(&mut socket, size, None).await;
      socket.write_all(&vec![byte; size]).await.unwrap();
    }
  });
  let limiter = Limiter::new(32.0 * 1024.0 * 1024.0);
  assert!(
    fixture
      .run(url, &vec![4; size], 0, Some(limiter), Arc::default())
      .await
      .unwrap()
      .is_completed()
  );
  server.await.unwrap();
}

#[tokio::test]
async fn cancelled_group_cleans_partial_data_without_requesting() {
  let fixture = Fixture::new();
  let group = Arc::new(DownloadGroupState::new(1));
  group.cancel();
  std::fs::write(fixture.dest(), b"abc").unwrap();
  let parts = DownloadTask::segment_directory(&fixture.dest());
  std::fs::create_dir(&parts).unwrap();
  let status = fixture
    .run(
      "http://127.0.0.1:1/test.jar".into(),
      b"abcdef",
      3,
      None,
      group,
    )
    .await
    .unwrap();
  assert!(!status.is_completed());
  assert!(!fixture.dest().exists() && !parts.exists());
}

#[tokio::test]
async fn fallback_stops_at_first_hole_and_rejects_a_different_file() {
  let fixture = Fixture::new();
  let dest = fixture.dest();
  let parts = DownloadTask::segment_directory(&dest);
  std::fs::create_dir(&parts).unwrap();
  std::fs::write(parts.join("meta"), "12:3:abc").unwrap();
  std::fs::write(parts.join("part-0"), b"abcd").unwrap();
  std::fs::write(parts.join("part-1"), b"ef").unwrap();
  std::fs::write(parts.join("part-2"), b"ijkl").unwrap();
  assert_eq!(
    DownloadTask::restore_prefix(&dest, 12, 3, Some("other"))
      .await
      .unwrap(),
    0
  );
  assert_eq!(
    DownloadTask::restore_prefix(&dest, 12, 3, Some("abc"))
      .await
      .unwrap(),
    6
  );
  assert_eq!(std::fs::read(dest).unwrap(), b"abcdef");
}

#[test]
fn modrinth_candidates_preserve_paths_and_explicit_priority() {
  let official = "https://cdn.modrinth.com/data/id/versions/v/mod%20file.jar";
  let mirror = "https://mod.mcimirror.top/data/id/versions/v/mod%20file.jar";
  for input in [official, mirror] {
    let url = Url::parse(input).unwrap();
    assert_eq!(
      source::modrinth_sources(&url, "auto").unwrap(),
      [official, mirror]
    );
    assert_eq!(
      source::modrinth_sources(&url, "mirror").unwrap(),
      [mirror, official]
    );
    assert_eq!(
      source::modrinth_sources(&url, "official").unwrap(),
      [official, mirror]
    );
  }
  for other in [
    "https://mod.mcimirror.top/curseforge/files/test.jar",
    "https://mod.mcimirror.top/data/id/versions/v/x.jar?signature=test",
    "https://cdn.modrinth.com.example.org/data/id/versions/v/x.jar",
  ] {
    assert!(source::modrinth_sources(&Url::parse(other).unwrap(), "auto").is_none());
  }
}

#[test]
fn measured_body_speed_beats_fast_headers_and_honors_cooldown() {
  let mut tracker =
    FileSourceTracker::new(vec!["direct".into(), "mirror".into()]).automatic_modrinth(true);
  assert_eq!(tracker.segment_offset(1), 1);
  tracker.record_response("mirror", Duration::from_millis(200));
  tracker.record_transfer("mirror", 2 * 1024 * 1024, Duration::from_secs(1));
  tracker.record_response("direct", Duration::from_millis(50));
  tracker.record_transfer("direct", 128 * 1024, Duration::from_secs(1));
  assert_eq!(tracker.ordered_candidates(0)[0], "mirror");
  tracker.record_failure("mirror", SourceFailureKind::Transfer);
  assert_eq!(tracker.ordered_candidates(0)[0], "direct");
}

#[tokio::test]
async fn redirect_to_same_cdn_prefers_the_direct_route_but_preserves_fallback() {
  let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
  let official = format!("http://{}/file", listener.local_addr().unwrap());
  let mirror = format!("http://{}/mirror", listener.local_addr().unwrap());
  let sources = Mutex::new(
    FileSourceTracker::new(vec![official.clone(), mirror.clone()]).automatic_modrinth(true),
  );
  let server = tokio::spawn(async move {
    let (mut socket, _) = request(&listener).await;
    socket
      .write_all(
        b"HTTP/1.1 302 Found\r\nLocation: /file\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
      )
      .await
      .unwrap();
    let (mut socket, _) = request(&listener).await;
    headers(&mut socket, 0, None).await;
  });
  let clients = DownloadClients::shared(ProxyConfig::default());
  let gate = Arc::new(AsyncMutex::new(Instant::now()));
  let (response, _) = DownloadTask::send_request(&clients, 0, None, 1, &sources, &gate)
    .await
    .unwrap();
  server.await.unwrap();
  assert_eq!(response.url().as_str(), official);
  let mut tracker = sources.lock().unwrap();
  assert_eq!(tracker.segment_offset(1), 0);
  assert_eq!(tracker.ordered_candidates(0)[0], official);
  tracker.record_failure(&official, SourceFailureKind::Connection);
  assert_eq!(tracker.ordered_candidates(0)[0], mirror);
}

#[test]
fn pause_or_fast_window_resets_slow_detection_and_short_tails_finish() {
  let mut watch = SpeedWatch::new(10 * 1024 * 1024, true);
  let now = Instant::now();
  assert!(!watch.should_reconnect(1024, now + Duration::from_secs(7)));
  watch.reset();
  assert!(!watch.should_reconnect(1024, now + Duration::from_secs(8)));
  assert!(!watch.should_reconnect(2 * 1024 * 1024, now + Duration::from_secs(15)));
  assert!(!watch.should_reconnect(1024, now + Duration::from_secs(22)));
  assert!(watch.should_reconnect(1024, now + Duration::from_secs(29)));
  let mut tail = SpeedWatch::new(800 * 1024, true);
  assert!(!tail.should_reconnect(1024, now + Duration::from_secs(7)));
  assert!(!tail.should_reconnect(1024, now + Duration::from_secs(14)));
}

#[tokio::test]
async fn exhausted_range_retries_repair_only_hole_after_restart() {
  const SIZE: usize = 8 * 1024 * 1024;
  let fixture = Fixture::new();
  let expected = vec![5; SIZE];
  let parts = DownloadTask::segment_directory(&fixture.dest());
  std::fs::create_dir(&parts).unwrap();
  std::fs::write(parts.join("meta"), format!("{SIZE}:2")).unwrap();
  std::fs::write(parts.join("part-1"), &expected[SIZE / 2..]).unwrap();
  let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
  let url = format!("http://{}/test.jar", listener.local_addr().unwrap());
  let server = tokio::spawn(async move {
    let (mut first, range) = request(&listener).await;
    // Persisted progress is the second half, not a contiguous prefix.
    assert!(range.is_empty());
    headers(&mut first, SIZE, None).await;
    drop(first);
    for _ in 0..SEGMENT_DOWNLOAD_RETRIES {
      let (mut socket, range) = request(&listener).await;
      assert_eq!(range, "0-4194303");
      socket
        .write_all(
          b"HTTP/1.1 416 Range Not Satisfiable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        )
        .await
        .unwrap();
    }
    let (mut socket, range) = request(&listener).await;
    assert_eq!(range, "0-4194303");
    headers(&mut socket, SIZE, Some((0, SIZE / 2 - 1))).await;
    socket.write_all(&vec![5; SIZE / 2]).await.unwrap();
  });
  assert!(
    fixture
      .run(url, &expected, (SIZE / 2) as i64, None, Arc::default())
      .await
      .unwrap()
      .is_completed()
  );
  server.await.unwrap();
}

#[tokio::test]
async fn reuse_requires_matching_hash_and_never_links_or_overwrites() {
  let fixture = Fixture::new();
  let root = fixture.0.join("versions");
  let source = root.join("existing/mods/file.jar");
  let dest = root.join("new/mods/file.jar");
  std::fs::create_dir_all(source.parent().unwrap()).unwrap();
  std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
  let files = reuse::LocalFiles::default();
  let mut param = DownloadParam {
    src: Url::parse("https://mod.mcimirror.top/data/id/versions/version/file.jar").unwrap(),
    filename: None,
    dest: dest.clone(),
    sha1: None,
  };
  std::fs::write(&source, b"original").unwrap();
  assert_eq!(files.try_copy(&param, &dest).await, None);
  param.sha1 = Some(hex::encode(Sha1::digest(b"modified")));
  assert_eq!(files.try_copy(&param, &dest).await, None);
  assert!(!dest.exists());
  param.sha1 = Some(hex::encode(Sha1::digest(b"original")));
  assert_eq!(files.try_copy(&param, &dest).await, Some(8));
  assert_eq!(std::fs::read(&dest).unwrap(), b"original");
  std::fs::write(&dest, b"changed locally").unwrap();
  assert_eq!(std::fs::read(&source).unwrap(), b"original");
  assert_eq!(files.try_copy(&param, &dest).await, None);
  assert_eq!(std::fs::read(&dest).unwrap(), b"changed locally");
}

#[tokio::test]
async fn reuse_skips_disabled_files_and_unrelated_directories() {
  let fixture = Fixture::new();
  let root = fixture.0.join("versions");
  let files = reuse::LocalFiles::default();
  for (category, name, expected) in [
    ("mods", "test.jar.disabled", None),
    ("saves", "test.jar", None),
    ("config", "config.zip", None),
    ("resourcepacks", "resource.zip", Some(4)),
    ("shaderpacks", "shader.zip", Some(4)),
  ] {
    let source = root.join("original").join(category).join(name);
    let dest = root.join("new").join(category).join(name);
    std::fs::create_dir_all(source.parent().unwrap()).unwrap();
    std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
    std::fs::write(&source, b"pack").unwrap();
    let param = DownloadParam {
      src: Url::parse("https://cdn.modrinth.com/data/id/versions/version/mod.jar").unwrap(),
      filename: None,
      dest: dest.clone(),
      sha1: Some(hex::encode(Sha1::digest(b"pack"))),
    };
    assert_eq!(files.try_copy(&param, &dest).await, expected);
    assert_eq!(dest.exists(), expected.is_some());
  }
}

#[tokio::test]
async fn modrinth_small_files_reuse_four_independent_connections() {
  let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
  let url = format!("http://{}/test.jar", listener.local_addr().unwrap());
  let server = tokio::spawn(async move {
    let mut connections = Vec::new();
    for _ in 0..4 {
      let (mut socket, _) = request(&listener).await;
      socket
        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
        .await
        .unwrap();
      connections.push(socket);
    }
    let mut buf = [0u8; 1024];
    let n = connections[0].read(&mut buf).await.unwrap();
    assert!(buf[..n].starts_with(b"GET /test.jar "));
    headers(&mut connections[0], 0, None).await;
  });
  for _ in 0..5 {
    DownloadClients::for_modrinth(ProxyConfig::default())
      .for_candidate(&url)
      .get(&url)
      .timeout(Duration::from_secs(3))
      .send()
      .await
      .unwrap()
      .bytes()
      .await
      .unwrap();
  }
  server.await.unwrap();
}

#[tokio::test]
async fn separate_file_pools_do_not_reuse_an_idle_connection() {
  let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
  let url = format!("http://{}/test.jar", listener.local_addr().unwrap());
  let shared = DownloadClients::shared(ProxyConfig::default());
  let first = shared.isolated();
  let second = shared.isolated();
  let server = tokio::spawn(async move {
    let (mut a, _) = request(&listener).await;
    a.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
      .await
      .unwrap();
    let (mut b, _) = request(&listener).await;
    assert_ne!(a.peer_addr().unwrap(), b.peer_addr().unwrap());
    headers(&mut b, 0, None).await;
  });
  for pool in [&first, &second] {
    pool
      .for_candidate(&url)
      .get(&url)
      .timeout(Duration::from_secs(3))
      .send()
      .await
      .unwrap();
  }
  server.await.unwrap();
}
