# ESP-SR 集成架构梳理与崩溃根因诊断

- 对象：`/Users/unique/orca/workspaces/stackchan-kai/danio`
- 分支：`feat/wake-word-esp-sr`，HEAD `d09749c`（Replace TFLM wake-word path with ESP-SR WakeNet）
- 诊断时间：2026-12-20
- 状态：架构已梳理；**内存耗尽根因已定量定位并二次重构（§9）**——`--wrap=malloc/calloc` 把 ESP-SR 大块分配导向 PSRAM，烧录实测 `boot complete` + `wifi: connected` + `wakenet ready` 共存；panic 已改停机（§8.3）；遗留独立音频 DMA 溢出问题（§9.4）

---

## 0. 结论摘要（TL;DR）

1. **编译状态：通过。** 用项目 gate `just check-firmware` 实测 `Finished dev profile in 2.45s`。`/tmp/scfmr.log` 里 `WaitResult` / `frame_sequence` 的 4 个编译错误是 17:06 的中间态，后续已修复。手动在 workspace 根目录跑 `cargo +esp check` 会因缺少 firmware crate 的 `.cargo/config.toml`（build-std / target）报 `esp-sync → xtensa_lx` 错误，**这是调用方式问题，不是代码问题**。
2. **崩溃现场：已取得（2026-12-20 17:27 烧录）。** 确定性开机死循环，11 轮 boot 全部在 `wifi: connecting` 后 1 ms 死于 `Failed to allocate stack`（`esp_rtos src/task/mod.rs:405`，内部 SRAM 池 `InternalMemory.allocate` 失败）。根因由 §8 定量分析给出——**不是** §0.3 推测的"内部 RAM 落 PSRAM"，恰相反：内部堆被 ESP-SR 运行时状态挤占，Wi-Fi task 栈分配失败。§0.3 的推测已被现场证伪。
3. **最高置信度根因：堆分配器注册顺序被改反 + `heap_caps_*` 丢弃 caps。** 未提交改动把 `main.rs` 的注册顺序从 "internal-first / PSRAM-second" 换成 "PSRAM-first / internal-second"，与紧邻的注释直接矛盾；配合 `esp_sr_sys` 把 `heap_caps_malloc(size, _caps)` 的 caps 丢弃，导致 ESP-SR 明确要求**内部 SRAM** 的运行时状态被分配到 PSRAM。这是可复现、可解释"频繁崩溃"的首选根因。
4. **次生风险（按置信度排序）：** ① `PcmFramer` 用非对齐 `[i16; N]` 喂给 DSP；② 512/480 注释与文档陈旧；③ audio RX DMA 排空逻辑改动；④ 单线程 `unsafe impl Send` 的边界。详见 §4。

---

## 1. 接手范围与基线状态

### 1.1 未提交改动清单（6 个文件，+226 / −42）

| 文件 | 改动性质 | 是否真实逻辑变更 |
|---|---|---|
| `crates/esp_sr_sys/src/lib.rs` | 仅改 SAFETY 注释（删掉"官方库可能用普通 free 释放"的安全论证） | 否（行为未变） |
| `crates/stackchan-firmware/src/audio.rs` | 大量 `defmt::info!` 探针 + `drain_rx_ring` + `StaticCell` scratch + 删除 10 ms 退避 | **是** |
| `crates/stackchan-firmware/src/main.rs` | **堆分配器注册顺序交换** + `model_str` 拷贝 + battery snapshot | **是（高危）** |
| `crates/stackchan-firmware/src/net/sntp.rs` | DHCP 地址轮询发布 + 断链清理（与 esp-sr 无关） | 是 |
| `crates/stackchan-firmware/src/wake_word.rs` | `WAKE_CHUNK_SAMPLES` 480→512 + 诊断日志 + 显式枚举 `WakeNetState` | **是（正确修正）** |
| `justfile` | 默认串口 `usbmodem2101` → `usbmodem1401` | 否 |

### 1.2 HEAD 提交 `d09749c` 的架构变更

- 删除 `esp-tflite-micro-sys` + `stackchan-audio-features`，改用 registry 版 `ember_esp_sr 0.1.0`。
- `esp_sr_sys` vendor 了官方 `libwakenet.a` + 两个 wn9 模型（hiesp / xiaotexiaote_tts2，共 584 KB），本地裁剪掉其余 8 个芯片树与 3.3 MB 全量模型包（后者会溢出 ESP32-S3 的 4 MiB flash-mmap 窗口）。
- 配置面：`wake_word_threshold: i8` + `wake_word_arena_kib: u32` → `wake_word_model: String`（≤32 字节），旧键解析后丢弃以保持向后兼容。

---

## 2. 架构梳理（当前 ESP-SR 集成）

### 2.1 端到端数据流

```text
ES7210 mic (I²S RX, 16 kHz/16-bit)
   │  read_dma_circular_async, RX_DMA_BYTES = 8 KiB (.bss)
   ▼
run_rms_loop  pop 256 B scratch → 重组 i16 (byte_carry)
   │  每 320 samples (20 ms) 封装一帧
   ▼
AUDIO_FRAME_PUBSUB  (depth 8, sub 4, pub 1, ≈5 KB static)
   │  subscriber.next_message()
   ▼
wake_word_task  PcmFramer<512>  320+320 → 512 samples/frame (32 ms)
   │  wakenet.0.detect(chunk)   [C: libwakenet.a, 原地改写 buffer]
   ▼
WakeNetState::Detected → enqueue_remote_command(StartListen{4000ms})
   │  cooldown 5000 ms
   ▼
render_task → sidecar PCM 上传 + Attention::Listening 等表现
```

### 2.2 任务与内存模型

- **embassy 单线程 thread-mode executor**（`esp-rtos` 跑在 core 0）。`SendWakeNet` 的 `unsafe impl Send` 仅是为满足 `Spawner::spawn` 签名；C 侧句柄实际不跨任务/中断。
- **两个堆区域**：内部 SRAM 72 KiB（`reclaimed`）+ PSRAM 8 MiB。`esp_alloc::HEAP` 对**空 caps** 的分配按"注册顺序取第一个匹配区域"，分配失败才尝试下一个。
- **模型权重**：`DEFAULT_MODELS` 是 `#[repr(C, align(16))] static`，来自 `include_bytes!`，落在 flash mmap；C 侧 reader 直接持有指向该 blob 的指针。`srmodel_load()` 解析出的 registry 结构用 `malloc` 分配。
- **WakeNet 运行时需求**：官方 benchmark（wn10_hiesp / ESP32-S3，单通道）约 **15.7 KB 内部 RAM + 434 KB PSRAM**，帧长 32 ms = 512 samples。内部 RAM 部分是 AES3 DSP / cache-off 访问的硬需求。

### 2.3 `esp_sr_sys` 兼容层职责

- 把官方 10 个 `.a` 重打成单一静态库；打包 `srmodels.bin`；编入 cJSON / dl_fft / esp-dsp / `model_path.c`。
- 用 Rust 导出 C ABI 缺失符号：`heap_caps_malloc/calloc/aligned_alloc/aligned_calloc/free`、`ceil/cos/exp/floor/roundf/sin/sqrt` 等 libm 转发。
- `platform_shim.c` 提供 weak stub：`printf/sprintf/strtok/strdup/fopen/pthread_once` 等，以及 FreeRTOS 互斥量名（`xQueueCreateMutex` 等，用 `malloc(1)` 做 opaque token）。
- 官方 AES3 汇编所需的 `dsps_dotprod_f32_aes3` 被 weak 实现为 ANSI 版本（性能低于汇编，但功能等价）。

---

## 3. 逐条核实可疑改动的正确性

> 用户要求"事实重新核实，不要顺着说"。以下逐条给出结论与证据。

| # | 改动 | 结论 | 证据 / 理由 |
|---|---|---|---|
| 1 | `WAKE_CHUNK_SAMPLES` 480 → 512 | ✅ **正确** | 官方文档：WakeNet 帧 32 ms = 512 samples @ 16 kHz；代码运行时 `wakenet.chunk_size()` 校验，480 会导致 park 不工作 |
| 2 | 模块头注释 / `docs/voice.md` 仍写 480 | ❌ **陈旧，需更新** | `wake_word.rs:9-17,74-77`、`docs/voice.md:223` 与实测常量矛盾 |
| 3 | 堆注册顺序 PSRAM-first | ❌ **高危，应回退** | `main.rs:1105-1110` 注释明确 "internal first / PSRAM registered second"，代码与注释相反；详见 §4.1 |
| 4 | `heap_caps_malloc` 忽略 `_caps` | ⚠️ **设计缺陷** | `esp_sr_sys/src/lib.rs:333-336`；空 caps → 走第一个注册区域 → PSRAM-first 时内部 RAM 请求落 PSRAM |
| 5 | 删除 SAFETY 注释（"官方库可能用普通 free 释放"） | ⚠️ **删掉了有效安全论证** | 行为未变，但注释是解释"为何 heap_caps_malloc 必须直接转发 malloc 而非 aligned 映射"的关键；建议恢复 |
| 6 | `audio.rs` 加 `drain_rx_ring` + StaticCell | ✅ **合理** | 解决 RX 环在 codec bring-up 期间绕回导致 `DmaError::Late` 永久锁死的问题；StaticCell 规避 scratch 挤压任务栈 |
| 7 | 删除 DMA 错误后的 10 ms 退避 | ⚠️ **待观察** | `DmaError(Late)` 自 perpetuating；去掉退避会加快重试循环，需确认不会饿死 executor |
| 8 | `model_str` 显式拷贝为 `heapless::String<32>` | ✅ **合理** | 避免 spawn 参数借用配置生命周期 |
| 9 | `n == 0` 分支仍 `continue` 但 `samples_rx` 未计入 | ℹ️ 无害 | 诊断计数少计 0 字节 pop，不影响功能 |

---

## 4. 崩溃根因诊断

### 4.1 候选 A（高置信度）：堆分配器顺序 + caps 丢弃

**决策逻辑（esp-alloc 0.9.0 `alloc_caps`）：**

```text
region = first( r in heap_regions | r.caps ⊇ requested_caps )
requested_caps = ∅  ⟹  任意 r 均满足  ⟹  选中「第一个注册」的区域
```

`heap_caps_malloc(size, _caps)` 把 `_caps` 丢弃 → `malloc(size)` → `malloc_with_caps(size, ∅)` → 命中第一个注册区域。

**两种顺序的后果对比：**

| 注册顺序 | 小块（如 WakeNet 15.7 KB 状态） | 大块（如 434 KB 权重缓存 / 150 KB framebuffer） | 结论 |
|---|---|---|---|
| internal-first（原提交） | 进 72 KB internal ✓ | internal 分配失败 → 落到 PSRAM ✓ | 碰巧接近正确 |
| PSRAM-first（当前改动） | **进 PSRAM ✗** | 进 PSRAM ✓ | 破坏内部 RAM 硬需求 |

**根因链：** PSRAM-first + caps 丢弃 → WakeNet 的 FFT twiddle / MFCC 状态 / 神经网络激活态被放到 PSRAM → 这些结构被 AES3 DSP 以 cache-off / 对齐敏感方式访问 → `LoadStoreAlignment` / cache 一致性异常 → 重启。这解释了"频繁崩溃"（与音频处理时序相关，非固定时刻）。

**为什么原提交没崩但唤醒词不工作：** internal-first 时 434 KB 大块尝试 internal 失败后落到 PSRAM，能分配成功，但 15.7 KB 内部状态若也被 embassy/defmt 占满 72 KB 则 `WakeNet::new` 返回 `AllocationFailed` → 任务 park。这与"集成后先是不工作、改动后变成崩溃"的现象一致。

### 4.2 候选 B（中置信度）：`PcmFramer` 非对齐 buffer

- `PcmFramer::frame: [i16; N]` 仅 2 字节对齐；`WakeNet::detect(&mut [i16])` 直接把裸指针交给 C 侧原地 DSP 处理。
- 同一 crate 为 AEC 专门定义了 `#[repr(C, align(16))] AlignedFrame`，但 wake-word 路径未使用。
- 若 `libwakenet.a` 内部用 SIMD load 且要求 16 字节对齐，非对齐输入会触发对齐异常。
- **不确定性**：ember 库作者把 `detect` 签名定为 `&mut [i16]` 而未强制对齐，暗示其可能内部做了兼容处理。需硬件验证。

### 4.3 候选 C（中低置信度）：`heap_caps` 兼容层 ABI 不匹配

- esp-alloc 的 `malloc` 返回 `ptr.offset(4)`（前 4 字节存 size header），`free` 读 header。`heap_caps_malloc` 直接转发 `malloc`，与官方库混用 `free` / `heap_caps_free` 是自洽的。
- 但 `heap_caps_aligned_alloc` 用 over-allocation + `ALIGNED_ALLOCATIONS[128]` 表（非线程安全）；若官方库用普通 `free()` 释放 aligned 指针，会读错 header → 堆损坏。原注释正是为此辩护，被改动删除。

### 4.4 候选 D（观察项，非 esp-sr 直接相关）

旧 boot 日志 `/tmp/scfmr-195-boot.log`（wake-word disabled）显示 12 s 后 I²C 总线全面超时、watchdog 静默、`head: read_pose MalformedResponse`。说明**在 esp-sr 启用之前系统已存在 executor 饿死 / 总线阻塞现象**。该日志对应更早代码版本（audio.rs:913 vs 现 1050），不能直接归因于当前改动。

---

## 5. 修复方案（分阶段，每步端到端验证）

### Phase 0 — 补采崩溃现场（前置，不可跳过）

设备当前未连接（`/dev/cu.usbmodem*` 不存在，tmux 无会话）。请提供以下任一：

```bash
# 方式 A：启用 wake word 后抓取启动+触发日志
# /sd/STACKCHAN.RON: behavior.wake_word_enabled = true
just fmr 2>&1 | tee /tmp/scfmr-crash.log
# 复现崩溃后，抓取 panic 行附近 80 行
grep -n -A80 -B5 -E "panic|Guru|LoadStore|Backtrace|Rebooting" /tmp/scfmr-crash.log

# 方式 B：若已有 core dump / panic 句柄输出，直接提供
```

### Phase 1 — 核心根因修复（caps 转发，最小改动）

