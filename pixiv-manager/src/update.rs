//! Self-update from GitHub releases.
//!
//! The release API supplies the size and SHA-256 of each archive. An update
//! is downloaded, verified, unpacked beside the installed programs and
//! started once before anything is replaced. A failure at any step leaves or
//! restores the installed version.

use crate::{
    intelligence::{
        library::download_client,
        models::{download, Artifact},
        Progress,
    },
    io::paths::AppPaths,
    platform::{fs::move_file, update as platform},
};
use serde::Deserialize;
use std::{
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

const REPOSITORY: &str = "octo-kumo/pixiv-manager-rs";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const GUI: &str = "pixiv-manager";
const CLI: &str = "pixiv-manager-cli";
/// Far above any real build. Bounds what a broken archive can write.
const MAX_PROGRAM: u64 = 1 << 30;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub version: String,
    /// The release notes on GitHub.
    pub page: String,
    archive: String,
    url: String,
    size: u64,
    sha256: String,
}

#[cfg(feature = "test-util")]
impl Release {
    pub fn fixture(version: &str) -> Self {
        Self {
            version: version.into(),
            page: String::new(),
            archive: String::new(),
            url: String::new(),
            size: 0,
            sha256: String::new(),
        }
    }
}

#[derive(Deserialize)]
struct ApiRelease {
    tag_name: String,
    html_url: String,
    assets: Vec<ApiAsset>,
}

#[derive(Deserialize)]
struct ApiAsset {
    name: String,
    size: u64,
    digest: Option<String>,
    browser_download_url: String,
}

/// The installed desktop program, or `None` when it must not replace itself:
/// no build is published for this platform, or Cargo owns the file. Call this
/// before an update, because Linux loses the path of a replaced program.
pub fn installed_program() -> Option<PathBuf> {
    platform::ARCHIVE?;
    if cfg!(debug_assertions) {
        return None;
    }
    let program = std::env::current_exe().ok()?;
    (!built_by_cargo(&program)).then_some(program)
}

fn built_by_cargo(program: &Path) -> bool {
    program
        .ancestors()
        .skip(1)
        .any(|dir| dir.join("CACHEDIR.TAG").is_file())
}

fn parse_version(text: &str) -> Option<[u64; 3]> {
    let mut parts = text.strip_prefix('v').unwrap_or(text).split('.');
    let version = [
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
    ];
    parts.next().is_none().then_some(version)
}

/// Returns the latest release if it is newer than this program.
pub async fn check(proxy: Option<&str>) -> Result<Option<Release>, String> {
    let archive = platform::ARCHIVE.ok_or("No updates are published for this platform")?;
    let url = format!("https://api.github.com/repos/{REPOSITORY}/releases/latest");
    let response = download_client(proxy)?
        .get(url)
        .header("Accept", "application/vnd.github+json")
        .timeout(std::time::Duration::from_secs(30))
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| format!("Could not check GitHub for updates: {}", e.without_url()))?;
    let latest = response
        .json()
        .await
        .map_err(|_| "GitHub returned an unexpected release")?;
    select(latest, VERSION, archive)
}

fn select(latest: ApiRelease, current: &str, archive: &str) -> Result<Option<Release>, String> {
    let newest = parse_version(&latest.tag_name).ok_or("Unrecognized release version")?;
    if parse_version(current).is_some_and(|current| newest <= current) {
        return Ok(None);
    }
    let version = newest.map(|n| n.to_string()).join(".");
    let name = format!("{GUI}-{version}-{archive}");
    let asset = latest
        .assets
        .into_iter()
        .find(|asset| asset.name == name)
        .ok_or_else(|| format!("Version {version} has no build for this platform"))?;
    let sha256 = asset
        .digest
        .as_deref()
        .and_then(|d| d.strip_prefix("sha256:"))
        .filter(|d| d.len() == 64)
        .ok_or("The release has no SHA-256 checksum")?
        .to_ascii_lowercase();
    let downloads = format!("https://github.com/{REPOSITORY}/releases/download/");
    if !asset.browser_download_url.starts_with(&downloads) {
        return Err("Unexpected download address".into());
    }
    Ok(Some(Release {
        page: latest.html_url,
        archive: name,
        url: asset.browser_download_url,
        size: asset.size,
        version,
        sha256,
    }))
}

