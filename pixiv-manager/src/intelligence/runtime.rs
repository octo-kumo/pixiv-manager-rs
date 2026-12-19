//! Local inference only. Never fetch weights, tokenizers or runtime libraries here.
mod backend;
mod pixels;
mod tags;
mod text;

use super::{models, Backend, Pack, Tag};
use crate::io::paths::AppPaths;
use backend::Runtime;
use half::f16;
use image::DynamicImage;
use ort::{
    session::{HasSelectedOutputs, OutputSelector, RunOptions, Session, SessionInputValue},
    value::{DynValue, TensorElementType, TensorRef},
};
use rayon::prelude::*;
use std::borrow::Cow;
use tags::Vocabulary;

pub(super) struct Prepared {
    shape: [usize; 4],
    channels: Vec<f32>,
}
pub(super) fn prepare(pack: Pack, image: &DynamicImage) -> Result<Prepared, String> {
    let mut pixels = pixels::Pixels::default();
    let shape = pixels.prepare(pack, image)?;
    Ok(Prepared {
        shape,
        channels: pixels.channels,
    })
}

use text::Encoder;

pub enum Prediction {
    Tags(Vec<Tag>),
    Vector(Vec<f32>),
}

// Exactly one image or distance graph. Queries can alternate between one
// SigLIP text tower and E5; keep that pair warm only during text retrieval.
pub struct Engine {
    paths: AppPaths,
    runtime: Runtime,
    batches: std::collections::HashMap<Pack, Tuning>,
    analysis: Option<Graph>,
    siglip: Option<Encoder>,
    keywords: Option<Encoder>,
    pixels: pixels::Pixels,
    haruka: Option<Vocabulary>,
    pixai: Option<Vocabulary>,
}

struct Graph {
    pack: Pack,
    file: &'static str,
    session: Session,
    output: &'static str,
    options: RunOptions<HasSelectedOutputs>,
}

impl Graph {
    fn open(
        runtime: &mut Runtime,
        paths: &AppPaths,
        pack: Pack,
        file: &'static str,
        output: &'static str,
    ) -> Result<Self, String> {
        if !models::installed(paths, pack) {
            return Err(format!(
                "Install or repair {} before inference",
                models::title(pack)
            ));
        }
        let session = runtime
            .session(&models::file(paths, pack, file))
            .map_err(|e| format!("Could not load {pack:?}/{file}: {e}"))?;
        let inputs: &[&str] = match (pack, file) {
            (Pack::E5, _) => &["input_ids", "attention_mask"],
            (_, "text.onnx") => &["input_ids"],
            (_, "vision.onnx") => &["pixel_values"],
            _ => &["input"],
        };
        if !session
            .inputs()
            .iter()
            .map(|input| input.name())
            .eq(inputs.iter().copied())
            || !session.outputs().iter().any(|v| v.name() == output)
        {
            return Err(format!("Unexpected inputs or outputs for {pack:?}/{file}"));
        }
        // Do not copy the full hidden state back from the accelerator when
        // only the SigLIP pooler output is used.
        let options = RunOptions::new()
            .map_err(|e| e.to_string())?
            .with_outputs(OutputSelector::no_default().with(output));
        Ok(Self {
            pack,
            file,
            session,
            output,
            options,
        })
    }

    fn run<const N: usize>(
        &mut self,
        inputs: [SessionInputValue<'_>; N],
    ) -> Result<DynValue, String> {
        let mut outputs = self
            .session
            .run_with_options(inputs, &self.options)
            .map_err(|e| format!("{:?}/{} inference failed: {e}", self.pack, self.file))?;
        outputs
            .remove(self.output)
            .ok_or_else(|| format!("Missing {} output", self.output))
    }
}

fn floats<'a>(output: &'a DynValue, shape: &[i64]) -> Result<Cow<'a, [f32]>, String> {
    let dtype = output.dtype();
    if dtype.tensor_shape().map(|s| &s[..]) != Some(shape) {
        return Err(format!("Expected tensor shape {shape:?}, got {dtype:?}"));
    }
    match dtype.tensor_type() {
        Some(TensorElementType::Float32) => {
            let (_, values) = output
                .try_extract_tensor::<f32>()
                .map_err(|e| e.to_string())?;
            Ok(Cow::Borrowed(values))
        }
        Some(TensorElementType::Float16) => {
            let (_, values) = output
                .try_extract_tensor::<f16>()
                .map_err(|e| e.to_string())?;
            Ok(Cow::Owned(values.iter().map(|v| v.to_f32()).collect()))
        }
        _ => Err(format!("Expected float tensor, got {dtype:?}")),
    }
}

