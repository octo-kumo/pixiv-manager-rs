//! Official wheels are ZIP containers. Pin both PyPI's archive digest (hex) and
//! the selected native files' RECORD digests (base64url without padding). The
//! first file of each runtime's first wheel is the ORT C API library.
use crate::intelligence::{models::Artifact, Pack};

#[cfg(all(
    target_arch = "x86_64",
    any(windows, all(target_os = "linux", target_env = "gnu"))
))]
mod cuda;

pub(super) struct Native {
    pub name: &'static str,
    pub size: u64,
    pub digest: &'static str,
}

pub(super) struct Wheel {
    pub artifact: Artifact<'static>,
    pub prefix: &'static str,
    pub files: &'static [Native],
}

pub(super) struct Bundle {
    pub id: &'static str,
    pub revision: &'static str,
    pub wheels: &'static [Wheel],
}

const fn native(name: &'static str, size: u64, digest: &'static str) -> Native {
    Native { name, size, digest }
}

const fn wheel(
    url: &'static str,
    size: u64,
    sha256: &'static str,
    files: &'static [Native],
) -> Wheel {
    Wheel {
        artifact: Artifact { url, size, sha256 },
        prefix: "onnxruntime/capi/",
        files,
    }
}

// Derive both the downloads offered in the UI and the allowlist used by the
// installer from the same target-specific entries.
macro_rules! catalog {
    ($(#[$target:meta] $pack:ident $id:literal $version:literal [$($wheel:expr),+ $(,)?])+) => {
        pub const PACKS: &[Pack] = &[$(#[$target] Pack::$pack,)+];
        pub(super) fn bundle(pack: Pack) -> Option<&'static Bundle> {
            match pack {
                $(#[$target] Pack::$pack => {
                    const BUNDLE: Bundle = Bundle {
                        id: $id, revision: $version, wheels: &[$($wheel),+],
                    };
                    Some(&BUNDLE)
                },)+
                _ => None,
            }
        }
    };
}

catalog! {
    #[cfg(all(target_os = "linux", target_env = "gnu", target_arch = "x86_64"))]
    Cpu "cpu" "1.24.4" [
        wheel(
            "https://files.pythonhosted.org/packages/6d/ab/5b68110e0460d73fad814d5bd11c7b1ddcce5c37b10177eb264d6a36e331/onnxruntime-1.24.4-cp312-cp312-manylinux_2_27_x86_64.manylinux_2_28_x86_64.whl",
            17_244_912, "0d640eb9f3782689b55cfa715094474cd5662f2f137be6a6f847a594b6e9705c",
            &[
                native("libonnxruntime.so.1.24.4", 22159232, "LVGOEcd2f5_cRBO9vrRazzDbUE_3aoL8Gdkjij-fbCQ"),
                native("libonnxruntime_providers_shared.so", 14632, "CG7B1TiPZBU9nGNHDRJmk9uaGCyM4jbToRGQaEcbig0"),
            ],
        ),
    ]
    #[cfg(all(target_os = "linux", target_env = "gnu", target_arch = "aarch64"))]
    Cpu "cpu" "1.24.4" [
        wheel(
            "https://files.pythonhosted.org/packages/aa/60/c4d1c8043eb42f8a9aa9e931c8c293d289c48ff463267130eca97d13357f/onnxruntime-1.24.4-cp312-cp312-manylinux_2_27_aarch64.manylinux_2_28_aarch64.whl",
            15_172_485, "1a5c5a544b22f90859c88617ecb30e161ee3349fcc73878854f43d77f00558b5",
            &[
                native("libonnxruntime.so.1.24.4", 18625376, "83OuX9TYeO0X6-om5UgL09ChXjvWvJS4eObBtzmY0io"),
                native("libonnxruntime_providers_shared.so", 198792, "O2viiPv7ff-HcNCKI9793hjo9-D1orNEoOXiOMmZ6og"),
            ],
        ),
    ]
    #[cfg(all(windows, target_arch = "x86_64"))]
    Cpu "cpu" "1.24.4" [
        wheel(
            "https://files.pythonhosted.org/packages/8b/f4/6b89e297b93704345f0f3f8c62229bee323ef25682a3f9b4f89a39324950/onnxruntime-1.24.4-cp312-cp312-win_amd64.whl",
            12_596_856, "535b29475ca42b593c45fbb2152fbf1cdf3f287315bf650e6a724a0a1d065cdb",
            &[
                native("onnxruntime.dll", 16119840, "h9oCeatUrdOX_VGPcCLv6Lmon9loZp0K3_n58kI0S2w"),
                native("onnxruntime_providers_shared.dll", 22048, "g4BIuubh0EDkHk1CioMaycW8kdokq87Tg9Qssk8rE3Y"),
            ],
        ),
    ]
    #[cfg(all(windows, target_arch = "aarch64"))]
    Cpu "cpu" "1.24.4" [
        wheel(
            "https://files.pythonhosted.org/packages/43/06/8b8ec6e9e6a474fcd5d772453f627ad4549dfe3ab8c0bf70af5afcde551b/onnxruntime-1.24.4-cp312-cp312-win_arm64.whl",
            12_270_275, "e6214096e14b7b52e3bee1903dc12dc7ca09cb65e26664668a4620cc5e6f9a90",
            &[
                native("onnxruntime.dll", 15476760, "gHSrs0vuhTEtScOfHN4nbZeqXCf1_jcHJ8ikYZIIag8"),
                native("onnxruntime_providers_shared.dll", 21536, "FZ24ZOOJl_Nd29tPhaveeBVtLzZl4nQNVMgSi6Oa4JY"),
            ],
        ),
    ]
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    Cpu "cpu" "1.23.2" [
        wheel(
            "https://files.pythonhosted.org/packages/1b/9e/f748cd64161213adeef83d0cb16cb8ace1e62fa501033acdd9f9341fff57/onnxruntime-1.23.2-cp312-cp312-macosx_13_0_arm64.whl",
            17_195_929, "b8f029a6b98d3cf5be564d52802bb50a8489ab73409fa9db0bf583eabb7c2321",
            &[native("libonnxruntime.1.23.2.dylib", 27623992, "klAAEGWbBSNoeX4wwYQZVrDv1pmoBh74s7JfJ0Schuc")],
        ),
    ]
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    Cpu "cpu" "1.23.2" [
        wheel(
            "https://files.pythonhosted.org/packages/91/9d/a81aafd899b900101988ead7fb14974c8a58695338ab6a0f3d6b0100f30b/onnxruntime-1.23.2-cp312-cp312-macosx_13_0_x86_64.whl",
            19_157_705, "218295a8acae83905f6f1aed8cacb8e3eb3bd7513a13fe4ba3b2664a19fc4a6b",
            &[native("libonnxruntime.1.23.2.dylib", 30819512, "QeeWDszvNPYMoh0JHTe8l9DnCgtM6QK6v195Wnbhr3Q")],
        ),
    ]
    #[cfg(all(target_os = "linux", target_env = "gnu", target_arch = "x86_64"))]
    Cuda "cuda" "1.24.4" [
        wheel(
            "https://files.pythonhosted.org/packages/d0/2c/5b3fd4748cf7ed291eae541a37e426efc20ea04cb6e6a05768304ab0aa41/onnxruntime_gpu-1.24.4-cp312-cp312-manylinux_2_27_x86_64.manylinux_2_28_x86_64.whl",
            252_765_531, "eb0e38f0c1ef3b76ae0081c8e51eed20dd8925aa916f0fc6f9b8b17d05610e99",
            &[
                native("libonnxruntime.so.1.24.4", 22232960, "sQgl9DBrAaSVHFKFVPJJXEWXCAxjY3swBmlUTZwULnY"),
                native("libonnxruntime_providers_shared.so", 14632, "CG7B1TiPZBU9nGNHDRJmk9uaGCyM4jbToRGQaEcbig0"),
                native("libonnxruntime_providers_cuda.so", 367051528, "Q9Lra6LRwueW9JURRCDAoeHGqNmH3RfG6JohHa_btsQ"),
            ],
        ),
    ]
    #[cfg(all(windows, target_arch = "x86_64"))]
    Cuda "cuda" "1.24.4" [
        wheel(
            "https://files.pythonhosted.org/packages/f2/86/70cecfdab1e963cc7f8c11e72040dfcd5cff85b1de2de74deba9611e0059/onnxruntime_gpu-1.24.4-cp312-cp312-win_amd64.whl",
            207_197_978, "da5c1e327d8e119a831be2790e69f93cf6daab9145ed0aca7577f412a620f709",
            &[
                native("onnxruntime.dll", 15431712, "xjr33kQwPkAbKDRX_bUQyqZXVq-h6MT0P5AZU1jEKUs"),
                native("onnxruntime_providers_shared.dll", 22048, "9-wCLitaUSb2BttLRtp5XKzGy65HiO1RiLBGu-_BNxc"),
                native("onnxruntime_providers_cuda.dll", 312608800, "EQkp0lUrx3WCjnpcGMXvmrkImPxXpXhoYj_i_oyC1JQ"),
            ],
        ),
    ]
    #[cfg(all(target_arch = "x86_64", any(windows, all(target_os = "linux", target_env = "gnu"))))]
    CudaLibraries "cuda-libraries" "12.9-9.29" [
        cuda::RUNTIME, cuda::JIT, cuda::NVRTC, cuda::BLAS, cuda::FFT, cuda::RAND, cuda::DNN,
    ]
    #[cfg(all(windows, target_arch = "x86_64"))]
    DirectMl "directml" "1.24.4" [
        wheel(
            "https://files.pythonhosted.org/packages/88/ea/33814eb0ec96775eda4c1d30b0d86e91d7d2cd0d84c66d3915aef0e06fa3/onnxruntime_directml-1.24.4-cp312-cp312-win_amd64.whl",
            25_111_930, "f2ecb68b7b7b259d2ef3112ae760149f9b5a1e7c0fbb73d539da6250a648a614",
            &[
                native("onnxruntime.dll", 21111832, "MCxp-XedY-9KuQMW5ZRExKy6yn_jRVAg150QvPywBxU"),
                native("onnxruntime_providers_shared.dll", 21576, "9ruuOvTAZzsNHmyo25ANyFrZWaOVtp02EDjseZXMJlI"),
                native("DirectML.dll", 18527776, "tzlyEVMg6QaklgLyAnoyZmIogbDTJbpoXg8WWpSCqNc"),
            ],
        ),
    ]
    #[cfg(all(target_os = "linux", target_env = "gnu", target_arch = "x86_64"))]
    MigraphX "migraphx" "1.24.4" [
        wheel(
            "https://files.pythonhosted.org/packages/53/66/d0a9bcd1f261bff5f23d3dcc038c401f4251e9bd173911676f0b2a737a34/onnxruntime_migraphx-1.24.4-cp312-cp312-manylinux_2_34_x86_64.whl",
            21_077_091, "f2dee7e871a2e502492cf5f16f0bfc205190efd87cb8b4320056c3e5f833a911",
            &[
                native("libonnxruntime.so.1.24.4", 29473640, "ZNR3rjmeI9eGdnuUj2ZjhqssclpwUnW086w8mDNU5QM"),
                native("libonnxruntime_providers_shared.so", 15384, "F_fPR60Ne1rIla5Yj9Ysf4WhOEJYgWG2okx9SA8GK-Q"),
                native("libonnxruntime_providers_migraphx.so", 559800, "qqbVcZPlcf1_X6YkNdRzijbBEk3c9SDzBDqVk-O5Yes"),
            ],
        ),
    ]
    #[cfg(all(target_os = "linux", target_env = "gnu", target_arch = "x86_64"))]
    OpenVino "openvino" "1.24.1" [
        wheel(
            "https://files.pythonhosted.org/packages/50/cf/17ba72de2df0fcba349937d2788f154397bbc2d1a2d67772a97e26f6bc5f/onnxruntime_openvino-1.24.1-cp312-cp312-manylinux_2_28_x86_64.whl",
            84_433_207, "d617fac2f59a6ab5ea59a788c3e1592240a129642519aaeaa774761dfe35150e",
            &[
                native("libonnxruntime.so.1.24.1", 31260360, "x7BZDHgl9wKboX4gpd6if39XDYJB1gWEyqzTY2SKqOI"),
                native("libonnxruntime_providers_shared.so", 15776, "XgLB_5Dn1xNlJk27Z2fADwSotXqWzdvACFxh-hOTJQ0"),
                native("libonnxruntime_providers_openvino.so", 2000856, "sZyubrcT81QnqEJ_FB_8j8JHGuBTL1flLYT6mmZ5nDA"),
                native("libopenvino.so.2541", 25284089, "rJY0txWiQqYWRMd7w48XUI_nP1F-QYAn4kEPS-4ASUM"),
                native("libopenvino_c.so.2541", 389321, "5RXjUlNBR5dDh3J2fbxL46TI6JQPL6MZVL1xHVFOeC4"),
                native("libopenvino_auto_plugin.so", 682457, "G_lCY_VBK8izkqk6DTfLvz7N7tFI7tJhLZRQMEXhSh8"),
                native("libopenvino_hetero_plugin.so", 614553, "W8IIwT9-E6Rv_4TFaHWSN-Js4N2N18dhui_HLfAsmcU"),
                native("libopenvino_intel_cpu_plugin.so", 67008289, "A034kFUK6Rmf5fhgjA34_Q_jVfMDutVr6hC64UwUw8s"),
                native("libopenvino_intel_gpu_plugin.so", 18158505, "VXXQP0oWiyV0YbgwibwtCuekHrwbWra1kdJvCcSjY14"),
                native("libopenvino_intel_npu_plugin.so", 6079705, "X60pGlzOmwtafXMxf_y4Efb5PwKc4j62eem2s9qIoa4"),
                native("libopenvino_onnx_frontend.so.2541", 7006249, "9CZxCIHYwaAdXtbX6qB22SOxmYPTqzoYuxnSXbp9iSM"),
                native("libopenvino_onnx_frontend.so", 7006249, "9CZxCIHYwaAdXtbX6qB22SOxmYPTqzoYuxnSXbp9iSM"),
                native("libtbb.so.12", 367649, "Z4HcaqiyyiN9AWQljnAmakRmd1bAKpoDl4LsHRpntlM"),
                native("libtbbmalloc.so", 158129, "1xZrHlTBfY8lvmPiL8I2a757G4zDp-pinepZyuupwCA"),
            ],
        ),
    ]
    #[cfg(all(windows, target_arch = "x86_64"))]
    OpenVino "openvino" "1.24.1" [
        wheel(
            "https://files.pythonhosted.org/packages/59/37/d301f2c68b19a9485ed5db3047e0fb52478f3e73eb08c7d2a7c61be7cc1c/onnxruntime_openvino-1.24.1-cp312-cp312-win_amd64.whl",
            13_658_075, "f186335a9c9b255633275290da7521d3d4d14c7773fee3127bfa040234d3fa5a",
            &[
                native("onnxruntime.dll", 16161648, "ZuYve-v2WwSP8ak8QKc9-Tw2-TzluwhQdt6SsaHnVP0"),
                native("onnxruntime_providers_shared.dll", 22384, "XLH_4zKivKDzlX0KSEOU1QWwz9wEja7nqNBWj4bGl9M"),
                native("onnxruntime_providers_openvino.dll", 1351024, "hb3b_wD7Rk0_4maZk4RXadQqjFcN3ZR9IK0a6-QJbvE"),
            ],
        ),
        Wheel {
            prefix: "openvino/libs/",
            ..wheel(
                "https://files.pythonhosted.org/packages/64/c2/582bd6d01fc6588bfe35c0f363d294a54daa4587cafe30e932fa51420d04/openvino-2025.4.1-20426-cp312-cp312-win_amd64.whl",
                41_791_284, "c50293d1463698012eaa526dcc83f841b85a3f4952eea4c9445c83e0346f8e80",
                &[
                    native("openvino.dll", 15156080, "KPw0mI5lPTcQp1xlS-GooY8mwAw1gJ2zhG6-UIMzUII"),
                    native("openvino_auto_plugin.dll", 495984, "Vk-QUDjzCTCyDooQw8ZX6zfH4k1k3ZAhfNZ0N1Neueo"),
                    native("openvino_auto_batch_plugin.dll", 209776, "B0LdUcWfJSYn5gg99e5H1Z0xFe7E0ZqZIJ_H4QMs83I"),
                    native("openvino_c.dll", 222576, "3xzHfhC5f8ssuGyspEULgdnyzW1KDHWUuD_xZuahALM"),
                    native("openvino_hetero_plugin.dll", 468848, "rC3sAsAjfQZrmiKbWPD94YkNmlrXu_vdyvIyAdzcLwk"),
                    native("openvino_intel_cpu_plugin.dll", 41650544, "5NIkzVtRkFQWp8FofH_qY_FPwoKgfFPSvbdrVV0vh80"),
                    native("openvino_intel_gpu_plugin.dll", 32447856, "QdqPKMo4esoMMZgGDDIvOv-5pL9Rdzr2oHtSba9oDyM"),
                    native("openvino_intel_npu_plugin.dll", 4593520, "1VDpg8f5k8ZDpJCLbkE2n_V_4e4PvvniJ6q15N1Ppac"),
                    native("openvino_onnx_frontend.dll", 4309872, "KHCA_UE3EeZFZn9KOlYXKmOf2ZndEMpwDOTCqC0USbc"),
                    native("tbb12.dll", 192880, "GIZjWNlNhlf-q_PNBeIFkEts7i2pmgCl4I-C63xBrQI"),
                    native("tbbbind_2_5.dll", 210800, "Ih-TlcgIvcvVycMOx2t3HajiKlrzhwAQDHpkWq_Tfhg"),
                    native("tbbmalloc.dll", 110960, "aainIGq9NEvBhxPnyP4wXTWuEvLqRmrIt8DMXSVPNeM"),
                ],
            )
        },
    ]
}