/// Download, verify and install `release` over `program` and the CLI beside
/// it. The new version runs after a restart.
pub async fn install(
    release: &Release,
    program: &Path,
    proxy: Option<&str>,
    cancel: &AtomicBool,
    progress: impl Fn(Progress) + Send + Sync,
) -> Result<(), String> {
    let dir = AppPaths::discover().update_dir();
    let _lock = lock(&dir)?;
    // Fail before a long download if the programs cannot be replaced.
    Staged::create(program, "check")?;
    let archive = dir.join(&release.archive);
    let artifact = Artifact {
        url: &release.url,
        size: release.size,
        sha256: &release.sha256,
    };
    download(&archive, artifact, &download_client(proxy)?, cancel, |p| {
        progress(p)
    })
    .await?;
    if cancel.load(Ordering::Relaxed) {
        return Err("Update cancelled".into());
    }
    progress(Progress {
        stage: "Installing".into(),
        done: release.size,
        total: release.size,
    });
    replace(&archive, &release.version, program)?;
    let _ = fs::remove_file(archive);
    Ok(())
}

/// Remove what an earlier update could not: on Windows the replaced program
/// stays open until it exits.
pub fn clean_up(program: &Path) {
    let dir = AppPaths::discover().update_dir();
    if !dir.is_dir() {
        return;
    }
    let Ok(_lock) = lock(&dir) else { return };
    for target in [program.to_owned(), sibling_cli(program)] {
        let _ = fs::remove_file(beside(&target, "old"));
        let _ = fs::remove_file(beside(&target, "new"));
    }
    // Archives of versions that were never installed.
    for entry in fs::read_dir(&dir).into_iter().flatten().flatten() {
        if entry.file_name().to_string_lossy().starts_with(GUI) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

fn lock(dir: &Path) -> Result<File, String> {
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let file = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join(".lock"))
        .map_err(|e| e.to_string())?;
    fs2::FileExt::try_lock_exclusive(&file).map_err(|_| "Another update is in progress")?;
    Ok(file)
}

fn executable(name: &str) -> String {
    format!("{name}{}", std::env::consts::EXE_SUFFIX)
}

fn sibling_cli(program: &Path) -> PathBuf {
    program.with_file_name(executable(CLI))
}

/// A hidden neighbour of `target`, and so on the same filesystem.
fn beside(target: &Path, role: &str) -> PathBuf {
    let name = target.file_name().unwrap_or_default().to_string_lossy();
    // Windows only starts files that keep the .exe extension.
    target.with_file_name(format!(".{role}-{name}"))
}

/// A new file beside an installed program. Dropping it deletes the file, which
/// is a no-op once it has been moved into place.
struct Staged(PathBuf);
impl Staged {
    fn create(target: &Path, role: &str) -> Result<(Self, File), String> {
        let path = beside(target, role);
        let _ = fs::remove_file(&path);
        let file = File::options()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|e| {
                format!(
                    "Cannot update the programs in {}: {e}",
                    target.parent().unwrap_or(target).display()
                )
            })?;
        Ok((Self(path), file))
    }

    fn fill(target: &Path, mut contents: impl Read, permissions: &Path) -> Result<Self, String> {
        let (staged, mut file) = Self::create(target, "new")?;
        let result = (|| -> io::Result<()> {
            let copied = io::copy(&mut (&mut contents).take(MAX_PROGRAM), &mut file)?;
            if copied == 0 || copied == MAX_PROGRAM {
                return Err(io::Error::other("unexpected program size"));
            }
            file.set_permissions(fs::metadata(permissions)?.permissions())?;
            file.sync_all()
        })();
        result.map_err(|e| format!("Cannot unpack the update: {e}"))?;
        Ok(staged)
    }
}
impl Drop for Staged {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn replace(archive: &Path, version: &str, program: &Path) -> Result<(), String> {
    let cli = sibling_cli(program);
    let (new_program, new_cli) = unpack(archive, version, program, &cli)?;
    // The desktop has no version flag. The CLI is the same build and shows
    // whether this system can run it.
    let reported = reported_version(&new_cli.0)?;
    if reported != version {
        return Err(format!("The update reports version {reported:?}"));
    }
    let mut swaps = vec![(&new_program, program)];
    if cli.is_file() {
        swaps.insert(0, (&new_cli, &cli));
    }
    let mut done: Vec<(PathBuf, &Path)> = vec![];
    for (new, target) in swaps {
        let backup = beside(target, "old");
        let _ = fs::remove_file(&backup);
        let result = platform::set_aside(target, &backup).and_then(|()| {
            done.push((backup, target));
            move_file(&new.0, target)
        });
        if let Err(e) = result {
            for (backup, target) in done.iter().rev() {
                if let Err(e) = move_file(backup, target) {
                    return Err(format!(
                        "The update failed. Rename {} to {} to restore the program: {e}",
                        backup.display(),
                        target.display()
                    ));
                }
                // Renaming between two links to one file keeps both.
                let _ = fs::remove_file(backup);
            }
            return Err(format!("Cannot replace {}: {e}", target.display()));
        }
    }
    for (backup, _) in done {
        let _ = fs::remove_file(backup);
    }
    Ok(())
}

fn unpack(
    archive: &Path,
    version: &str,
    program: &Path,
    cli: &Path,
) -> Result<(Staged, Staged), String> {
    let invalid = |e: String| format!("Invalid update archive: {e}");
    let file = File::open(archive).map_err(|e| e.to_string())?;
    let name = archive.file_name().unwrap_or_default().to_string_lossy();
    let (mut new_program, mut new_cli) = (None, None);
    // Destinations never come from the archive.
    if name.ends_with(".zip") {
        let mut zip = zip::ZipArchive::new(file).map_err(|e| invalid(e.to_string()))?;
        for (member, target, slot) in [(GUI, program, &mut new_program), (CLI, cli, &mut new_cli)] {
            let entry = zip
                .by_name(&format!("{member}.exe"))
                .map_err(|e| invalid(e.to_string()))?;
            *slot = Some(Staged::fill(target, entry, program)?);
        }
    } else {
        let root = name
            .strip_suffix(".tar.gz")
            .map(str::to_owned)
            .unwrap_or_else(|| format!("{GUI}-{version}"));
        let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(file));
        for entry in tar.entries().map_err(|e| invalid(e.to_string()))? {
            let entry = entry.map_err(|e| invalid(e.to_string()))?;
            if !entry.header().entry_type().is_file() {
                continue;
            }
            let path = entry.path().map_err(|e| invalid(e.to_string()))?;
            let (target, slot) = if *path == Path::new(&root).join(GUI) {
                (program, &mut new_program)
            } else if *path == Path::new(&root).join(CLI) {
                (cli, &mut new_cli)
            } else {
                continue;
            };
            drop(path);
            *slot = Some(Staged::fill(target, entry, program)?);
        }
    }
    new_program
        .zip(new_cli)
        .ok_or_else(|| invalid("a program is missing".into()))
}

