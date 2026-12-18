use std::fs::{self, File};
use std::io::{self, Read, Seek, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use sha2::{Digest, Sha256};
use zip::ZipArchive;

use super::catalog::{Bundle, Native};
use super::{distribution, size, title};
use crate::intelligence::{
    models::{download, Artifact},
    Pack, Progress,
};
use crate::io::{atomic::commit_staged, paths::AppPaths, AtomicWriteError, TEMP_MARKER};

fn checkpoint(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Relaxed) {
        Err("Runtime installation cancelled".into())
    } else {
        Ok(())
    }
}

impl Native {
    pub(super) fn present(&self, dir: &Path) -> bool {
        dir.join(self.name)
            .symlink_metadata()
            .is_ok_and(|m| m.is_file() && m.len() == self.size)
    }

    fn valid(&self, dir: &Path, cancel: &AtomicBool) -> Result<bool, String> {
        checkpoint(cancel)?;
        if !self.present(dir) {
            return Ok(false);
        }
        let file = File::open(dir.join(self.name)).map_err(|e| format!("{}: {e}", self.name))?;
        self.check_stream(file, io::sink(), cancel)
    }

    // Bound output even if an archive lies about its uncompressed length. A
    // successful read consumes the ZIP entry to EOF (including its CRC).
    fn check_stream(
        &self,
        mut input: impl Read,
        mut output: impl Write,
        cancel: &AtomicBool,
    ) -> Result<bool, String> {
        let mut digest = Sha256::new();
        let mut buf = [0u8; 64 * 1024];
        let mut bytes = 0;
        loop {
            checkpoint(cancel)?;
            let n = input
                .read(&mut buf)
                .map_err(|e| format!("{}: {e}", self.name))?;
            if n == 0 {
                break;
            }
            bytes += n as u64;
            if bytes > self.size {
                return Ok(false);
            }
            digest.update(&buf[..n]);
            output
                .write_all(&buf[..n])
                .map_err(|e| format!("{}: {e}", self.name))?;
        }
        Ok(bytes == self.size && URL_SAFE_NO_PAD.encode(digest.finalize()) == self.digest)
    }

    fn extract(
        &self,
        dir: &Path,
        archive: &mut ZipArchive<impl Read + Seek>,
        prefix: &str,
        cancel: &AtomicBool,
    ) -> Result<(), String> {
        // The destination is constructed solely from our manifest; never
        // extract directory trees, archive paths, or the Python bindings.
        let name = format!("{prefix}{}", self.name);
        let entry = archive.by_name(&name).map_err(|e| format!("{name}: {e}"))?;
        if !entry.is_file() || entry.is_symlink() || entry.size() != self.size {
            return Err(format!("Unexpected native archive member: {name}"));
        }
        let dest = dir.join(self.name);
        let tmp = dir.join(format!(
            "{}{TEMP_MARKER}{:016x}",
            self.name,
            rand::random::<u64>()
        ));
        let mut file = File::options()
            .create_new(true)
            .write(true)
            .open(&tmp)
            .map_err(|e| format!("{}: {e}", tmp.display()))?;
        let write = (|| {
            if !self.check_stream(entry, &mut file, cancel)? {
                return Err(format!("Runtime checksum mismatch: {name}"));
            }
            file.sync_all()
                .map_err(|e| format!("{}: {e}", tmp.display()))?;
            checkpoint(cancel)
        })();
        drop(file);
        if let Err(e) = write {
            let _ = fs::remove_file(tmp);
            return Err(e);
        }
        commit_staged(&tmp, &dest).map_err(|e| {
            if matches!(e, AtomicWriteError::Intact { .. }) {
                let _ = fs::remove_file(tmp);
            }
            format!(
                "Cannot replace {}: {e}. Close applications using this runtime and retry.",
                dest.display()
            )
        })
    }
}

pub(super) fn verify(bundle: &Bundle, dir: &Path) -> Result<(), String> {
    let cancel = AtomicBool::new(false);
    for native in bundle.wheels.iter().flat_map(|w| w.files) {
        if !native.valid(dir, &cancel)? {
            return Err(format!(
                "Missing or damaged {}. Repair the {} runtime before running inference.",
                native.name, bundle.id
            ));
        }
    }
    Ok(())
}

pub async fn install(
    paths: &AppPaths,
    pack: Pack,
    client: &reqwest::Client,
    cancel: &AtomicBool,
    progress: impl Fn(Progress) + Send + Sync,
) -> Result<(), String> {
    let spec = distribution(pack)?;
    let dir = spec.dir(paths);
    let mut done = 0;
    let total = size(pack);
    for (number, wheel) in spec.wheels.iter().enumerate() {
        progress(Progress {
            stage: format!("Checking {}", title(pack)),
            done,
            total,
        });
        let mut missing = Vec::new();
        for file in wheel.files {
            if !file.valid(&dir, cancel)? {
                missing.push(file);
            }
        }
        // Never replace a good DLL: it can be mapped in this process or
        // another. A full verification of an intact pack works offline.
        if !missing.is_empty() {
            let path = dir.join(format!("{}-{number}.whl", spec.id));
            download(&path, Artifact { ..wheel.artifact }, client, cancel, |p| {
                progress(Progress {
                    stage: p.stage,
                    done: done + p.done,
                    total,
                });
            })
            .await?;
            checkpoint(cancel)?;
            let file = File::open(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            let mut archive =
                ZipArchive::new(file).map_err(|e| format!("Invalid runtime ZIP: {e}"))?;
            for native in missing {
                progress(Progress {
                    stage: format!("Extracting {}", native.name),
                    done: done + wheel.artifact.size,
                    total,
                });
                native.extract(&dir, &mut archive, wheel.prefix, cancel)?;
            }
            drop(archive);
            fs::remove_file(&path).map_err(|e| format!("Cannot remove {}: {e}", path.display()))?;
        }
        done += wheel.artifact.size;
    }
    progress(Progress {
        stage: format!("Verified {}", title(pack)),
        done,
        total,
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use zip::{write::SimpleFileOptions, ZipWriter};

    const LIB: Native = Native {
        name: "runtime.dll",
        size: 3,
        digest: "ungWv48Bz-pBQUDeXa4iI7ADYaOWF3qctBD_YfIAFa0",
    };

    fn archive(payload: &[u8]) -> ZipArchive<Cursor<Vec<u8>>> {
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        writer
            .start_file("../escaped", SimpleFileOptions::default())
            .unwrap();
        writer.write_all(b"outside").unwrap();
        writer
            .start_file("capi/runtime.dll", SimpleFileOptions::default())
            .unwrap();
        writer.write_all(payload).unwrap();
        ZipArchive::new(writer.finish().unwrap()).unwrap()
    }

    #[test]
    fn only_publish_pinned_bytes_and_never_extract_unlisted_paths() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("runtime");
        fs::create_dir(&dir).unwrap();
        let cancel = AtomicBool::new(false);
        LIB.extract(&dir, &mut archive(b"abc"), "capi/", &cancel)
            .unwrap();
        assert_eq!(fs::read(dir.join(LIB.name)).unwrap(), b"abc");
        assert!(!root.path().join("escaped").exists());
        for bad in [&b"xyz"[..], b"toolong"] {
            assert!(LIB
                .extract(&dir, &mut archive(bad), "capi/", &cancel)
                .is_err());
            assert_eq!(fs::read(dir.join(LIB.name)).unwrap(), b"abc");
        }
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
    }
}
