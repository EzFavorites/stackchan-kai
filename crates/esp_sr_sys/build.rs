use std::{
    env, fs,
    io::{self, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

const MODEL_STRING_LENGTH: usize = 32;

fn fixed_string(output: &mut Vec<u8>, text: &str) {
    assert!(
        text.len() <= MODEL_STRING_LENGTH,
        "ESP-SR model field is longer than {MODEL_STRING_LENGTH} bytes: {text}"
    );
    output.extend_from_slice(text.as_bytes());
    output.resize(output.len() + MODEL_STRING_LENGTH - text.len(), 0);
}

fn u32_le(output: &mut Vec<u8>, value: usize) {
    output.extend_from_slice(
        &u32::try_from(value)
            .expect("ESP-SR model package exceeds 4 GiB")
            .to_le_bytes(),
    );
}

/// Reproduces the binary format emitted by upstream `model/pack_model.py`.
fn pack_models(model_root: &Path, output: &Path) -> io::Result<()> {
    let mut models = Vec::new();
    for entry in fs::read_dir(model_root)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let model_name = entry.file_name().to_string_lossy().into_owned();
        let mut files = Vec::new();
        for file in fs::read_dir(entry.path())? {
            let file = file?;
            if file.file_type()?.is_file() {
                files.push((
                    file.file_name().to_string_lossy().into_owned(),
                    fs::read(file.path())?,
                ));
            }
        }
        files.sort_by(|left, right| left.0.cmp(&right.0));
        models.push((model_name, files));
    }
    models.sort_by(|left, right| left.0.cmp(&right.0));

    let file_count: usize = models.iter().map(|(_, files)| files.len()).sum();
    let header_len =
        4 + models.len() * (MODEL_STRING_LENGTH + 4) + file_count * (MODEL_STRING_LENGTH + 4 + 4);
    let mut header = Vec::with_capacity(header_len);
    let mut data = Vec::new();
    u32_le(&mut header, models.len());
    for (model_name, files) in &models {
        fixed_string(&mut header, model_name);
        u32_le(&mut header, files.len());
        for (file_name, bytes) in files {
            fixed_string(&mut header, file_name);
            u32_le(&mut header, header_len + data.len());
            u32_le(&mut header, bytes.len());
            data.extend_from_slice(bytes);
        }
    }
    assert_eq!(header.len(), header_len);
    header.extend_from_slice(&data);
    fs::write(output, header)
}

fn merge_archives(output: &Path, libraries: &[PathBuf]) -> io::Result<()> {
    match fs::remove_file(output) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let mut script = Vec::new();
    writeln!(script, "CREATE {}", output.display())?;
    for library in libraries {
        writeln!(script, "ADDLIB {}", library.display())?;
    }
    writeln!(script, "SAVE")?;
    writeln!(script, "END")?;
    let mut child = Command::new("xtensa-esp32s3-elf-ar")
        .arg("-M")
        .stdin(Stdio::piped())
        .spawn()?;
    child.stdin.take().unwrap().write_all(&script)?;
    let status = child.wait()?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other("xtensa ar MRI archive merge failed"))
    }
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=platform");
    println!("cargo:rerun-if-changed=vendor/models");
    println!("cargo:rerun-if-changed=vendor/esp-sr/src/model_path.c");
    println!("cargo:rerun-if-changed=vendor/esp-sr/src/esp_mn_speech_commands.c");
    println!("cargo:rerun-if-changed=vendor/cjson-1.7.19/cJSON.c");
    println!("cargo:rerun-if-changed=vendor/esp-sr/include/esp32s3/esp_aec.h");
    println!("cargo:rerun-if-changed=vendor/esp-sr/lib/esp32s3");
    println!("cargo:rerun-if-changed=vendor/dl_fft/dl_fft");
    println!("cargo:rerun-if-changed=vendor/esp-dsp/esp-dsp/modules/math/sqrt");

    if !cfg!(feature = "esp32s3") {
        return;
    }
    let target = env::var("TARGET").unwrap_or_default();
    assert_eq!(
        target, "xtensa-esp32s3-none-elf",
        "feature `esp32s3` requires target xtensa-esp32s3-none-elf"
    );

    let root = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let sr = root.join("vendor/esp-sr");
    let sr_lib = sr.join("lib/esp32s3");
    let sr_include = sr.join("include/esp32s3");
    let sr_source_include = sr.join("src/include");
    let cjson = root.join("vendor/cjson-1.7.19");
    let fft = root.join("vendor/dl_fft/dl_fft");
    let dsp = root.join("vendor/esp-dsp/esp-dsp");
    let platform = root.join("platform/include");

    let official_libraries: Vec<PathBuf> = [
        "libesp_audio_processor.a",
        "libwakenet.a",
        "libvadnet.a",
        "libmultinet.a",
        "libnsnet.a",
        "libc_speech_features.a",
        "libflite_g2p.a",
        "libfst.a",
        "libhufzip.a",
        "libdl_lib.a",
    ]
    .iter()
    .map(|name| sr_lib.join(name))
    .collect();

    let source_files = [
        fft.join("dl_rfft_f32.c"),
        dsp.join("modules/math/sqrt/float/dsps_sqrt_f32_ansi.c"),
        sr.join("src/model_path.c"),
        sr.join("src/esp_mn_speech_commands.c"),
        cjson.join("cJSON.c"),
    ];
    for required in official_libraries.iter().chain(source_files.iter()) {
        assert!(
            required.is_file(),
            "missing vendored file: {}",
            required.display()
        );
    }

    pack_models(&root.join("vendor/models"), &out.join("srmodels.bin"))
        .expect("failed to pack vendored ESP-SR models");

    let mut native = cc::Build::new();
    native
        .compiler("xtensa-esp32s3-elf-gcc")
        .archiver("xtensa-esp32s3-elf-ar")
        .include(&platform)
        .include(&sr_include)
        .include(&sr_source_include)
        .include(&cjson)
        .include(&fft)
        .include(fft.join("base"))
        .include(fft.join("base/isa"))
        .include(dsp.join("modules/math/sqrt/include"))
        .include(dsp.join("modules/dotprod/include"))
        .include(dsp.join("modules/common/include"))
        .define("CONFIG_IDF_TARGET_ESP32S3", "1")
        .define("CONFIG_IDF_TARGET_ESP32", "0")
        .define("CONFIG_IDF_TARGET_ESP32P4", "0")
        .define("CONFIG_IDF_TARGET_ESP32S31", "0")
        .flag("-mlongcalls")
        .flag("-ffast-math")
        .flag("-fgnu89-inline")
        .flag("-ffunction-sections")
        .flag("-fdata-sections")
        .flag("-O2")
        .warnings(false)
        .file(fft.join("dl_fft_f32.c"))
        .file(fft.join("dl_rfft_f32.c"))
        .file(fft.join("base/dl_fft_base.c"))
        .file(fft.join("base/dl_fft2r_fc32_ansi.c"))
        .file(fft.join("base/dl_fft4r_fc32_ansi.c"))
        .file(fft.join("base/isa/esp32s3/dl_fft2r_fc32_aes3.S"))
        .file(fft.join("base/isa/esp32s3/dl_fft4r_fc32_aes3.S"))
        .file(dsp.join("modules/math/sqrt/float/dsps_sqrt_f32_ansi.c"))
        .file(root.join("platform/dsps_dotprod_f32_ansi.c"))
        .file(sr.join("src/model_path.c"))
        .file(sr.join("src/esp_mn_speech_commands.c"))
        .file(sr.join("src/esp_sr_debug.c"))
        .file(cjson.join("cJSON.c"))
        .file(root.join("platform/platform_shim.c"))
        .file(root.join("platform/sr_adapter.c"))
        .compile("esp_sr_baremetal_deps");

    let mut group = vec![out.join("libesp_sr_baremetal_deps.a")];
    group.extend(official_libraries);
    merge_archives(&out.join("libesp_sr_algorithms.a"), &group)
        .expect("failed to merge ESP-SR archives");
    println!("cargo:rustc-link-search=native={}", out.display());
    println!("cargo:rustc-link-search=native={}", sr_lib.display());
    // A single indexed archive resolves mutually dependent upstream objects
    // without forcing unused algorithms into AEC-only firmware.
    println!("cargo:rustc-link-lib=static=esp_sr_algorithms");
}
