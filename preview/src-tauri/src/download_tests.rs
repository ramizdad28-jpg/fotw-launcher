//! Network traffic is confined to loopback. All payloads, keys and saves are
//! disposable fixtures. No game binaries are present in this module.
use super::*;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::Mutex;
use std::thread;

const EXE: &str = "Game.exe";
const SHARED: &str = "Content/shared.pak";
const SAVE: &str = "FallenOfTheWild/Saved/SaveGames/one.sav";
const ORIGINAL: &[u8] = b"original synthetic executable";
const UPDATE: &[u8] = b"updated synthetic executable";
const COMMON: &[u8] = b"reusable test data";

fn entry(path: &str, data: &[u8]) -> FileEntry {
    FileEntry {
        path: path.into(),
        size: data.len() as u64,
        sha256: format!("{:x}", Sha256::digest(data)),
    }
}

fn manifest() -> Manifest {
    Manifest {
        channel: "local".into(),
        created: String::new(),
        version: "fixture-new".into(),
        exe: EXE.into(),
        args: vec![],
        news: vec![],
        files: vec![entry(SHARED, COMMON), entry(EXE, UPDATE)],
    }
}

fn flag() -> Arc<AtomicBool> {
    Arc::new(AtomicBool::new(false))
}

struct Fixture {
    _tmp: tempfile::TempDir,
    old: PathBuf,
    library: PathBuf,
    original_index: Vec<u8>,
}

impl Fixture {
    fn new() -> Result<Self> {
        let tmp = tempfile::tempdir()?;
        let library = tmp.path().join("Библиотека игр");
        let old = tmp.path().join("Рабочая версия");
        fs::create_dir_all(old.join(SHARED).parent().unwrap())?;
        fs::create_dir_all(old.join(SAVE).parent().unwrap())?;
        fs::write(old.join(EXE), ORIGINAL)?;
        fs::write(old.join(SHARED), COMMON)?;
        fs::write(old.join(SAVE), b"saved-fixture")?;
        fs::write(old.join("personal.txt"), b"leave alone")?;
        let index = Installed {
            version: Some("fixture-old".into()),
            exe: Some(EXE.into()),
            files: [entry(EXE, ORIGINAL), entry(SHARED, COMMON)]
                .into_iter()
                .map(|f| (f.path.clone(), f))
                .collect(),
            ..Installed::default()
        };
        index.save(&old)?;
        let original_index = fs::read(old.join(".fotw/installed.json"))?;
        Ok(Self {
            _tmp: tmp,
            library,
            old,
            original_index,
        })
    }

    fn intact(&self) -> Result<()> {
        assert_eq!(fs::read(self.old.join(EXE))?, ORIGINAL);
        assert_eq!(fs::read(self.old.join(SHARED))?, COMMON);
        assert_eq!(fs::read(self.old.join(SAVE))?, b"saved-fixture");
        assert_eq!(fs::read(self.old.join("personal.txt"))?, b"leave alone");
        assert_eq!(
            fs::read(self.old.join(".fotw/installed.json"))?,
            self.original_index
        );
        Ok(())
    }

    fn pending(&self) -> PathBuf {
        fs::read_dir(self.library.join("RAMVERIC Preview/fotw"))
            .unwrap()
            .flatten()
            .find(|f| f.file_name().to_string_lossy().starts_with(".pending-"))
            .unwrap()
            .path()
    }

    async fn attempt(&self, client: &Client) -> Result<Option<PathBuf>> {
        stage(
            &self.library,
            "fotw",
            Some(&self.old),
            client,
            &manifest(),
            flag(),
            |_| {},
        )
        .await
    }
}

enum Reply {
    Full(Vec<u8>),
    Cut(usize),
    Resume(usize),
    Error(u16),
}

struct Server {
    client: Client,
    requests: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
}