const CCIP_WIDTH: usize = 768;

pub(super) fn valid_identity(vector: &[f32]) -> bool {
    vector.len() == CCIP_WIDTH
        && vector.iter().all(|x| x.is_finite())
        && vector.iter().any(|&x| x != 0.0)
}

fn normalize(mut vector: Vec<f32>) -> Result<Vec<f32>, String> {
    let norm = vector.iter().map(|x| x * x).sum::<f32>().sqrt();
    if !norm.is_finite() || norm == 0.0 {
        return Err("Model produced a non-finite or empty embedding".into());
    }
    for v in &mut vector {
        *v /= norm;
    }
    Ok(vector)
}

/// Latency/throughput feedback belongs to one loaded device. A hard
/// allocation failure reduces the cap for the remainder of this session.
#[derive(Default)]
struct Tuning {
    next: usize,
    ceiling: Option<usize>,
    best_rate: f64,
    best: usize,
    samples: u32,
}

static INTERACTIVE_UNTIL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
fn now_ms() -> u64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_millis() as u64
}
pub fn interacting() {
    INTERACTIVE_UNTIL.store(now_ms() + 350, std::sync::atomic::Ordering::Relaxed);
}
fn interactive() -> bool {
    now_ms() < INTERACTIVE_UNTIL.load(std::sync::atomic::Ordering::Relaxed)
}
impl Engine {
    pub(super) fn batch_size(&self, pack: Pack) -> usize {
        let default = if pack == Pack::Pixai { 2 } else { 8 };
        let n = self
            .batches
            .get(&pack)
            .map(|t| t.next)
            .filter(|n| *n != 0)
            .unwrap_or(default);
        if interactive() {
            n.min(2)
        } else {
            n
        }
    }
    fn tune(&mut self, pack: Pack, n: usize, elapsed: f64, failed: bool) {
        let limit = match (self.backend(), pack) {
            (_, Pack::Pixai) => 4,
            (Backend::Cpu, _) => 8,
            (_, Pack::Large | Pack::Haruka) => 16,
            _ => 32,
        };
        let target = self.batch_size(pack);
        let state = self.batches.entry(pack).or_default();
        if failed {
            state.next = (n / 2).max(1);
            state.ceiling = Some(state.next);
            state.best_rate = 0.;
            state.samples = 0;
            return;
        }
        if n != target || interactive() {
            return;
        }
        let rate = n as f64 / elapsed.max(1e-6);
        state.samples += 1;
        if rate > state.best_rate {
            state.best_rate = rate;
            state.best = n;
        }
        let max = state.ceiling.unwrap_or(limit).min(limit);
        state.next = if elapsed > 0.3 && n > 1 {
            n / 2
        } else if state.samples % 3 == 0 && n < max && rate >= state.best_rate * 0.9 {
            (n * 2).min(max)
        } else if rate < state.best_rate * 0.8 {
            state.best.min(max)
        } else {
            n
        };
    }
}
impl Engine {
    pub fn new(paths: &AppPaths, backend: Backend) -> Result<Self, String> {
        Ok(Self {
            paths: paths.clone(),
            batches: Default::default(),
            runtime: Runtime::new(paths, backend)?,
            analysis: None,
            siglip: None,
            keywords: None,
            pixels: pixels::Pixels::default(),
            haruka: None,
            pixai: None,
        })
    }

    pub fn backend(&self) -> Backend {
        self.runtime.backend()
    }