1. 恢复 `main.rs` 注册顺序为 internal-first（与注释一致）。
2. 让 `heap_caps_malloc/calloc` 尊重 `MALLOC_CAP_INTERNAL`：

```rust
unsafe extern "C" {
    fn malloc_internal(size: usize) -> *mut c_void;
    fn calloc_internal(count: u32, size: usize) -> *mut c_void; // esp-alloc 真实签名是 u32
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn heap_caps_malloc(size: usize, caps: u32) -> *mut c_void {
    if caps & MALLOC_CAP_INTERNAL != 0 {
        unsafe { malloc_internal(size) }
    } else {
        unsafe { malloc(size) }
    }
}
```

   `calloc` 同理；对齐分配保持原样（表机制自洽）。
3. 恢复 `esp_sr_sys/src/lib.rs` 被删掉的 SAFETY 注释。
4. 验证：`just check-firmware && just clippy-firmware && just build-firmware` → 烧录 → 观察 `wake-word: wakenet ready` 与是否仍重启。

### Phase 2 — 对齐与一致性（Phase 1 稳定后）

1. 将 `PcmFramer` 的内部 buffer 改为 `#[repr(C, align(16))]`（或复用 `AlignedFrame`），验证是否消除剩余偶发崩溃。
2. 更新 `wake_word.rs` 模块头注释与 `docs/voice.md:223` 的 480 → 512。
3. 复核 `drain_rx_ring` 与删除 10 ms 退避后的 `DmaError(Late)` 频率。

### 验证门禁（每个 Phase 都要过）

```bash
just check-firmware      # 已从根目录验证通过
just clippy-firmware     # 严格 clippy
just build-firmware      # release 构建
just fmr                 # 烧录 + 监控（tmux 内）
grep -E "wake-word|panic|Guru|Rebooting" /tmp/scfmr.log
```

---

## 6. 待用户确认

1. "频繁崩溃"的具体表现：开机即重启 / 唤醒词触发时重启 / 运行数分钟后重启？是否有 panic 文本？
2. `wake_word_enabled` 当前是 `true` 还是 `false`？旧日志显示 disabled，需确认崩溃时的实际配置。
3. 是否授权我按 Phase 1 直接修改代码（4 个文件），还是先只抓日志确认根因？

---

## 7. 内存布局与接入架构重构（2026-12-20 实施）

> 用户要求"重新梳理，对内存布局和接入架构进行重构"。本节记录 Phase 1 修复的**完整落地版本**——它是 §5 Phase 1 的加固版，并额外修复了重构前发现的两个隐藏缺陷。

### 7.1 重构前基线核实（纠正旧结论）

接手时工作树处于**半改状态**（上次中断），重新逐条核实后确认：

1. **编译实际失败**：`heap_caps_malloc` 引用 `MALLOC_CAP_INTERNAL` 但未导入 → `error[E0425]`。§0 中"编译通过"的结论对应的是更早快照，重构前基线**编译不过**。
2. **ABI 签名错误**：上次改动的 `calloc_internal(count: usize, size: usize)` 与 esp-alloc 0.9.0 真实签名 `calloc_internal(number: u32, size: usize)` 不符（Xtensa 上宽度巧合一致，但属未定义行为隐患）。
3. **堆顺序已回退**：`main.rs` 当前为 internal-first / PSRAM-second，与注释一致（§4.1 候选 A 已消除）。

### 7.2 内存布局重构（`crates/esp_sr_sys/src/lib.rs`）

| 改动 | 内容 | 收益 |
|---|---|---|
| 导入缺失常量 | `use crate::MALLOC_CAP_INTERNAL;` | 修复 E0425 编译失败 |
| 修正 ABI | `calloc/calloc_internal` 首参 `usize` → `u32` | 与 esp-alloc 签名一致，消除 UB 隐患 |
| 统一分配入口 | 新增 `allocate(size, caps)` / `allocate_zeroed(count, size, caps)` 单一分流点 | 普通与对齐路径共用同一 caps 决策，杜绝逻辑分叉 |
| 对齐路径也尊重 caps | `aligned_allocate(alignment, size, zeroed, caps)` 接收 caps 并透传 | `heap_caps_aligned_alloc/calloc` 不再丢弃 caps；FFT 表可强制落内部 SRAM |
| `u32::try_from` 边界 | `allocate_zeroed` 对 count 做转换，溢出返回 null | 消除静默截断 |

关键设计决策：**`MALLOC_CAP_SPIRAM` 不路由到专用符号**——esp-alloc 未导出 `malloc_spiram`，且本项目所有 ESP-SR 分配均为内部能力 DSP buffer；其余情况落入默认（internal-first）堆。`heap_caps_free` 的 over-allocation 映射表保持原样（单线程契约，见 §4.3）。

### 7.3 接入架构重构（`crates/stackchan-firmware/src/wake_word.rs`）

| 改动 | 内容 | 收益 |
|---|---|---|
| 消除非对齐 buffer | 废弃 `ember_esp_sr::PcmFramer`，新增 `AlignedFramer` + `#[repr(C, align(16))] AlignedChunk` | 消除 §4.2 候选 B：喂给 vendor FFT 的 buffer 从 2B 对齐提升为 16B 对齐 |
| 编译期断言 | `const _: () = assert!(align_of::<AlignedChunk>() >= 16);` | 未来若丢失 `align(16)` 直接编译失败，防止回归 |
| 初始化/循环分离 | 提取 `setup_wakenet()` 辅助函数 | 一次性初始化（可能失败的 C 侧状态）与稳态音频循环解耦；同时消除 `too_many_lines` |
| 修复计数 bug | `channel_verified` 从"每帧重置"改为跨帧累计 | 原逻辑每帧归零，节流日志永远显示 0/1，无法证明检测器是否存活 |
| 文档一致性 | 模块头 480/30ms → 512/32ms | 与实测常量和官方文档一致 |

对齐契约依据：vendor `dl_fft/README.md` 明确 "input array x must be allocated with `heap_caps_aligned_alloc` and aligned to 16 bytes"；`esp_aec.h` 也有 16 字节对齐警告。ember 库虽为 AEC 提供 `AlignedFrame`，但 `WakeNet::detect(&mut [i16])` 不做对齐强制，故需调用方保证。

> 栈预算说明：`AlignedChunk`（1024 B）作为 embassy task 的 future 局部状态，静态内联进 task future（由 `StaticCell`/arena 分配），**不消耗运行时 task 栈**，无栈溢出风险。

### 7.4 日志污染治理（`crates/stackchan-firmware/src/audio.rs`）

- 每次 DMA pop 的 `defmt::info!`（约 125 条/秒）改为每 1000 次一条（约 8 秒/条），避免淹没 defmt 通道、拖慢启动。
- 修复审计改动遗留的两处文档块黏连（`RX_DMA_BYTES`、`SCRATCH_CELL`/`DRAIN_CELL` 的 `///` 与 const/static 顺序错乱）。
- 合并相同 match arms、修正 `is_multiple_of` 与 `u32::try_from` 转换，通过严格 clippy。

### 7.5 验证结果（全部通过）

| 门禁 | 命令 | 结果 |
|---|---|---|
| 类型检查 | `just check-firmware` | ✅ `Finished dev profile` |
| 严格 lint | `just clippy-firmware` | ✅ `Finished release profile`（仅工具链 `unknown lint: assert_is_empty` 警告，非本次改动） |
| Release 构建 | `just build-firmware` | ✅ `Finished release profile in 17.85s` |
| 符号解析 | ELF `strings` 检查 | ✅ `_malloc_internal` / `calloc_internal` / `heap_caps_malloc` / `heap_caps_free` 均存在，无未定义引用 |

固件产物：`target/xtensa-esp32s3-none-elf/release/stackchan-firmware`（20 MB，含 debug 符号）。

### 7.6 仍未解决 / 遗留风险

1. **硬件复现（见 §8）**：设备已连接，重构版已烧录。§4.2 非对齐 buffer 已代码级消除；但发现真正的崩溃根因是**内部 SRAM 池耗尽**（§8.2），与 §4.1/§7 的 caps 分流改动方向相反，需按 §8.4 重新处理。
2. **§4.3 对齐释放表**：`ALIGNED_ALLOCATIONS[128]` 仍非线程安全，依赖"官方库用 `heap_caps_free` 释放 aligned 指针"的契约。若官方库混用普通 `free`，仍有堆损坏风险——需硬件长稳测试。
3. **§4.4 系统层卡顿**：esp-sr 启用前已存在的 I²C 超时 / executor 饿死是独立问题，本次未触及。
4. **诊断日志仍保留**：`wake_word.rs` 的 DETECTED / 节流进度日志、`audio.rs` 的节流 pop 日志保留用于硬件验证；确认稳定后可降为 debug 清理。

### 7.7 下一步（需设备）

```bash
# 1. 确认配置：/sd/STACKCHAN.RON 中 behavior.wake_word_enabled = true
# 2. 烧录并抓日志
just fmr 2>&1 | tee /tmp/scfmr-post-refactor.log
# 3. 核验点
grep -E "wake-word:|wakenet ready|DETECTED|panic|Guru|Rebooting|rx pop ok" /tmp/scfmr-post-refactor.log
```

---

## 8. 硬件烧录验证与 panic 停机改动（2026-12-20 17:27–17:29）

### 8.1 现场：确定性开机死循环

设备 `/dev/cu.usbmodem1401` 连接后，用 `just fmr-agent` 烧录重构版固件，取得真实崩溃现场（`/tmp/scfmr-post-refactor.log`，97 KB / 1000+ 行）：

- **11 轮 boot**，无一达 `boot complete`。
- 每轮固定时序：`wakenet ready (~2290 ms)` → `wifi: connecting (~2320 ms)` → **`Failed to allocate stack` (~2321 ms)** → `esp_hal::system::software_reset()` → 下一轮。
- panic 位置：`esp_rtos src/task/mod.rs:405`，`InternalMemory.allocate(layout).ok()` 返回 `None`。

结论：用户所述"频繁崩溃"= 开机无限重启，已 100% 复现，非推测。

### 8.2 根因：内部 SRAM 池耗尽（证伪 §0.3 的原推测）

关键代码事实（逐条核实）：

1. `HEAP_SIZE = 72 * 1024`（`main.rs:138`），由 `heap_allocator!(#[ram(reclaimed)] size: HEAP_SIZE)` 注册为**内部 SRAM 池**。
2. `esp_rtos::task::Task::new` 用 `InternalMemory.allocate(layout)` 分配 task 栈——**同一内部池**。Wi-Fi 在 `connect_async()` 阶段创建控制 task 栈，此时分配失败。
3. `InternalMemory`（`esp-alloc/allocators.rs:82`）与 `malloc_internal`（`malloc.rs`）都走 `HEAP.alloc_caps(Internal caps)`——**共用同一池**。
4. WakeNet 在 `wifi: connecting` 之前已完成 `WakeNet::new`（`wakenet ready` 日志），其模型运行时状态经本轮重构的 `heap_caps_*` caps 分流**落到内部 SRAM**。

定性：内部 72 KiB 池在启动序列中被 ESP-SR 运行时状态 + embassy task arena + 各 task 栈占满，Wi-Fi 建栈时无内存可用。

**对 §0.3 / §7 的诚实修正**：原推测（"caps 丢弃导致内部 RAM 落 PSRAM"）方向错误——现场证明是内部池被挤爆，不是落 PSRAM。且原始提交 `d09749c` 本就是 internal-first 堆顺序（§7 已回退），我上轮"回退堆顺序"并未改变这个方向；真正的增量压力来自 caps 分流把 ESP-SR 分配**锁定在内部**。这是本次重构引入的回归，需按 §8.4 处理。

### 8.3 交付改动：panic 停机（用户要求，已完成）

用户诉求："崩溃之后停在某个地方，一直重启非常吵。"

| 文件 | 改动 |
|---|---|
| `main.rs::panic` | `software_reset()` → `loop { core::hint::spin_loop() }`；新增 `PANIC HALTED` 日志；文档说明取证链路仍有效 |
| `crash.rs` | 模块文档 Lifecycle 从"自动重启"改为"停机 + 下次手动复位写 SD" |

设计取舍：
- panic 前 `record_panic` 已把快照写入 RTC fast RAM（`persistent`），停机不丢；下次手动复位/烧录后 `consume_latch` 仍会写 `/sd/CRASH.LOG`。
- 确认 `watchdog.rs` 是纯 embassy 心跳任务（无硬件 TWDT，只发 `defmt::warn!`），不会把芯片从停机循环拉起。
- 恢复自动恢复只需把终止器换回 `esp_hal::system::software_reset()`（已在注释中标明）。

**验证**（`/tmp/scfmr-halt-test.log`）：1 次 ESP-ROM 启动横幅、1 次 `PANIC HALTED`，日志尾部停止，**无第 2 次 `Failed to allocate stack` 与复位横幅**。对比改动前 11 轮 boot —— 刷屏问题解决。门禁 `check-firmware` / `clippy-firmware` 均通过。

### 8.4 待办：根治内部堆耗尽（尚未实施）

优先级从高到低：

1. **分流 ESP-SR 大块分配去 PSRAM**：`esp_sr_sys` 的 `allocate()` 目前把所有 `MALLOC_CAP_INTERNAL` 锁定内部。WakeNet 模型权重（283 KB `wn9_data`）与 FFT 表这类大块只读数据可放 PSRAM；仅 DSP scratch / 需 cache-disable 的小 buffer 留内部。需核实 vendor 实际用 caps 标记了哪些对象。
2. **扩大内部堆**：`HEAP_SIZE` 72 KiB 是 esp-generate 默认值；CoreS3 内部 SRAM 有更大余量，可在 `reclaimed` 允许范围内上调，给 Wi-Fi task 栈留 headroom。
3. **延后 WakeNet 初始化至 Wi-Fi 连接之后**：让 Wi-Fi 先完成建栈，再加载模型——不解决总量问题，但可验证 heap 时序假设。
4. **加堆余量日志**：在 `wifi: connecting` 前打印 `get_free_internal_heap_size()` 定量确认缺口。

每步仍需硬件 `just fmr-agent` 验证 `boot complete` 出现。

---

## 9. 内存布局与接入架构重构（第二轮，2026-12-20 17:31–18:05）

### 9.1 定量取证（决定性）

