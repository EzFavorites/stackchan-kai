import { createSignal } from "solid-js";

export type Locale = "en" | "zh";

const LOCALE_KEY = "stackchan-locale";

function initialLocale(): Locale {
  const saved = localStorage.getItem(LOCALE_KEY);
  if (saved === "en" || saved === "zh") return saved;
  // Follow the browser, but only Chinese variants pick zh: everything
  // else stays on the shipped English copy.
  const nav = typeof navigator !== "undefined" ? navigator.language ?? "" : "";
  return nav.toLowerCase().startsWith("zh") ? "zh" : "en";
}

export const [locale, setLocale] = createSignal<Locale>(initialLocale());

export function chooseLocale(next: Locale): void {
  setLocale(next);
  localStorage.setItem(LOCALE_KEY, next);
  document.documentElement.lang = next === "zh" ? "zh-CN" : "en";
}

// Locale-independent rendering of the document language: `lang` drives
// font fallback + hyphenation, and is set at load so the very first
// paint matches the picked locale.
document.documentElement.lang = locale() === "zh" ? "zh-CN" : "en";

type Params = Record<string, string | number>;

const EN: Record<string, string> = {
  // Sidebar + shell
  "brand.sub": "operator console",
  "nav.status": "Status",
  "nav.behavior": "Behavior",
  "nav.motion": "Motion",
  "nav.voice": "Voice",
  "nav.label": "Sections",
  "nav.vision": "Vision",
  "nav.diagnostics": "Diagnostics",
  "nav.system": "System",
  "nav.aria": "{label} (press g then {key})",
  "lang.label": "Language",
  "link.up": "LINK UP",
  "link.bad": "LINK DOWN",
  "link.connecting": "LINKING",
  "link.host-aria": "Device address",
  "link.hint.a": "Press ",
  "link.hint.b": " for shortcuts",
  "console.aria": "Operator console",

  // Page heads
  "page.status": "Status",
  "page.status.tag": "LIVE",
  "page.behavior": "Behavior",
  "page.motion": "Motion",
  "page.voice": "Voice",
  "page.vision": "Vision",
  "page.diagnostics": "Diagnostics",
  "page.system": "System",

  // Shortcut overlay
  "kbd.title": "Keyboard shortcuts",
  "kbd.heading": "Shortcuts",
  "kbd.emotion": "set emotion (Behavior)",
  "kbd.reset": "reset",
  "kbd.mute": "toggle mute",
  "kbd.section": "go to section",
  "kbd.overlay": "this overlay",
  "kbd.close": "close",

  // Status bar
  "statusbar.aria": "Live device telemetry",
  "stat.emotion": "EMOTION",
  "stat.mood": "MOOD",
  "stat.pose": "POSE",
  "stat.battery": "BATTERY",
  "stat.wifi": "WIFI",
  "stat.audio": "AUDIO",
  "wifi.up": "up",
  "wifi.down": "down",
  "audio.muted": "MUTED",

  // Connection status
  "conn.live": "live",
  "conn.disconnected": "disconnected",
  "conn.connecting": "connecting…",

  // State page
  "state.title": "State",
  "state.emotion": "Emotion",
  "state.mood": "Mood",
  "state.decorator": "Decorator",
  "state.decorator.none": "none",
  "state.pose": "Head pose",
  "state.pose.base": "pan {pan}°, tilt {tilt}°",
  "state.pose.actual": " (actual: {pan}°, {tilt}°)",
  "state.battery": "Battery",
  "state.wifi": "Wi-Fi",
  "state.wifi.up": "up @ {ip}",
  "state.wifi.down": "down",

  // Emotion card
  "emotion.title": "Emotion",
  "emotion.reset": "Reset",
  "emotion.hold": "Hold: {sec} s",
  "emotion.hold-sec": "{v}s",
  "emotion.hint":
    "Keys 1-9 + 0 + Q/W/E fire the emotion at the configured hold; R resets, M toggles mute.",
  "toast.emotion": "emotion → {name} ({sec}s)",

  // Mood card
  "mood.title": "Mood",
  "mood.hint":
    "Mood scales blink rate, breath depth, and idle drift on top of the active emotion. Runtime-only — resets to Neutral on reboot.",
  "toast.mood": "mood → {name}",

  // Face card
  "face.title": "Face",
  "face.hint":
    "Picks the eye + mouth baseline silhouette. Emotion still scales eye size, blink rate, and breath depth on top of this. Persists across reboots via the runtime store.",
  "toast.face": "face → {name}",

  // Palette card
  "palette.title": "Palette",
  "palette.hint":
    "Swaps the avatar's skin / eye / mouth colours at runtime. Persists across reboots via the runtime store and wins over the System page's boot appearance pin.",
  "toast.palette": "palette → {name}",

  // Behavior flags
  "flags.title": "Flags",
  "flags.soliloquy": "Soliloquy",
  "flags.hourly_chime": "Hourly chime",
  "flags.battery_icon": "Battery icon",
  "flags.toast_overlay": "Toast overlay",
  "flags.loading": "Loading…",
  "flags.unavailable": "Flags unavailable — GET /settings failed (no SD card?).",
  "flags.retry": "Retry",
  /* Hints are split around the literal wire/filename tokens so the
   * components can keep rendering them as `<code>`. Segments carry the
   * spacing their locale needs: Latin a space, Han none. */
  "flags.hint.a": "Each toggle persists one boolean to ",
  "flags.hint.b":
    " via POST /behavior. The consuming task captures its flag at boot, so changes take effect on the next reboot — the firmware replies ",
  "flags.hint.c": " to make that explicit.",
  "toast.flags.unavailable": "behavior flags unavailable (no SD card)",
  "toast.flag.on": "{field} → on",
  "toast.flag.off": "{field} → off",
  "toast.flag.on-reboot": "{field} → on — reboot to apply",
  "toast.flag.off-reboot": "{field} → off — reboot to apply",
  "toast.get_settings": "GET /settings: {status}",

  // Gestures
  "gestures.title": "Gestures",
  "gestures.sleep-head": "Sleep",
  "gestures.sleep": "Sleep",
  "gestures.wake": "Wake",
  "gestures.hint":
    "Gestures play a baked one-shot head + emotion script through the dance player. Sleep drops the eyes shut, head limp, LED ring dark, and audio TX paused; wake via the Wake button, any touch, or the power-key short-press. Runtime-only — sleep resets on reboot.",
  "toast.motion": "motion → {name}",
  "toast.sleeping": "sleeping",
  "toast.awake": "awake",

  // Look-at + pad
  "lookat.title": "Look-at",
  "lookat.pan": "Pan:",
  "lookat.tilt": "Tilt:",
  "lookat.hint":
    "Drag the pad for a quick aim; sliders POST on release for fine tweaks. Holds for 30 s. Dashed outline shows the servo's actual position when available.",
  "toast.lookat": "look-at {pan}°, {tilt}°",
  "posepad.aria": "Head look-at pad",
  "posepad.pan": "PAN",
  "posepad.tilt": "TILT",
  "posepad.center": "Center",

  // Calibration
  "calib.title": "Calibration",
  "calib.camera": "Camera",
  "calib.capture": "Capture & view",
  "calib.auto-start": "Auto-capture (every 2 s)",
  "calib.auto-stop": "Stop auto-capture",
  "calib.lcd-to-camera": "LCD: avatar → camera",
  "calib.lcd-to-avatar": "LCD: camera → avatar",
  "calib.tracker": "Tracker",
  "calib.fov-h": "Horizontal FOV:",
  "calib.fov-v": "Vertical FOV:",
  "calib.smooth": "Smoothing α:",
  "calib.flip-x": "Flip X",
  "calib.flip-y": "Flip Y",
  "calib.save-tracker": "Save tracker",
  "calib.reload": "Reload",
  "calib.reset-defaults": "Reset to defaults",
  "calib.reset-defaults.title":
    "Reset to host-side fallback values (defined in this dashboard build; may drift from the firmware's actual defaults). Does not persist; click Save to apply.",
  "calib.head-offsets": "Head offsets",
  "calib.yaw-offset": "Yaw offset:",
  "calib.tilt-offset": "Tilt offset:",
  "calib.save-offsets": "Save offsets",
  "calib.reset-zero": "Reset to zero",
  "calib.reset-zero.title":
    "Revert local edits to zero (does not persist; click Save to apply).",
  "calib.hint":
    "FOV: place a target at a known angle, POST /look-at, see if the head over- or under-rotates; scale the FOV proportionally. Flips: move the target left of centre and check the head turns left too — if it goes the wrong way, toggle Flip X. Same for vertical with Flip Y. Smoothing α: 1.0 is pass-through (most responsive); lower values add EMA inertia. Head offsets: command pan = 0 / tilt = 0, eyeball whether the head is pointing dead ahead, then nudge the offsets so it does.",
  "toast.calib.unavailable": "calibration unavailable (no SD card)",
  "toast.settings.unavailable": "settings unavailable (no SD card)",
  "toast.get_offsets": "GET /head/offsets: {status}",
  "toast.tracker.saved": "tracker saved",
  "toast.tracker.saved-reboot": "tracker saved — reboot to apply",
  "toast.offsets.saved": "offsets saved — yaw {yaw}°, tilt {tilt}°",

  // Audio
  "audio.title": "Audio",
  "audio.volume": "Volume:",
  "audio.mute": "Mute",
  "audio.unmute": "Unmute",
  "audio.hint":
    "Slider POSTs /volume after a brief debounce. Mute is independent of volume so unmuting restores the prior level. Both persist to STACKCHAN.RON.",
  "toast.volume": "volume → {v}%",

  // Speak
  "speak.title": "Speak",
  "speak.phrase": "Phrase",
  "speak.locale": "Locale",
  "speak.button": "Speak",
  "speak.hint":
    "Phrases bake into firmware as PCM clips. SFX chirps fall back to the same clip in every locale.",
  "toast.speak": "speak {phrase} ({locale})",

  // Listen
  "listen.title": "Listen",
  "listen.button": "Listen for {sec}s",
  "listen.reply": "reply",
  "listen.failed": "failed",
  "listen.hint":
    "Opens a 3-second listen window: arms the Ear decorator, sets Attention::Listening, and plays the wake-chirp. When an agent sidecar is configured, the reply lands here live via the state stream.",
  "toast.listen": "listening for {sec}s",

  // Camera
  "camera.title": "Camera",
  "camera.show": "Show preview",
  "camera.hide": "Hide preview",
  "camera.capture": "Capture frame",
  "camera.view": "View capture",
  "camera.hint":
    "Preview swaps the LCD between avatar and live camera; tracking continues either way. Capture writes /sd/CAPTURE.565 (raw QVGA RGB565); View capture fetches and renders it.",
  "toast.camera.preview": "camera preview",
  "toast.camera.avatar": "avatar mode",
  "toast.capture.queued": "capture queued — fetch with View capture in ~500 ms",
  "toast.snapshot.rendered": "snapshot rendered",
  "toast.snapshot.size": "unexpected size {got}; want {want}",
  "toast.canvas.unavailable": "canvas 2d context unavailable",

  // Pair
  "pair.title": "Pair",
  "pair.open": "Open pairing window ({sec}s)",
  "pair.remaining": "{sec}s remaining",
  "pair.hint":
    "While open, the avatar shows the pairing decorator and accepts new ESP-NOW peer registrations.",
  "toast.pair.open": "pairing window open for {sec}s",

  // Task health
  "tasks.title": "Task health",
  "tasks.waiting": "waiting for first watchdog window…",
  "tasks.beats": "{delta} / ≥{min} beats",
  "tasks.window": "Window: {ms} ms. Stale = below the cadence-derived minimum.",
  "toast.tasks": "/tasks: {msg}",

  // Sensors
  "sensors.title": "Sensors",
  "sensors.empty.title": "No sensor reads yet",
  "sensors.empty.hint": "/sensors polls every 1 s.",
  "sensors.imu-accel": "IMU accel (g)",
  "sensors.imu-gyro": "IMU gyro (°/s)",
  "sensors.ambient": "Ambient (lux)",
  "sensors.audio-rms": "Audio RMS",
  "sensors.body-touch": "Body touch",
  "sensors.high": "high",
  "sensors.mid": "mid",
  "sensors.low": "low",
  "sensors.hint":
    "Polled every 1 s from GET /sensors. Producers mirror into a snapshot static; HTTP never drains the source signals.",
  "toast.sensors": "/sensors: {msg}",

  // Events
  "events.title": "Events",
  "events.empty.title": "No events yet",
  "events.empty.hint": "/events polls every 3 s.",
  "events.since-boot": "since boot",
  "events.none": "no events buffered",
  "events.legend.lifecycle": "lifecycle",
  "events.legend.control": "control",
  "events.legend.warn": "warn",
  "toast.events": "/events: {msg}",

  // Telemetry
  "telemetry.title": "Telemetry",
  "telemetry.empty.title": "No telemetry yet",
  "telemetry.empty.hint":
    "Cards fill in once samples arrive on /state/stream.",
  "telemetry.hint":
    "Client-side ring buffer of the last ~2 min of /state SSE samples; resets on reload.",
  "spark.battery": "BATTERY · LAST 2m",
  "spark.volume": "VOLUME · LAST 2m",
  "spark.pan": "PAN · LAST 2m",
  "spark.tilt": "TILT · LAST 2m",

  // Settings
  "settings.title": "Settings",
  "settings.ssid": "SSID",
  "settings.psk": "PSK",
  "settings.psk.placeholder": "(cleared = open AP)",
  "settings.country": "Country",
  "settings.hostname": "mDNS hostname",
  "settings.sntp": "SNTP servers (comma-separated)",
  "settings.token": "Auth token",
  "settings.sidecar-url": "Sidecar URL",
  "settings.sidecar-token": "Sidecar bearer token",
  "settings.sidecar-token.placeholder": "(cleared = no Authorization header)",
  "settings.save": "Save",
  "settings.reload": "Reload",
  "settings.backup": "Download backup",
  "settings.hint.a": "PSK, auth token, and sidecar bearer token show as ",
  "settings.hint.b":
    " in GET and pre-fill into the form. Submit unchanged to keep the current value, clear the field to disable (open AP / auth off / no Authorization header), or type a new value to overwrite. Download backup calls GET /settings/backup, which is the one auth-gated read — restore by pasting the file contents back into the form fields.",
  "toast.settings.saved-reboot":
    "saved — reboot to apply mdns / sntp / tracker changes",
  "toast.settings.saved": "saved — applied without reboot",
  "toast.backup.downloaded": "backup downloaded",

  // Boot appearance
  "appearance.title": "Boot appearance",
  "appearance.palette": "Palette",
  "appearance.geometry": "Face geometry",
  "appearance.not-pinned": "(not pinned)",
  "appearance.hint.a":
    "These are BOOT defaults: they seed the runtime store only on first boot (when ",
  "appearance.hint.b":
    " is absent). A later live change via the Behavior page's Palette and Face cards (POST /palette / POST /face-geometry) persists to the runtime store and wins on subsequent boots. Leave a field as ",
  "appearance.hint.c": " to fall back to the firmware default.",
  "toast.appearance.saved": "saved — boot appearance applies on next reboot",

  // Recovery
  "recovery.title": "Recovery",
  "recovery.restart": "Restart",
  "recovery.factory": "Factory reset…",
  "recovery.confirm.restart":
    "Soft-reset the device? Active SSE connections will drop and reconnect.",
  "recovery.confirm.factory":
    'Factory reset wipes STACKCHAN.RON, BLE bonds, and the camera capture, then reboots.\n\nType "erase" to confirm.',
  "recovery.hint":
    "Both routes always require an authenticated bearer token, even when global auth is disabled — destructive ops opt-in only. Restart soft-resets via esp_hal::system::software_reset; factory-reset additionally wipes STACKCHAN.RON, BONDS.BIN, CAPTURE.565, and the staging files.",
  "toast.restart": "device rebooting…",
  "toast.factory.cancelled": "factory-reset cancelled",
  "toast.factory.wiping": "device wiping + rebooting…",

  // Crash banner
  "crash.title": "Previous boot crashed",
  "crash.dismiss": "Dismiss",
  "toast.crash.cleared": "crash log cleared",

  // Shared actions
  "toast.reset": "reset",
  "toast.muted": "muted",
  "toast.unmuted": "unmuted",
  "auth.prompt": "Auth token required. Enter Bearer token:",
};

