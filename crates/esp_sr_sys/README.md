# esp_sr_sys

Espressif **ESP-SR** 的裸 FFI 层，面向 `no_std` 的 ESP32-S3。官方的预编译静态库、
头文件和模型数据都**打包在这个 crate 里**，不需要 ESP-IDF，也不需要另外下载。

大多数人要的是上层的安全封装：[`ember_esp_sr`](https://crates.io/crates/ember_esp_sr)。
只有在需要直接碰 `esp_aec_*` / `esp_wn_*` / `esp_mn_*` 这些 C 符号时才直接用这个。

```toml
[dependencies]
esp_sr_sys = { version = "0.1", features = ["esp32s3"] }
```

## 前提

* target 必须是 `xtensa-esp32s3-none-elf` —— `build.rs` 开头就断言这一点
* `PATH` 里要有 `xtensa-esp32s3-elf-gcc` / `xtensa-esp32s3-elf-ar`
  （espup 装的工具链自带）
* 需要一个兼容 C 的 allocator（比如 `esp-alloc` 的 `compat` feature）

`build.rs` 会编几个 C 文件（cJSON、dl_fft、esp-dsp 的 sqrt/dotprod、ESP-SR 的
`model_path.c`），把官方的 10 个 `.a` 一起重打成一个静态库，并把模型打包成
`srmodels.bin`。

## 发布包里带了什么

只带 **esp32s3**。上游 `vendor/esp-sr/lib/` 下有九块芯片、一共 126 MB，而 crates.io
单包上限是 10 MiB —— 但 `build.rs` 本来就只认 esp32s3，另外八块在这个 crate 里没有
任何代码路径能用到，所以去掉它们**不减少任何可用功能**。

打包后约 6.4 MiB（压缩）。

## 许可 —— 请读

Rust 代码是 `MIT OR Apache-2.0`。但这个 crate **把第三方二进制一起发出去了**：

| 组件 | 许可 |
|---|---|
| `vendor/esp-sr/`、`vendor/models/`（乐鑫预编译库 + 模型） | ⚠ **Espressif MIT** —— 授权**绑定在乐鑫芯片上**（"for use on all ESPRESSIF SYSTEMS products"） |
| `vendor/esp-dsp/`、`vendor/dl_fft/` | Apache-2.0 |
| `vendor/cjson-1.7.19/` | MIT |

在 ESP32 系列上用没问题；**别把这些二进制拿去跑在别家硬件上**，那超出了乐鑫的授权
范围。逐项说明见 [`THIRD-PARTY-NOTICES.md`](THIRD-PARTY-NOTICES.md)（跟着一起打包）。
