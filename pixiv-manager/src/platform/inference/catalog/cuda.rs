//! NVIDIA's proprietary CUDA 12 wheels, downloaded directly from the publisher
//! on request. Only runtime libraries are needed: no SDK headers, import libs,
//! developer tools or Python. Keep dependencies before their consumers.
use super::{native, wheel, Native, Wheel};

const fn nvidia(
    prefix: &'static str,
    url: &'static str,
    size: u64,
    sha256: &'static str,
    files: &'static [Native],
) -> Wheel {
    Wheel {
        prefix,
        ..wheel(url, size, sha256, files)
    }
}

#[cfg(target_os = "linux")]
pub(super) const RUNTIME: Wheel = nvidia(
    "nvidia/cuda_runtime/lib/",
    "https://files.pythonhosted.org/packages/bc/46/a92db19b8309581092a3add7e6fceb4c301a3fd233969856a8cbf042cd3c/nvidia_cuda_runtime_cu12-12.9.79-py3-none-manylinux2014_x86_64.manylinux_2_17_x86_64.whl",
    3493179, "25bba2dfb01d48a9b59ca474a1ac43c6ebf7011f1b0b8cc44f54eb6ac48a96c3",
    &[native("libcudart.so.12", 741088, "JW5kCeTwb2GOH7U9SESmuBzd7RATr6it5Awi-Z6xM7c")],
);
#[cfg(windows)]
pub(super) const RUNTIME: Wheel = nvidia(
    "nvidia/cuda_runtime/bin/",
    "https://files.pythonhosted.org/packages/59/df/e7c3a360be4f7b93cee39271b792669baeb3846c58a4df6dfcf187a7ffab/nvidia_cuda_runtime_cu12-12.9.79-py3-none-win_amd64.whl",
    3591604, "8e018af8fa02363876860388bd10ccb89eb9ab8fb0aa749aaf58430a9f7c4891",
    &[native("cudart64_12.dll", 583680, "dgw4kou-V1n3sx7WaSWZ637IPO3VcC6EwrcgKKiYN-E")],
);

#[cfg(target_os = "linux")]
pub(super) const JIT: Wheel = nvidia(
    "nvidia/nvjitlink/lib/",
    "https://files.pythonhosted.org/packages/46/0c/c75bbfb967457a0b7670b8ad267bfc4fffdf341c074e0a80db06c24ccfd4/nvidia_nvjitlink_cu12-12.9.86-py3-none-manylinux2010_x86_64.manylinux_2_12_x86_64.whl",
    39748338, "e3f1171dbdc83c5932a45f0f4c99180a70de9bd2718c1ab77d14104f6d7147f9",
    &[native("libnvJitLink.so.12", 95935344, "AtOstf5ZjdIPD8o8wDc0rRZAN6InR6AZAFYaQtC4RI8")],
);
#[cfg(windows)]
pub(super) const JIT: Wheel = nvidia(
    "nvidia/nvjitlink/bin/",
    "https://files.pythonhosted.org/packages/dd/7e/2eecb277d8a98184d881fb98a738363fd4f14577a4d2d7f8264266e82623/nvidia_nvjitlink_cu12-12.9.86-py3-none-win_amd64.whl",
    35584936, "cc6fcec260ca843c10e34c936921a1c426b351753587fdd638e8cff7b16bb9db",
    &[native("nvJitLink_120_0.dll", 87359488, "mYSUqO_w2DgrQbpEPWaOPq6ntnhSJWyimCyEHNW-1Ho")],
);

#[cfg(target_os = "linux")]
pub(super) const NVRTC: Wheel = nvidia(
    "nvidia/cuda_nvrtc/lib/",
    "https://files.pythonhosted.org/packages/b8/85/e4af82cc9202023862090bfca4ea827d533329e925c758f0cde964cb54b7/nvidia_cuda_nvrtc_cu12-12.9.86-py3-none-manylinux2010_x86_64.manylinux_2_12_x86_64.whl",
    89568129, "210cf05005a447e29214e9ce50851e83fc5f4358df8b453155d5e1918094dcb4",
    &[
        native("libnvrtc-builtins.so.12.9", 7202760, "ZQfPM0UM-yKXDCweeqjnwKM-OdhkcgJ3sF9hqSeR4ug"),
        native("libnvrtc.so.12", 106244480, "fGfGtR6g4CeWNM69Z2_379oWdIBkRFIMhEMK1cNf5iU"),
    ],
);
#[cfg(windows)]
pub(super) const NVRTC: Wheel = nvidia(
    "nvidia/cuda_nvrtc/bin/",
    "https://files.pythonhosted.org/packages/52/de/823919be3b9d0ccbf1f784035423c5f18f4267fb0123558d58b813c6ec86/nvidia_cuda_nvrtc_cu12-12.9.86-py3-none-win_amd64.whl",
    76408187, "72972ebdcf504d69462d3bcd67e7b81edd25d0fb85a2c46d3ea3517666636349",
    &[
        native("nvrtc-builtins64_129.dll", 7217664, "xAUiaws5Tti9xZO7FBm5SpifkySO0oc-jy4OJ8FojKE"),
        native("nvrtc64_120_0.dll", 89832960, "DMYzSf7f_uwWYLMJVegCi25OTCbPHkHFbcRWn9XsqCw"),
    ],
);

