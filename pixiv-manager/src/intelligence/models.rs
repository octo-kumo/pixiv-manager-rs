//! Explicit, resumable installs. No model lookup or inference makes a request.
//! Only one process can modify a pack at a time, including partial downloads.

mod manifest;

use super::{Pack, Progress};
use crate::io::{atomic::commit_staged, paths::AppPaths, write_atomic};
use crate::platform::inference;
pub use crate::platform::inference::runtime_path;
use manifest::{Model, MODELS};
use reqwest::{header, Client, StatusCode};
use sha2::{Digest, Sha256};
use std::fmt::Write as _;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufWriter};

pub fn packs() -> Vec<Pack> {
    MODELS
        .iter()
        .map(|m| m.pack)
        .chain(inference::PACKS.iter().copied())
        .collect()
}

fn model(pack: Pack) -> Option<&'static Model> {
    MODELS.iter().find(|m| m.pack == pack)
}

pub fn title(pack: Pack) -> &'static str {
    model(pack).map_or_else(|| inference::title(pack), |m| m.title)
}

/// Hugging Face repository and license, as declared on the model card.
pub fn source(pack: Pack) -> Option<(&'static str, &'static str)> {
    model(pack).map(|m| (m.repository, m.license))
}

pub fn size(pack: Pack) -> u64 {
    model(pack).map_or_else(
        || inference::size(pack),
        |m| m.files.iter().map(|f| f.size).sum(),
    )
}

/// Include partial downloads and older revisions. Never follow links.
pub fn disk_usage(paths: &AppPaths) -> u64 {
    fn size(dir: &Path, depth: u8) -> u64 {
        let Ok(entries) = fs::read_dir(dir) else {
            return 0;
        };
        entries
            .flatten()
            .filter_map(|e| {
                let kind = e.file_type().ok()?;
                if kind.is_file() {
                    Some(e.metadata().ok()?.len())
                } else if kind.is_dir() && depth > 0 {
                    Some(size(&e.path(), depth - 1))
                } else {
                    None
                }
            })
            .sum()
    }
    size(&paths.models_dir(), 4)
}

pub fn revision(pack: Pack) -> &'static str {
    model(pack).map_or_else(|| inference::revision(pack), |m| m.revision)
}

impl Model {
    fn path(&self, paths: &AppPaths) -> PathBuf {
        paths.models_dir().join(self.directory).join(self.revision)
    }

    // Do not hash gigabytes to render a status indicator. Bind the readiness
    // receipt to the exact manifest and file metadata. Install/repair always
    // hashes the contents, even if the receipt still matches.
    fn receipt(&self, dir: &Path) -> io::Result<[u8; 32]> {
        let mut hash = Sha256::new();
        hash.update(self.revision);
        for f in self.files {
            let meta = fs::symlink_metadata(dir.join(f.name))?;
            if !meta.is_file() || meta.len() != f.size {
                return Err(io::Error::other(format!("Invalid {}", f.name)));
            }
            hash.update(f.name);
            hash.update(f.sha256);
            let modified = meta
                .modified()?
                .duration_since(UNIX_EPOCH)
                .map_err(io::Error::other)?;
            hash.update(modified.as_nanos().to_le_bytes());
        }
        Ok(hash.finalize().into())
    }
}

/// Resolve a canonical model filename, never a server-provided path.
pub fn file(paths: &AppPaths, pack: Pack, name: &str) -> PathBuf {
    model(pack).expect("model pack").path(paths).join(name)
}

const RECEIPT: &str = "verified";

pub fn installed(paths: &AppPaths, pack: Pack) -> bool {
    let Some(model) = model(pack) else {
        return inference::installed(paths, pack);
    };
    let dir = model.path(paths);
    let receipt = dir.join(RECEIPT);
    let mut saved = [0; 32];
    fs::symlink_metadata(&receipt).is_ok_and(|m| m.is_file() && m.len() == 32)
        && fs::File::open(receipt)
            .and_then(|mut f| f.read_exact(&mut saved))
            .is_ok()
        && model.receipt(&dir).is_ok_and(|expected| expected == saved)
}