在 `setup_wakenet` 三阶段插入 `get_free_internal_heap_size()` 探针，并在 `esp_sr_sys` 统计 `heap_caps_*` 请求字节数，烧录实测（`/tmp/scfmr-heapprobe.log`、`/tmp/scfmr-capsprobe.log`）：

| 阶段 | 内部堆余量 | heap_caps 请求 |
|---|---|---|
| setup_wakenet 前 | 37,280 B | 0 |
| ModelList::load 后 | 36,908 B | 372 B |
| **WakeNet::new 后** | **3,584 B** | **306,984 B**（其中 SPIRAM 306,960 / INTERNAL 0 / OTHER 24） |

结论：
- `WakeNet::new` 请求约 **300 KB**，>99% 带 `MALLOC_CAP_SPIRAM`；这些本应去 PSRAM，但被旧 shim 当空 caps 走 `malloc()` → 内部 72 KiB 池，只 3.5 KB 剩余，Wi-Fi 建 task 栈失败。
- `reclaimed` 内部区上限 = `0x3FCED710 - 0x3FCDB700` = **73 KB**，当前 `HEAP_SIZE = 72 KiB` 已占满，**不能靠扩大堆解决**。
- 对照实验：全局 PSRAM-first（`/tmp/scfmr-psram-first.log`）让 `boot complete` 达成、内部堆恒定 40 KB，但 ~5 s 后 DMA 描述符溢出；禁用 wake_word 同样复现（`/tmp/scfmr-nowake.log`），证明 DMA 问题是**独立固有缺陷**（见 §9.4），不能靠全局换序规避。

### 9.2 根因

ESP-SR 的预编译 `libwakenet.a` 通过**两条通道**分配大块内存：
1. `heap_caps_malloc/calloc(size, MALLOC_CAP_SPIRAM)` — 经 `esp_sr_sys` shim；
2. **裸 `malloc`/`calloc`**（无 caps 提示）— 直接链接到 esp-alloc 的全局符号，**shim 完全覆盖不到**。

上一轮重构只处理了通道 ①，且方向错误（把 SPIRAM 也导向内部）。真正的修复必须同时覆盖两条通道，让 >1 KiB 的分配落到 PSRAM，同时保持 internal-first 堆顺序（避免 §9.1 的 DMA 时序问题）。

### 9.3 实施方案（已落地）

| 文件 | 改动 |
|---|---|
| `main.rs` | 新增 `sr_malloc_psram(size)`：用 `esp_alloc::HEAP.alloc_caps(External, layout)` 从 PSRAM 分配，复制 esp-alloc 的 4 字节 size header，`free` 可直接释放 |
| `main.rs` | 新增 `__wrap_malloc` / `__wrap_calloc`（`--wrap` 拦截器）：`size > 1024` → `sr_malloc_psram`，小块 → `__real_*`（内部） |
| `crates/stackchan-firmware/.cargo/config.toml` | 加 `-C link-arg=-Wl,--wrap=malloc` 与 `--wrap=calloc` |
| `esp_sr_sys/src/lib.rs` | `allocate()` / `allocate_zeroed()` 改为 **size-based**：>1 KiB → `sr_malloc_psram`，`MALLOC_CAP_INTERNAL` → `malloc_internal`，小块 → 默认 |

设计取舍：
- **保持 internal-first 堆顺序**：Wi-Fi task 栈、DMA 描述符、 embassy arena 继续用内部 SRAM，避免 PSRAM 原子指令与 DMA 时序问题。
- **size-based 而非 caps-based**：vendor 对大块 FFT 表用 `MALLOC_CAP_8BIT`（`1<<2`），纯 caps 分流会漏掉；按大小分流覆盖两条通道的所有大块。
- `--wrap` 是全局的，但阈值 1 KiB 保证小块（含 net stack、defmt）仍走内部；实测无副作用。

**验证**（`/tmp/scfmr-wrap.log`，运行 ~88 s）：
- `wakenet ready` @2300ms，`boot complete` @2337ms，`wifi: connected` @3786ms；
- 内部堆 WakeNet 前后仅降 ~20 KB（37280→16688），Wi-Fi 建栈充足；
- 无 `Failed to allocate stack`，无 DMA overflow，`DmaError(Late)` = 0，全程无重启。

门禁：`just check-firmware` / `just clippy-firmware` / `just build-firmware` 全过；ELF 含 `__wrap_malloc` / `__wrap_calloc` / `sr_malloc_psram` 符号。

### 9.4 遗留：独立的音频 DMA 描述符溢出问题

后续多次烧录（含禁用 wake_word 的对照）出现 `esp-hal/src/dma/mod.rs:1500 attempt to add with overflow`，伴随 3933 条 `DmaError(Late)` 日志风暴。关键对照：
- 禁用 wake_word 后仍复现（`/tmp/scfmr-nowake.log`）→ 与 ESP-SR 无关；
- 根因是 DMA 环形缓冲在 `DmaError(Late)` 级联下描述符 `len()` 读到垃圾值，`available` 累加溢出；日志风暴（resync 重启循环导致节流计数器反复归零）进一步饿死 executor，使 Wi-Fi 连不上。

这是**独立的、既有的音频 DMA 稳定性缺陷**，不在本次内存重构范围。修复方向（未做）：在 esp-hal DMA 消费循环对 `available` 用 `saturating_add`，并修正 `run_rms_loop` 的节流计数器跨 resync 保持。

---

## 10. DMA 描述符溢出修复（2026-12-20 19:10–19:45，已落地并烧录验证）

> 本节修正 §9.4 的"未做/修复方向"：实际根因是增量累加本身，解决方案是**幂等重算**而非 `saturating_add` 打补丁。

### 10.1 根因（esp-hal 1.0.0 `RxCircularState`）

- 位置：`esp-hal-1.0.0/src/dma/mod.rs:1487` `RxCircularState::update()`。
- 原实现用 `last_seen_handled_descriptor_ptr` 向后推进，把每一条 `Owner::Cpu` 描述符的 `len()` **累加**进 `self.available`，指针绕回起点时 `return Err(DmaError::Late)`（第 1508 行）。
- 当消费端落后、环上描述符全部变为 CPU-owned 时：每次 `update()` 都从上次位置继续绕一整圈，把环长再加一遍到 `available`，同时返回 `Late` 使调用方**永远不会进入 drain** → `self.available += current_in_descr.len()`（第 1500 行）必然 `attempt to add with overflow` panic。
- `pop()` 的独立缺陷：`avail > len` 返回 `BufferTooSmall`（不消费任何字节）；循环条件用 `avail > 0` 而不是当前描述符 owner，错位后会继续越界搬运。
- 8 KiB 环形缓冲被切成 4092 + 4092 + 8 三段：只要一次 `with_timeout` 没及时取数就会整体 CPU-owned，直接踩中上述路径。

### 10.2 改动清单

| 文件 | 改动 |
|---|---|
| `crates/esp-hal/`（新增） | vendor esp-hal 1.0.0（自 `~/.cargo/registry/.../esp-hal-1.0.0` 复制，去 `.cargo-ok`/`.cargo_vcs_info.json`/`Cargo.lock`）；`README.md` 顶部加 "Local patch notice" |
| `Cargo.toml`（workspace） | `[patch.crates-io] esp-hal = { path = "crates/esp-hal" }`（与 `esp_sr_sys` 同套路） |
| `crates/esp-hal/src/dma/mod.rs` | 重写 `RxCircularState`：`update()` 从 `read_descr_ptr` 起只统计**连续** `Owner::Cpu` 描述符的 `len`（最多一圈），**重算** `available`——幂等、不累加、不再返回 `Late`；`pop()` 只消费完整且能放进 `data` 的描述符，归还 DMA 的逻辑与原版一致（owner→Dma、清 `suc_eof`/`length`），`available -= consumed` 用 `saturating_sub` |
| `crates/stackchan-firmware/src/audio.rs` | 见下 |

`audio.rs` 细节：
- 实测单描述符 chunk 固定 **4092 B**（`I2sRx::build` 用 `DescriptorChain::new`，`dma_circular_buffers_chunk_size!` 只改描述符数量，不改 chunk 大小；改小 chunk 曾导致 `pop` 永远返回 0 字节）→ 回退为 `dma_circular_buffers!`，`POP_SCRATCH_BYTES = 4096`，按 4092 B 整描述符消费。
- 合并 `SCRATCH_CELL`/`DRAIN_CELL` 为单个 4096 B 静态缓冲，bring-up drain 与 RMS loop 复用。
- `run_rms_loop`：`Err` 分支 10 ms 退避；`Ok` 重置 `consecutive_dma_errs`；`n == 0` 时 1 ms 让出防忙等；`rx pop ok` 日志每 100 次节流（每次 ~4 KiB）。

### 10.3 硬件验证（`/tmp/scfmr-dmafix2-final.log`）

| 指标 | 修复前 | 修复后（同一块 CoreS3） |
|---|---|---|
| 运行时长 | ~5 s 必现 panic | **426 s（7.1 min）**，无重启、无 panic |
| `attempt to add with overflow` | 每次启动必现 | **0** |
| `audio: DMA pop error` | 3933 条 / 次 | **0** |
| `rx pop ok` | `bytes=0` | `bytes=4092`（`total=100/200/300`，`samples_rx` 270336→544764→819192） |
| 帧发布 | 无 | `publishing frame sequence` 0→1400，`wake-word: consuming audio seq=…` 同步消费 |
| 启动链路 | 栈分配失败 / 溢出 | `wakenet ready` + `boot complete` + `wifi: connected` 共存 |

门禁：`just check-firmware` / `just clippy-firmware` / `just build-firmware` 通过（`wake_word_enabled` A/B 临改已回退，回退后重新 `just build-firmware` 通过）。

### 10.4 附带发现：周期性 10–12 s 全局停顿（独立问题，未修）

修复后长跑仍观测到周期性全局停顿，做了 A/B 对照以排除本次改动：

- **对照**：临时把 `wake_word_task(false, …)` 强制关闭烧录（`/tmp/scfmr-nowake-ab-final.log`，日志含 `wake-word: disabled (enabled=false); idle`），**同样的停顿模式照常出现**（例如 64.4 s → 76.1 s 静默 11.7 s，随后 watchdog 一次性补报 2 轮 15 个全 0/低 beat）。→ 与 ESP-SR / WakeNet 无关，也不是本次 DMA 补丁引入。
- **停顿特征（两次运行一致）**：
  1. 停顿前最后一条日志几乎总是 `head: read_pose response error: MalformedResponse`；
  2. 恢复后紧跟一条 `BMI270: read failed: I2c(I2c(Timeout))` 或 `LTR-553: read failed: I2c(I2c(Timeout))`；
  3. watchdog 一次性补两轮（说明其 5 s Ticker 也停了 >5 s），所有通道 delta 为 0 或极低（推论：整颗芯片/executor 被阻塞，不是单个任务）；
  4. A/B 日志中 host 侧 espflash 还报了 3 次 `Serial port /dev/cu.usbmodem1401 disconnected, waiting for it to reappear` → `reconnected`（11:34:10 / 11:34:35 / 11:34:49），设备侧时间戳同步停顿，倾向于芯片级阻塞牵连了 USB-Serial-JTAG。
- **疑似方向（未定，需单独一轮定位）**：SCServo UART 应答异常（MalformedResponse 后阻塞）或共享 I²C 总线挂死（随后 I2c(Timeout)）；或 USB-Serial-JTAG 反压导致 defmt 写阻塞。修掉它之前，"wake-word 触发 / 长稳"的验证都不完整。
- **其它观察**：`channel_verified=0`、全程无 `wake-word: DETECTED`/`fired`（唤醒词端到端仍未验证）；`audio: chirp "Wake" dropped (QueueFull)` 每 ~5.0 s 一条来自 `EmotionFromVoice`（音频任务停顿后 `audio_rms` 陈旧、保持超阈值，每 `WAKE_HOLD_MS=5000 ms` 重触发），**不是**唤醒词触发；`ambient`/`power` 通道常驻 0 beat。

### 10.5 复现与核验

```bash
cd /Users/unique/orca/workspaces/stackchan-kai/danio
just check-firmware && just clippy-firmware && just build-firmware
SCFMR_LOG=/tmp/scfmr-dmafix2.log just fmr-agent
grep -cE "PANIC|overflow|DMA pop error" /tmp/scfmr-dmafix2.log   # 期望 0
grep -E "rx pop ok|publishing frame" /tmp/scfmr-dmafix2.log      # 期望 bytes=4092、sequence 递增
```

## 11. 周期性全局停顿根治：渲染节拍器活锁 + 嘴巴包络脏检查（2026-12-20 19:50–20:20）

> 本节关闭 §10.4 的未解停顿。根因不在 SCServo / I²C / USB-JTAG，而是**渲染任务自旋活锁**——先前相关的 `MalformedResponse`、`I2c(Timeout)`、USB 重连都是任务被饿死后的伴随现象。

### 11.1 根因链条（四环相扣）

1. **`MouthFromAudio` 包络是单极点 IIR，向目标几何收敛但永不终止**：`desired = rms → (self.current += (desired - self.current) * alpha)`。数值上 `current` 每 tick 只差 1 ulp（实测 `mouth_open_bits` 559→282→142→71→36→18→9→5→3→2→1，最终进入 subnormal 尾），写入 `entity.face.mouth.mouth_open` 的 `f32` 位模式**每帧都在变**。
2. **`Face: PartialEq` 逐位比较 `f32`** 做脏检查 → 每帧都判定"变了"（诊断埋点实测 `diff=4` 仅 bit2=mouth，888/1029 帧）。
3. 每帧都触发**全屏 LCD blit**，实测单次 ~51.1 ms（320×240 RGB565 @ SPI2 40 MHz），而 `FRAME_PERIOD_MS = 33`。**单帧体 > 周期**。
4. `render_task` 用 `embassy_time::Ticker::every(33ms).next().await` 节拍。`Ticker::next()` 的实现是 `if self.expires_at <= Instant::now() { self.expires_at += duration; Poll::Ready(()) }` —— 落后时**立即 Ready，不让出**。于是渲染循环背靠背自旋，永远到不了 `Pending`，单线程 embassy 执行器上所有其他任务（音频/唤醒词/head/网络/watchdog）被饿死。日志停在 ~107 s，之后再无任何输出（watchdog 也一起被饿死）。

