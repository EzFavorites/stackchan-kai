# Developer Mode — 崩溃自恢复与设备可达性设计

> 状态：v1 设计稿 + v2 实现差异说明（下方「实现说明」为准）
> 日期：2026-12-21
> 关联：`1f1f328`（panic 停机）、`6d901f3`（OTA trial 回滚）、`f1e29e1`（crash latch）
> 适用分支：`feat/wake-word-esp-sr`

---

## 实现说明（v2，2026-12-21 已落地）

本设计的核心目标——**任何状态下设备都有一条可连回的通道**——已实现，
但采用了比下文 v1 更低的改动风险路径。差异如下：

| 项 | v1 设计稿 | v2 实际实现 |
|---|---|---|
| `boot_state` | 结构体 + `Persistable` | `[u8; N]` 字节缓冲（esp-hal `persistent` 只接受数组）+ magic/checksum |
| panic handler | halt → reset | `note_panic()` + `software_reset()`，已落地 |
| 崩溃计数 | RTC streak + 30 s 健康窗 | `note_panic` / `note_healthy` / `health_task`，阈值 3，已落地 |
| 恢复模式任务裁剪 | 只 spawn 最小控制面 | **运行时门控**：保留全部 spawn（维持外设所有权），Recovery 下 sleep 门控停舵机 + 关闭 WakeNet，HTTP/网络全量保留 |
| 硬件 WDT | TIMG0 10 s | TIMG0 20 s，`watchdog_task` 每 5 s 喂狗，已落地 |
| WiFi 凭据 | RTC + NVS 两级 | 仅 RTC 镜像（`cache_wifi` / `cached_wifi`），已落地；NVS 为后续项 |
| `reset_reason` | 真实读取 | `render_log_entry` 调用点改为 `esp_hal::system::reset_reason()`，已落地 |
| HTTP 路由 | `/boot/mode` 等 | `GET/POST /boot/mode` 已落地，见 `docs/http.md` |
| bench 集成 | 结果写 RTC + HTTP 读取 | 未纳入本实现；bench 改为静默采集 + 明文 burst（`b2f14f8`），独立解决 |

v2 选择"运行时门控"而非"任务裁剪"的原因：main.rs 有 2464 行、20+ spawn
与复杂外设所有权转移，裁剪 spawn 风险过高且无法在设备离线时上板验证。
运行时门控复用已验证的 sleep 机制（`POST /sleep` 的扭矩释放），同样消除
USB 电流尖峰，且改动可静态验证（clippy + release build 全绿）。

下文 v1 设计稿保留作参考与目标态。

---

## 1. 问题陈述（根因链）

本次 pan/tilt 标定失败暴露的不是单个 bug，而是三层设计缺口叠加：

| 层 | 现象 | 根因 | 源码证据 |
|---|---|---|---|
| L1 硬件 | `esp_hal::init()` 关闭全部硬件 WDT | 库默认行为，项目未重新武装 | `esp-hal-1.0.0/src/lib.rs:700-706`：`swd.disable()` / `rwdt.disable()` / `Wdt<TIMG0>::disable()` |
| L2 软件 | 所谓"看门狗"只告警不复位 | `watchdog.rs` 的 `check_all()` 仅 `defmt::warn!` + 更新 `/tasks` 快照，无 reset 调用 | `src/watchdog.rs:195-222`；`main.rs:142` 注释 "software task only (no hardware TWDT)" |
| L3 停机 | panic 后 halt，设备永久失联 | `1f1f328`（12-20）把 `software_reset()` 改为 `loop { spin_loop() }`，理由是避免 boot-time panic 造成 reboot-loop | `main.rs:136-149`；`crash.rs:10-15` |

**关键因果**：L3 的改动切断了 `6d901f3` 建立的 OTA 自动回滚链路——`ota.rs:219-247` 的 `check_boot_image(flash, latch_pending())` 依赖"下次 boot"才回滚，而 halt 后不存在下次 boot。

**本次标定失败的直接原因**（与 L1-L3 不同源，但同类）：bench 是独立 binary，不加载 crash handler、不 spawn watchdog，扫描完成后刻意在 `loop { Timer::after(5s) }` 停机；同时舵机大电流导致 USB-Serial-JTAG 反复断连，而 bench 只有 defmt 一条输出路径。结果是设备既不可远程恢复，也拿不到标定数据。

