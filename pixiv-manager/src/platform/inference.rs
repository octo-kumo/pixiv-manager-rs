//! Optional ONNX Runtime distributions. Selecting a backend never downloads
//! anything. Provider registration and model compatibility are checked by the
//! inference engine, not inferred from the name of a downloaded package.
mod catalog;
mod devices;
mod install;

use std::path::{Path, PathBuf};

use crate::intelligence::{Backend, Pack};
use crate::io::paths::AppPaths;
pub use catalog::PACKS;
use catalog::{bundle, Bundle};
pub use devices::detected;
pub use install::install;

pub fn title(pack: Pack) -> &'static str {
    match pack {
        Pack::Cpu if cfg!(target_os = "macos") => "ONNX Runtime · CPU + Core ML (macOS 13+)",
        Pack::Cpu => "ONNX Runtime · CPU",
        Pack::Cuda => "ONNX Runtime · NVIDIA (requires CUDA 12 + cuDNN 9)",
        Pack::CudaLibraries => {
            "CUDA 12 + cuDNN 9 · NVIDIA proprietary licenses apply (driver required)"
        }
        Pack::DirectMl => "ONNX Runtime · DirectML (DirectX 12)",
        Pack::OpenVino => "ONNX Runtime · Intel OpenVINO",
        Pack::MigraphX => "ONNX Runtime · AMD (requires ROCm + MIGraphX, glibc 2.34+)",
        Pack::CoreMl => "ONNX Runtime · Core ML",
        _ => "Not a runtime pack",
    }
}

pub fn size(pack: Pack) -> u64 {
    bundle(pack).map_or(0, |b| b.wheels.iter().map(|w| w.artifact.size).sum())
}

pub fn revision(pack: Pack) -> &'static str {
    bundle(pack).map_or("unsupported", |b| b.revision)
}

fn distribution(pack: Pack) -> Result<&'static Bundle, String> {
    bundle(pack).ok_or_else(|| format!(
        "No managed {} for {} {}. Set ORT_DYLIB_PATH to an absolute path to ONNX Runtime 1.23+ with the required provider.",
        title(pack), super::os_name(), super::arch()
    ))
}

impl Bundle {
    fn root(&self, paths: &AppPaths) -> PathBuf {
        paths.models_dir().join("runtimes").join(self.id)
    }

    fn dir(&self, paths: &AppPaths) -> PathBuf {
        // A new version can be installed even while the process has the old
        // DLL mapped. Never update an installation across ABI revisions.
        self.root(paths).join(self.revision)
    }

    fn main_library(&self) -> &'static str {
        self.wheels[0].files[0].name
    }

    fn complete(&self, dir: &Path) -> bool {
        self.wheels
            .iter()
            .flat_map(|w| w.files)
            .all(|f| f.present(dir))
    }
}

pub fn installed(paths: &AppPaths, pack: Pack) -> bool {
    bundle(pack).is_some_and(|b| b.complete(&b.dir(paths)))
}

pub fn uninstall(paths: &AppPaths, pack: Pack) -> Result<(), String> {
    let root = distribution(pack)?.root(paths);
    match std::fs::remove_dir_all(&root) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!(
            "Cannot remove {}: {e}. Close applications using this runtime and retry.",
            root.display()
        )),
    }
}

pub(crate) fn backends(backend: Backend) -> &'static [Backend] {
    match backend {
        Backend::Auto => detected(),
        Backend::Cpu => &[Backend::Cpu],
        Backend::Cuda => &[Backend::Cuda],
        Backend::DirectMl => &[Backend::DirectMl],
        Backend::OpenVino => &[Backend::OpenVino],
        Backend::MigraphX => &[Backend::MigraphX],
        Backend::CoreMl => &[Backend::CoreMl],
    }
}

fn runtime_pack(backend: Backend) -> Pack {
    match backend {
        Backend::Auto | Backend::Cpu => Pack::Cpu,
        Backend::Cuda => Pack::Cuda,
        Backend::DirectMl => Pack::DirectMl,
        Backend::OpenVino => Pack::OpenVino,
        Backend::MigraphX => Pack::MigraphX,
        // The macOS wheel includes both providers in one dylib.
        Backend::CoreMl if cfg!(target_os = "macos") => Pack::Cpu,
        Backend::CoreMl => Pack::CoreMl,
    }
}

fn system_library(path: PathBuf) -> Result<PathBuf, String> {
    if !path.is_absolute() || !path.is_file() {
        return Err(
            "ORT_DYLIB_PATH must name an existing ONNX Runtime library by absolute path".into(),
        );
    }
    path.canonicalize()
        .map_err(|e| format!("ORT_DYLIB_PATH: {e}"))
}