fn install_lock(paths: &AppPaths) -> Result<fs::File, String> {
    let root = paths.models_dir();
    fs::create_dir_all(&root).map_err(|e| e.to_string())?;
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(root.join(".install.lock"))
        .map_err(|e| e.to_string())?;
    fs2::FileExt::try_lock_exclusive(&file)
        .map_err(|e| format!("Another pack operation may be in progress: {e}"))?;
    Ok(file)
}

pub async fn install(
    paths: &AppPaths,
    pack: Pack,
    client: &Client,
    cancel: &AtomicBool,
    progress: impl Fn(Progress) + Send + Sync,
) -> Result<(), String> {
    let _lock = install_lock(paths)?;
    let Some(model) = model(pack) else {
        return inference::install(paths, pack, client, cancel, progress).await;
    };
    let dir = model.path(paths);
    let total = size(pack);
    let mut done = 0;
    for f in model.files {
        let url = format!(
            "https://huggingface.co/{}/resolve/{}/{}",
            model.repository, model.revision, f.remote
        );
        let artifact = Artifact {
            url: &url,
            size: f.size,
            sha256: f.sha256,
        };
        download(&dir.join(f.name), artifact, client, cancel, |p| {
            progress(Progress {
                stage: p.stage,
                done: done + p.done,
                total,
            });
        })
        .await?;
        done += f.size;
    }
    check_cancel(cancel).map_err(|e| e.to_string())?;
    let receipt = model.receipt(&dir).map_err(|e| e.to_string())?;
    write_atomic(&dir.join(RECEIPT), &receipt).map_err(|e| e.to_string())
}

pub fn uninstall(paths: &AppPaths, pack: Pack) -> Result<(), String> {
    let _lock = install_lock(paths)?;
    let Some(model) = model(pack) else {
        return inference::uninstall(paths, pack);
    };
    // Includes abandoned partials and prior revisions of this pack only.
    match fs::remove_dir_all(paths.models_dir().join(model.directory)) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}

/// Shared with platform runtime archives. All three fields come from the
/// compiled-in manifest, never from response headers or remote code.
pub(crate) struct Artifact<'a> {
    pub url: &'a str,
    pub size: u64,
    pub sha256: &'a str,
}

const BUFFER: usize = 256 * 1024;

fn finish_hex(digest: Sha256) -> String {
    let mut hex = String::with_capacity(64);
    for byte in digest.finalize() {
        write!(hex, "{byte:02x}").unwrap();
    }
    hex
}

fn partial_path(target: &Path) -> PathBuf {
    let mut path = target.as_os_str().to_owned();
    path.push(".part");
    path.into()
}

fn check_cancel(cancel: &AtomicBool) -> io::Result<()> {
    if cancel.load(Ordering::Relaxed) {
        Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "Download cancelled",
        ))
    } else {
        Ok(())
    }
}