---

## 2. 设计目标与非目标

### 2.1 目标

1. **G1 — 崩溃自恢复**：偶发崩溃（≤2 次连续）自动重启，不打断用户。
2. **G2 — 防 reboot-loop**：确定性崩溃（≥3 次连续）不再无限重启，自动进入开发者模式。
3. **G3 — 设备始终可达**：开发者模式下 HTTP 控制面可用，无需物理接触即可诊断、刷机、恢复。
4. **G4 — 根因可取证**：崩溃现场（panic 消息、文件、行号、复位原因）跨重启保留并可读取。
5. **G5 — 裸机兜底**：硬件 WDT 武装，软件任务死锁时仍能复位。

### 2.2 非目标

- 不修复具体崩溃 bug——本设计只提供恢复框架。
- 不引入云依赖、不改动 OTA 签名与分区布局。
- 不改变现有 Normal 模式的任务集与性能特征（30 FPS / 零掉帧）。
- 不把 bench 并入主固件 binary——保持独立 example，但改造其收尾行为。

---

## 3. 模式定义

| 模式 | 用途 | 任务集 | 典型入口 |
|---|---|---|---|
| `Normal` | 日常运行，完整功能 | 全量（现有 22 个 spawn） | 默认启动 |
| `Developer` | 崩溃恢复 / 诊断 / 刷机 / 标定 | 最小控制面（见 §6） | 连续崩溃 ≥3、显式请求、配置标志 |

**命名说明**：用户语境中的"恢复模式"与"开发者模式"合并为同一个 `Developer` 模式——恢复是进入方式，开发者是能力集合。避免两套模式带来额外的状态复杂度。

---

## 4. 状态机与触发规则

### 4.1 状态图

```mermaid
stateDiagram-v2
    [*] --> Boot: power-on / reset
    Boot --> Normal: crash_streak < 3
    Boot --> Developer: crash_streak >= 3<br/>或 requested_mode=dev

    Normal --> Normal: panic (streak += 1)<br/>→ software_reset
    Normal --> Developer: 第 3 次 panic 后 boot
    Normal --> Healthy: 稳定运行 >= T_health

    Healthy --> Normal: panic (streak 从 1 重记)
    Healthy --> Developer: POST /restart {"mode":"dev"}

    Developer --> Normal: POST /restart<br/>或 POST /boot/mode {"mode":"normal"}
    Developer --> Developer: 硬件 WDT 复位<br/>（任务极简，不预期发生）
```

### 4.2 崩溃计数公式

设连续崩溃次数为 `S`，健康确认窗口 `T_health = 30 s`，阈值 `N = 3`：

```
panic 发生:     S ← S + 1
启动判定:       mode = (S ≥ N) ? Developer : Normal
稳定运行 T_health: S ← 0     （由 health_task 调用）
进入 Developer: S ← 0        （避免 dev 模式自身成为崩溃源）
退出 Developer: S ← 0
```

- `S < T_health` 内的连续崩溃视为同一次故障序列；
- 超过 `T_health` 未崩溃即视为恢复，`S` 清零，偶发崩溃对用户无感（G1）；
- 3 次快速连续崩溃后进入 Developer，彻底停止重启（G2）。

### 4.3 触发条件清单

| 优先级 | 触发 | 来源 | 是否需要 auth | 依赖 SD |
|---|---|---|---|---|
| 1 | 连续崩溃 ≥3 | `boot_state` RTC 持久计数 | 否 | 否 |
| 2 | `POST /restart` body `{"mode":"dev"}` | HTTP | 是（复用 `/restart` 的 destructive gate） | 否 |
| 3 | `POST /boot/mode` body `{"mode":"developer"}` | HTTP | 是 | 否 |
| 4 | `/sd/STACKCHAN.RON` 的 `[boot] mode = "developer"` | 配置 | 否 | **是** |

> 条件 4 依赖 SD，仅作为补充；SD 故障时由条件 1/2 保障可达性。

---

## 5. 持久化数据结构

新增 `src/boot_state.rs`，独立于 `crash.rs` 的 384 字节 latch（后者有固定布局与 host 测试，不宜改动）。