impl Server {
    fn start(replies: Vec<Reply>) -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        listener.set_nonblocking(true)?;
        let base = format!("http://{}", listener.local_addr()?);
        let mut client = Client::new(&base, "disposable-fixture")?;
        client.http = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(3))
            .build()?;
        let stop = flag();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stopping = stop.clone();
        let seen = requests.clone();
        let worker = thread::spawn(move || {
            let mut replies = replies.into_iter();
            while !stopping.load(Ordering::Acquire) {
                let Ok((mut connection, _)) = listener.accept() else {
                    thread::sleep(Duration::from_millis(5));
                    continue;
                };
                connection.set_nonblocking(false).unwrap();
                connection
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let mut request = String::new();
                for line in BufReader::new(&connection)
                    .lines()
                    .map_while(std::result::Result::ok)
                {
                    let line = line.to_ascii_lowercase();
                    if line.is_empty() {
                        break;
                    }
                    if line.starts_with("get ") || line.starts_with("range:") {
                        request.push_str(&line);
                    }
                }
                seen.lock().unwrap().push(request);
                let reply = replies.next().unwrap_or(Reply::Error(503));
                let (status, data, length, range) = match reply {
                    Reply::Full(data) => (200, data.clone(), data.len(), String::new()),
                    Reply::Cut(count) => {
                        (200, UPDATE[..count].to_vec(), UPDATE.len(), String::new())
                    }
                    Reply::Resume(at) => (
                        206,
                        UPDATE[at..].to_vec(),
                        UPDATE.len() - at,
                        format!(
                            "Content-Range: bytes {at}-{}/{}\r\n",
                            UPDATE.len() - 1,
                            UPDATE.len()
                        ),
                    ),
                    Reply::Error(code) => (code, Vec::new(), 0, String::new()),
                };
                let _ = write!(
                    connection,
                    "HTTP/1.1 {status} Test\r\n{range}Content-Length: {length}\r\nConnection: close\r\n\r\n"
                );
                let _ = connection.write_all(&data);
                let _ = connection.flush();
                if data.len() < length {
                    thread::sleep(Duration::from_millis(180));
                }
            }
        });
        Ok(Self {
            client,
            requests,
            stop,
            worker: Some(worker),
        })
    }

    fn hits(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            worker.join().unwrap();
        }
    }
}

#[tokio::test]
async fn verifies_envelope_rejects_bad_signature_and_wrong_channel() -> Result<()> {
    let (secret, public) = fotw_core::generate_key();
    let envelope = fotw_core::seal(&secret, &manifest())?;
    let payload = serde_json::to_vec(&envelope)?;
    let mut broken = envelope.clone();
    broken.sig.clear();
    let server = Server::start(vec![
        Reply::Full(payload.clone()),
        Reply::Full(payload),
        Reply::Full(serde_json::to_vec(&broken)?),
    ])?;
    let (m, archive) = server.client.signed_manifest("local", &public).await?;
    assert_eq!(m.files, manifest().files);
    assert_eq!(archive.m, envelope.m);
    assert_eq!(archive.sig, envelope.sig);
    assert!(server
        .client
        .signed_manifest("wrong-channel", &public)
        .await
        .is_err());
    assert!(server
        .client
        .signed_manifest("local", &public)
        .await
        .is_err());
    Ok(())
}

