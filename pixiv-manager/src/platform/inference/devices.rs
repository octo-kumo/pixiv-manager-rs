use crate::intelligence::Backend;
use std::path::Path;
use std::sync::OnceLock;

/// Cached hardware hints, independent of installed packs. A visible adapter
/// isn't proof an EP works: the engine still probes and registers the actual
/// provider and falls back if session creation fails in Auto mode.
pub fn detected() -> &'static [Backend] {
    static DEVICES: OnceLock<Vec<Backend>> = OnceLock::new();
    DEVICES.get_or_init(|| {
        let mut candidates = Vec::with_capacity(4);
        #[cfg(target_os = "linux")]
        {
            if Path::new("/dev/nvidiactl").exists() {
                candidates.push(Backend::Cuda);
            }
            if Path::new("/dev/kfd").exists() {
                candidates.push(Backend::MigraphX);
            }
            let intel_gpu = std::fs::read_dir("/sys/class/drm").is_ok_and(|mut devices| {
                devices.any(|device| {
                    device.is_ok_and(|entry| {
                        entry.file_name().as_encoded_bytes().starts_with(b"renderD")
                            && std::fs::read_to_string(entry.path().join("device/vendor"))
                                .is_ok_and(|id| id.trim() == "0x8086")
                    })
                })
            });
            if intel_gpu {
                candidates.push(Backend::OpenVino);
            }
        }
        #[cfg(windows)]
        windows_adapters(&mut candidates);
        #[cfg(target_os = "macos")]
        candidates.push(Backend::CoreMl);
        candidates.push(Backend::Cpu);
        candidates
    })
}

#[cfg(windows)]
fn windows_adapters(candidates: &mut Vec<Backend>) {
    use windows_sys::Win32::Graphics::Gdi::{EnumDisplayDevicesW, DISPLAY_DEVICEW};
    let mut nvidia = false;
    let mut intel = false;
    let mut graphics = false;
    for index in 0.. {
        let mut adapter = DISPLAY_DEVICEW {
            cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32,
            ..Default::default()
        };
        // SAFETY: null requests adapters rather than monitors. The output
        // structure has its documented size and is writable for this call.
        if unsafe { EnumDisplayDevicesW(std::ptr::null(), index, &mut adapter, 0) } == 0 {
            break;
        }
        let id = String::from_utf16_lossy(&adapter.DeviceID);
        nvidia |= id.contains("VEN_10DE");
        intel |= id.contains("VEN_8086");
        graphics |= id.starts_with("PCI\\");
    }
    if nvidia {
        candidates.push(Backend::Cuda);
    }
    if graphics {
        candidates.push(Backend::DirectMl);
    }
    if intel {
        candidates.push(Backend::OpenVino);
    }
}

/// Prefer another installed accelerator over a CUDA/MIGraphX build whose
/// external libraries aren't on the loader path. Never block explicit device
/// selection based on these hints; the loader gives the authoritative error.
pub(super) fn prerequisites(backend: Backend) -> bool {
    match backend {
        #[cfg(target_os = "linux")]
        Backend::Cuda => linux_libraries(&[
            "libcudart.so.12",
            "libcudnn.so.9",
            "libcublasLt.so.12",
            "libcublas.so.12",
            "libcurand.so.10",
            "libcufft.so.11",
        ]),
        #[cfg(target_os = "linux")]
        Backend::MigraphX => linux_libraries(&["libamdhip64.so.7", "libmigraphx_c.so.3"]),
        #[cfg(windows)]
        Backend::Cuda => std::env::var_os("PATH").is_some_and(|search| {
            [
                "cudart64_12.dll",
                "cudnn64_9.dll",
                "cublasLt64_12.dll",
                "cublas64_12.dll",
                "cufft64_11.dll",
            ]
            .iter()
            .all(|name| {
                std::env::split_paths(&search)
                    .any(|dir| dir.is_absolute() && dir.join(name).is_file())
            })
        }),
        _ => true,
    }
}

#[cfg(target_os = "linux")]
fn linux_libraries(names: &[&str]) -> bool {
    names.iter().all(|&soname| {
        // SAFETY: use only known vendor SONAMEs, with the same system loader
        // search path as the provider. No symbols outlive this probe.
        unsafe { libloading::Library::new(soname) }.is_ok()
    })
}

// Pin libraries for ORT's lifetime. Neither CUDA's dlopen calls nor normal
// Windows DLL lookup reliably search an arbitrary application data directory.
// Don't modify PATH, LD_LIBRARY_PATH or the process-wide DLL search policy.
pub(super) fn preload(
    dir: &Path,
    names: impl IntoIterator<Item = &'static str>,
) -> Result<(), String> {
    use libloading::Library;
    use std::sync::Mutex;
    static DEPENDENCIES: Mutex<Vec<Library>> = Mutex::new(Vec::new());
    let mut libraries = Vec::new();
    for name in names {
        let path = dir.join(name);
        // SAFETY: the caller verified all files against the pinned hashes
        // before loading any code. On Windows restrict indirect dependencies
        // to their own directory and System32, not the working directory.
        #[cfg(windows)]
        let library = unsafe {
            use libloading::os::windows::{
                self, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32,
            };
            windows::Library::load_with_flags(
                path.as_path(),
                LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
            .map(Library::from)
        };
        #[cfg(not(windows))]
        let library = unsafe { Library::new(path.as_path()) };
        let library = library.map_err(|e| {
            format!(
                "Cannot load {}: {e}. Check the GPU driver and system runtime dependencies.",
                path.display()
            )
        })?;
        libraries.push(library);
    }
    *DEPENDENCIES
        .lock()
        .map_err(|_| "Restart after a failed runtime initialization")? = libraries;
    Ok(())
}
