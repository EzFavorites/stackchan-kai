# 第三方组件声明 / Third-party notices

`esp_sr_sys` 自己写的 Rust 代码按 `MIT OR Apache-2.0` 发布（见 `Cargo.toml` 的
`license` 字段）。但这个 crate **把若干第三方组件一起打进了发布包** —— 它们各有各的
许可，其中一份还带使用范围限制。用之前请读完这一页。

The Rust code in `esp_sr_sys` is licensed `MIT OR Apache-2.0`. However this crate
**bundles third-party components** in its published `.crate` archive. They carry
their own licenses, and one of them has a field-of-use restriction. Please read
this page before depending on it.

---

## ⚠ Espressif MIT License —— 有使用范围限制

**组件**：`vendor/esp-sr/`（预编译静态库 `lib/esp32s3/*.a`、头文件、`src/`）
以及 `vendor/models/`（唤醒词 / 命令词 / 降噪模型数据）。

**版权**：Copyright (c) 2018 ESPRESSIF SYSTEMS (SHANGHAI) PTE LTD
**许可原文**：`vendor/esp-sr/LICENSE`

这是**乐鑫自己的 MIT 变体**，不是标准 MIT。关键差别在第一句：

> Permission is hereby granted **for use on all ESPRESSIF SYSTEMS products**, in
> which case, it is free of charge, to any person obtaining a copy of this
> software … to deal in the Software without restriction …

也就是说：授权是**绑定在乐鑫芯片上**的。在 ESP32 系列上用没问题（这个 crate 本来
也只能编到 `xtensa-esp32s3-none-elf`），但**不要**把这些二进制拿去跑在别家硬件上，
那超出了授权范围。

This is Espressif's own MIT variant, **not** plain MIT: the grant is conditioned on
use with Espressif products. Using it on non-Espressif hardware is outside the
grant.

---

## Apache License 2.0

| 组件 | 路径 | 说明 |
|---|---|---|
| ESP-DSP | `vendor/esp-dsp/` | 只用到 `modules/math/sqrt` 和 `modules/dotprod` |
| dl_fft | `vendor/dl_fft/` | FFT，源码头部标了 `SPDX-License-Identifier: Apache-2.0` |

许可原文见 `vendor/esp-dsp/esp-dsp/LICENSE`。

## MIT License

| 组件 | 路径 |
|---|---|
| cJSON 1.7.19 | `vendor/cjson-1.7.19/` |

Copyright (c) 2009-2017 Dave Gamble and cJSON contributors。
许可原文见 `vendor/cjson-1.7.19/LICENSE`。

---

## 发布包里**没有**什么

为了压到 crates.io 的 10 MiB 上限，下面这些**不在**发布包里（本地开发树里还有）：

* `vendor/esp-sr/lib/` 和 `include/` 下除 `esp32s3` 之外的八块芯片 —— 一共 113 MB。
  `build.rs` 开头就断言目标必须是 `xtensa-esp32s3-none-elf`，那八份在这个 crate 里
  **没有任何代码路径能用到**，所以这不是"为了塞进去而阉割功能"。
* `vendor/es8311-official/`、`vendor/esp_codec_dev-1.3.1/`（均 Apache-2.0）——
  `build.rs` 和 `src/` 都没有引用它们，是历史遗留。
* 各 `*.zip` —— 解压后的源码就在旁边，压缩包是重复的。

将来要加别的芯片，把对应目录从 `Cargo.toml` 的 `exclude` 列表里去掉即可。