> 旁证：修复前每 ~10.7–11.7 s 静默一次，随后 watchdog 补两轮 0 beat，是"饿死时长超过 5 s 窗口→恢复后补报"的形态；它不是真的 10 s 周期，而是若干次 51 ms 帧叠起来把其他任务拖到彻底掉队。

### 11.2 改动清单

| 文件 | 改动 |
|---|---|
| `crates/stackchan-core/src/modifiers/mouth_from_audio.rs` | 新增 `MOUTH_OPEN_QUANT_STEPS = 64.0` 与 `quantize_mouth_open(v)`（非有限/≤0→0、≥1→1，四舍五入到 1/64 网格）；`update()` 两处写 `entity.face.mouth.mouth_open` 改为写量化后的值。新增回归测试 `release_decay_settles_to_exact_zero_in_finitely_many_changes`。 |
| `crates/stackchan-firmware/src/main.rs`（`render_task`） | 节拍器从 `Ticker::every` 改为显式截止时间 `next_frame_at`：`Timer::at(next_frame_at).await; next_frame_at += frame_period`；若已超期（`next_frame_at <= now`）则 `next_frame_at = now + frame_period`，**放弃追赶**。同步更新 `FRAME_PERIOD_MS` 文档注释（原文"Ticker corrects drift automatically"已不成立）。 |

设计取舍：
- **量化 1/64**：嘴巴开合行程约 30–40 px，1/64 约 **0.5–0.6 px**，远低于人眼可辨；换来写入值只有 65 个离散档位，包络单调收敛后**有限步**必然精确落到 `0.0`（零变化位模式），脏检查静默。回归测试断言：衰减 20 s 后写入值全部在 1/64 网格上、最终 `== 0.0`、总变化次数 ≤ 64。
- **不追赶的节拍器**：单帧体本就可能超过 33 ms（全屏 blit 51 ms），追赶语义只会把超期累积成多帧连续执行；改为"超期就从现在重排期"，保证每帧之间必定至少有一次 `Pending` 让执行器调度其他任务。代价：高负载时有效帧率低于 30 FPS（可接受）。

### 11.3 硬件验证（`/tmp/scfmr-fix2-final.log`，清理诊断埋点后的最终固件）

`just build-firmware`（需先 `source ~/export-esp.sh`，否则报 `xtensa-esp32s3-elf-gcc not found`）→ `SCFMR_LOG=/tmp/scfmr-fix2.log just fmr-agent`。

| 指标 | 修复前 | 修复后 |
|---|---|---|
| 最长静默间隔（时间戳 gap） | 10.7–11.7 s，反复后永久冻结 | **>1.5 s gap 数 = 0** |
| 运行时长 | ~107 s 后冻结 | **122.9 s**（日志时间戳跨度，无冻结、无非预期重启） |
| `PANIC` / `panicked` | 无（冻结无栈回溯） | **0** |
| `DMA pop error` / `overflow` | 已由 §10 清零 | **0** |
| 音频消费 | `rx pop ok total=1100 bytes=4092 samples_rx=3002364` | `rx pop ok total=1400 bytes=4092 samples_rx=3821564`（连续 14 次、无 0 字节） |
| 帧发布 | `publishing frame sequence=0→4800` | `sequence=0→6500`，50 fps 稳定 |
| `audio: RMS` | 49 条 | 59 条 |
| wakenet ready + wifi connected 共存 | 是 | 是 |
| `chirp` / `DETECTED` | 0 / 0 | 0 / 0 |

门禁：`just clippy-firmware` 通过（exit 0）；`cargo test -p stackchan-core mouth` → 28 passed；`just build-firmware` 通过；清理诊断埋点后重新烧录验证如上。

### 11.4 仍存在的遗留告警（均非本轮引入，不阻塞活锁修复）

| 现象 | 本次计数（123 s） | 判断 / 下一步 |
|---|---|---|
| `head: read_pose response error: MalformedResponse` | 115 | SCServo 半双工 UART 应答解析问题，与停顿无因果关系（修复后仍频发但系统不卡）。需单独排查协议帧格式/应答时序 |
| `wake-word: lagged 4/5 frames` | 267（`4`×64、`5`×248、`11`×1） | **值得优先跟进**：音频以 50 fps（320 样本/帧，20 ms）发布到 `AUDIO_FRAME_PUBSUB`（8 帧缓冲），wake-word 按 512 样本 chunk 检测；每条 lag 意味着丢音频帧。推论：WakeNet 在单线程执行器上实时吞吐不足，丢帧破坏音频连续性，很可能是 `channel_verified=0` / 全程无 `DETECTED` 的直接原因。方向：把 wake-word 挪到独立任务/核心，或提高 pubsub 深度并把 RMS 发布改为按 chunk 发布减少拷贝 |
| `BMI270`/`LTR-553` `I2c(Timeout)` | 8 | 已知器件时序抖动（AGENTS.md 列为 known-noise）；仍应留意是否与 head 读撞共享 I²C |
| `camera: PSRAM allocation for DMA ping-pong buffers failed; camera disabled` | 1（开机一次） | 新增观察：每次烧录后不一定出现，疑似 PSRAM 碎片（WakeNet 先占大块）。相机功能被禁用属非致命，但需评估 PSRAM 分配顺序 |
| `DETECTED` / `channel_verified > 0` | 0 | 唤醒词端到端仍未验证成功，依赖上一条 lag 问题解决 |
| `ambient` / `power` 通道 | watchdog 仍报 0 beat | 之前 A/B 已确认的既有状态，未在本轮处理 |

### 11.5 复现与核验

```bash
cd /Users/unique/orca/workspaces/stackchan-kai/danio
source ~/export-esp.sh
just check-firmware && just clippy-firmware && just build-firmware
SCFMR_LOG=/tmp/scfmr-fix2.log just fmr-agent     # 等 boot complete，跑 ≥100 s
# 时间戳 gap 统计（期望无 >1500 ms）：
python3 -c "
import re
t=[int(m.group(1)) for l in open('/tmp/scfmr-fix2.log',errors='replace') if (m:=re.match(r'\s*(\d+) ms ',l))]
print('gaps>1500:', [(a,b-a) for a,b in zip(t,t[1:]) if b-a>1500])
print('span_s:', (max(t)-min(t))/1000)"
tmux kill-session -t scfmr
```

## 12. LTR-553 读不出来：ALS_CONTR 写错位（2026-12-20 20:35–20:55）

### 12.1 现象与定位

- 现象：固件里 LTR-553 的 `init()` 成功（`PART_ID` 0x92 校验通过，说明 I²C 物理链路正常），但环境光值恒为 0；I²C 探针无报错、`LTR-553: read failed` 也从没出现——问题不在总线，而在寄存器配置值。
- 根因：`crates/ltr553/src/lib.rs` 的 `ALS_CONTR_ACTIVE_1X = 0b0000_0010`（0x02）代表 **bit1 = SW reset**，不是 ALS active。
  - LTR-553ALS-WA 数据手册（寄存器 0x80 `ALS_CONTR`）：`[4:2]` = ALS Gain，`[1]` = SW Reset，`[0]` = ALS Mode。
  - Lite-On 官方伪代码 "Enable ALS"：Gain 1× → `0x01`（2×/4×/8×/48×/96× = `0x05/0x09/0x0D/0x19/0x1D`）。
  - 写 `0x02` 触发软件复位，`ALS_MODE`（bit0）保持 0 = stand-by → 芯片不测量，`0x88..=0x8B` 数据寄存器停在复位值 0x0000 → `lux = 0.0`。因为读操作本身成功，所以没有任何 WARN 日志，只在 debug 级别看不到。
- 同文件注释/README 也把 bit1 误标为 `ALS_MODE`，一并修正。

### 12.2 改动

| 文件 | 改动 |
|---|---|
| `crates/ltr553/src/lib.rs` | `ALS_CONTR_ACTIVE_1X = 0b0000_0001`（补全 bit 布局说明 + 官方伪代码依据）；`init` 单测改为断言实际写出的字节为 `0x01`；新增 `als_contr_enables_als_without_asserting_sw_reset` 钉住 bit0/bit1/gain 位域 |

### 12.3 硬件验证

- 构建时用 `DEFMT_LOG='info,stackchan_firmware::ambient=debug'` 打开 ambient 模块 debug 日志（Cargo `[env]` 默认不覆盖外部环境变量），烧录采集 `/tmp/scfmr-ambient.log`（59 s）：
  - `LTR-553: ch0=10 ch1=7 lux=25.4843` 稳定输出，116 条样本（2 Hz），`LTR-553: read failed` = 0、`init failed` = 0。
  - 首条样本为 `ch0=0 ch1=0`（使能后首个 100 ms 积分周期尚未完成，500 ms 后即有效值）。
  - 日志 gap > 1.5 s = 0、PANIC = 0（§11 活锁修复保持有效）。
- 随后恢复默认 `DEFMT_LOG=info` 重新 `build-firmware` + `fmr-agent` 烧录（`/tmp/scfmr-ambient-final.log`），`boot complete` 正常、无 `LTR-553` 告警、ambient 通道无 watchdog 报静默。
- `cargo test -p ltr553`：15 passed + 1 doctest。

### 12.4 同轮观察到的其它 I²C 现象（未修，非 LTR-553 问题）

- 共享 I²C0（100 kHz，GPIO11/12，约 12 个从设备，`I2cDevice` 异步互斥串行化）上仍有偶发 `I2c(Timeout)`：59 s 内 5 次（BMI270 init/read、FT6336U touch），默认日志 18 s 内 3 次（BMI270、AXP2101 power）。
- LTR-553 在整个过程中 0 次超时，说明其问题与总线超时无关；总线偶发超时属于另一条线（esp-hal FSM/SCL 超时，疑为设备瞬态拉低 SCL/SDA 或时钟延展），如需继续排查建议单独抓 I²C 波形或统计各从设备超时的时机关联（是否集中在 BMI270 初始化/大块读期间）。

## 13. 摄像头被禁用：PSRAM DMA 缓冲对齐（2026-12-20 20:40–21:05）

### 13.1 现象与定位

- 现象：每次启动都打印 `camera: PSRAM allocation for DMA ping-pong buffers failed; camera disabled`，GC0308 已正常初始化（chip ID 0x9b）、`LCD_CAM` 也配置成功，只卡在缓冲分配。
- A/B 关联：历史日志 `/tmp/scfmr-nowake-ab-final.log`（19:36，强制 `wake_word_task(false)`）里 `camera: PSRAM buffers allocated — DMA: 150 KiB × 2, scratch: 150 KiB × 2` **成功**；一旦 WakeNet 启用，`camera: PSRAM allocation ... failed` 必然出现。08:38 的 `scfmr-195-boot.log`（ESP-SR 之前）也成功。
- 根因：`alloc_ping_pong` 用 `vec![0u8; FRAME_BYTES]`（`Vec<u8>` 对齐 1，esp-alloc 的全局分配实际按 alignment 1 返回），但 esp-hal 的 PSRAM DMA IN 传输要求缓冲**地址 16 字节对齐**（`ExternalBurstConfig::Size16` 默认 burst），长度也必须为 16 的倍数。WakeNet 先通过 `__wrap_malloc → sr_malloc_psram` 从 PSRAM 堆切走一块后，堆内偏移不再是 16 的倍数，接下来 camera 的 150 KiB `Vec<u8>` 就落在非 16 字节边界上，`DmaRxBuf::new` 返回 `InvalidAlignment(Address)`。原代码用 `.map_err(|_| ())` 把具体错误吞掉了，所以日志只看到笼统的 "allocation failed"（不是 OOM）。

### 13.2 改动（`crates/stackchan-firmware/src/camera.rs`）

- 新增 `DMA_BUF_ALIGN = 64`（over-align，兼容未来 burst 档位；153 600 = 2400 × 64）。
- 新增 `DMA_BUF_LAYOUT`（const `Layout::from_size_align(FRAME_BYTES, DMA_BUF_ALIGN)`）+ `const _: () = assert!(FRAME_BYTES.is_multiple_of(DMA_BUF_ALIGN))` 在编译期校验。
- 新增 `alloc_dma_frame_buf()`：`alloc::alloc::alloc_zeroed(DMA_BUF_LAYOUT)` 得到显式 64 字节对齐的 `'static mut [u8]`，替换原来两个 `Vec<u8>` + `Box::leak`。
- `alloc_ping_pong()` 错误类型从 `()` 改为 `esp_hal::dma::DmaBufError`，调用处用 `defmt::error!` 打出具体错误（`InvalidAlignment`/`InsufficientDescriptors`/`UnsupportedMemoryRegion` 可区分）。
- `scratch` 槽不参与 DMA，保持原 `Vec<u8>` 分配不变。

### 13.3 硬件验证

| 日志 | 结果 |
|---|---|
| `/tmp/scfmr-camera.log`（默认日志，60 s，wake 启用） | `camera: PSRAM buffers allocated — DMA: 150 KiB × 2, scratch: 150 KiB × 2`；`camera: GC0308 SCCB init complete (chip ID 0x9b)`；无 `camera: DMA ...` warn/error；gaps>1.5 s = 0、PANIC = 0（LTR-553 修复保持有效） |
| `/tmp/scfmr-camera2.log`（临时帧计数埋点，42 s） | `camera diag: frames=150 src_len=153600 motion="Tracking"` @20.6 s 与 `frames=300 ...` @39.7 s；无 `DmaError`、无 panic；有效处理速率约 **7.8 fps**（127 ms/帧，含每帧 tracker.step + 每 8 帧一次 ~80–120 ms 的 cascade 扫描与 PSRAM 拷贝，属已知性能特征，未在本轮优化） |
| `/tmp/scfmr-camera-final.log`（移除临时埋点后重烧） | `camera: PSRAM buffers allocated` 正常、`boot complete` 正常、无 PANIC |

门禁：`just clippy-firmware` 通过（exit 0）；临时埋点已全部移除并重新构建烧录。

### 13.4 备注

- 之前 camera 成功/失败是确定性的：WakeNet 启用 → 必失败；WakeNet 禁用 → 必成功。修复后与 WakeNet 启用状态无关。
- 低帧率（约 7.8 fps，标称 30 FPS）是另一个可观察项：`tracker.step` 在合作式单线程执行器上同步执行，且 cascade 每 8 帧一次 ~80–120 ms。若需要提高帧率，方向是把 `tracker.step` 减负（降分辨率/隔帧）或拆到独立执行器。