#[cfg(target_os = "linux")]
pub(super) const BLAS: Wheel = nvidia(
    "nvidia/cublas/lib/",
    "https://files.pythonhosted.org/packages/7b/ea/9b6c36aef90766eebb4763aded157039e797ae9789c9c216e960d1d3cd47/nvidia_cublas_cu12-12.9.3.13-py3-none-manylinux_2_27_x86_64.whl",
    581217458, "d7d51055f161b317c7105ddaae90e71eda059026074ffef93cf7cde2886bfe72",
    &[
        native("libcublasLt.so.12", 749169616, "-79cZvzELE625Wp8tAvjk27b8NCOdXdh6VyEr7lgbLY"),
        native("libcublas.so.12", 105140976, "m2mX2KwGuttZuQ_QjLibH4B1djBvaw12Lz5yAAtp0mA"),
    ],
);
#[cfg(windows)]
pub(super) const BLAS: Wheel = nvidia(
    "nvidia/cublas/bin/",
    "https://files.pythonhosted.org/packages/20/e2/fc9a0e985249d873150276d5afb02e39a66817fedbf1a385724393e505ed/nvidia_cublas_cu12-12.9.2.10-py3-none-win_amd64.whl",
    553162896, "623f43027d40d44ceadf0043f002bd25cf353e8f13ce90b9a87057019f560661",
    &[
        native("cublasLt64_12.dll", 668673536, "cXBafPCSP0qwNNDSYgu_yYn_ZprD15-Gi3p8WXylWcU"),
        native("cublas64_12.dll", 102518272, "Us5boOxTJ9Ob5gIfD5Ni0u1NZNcgb5ta_AY5jYJ7joI"),
    ],
);

#[cfg(target_os = "linux")]
pub(super) const FFT: Wheel = nvidia(
    "nvidia/cufft/lib/",
    "https://files.pythonhosted.org/packages/95/f4/61e6996dd20481ee834f57a8e9dca28b1869366a135e0d42e2aa8493bdd4/nvidia_cufft_cu12-11.4.1.4-py3-none-manylinux2014_x86_64.manylinux_2_17_x86_64.whl",
    200877592, "c67884f2a7d276b4b80eb56a79322a95df592ae5e765cf1243693365ccab4e28",
    &[native("libcufft.so.11", 291507928, "4dZevQiJX52Yg_hI85dPieATBBYlJHexiDW6fxXRWbw")],
);
#[cfg(windows)]
pub(super) const FFT: Wheel = nvidia(
    "nvidia/cufft/bin/",
    "https://files.pythonhosted.org/packages/20/ee/29955203338515b940bd4f60ffdbc073428f25ef9bfbce44c9a066aedc5c/nvidia_cufft_cu12-11.4.1.4-py3-none-win_amd64.whl",
    200067309, "8e5bfaac795e93f80611f807d42844e8e27e340e0cde270dcb6c65386d795b80",
    &[native("cufft64_11.dll", 287136768, "W5BlXKnN9dkcvfLHK5leyTfu0K7y1pVDcMcRtFySmzU")],
);

#[cfg(target_os = "linux")]
pub(super) const RAND: Wheel = nvidia(
    "nvidia/curand/lib/",
    "https://files.pythonhosted.org/packages/31/44/193a0e171750ca9f8320626e8a1f2381e4077a65e69e2fb9708bd479e34a/nvidia_curand_cu12-10.3.10.19-py3-none-manylinux_2_27_x86_64.whl",
    68295626, "49b274db4780d421bd2ccd362e1415c13887c53c214f0d4b761752b8f9f6aa1e",
    &[native("libcurand.so.10", 166965432, "q4wHM4-mY8AYsW31s_OHjISqrpi9qTDp6LrTQEJ7D6o")],
);
#[cfg(windows)]
pub(super) const RAND: Wheel = nvidia(
    "nvidia/curand/bin/",
    "https://files.pythonhosted.org/packages/e5/98/1bd66fd09cbe1a5920cb36ba87029d511db7cca93979e635fd431ad3b6c0/nvidia_curand_cu12-10.3.10.19-py3-none-win_amd64.whl",
    68774847, "e8129e6ac40dc123bd948e33d3e11b4aa617d87a583fa2f21b3210e90c743cde",
    &[native("curand64_10.dll", 79197696, "TW0WyZQcT3p-SdXEPfJdQIoqhQPYzB65gI4ODCzeNtQ")],
);

