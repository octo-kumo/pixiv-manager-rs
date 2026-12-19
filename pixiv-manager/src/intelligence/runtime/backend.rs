use super::{AppPaths, Backend};
use crate::platform::inference;
use ort::{
    environment::Environment,
    ep::{self, ExecutionProvider},
    session::{builder::SessionBuilder, Session},
};
use std::{
    path::{Path, PathBuf},
    sync::Mutex,
};

// ort binds the first successfully loaded library for the lifetime of the process.
// Subsequent init_from calls silently ignore a different path.
struct LoadedLibrary {
    path: PathBuf,
    cpu_only: bool,
    // ort allows only one environment per process, even after all jobs end.
    // Keep it alive and share its handle across indexing and search.
    environment: Option<Environment>,
}

static LIBRARY: Mutex<Option<LoadedLibrary>> = Mutex::new(None);

fn initialize(paths: &AppPaths, requested: Backend) -> Result<Environment, String> {
    let mut library = LIBRARY
        .lock()
        .map_err(|_| "Restart after a runtime initialization failure")?;
    let loaded = if let Some(loaded) = library.as_mut() {
        // Every supported runtime includes the CPU provider. Auto can probe the
        // loaded library, even if a different package has since been installed.
        if !matches!(requested, Backend::Cpu | Backend::Auto)
            && inference::runtime_path(paths, requested)? != loaded.path
        {
            return Err(format!(
                "Restart the application to switch ONNX Runtime libraries for {requested:?}"
            ));
        }
        // An explicit CPU session can use the CUDA build without preloading
        // its optional native dependencies. Prepare those once on first use.
        if loaded.cpu_only
            && inference::backends(requested).contains(&Backend::Cuda)
            && ep::CUDA::is_available().map_err(|e| e.to_string())?
        {
            inference::prepare(paths, &loaded.path, requested)?;
            loaded.cpu_only = false;
        }
        loaded
    } else {
        let load = |path: &Path, requested| {
            inference::prepare(paths, path, requested)?;
            ort::init_from(path).map(|_| ()).map_err(|e| e.to_string())
        };
        let mut path = inference::runtime_path(paths, requested)?;
        let mut cpu_only = requested == Backend::Cpu;
        if let Err(error) = load(&path, requested) {
            if requested != Backend::Auto {
                return Err(error);
            }
            let cpu = inference::runtime_path(paths, Backend::Cpu)?;
            if cpu == path {
                return Err(error);
            }
            log::warn!("Couldn't load automatic runtime ({error}); using CPU");
            load(&cpu, Backend::Cpu)?;
            path = cpu;
            cpu_only = true;
        }
        library.insert(LoadedLibrary {
            path,
            cpu_only,
            environment: None,
        })
    };
    if let Some(environment) = &loaded.environment {
        return Ok(environment.clone());
    }
    let environment = ort::init()
        .with_telemetry(false)
        .build()
        .map_err(|e| e.to_string())?;
    loaded.environment = Some(environment.clone());
    Ok(environment)
}

fn register<E: ExecutionProvider>(builder: &mut SessionBuilder, provider: E) -> Result<(), String> {
    if !E::is_available().map_err(|e| e.to_string())? {
        return Err(format!("ONNX Runtime does not include {}", E::NAME));
    }
    // Availability only checks compile-time support, not drivers or dependencies.
    provider.register(builder).map_err(|e| e.to_string())
}