    fn analyze(
        &mut self,
        pack: Pack,
        file: &'static str,
        output: &'static str,
    ) -> Result<(&mut Graph, &mut pixels::Pixels), String> {
        if self
            .analysis
            .as_ref()
            .map_or(true, |g| g.pack != pack || g.file != file)
        {
            // Drop old weights before creating the next session, including on errors.
            self.analysis = None;
            self.siglip = None;
            self.keywords = None;
            self.analysis = Some(Graph::open(
                &mut self.runtime,
                &self.paths,
                pack,
                file,
                output,
            )?);
        }
        Ok((self.analysis.as_mut().unwrap(), &mut self.pixels))
    }

    pub(super) fn loaded_image(&self) -> Option<Pack> {
        self.analysis
            .as_ref()
            .filter(|g| g.file != "distance.onnx")
            .map(|g| g.pack)
    }

    pub(super) fn warm_image(&mut self, pack: Pack) -> Result<(), String> {
        self.image_graph(pack).map(|_| ())
    }

    fn image_graph(&mut self, pack: Pack) -> Result<&mut Graph, String> {
        let (file, output) = match pack {
            Pack::Haruka => ("model.onnx", "logits"),
            Pack::Pixai => ("model.onnx", "prediction"),
            Pack::Ccip => ("model.onnx", "output"),
            Pack::Compact | Pack::Base | Pack::Large => ("vision.onnx", "pooler_output"),
            _ => return Err(format!("{pack:?} is not an image model")),
        };

        self.analyze(pack, file, output).map(|(graph, _)| graph)
    }

    pub fn image(&mut self, pack: Pack, image: &DynamicImage) -> Result<Prediction, String> {
        self.images(pack, &[prepare(pack, image)?])?
            .pop()
            .ok_or_else(|| "No prediction".into())
    }

    pub(super) fn images(
        &mut self,
        pack: Pack,
        batch: &[Prepared],
    ) -> Result<Vec<Prediction>, String> {
        if batch.is_empty() {
            return Ok(vec![]);
        }
        let graph = self.image_graph(pack)?;
        let declared = graph.session.inputs()[0]
            .dtype()
            .tensor_shape()
            .and_then(|s| s.first().copied())
            .ok_or("Image input missing batch axis")?;
        let fixed = usize::try_from(declared).ok().filter(|n| *n > 0);
        if fixed.is_some_and(|n| n > 64) {
            return Err("Fixed batch exceeds memory budget".into());
        }
        let mut size = fixed.unwrap_or(batch.len());
        let mut output = Vec::with_capacity(batch.len());
        while output.len() < batch.len() {
            let remaining = &batch[output.len()..];
            let chunk = &remaining[..size.min(remaining.len())];
            let start = std::time::Instant::now();
            match self.predict_batch(pack, chunk, fixed.unwrap_or(chunk.len())) {
                Ok(rows) => {
                    if fixed.is_none() {
                        self.tune(pack, chunk.len(), start.elapsed().as_secs_f64(), false);
                    }
                    output.extend(rows)
                }
                Err(e) if fixed.is_none() && chunk.len() > 1 => {
                    size = chunk.len() / 2;
                    self.tune(pack, chunk.len(), 0., true);
                    log::warn!("Retrying {pack:?} with batch {size}: {e}");
                }
                Err(e) => return Err(e),
            }
        }
        Ok(output)
    }