#[cfg(target_os = "linux")]
pub(super) const DNN: Wheel = nvidia(
    "nvidia/cudnn/lib/",
    "https://files.pythonhosted.org/packages/b0/d4/61e0dbc4673928440c8be78293ae2eb8c485889d29e71b09cc3041934c59/nvidia_cudnn_cu12-9.29.0.40-py3-none-manylinux_2_27_x86_64.whl",
    722408951, "d9b9184290e7f9997bcd7ccaef4e992f7f736e0717755bbd6002afac611e97aa",
    &[
        native("libcudnn.so.9", 137432, "lCMwnEAL2XQIvq85F1R60sxsRbNHW7kz1XA5njC3QiE"),
        native("libcudnn_graph.so.9", 115572825, "QzoWUyd2IfLFyY1AynRwcjH7VkoKC6N8FW8LHlVcjwI"),
        native("libcudnn_ops.so.9", 92286673, "wqfOMJF0aLhxYm6p3s3QoO2qZpYKdUYfOEVdz7pxBjA"),
        native("libcudnn_adv.so.9", 232906417, "828NtQIrxjDOAxkrTaVHb9L4-ssjtTj4jokUL6O4v7s"),
        native("libcudnn_cnn.so.9", 4206065, "u_vj6n7fgiqnYQtznFj2EWe6bV3k9Z3RJ5CbXuB98PA"),
        native("libcudnn_ext.so.9", 10494777, "3NlUcA6xREdCLTq0owjJR-GgzDiWMgLkp0Py1hIxX6s"),
        native("libcudnn_heuristic.so.9", 98573041, "Ftv2pHvx65A3yfItg4b-aGUbpxqB-I7qBuwyhjqUOXE"),
        native("libcudnn_engines_runtime_compiled.so.9", 48272097, "FKMDcUBbzOjyMlQh6ISpjqVCGsQINAz1p-Hvs7jWlY4"),
        native("libcudnn_engines_tensor_ir.so.9", 2100945, "AczcDQRpUmgzo0WHnALrC0F6I2DtVClQ4PhEBvBAhro"),
        native("libcudnn_engines_precompiled.so.9", 562063857, "Qcy-Xf7-4WlzbhVgWsZfdyHKSc916nbOrM01rdAoXBc"),
    ],
);
#[cfg(windows)]
pub(super) const DNN: Wheel = nvidia(
    "nvidia/cudnn/bin/",
    "https://files.pythonhosted.org/packages/3e/fe/ed733d2337cdde5af83f6520778c90d5fe6bd5e5cbca16e368e8392ae5f8/nvidia_cudnn_cu12-9.29.0.40-py3-none-win_amd64.whl",
    698319054, "69e3b98a4307d9981cdb9503e252a9c7d1d760ded838b5728db98b714ba97088",
    &[
        native("cudnn64_9.dll", 275056, "ZoIAmWADu6iAb1WwKHT4mVBkmxTkpQKhM4Mc55xcghQ"),
        native("cudnn_graph64_9.dll", 100056688, "RczhNgqLt9cQ_agtU11j9fjuaeDjqVj5Vac9uuBuAfQ"),
        native("cudnn_ops64_9.dll", 89940080, "HBkR3XxEiaKIz8w6w9uzboasVz5EYAjmXD1pJAHuGz0"),
        native("cudnn_adv64_9.dll", 229649008, "23oI-oLJs6upY1tLVV12pUJPXGU0WWvKQx_3s5ozCUY"),
        native("cudnn_cnn64_9.dll", 2873456, "GxObhKm9KzUObT1gvUO3YkDpPLw7ZSEQ86kghhdhRC0"),
        native("cudnn_ext64_9.dll", 130672, "yj4ST2hdenVBESK9HXsVKoUD7cf-jz4134BVl5BKCRI"),
        native("cudnn_heuristic64_9.dll", 97306224, "MyqqM-1QA07V8Y1yruTgNbJjB5EK-keOsOyYkge27l0"),
        native("cudnn_engines_runtime_compiled64_9.dll", 41131632, "gbWfqXA5WDY1Zq8twoV0lHnMHuopfYW2264v54VRZKU"),
        native("cudnn_engines_tensor_ir64_9.dll", 156784, "FbcQDdMDox0WLEiyovS3hQRGNYU_wy8y9lbkkzjZPrw"),
        native("cudnn_engines_precompiled64_9.dll", 524801136, "Jwyx8Lt4e9eYNYkgBXZ0jYmWsYu4jEtZqNuybRyYs8E"),
    ],
);