fn builder(environment: &Environment, backend: Backend) -> Result<SessionBuilder, String> {
    let threads = if backend == Backend::Cpu {
        std::thread::available_parallelism().map_or(1, |n| n.get().min(8))
    } else {
        1
    };
    let mut builder = Session::builder(environment)
        .map_err(|e| e.to_string())?
        .with_intra_threads(threads)
        .map_err(|e| e.to_string())?
        .with_intra_op_spinning(false)
        .map_err(|e| e.to_string())?;
    match backend {
        Backend::Cpu => {
            // ORT 1.24's CPU FP16 cast pass loses a LayerNorm input when
            // this fusion is applied to SigLIP 2 SO400M. Keep other fusions.
            builder = builder
                .with_disabled_optimizers("SimplifiedLayerNormFusion")
                .map_err(|e| e.to_string())?;
        }
        Backend::Cuda => register(
            &mut builder,
            ep::CUDA::default()
                .with_tf32(false)
                .with_conv_algorithm_search(ep::cuda::ConvAlgorithmSearch::Heuristic),
        )?,
        Backend::DirectMl => {
            builder = builder
                .with_memory_pattern(false)
                .map_err(|e| e.to_string())?
                .with_parallel_execution(false)
                .map_err(|e| e.to_string())?;
            register(&mut builder, ep::DirectML::default())?;
        }
        Backend::CoreMl => register(&mut builder, ep::CoreML::default())?,
        Backend::OpenVino => register(
            &mut builder,
            ep::OpenVINO::default().with_device_type("GPU"),
        )?,
        Backend::MigraphX => register(&mut builder, ep::MIGraphX::default())?,
        Backend::Auto => return Err("Auto is not an execution provider".into()),
    }
    Ok(builder)
}

fn explain(backend: Backend, error: String) -> String {
    let hint = match backend {
        Backend::Cuda => "Check the NVIDIA driver and install the CUDA libraries pack, or provide CUDA 12.x and cuDNN 9 on the library search path.",
        Backend::OpenVino => "Check the Intel GPU driver and repair the OpenVINO runtime pack.",
        Backend::MigraphX => "Check the AMD GPU driver and make ROCm and MIGraphX available on the library search path.",
        Backend::DirectMl | Backend::CoreMl => "Check the device and its drivers.",
        _ => "Check the ONNX Runtime installation.",
    };
    format!("{backend:?}: {error}. {hint}")
}

pub(super) struct Runtime {
    environment: Environment,
    candidates: &'static [Backend],
}

impl Runtime {
    pub(super) fn new(paths: &AppPaths, requested: Backend) -> Result<Self, String> {
        let environment = initialize(paths, requested).map_err(|e| explain(requested, e))?;
        let mut runtime = Self {
            environment,
            candidates: inference::backends(requested),
        };
        runtime.select(|_| Ok(()))?;
        Ok(runtime)
    }

    pub(super) fn backend(&self) -> Backend {
        self.candidates[0]
    }

    // Explicit selection supplies exactly one candidate. In Auto, a device
    // can pass registration but fail when ORT actually creates the session.
    fn select<T>(
        &mut self,
        open: impl Fn(SessionBuilder) -> Result<T, String>,
    ) -> Result<T, String> {
        while let Some((&candidate, rest)) = self.candidates.split_first() {
            match builder(&self.environment, candidate).and_then(&open) {
                Ok(value) => return Ok(value),
                Err(error) if rest.is_empty() => return Err(explain(candidate, error)),
                Err(error) => {
                    log::info!("Skipping {candidate:?}: {error}");
                    self.candidates = rest;
                }
            }
        }
        Err("No supported inference backend on this platform".into())
    }

    pub(super) fn session(&mut self, path: &Path) -> Result<Session, String> {
        self.select(|mut builder| builder.commit_from_file(path).map_err(|e| e.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires ORT_DYLIB_PATH pointing to ONNX Runtime 1.23+"]
    fn resume_after_dropping_runtime_and_open_cpu_query() {
        let root = tempfile::tempdir().unwrap();
        let paths = AppPaths::rooted(root.path().into());
        let backend = Runtime::new(&paths, Backend::Auto).unwrap().backend();
        eprintln!("Resuming with {backend:?}");
        let resumed = Runtime::new(&paths, backend).unwrap();
        let query = Runtime::new(&paths, Backend::Cpu).unwrap();
        assert_eq!(resumed.backend(), backend);
        assert_eq!(query.backend(), Backend::Cpu);
    }
}