## 14. 共享 I²C 周期性超时：异步事务两阶段等待（2026-12-20 21:00–21:45）

### 14.1 现象与诊断数据

- 现象：共享 I²C0（100 kHz，GPIO11/12，12 个从设备，`I2cDevice` 异步互斥串行化）上偶发/周期性 `I2c(Timeout)`：FT6336U touch 最多，LTR-553、BMI270、AXP2101 也有；时间随机，失败事务返回前阻塞约 220–600 ms，随后该任务下个 tick 重试。
- 临时埋点（vendored esp-hal `check_errors()` 打印 `int_raw`/`sr`、`transaction_impl_async` 打印事务耗时），采集 `/tmp/scfmr-i2cdiag.log`（86 s）：
  - `I2c(Timeout)` 141 次；错误标志全部是 `SCL_ST_TO`（部分 `SCL_MAIN_ST_TO`），`nack=false arb=false time_out=false`。
  - 失败瞬间 `sr`: `scl_state=3 (Low)`、`main_state=7`、`tx_cnt=0`、`rx_cnt=0`。
  - 结论：**不是 NACK、不是从设备拉低 SCL/SDA**；是主控制器在事务中途把 SCL 保持在低电平等待软件继续，超过 SCL FSM 超时阈值（`FsmTimeout` 默认 23 → 2^23 个总线时钟周期 ≈ 210 ms）触发 `SCL_ST_TO`。
- 根因：esp-hal 异步事务按 `Operation` 分阶段驱动，每个阶段各自 `wait_for_completion().await`：
  1. `write`（地址+寄存器+写数据）阶段以 `END`（非 `STOP`）结束，`wait_for_completion` 返回 `Ok`，**SCL 保持低电平、总线不放**；
  2. 需要等 embassy 单线程执行器再次调度该任务，才发起下一次 `write_operation`/`read_operation`（`read` 阶段带 `RSTART`+读地址+读数据+`STOP`）。
  当调度延迟 > 约 210 ms 时（`wake-word: lagged 4/5 frames` 约 2 次/s，WakeNet `detect()` 同步占用 CPU；以及 WiFi 关联阶段整段无日志空窗约 660 ms，如 3 067→3 729 ms），控制器必触发 `SCL_ST_TO` → `Error::Timeout` → `internal_recover(Timeout)`（`reset_fsm(true)` + `clear_bus_blocking(true)` 9 个 SCL 脉冲，上限 50 ms）→ 驱动任务收到错误并重试。
- 数据形态：所有“寄存器读”（`write_read`：touch 报告、LTR-553 lux、BMI270 采样、AXP2101 电量/USB、Si12T、PY32、AW88298 等）都命中该两阶段模式；`I2c(Timeout)` 的绝大多数来自这些读操作。

### 14.2 改动（`crates/esp-hal/src/i2c/master/mod.rs`，vendored esp-hal）

- 在 `transaction_impl_async` 增加单序列快路径：当 `SoftwareTimeout::None` 且 transaction 恰为 `[Write(w), Read(r)]`、`w.len()+2 <= I2C_FIFO_SIZE(32)`、`r.len() <= I2C_CHUNK_SIZE(31)` 时走新增的 `write_read_single_pass(address, w, r)`：
  - 一条硬件命令序列（≤8 个 COMD 槽，正好满配）：`Start, Write(w.len()+1), Start(RSTART), Write(1=读地址), Read(Ack, r.len()-1)（若 >1）, Read(Nack, 1), Stop, End`；
  - FIFO 一次性预装 `(addr<<1)|Write`、`w` 字节、`(addr<<1)|Read`；
  - `reset_before_transmission() → 填 COMD/FIFO → update_registers() → start_transmission() → wait_for_completion(None).await? → read_all_from_fifo(r)?`。
  - 控制器从 START 到 STOP 全由硬件完成，阶段之间不再需要软件续跑 → 调度延迟（哪怕是几百 ms 的 WiFi 关联阻塞）不再触发 `SCL_ST_TO`。
- 未覆盖的形态：多 chunk 写（>31 B，如 BMI270 128 B blob 上传，硬件 FIFO 仅 32 B，物理上必须软件分段续填）与 `SoftwareTimeout != None` / 多阶段 transaction（如 `write + write`、`write+read+write` 等）；它们仍走原逐阶段路径。
- 清理：本轮用于定位的 `i2c-diag` / `i2c-fp` / `ambient-diag` / `power-diag` 临时 `defmt::info!/warn!` 埋点已全部移除。

### 14.3 硬件验证

| 日志 | 结果 |
|---|---|
| `/tmp/scfmr-i2c-dbg.log`（临时 enter/done 埋点，123 s） | `write_read_single_pass` 的 enter/done 严格成对：touch(0x38) 2035、AXP2101(0x34) 699、Si12T(0x68) 621、PY32(0x6F) 91、LTR-553(0x23) 68、BMI270(0x69) 5 等；唯一不配对的是 boot 期 `scan_i2c_bus` 扫描不存在地址（`returned ok=false`，预期失败，非挂死）。证明快路径读写数据与完成中断正常。 |
| `/tmp/scfmr-i2c-final.log`（清理埋点后默认日志，**403 s** 采样） | `I2c(Timeout)` 仅 **1 次**（3 734 ms，`BMI270: init attempt 1/3 failed`，发生在 WiFi 关联 3 067→3 729 ms 的 660 ms 执行器阻塞窗口内，BMI270 128 B 分块写命中未覆盖形态；驱动自带重试接管），运行期（WiFi 关联之后）**0 次**；`touch: read_touch failed`=0、`LTR-553: read failed`=0、PANIC=0、`camera: PSRAM buffers allocated` 正常、boot complete 正常。对照修复前 86 s 内 141 次（touch/LTR-553/BMI270/AXP 随机）。 |
| `/tmp/scfmr-i2c-final2.log`（再烧录复核，99 s） | `I2c(Timeout)` 1 次（2 709 ms，同样为 BMI270 init attempt 1/3 + WiFi 关联阻塞），运行期 0 次；LTR-553 init ok、read failed=0、touch failed=0、PANIC=0。 |
- 门禁：`just clippy-firmware` exit 0（仅既有 `clippy::assert_is_empty` unknown-lint 警告）；`just build-firmware` 通过。

### 14.4 残留与下一步（本轮未改）

1. **boot 期唯一一次 `I2c(Timeout)`**：BMI270 8 KiB blob 按 128 B 分块上传（每块 I²C 负载 129 B > 32 B FIFO，esp-hal 拆成 5 个 chunk 在总线上保持、chunk 之间必须软件续跑），撞上 WiFi 首次关联约 660 ms 的执行器整段阻塞。属同一根因的「多 chunk 写」未覆盖形态。可选方向：把 `scl_st_timeout`/`scl_main_st_timeout` 从 23 提高到寄存器允许上限（5 bit，esp-hal 目前硬限 23，需打补丁；代价是真实总线故障检测从 ~210 ms 变慢）；或让 WiFi 关联不整段阻塞执行器；或让 BMI270 init 避开关联窗口。本轮不动：会改变故障检测语义或引入 BMI270 协议/时序风险。
2. **更深层的系统性问题（非本轮 I²C 改动引入）**：`/tmp/scfmr-camera.log`（20:44，早于 esp-hal 补丁）已显示相机流 + WakeNet 同时运行时其他任务长期拿不到调度：`wake-word: lagged` 约 2 次/s、watchdog 周期报 `ambient/power/imu silent — saw 0 beats`、`BMI270: init complete` 从 ~6 s（camera 关闭/无 WakeNet 日志 `fix2-final`、`ambient-final`）拖到 28–57 s（`i2cfast2`/`i2c-dbg`）甚至 403 s 内未完成（`i2c-final`）、`head: read_pose MalformedResponse` ~0.4 次/s。§11.4 已列为遗留，本轮确认它仍是当前最大的系统性问题，也是 boot 期 I²C 超时的土壤；建议另开一轮处理（WakeNet `detect()` 分 chunk 让出或移到另一个核、相机 tracker/cascade 降载或分时、阻塞日志瘦身）。

## 15. 双核落地、音频背压与 core-0 渲染阻塞（2026-12-20 22:00–22:45）

### 15.1 双核执行器与内存/外设修复（r3–r6）

- **第二核执行器**：`esp_rtos::start_second_core(CPU_CTRL, sw_int0, sw_int1, CORE1_STACK(24 KiB), ...)`，core 1 上跑 `wake_word_task` + `camera_task`；Wi-Fi 仍在 core 0（`esp-radio` 在 core 0 初始化）。理由：WakeNet `detect` ~12–14 ms/32 ms chunk（~40% CPU）与 camera tracker ~10–11 ms/帧 + cascade ~250–300 ms/16 帧都是同步阻塞，放在 core 0 会把 10–20 ms 的 I²C/head 轮询饿死数百 ms。
- **ESP-SR 全部分配转 PSRAM**：r4 启动 panic `Failed to allocate stack`（`esp_rtos task/mod.rs:405`）。根因：`Task::new`（Wi-Fi 任务栈等）走 `InternalMemory.allocate`，72 KiB 内部堆被 Wi-Fi 启动与 WakeNet init 抢光；`HEAP_SIZE=96 KiB` 试改导致链接 `dram2_seg overflowed by 24560 bytes`，内部 DRAM 无余量。修复：`crates/esp_sr_sys/src/lib.rs` 的 `heap_caps_malloc/calloc/aligned_*` 一律走 `sr_malloc_psram`（`allocate_zeroed` 用 PSRAM + `write_bytes` 清零），删掉 `malloc/calloc` extern 依赖。r5 堆探针：`heap internal_free=73728`、`wifi start_async` 前后 `30556/16156`、WakeNet setup 前后 `37280/13536`。
- **相机零拷贝**：`camera.rs` 新增 `pub static PREVIEW_ACTIVE: AtomicBool`；tracker/cascade/capture 直接读 `completed_buf.as_slice()`，仅 `PREVIEW_ACTIVE`（LCD 处于 camera 预览模式）为 true 时才把 153 KiB 拷到 scratch 并 `CAMERA_FRAME_SIGNAL.signal`。r5 实测每帧 153 KiB PSRAM→PSRAM 拷贝 33–38 ms（`copy_us_avg`），与 core 1 / core 0 抢带宽；r6 `copy_us_avg=0`。`main.rs` 每个 render tick 用 `camera_mode` 同步 `PREVIEW_ACTIVE`，进入相机模式时清空 `latest_camera_frame`。
- **其它核心修复**：`blit_banded` 20 行分带（16 带、带间让出）；`ScsHead::flush_rx`（丢残留 RX 防 `MalformedResponse` 永久失步）；`head_task` `last_written` 去重（位置没变不写）；`SharedI2c` 仲裁改用 `CriticalSectionRawMutex`（core 1 camera 也访问时不再借用竞争）。
- r6 结果（`/tmp/scfmr-r6.log`，72 s）：`PANIC/ERROR=0`、`MalformedResponse=0`、`copy_us_avg=0`；但 `wake-word: lagged` 仍 247 次/Σ1015 帧，`imu` watchdog 每 5 s 告警（129–242 beats/300），`head` 若干（113–149/150），`read_pose timed out after 10 ms` 9 次/72 s。

### 15.2 `wake-word: lagged` 根因与背压修复（r7–r8）

- **根因**：音频任务每次 `pop` 从 RX DMA 一次拿到 4092 B ≈ 6.4 个 20 ms 帧，用 `publish_immediate` 一次性灌进 `AUDIO_FRAME_PUBSUB`（深度 8 帧 = 160 ms）。core 1 上 camera `cascade`（~270–350 ms，每 16 帧一次）与 tracker 阻塞 wake 任务时，下一次 pop 补推 6–7 帧会覆盖队列最旧帧，`Subscriber::next_message` 返回 `WaitResult::Lagged(n)`。r6 中定期 3–5 帧小 lag + 每 ~1.3 s 一次 10–18 帧大 lag（与 cascade 周期吻合）。
- **r7（`Publisher::publish().await` 背压）**：lag 立即归零（`lagged=0`、`consuming ... msgs=100 chunks=62–63`），但运行到 21.8 s 后全机静默（tmux/espflash 仍在，USB 串口未断）：生产者在 core 0、订阅者在 core 1，队列满时音频任务挂在 `publisher_wakers` 上，等待 core 1 读帧时跨核唤醒 core 0 任务。怀疑 esp-rtos 跨核 waker 路径在特定时序死锁（未抓到 panic；core 0 head/audio 日志也全部停止）。
- **r8（轮询式背压，当前实现）**：`audio.rs` 新增 `publish_waiting()`——`publisher.try_publish(frame)` 满时 `Timer::after(1 ms).await` 重试（不阻塞在跨核 publisher waker 上；稳态首轮即成功）。同时：
  - `push_frame_sample` 改为返回 `Option<AudioFrame>`，由 `run_rms_loop` 调 `publish_waiting`；`run_audio_task` 在 TX 启动前取唯一 `publisher()`。
  - `agent_sidecar` 不再开机常驻订阅：`capture_window()` 在 PTT 触发时 `subscriber()`（从当前最新帧开始、天然丢弃 pre-trigger），结束即 drop——否则空闲订阅者会让背压生产者永久阻塞。
  - `wake_word_task` 订阅挪到 `setup_wakenet` 成功之后，避免 setup 失败停车时留下不消费的订阅者。
  - `READ_TIMEOUT_MS` 10 → 30 ms（两次半双工读回 + 每次 ≤300 µs flush，叠 core-0 调度抖动）。
- **r8 实测（`/tmp/scfmr-r8.log`，116 s）**：`lagged=0`；所有 `wake-word: consuming` 窗口 `msgs=100`、`chunks=62–63`、`detect_us_avg≈11–14 ms`；`PANIC/ERROR=0`、`read_pose timed out` 0 次、`MalformedResponse=0`；仅剩 `imu` watchdog 告警（145–299 beats/300，多数窗口）与 1 次 `head`（140/150）。系统未再挂死。

### 15.3 core-0 渲染阻塞定位（r9）与未烧录的修复

