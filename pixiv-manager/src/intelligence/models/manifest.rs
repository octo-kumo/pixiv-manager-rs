//! Hugging Face `/api/models/{repo}/revision/{revision}?blobs=true` pins.
//! Sizes are bytes, hashes are the LFS SHA-256 (for the Git-tracked PixAI CSV,
//! SHA-256 of the raw file, not its Git object ID). Only data files are allowed.

use super::Pack;

pub(super) struct Model {
    pub pack: Pack,
    pub directory: &'static str,
    pub title: &'static str,
    pub repository: &'static str,
    pub license: &'static str,
    pub revision: &'static str,
    pub files: &'static [Member],
}

pub(super) struct Member {
    pub name: &'static str,
    pub remote: &'static str,
    pub size: u64,
    pub sha256: &'static str,
}

const SIGLIP_TOKENIZER: Member = Member {
    name: "tokenizer.json",
    remote: "tokenizer.json",
    size: 34_363_039,
    sha256: "cb9140fae3ac5122c972d37adf83e1248471a38147ad76f8215c8872c6fd8322",
};

pub(super) const MODELS: &[Model] = &[
    Model {
        pack: Pack::Compact,
        directory: "compact",
        title: "SigLIP 2 Compact 224 INT8 · semantic search",
        repository: "onnx-community/siglip2-base-patch16-224-ONNX",
        license: "Apache-2.0",
        revision: "dedd1e35000301332db9d8d769b3c0f9d5af72ad",
        files: &[
            Member {
                name: "vision.onnx",
                remote: "onnx/vision_model_int8.onnx",
                size: 94_553_333,
                sha256: "0dd31785a2713f1113ef2272472165c69d580473dae38d7b47568ac587795e70",
            },
            Member {
                name: "text.onnx",
                remote: "onnx/text_model_int8.onnx",
                size: 283_438_275,
                sha256: "3a0603d3a00c05a80a6ded4743c16aaac7b1e62cdcc7e362e7ce418659b96400",
            },
            SIGLIP_TOKENIZER,
        ],
    },
    Model {
        pack: Pack::Haruka,
        directory: "haruka",
        title: "Haruka Large · anime tags",
        repository: "KaraKaraWitch/haruka-tagger-large",
        license: "Apache-2.0",
        revision: "b52a430be90818f51cf961207da64bc35326d650",
        files: &[
            Member {
                name: "model.onnx",
                remote: "haruka-tagger.onnx",
                size: 1_710_854_826,
                sha256: "e97dc5be1d3fa8a38b4bd4dffe8702b2bdc0be5757e4be6531a459b5995a8fa2",
            },
            Member {
                name: "tags.json",
                remote: "haruka-tagger_metadata.json",
                size: 12_733_242,
                sha256: "890299c672411a73085b50adc3fa70767baccbaaec8796d29d1112239b0cdf36",
            },
        ],
    },
    Model {
        pack: Pack::Pixai,
        directory: "pixai",
        title: "PixAI v1.0 FP32 · ensemble tags",
        repository: "Mexes/pixai-tagger-v1.0-onnx-fp32-fp16-int8",
        license: "Apache-2.0",
        revision: "3b3ba424e3eff2ef07eb30ea145db22e594cea21",
        files: &[
            Member {
                name: "model.onnx",
                remote: "model.onnx",
                size: 1_984_062_544,
                sha256: "1cae6083f07be1e1757125802566c767005ae883e4504c00db4ee1ef93486dad",
            },
            Member {
                name: "tags.csv",
                remote: "selected_tags.csv",
                size: 804_671,
                sha256: "a9455cbf0a910d4a3890739f2f70bd986278f4594285ef1049121a03896e2a6d",
            },
        ],
    },
    Model {
        pack: Pack::Base,
        directory: "base",
        title: "SigLIP 2 Base 224 · semantic search",
        repository: "onnx-community/siglip2-base-patch16-224-ONNX",
        license: "Apache-2.0",
        revision: "dedd1e35000301332db9d8d769b3c0f9d5af72ad",
        files: &[
            Member {
                name: "vision.onnx",
                remote: "onnx/vision_model.onnx",
                size: 371_807_752,
                sha256: "c0573e3f4140c3a7c4e9cc5912bd6b26a033b46a6a8e8af26cbea262b163bcad",
            },
            Member {
                name: "text.onnx",
                remote: "onnx/text_model.onnx",
                size: 1_129_469_657,
                sha256: "baf12d941beabafafb14f7b4adb38dc15be18681b964a84410ec53d9d65e6293",
            },
            SIGLIP_TOKENIZER,
        ],
    },
    Model {
        pack: Pack::Large,
        directory: "large",
        title: "SigLIP 2 SO400M 384 FP16 · semantic search",
        repository: "onnx-community/siglip2-so400m-patch14-384-ONNX",
        license: "Apache-2.0 (Google base model; export unspecified)",
        revision: "8ecf3f2bbb135bec33f4bb721c11479bf6a8a254",
        // The split FP16 graphs are self-contained. The .onnx_data siblings
        // belong to the combined and FP32 exports, not these two graphs.
        files: &[
            Member {
                name: "vision.onnx",
                remote: "onnx/vision_model_fp16.onnx",
                size: 857_034_174,
                sha256: "7eff9ceb868eceea1aed8d9c5fa3da358eec042abf3f2c8bced5d97de065f9f3",
            },
            Member {
                name: "text.onnx",
                remote: "onnx/text_model_fp16.onnx",
                size: 1_416_135_143,
                sha256: "21086ca63010a7f9a4310c362ff351f26499f64461c942a0a71732daaba226ac",
            },
            SIGLIP_TOKENIZER,
        ],
    },
    Model {
        pack: Pack::E5,
        directory: "e5",
        title: "Multilingual E5 Base · keyword search",
        repository: "intfloat/multilingual-e5-base",
        license: "MIT",
        revision: "d128750597153bb5987e10b1c3493a34e5a4502a",
        files: &[
            Member {
                name: "model.onnx",
                remote: "onnx/model.onnx",
                size: 1_110_059_084,
                sha256: "84a4d426f7e87a6bf5bf195f0bae2c4a7d15f675b23ca96f42fab8326d7a77aa",
            },
            Member {
                name: "tokenizer.json",
                remote: "onnx/tokenizer.json",
                size: 17_082_660,
                sha256: "62c24cdc13d4c9952d63718d6c9fa4c287974249e16b7ade6d5a85e7bbb75626",
            },
        ],
    },
    Model {
        pack: Pack::Ccip,
        directory: "ccip",
        title: "CCIP CAFormer 24 · character similarity",
        repository: "deepghs/ccip_onnx",
        license: "OpenRAIL",
        revision: "eb2acdd29af1703388d3d0c04221add322bc9110",
        files: &[
            Member {
                name: "model.onnx",
                remote: "ccip-caformer-24-randaug-pruned/model_feat.onnx",
                size: 150_248_245,
                sha256: "4ea118d16496274f4f6e08d3afc768cc592389e8f7f32f8732ce2215c228ac5f",
            },
            Member {
                name: "distance.onnx",
                remote: "ccip-caformer-24-randaug-pruned/model_metrics.onnx",
                size: 1_649,
                sha256: "7e4646fdfbe369ad485b227ec47ac4092c98b8deef3af44e19fdbd8ba7bc25c1",
            },
        ],
    },
];