```rust
// src/boot_state.rs
#[repr(C)]
struct BootState {
    magic: u32,             // 0xDEV0_0D01
    crash_streak: u32,      // 连续崩溃次数
    requested_mode: u8,     // 0=none, 1=developer, 2=normal
    reserved: [u8; 3],
    checksum: u32,          // sum-of-words XOR
}

#[esp_hal::ram(unstable(rtc_fast, persistent))]
static mut BOOT_STATE: BootState = BootState::EMPTY;

pub fn load() -> BootState;          // 校验 magic + checksum，失败返回 EMPTY
pub fn store(s: BootState);          // 原子写入 + 重算 checksum
pub fn note_panic();                 // crash_streak += 1，panic handler 调用
pub fn note_healthy();               // crash_streak = 0，health_task 调用
pub fn request(mode: RequestedMode); // 下次启动模式
pub fn clear_request();
```

**生命周期**：RTC fast RAM 的 `persistent` 模式跳过开机零初始化，跨 `software_reset` 保留；断电丢失（可接受——断电属于人工介入，不需要延续 dev 标志）。

---

## 6. 任务集矩阵（核心）

Developer 模式只保留"让设备可被诊断和刷机"的最小集合。**故意不启动高电流与高崩溃风险的外设**——这同时解决本次 bench 的 USB 断连问题。

| 任务 | Normal | Developer | 理由 |
|---|---|---|---|
| `net_runner_task` / `wifi_task` | ✅ | ✅ | G3 必需 |
| `http_worker` | ✅ | ✅（裁剪路由） | G3 必需 |
| `watchdog_task` + 硬件 WDT | ✅ | ✅ | G5 必需 |
| crash 诊断 / event_log | ✅ | ✅ | G4 必需 |
| `render_task` | ✅ | ❌ | 静态 "DEV MODE" 帧由 boot 直接绘制一次 |
| `head_task` | ✅ | ❌ | **避免舵机大电流拉低电压导致 USB 断连** |
| `sensor_hub_task` | ✅ | ❌ | 非诊断必需 |
| `audio` / `wake_word` | ✅ | ❌ | 非诊断必需，且为历史崩溃高发区 |
| `camera` / tracking | ✅ | ❌ | GC0308 热复位问题，恢复期不碰 |
| `ble_task` | ✅ | ❌ | 释放射频给 WiFi，减少干扰 |
| `esp_now` / `mdns` / `sntp` | ✅ | 按需 | mDNS 建议保留（`.local` 可达） |

**路由裁剪**：Developer 模式仅保留 `GET /health`、`/state`、`/tasks`、`/crash`、`/settings`、`/hardware/status`、`POST /crash/clear`、`/boot/mode`、`/restart`、`/firmware/*`。其余返回 `503 developer mode`。

---

## 7. 硬件看门狗集成

回答上一轮的"看门狗为什么不生效"——本设计给出真正的复位能力。

### 7.1 武装

```rust
// main.rs，esp_hal::init() 之后立即执行
let mut wdt = Wdt::<TIMG0<'static>>::new();
wdt.set_timeout(MwdtStage::Stage0, Duration::from_secs(10));
wdt.enable();
```

`esp-hal 1.0.0` 的 `Wdt<TG>` 提供 `new() / enable() / disable() / feed() / set_timeout()`（`src/timer/timg.rs:651-786`），无需 fork。

### 7.2 喂狗点

| 模式 | 喂狗者 | 周期 | 说明 |
|---|---|---|---|
| Normal | `watchdog_task` 末尾 | 5 s | 与现有 tick 同频，超时 10 s 留 2× 余量 |
| Developer | `http_worker` 每次请求 + watchdog_task | 5 s | 控制面活着即视为系统健康 |

### 7.3 与 panic 的交互

- `panic handler` **不再 halt**：写 latch → `boot_state::note_panic()` → `software_reset()`（G1）。
- 因 `S` 持久计数，第 3 次 panic 后自动进 Developer，不会无限重启（G2）。
- Developer 模式任务极简，`Wdt` 由 watchdog_task 稳定喂狗；若仍超时复位，`S` 已清零，重新进 Developer 而非 Normal，不会形成 loop。

### 7.4 与 OTA trial 的交互