const ZH: Record<string, string> = {
  "brand.sub": "控制台",
  "nav.status": "状态",
  "nav.behavior": "行为",
  "nav.motion": "动作",
  "nav.voice": "声音",
  "nav.vision": "视觉",
  "nav.diagnostics": "诊断",
  "nav.system": "系统",
  "nav.aria": "{label}（按 g 再按 {key}）",
  "nav.label": "页面导航",
  "lang.label": "语言",
  "link.up": "链路正常",
  "link.bad": "链路断开",
  "link.connecting": "连接中",
  "link.host-aria": "设备地址",
  "link.hint.a": "按 ",
  "link.hint.b": " 查看快捷键",
  "console.aria": "操作控制台",

  "page.status": "状态",
  "page.status.tag": "实时",
  "page.behavior": "行为",
  "page.motion": "动作",
  "page.voice": "声音",
  "page.vision": "视觉",
  "page.diagnostics": "诊断",
  "page.system": "系统",

  "kbd.title": "键盘快捷键",
  "kbd.heading": "快捷键",
  "kbd.emotion": "设置情绪（行为页）",
  "kbd.reset": "重置",
  "kbd.mute": "切换静音",
  "kbd.section": "跳转页面",
  "kbd.overlay": "打开本面板",
  "kbd.close": "关闭",

  "statusbar.aria": "设备实时遥测",
  "stat.emotion": "情绪",
  "stat.mood": "心情",
  "stat.pose": "姿态",
  "stat.battery": "电池",
  "stat.wifi": "网络",
  "stat.audio": "音频",
  "wifi.up": "已连接",
  "wifi.down": "未连接",
  "audio.muted": "已静音",

  "conn.live": "在线",
  "conn.disconnected": "已断开",
  "conn.connecting": "连接中…",

  "state.title": "状态",
  "state.emotion": "情绪",
  "state.mood": "心情",
  "state.decorator": "表情装饰",
  "state.decorator.none": "无",
  "state.pose": "头部姿态",
  "state.pose.base": "水平 {pan}°，俯仰 {tilt}°",
  "state.pose.actual": "（实际：水平 {pan}°、俯仰 {tilt}°）",
  "state.battery": "电池",
  "state.wifi": "Wi-Fi",
  "state.wifi.up": "已连接 @ {ip}",
  "state.wifi.down": "未连接",

  "emotion.title": "情绪",
  "emotion.reset": "重置",
  "emotion.hold": "保持：{sec} 秒",
  "emotion.hold-sec": "{v} 秒",
  "emotion.hint": "按键 1-9、0、Q/W/E 按设定时长触发情绪；R 重置，M 切换静音。",
  "toast.emotion": "情绪 → {name}（{sec} 秒）",

  "mood.title": "心情",
  "mood.hint":
    "心情在当前情绪之上调整眨眼频率、呼吸幅度和待机微动。仅运行时生效 —— 重启后回到「中性」。",
  "toast.mood": "心情 → {name}",

  "face.title": "脸型",
  "face.hint":
    "选择眼睛与嘴的基础轮廓，情绪仍在其上调整眼睛大小、眨眼频率和呼吸幅度。通过运行时存储跨重启保留。",
  "toast.face": "脸型 → {name}",

  "palette.title": "配色",
  "palette.hint":
    "运行时切换形象皮肤／眼睛／嘴部颜色。通过运行时存储跨重启保留，并优先于系统页的启动外观锁定。",
  "toast.palette": "配色 → {name}",

  "flags.title": "开关",
  "flags.soliloquy": "自言自语",
  "flags.hourly_chime": "整点报时",
  "flags.battery_icon": "电池图标",
  "flags.toast_overlay": "屏幕提示",
  "flags.loading": "加载中…",
  "flags.unavailable": "开关不可用 —— GET /settings 失败（未插 SD 卡？）。",
  "flags.retry": "重试",
  "flags.hint.a": "每个开关通过 POST /behavior 写入一个布尔值到",
  "flags.hint.b":
    "。对应任务在启动时读取该开关，因此改动需重启才生效 —— 固件会回复",
  "flags.hint.c": "以明确这一点。",
  "toast.flags.unavailable": "行为开关不可用（无 SD 卡）",
  "toast.flag.on": "{field} → 开",
  "toast.flag.off": "{field} → 关",
  "toast.flag.on-reboot": "{field} → 开 — 需重启生效",
  "toast.flag.off-reboot": "{field} → 关 — 需重启生效",

  "gestures.title": "姿势",
  "gestures.sleep-head": "睡眠",
  "gestures.sleep": "入睡",
  "gestures.wake": "唤醒",
  "gestures.hint":
    "姿势通过舞蹈播放器执行预置的一次性头部＋情绪脚本。入睡会闭眼、头部放松、灯环熄灭并暂停音频输出；可用「唤醒」按钮、任意触摸或短按电源键唤醒。仅运行时生效 —— 重启后不再入睡。",
  "toast.motion": "动作 → {name}",
  "toast.sleeping": "已入睡",
  "toast.awake": "已唤醒",

  "lookat.title": "注视",
  "lookat.pan": "水平：",
  "lookat.tilt": "俯仰：",
  "lookat.hint":
    "拖动面板可快速瞄准；滑块在松手时提交以便微调。保持 30 秒。有实际位置时以虚线显示舵机真实角度。",
  "toast.lookat": "注视 {pan}°、{tilt}°",
  "posepad.aria": "头部注视面板",
  "posepad.pan": "水平",
  "posepad.tilt": "俯仰",
  "posepad.center": "回中",

  "calib.title": "校准",
  "calib.camera": "摄像头",
  "calib.capture": "拍摄并查看",
  "calib.auto-start": "自动拍摄（每 2 秒）",
  "calib.auto-stop": "停止自动拍摄",
  "calib.lcd-to-camera": "LCD：形象 → 摄像头",
  "calib.lcd-to-avatar": "LCD：摄像头 → 形象",
  "calib.tracker": "追踪器",
  "calib.fov-h": "水平视场角：",
  "calib.fov-v": "垂直视场角：",
  "calib.smooth": "平滑系数 α：",
  "calib.flip-x": "水平翻转",
  "calib.flip-y": "垂直翻转",
  "calib.save-tracker": "保存追踪参数",
  "calib.reload": "重新读取",
  "calib.reset-defaults": "恢复默认值",
  "calib.reset-defaults.title":
    "恢复为本仪表盘内置的回退值（在构建中定义，可能与固件实际默认值有偏差）。不会写入，点击保存才生效。",
  "calib.head-offsets": "头部偏移",
  "calib.yaw-offset": "偏航偏移：",
  "calib.tilt-offset": "俯仰偏移：",
  "calib.save-offsets": "保存偏移",
  "calib.reset-zero": "归零",
  "calib.reset-zero.title": "将本地改动归零（不会写入，点击保存才生效）。",
  "calib.hint":
    "视场角：把目标放在已知角度，POST /look-at，观察头部是否转得过多或不足，按比例调整视场角。翻转：把目标移到中心左侧，看头部是否同样左转 —— 方向相反就打开「水平翻转」，垂直方向同理用「垂直翻转」。平滑系数 α：1.0 为直通（最跟手），取值越低惯性越大。头部偏移：下发 pan = 0 / tilt = 0，目测头部是否正对前方，再微调偏移直到正对。",
  "toast.calib.unavailable": "校准不可用（无 SD 卡）",
  "toast.settings.unavailable": "设置不可用（无 SD 卡）",
  "toast.get_settings": "GET /settings：{status}",
  "toast.get_offsets": "GET /head/offsets：{status}",
  "toast.tracker.saved": "追踪参数已保存",
  "toast.tracker.saved-reboot": "追踪参数已保存 — 需重启生效",
  "toast.offsets.saved": "偏移已保存 — 偏航 {yaw}°，俯仰 {tilt}°",

  "audio.title": "音频",
  "audio.volume": "音量：",
  "audio.mute": "静音",
  "audio.unmute": "取消静音",
  "audio.hint":
    "滑块在短暂去抖后提交 /volume。静音与音量相互独立，取消静音即恢复原音量。两者都写入 STACKCHAN.RON。",
  "toast.volume": "音量 → {v}%",

  "speak.title": "说话",
  "speak.phrase": "语料",
  "speak.locale": "语种",
  "speak.button": "播放",
  "speak.hint": "语料以 PCM 片段预编译进固件。音效 chirp 在所有语种都回退到同一份。",
  "toast.speak": "播放 {phrase}（{locale}）",

  "listen.title": "聆听",
  "listen.button": "聆听 {sec} 秒",
  "listen.reply": "回复",
  "listen.failed": "失败",
  "listen.hint":
    "打开 3 秒聆听窗口：装载 Ear 装饰、置 Attention::Listening，并播放唤醒音效。配置了 agent sidecar 时，回复会通过状态流实时显示在这里。",
  "toast.listen": "开始聆听 {sec} 秒",

  "camera.title": "摄像头",
  "camera.show": "显示预览",
  "camera.hide": "隐藏预览",
  "camera.capture": "拍摄一帧",
  "camera.view": "查看拍摄结果",
  "camera.hint":
    "预览在形象与实时画面之间切换 LCD，两种模式下追踪都继续运行。拍摄写入 /sd/CAPTURE.565（原始 QVGA RGB565）；「查看拍摄结果」取回并渲染。",
  "toast.camera.preview": "摄像头预览",
  "toast.camera.avatar": "形象模式",
  "toast.capture.queued": "已排入拍摄队列 —— 约 500 ms 后用「查看拍摄结果」取回",
  "toast.snapshot.rendered": "快照已渲染",
  "toast.snapshot.size": "尺寸异常 {got}；应为 {want}",
  "toast.canvas.unavailable": "无法获取 canvas 2D 上下文",

  "pair.title": "配对",
  "pair.open": "打开配对窗口（{sec} 秒）",
  "pair.remaining": "剩余 {sec} 秒",
  "pair.hint": "窗口打开期间形象显示配对装饰，并接受新的 ESP-NOW 节点注册。",
  "toast.pair.open": "配对窗口已打开 {sec} 秒",

  "tasks.title": "任务健康",
  "tasks.waiting": "等待第一个看门狗周期…",
  "tasks.beats": "{delta} / ≥{min} 次心跳",
  "tasks.window": "周期 {ms} ms。「过期」= 低于按节奏推算的下限。",
  "toast.tasks": "/tasks：{msg}",

  "sensors.title": "传感器",
  "sensors.empty.title": "暂无传感器读数",
  "sensors.empty.hint": "/sensors 每 1 秒轮询一次。",
  "sensors.imu-accel": "IMU 加速度 (g)",
  "sensors.imu-gyro": "IMU 角速度 (°/s)",
  "sensors.ambient": "环境光照 (lux)",
  "sensors.audio-rms": "音频 RMS",
  "sensors.body-touch": "身体触摸",
  "sensors.high": "强",
  "sensors.mid": "中",
  "sensors.low": "弱",
  "sensors.hint":
    "每 1 秒从 GET /sensors 轮询。生产者写入快照静态值；HTTP 不会消费原始信号。",
  "toast.sensors": "/sensors：{msg}",

  "events.title": "事件",
  "events.empty.title": "暂无事件",
  "events.empty.hint": "/events 每 3 秒轮询一次。",
  "events.since-boot": "自启动以来",
  "events.none": "没有缓冲事件",
  "events.legend.lifecycle": "生命周期",
  "events.legend.control": "控制",
  "events.legend.warn": "警告",
  "toast.events": "/events：{msg}",

  "telemetry.title": "遥测",
  "telemetry.empty.title": "暂无遥测数据",
  "telemetry.empty.hint": "样本通过 /state/stream 送达后卡片即会填充。",
  "telemetry.hint": "客户端环形缓冲区，保存最近约 2 分钟的 /state SSE 样本；刷新页面即重置。",
  "spark.battery": "电池 · 最近 2 分钟",
  "spark.volume": "音量 · 最近 2 分钟",
  "spark.pan": "水平 · 最近 2 分钟",
  "spark.tilt": "俯仰 · 最近 2 分钟",

  "settings.title": "设置",
  "settings.ssid": "网络名称（SSID）",
  "settings.psk": "无线密码（PSK）",
  "settings.psk.placeholder": "留空 = 开放网络",
  "settings.country": "国家代码",
  "settings.hostname": "mDNS 主机名",
  "settings.sntp": "SNTP 服务器（逗号分隔）",
  "settings.token": "认证令牌",
  "settings.sidecar-url": "Sidecar 地址",
  "settings.sidecar-token": "Sidecar 令牌",
  "settings.sidecar-token.placeholder": "留空 = 不发送 Authorization 头",
  "settings.save": "保存",
  "settings.reload": "重新读取",
  "settings.backup": "下载备份",
  "settings.hint.a": "无线密码、认证令牌和 Sidecar 令牌在 GET 中显示为",
  "settings.hint.b":
    "，并预填到表单。保持原样即保留当前值；清空即关闭（开放网络 / 关闭认证 / 不发送 Authorization 头）；输入新值即覆盖。「下载备份」调用 GET /settings/backup，这是唯一需要认证的可读接口 —— 恢复方式是把文件内容粘回表单。",
  "toast.settings.saved-reboot": "已保存 — mdns / sntp / 追踪参数的改动需重启生效",
  "toast.settings.saved": "已保存 — 无需重启即生效",
  "toast.backup.downloaded": "备份已下载",

  "appearance.title": "启动外观",
  "appearance.palette": "配色",
  "appearance.geometry": "脸型",
  "appearance.not-pinned": "（不锁定）",
  "appearance.hint.a": "这里是启动默认值：仅在首次启动（",
  "appearance.hint.b":
    " 不存在）时写入运行时存储。之后通过行为页的配色与脸型卡片（POST /palette、POST /face-geometry）在线修改会写入运行时存储，并在后续启动中优先。保留「",
  "appearance.hint.c": "」即回退到固件默认值。",
  "toast.appearance.saved": "已保存 — 启动外观在下次重启时生效",

  "recovery.title": "恢复",
  "recovery.restart": "重启",
  "recovery.factory": "恢复出厂设置…",
  "recovery.confirm.restart": "要软重启设备吗？当前 SSE 连接会断开并自动重连。",
  "recovery.confirm.factory":
    '恢复出厂设置会清除 STACKCHAN.RON、BLE 绑定和摄像头拍摄结果，然后重启。\n\n输入 "erase" 以确认。',
  "recovery.hint":
    "两条路径始终要求已认证的 Bearer 令牌，即使全局认证已关闭 —— 破坏性操作需显式授权。重启通过 esp_hal::system::software_reset 软复位；恢复出厂设置还会清除 STACKCHAN.RON、BONDS.BIN、CAPTURE.565 以及暂存文件。",
  "toast.restart": "设备正在重启…",
  "toast.factory.cancelled": "已取消恢复出厂设置",
  "toast.factory.wiping": "正在擦除并重启…",

  "crash.title": "上次启动发生崩溃",
  "crash.dismiss": "忽略",
  "toast.crash.cleared": "崩溃日志已清除",

  "toast.reset": "已重置",
  "toast.muted": "已静音",
  "toast.unmuted": "已取消静音",
  "auth.prompt": "需要认证令牌。请输入 Bearer 令牌：",
};