// Also interrupt DNS, redirects and stalled body reads, not only busy transfers.
async fn cancelled(cancel: &AtomicBool) -> io::Error {
    loop {
        if let Err(e) = check_cancel(cancel) {
            return e;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn length(path: &Path) -> io::Result<Option<u64>> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => Ok(Some(meta.len())),
        Ok(_) => Err(io::Error::other(format!(
            "Not a regular file: {}",
            path.display()
        ))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

async fn hash_prefix(
    path: &Path,
    bytes: u64,
    cancel: &AtomicBool,
    report: &mut impl FnMut(&str, u64),
) -> io::Result<Sha256> {
    let mut digest = Sha256::new();
    if bytes != 0 {
        let mut file = tokio::fs::File::open(path).await?;
        let mut buffer = vec![0; bytes.min(BUFFER as u64) as usize];
        let mut done = 0;
        report("Verifying", done);
        while done < bytes {
            check_cancel(cancel)?;
            let n = (bytes - done).min(BUFFER as u64) as usize;
            file.read_exact(&mut buffer[..n]).await?;
            digest.update(&buffer[..n]);
            done += n as u64;
            report("Verifying", done);
        }
    }
    Ok(digest)
}

pub(crate) async fn download(
    target: &Path,
    artifact: Artifact<'_>,
    client: &Client,
    cancel: &AtomicBool,
    progress: impl Fn(Progress) + Send + Sync,
) -> Result<(), String> {
    let name = target.file_name().unwrap_or_default().to_string_lossy();
    let mut last = Instant::now();
    let mut report = |action: &str, done: u64| {
        if done == 0 || done == artifact.size || last.elapsed() >= Duration::from_millis(100) {
            progress(Progress {
                stage: format!("{action} {name}"),
                done,
                total: artifact.size,
            });
            last = Instant::now();
        }
    };
    artifact
        .ensure(target, client, cancel, &mut report)
        .await
        .map_err(|e| format!("{name}: {e}"))
}

impl Artifact<'_> {
    async fn ensure(
        &self,
        target: &Path,
        client: &Client,
        cancel: &AtomicBool,
        report: &mut impl FnMut(&str, u64),
    ) -> io::Result<()> {
        check_cancel(cancel)?;
        if length(target)? == Some(self.size)
            && finish_hex(hash_prefix(target, self.size, cancel, report).await?) == self.sha256
        {
            return Ok(());
        }
        fs::create_dir_all(target.parent().unwrap())?;
        let part = partial_path(target);
        let mut offset = length(&part)?.unwrap_or(0);
        if offset > self.size {
            fs::remove_file(&part)?;
            offset = 0;
        }
        loop {
            let mut digest = hash_prefix(&part, offset, cancel, report).await?;
            check_cancel(cancel)?;
            if offset < self.size {
                offset = self
                    .receive(client, &part, &mut digest, offset, cancel, report)
                    .await?;
            }
            check_cancel(cancel)?;
            if finish_hex(digest) == self.sha256 {
                if length(&part)? != Some(self.size) {
                    return Err(io::Error::other("Staged file changed during download"));
                }
                tokio::fs::OpenOptions::new()
                    .write(true)
                    .open(&part)
                    .await?
                    .sync_all()
                    .await?;
                check_cancel(cancel)?;
                return commit_staged(&part, target).map_err(io::Error::other);
            }
            // A stale or corrupt prefix cannot be repaired with Range. Only
            // in that case try once more from zero; never publish bad bytes.
            fs::remove_file(&part)?;
            if offset == 0 {
                return Err(io::Error::other("SHA-256 mismatch"));
            }
            offset = 0;
        }
    }

    /// Returns the number of bytes reused from disk (zero if Range was ignored).
    async fn receive(
        &self,
        client: &Client,
        part: &Path,
        digest: &mut Sha256,
        offset: u64,
        cancel: &AtomicBool,
        report: &mut impl FnMut(&str, u64),
    ) -> io::Result<u64> {
        let mut request = client
            .get(self.url)
            .header(header::ACCEPT_ENCODING, "identity");
        if offset > 0 {
            request = request.header(header::RANGE, format!("bytes={offset}-"));
        }
        report("Downloading", offset);
        // CDN redirects can contain signed query strings. Never surface them.
        let http_error = |e: reqwest::Error| io::Error::other(e.without_url());
        let mut response = tokio::select! {
            sent = request.send() => sent.map_err(http_error)?,
            e = cancelled(cancel) => return Err(e),
        };
        let start = match response.status() {
            StatusCode::OK => 0,
            StatusCode::PARTIAL_CONTENT => {
                let expected = format!("bytes {offset}-{}/{}", self.size - 1, self.size);
                if response
                    .headers()
                    .get(header::CONTENT_RANGE)
                    .and_then(|v| v.to_str().ok())
                    != Some(expected.as_str())
                {
                    return Err(io::Error::other("Invalid Content-Range"));
                }
                offset
            }
            status => return Err(io::Error::other(format!("HTTP {status}"))),
        };
        if response
            .content_length()
            .is_some_and(|n| n != self.size - start)
        {
            return Err(io::Error::other("Unexpected download size"));
        }
        let mut options = tokio::fs::OpenOptions::new();
        if start == 0 {
            // A server that ignores Range returned a full replacement. Do
            // not truncate a linked file or append this body to stale bytes.
            if length(part)?.is_some() {
                fs::remove_file(part)?;
            }
            options.write(true).create_new(true);
            *digest = Sha256::new();
        } else {
            options.append(true);
        }
        let mut output = BufWriter::with_capacity(BUFFER, options.open(part).await?);
        let copy = async {
            let mut done = start;
            while let Some(bytes) = response.chunk().await.map_err(http_error)? {
                let n = bytes.len() as u64;
                if n > self.size - done {
                    return Err(io::Error::other("Download exceeds expected size"));
                }
                output.write_all(&bytes).await?;
                digest.update(&bytes);
                done += n;
                report("Downloading", done);
            }
            if done != self.size {
                return Err(io::Error::other("Incomplete download"));
            }
            Ok(start)
        };
        let result = tokio::select! {
            result = copy => result,
            e = cancelled(cancel) => Err(e),
        };
        // Even on interruption, retain as much of the prefix as possible.
        output.flush().await?;
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    const ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    async fn transfer(target: &Path, response: &'static str) -> Result<(), String> {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let url = format!("http://{}/file", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let headers = BufReader::new(&socket)
                .lines()
                .map(Result::unwrap)
                .take_while(|line| !line.is_empty())
                .collect::<Vec<_>>();
            socket.write_all(response.as_bytes()).unwrap();
            headers
        });
        let client = Client::builder().no_proxy().build().unwrap();
        let artifact = Artifact {
            url: &url,
            size: 3,
            sha256: ABC,
        };
        let result = download(target, artifact, &client, &AtomicBool::new(false), |_| {}).await;
        let headers = server.join().unwrap();
        assert!(headers
            .iter()
            .any(|line| line.eq_ignore_ascii_case("range: bytes=1-")));
        result
    }

    #[tokio::test]
    async fn resume_handles_partial_and_full_responses_without_duplicating_bytes() {
        for response in [
            "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 1-2/3\r\nContent-Length: 2\r\n\r\nbc",
            "HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\nabc",
        ] {
            let dir = tempfile::tempdir().unwrap();
            let target = dir.path().join("model.onnx");
            let part = partial_path(target.as_ref());
            fs::write(&target, b"bad").unwrap();
            fs::write(&part, b"a").unwrap();
            transfer(&target, response).await.unwrap();
            assert_eq!(fs::read(&target).unwrap(), b"abc");
            assert!(!part.exists());
        }
    }

    #[tokio::test]
    async fn invalid_range_and_checksum_cannot_replace_existing_file() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("model.onnx");
        let part = partial_path(target.as_ref());
        fs::write(&target, b"old").unwrap();
        fs::write(&part, b"a").unwrap();
        let error = transfer(&target,
            "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-1/3\r\nContent-Length: 2\r\n\r\nbc"
        ).await.unwrap_err();
        assert!(error.contains("Content-Range"));
        assert_eq!(fs::read(&part).unwrap(), b"a");
        let error = transfer(&target, "HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\nbad")
            .await
            .unwrap_err();
        assert!(error.contains("SHA-256"));
        assert_eq!(fs::read(&target).unwrap(), b"old");
        assert!(!part.exists());
    }

    #[tokio::test]
    async fn cancelled_verification_can_resume_offline() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("model.onnx");
        let part = partial_path(target.as_ref());
        fs::write(&part, b"abc").unwrap();
        let client = Client::new();
        let artifact = || Artifact {
            url: "",
            size: 3,
            sha256: ABC,
        };
        let cancel = AtomicBool::new(false);
        let result = download(&target, artifact(), &client, &cancel, |p| {
            if p.done == p.total {
                cancel.store(true, Ordering::Relaxed);
            }
        })
        .await;
        assert!(result.unwrap_err().contains("cancelled"));
        assert!(!target.exists());
        assert_eq!(fs::read(&part).unwrap(), b"abc");
        cancel.store(false, Ordering::Relaxed);
        download(&target, artifact(), &client, &cancel, |_| {})
            .await
            .unwrap();
        assert_eq!(fs::read(target).unwrap(), b"abc");
    }
}