Developer 模式**禁止**自动回滚判定：`check_boot_image` 收到的 `crashed_last_boot` 在 dev 模式下传 `false`，避免恢复期反复回滚刷掉镜像。OTA 回滚只在 Normal 模式保留。

---

## 8. 设备可达性保证（WiFi 凭据问题）

**这是本设计最关键的约束**：当前 WiFi 凭据只来自 `/sd/STACKCHAN.RON`（`main.rs:1804-1815`）。SD 挂载失败时走 `Config::default()`，SSID 为空 → 不尝试联网 → 设备网络不可达。若崩溃根因恰是 SD 故障，Developer 模式仍然失联。

### 8.1 短期方案（覆盖崩溃重启场景）

在 Normal 模式成功联网后，把 `Config.wifi` 镜像到 `boot_state`（RTC RAM）：

```rust
// 联网成功后
boot_state::cache_wifi(&cfg.wifi);  // 写入 RTC fast RAM 的扩展区
```

Developer 模式下若 SD 读取失败，从镜像凭据联网。断电后镜像丢失，但断电属人工介入场景。

### 8.2 长期方案（覆盖断电 + SD 故障）

把凭据镜像到 flash NVS（项目已依赖 `esp_storage::FlashStorage`，见 `ota.rs`），断电保留。作为独立后续项，不阻塞 v1。

### 8.3 兜底

若两种凭据都不可用，Developer 模式退化为 BLE provisioning（现有 BluFi 栈），由手机配网——但需先确认 `esp-rtos` 的 SoftAP 能力，当前代码未启用，列为开放问题。

---

## 9. HTTP 接口扩展

| 路由 | 方法 | 响应 | auth |
|---|---|---|---|
| `GET /boot/mode` | GET | `{"mode":"normal"|"developer","crash_streak":N,"uptime_s":T}` | 否 |
| `POST /boot/mode` | POST | body `{"mode":"developer"|"normal"}`，下次启动生效 | 是 |
| `POST /restart` | POST | 现有路由扩展可选 body `{"mode":"..."}` | 是（现有 destructive gate） |
| `GET /crash` | GET | 现有，Developer 模式下始终可用 | 否 |
| `POST /debug/panic` | POST | 仅 `debug-assertions` 构建可用，注入 panic 供验证 | 是 |

Dashboard（`web/src/`）在 `/boot/mode` 返回 `developer` 时显示醒目 banner，并置灰非诊断控件。

---

## 10. Bench 集成（解决本次标定失败）

bench 的失败根因是"边扫边打日志"受 USB 断连影响。改造方案：

1. **结果落盘**：每次 `run_step` 的 `cmd/raw/actual/delta` 写入新的 `boot_state` 区域（RTC RAM），12 步全部完成后标记 `bench_result_pending = true`。
2. **完成后复位**：将 `loop { Timer::after(5s) }` 改为 `software_reset()`——舵机已归中，USB 断连不再影响结果。
3. **主固件暴露**：Normal boot 检测到 `bench_result_pending`，写入 `/sd/BENCH.LOG` 并清标志；`GET /bench/result` 返回结果。
4. **工具链**：`bench-trim --input /tmp/scfmr.log` 改为 `--http http://192.168.1.11/bench/result`，彻底绕开 defmt 捕获。

这样标定不再依赖 USB 日志完整性，设备也不会停在 bench halt 状态。

---

## 11. 改动清单（按文件）

| 文件 | 改动 | 规模 |
|---|---|---|
| `src/boot_state.rs` | **新增**：RTC 持久状态、崩溃计数、模式请求、WiFi 镜像、bench 结果区 | 中 |
| `src/lib.rs` | re-export `boot_state` | 小 |
| `src/main.rs` | panic handler 改回 reset；boot 早期模式判定；条件化 spawn；WDT 武装；health_task | 大 |
| `src/watchdog.rs` | 增加 `feed_wdt()`；dev 模式快照标记 | 小 |
| `src/crash.rs` | `render_log_entry` 的 `reset_reason` 改为读取 `esp_hal::system::reset_reason()` | 小 |
| `src/net/http.rs` | 新增 3 条路由；`/restart` 扩展 body；dev 模式路由裁剪；`/debug/panic` | 中 |
| `src/net/respond.rs` | `boot_mode_body()` / `bench_result_body()` | 小 |
| `web/src/` | Developer banner + 模式控件 | 中 |
| `examples/bench.rs` | 结果写 RTC RAM + 完成复位 | 中 |
| `tools/bench-trim/` | 增加 HTTP 输入模式 | 小 |
| `docs/http.md` | 路由文档 | 小 |