#[tokio::test]
async fn interrupted_transfer_then_range_resume_keeps_game_and_saves() -> Result<()> {
    let setup = Fixture::new()?;
    let server = Server::start(vec![Reply::Cut(7), Reply::Resume(7)])?;
    let stop = flag();
    let mut interrupted = false;
    let paused = stage(
        &setup.library,
        "fotw",
        Some(&setup.old),
        &server.client,
        &manifest(),
        stop.clone(),
        |p| {
            if !p.retry.is_empty() {
                assert!(!p.retry.contains("http"));
                interrupted = true;
                stop.store(true, Ordering::Release);
            }
        },
    )
    .await?;
    assert!(paused.is_none() && interrupted);
    setup.intact()?;
    let pending = setup.pending();
    assert_eq!(fs::read(pending.join("Game.exe.fotwpart"))?, &UPDATE[..7]);
    assert!(!pending.join(EXE).exists());

    let candidate = setup.attempt(&server.client).await?.unwrap();
    let requests = server.hits();
    assert_eq!(requests.len(), 2);
    assert!(requests[1].contains("range: bytes=7-"));
    assert!(requests
        .iter()
        .all(|q| q.contains(entry(EXE, UPDATE).sha256.as_str())));
    assert!(candidate.starts_with(setup.library.join("RAMVERIC Preview/fotw")));
    assert!(!pending.exists());
    assert_eq!(fs::read(candidate.join(EXE))?, UPDATE);
    assert_eq!(fs::read(candidate.join(SHARED))?, COMMON);
    assert_eq!(
        Installed::load(&candidate).version.as_deref(),
        Some("fixture-new")
    );
    assert!(!candidate.join(SAVE).exists());
    assert!(!candidate.join("personal.txt").exists());
    // Changing the new file must not mutate the source via a hard link.
    fs::write(candidate.join(SHARED), b"candidate-only")?;
    setup.intact()
}

#[tokio::test]
async fn corrupt_download_stops_before_activation_and_can_retry() -> Result<()> {
    let setup = Fixture::new()?;
    let server = Server::start(vec![
        Reply::Full(vec![0; UPDATE.len()]),
        Reply::Full(UPDATE.to_vec()),
    ])?;
    let failure = setup.attempt(&server.client).await.unwrap_err();
    assert_eq!(failure.to_string(), BAD_HASH);
    assert_eq!(server.hits().len(), 1);
    setup.intact()?;
    let candidate = setup.attempt(&server.client).await?.unwrap();
    assert_eq!(fs::read(candidate.join(EXE))?, UPDATE);
    setup.intact()
}

#[tokio::test]
async fn unavailable_server_has_finite_retries_and_no_sensitive_data() -> Result<()> {
    let setup = Fixture::new()?;
    let server = Server::start(vec![])?;
    let failure = tokio::time::timeout(Duration::from_secs(25), setup.attempt(&server.client))
        .await?
        .unwrap_err();
    assert_eq!(failure.to_string(), NETWORK);
    assert_eq!(server.hits().len(), 3);
    setup.intact()
}

#[tokio::test]
async fn low_space_preflight_does_not_download_or_touch_previous_build() -> Result<()> {
    let setup = Fixture::new()?;
    let server = Server::start(vec![])?;
    let m = manifest();
    let transfer = Transfer {
        library: &setup.library,
        id: "fotw",
        existing: Some(&setup.old),
        client: &server.client,
        manifest: &m,
        stop: flag(),
    };
    let failure = transfer
        .run(|_| {}, |_| Ok(1), |_| Ok(()))
        .await
        .unwrap_err();
    assert!(failure.to_string().contains(NO_SPACE));
    assert!(server.hits().is_empty());
    assert!(!setup.pending().join(EXE).exists());
    #[cfg(windows)]
    assert_eq!(
        disk_error(&io::Error::from_raw_os_error(112)).to_string(),
        NO_SPACE
    );
    setup.intact()
}

#[tokio::test]
async fn rejects_saved_windows_devices_unexpected_dll_and_hard_link() -> Result<()> {
    let setup = Fixture::new()?;
    let server = Server::start(vec![])?;
    for invalid in [
        "saved/slot",
        "dir/AuX.txt",
        "a.FOTWPART",
        "../b",
        "dir/COM1",
    ] {
        let mut bad = manifest();
        bad.files.push(entry(invalid, b"?"));
        assert!(stage(
            &setup.library,
            "fotw",
            Some(&setup.old),
            &server.client,
            &bad,
            flag(),
            |_| {}
        )
        .await
        .is_err());
    }
    assert!(stage(
        &setup.old.join("nested"),
        "fotw",
        Some(&setup.old),
        &server.client,
        &manifest(),
        flag(),
        |_| {}
    )
    .await
    .is_err());
    assert!(!setup.old.join("nested").exists());
    assert!(!setup.library.exists());

    let m = manifest();
    let transfer = Transfer {
        library: &setup.library,
        id: "fotw",
        existing: Some(&setup.old),
        client: &server.client,
        manifest: &m,
        stop: flag(),
    };
    let _ = transfer
        .run(|_| {}, |_| Ok(1), |_| Ok(()))
        .await
        .unwrap_err();
    let stage = setup.pending();
    let extra = stage.join("unexpected.dll");
    fs::write(&extra, b"fixture")?;
    assert_eq!(
        setup.attempt(&server.client).await.unwrap_err().to_string(),
        UNSAFE_DIR
    );
    fs::remove_file(extra)?;
    fs::hard_link(setup.old.join(SAVE), stage.join("Game.exe.fotwpart"))?;
    assert_eq!(
        setup.attempt(&server.client).await.unwrap_err().to_string(),
        UNSAFE_DIR
    );
    assert!(server.hits().is_empty());
    setup.intact()
}