const TABLES: Record<Locale, Record<string, string>> = { en: EN, zh: ZH };

/** Look up `key` in the active locale, substituting `{name}` params. */
export function t(key: string, params?: Params): string {
  const table = TABLES[locale()];
  let text = table[key] ?? EN[key] ?? key;
  if (params) {
    for (const [name, value] of Object.entries(params)) {
      text = text.replaceAll(`{${name}}`, String(value));
    }
  }
  return text;
}

// ─── Wire vocabulary labels ────────────────────────────────────────
// These values travel to the firmware verbatim (POST /emotion, /mood,
// /palette, …); only their rendering is translated. Unknown strings fall
// through untranslated, so a firmware newer than this bundle still shows
// its own names.

type WireKind = "emotion" | "mood" | "geometry" | "palette" | "motion" | "phrase" | "locale";

const WIRE_LABELS: Record<WireKind, Record<string, string>> = {
  emotion: {
    neutral: "中性",
    happy: "开心",
    sad: "难过",
    sleepy: "困倦",
    surprised: "惊讶",
    angry: "生气",
    doubt: "疑惑",
    boring: "无聊",
    hi: "问好",
    loved: "喜爱",
    curious: "好奇",
    confused: "困惑",
    mad: "恼火",
  },
  mood: {
    neutral: "中性",
    calm: "平静",
    playful: "俏皮",
    focus: "专注",
    sleepy: "困倦",
  },
  geometry: {
    default: "默认",
    chibi: "Q版大头",
    wide: "宽眼",
    sleepy: "睡眼",
  },
  palette: {
    default: "默认",
    dark: "暗黑",
    cute: "可爱",
    dog: "狗狗",
  },
  motion: {
    greet: "打招呼",
    nod: "点头",
    shake: "摇头",
    laugh: "大笑",
  },
  phrase: {
    wake_chirp: "唤醒音效",
    pickup_chirp: "被抱起音效",
    startle_chirp: "受惊音效",
    low_battery_chirp: "低电量音效",
    camera_mode_entered_chirp: "进入相机模式音效",
    camera_mode_exited_chirp: "退出相机模式音效",
    greeting: "问候",
    acknowledge_name: "回应称呼",
    battery_low: "电量低提示",
  },
  locale: {
    en: "英语",
    ja: "日语",
    zh: "中文",
  },
};

export function wireLabel(kind: WireKind, value: string): string {
  if (locale() === "en") return value;
  return WIRE_LABELS[kind]?.[value] ?? value;
}

/** Uppercased for zh-safe status tiles; Latin keeps its HUD shout. */
export function wireLabelUpper(kind: WireKind, value: string): string {
  return wireLabel(kind, value).toUpperCase();
}

/** Button label for a wire value: English keeps the capitalized wire id. */
export function wireButton(kind: WireKind, value: string): string {
  if (locale() === "en") return value.charAt(0).toUpperCase() + value.slice(1);
  return wireLabel(kind, value);
}

/** Event timeline kind tags (`lifecycle` / `control` / `warn`) come off
 *  the wire and double as the CSS class hooks; only the label is mapped. */
const EVENT_KIND_ZH: Record<string, string> = {
  lifecycle: "生命周期",
  control: "控制",
  warn: "警告",
};

export function eventKindLabel(kind: string): string {
  if (locale() === "en") return kind;
  return EVENT_KIND_ZH[kind] ?? kind;
}