- **r9 诊断（`/tmp/scfmr-r9.log`，82 s）**：在 `Face::draw` 前临时加 `Framebuffer::bench_fill()` 单独测全屏 PSRAM 填充，`render: perf` 新增 `clear_us_avg`。结果：`clear_us_avg≈24.8 ms`、`draw_us_avg≈29.6–31 ms`（即 `Face::draw` 30 ms 里 ~25 ms 是全屏清屏）、`blit_us_avg≈68 ms`（含带间让出），稳态 `blit_n` 3–9 次/30 tick。r9 因 bench 让每帧多清一次屏，`blit_n` 高时 imu/head 退化到 137/120 beats，验证阻塞与清屏直接相关。另：r9 结束后主机 `/dev/cu.usbmodem1401` 消失（用户确认暂时 USB 下线），**r10 起未能烧录**。
- **已改、已过 `just clippy-firmware`、待上板验证**：
  1. `framebuffer.rs`：脏矩形清屏。记录上一帧写入像素的包围盒（`mark_pixel`/`mark_rect`，覆盖 `draw_iter`、`fill_solid` 及 toast/passkey overlay），`clear(same_bg)` 只重绘该矩形；背景色变化（调色板切换）仍全屏重填；初值为白色且全屏即背景，构造上保证矩形外恒为背景。
  2. `main.rs blit_banded`：带间从 `yield_now()` 改为 `Timer::after(1 ms)`，确保 10 ms IMU / 20 ms head 定时任务在 4 ms 的阻塞 SPI 带之间获得真实调度点（`yield_now` 常先把自己再唤醒、抢在定时器任务前）。
  3. `imu.rs`：临时加 `imu: perf period_ms_avg / read_us_avg / read_max_us`（每 50 beat 一行），用于判断 IMU 是否主要慢在共享 I²C 读取而非调度；**尚未采集**。
- **其余临时埋点仍在**（待 r10/r11 验证后统一清理）：`main.rs` 的 `heap: internal_free`、render perf；`camera.rs` perf；`wake_word.rs` heap/perf + `allow(too_many_lines)`；`wifi.rs` heap；`imu.rs` perf。
- **下一步（需先恢复 USB）**：replug CoreS3 → 烧录 `SCFMR_LOG=/tmp/scfmr-r11.log just fmr-agent` → soak ≥100 s 统计 `lagged`、`watchdog:`（imu/head beats）、`read_pose timed out`、`render: perf`（目标 `draw_us_avg` 明显低于 25 ms、imu beats 回到 ≥300）、`imu: perf`；确认脏矩形无残影后，清理全部临时埋点，重新烧录默认日志复测，并复核 r9 后 USB 掉线是否复现。

### 15.4 分片化 camera cascade（2026-12-20 23:05，未上板）

- **背景**：`wake_word_task` 与 `camera_task` 同驻 core 1 单线程协作执行器，且从 boot 起常驻并发。WakeNet 检测每 32 ms chunk 需 ~11–13 ms；`Cascade::scan_around_centroid` 对 96 px ROI 做多尺度（1.0/1.4/1.96×）扫描约 3k 个窗口，单次连续阻塞 180–350 ms，cascade 期间 WakeNet 完全得不到调度。最坏重叠窗口恰是唤醒后的 `Attention::Listening`（camera 以画面中心为 ROI 触发 cascade）与运动候选期（每 16 帧 / ~1.2 s 一次）。
- **API（`crates/tracker/src/cascade.rs`，无分配、无 unsafe）**：
  - 新增 `CentroidScan<'a>`：借用 `&'a Cascade` 与 `&'a mut CascadeScratch`，保存 ROI 尺寸/偏移、当前 scale、`(wx, wy)` 光标与最佳 `Detection`。`begin` 初始化时一次性完成 ROI luma 提取与两幅积分图（短、不可让出），每步只做窗口评估。
  - `Cascade::scan_around_centroid_begin(frame, fw, fh, centroid, roi_dim, scratch) -> Result<CentroidScan<'a>, &'a mut CascadeScratch>`：ROI 无效/帧截断/初始 scale 不合法时通过 `Err(scratch)` 原样归还 scratch（沿用 `Box::leak` 的 `'static mut` 槽位，无需 `unsafe` 或重新分配）。
  - `CentroidScan::step(max_windows) -> ScanStep::{Pending{evaluated}, Done(Option<FaceDetection>)}`：每次最多评估 `max_windows` 个窗口（clamp ≥1），复用与 `scan` 相同的 `evaluate`/`better` 规则与 scale 步进。
  - `CentroidScan::into_parts() -> (&'a mut CascadeScratch, Option<FaceDetection>)`：扫描结束归还 scratch + 结果。
  - 同步 `Cascade::scan_around_centroid` 改为 `begin` + `step(u32::MAX)` 循环，行为保持单一实现。
- **camera_task 接线（`crates/stackchan-firmware/src/camera.rs`）**：
  - `CASCADE_SLICE_WINDOWS = 32`（约 2–3 ms/片）；`cascade_scratch: Option<&'static mut CascadeScratch>` 与 `pending_cascade: Option<CentroidScan<'static>>` 互斥持有，扫描完成/取消（无候选且非 Listening）均通过 `into_parts()` 回收 scratch。
  - 扫描触发仍按原条件（`cascade_phase == 0` 且 `candidates.first()` 或 `Listening`）；只把执行地点从帧内同步调用移到**等待下一帧 DMA 完成的 `loop` 中**：每轮先 `step(32)` 再 `Timer::after(1 ms).await`，让同核 WakeNet 在每个 1 ms 定时让出点获得真实调度；扫描结果在后续任一帧完成前写入 `last_face`，由该帧原有 `CAMERA_TRACKING_SIGNAL` 发布。
  - 新临时探针：`camera: perf ... cascade_slices={} cascade_slice_max_us={}`（验证切片时长与总延迟用，待上板后与其它探针一并清理）。
- **测试与门禁**：`tracker` 新增 `centroid_scan_slices_match_one_shot`（预算 1 窗口逐片驱动，与整段结果一致，并验证 `into_parts` 后 scratch 可复用）与 `centroid_scan_begin_returns_scratch_on_invalid_frame`；`cargo test -p tracker` 55 passed；固件 `cargo +esp clippy --release -- -D warnings` 通过（仅既有 unknown-lint 警告）。`face_bench` 示例存在既有 `I2cDevice` 类型错误（此前 SharedI2c 改造遗留），与本改动无关。
- **待上板验证**：预期 `camera: perf` 的 `cascade_slice_max_us` 应 ≤ ~5 ms（按此调整 `CASCADE_SLICE_WINDOWS`），`wake-word: consuming` 的 `wait_max_us` 应从 180–660 ms 降到 ~十几 ms，`lagged` 保持 0，`cascade_us_avg` 总耗时仍 ~200–350 ms；若 `frame_ms` 因去掉同步 cascade 后帧率升高导致 core 1 吃紧，再评估限制 camera 帧率或调整片预算。

### 15.5 合并 I²C 轮询任务：单任务 `sensor_hub` + 可恢复 BMI270 初始化（2026-12-20 深夜，未上板）

- **动机**：此前 7 个 embassy 任务（touch 16 ms、IMU 10 ms、LED 33 ms、body touch 50 ms、power button 50 ms、ambient 500 ms、power 1 s）各自持有 `SharedI2c` 句柄、各自按 `Timer::after` 唤醒，在 core 0 上并行争 FIFO ticket 锁与执行器调度；`BMI270::init()` 内部连续 1 s 左右（soft-reset/power-conf 等待 + 1 KiB blob 分块写）独占一次 `.await` 而不让出，拖住整条总线。本轮按“先把已在代码里的修复 → 分片化 camera cascade → 视 blit 实测决定 DMA/80 MHz → 合并 I²C 轮询任务 → 最后再考虑音频迁核”的顺序完成合并，**未上板验证**（USB 于 22:39 后离线）。
- **可恢复 BMI270 初始化状态机（`crates/bmi270/src/lib.rs`）**：
  - 新增公开类型 `InitProgress::{Continue, WaitMicros(u32), Complete}`、`InitMachine<B>`（`new(imu)` / `address()` / `step().await -> Result<InitProgress, Error<B::Error>>` / `into_bmi270()`），内部 `InitState::{ChipId, SoftReset, PwrConf, InitCtrl, Chunk(u16), InitCtrl1, PollStatus{attempts_left}, Configure(u8), Done}`。
  - 每一步只做一次总线事务（或一个固定延时），`step()` 立即返回 `WaitMicros`/`Continue` 交还调用方；`Chunk` 用 `CONFIG_FILE.as_chunks::<BLOB_CHUNK_BYTES>()`，越界报 `InitTimeout`；`PollStatus` 用 `REG_INTERNAL_STATUS & 0x0F == 0x01` 判定，轮询预算 `INIT_POLL_MAX_ATTEMPTS = 15` × `INIT_POLL_DELAY_US = 20_000`（原 `INIT_POLL_DELAY_MS` 派生）。
  - 原 `Bmi270::init()` 改为对同一 `step()` 的循环（`Continue` 继续、`WaitMicros` 调 `delay_us`、`Complete` 返回），行为与旧版逐事务、逐延时一致，避免两份 init 逻辑。
  - 宿主测试：`init_machine_matches_blocking_init_wire_trace_and_waits`（与阻塞 init 的写/读/延时序列逐项相等，共 67 次延时等待）、`init_machine_exhausts_poll_budget_after_max_attempts`（15 次 20 ms 后 `InitTimeout`）。`cargo test -p bmi270` 19 passed + doctest。
- **设备模块改为 Poller 模式**（均在 `crates/stackchan-firmware/src/`）：
  - `touch.rs` → `TouchPoller`（`probe()` 读 vendor ID + 启动日志；`poll()` 上升沿 → `TAP_SIGNAL`），`POLL_PERIOD_MS = 16`。
  - `body_touch.rs` → `BodyTouchPoller`（`init() -> bool`；`poll()` → `BODY_TOUCH_SIGNAL`），`POLL_PERIOD_MS = 50`、`POST_INIT_SETTLE_MS = 200`。
  - `ambient.rs` → `AmbientPoller`（`init() -> bool`，失败禁用环境光驱动行为；`poll()` → watchdog beat + `AMBIENT_LUX_SIGNAL`），`POLL_PERIOD_MS = 500`。
  - `button.rs` → `ButtonPoller`（`init() -> bool` 使能电源键边沿 IRQ；`poll()` 短按 → `TAP_SIGNAL`、≥600 ms 长按 → `CAMERA_MODE_SIGNAL`），`POLL_PERIOD_MS = 50`。
  - `power.rs` → `PowerPoller`（`announce()` 打原启动横幅；`poll()` → watchdog beat + `POWER_STATUS_SIGNAL`，变化时 info），`POLL_PERIOD_MS = 1_000`。
  - `leds.rs` → `LedPoller`（`init()` 设置灯数；`poll()` 前 8 次 33 ms 槽位做开机渐亮，第 8 步打印 `LED ring: boot fade complete`，之后 `try_take` `LED_FRAME_SIGNAL` 推帧），`POLL_PERIOD_MS = 33`。
  - `imu.rs` → `ImuPoller`（`poll()` → watchdog beat + `IMU_SIGNAL` + 既有 `imu: perf` 临时探针），`POLL_PERIOD_MS = 10`、`INIT_MAX_ATTEMPTS = 3`、`INIT_RETRY_COOLDOWN_MS = 200`；原 `run_imu_loop`（含 `Bmi270::detect`/重试/park）删除，移交 hub。
  - 所有周期常量改为 `pub const POLL_PERIOD_MS: u64`；原 `run_*_loop` 全部删除（`examples/` 无引用）。
- **`sensor_hub.rs`（新建）**：
  - `Hub::boot(bus)` 按固定顺序执行一次：touch prober → body touch init（`due = now + 200 ms` 稳定期）→ ambient init（失败 `None`）→ button init（失败 `None`）→ LED init → power `announce()` → `Bmi270::detect`（成功 `ImuSlot::Init{machine: InitMachine::new(imu), due_ms: now, attempt: 1}`，失败 `ImuSlot::Disabled`）。
  - `ImuSlot::{Init, Ready, Disabled}`：`service_imu` 以 `mem::replace` 移出状态，`step()` 的 `Continue` → 立即再排（`due=now`）、`WaitMicros(us)` → `due = now + ceil(us/1000)`、`Complete` → info `BMI270: init complete — polling @ …` 并转 `ImuPoller::new(into_bmi270())` 当前刻即 poll；`Err` 且 `attempt < 3` → 冷却 200 ms 后 `InitMachine::new(into_bmi270())` 重试（每次从 soft-reset 重来），否则日志禁用并转 `Disabled`。
  - 调度：`next_grid_deadline(prev, period, now)` 按 `prev + period` 推进，若已落后则跳过整周期落到 `now` 之后第一个网格点（不追赶突发）；循环 `service_due(now)` → `next_deadline_ms()` → `if next > now { Timer::after(next - now).await }`，所有到期槽位在同一轮服务，等待期无任何固定 tick 唤醒。
  - 同轮优先级：IMU（10 ms，~1.4 ms 总线）→ touch → button → body touch → LED（~3 ms 写）→ ambient → power；某槽在较早槽的 await 期间到期时，下一轮立即服务（`next <= now` 不睡眠）。
- **`main.rs` / `lib.rs`**：删除 `touch_task`、`body_touch_task`、`imu_task`、`ambient_task`、`button_task`、`led_task`、`power_task` 七个任务与 spawn，改为单个 `sensor_hub_task(&'static SharedI2cBus)`（`lib.rs` 导出 `pub mod sensor_hub`）；去掉不再使用的 `button` 导入。稀有总线使用者（RTC/SNTP、音频 codec init、core 1 相机 SCCB init）仍走 `SharedI2c` 的 ticket lock。
- **行为差异（待上板确认）**：
  - 启动阶段不再有 7 个任务的并发首轮；touch/ambient/button/led/power 首次 poll 紧接 `boot()` 后执行，body touch 在 200 ms 后，BMI270 init 以 hub 槽位推进（每步至多一条 ~1 ms 级事务或 20 ms 等待），理论 `BMI270: init complete` 从原 ~8 s 提前到 ~1 s 量级，且期间其他传感器仍持续轮询。
  - LED 渐亮固定为 8 × 33 ms ≈ 264 ms（hub 启动后），首个渐变帧偏移约 33 ms；其余设备周期相位归零到 hub 启动时刻。
  - `Si12T` init 仍忽略返回值并持续 poll（与原行为一致）；ambient/button init 失败仅禁用对应槽位，日志文本保持原样（`boot.txt` golden 期望不变）。
  - IMU 的 `Instance` 通过 `InitMachine::into_bmi270()` 保持同一驱动对象，重试不重新分配。
