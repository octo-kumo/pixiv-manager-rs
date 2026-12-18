use super::{floats, models, normalize, AppPaths, Graph, Pack, Runtime};
use ort::value::TensorRef;
use tokenizers::{Encoding, PaddingParams, PaddingStrategy, Tokenizer, TruncationParams};

const TOKENS: usize = 64;
const E5_WIDTH: usize = 768;

pub(super) struct Encoder {
    pub(super) graph: Graph,
    tokenizer: Tokenizer,
}

impl Encoder {
    pub(super) fn open(
        runtime: &mut Runtime,
        paths: &AppPaths,
        pack: Pack,
    ) -> Result<Self, String> {
        let (file, output) = if pack == Pack::E5 {
            ("model.onnx", "last_hidden_state")
        } else {
            ("text.onnx", "pooler_output")
        };
        let graph = Graph::open(runtime, paths, pack, file, output)?;
        let mut tokenizer = Tokenizer::from_file(models::file(paths, pack, "tokenizer.json"))
            .map_err(|e| format!("Could not load {pack:?} tokenizer: {e}"))?;
        configure(&mut tokenizer, pack)?;
        Ok(Self { graph, tokenizer })
    }

    pub(super) fn encode(&mut self, text: &str) -> Result<Vec<f32>, String> {
        let pack = self.graph.pack;
        let tokens = tokenize(&self.tokenizer, pack, text)?;
        let len = tokens.len();
        let mut ids = [0_i64; TOKENS];
        for (dst, &id) in ids.iter_mut().zip(tokens.get_ids()) {
            *dst = i64::from(id);
        }
        let input =
            TensorRef::from_array_view(([1, len], &ids[..len])).map_err(|e| e.to_string())?;
        if pack == Pack::E5 {
            let mut mask = [0_i64; TOKENS];
            for (dst, &flag) in mask.iter_mut().zip(tokens.get_attention_mask()) {
                *dst = i64::from(flag);
            }
            let attention =
                TensorRef::from_array_view(([1, len], &mask[..len])).map_err(|e| e.to_string())?;
            let output = self.graph.run(ort::inputs![input, attention])?;
            let hidden = floats(&output, &[1, len as i64, E5_WIDTH as i64])?;
            pool(&hidden, &mask[..len])
        } else {
            let output = self.graph.run(ort::inputs![input])?;
            let width = if pack == Pack::Large { 1152 } else { 768 };
            normalize(floats(&output, &[1, width])?.into_owned())
        }
    }
}

fn configure(tokenizer: &mut Tokenizer, pack: Pack) -> Result<(), String> {
    tokenizer
        .with_truncation(Some(TruncationParams {
            max_length: TOKENS,
            ..Default::default()
        }))
        .map_err(|e| e.to_string())?;
    // SigLIP pools the last position of a fixed-width, right-padded
    // sequence. E5 uses a mask and can omit all padding in a batch of one.
    tokenizer.with_padding((pack != Pack::E5).then(|| PaddingParams {
        strategy: PaddingStrategy::Fixed(TOKENS),
        pad_token: "<pad>".into(),
        pad_id: 0,
        ..Default::default()
    }));
    Ok(())
}

fn tokenize(tokenizer: &Tokenizer, pack: Pack, text: &str) -> Result<Encoding, String> {
    let text = text.trim();
    if text.is_empty() {
        return Err("Cannot embed empty text".into());
    }
    let prompt = if pack == Pack::E5 {
        // Symmetric retrieval: the same prefix applies to stored tags and queries.
        format!("query: {}", text.replace('_', " "))
    } else {
        text.to_lowercase()
    };
    let tokens = tokenizer
        .encode_fast(prompt, true)
        .map_err(|e| format!("{pack:?} tokenization failed: {e}"))?;
    let len = tokens.len();
    if !(1..=TOKENS).contains(&len) || (pack != Pack::E5 && len != TOKENS) {
        return Err(format!("Unexpected {pack:?} token count {len}"));
    }
    Ok(tokens)
}

fn pool(hidden: &[f32], mask: &[i64]) -> Result<Vec<f32>, String> {
    // L2 normalization cancels the denominator of the masked mean.
    let mut sum = vec![0.0; E5_WIDTH];
    for (row, &flag) in hidden.chunks_exact(E5_WIDTH).zip(mask) {
        if flag != 0 {
            for (dst, value) in sum.iter_mut().zip(row) {
                *dst += value;
            }
        }
    }
    normalize(sum)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn siglip_preserves_eos_and_e5_uses_a_symmetric_query_prefix() {
        use tokenizers::{
            models::wordlevel::WordLevel, pre_tokenizers::whitespace::WhitespaceSplit,
            processors::template::TemplateProcessing,
        };

        let vocab = ["<pad>", "<eos>", "query:", "red", "hair", "赤い"]
            .into_iter()
            .enumerate()
            .map(|(id, word)| (word.into(), id as u32))
            .collect();
        let mut tokenizer = Tokenizer::new(WordLevel::builder().vocab(vocab).build().unwrap());
        tokenizer.with_pre_tokenizer(Some(WhitespaceSplit));
        tokenizer.with_post_processor(Some(
            TemplateProcessing::builder()
                .try_single("$A <eos>")
                .unwrap()
                .special_tokens(vec![("<eos>", 1)])
                .build()
                .unwrap(),
        ));
        configure(&mut tokenizer, Pack::Base).unwrap();
        let short = tokenize(&tokenizer, Pack::Base, "RED hair").unwrap();
        assert_eq!(&short.get_ids()[..4], &[3, 4, 1, 0]);
        let long = tokenize(&tokenizer, Pack::Base, &"red ".repeat(80)).unwrap();
        assert_eq!(&long.get_ids()[62..], &[3, 1]);

        configure(&mut tokenizer, Pack::E5).unwrap();
        let keyword = tokenize(&tokenizer, Pack::E5, "赤い_hair").unwrap();
        assert_eq!(keyword.get_ids(), &[2, 5, 4, 1]);
    }

    #[test]
    fn padding_does_not_bias_keyword_similarity() {
        let mut hidden = vec![0.0; 3 * E5_WIDTH];
        hidden[0] = 3.0;
        hidden[E5_WIDTH + 1] = 4.0;
        hidden[2 * E5_WIDTH + 2] = 1000.0;
        let embedding = pool(&hidden, &[1, 1, 0]).unwrap();
        assert_eq!(&embedding[..3], &[0.6, 0.8, 0.0]);
        assert!(pool(&hidden, &[0, 0, 0]).is_err());
        hidden[0] = f32::NAN;
        assert!(pool(&hidden, &[1, 1, 0]).is_err());
    }
}