fn managed_library(paths: &AppPaths, backend: Backend) -> Result<PathBuf, String> {
    let lookup = |pack| {
        let b = bundle(pack)?;
        let dir = b.dir(paths);
        b.complete(&dir).then(|| dir.join(b.main_library()))
    };
    let chosen = backends(backend).iter().find_map(|&candidate| {
        let path = lookup(runtime_pack(candidate))?;
        (backend != Backend::Auto
            || (candidate == Backend::Cuda && installed(paths, Pack::CudaLibraries))
            || devices::prerequisites(candidate))
        .then_some(path)
    });
    // All managed accelerator builds also contain the CPU EP. If only such a
    // pack is present, CPU inference must not need a second download.
    let path = chosen.or_else(|| {
        if matches!(backend, Backend::Auto | Backend::Cpu) {
            PACKS
                .iter()
                .copied()
                .filter(|pack| !matches!(pack, Pack::Cpu | Pack::CudaLibraries))
                .find_map(lookup)
        } else {
            None
        }
    });
    if let Some(path) = path {
        return path
            .canonicalize()
            .map_err(|e| format!("{}: {e}", path.display()));
    }
    let pack = runtime_pack(backend);
    distribution(pack)?;
    Err(format!("Install or repair {} or set ORT_DYLIB_PATH to an absolute path to a compatible ONNX Runtime 1.23+ library.", title(pack)))
}

pub fn runtime_path(paths: &AppPaths, backend: Backend) -> Result<PathBuf, String> {
    if let Some(path) = std::env::var_os("ORT_DYLIB_PATH") {
        return system_library(path.into());
    }
    managed_library(paths, backend)
}

/// Called once under the engine's process-wide initialization lock. Check all
/// native payloads before loading any of them, even if the sizes still match.
pub(crate) fn prepare(paths: &AppPaths, path: &Path, requested: Backend) -> Result<(), String> {
    if let Some(system) = std::env::var_os("ORT_DYLIB_PATH") {
        if system_library(system.into())? == path {
            return Ok(());
        }
        return Err("ORT_DYLIB_PATH changed during runtime initialization".into());
    }
    let (pack, spec) = PACKS
        .iter()
        .find_map(|&pack| {
            let spec = bundle(pack)?;
            if pack == Pack::CudaLibraries || path.file_name()? != spec.main_library() {
                return None;
            }
            (spec.dir(paths).canonicalize().ok()? == path.parent()?).then_some((pack, spec))
        })
        .ok_or("Cannot identify the managed ONNX Runtime library")?;
    let dir = path.parent().ok_or("Invalid library path")?;
    install::verify(spec, dir)?;
    match pack {
        Pack::Cuda if requested != Backend::Cpu && installed(paths, Pack::CudaLibraries) => {
            let deps = distribution(Pack::CudaLibraries)?;
            let dir = deps.dir(paths).canonicalize().map_err(|e| e.to_string())?;
            install::verify(deps, &dir)?;
            let names = deps.wheels.iter().flat_map(|w| w.files).map(|f| f.name);
            devices::preload(&dir, names)
        }
        #[cfg(windows)]
        Pack::DirectMl => devices::preload(dir, ["DirectML.dll"]),
        #[cfg(windows)]
        Pack::OpenVino => devices::preload(
            dir,
            ["tbb12.dll", "openvino.dll", "openvino_onnx_frontend.dll"],
        ),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::{self, File};

    #[test]
    fn override_must_be_absolute_and_not_a_directory() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("library");
        File::create(&path).unwrap();
        assert!(system_library(PathBuf::from("library")).is_err());
        assert!(system_library(dir.path().into()).is_err());
        assert_eq!(
            system_library(path.clone()).unwrap(),
            path.canonicalize().unwrap()
        );
    }

    #[test]
    fn partial_runtime_is_not_selectable_and_wrong_provider_never_falls_back() {
        let Some(cpu) = bundle(Pack::Cpu) else { return };
        let root = tempfile::tempdir().unwrap();
        let paths = AppPaths::rooted(root.path().into());
        let dir = cpu.dir(&paths);
        fs::create_dir_all(&dir).unwrap();
        for f in cpu.wheels.iter().flat_map(|w| w.files) {
            assert!(managed_library(&paths, Backend::Cpu).is_err());
            File::create(dir.join(f.name))
                .unwrap()
                .set_len(f.size)
                .unwrap();
        }
        assert_eq!(
            managed_library(&paths, Backend::Cpu).unwrap(),
            dir.join(cpu.main_library()).canonicalize().unwrap()
        );
        assert!(managed_library(&paths, Backend::Cuda).is_err());
        assert!(install::verify(cpu, &dir).is_err());
        uninstall(&paths, Pack::Cpu).unwrap();
        assert!(!installed(&paths, Pack::Cpu));
    }
}