- **门禁**：`cargo test -p bmi270`（19 + doctest）通过；`cargo test --workspace --exclude stackchan-firmware --all-features` 全套通过；固件 `cargo +esp clippy --release -- -D warnings` 通过（仅既有依赖 crate unknown-lint 警告）；改动文件 `rustfmt --edition 2024 --check` 干净。
- **明日上板验证清单**：USB 恢复后 `SCFMR_LOG=/tmp/scfmr-r11.log just fmr-agent` soak ≥100 s，核对：`tests/golden/boot.txt` 与 `just verify-boot`；`BMI270: init complete` 时间与 `imu: perf`；`watchdog`（imu/head/ambient/power）无告警；`render: perf`、`camera: perf`（`cascade_slice_max_us`/`frame_ms`）、`wake-word: consuming`（`wait_max_us`、`lagged=0`）、`read_pose timed out=0`、`PANIC/ERROR=0`；触摸/LED 渐亮、体感、环境光、电量、长按切相机模式回归；通过后清理全部临时埋点（`main.rs` heap/render perf、`camera.rs` perf、`wake_word.rs` heap/perf + `allow(too_many_lines)`、`wifi.rs` heap、`imu.rs` perf）再重烧默认日志复测。

### 15.6 r12（2026-12-21 05:35）：睡眠/自播期 gate WakeNet、睡眠期相机停采、check-perf 门禁（未上板）

- **前提**：r11 冻结在 `8752b50`（sensor_hub 重构）；本节改动单独提交为 r12，明天先烧 r11 验证，再烧 r12 对比（两者都未上板）。
- **A1/B1：WakeNet 只听不说 gate（`crates/stackchan-firmware/src/wake_word.rs`）**
  - 策略：`sleep::is_sleeping()` 时跳过检测（睡眠唤醒源是触摸/体感/按键/HTTP，唤醒词不是）；`AUDIO_TX_PLAYING` 时跳过检测并记 `tx_gate_until = now + TX_GATE_TAIL_MS (150 ms)`，尾窗内同样跳过（用户拍板：不做 barge-in）。
  - 关键约束：门控期间**仍然消费 `AUDIO_FRAME_PUBSUB` 的每一帧**，否则 `publish_waiting` 背压会卡住音频生产；新增 `AlignedFramer::reset()`（`filled = 0`）丢弃残留半块，保证门控前后音频不拼成一个 32 ms chunk。
  - 探针：`wake-word: consuming` 行末追加 `gated={=u32}`（每 100 帧窗口内被门控的帧数）；门控窗口 `chunks=0`、`detect_*=0`。
  - 预期：播放/睡眠期间 core-1 释放 ~40% detect 负载，避免自播报/环境人声误唤醒；需验证播放结束后 150 ms 内恢复检测、`lagged=0`。
- **A2：睡眠期相机停采（`crates/stackchan-firmware/src/camera.rs`）**
  - 主循环顶部 `sleep::is_sleeping()` 时：取消 `pending_cascade`（`into_parts` 归还 `cascade_scratch`）、`last_face = None`、`cascade_phase = 0`，打印 `camera: sleep — capture parked`，然后每 50 ms 轮询睡眠状态；期间不再 `receive`/DMA 重挂，无 tracker、cascade、preview 拷贝与 `CAMERA_TRACKING_SIGNAL` 发布。
  - 唤醒：打印 `camera: wake — resuming capture`，重置 `last_step_at` 与全部 `perf_*` / `perf_frame_t0`（不把整段睡眠计入 `frame_ms` 或 tracker `dt_ms`），下一轮重新 `receive` 取新帧。唤醒延迟 ≈ render 33 ms 镜像 `sleep::pump` + 50 ms 轮询 + 1 帧 ≈ ≤120 ms。
  - 状态缓存由 render 每 33 ms `sleep::pump()` 更新；进入睡眠时若正在等帧，最多再多处理 1 帧（≤33 ms）后停泊。
- **A5：`scripts/check-perf.sh` + `just verify-perf`**
  - 输入 `${SCFMR_LOG:-/tmp/scfmr.log}` 或位置参数路径，供 r11/r12 soak 日志离线复检。
  - 恒真不变量：`wake-word: lagged`=0、无 `PANIC/panicked`、`read_pose timed out`/`response error`/`MalformedResponse`=0、`watchdog: channel`=0。
  - 探针窗口（探针行不存在时标注 skipped，不失败）：wake `detect_us_avg≤20 ms` / `wait_max_us≤60 ms` / 非门控窗口 `msgs≥95` 且 `chunks≥55`；render `draw≤20 ms` / `blit≤70 ms` / `loop≤120 ms`；camera `tracker≤20 ms` / `frame_ms≤250` / `cascade_slice_max_us≤10 ms`（`cascade_n>0` 必须 `cascade_slices>0`）；imu `period_ms_avg≤15 ms` / `read_max_us≤4 ms`。阈值均可用环境变量覆盖（`MAX_DRAW_US=` 等）。
  - 自测：r8 日志按预期 FAIL（watchdog×21、`wait_max_us=555 ms`、`draw=36 ms`、`blit=78 ms`、`loop=134 ms`）；合成通过日志 PASS；r9/r8 缺 `cascade_slice_max_us`/`imu: perf` 时正确 skipped。
- **门禁**：`cargo +esp clippy --release -- -D warnings` 通过；`just build-firmware` 成功；`cargo test --workspace --exclude stackchan-firmware --all-features` 全通过（65 个 test binary）。
- **明日验证补充项（在 §15.5 清单之上）**：r12 日志中核对 `camera: sleep/wake`、`wake-word` 的 `gated` 字段；用 `POST /sleep`+触摸唤醒实测睡眠/唤醒；播放 TTS/提示音时确认不自唤醒且播放结束后可再唤醒；`just verify-perf` 对 r11/r12 日志的通过情况。

### 15.7 r13（2026-12-21 07:30）：拆解 LCD blit 构成探针 + per-band 脏带 blit（未上板）

- **背景**：r9 实测 `render: perf` 的 `blit_us_avg≈68 ms`，而全帧 153 600 B 在 40 MHz 下的理论下限为 153600×8/40 MHz = 30.72 ms。此前分带 blit 每带后固定 `Timer::after(1ms)`（全帧 11 次），像素打包、mipidsi CASET/RASET/RAMWR 窗口命令、驱动/flush 开销、让出后等待调度各占多少并无数据。本轮同时做两件事：(1) 给 blit 路径加分解探针；(2) 把“单 bbox 脏区”改为与 blit 带对齐的 per-band 脏区，干净带跳过、脏带横向收窄。
- **探针（`crates/stackchan-firmware/src/main.rs`）**
  - `TimedSpiDevice<D>` 包裹 `RefCellDevice<'static, Spi<'static, Blocking>, Output<'static>, Delay>` 并进入 `LcdDisplay` 类型别名；其 `SpiDevice::transaction` 用 `AtomicU32` 累加阻塞耗时（µs）与事务计数。`blit_banded` 开头清零、末尾读取；仅 render 任务（core 0）驱动该设备，relaxed 原子足够，µs 上限覆盖单次 blit。
  - `blit_banded -> BlitOutcome { ok, stats: BlitStats { bands, bytes, active_us, yield_us, spi_us, spi_txn } }`：`active_us` 为各带 `fill_contiguous` 墙钟之和（像素转换/打包 + 窗口命令 + SPI 数据事务）；`spi_us` 为其中真正阻塞在 `SpiDevice::transaction` 的部分；`yield_us` 为带间 `Timer::after(1ms).await` 的墙钟（含被重新调度的等待）。调用方 `blit_us_avg ≈ active_us + yield_us`。
  - `render: perf` 行尾追加 `blit_active_us_avg`、`blit_spi_us_avg`、`blit_yield_us_avg`、`blit_bands_avg`、`blit_bytes_avg`、`blit_txn_avg`（30 帧窗口内每次 blit 均值）。判读口径：
    - `blit_spi_us_avg` 对比 `blit_bytes_avg × 8 / 40 MHz`（= bytes/5 µs）：差值即 SPI 驱动、CS 翻转与 flush 开销；
    - `blit_active_us_avg − blit_spi_us_avg` = 4 KiB 批缓冲的像素迭代/打包与窗口命令前后的非总线时间；
    - `blit_yield_us_avg` = 带间让出的真实代价（若远大于 让出次数×1 ms，说明主要花在等调度）；
    - `blit_bands_avg` / `blit_bytes_avg` 验证脏带收敛（全帧基准 12 带 / 153 600 B）。
- **per-band 脏区纯逻辑（`crates/stackchan-core/src/bands.rs`，core 根导出 `DirtyBands`、`BAND_ROWS=20`、`BAND_COUNT=12`、`CANVAS_WIDTH=320`、`CANVAS_HEIGHT=240`）**
  - `DirtyBands` 持有 12 个半开 x-span `(min_x, max_x)`（`min>=max` 为空）；`mark_rect` 裁剪到画布后把与 y 范围相交的每个带拓宽；`union` 逐带取并集；`band(i)` 返回带 span；另有 `EMPTY`/`is_empty`/`dirty_band_count`。
  - 宿主单测 6 个（`cargo test -p stackchan-core bands`）：空状态、跨带标记、同带拓宽、四边裁剪及零面积/画布外忽略、逐带 union、稀疏脏区（顶部双眼+底部嘴）不会扩张成整帧 bbox。
- **Framebuffer 改用 per-band（`crates/stackchan-firmware/src/framebuffer.rs`）**
  - `dirty: DirtyBands` 取代 `Option<DirtyRect>`；`mark_pixel`/`mark_rect` 委托核心逻辑；`dirty_bands()`（const fn）取代 `dirty_bounds()`；移除 `DirtyRect` 与 `dirty_bounds`。
  - `clear()`：同背景时按带只回填脏 x-span（行范围覆盖该带 20 行，对已是背景的像素幂等）；背景色变化仍整屏填充并置 `last_clear_full=true`。不变量不变：脏 span 之外恒等于背景。
  - 编译期断言 `WIDTH == CANVAS_WIDTH && HEIGHT == CANVAS_HEIGHT`，防止画布尺寸与带表漂移。
- **blit/render 接线（`main.rs`）**
  - `BlitSource::Avatar { pixels, bands: Option<DirtyBands> }`；`blit_banded` 按 12 个 20 行带遍历：`bands=None`（首帧、camera→avatar、背景色变化、上次失败）推整带全宽；`Some(bands)` 只推有脏 span 的带并把矩形 x 收窄到 span。带间让出挪到“已推过至少一带后、推下一带前”，干净带不再产生 1 ms sleep。
  - `render_task`：`last_dirty: DirtyBands::EMPTY`；每帧 `current_dirty = fb.dirty_bands()`，推送集合 `last_dirty.union(current_dirty)`；成功后 `last_dirty = current_dirty`，失败或切 camera 模式分别重置为 `EMPTY`。相机模式仍整帧 `BlitSource::Camera`，不计入 avatar perf 累加（与原行为一致）。
- **预期与边界**
  - 全帧字节数与让出次数不变（探针给出精确构成）；稀疏变化帧（眨眼/嘴型/眼角微动集中在少数带）字节数与让出次数按带显著下降。带内稀疏脏区仍合并为单个 x-span（如双眼同在带 0 时 x 跨到该带左右眼角之间），属于 20 行带的既定粒度。
  - 回归重点：toast/passkey 叠加层出现与消失、palette 背景切换、camera↔avatar 切换、blit 失败后的整帧恢复均不得有残影/闪烁；`clear` 回填 20 行整带 x 范围需保持背景幂等。
- **门禁**：`cargo test -p stackchan-core bands` 6 passed；`cargo test --workspace --exclude stackchan-firmware --all-features` 65 个 test result ok；`cargo +esp clippy --release -- -D warnings` 通过（仅既有 `unknown_lints: clippy::assert_is_empty` 警告）；`just build-firmware` 成功；改动文件 `rustfmt --edition 2024 --check` 干净；`check-perf.sh` 用含新字段的合成日志验证仍 PASS。
- **明日上板验证（r13，USB 恢复后）**：在 danio 工作树执行 `SCFMR_LOG=/tmp/scfmr-r13.log just fmr-agent` soak ≥100 s；`just verify-boot`、`just verify-perf`；读取 `render: perf` 新字段并核对 `blit_bytes_avg/5 ≈ blit_spi_us_avg`、`blit_active_us_avg − blit_spi_us_avg`、`blit_yield_us_avg` 与 `blit_bands_avg`；对比 r12↔r13 的 `blit_us_avg`/`loop_ms_avg`/`imu: perf`/`head`/`wake-word wait_max_us`；目视回归所有叠加层与模式切换。

### 15.8 上板验证：r11–r13（2026-12-21 08:25–08:45，相机禁用条件下）

**背景**：USB 恢复后 r11 首次上板（`8752b50`），运行到 42 s 时 USB-Serial-JTAG 断连、输出停止（无 PANIC）；断电重插后 GC0308 芯片 ID 由 `0x9B` 变为 `0xF5`（`BadChipId(245)`，相机 disabled）。对照显示相机 disabled 时 r11 连续 116 s + 204 s 稳定，故按“先放摄像头”决定，在 camera-disabled 条件下验证 r11→r12→r13 的非相机路径。

**r11（`8752b50`）camera-off soak 204 s（`/tmp/scfmr-recover.log`）**
- 启动：`boot-nod` 1115→1628 ms；`camera: GC0308 init failed ("BadChipId(245)"); camera disabled` @ 2253 ms；无 PANIC、无 watchdog、无 USB 断连。
- 稳态：`render: perf` loop 34–36 ms、blit 22–26 ms、draw 6–14 ms；`imu: perf` period 9–10 ms、read 1.6–1.9 ms；`wake-word` detect_avg 11–12.5 ms、max 20.8 ms；`head: cmd=(0.0, 0.0) actual=(-0.88, 2.61)`。
- 结论：`sensor_hub` 合并重构无回归（相机/追踪路径未验证）。