fn reported_version(cli: &Path) -> Result<String, String> {
    let mut attempts = 0;
    let output = loop {
        match platform::quiet_command(cli).arg("--version").output() {
            // Linux reports a busy file if another thread forked during the
            // write. The descriptor closes as soon as that child starts.
            Err(e) if platform::is_busy(&e) && attempts < 20 => {
                attempts += 1;
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            result => break result,
        }
    }
    .map_err(|e| format!("The update cannot run on this system: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "The update cannot run on this system: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    Ok(text.trim().trim_start_matches("pixiv-manager ").to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn latest(tag: &str) -> ApiRelease {
        let version = tag.trim_start_matches('v');
        let asset = |end| {
            let name = format!("pixiv-manager-{version}-{end}");
            ApiAsset {
                size: 5,
                digest: Some(format!("sha256:{}", "A".repeat(64))),
                browser_download_url: format!(
                    "https://github.com/{REPOSITORY}/releases/download/{tag}/{name}"
                ),
                name,
            }
        };
        ApiRelease {
            tag_name: tag.into(),
            html_url: "https://github.com/octo-kumo/pixiv-manager-rs/releases/latest".into(),
            assets: vec![asset("x86_64-linux.tar.gz"), asset("x86_64-windows.zip")],
        }
    }

    #[test]
    fn only_newer_verifiable_releases_are_offered() {
        let archive = "x86_64-linux.tar.gz";
        let offer = |tag, current| select(latest(tag), current, archive);
        assert_eq!(offer("v0.1.9", "0.1.9"), Ok(None));
        assert_eq!(offer("v0.1.9", "0.1.10"), Ok(None));
        let release = offer("v0.1.10", "0.1.9").unwrap().unwrap();
        assert_eq!(release.version, "0.1.10");
        assert_eq!(release.archive, "pixiv-manager-0.1.10-x86_64-linux.tar.gz");
        assert_eq!(release.sha256, "a".repeat(64));
        assert!(offer("nightly", "0.1.9").is_err());
        assert!(select(latest("v1.0.0"), "0.1.9", "riscv.tar.gz").is_err());

        let mut unsigned = latest("v1.0.0");
        unsigned.assets[0].digest = None;
        assert!(select(unsigned, "0.1.9", archive).is_err());
        let mut elsewhere = latest("v1.0.0");
        elsewhere.assets[0].browser_download_url = "https://example.com/a".into();
        assert!(select(elsewhere, "0.1.9", archive).is_err());
    }

    #[test]
    fn cargo_builds_are_never_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("release").join(GUI);
        assert!(!built_by_cargo(&program));
        fs::write(dir.path().join("CACHEDIR.TAG"), "").unwrap();
        assert!(built_by_cargo(&program));
    }

    #[cfg(unix)]
    mod install {
        use super::super::*;
        use std::os::unix::fs::PermissionsExt;

        fn script(version: &str) -> String {
            format!("#!/bin/sh\necho pixiv-manager {version}\n")
        }

        fn archive(dir: &Path, version: &str, reported: &str) -> PathBuf {
            let root = format!("pixiv-manager-{version}-x86_64-linux");
            let path = dir.join(format!("{root}.tar.gz"));
            let gz = flate2::write::GzEncoder::new(
                File::create(&path).unwrap(),
                flate2::Compression::fast(),
            );
            let mut tar = tar::Builder::new(gz);
            for (name, body) in [
                ("README.md", "docs".to_owned()),
                (GUI, "new desktop".to_owned()),
                (CLI, script(reported)),
            ] {
                let mut header = tar::Header::new_gnu();
                header.set_size(body.len() as u64);
                header.set_mode(0o755);
                tar.append_data(&mut header, format!("{root}/{name}"), body.as_bytes())
                    .unwrap();
            }
            tar.into_inner().unwrap().finish().unwrap();
            path
        }

        fn installed(dir: &Path) -> PathBuf {
            let program = dir.join(GUI);
            for (path, body) in [
                (program.clone(), "old desktop".to_owned()),
                (sibling_cli(&program), script("0.1.0")),
            ] {
                fs::write(&path, body).unwrap();
                fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            }
            program
        }

        fn names(dir: &Path) -> Vec<String> {
            let mut names: Vec<_> = fs::read_dir(dir)
                .unwrap()
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        }

        #[test]
        fn both_programs_are_replaced_and_nothing_is_left_behind() {
            let (home, downloads) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let program = installed(home.path());
            let archive = archive(downloads.path(), "0.2.0", "0.2.0");
            replace(&archive, "0.2.0", &program).unwrap();
            assert_eq!(fs::read_to_string(&program).unwrap(), "new desktop");
            assert_eq!(reported_version(&sibling_cli(&program)).unwrap(), "0.2.0");
            let mode = fs::metadata(&program).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o755);
            assert_eq!(names(home.path()), [GUI, CLI]);

            // A desktop installed on its own does not gain a CLI.
            fs::remove_file(sibling_cli(&program)).unwrap();
            replace(&archive, "0.2.0", &program).unwrap();
            assert_eq!(names(home.path()), [GUI]);
        }

        #[test]
        fn a_failed_update_keeps_the_installed_version() {
            let (home, downloads) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let program = installed(home.path());
            let intact = || {
                assert_eq!(fs::read_to_string(&program).unwrap(), "old desktop");
                assert_eq!(reported_version(&sibling_cli(&program)).unwrap(), "0.1.0");
                assert_eq!(names(home.path()), [GUI, CLI]);
            };
            let wrong = archive(downloads.path(), "0.2.0", "0.1.5");
            assert!(replace(&wrong, "0.2.0", &program).is_err());
            intact();

            let broken = downloads
                .path()
                .join("pixiv-manager-0.3.0-x86_64-linux.tar.gz");
            fs::write(&broken, "not an archive").unwrap();
            assert!(replace(&broken, "0.3.0", &program).is_err());
            intact();
        }

        #[test]
        fn a_second_failure_rolls_back_the_first_program() {
            let (home, downloads) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let program = installed(home.path());
            // A directory in the backup's place makes the desktop swap fail
            // after the CLI has been replaced.
            fs::create_dir(beside(&program, "old")).unwrap();
            let archive = archive(downloads.path(), "0.2.0", "0.2.0");
            assert!(replace(&archive, "0.2.0", &program).is_err());
            assert_eq!(fs::read_to_string(&program).unwrap(), "old desktop");
            assert_eq!(reported_version(&sibling_cli(&program)).unwrap(), "0.1.0");
        }
    }

    #[test]
    fn windows_archives_unpack_beside_the_programs() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pixiv-manager-0.2.0-x86_64-windows.zip");
        let mut zip = zip::ZipWriter::new(File::create(&path).unwrap());
        for name in ["pixiv-manager.exe", "pixiv-manager-cli.exe", "README.md"] {
            zip.start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(name.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
        let (program, cli) = (dir.path().join("app.exe"), dir.path().join("cli.exe"));
        fs::write(&program, "old").unwrap();
        let (new_program, new_cli) = unpack(&path, "0.2.0", &program, &cli).unwrap();
        assert_eq!(fs::read(&new_program.0).unwrap(), b"pixiv-manager.exe");
        assert_eq!(fs::read(&new_cli.0).unwrap(), b"pixiv-manager-cli.exe");
        assert_eq!(new_cli.0.extension().unwrap(), "exe");
    }
}