// Cross the real catalog, transfer and installation boundaries using only a
// local signing identity. No test key or alternate endpoint is compiled into
// the application.
#[tokio::test]
async fn signed_first_install_then_side_by_side_update_is_verifiable_offline() -> Result<()> {
    use crate::{catalog, install};

    let tmp = tempfile::tempdir()?;
    let (secret, public) = fotw_core::generate_key();
    let mut first = manifest();
    first.version = "1.2.3".into();
    first.files.push(entry("notes/empty.txt", b""));
    let initial = fotw_core::seal(&secret, &first)?;
    let package = catalog::Package {
        version: first.version.clone(),
        source: "https://example.invalid".into(),
        channel: first.channel.clone(),
        public_key: public,
        sha256: catalog::digest(&initial)?,
        size: first.total_size(),
        exe: first.exe.clone(),
        track_channel: true,
        requires_key: false,
    };

    let mut next = first.clone();
    next.version = "1.2.4".into();
    next.files[1] = entry(EXE, b"second object");
    let update = fotw_core::seal(&secret, &next)?;
    let server = Server::start(vec![
        Reply::Full(serde_json::to_vec(&initial)?),
        Reply::Full(COMMON.to_vec()),
        Reply::Full(UPDATE.to_vec()),
        Reply::Full(serde_json::to_vec(&update)?),
        Reply::Full(b"second object".to_vec()),
    ])?;

    let (_, signed) = server
        .client
        .signed_manifest(&package.channel, &package.public_key)
        .await?;
    let verified = package.trusted(&signed)?;
    let original = stage(
        tmp.path(),
        "sample",
        None,
        &server.client,
        &verified,
        flag(),
        |_| {},
    )
    .await?
    .unwrap();
    assert!(original.starts_with(tmp.path().join("RAMVERIC Preview/sample")));
    assert_eq!(fs::metadata(original.join("notes/empty.txt"))?.len(), 0);
    install::verify(&original, "sample", Some(&verified), true).await?;
    fs::create_dir_all(original.join(SAVE).parent().unwrap())?;
    fs::write(original.join(SAVE), b"previous save")?;
    let old_index = fs::read(original.join(".fotw/installed.json"))?;

    let (_, newer) = server
        .client
        .signed_manifest(&package.channel, &package.public_key)
        .await?;
    catalog::monotonic(&signed, &newer, &package)?;
    let next_verified = package.trusted(&newer)?;
    let candidate = stage(
        tmp.path(),
        "sample",
        Some(&original),
        &server.client,
        &next_verified,
        flag(),
        |_| {},
    )
    .await?
    .unwrap();
    assert_eq!(server.hits().len(), 5);
    drop(server);

    assert_ne!(original, candidate);
    assert_eq!(fs::read(original.join(EXE))?, UPDATE);
    assert_eq!(fs::read(original.join(SAVE))?, b"previous save");
    assert_eq!(fs::read(original.join(".fotw/installed.json"))?, old_index);
    assert_eq!(fs::read(candidate.join(EXE))?, b"second object");
    assert!(!candidate.join(SAVE).exists());
    install::verify(&original, "sample", Some(&package.trusted(&signed)?), true).await?;
    install::verify(&candidate, "sample", Some(&package.trusted(&newer)?), true).await?;
    Ok(())
}