    fn predict_batch(
        &mut self,
        pack: Pack,
        batch: &[Prepared],
        n: usize,
    ) -> Result<Vec<Prediction>, String> {
        let graph = self.analysis.as_mut().ok_or("Model not loaded")?;
        let pixels = &mut self.pixels;
        let mut shape = batch[0].shape;
        shape[0] = n;
        pixels.channels.clear();
        // Fixed-size exports require a full final tensor. Discard padded output rows.
        for i in 0..n {
            let item = &batch[i.min(batch.len() - 1)];
            if item.shape != batch[0].shape {
                return Err("Incompatible image tensors".into());
            }
            pixels.channels.extend_from_slice(&item.channels);
        }
        // The SO400M FP16 export may cast at the graph boundary, so use the
        // actual input type rather than inferring it from the weights.
        let result = if graph.session.inputs()[0].dtype().tensor_type()
            == Some(TensorElementType::Float16)
        {
            let data: Vec<_> = pixels.channels.iter().copied().map(f16::from_f32).collect();
            let tensor =
                TensorRef::from_array_view((shape, data.as_slice())).map_err(|e| e.to_string())?;
            graph.run(ort::inputs![tensor])?
        } else {
            let tensor = TensorRef::from_array_view((shape, pixels.channels.as_slice()))
                .map_err(|e| e.to_string())?;
            graph.run(ort::inputs![tensor])?
        };
        if matches!(pack, Pack::Haruka | Pack::Pixai) {
            let cache = if pack == Pack::Haruka {
                &mut self.haruka
            } else {
                &mut self.pixai
            };
            let vocab = Vocabulary::load(cache, &self.paths, pack)?;
            let scores = floats(&result, &[n as i64, vocab.width as i64])?;
            return scores[..batch.len() * vocab.width]
                .par_chunks_exact(vocab.width)
                .map(|row| {
                    vocab
                        .decode(row, pack == Pack::Haruka)
                        .map(Prediction::Tags)
                })
                .collect();
        }
        let width = if pack == Pack::Large { 1152 } else { 768 };
        let vectors = floats(&result, &[n as i64, width as i64])?;
        vectors[..batch.len() * width]
            .par_chunks_exact(width)
            .map(|v| {
                if pack == Pack::Ccip {
                    if !valid_identity(v) {
                        return Err("Invalid CCIP features".into());
                    }
                    Ok(Prediction::Vector(v.to_vec()))
                } else {
                    normalize(v.to_vec()).map(Prediction::Vector)
                }
            })
            .collect()
    }

    pub fn merge_tags(&mut self, haruka: &[Tag], pixai: &[Tag]) -> Result<Vec<Tag>, String> {
        let a = Vocabulary::load(&mut self.haruka, &self.paths, Pack::Haruka)?;
        let b = Vocabulary::load(&mut self.pixai, &self.paths, Pack::Pixai)?;
        Ok(tags::blend(a, b, haruka, pixai))
    }

    pub fn text(&mut self, pack: Pack, text: &str) -> Result<Vec<f32>, String> {
        let slot = match pack {
            Pack::Compact | Pack::Base | Pack::Large => &mut self.siglip,
            Pack::E5 => &mut self.keywords,
            _ => return Err(format!("{pack:?} is not a text model")),
        };
        if self.analysis.take().is_some() {
            self.pixels = pixels::Pixels::default();
        }
        if slot
            .as_ref()
            .map_or(true, |encoder| encoder.graph.pack != pack)
        {
            *slot = None;
            *slot = Some(Encoder::open(&mut self.runtime, &self.paths, pack)?);
        }
        slot.as_mut().unwrap().encode(text)
    }