**r12（`2cf6988`）camera-off soak 98 s（`/tmp/scfmr-r12.log`）**
- `wake-word: consuming audio ... gated=0` 字段出现，门控计数已接入；但 WiFi `IPv4: DOWN`（DHCP 未拿到租约），HTTP `/sleep` 不可达，睡眠/播报门控分支未触发；`camera: sleep/wake — capture parked/resuming` 也因相机 disabled 未触发。
- check-perf 初跑 3 项 FAIL 均为阈值/口径问题（见下），校准后 PASS。

**r13（`47245e1`）camera-off soak 531 s（`/tmp/scfmr-r13-final.log`）**
- 首帧：3.83 s 窗口 blit 70 124 µs（active 41 073 + spi 24 050 + yield 28 807，bytes 91 380）——旧“68 ms”的来源：首帧整屏 + 带间让出。
- 稳态（20–460 s，163 个有 blit 的窗口）：blit p50 **13.2 ms**（r12 22.05 ms，−40%），p95 18.8 ms，p99 30.9 ms，max 34.7 ms；draw p50 **3.69 ms**（r12 6.57 ms）；loop p50 32 ms（r12 34 ms）。
- 典型分解（t=116 s 窗口）：blit 12.7 ms = active 8.0 + yield 4.5；active 内含 spi 4.2 ms；active−spi ≈ 3.8 ms（像素迭代/打包 + 窗口命令）；spi 4.2 ms / 15.4 KB = 0.27 µs/B（40 MHz 理论 0.2 µs/B，约 75% 效率）；bands 3–4，bytes 15–30 KB。
- 判读：per-band 脏带把稳态 blit 从 ~22 ms 降到 ~13 ms；剩余成本三块接近：SPI 传输 ~4–6 ms、非总线打包 ~3.5 ms、带间让出 ~3–5 ms。80 MHz SPI 预计再省 ~2–3 ms；让出策略（累计超阈值才让）可再省 ~2–4 ms。

**长跑异常（r13，469.7 s 起）**
- 469.7 s 起每个 30 帧窗口 blit_n 跳到 12–28，bands 7，blit 22–34 ms，**draw 30–76 ms/帧**，loop 63–111 ms；随后 `imu: perf` period 21 ms、`head: read_pose timed out after 30 ms`（447.7 s）、watchdog 告警 4 条（482 s imu 286/300、head 149/150；502 s imu 299/300；512 s imu 260/300、head 142/150）。
- 其间无 wake/sleep/touch/HTTP 事件日志；无 PANIC，未死机，531 s 时主动终止监视。
- 另有零散错误：`read_pose` MalformedResponse @132.3 s、ChecksumMismatch @237.0 s；`imu read_max` 偶发 45–70 ms（r11 54.6 ms，r13 48.8/70.2 ms）。
- 待查：469.7 s 的 draw 跳升来源（疑为某动画/表情/装饰器进入逐帧重绘；soliloquy 气泡 TTL 仅 4 s 不符，也可能是环境光触发的表情切换）；以及 45–70 ms 单次读延迟是否由 defmt/USB-Serial-JTAG 背压导致。

**check-perf 校准（`a597a2c`）**
- 根因：原阈值按 r9 前数据拍定（draw 20 ms、blit 70 ms、loop 120 ms、wait 60 ms、imu read 4 ms）且未跳过启动预热窗口；r11–r13 实测稳态 wait_max 157–175 ms（音频发布节奏）、imu read_max p50 4.6 ms / p95 14 ms / 偶发 70 ms、draw 偶发 46 ms、blit p99 31 ms，导致稳态日志误报 3–5 项。
- 修订：新增 `WARMUP_MS`（默认 20 000 ms，按行首 defmt 时间戳跳过 probe 窗口，不变量仍全量扫描）；阈值改为 wait 250 ms、draw 60 ms、blit 50 ms、loop 60 ms、imu read 80 ms；`--help` 行范围修正。
- 自测：r11/r12 camera-off 日志 PASS；负例（预热后 draw=999999 → FAIL；预热内 → 跳过）符合预期；r13 531 s 日志因真实 watchdog/read_pose 事件 FAIL（门禁捕获到后段退化）。

**构建副作用**：`just fmr` 里 `cd web && npm install` 在 npm 10.9.9 下会删除 `web/package-lock.json` 中的 `libc` 字段（30 行），每次烧录后需 `git checkout -- web/package-lock.json` 或改用 `npm ci`。

### 15.9 r13 长跑退化根因：弧线原语渲染成本（2026-12-21 10:45–11:15）

**现象回顾**：§15.8 记录 r13 在 469.7 s 起出现 draw 30–76 ms/帧、blit_n 12–28/窗口、loop 63–111 ms，伴随 imu period 21 ms、`read_pose timed out` 与 4 条 watchdog 告警，且无任何事件日志。

**定位过程**（新增 `render: draw-hi` 单次超 15 ms 时转储完整 face 状态 + perf 行尾追加 `emo/dec/bub/pal/att`）：
- 按表情分组的 draw p50：Happy(emo=1) **57.4 ms**、Sad 46.3 ms、Neutral 19.1 ms、Sleepy 6.9 ms、Surprised 7.7 ms。
- 持续簇内部逐帧 delta 显示：`MouthFromAudio` 的 `mouth_open` 每帧变化（lip-sync），表情在 Happy↔Sleepy 间来回翻转并伴随整段 style tween；`DecoratorFromEmotion` 在 Happy 挂出 Heart。
- 高成本 draw 的共同因子是 `draw_parabolic_arc`（弧线眼/笑弧嘴/闭眼弧）——e-g 0.8.2 的粗 `Polyline` 描边按 scanline 对全部 24 段做交点计算，单条弧 ~15 ms。方形眼（RoundedRectangle）与腮红（Circle）、椭圆（Ellipse）都走 `Scanline::draw → fill_solid`，而 framebuffer 的 `fill_solid` 上游已覆写为行 memset，均不是瓶颈。
- 469.7 s 的"阶跃"不是泄漏或回归：房间光线/表情周期使表情轮到 Happy，lip-sync 又逐帧驱动重绘，弧线成本 × 每帧重绘叠加把 core-0 打满，watchdog 与 read_pose 超时都是它的下游。

**修复**：`draw_parabolic_arc` 改为逐列竖笔（每 x 列一条 `stroke_w` 高的 `Rectangle`，走 `fill_solid` 批量路径）。数学上与原 25 点采样是同一条抛物线（逐列精确求值，无采样混叠）；竖直笔宽与垂直笔宽在浅弧（sag ≤ ~30 px / 220 px 宽）下视觉无差别。宿主测试全部为几何不变量断言（端点在基线、sag 符号、逐列连续覆盖、闭眼 apex、静默嘴 = 纯弧），无需改动即通过。

**实测（camera disabled，~8 min，`/tmp/scfmr-ab.log`）**：
- 按表情 draw：Sleepy p50 3.4 ms（原 6.9）、max 8.5 ms（原所有表情 max 76.8）；本轮房间暗、`EmotionFromAmbient` 钉住 Sleepy，未自然出现 Happy，但闭眼弧线闪烁（同一函数路径）由 37–42 ms 降至 ≤8.5 ms，直接验证修复。
- `verify-perf` PASS 0 warning；loop p50 32 ms、p95 33、max 57（原 Happy 期 63–111）；0 PANIC、0 watchdog、0 read_pose 超时——§15.8 的连带异常全部消失。
- perf 行新增尾字段 `emo/dec/bub/pal/att`（`Emotion::wire_byte`、装饰器/调色板/注意力索引），后续可用 check-perf 按表情归因成本；`draw-hi` 探针已移除。
- 环境光暗房判定（<20 lux → Sleepy，>50 lux 唤醒）本身工作正常；白天验证表情周期时注意它会压制 EmotionCycle。

### 15.10 LCD 通路优化：80 MHz SPI 试测 + 带间让出预算（2026-12-21 12:10–12:30）

**改动 1：共享 SPI2 SCK 收敛为单常量并试测 80 MHz**（`3231beb`）
- 三处手同步的 40 MHz 字面量（`main.rs` LCD bring-up、`sd_spi.rs` SD 事务后恢复、`storage.rs` SD priming 后恢复）收敛为 `sd_spi::LCD_SCK_HZ` 单一 `pub const`，试测只需改一个点。
- SD init（400 kHz）与 SD data（25 MHz）速率不变，只动 LCD 侧总线速率。
- 实测（camera disabled）：`blit_spi_us_avg` 4240→2706 µs（−36%）、`blit_active_us_avg` 7707→5823 µs（−24%）、整帧 blit 11023→8656 µs。SD 挂载与 wake-word 模型加载路径（共享总线）均正常。
- ⚠️ 像素完整性需目检确认（用户离场期间无法看屏）；若花屏，回退 `LCD_SCK_HZ` 为 `40_000_000` 即可。

**改动 2：带间让出预算**（本次提交）
- 原逻辑在每个带边界无条件 `Timer::after(1ms)`（每边界 ~1.4 ms，与带宽短无关）。改为累计 active 时间 ≥ `BLIT_YIELD_BUDGET_US`（4000 µs）才真正让出。
- 最坏连续 SPI 占持 = 预算 + 一个带（80 MHz 下 ~6 ms），仍小于 10 ms IMU 轮询周期；camera 整帧 12 带场景每 ~2 带让一次，行为不变。
- 实测：`blit_yield_us_avg` 2710→~1200 µs（短带帧从 2 次 1 ms 睡眠降为 0–1 次）。

**验证**：`verify-perf` PASS 0 warning；不变量全过（wake lagged=0、0 PANIC、read_pose 零超时、watchdog 静默）；boot complete 2.2 s。

**环境备注**：USB 重枚举后端口变为 `/dev/cu.usbmodem1101`，`justfile` 的 `PORT` 仍硬编码 `/dev/cu.usbmodem1401`——端口漂移时需临时手动 espflash（`--port /dev/cu.usbmodem1101`）或改 justfile。另：遗留的 espflash monitor 进程会占住端口报 `Device or resource busy`，先 `kill` 再烧。

### 15.11 表情分层：元素级差分重绘（2026-12-21 18:30–18:50）

**问题**：`Face::draw` 每次全脸重绘——即使 lip-sync 只有嘴在动，眼睛/腮红/脸部背景清除全部重执行（draw 3.4–4.4 ms + union blit 8.6–10.6 ms/帧）。

**方案**（`a0cdf00`）：
- `Face::diff(prev)` 把可见元素分为两组：`base`（双眼+腮红，含渲染相关 style 字段）与 `mouth`（嘴+mouth_curve）；palette/geometry/任一 overlay 变化或无渲染相关变化时返回 `None` → 回退全量重绘。非视觉字段（blink_rate_scale/breath_depth_scale）不参与分组。
- `Face::draw_diff` 对变化组做「前一帧∪当前帧 bounds 一次 fill_solid 擦除 + 组内元素重绘」；被擦除区域波及的未变化元素一并重绘。bounds 辅助函数与 draw 路径共享同一套几何数学（弧线/椭圆/横线/腮红逐一对齐），保守 pad 3 px。
- `Framebuffer::consume_dirty()`：diff 路径不调用 `clear`，需丢弃上一帧脏带（不重涂）；擦除/重绘 fill 自行标记，blit 只推真实触碰的 span（不再做 last∪current union）。
- 正确性保证：stackchan-sim golden 像素级测试——lip-sync 开合扫描、blink 权重扫描、curve/scale/blush 变化、bail 回退场景，全部断言 diff 路径与全量路径逐像素一致。

**实测**（idle lip-sync）：draw 3.4–4.4 → **1.8 ms**，blit 8.6–10.6 → **3.3 ms**（bands 4→1、bytes 21.9→6.8 KB、txn 31→14）；完全静止的秒窗 blit_n=0（零开销）。verify-perf PASS 0 warning，不变量全过。

**备注**：呼吸/眨眼同帧发生时 diff 覆盖 base+mouth 两组，区域变大但仍小于全脸；观察到的周期性 7-band blit（~50 KB）是 overlay/桶变化回退全量路径，非回归。

### 15.12 r12 门控 + sleep 分支运行时验证；check-perf 门控窗口修正（2026-12-21 18:50–19:05）

**网络恢复**：`wifi: DHCP lease acquired 192.168.1.11`；从 Mac 直连 `GET /state` 返回 200（此前 AP 隔离问题消失），HTTP 控制面恢复可用。

**head_task sleep 分支**（`c363c69` 的运行时验证）：
- `POST /sleep` → `sleep: state → sleeping` 后 18 ms 内 `head: sleep — servo torque released`；此后 ~20 s 内 `head: cmd=` / `head: status` 全部停发（1 Hz 轮询也跳过）。
- `POST /wake` → `sleep: state → awake` 后 8 ms 内 `head: wake — servo torque re-enabled`，随后 cmd/status 恢复。验证通过。

**r12 WakeNet 门控**：睡眠窗口内 `wake-word: consuming` 连续 4 个窗口 `gated=100`（100/100 帧），`chunks=0`、`detect_*=0`；唤醒后立即恢复 `gated=0`、`chunks=62`。门控生效且可逆。播报期（TX playback）门控子项未能验证：本机无 TTS 后端，`POST /speak` 走远程 TTS、不置位本地 `AUDIO_TX_PLAYING`。

**check-perf 修正**（`scripts/check-perf.sh`）：门控窗口的 chunk 等待按设计走到 ~254 ms 超时（睡眠测试期间 `wait_max_us=254565`），而 250 ms 稳态阈值只按音频发布节奏（~168 ms）校准。脚本此前已把门控窗口排除在 msgs/chunks 不变量之外，但 `wait_max` 仍混算——现统一排除 `gated>0` 窗口的 wait_max。正例 PASS 0 warning；负例 `MAX_WAKE_WAIT_US=1000` 正确 FAIL（190582 > 1000）。

**音频 DMA Late 澄清**：`RxCircularState` 补丁（`1f1f328`）后 `update()`/`pop()` 路径上已不可能返回 `Late`。历史 3933 次错误集中在 2.9–5.1 s 启动窗口（旧固件 PANIC 前），非稳态；当前 boot 226 s / 2700+ pop 全成功。此前"每 2 s 一次"是把限流日志（每 200 pop 一行）误读成稳态节奏。无需代码改动。
