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
use std::borrow::Cow;
use tags::Vocabulary;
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

impl Engine {
    pub fn new(paths: &AppPaths, backend: Backend) -> Result<Self, String> {
        Ok(Self {
            paths: paths.clone(),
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

    pub fn image(&mut self, pack: Pack, image: &DynamicImage) -> Result<Prediction, String> {
        let (file, output) = match pack {
            Pack::Haruka => ("model.onnx", "logits"),
            Pack::Pixai => ("model.onnx", "prediction"),
            Pack::Ccip => ("model.onnx", "output"),
            Pack::Base | Pack::Large => ("vision.onnx", "pooler_output"),
            _ => return Err(format!("{pack:?} is not an image model")),
        };
        let (graph, pixels) = self.analyze(pack, file, output)?;
        let shape = pixels.prepare(pack, image)?;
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
            let scores = floats(&result, &[1, vocab.width as i64])?;
            return vocab
                .decode(&scores, pack == Pack::Haruka)
                .map(Prediction::Tags);
        }
        let width = if pack == Pack::Large { 1152 } else { 768 };
        let vector = floats(&result, &[1, width])?.into_owned();
        // CCIP's learned distance graph consumes the original features, not
        // the normalized SigLIP embeddings used for cosine retrieval.
        if pack == Pack::Ccip {
            if !valid_identity(&vector) {
                return Err("Invalid CCIP features".into());
            }
            Ok(Prediction::Vector(vector))
        } else {
            normalize(vector).map(Prediction::Vector)
        }
    }

    pub fn merge_tags(&mut self, haruka: &[Tag], pixai: &[Tag]) -> Result<Vec<Tag>, String> {
        let a = Vocabulary::load(&mut self.haruka, &self.paths, Pack::Haruka)?;
        let b = Vocabulary::load(&mut self.pixai, &self.paths, Pack::Pixai)?;
        Ok(tags::blend(a, b, haruka, pixai))
    }

    pub fn text(&mut self, pack: Pack, text: &str) -> Result<Vec<f32>, String> {
        let slot = match pack {
            Pack::Base | Pack::Large => &mut self.siglip,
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