#[tokio::test]
async fn final_scan_detects_same_size_corruption_after_transfer() -> Result<()> {
    let setup = Fixture::new()?;
    let server = Server::start(vec![Reply::Full(UPDATE.to_vec())])?;
    let mut simulated_corruption = false;
    let failure = stage_with_target(
        &setup.library,
        "fotw",
        Some(&setup.old),
        &server.client,
        &manifest(),
        flag(),
        |p| {
            if !simulated_corruption && p.file == "Проверка файлов" {
                fs::write(setup.pending().join(EXE), vec![0; UPDATE.len()]).unwrap();
                simulated_corruption = true;
            }
        },
        |_| panic!("unverified content must not be journaled"),
    )
    .await
    .unwrap_err();
    assert!(simulated_corruption);
    assert_eq!(failure.to_string(), BAD_HASH);
    setup.intact()
}

#[tokio::test]
async fn unindexed_installation_reuses_only_verified_bytes() -> Result<()> {
    let setup = Fixture::new()?;
    fs::remove_file(setup.old.join(".fotw/installed.json"))?;
    fs::remove_dir(setup.old.join(".fotw"))?;
    // The EXE has the expected size but different bytes. The shared asset is
    // identical, so only the EXE may be fetched.
    let different = vec![b'x'; UPDATE.len()];
    fs::write(setup.old.join(EXE), &different)?;
    let server = Server::start(vec![Reply::Full(UPDATE.to_vec())])?;
    let candidate = setup.attempt(&server.client).await?.unwrap();
    let hits = server.hits();
    assert_eq!(hits.len(), 1);
    assert!(hits[0].contains(entry(EXE, UPDATE).sha256.as_str()));
    assert_eq!(fs::read(candidate.join(EXE))?, UPDATE);
    assert_eq!(fs::read(candidate.join(SHARED))?, COMMON);
    assert!(!candidate.join(SAVE).exists());
    assert!(!setup.old.join(".fotw").exists());
    assert_eq!(fs::read(setup.old.join(EXE))?, different);
    assert_eq!(fs::read(setup.old.join(SAVE))?, b"saved-fixture");
    Ok(())
}

#[tokio::test]
async fn journal_failure_keeps_verified_transfer_resumable_without_new_requests() -> Result<()> {
    let setup = Fixture::new()?;
    let server = Server::start(vec![Reply::Full(UPDATE.to_vec())])?;
    let failure = stage_with_target(
        &setup.library,
        "fotw",
        Some(&setup.old),
        &server.client,
        &manifest(),
        flag(),
        |_| {},
        |target| {
            assert!(target.ends_with("game"));
            assert!(!target.exists());
            assert_eq!(fs::read(setup.pending().join(EXE))?, UPDATE);
            anyhow::bail!("simulated journal failure")
        },
    )
    .await
    .unwrap_err();
    assert_eq!(failure.to_string(), "simulated journal failure");
    assert_eq!(server.hits().len(), 1);
    setup.intact()?;
    let pending = setup.pending();
    assert_eq!(fs::read(pending.join(SHARED))?, COMMON);

    let mut recorded = None;
    let candidate = stage_with_target(
        &setup.library,
        "fotw",
        Some(&setup.old),
        &server.client,
        &manifest(),
        flag(),
        |_| {},
        |target| {
            assert!(target.parent().unwrap().is_dir());
            assert!(!target.exists());
            assert!(pending.is_dir());
            recorded = Some(target.to_path_buf());
            Ok(())
        },
    )
    .await?
    .unwrap();
    assert_eq!(recorded.as_ref(), Some(&candidate));
    assert!(!pending.exists());
    assert_eq!(fs::read(candidate.join(EXE))?, UPDATE);
    assert_eq!(server.hits().len(), 1);
    setup.intact()
}