    pub fn distances(&mut self, vectors: &[&[f32]]) -> Result<Vec<f32>, String> {
        let n = vectors.len();
        if n == 0 {
            return Ok(Vec::new());
        }
        let mut data = Vec::with_capacity(n * CCIP_WIDTH);
        for v in vectors {
            if !valid_identity(v) {
                return Err(
                    "Invalid CCIP distance input; expected 768 finite features per image".into(),
                );
            }
            data.extend_from_slice(v);
        }
        let (graph, _) = self.analyze(Pack::Ccip, "distance.onnx", "output")?;
        let tensor = TensorRef::from_array_view(([n, CCIP_WIDTH], data.as_slice()))
            .map_err(|e| e.to_string())?;
        let result = graph.run(ort::inputs![tensor])?;
        let distances = floats(&result, &[n as i64, n as i64])?;
        if !distances.iter().all(|x| x.is_finite()) {
            return Err("CCIP returned non-finite distances".into());
        }
        Ok(distances.into_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each fixture is an opset 17 Flatten graph from [N,3,16,16] to
    /// [N,768], with a symbolic batch axis or fixed N=4. No model weights.
    #[test]
    #[ignore = "requires ORT_DYLIB_PATH pointing to ONNX Runtime 1.23+"]
    fn dynamic_and_padded_batches_match_single_image_results() {
        let root = tempfile::tempdir().unwrap();
        let paths = AppPaths::rooted(root.path().into());
        let mut engine = Engine::new(&paths, Backend::Cpu).unwrap();
        let batch: Vec<_> = (0..7)
            .map(|i| Prepared {
                shape: [1, 3, 16, 16],
                channels: (0..768).map(|j| ((i * 79 + j) % 101) as f32).collect(),
            })
            .collect();
        for name in ["dynamic", "fixed"] {
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join(format!("tests/fixtures/{name}.onnx"));
            let session = engine.runtime.session(&path).unwrap();
            let output = "pooler_output";
            let options = RunOptions::new()
                .unwrap()
                .with_outputs(OutputSelector::no_default().with(output));
            engine.analysis = Some(Graph {
                pack: Pack::Base,
                file: "vision.onnx",
                session,
                output,
                options,
            });
            let predictions = engine.images(Pack::Base, &batch).unwrap();
            assert_eq!(predictions.len(), batch.len());
            for (p, input) in predictions.into_iter().zip(&batch) {
                let one = engine
                    .images(Pack::Base, std::slice::from_ref(input))
                    .unwrap()
                    .pop()
                    .unwrap();
                let (Prediction::Vector(a), Prediction::Vector(b)) = (p, one) else {
                    panic!("Expected vectors")
                };
                assert_eq!(a.len(), 768);
                assert!(a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-6));
            }
        }
    }
}

#[cfg(test)]
mod throughput {
    use super::*;

    // Use the pack's actual vision tower without requiring its unrelated text tower.
    #[test]
    #[ignore = "requires ORT_DYLIB_PATH, CUDA and PIXIV_MANAGER_SIGLIP_VISION"]
    fn cuda_siglip_throughput() {
        let root = tempfile::tempdir().unwrap();
        let paths = AppPaths::rooted(root.path().into());
        let mut engine = Engine::new(&paths, Backend::Cuda).unwrap();
        let path =
            std::path::PathBuf::from(std::env::var_os("PIXIV_MANAGER_SIGLIP_VISION").unwrap());
        let session = engine.runtime.session(&path).unwrap();
        assert_eq!(engine.backend(), Backend::Cuda);
        let output = "pooler_output";
        let options = RunOptions::new()
            .unwrap()
            .with_outputs(OutputSelector::no_default().with(output));
        engine.analysis = Some(Graph {
            pack: Pack::Base,
            file: "vision.onnx",
            session,
            output,
            options,
        });
        let batch: Vec<_> = (0..128)
            .map(|i| Prepared {
                shape: [1, 3, 224, 224],
                channels: (0..3 * 224 * 224)
                    .map(|j| ((j * 31 + i * 17) % 255) as f32 / 127.5 - 1.)
                    .collect(),
            })
            .collect();
        let mut reference = Vec::new();
        for size in [1, 4, 8, 16, 32] {
            engine.images(Pack::Base, &batch[..size]).unwrap();
            let start = std::time::Instant::now();
            let mut all = Vec::new();
            for chunk in batch.chunks(size) {
                all.extend(engine.images(Pack::Base, chunk).unwrap());
            }
            let rate = batch.len() as f64 / start.elapsed().as_secs_f64();
            eprintln!("SigLIP Base CUDA · batch {size} · {rate:.1} images/s");
            if size == 1 {
                reference = all;
                continue;
            }
            for (expected, actual) in reference.iter().zip(all) {
                let (Prediction::Vector(a), Prediction::Vector(b)) = (expected, actual) else {
                    panic!()
                };
                let cosine: f32 = a.iter().zip(b).map(|(x, y)| x * y).sum();
                assert!(cosine > 0.99999, "{cosine}");
            }
        }
    }
}