---

## 12. 分阶段实施

| 阶段 | 内容 | 可独立验证 | 风险 |
|---|---|---|---|
| **P0** | `boot_state` + panic 改回 reset + 崩溃计数 | 注入 3 次 panic，观察第 4 次 boot 进 dev | 中（改 panic handler） |
| **P1** | Developer 模式任务裁剪 + WDT 武装 | `POST /restart {"mode":"dev"}` 后 HTTP 可达、舵机不动 | 中 |
| **P2** | WiFi 凭据 RTC 镜像 | 拔 SD 后崩溃重启，dev 模式仍可 HTTP 访问 | 中 |
| **P3** | Bench 改造 + HTTP 结果读取 | 完整跑一次 pan/tilt 标定，无 USB 依赖 | 低 |
| **P4** | Dashboard banner + 文档 | UI 冒烟 | 低 |

每阶段单独提交、上板验证后再进入下一阶段。P0+P1 是核心，P2-P4 可并行或延后。

---

## 13. 验证计划

| 用例 | 操作 | 期望 |
|---|---|---|
| V1 偶发崩溃自恢复 | `POST /debug/panic` 一次 | 自动重启，Normal 模式，`crash_streak=0`（30 s 后） |
| V2 连续崩溃进 dev | 连续 3 次 `POST /debug/panic`（每次 <30 s） | 第 4 次 boot 进 Developer，HTTP 200，`GET /boot/mode` 显示 `developer` |
| V3 dev 模式可达 | dev 模式下 `curl /health`、`/crash`、`/tasks` | 全部 200，无 crash |
| V4 dev 模式无高电流 | dev 模式观察舵机 | 无动作，USB 不重枚举 |
| V5 退出 dev | `POST /restart` | 回 Normal，任务全量启动 |
| V6 WDT 兜底 | 人为阻塞 watchdog_task | 10 s 内硬件复位，crash latch 记录 |
| V7 SD 故障可达 | 拔 SD → 触发崩溃 → dev 模式 | 从 RTC 镜像凭据联网，HTTP 200 |
| V8 bench 无 USB 依赖 | 跑 bench → 自动复位 → `GET /bench/result` | 12 行完整结果，`bench-trim` 输出建议值 |

---

## 14. 风险与开放问题

| # | 风险 / 问题 | 影响 | 缓解 / 待确认 |
|---|---|---|---|
| R1 | WiFi 凭据镜像引入敏感信息到 RTC RAM | 物理访问可读取 | 与现有 SD 明文存储风险同级；可接受 |
| R2 | panic handler 恢复 reset 后，若 boot-time 确定性 panic，仍会重启 3 次 | 3 次重启窗口 | 可接受（有上限）；`1f1f328` 的顾虑被计数机制解决 |
| R3 | 硬件 WDT 与 OTA trial 窗口冲突 | 误回滚 | dev 模式禁用自动回滚（§7.4） |
| R4 | `esp-rtos` SoftAP 能力未确认 | 兜底方案不可用 | 需查 `esp-rtos` 源码；v1 不依赖 |
| R5 | Developer 模式 dashboard  embedding 体积 | 编译产物增大 | 复用现有 `web/dist`，仅加 banner |
| R6 | bench 结果写入 RTC RAM 空间 | 384B latch + boot_state 可能不足 | 需测算：12 行 × ~32B ≈ 384B，可能需独立区域 |

---

## 15. 结论

本设计把"崩溃后不失联"从现在的**三重失效**（WDT 关闭 + 软件看门狗不复位 + panic halt）转换为**分层恢复**：偶发崩溃快速自愈，确定性崩溃进最小控制面模式，硬件 WDT 兜底，WiFi 凭据脱离 SD 单点依赖。同时把本次标定失败的 bench halt 问题一并纳入，用结果持久化 + 自动复位替代 USB 日志依赖。

核心改动集中在 `boot_state.rs`（新）与 `main.rs`（启动分支），其余为接口与工具链适配。建议按 P0→P1 先落地核心，经验证后再推进 P2-P4。
