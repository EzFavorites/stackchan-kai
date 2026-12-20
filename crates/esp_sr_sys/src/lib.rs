#![no_std]
#![allow(non_camel_case_types)]

//! Raw bindings and the minimum bare-metal ABI needed by Espressif ESP-SR.
//!
//! The native AEC implementation is the unmodified official
//! `libesp_audio_processor.a`; this crate does not implement an echo canceller.

#[cfg(feature = "esp32s3")]
use core::ffi::c_char;
use core::ffi::{c_int, c_void};

/// C representation of `aec_mode_t` from `include/esp32s3/esp_aec.h`.
pub type aec_mode_t = c_int;
pub const AEC_MODE_SR_LOW_COST: aec_mode_t = 0;
pub const AEC_MODE_SR_HIGH_PERF: aec_mode_t = 1;
pub const AEC_MODE_VOIP_LOW_COST: aec_mode_t = 3;
pub const AEC_MODE_VOIP_HIGH_PERF: aec_mode_t = 4;
pub const AEC_MODE_FD_LOW_COST: aec_mode_t = 5;
pub const AEC_MODE_FD_HIGH_PERF: aec_mode_t = 6;

/// C representation of `aec_nlp_level_t`.
pub type aec_nlp_level_t = c_int;
pub const AEC_NLP_LEVEL_NORMAL: aec_nlp_level_t = 0;
pub const AEC_NLP_LEVEL_AGGR: aec_nlp_level_t = 1;
pub const AEC_NLP_LEVEL_VERYAGGR: aec_nlp_level_t = 2;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct aec_config_t {
    pub mic_num: c_int,
    pub ref_num: c_int,
    pub out_num: c_int,
    pub filter_length: c_int,
    pub sample_rate: c_int,
    pub caps: u32,
    pub mode: aec_mode_t,
    pub nlp_level: aec_nlp_level_t,
}

/// Public layout from the official header. Treat fields as implementation
/// details; safe code uses only pointers returned by the library.
#[repr(C)]
pub struct aec_handle_t {
    pub aec_handle: *mut c_void,
    pub frame_size: c_int,
    pub config: aec_config_t,
}

#[cfg(feature = "esp32s3")]
unsafe extern "C" {
    pub fn aec_create(
        sample_rate: c_int,
        filter_length: c_int,
        channel_num: c_int,
        mode: aec_mode_t,
    ) -> *mut aec_handle_t;
    pub fn aec_create_from_config(config: *mut aec_config_t) -> *mut aec_handle_t;
    pub fn aec_get_chunksize(handle: *const aec_handle_t) -> c_int;
    pub fn aec_process(
        handle: *const aec_handle_t,
        mic: *mut i16,
        reference: *mut i16,
        output: *mut i16,
    );
    pub fn aec_linear_process(
        handle: *const aec_handle_t,
        mic: *mut i16,
        reference: *mut i16,
        output: *mut i16,
    );
    pub fn aec_nlp_process(handle: *const aec_handle_t, output: *mut i16) -> c_int;
    pub fn aec_set_nlp_level(
        handle: *const aec_handle_t,
        level: aec_nlp_level_t,
    ) -> aec_nlp_level_t;
    pub fn aec_get_mode_string(mode: aec_mode_t) -> *mut c_char;
    pub fn aec_get_nlp_string(level: aec_nlp_level_t) -> *mut c_char;
    pub fn aec_get_config_string(handle: *const aec_handle_t) -> *mut c_char;
    pub fn aec_destroy(handle: *mut aec_handle_t);
}

/// Opaque model list parsed by the official `model_path.c` loader.
#[repr(C)]
pub struct srmodel_list_t {
    _private: [u8; 0],
}

/// Opaque handles owned by the version-pinned C function-table adapters.
#[repr(C)]
pub struct ember_wn_handle_t {
    _private: [u8; 0],
}
#[repr(C)]
pub struct ember_vadn_handle_t {
    _private: [u8; 0],
}
#[repr(C)]
pub struct ember_nsn_handle_t {
    _private: [u8; 0],
}
#[repr(C)]
pub struct ember_mn_handle_t {
    _private: [u8; 0],
}

pub type vad_handle_t = *mut c_void;
pub type vad_mode_t = c_int;
pub const VAD_MODE_0: vad_mode_t = 0;
pub const VAD_MODE_1: vad_mode_t = 1;
pub const VAD_MODE_2: vad_mode_t = 2;
pub const VAD_MODE_3: vad_mode_t = 3;
pub const VAD_MODE_4: vad_mode_t = 4;
pub type vad_state_t = c_int;
pub const VAD_SILENCE: vad_state_t = 0;
pub const VAD_SPEECH: vad_state_t = 1;

pub type det_mode_t = c_int;
pub const DET_MODE_90: det_mode_t = 0;
pub const DET_MODE_95: det_mode_t = 1;

pub type esp_mn_state_t = c_int;
pub const ESP_MN_STATE_DETECTING: esp_mn_state_t = 0;
pub const ESP_MN_STATE_DETECTED: esp_mn_state_t = 1;
pub const ESP_MN_STATE_TIMEOUT: esp_mn_state_t = 2;

#[cfg(feature = "esp32s3")]
unsafe extern "C" {
    pub fn srmodel_load(root: *const c_void) -> *mut srmodel_list_t;
    pub fn srmodel_host_deinit(models: *mut srmodel_list_t);
    pub fn esp_srmodel_filter(
        models: *mut srmodel_list_t,
        keyword1: *const c_char,
        keyword2: *const c_char,
    ) -> *mut c_char;

    pub fn vad_create_with_param(
        mode: vad_mode_t,
        sample_rate: c_int,
        frame_ms: c_int,
        minimum_speech_ms: c_int,
        minimum_noise_ms: c_int,
    ) -> vad_handle_t;
    pub fn vad_process(
        handle: vad_handle_t,
        data: *mut i16,
        sample_rate: c_int,
        frame_ms: c_int,
    ) -> vad_state_t;
    pub fn vad_process_with_trigger(handle: vad_handle_t, data: *mut i16) -> vad_state_t;
    pub fn vad_reset_trigger(handle: vad_handle_t);
    pub fn vad_destroy(handle: vad_handle_t);

    pub fn ns_create(frame_ms: c_int) -> *mut c_void;
    pub fn ns_pro_create(frame_ms: c_int, mode: c_int, sample_rate: c_int) -> *mut c_void;
    pub fn ns_process(handle: *mut c_void, input: *mut i16, output: *mut i16);
    pub fn ns_destroy(handle: *mut c_void);

    pub fn esp_agc_open(mode: c_int, sample_rate: c_int) -> *mut c_void;
    pub fn set_agc_config(
        handle: *mut c_void,
        gain_db: c_int,
        limiter_enabled: c_int,
        target_level_dbfs: c_int,
    );
    pub fn esp_agc_process(
        handle: *mut c_void,
        input: *mut i16,
        output: *mut i16,
        frame_size: c_int,
        sample_rate: c_int,
    ) -> c_int;
    pub fn esp_agc_close(handle: *mut c_void);

    pub fn ember_wn_create(
        model_name: *const c_char,
        detection_mode: det_mode_t,
    ) -> *mut ember_wn_handle_t;
    pub fn ember_wn_chunk_size(handle: *mut ember_wn_handle_t) -> c_int;
    pub fn ember_wn_sample_rate(handle: *mut ember_wn_handle_t) -> c_int;
    pub fn ember_wn_word_count(handle: *mut ember_wn_handle_t) -> c_int;
    pub fn ember_wn_word_name(handle: *mut ember_wn_handle_t, index: c_int) -> *const c_char;
    pub fn ember_wn_detect(handle: *mut ember_wn_handle_t, samples: *mut i16) -> c_int;
    pub fn ember_wn_reset(handle: *mut ember_wn_handle_t);
    pub fn ember_wn_destroy(handle: *mut ember_wn_handle_t);

    pub fn ember_vadn_create(
        model_name: *const c_char,
        mode: vad_mode_t,
        channel_count: c_int,
        minimum_speech_ms: c_int,
        minimum_noise_ms: c_int,
    ) -> *mut ember_vadn_handle_t;
    pub fn ember_vadn_chunk_size(handle: *mut ember_vadn_handle_t) -> c_int;
    pub fn ember_vadn_sample_rate(handle: *mut ember_vadn_handle_t) -> c_int;
    pub fn ember_vadn_detect(handle: *mut ember_vadn_handle_t, samples: *mut i16) -> c_int;
    pub fn ember_vadn_reset(handle: *mut ember_vadn_handle_t);
    pub fn ember_vadn_destroy(handle: *mut ember_vadn_handle_t);

    pub fn ember_nsn_create(model_name: *mut c_char) -> *mut ember_nsn_handle_t;
    pub fn ember_nsn_chunk_size(handle: *mut ember_nsn_handle_t) -> c_int;
    pub fn ember_nsn_sample_rate(handle: *mut ember_nsn_handle_t) -> c_int;
    pub fn ember_nsn_process(
        handle: *mut ember_nsn_handle_t,
        input: *mut i16,
        output: *mut i16,
    ) -> c_int;
    pub fn ember_nsn_destroy(handle: *mut ember_nsn_handle_t);

    pub fn ember_mn_create(model_name: *mut c_char, timeout_ms: c_int) -> *mut ember_mn_handle_t;
    pub fn ember_mn_chunk_size(handle: *mut ember_mn_handle_t) -> c_int;
    pub fn ember_mn_sample_rate(handle: *mut ember_mn_handle_t) -> c_int;
    pub fn ember_mn_add_command(
        handle: *mut ember_mn_handle_t,
        command_id: c_int,
        text: *const c_char,
    ) -> c_int;
    pub fn ember_mn_add_phoneme_command(
        handle: *mut ember_mn_handle_t,
        command_id: c_int,
        text: *const c_char,
        phonemes: *const c_char,
    ) -> c_int;
    pub fn ember_mn_clear_commands(handle: *mut ember_mn_handle_t) -> c_int;
    pub fn ember_mn_commit_commands(handle: *mut ember_mn_handle_t) -> c_int;
    pub fn ember_mn_detect(handle: *mut ember_mn_handle_t, samples: *mut i16) -> c_int;
    pub fn ember_mn_result_count(handle: *mut ember_mn_handle_t) -> c_int;
    pub fn ember_mn_result_command_id(handle: *mut ember_mn_handle_t, index: c_int) -> c_int;
    pub fn ember_mn_result_phrase_id(handle: *mut ember_mn_handle_t, index: c_int) -> c_int;
    pub fn ember_mn_result_probability(handle: *mut ember_mn_handle_t, index: c_int) -> f32;
    pub fn ember_mn_reset(handle: *mut ember_mn_handle_t);
    pub fn ember_mn_destroy(handle: *mut ember_mn_handle_t);
}

/// Official model files selected for the board test and packed at build time.
///
/// The object is aligned because the native model readers retain pointers
/// directly into this read-only blob.
#[cfg(feature = "esp32s3")]
#[repr(C, align(16))]
pub struct AlignedDefaultModels(
    pub [u8; include_bytes!(concat!(env!("OUT_DIR"), "/srmodels.bin")).len()],
);

#[cfg(feature = "esp32s3")]
pub static DEFAULT_MODELS: AlignedDefaultModels =
    AlignedDefaultModels(*include_bytes!(concat!(env!("OUT_DIR"), "/srmodels.bin")));

#[cfg(feature = "esp32s3")]
pub fn default_models() -> &'static [u8] {
    &DEFAULT_MODELS.0
}

// ESP-IDF heap capability values used by ESP-SR. The bare-metal adapter maps
// them to the allocator supplied by the application through esp-alloc.
pub const MALLOC_CAP_8BIT: u32 = 1 << 2;
pub const MALLOC_CAP_SPIRAM: u32 = 1 << 10;
pub const MALLOC_CAP_INTERNAL: u32 = 1 << 11;

#[cfg(feature = "esp32s3")]
mod baremetal_abi {
    use core::{ffi::c_void, ptr};

    // `sr_malloc_psram` is provided by the firmware binary: esp-alloc has no
    // PSRAM malloc symbol, so the application registers one backed by its
    // External heap region (same 4-byte size header as `malloc`).
    //
    // Every ESP-SR allocation — big and small, any caps tag — is served from
    // that PSRAM pool. The 72 KiB internal heap is maxed out by the linker
    // (dram2 has ~16 bytes spare at HEAP_SIZE=72*1024) and must be preserved
    // for esp-radio task stacks, which `Task::new` allocates via
    // `InternalMemory` at Wi-Fi start. Letting even the small ESP-SR structs
    // land internal left Wi-Fi start racing WakeNet init for the last few KiB
    // (`Failed to allocate stack` from esp-rtos `task/mod.rs`).
    unsafe extern "C" {
        fn free(ptr: *mut c_void);
        fn sr_malloc_psram(size: usize) -> *mut c_void;
    }

    const MIN_ALIGN: usize = 16;
    const MAX_ALIGNED_ALLOCATIONS: usize = 128;

    // Only explicitly aligned allocations need an over-allocation mapping.
    // ESP-SR creates/destroys the AEC during application initialization, so
    // this fixed no-heap table is intentionally single-threaded. Plain
    // heap_caps_malloc/calloc pointers are passed through unchanged because
    // some official objects are released with the ordinary C `free` ABI.
    static mut ALIGNED_ALLOCATIONS: [(usize, usize); MAX_ALIGNED_ALLOCATIONS] =
        [(0, 0); MAX_ALIGNED_ALLOCATIONS];

    unsafe fn remember_aligned(aligned: *mut c_void, base: *mut c_void) -> bool {
        let records = core::ptr::addr_of_mut!(ALIGNED_ALLOCATIONS).cast::<(usize, usize)>();
        for index in 0..MAX_ALIGNED_ALLOCATIONS {
            let record = unsafe { records.add(index) };
            if unsafe { record.read().0 } == 0 {
                unsafe { record.write((aligned as usize, base as usize)) };
                return true;
            }
        }
        false
    }

    unsafe fn take_aligned(aligned: *mut c_void) -> Option<*mut c_void> {
        let records = core::ptr::addr_of_mut!(ALIGNED_ALLOCATIONS).cast::<(usize, usize)>();
        for index in 0..MAX_ALIGNED_ALLOCATIONS {
            let record = unsafe { records.add(index) };
            let value = unsafe { record.read() };
            if value.0 == aligned as usize {
                unsafe { record.write((0, 0)) };
                return Some(value.1 as *mut c_void);
            }
        }
        None
    }

    /// Single allocation decision point for every `heap_caps_*` entry.
    ///
    /// Runtime measurement showed `WakeNet::new` requests ~300 KB; every
    /// allocation is now routed to `sr_malloc_psram` (firmware's External
    /// heap), including small structs and `MALLOC_CAP_INTERNAL`-tagged DSP
    /// scratch. WakeNet runs CPU-only with the cache enabled, so PSRAM is
    /// safe, and keeping ESP-SR completely out of the 72 KiB internal pool
    /// leaves it for esp-radio's task stacks.
    unsafe fn allocate(size: usize, _caps: u32) -> *mut c_void {
        unsafe { sr_malloc_psram(size) }
    }

    unsafe fn allocate_zeroed(count: usize, size: usize, _caps: u32) -> *mut c_void {
        let Ok(count) = u32::try_from(count) else {
            return ptr::null_mut();
        };
        let Some(total) = (count as usize).checked_mul(size) else {
            return ptr::null_mut();
        };
        let p = unsafe { sr_malloc_psram(total) } as *mut u8;
        if !p.is_null() {
            unsafe { core::ptr::write_bytes(p, 0, total) };
        }
        p.cast()
    }

    unsafe fn aligned_allocate(
        alignment: usize,
        size: usize,
        zeroed: bool,
        caps: u32,
    ) -> *mut c_void {
        let alignment = alignment.max(MIN_ALIGN).next_power_of_two();
        let Some(total) = size.checked_add(alignment - 1) else {
            return ptr::null_mut();
        };

        let base = if zeroed {
            // SAFETY: forwarded to the application-provided C allocator.
            unsafe { allocate_zeroed(1, total, caps) }
        } else {
            // SAFETY: forwarded to the application-provided C allocator.
            unsafe { allocate(total, caps) }
        } as *mut u8;
        if base.is_null() {
            return ptr::null_mut();
        }

        let aligned = ((base as usize + alignment - 1) & !(alignment - 1)) as *mut c_void;
        if !unsafe { remember_aligned(aligned, base.cast()) } {
            unsafe { free(base.cast()) };
            return ptr::null_mut();
        }
        aligned
    }

    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn heap_caps_malloc(size: usize, caps: u32) -> *mut c_void {
        // SAFETY: exported C allocation function; caller owns the result.
        unsafe { allocate(size, caps) }
    }

    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn heap_caps_calloc(
        count: usize,
        size: usize,
        caps: u32,
    ) -> *mut c_void {
        if count.checked_mul(size).is_none() {
            return ptr::null_mut();
        }
        // SAFETY: exported C allocation function; caller owns the result.
        unsafe { allocate_zeroed(count, size, caps) }
    }

    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn heap_caps_aligned_alloc(
        alignment: usize,
        size: usize,
        caps: u32,
    ) -> *mut c_void {
        // SAFETY: exported C allocation function; caller owns the result.
        unsafe { aligned_allocate(alignment, size, false, caps) }
    }

    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn heap_caps_aligned_calloc(
        alignment: usize,
        count: usize,
        size: usize,
        caps: u32,
    ) -> *mut c_void {
        let Some(bytes) = count.checked_mul(size) else {
            return ptr::null_mut();
        };
        // SAFETY: exported C allocation function; caller owns the result.
        unsafe { aligned_allocate(alignment, bytes, true, caps) }
    }

    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn heap_caps_free(ptr: *mut c_void) {
        if ptr.is_null() {
            return;
        }
        let base = unsafe { take_aligned(ptr) }.unwrap_or(ptr);
        unsafe { free(base) };
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn ceil(value: f64) -> f64 {
        libm::ceil(value)
    }
    #[unsafe(no_mangle)]
    pub extern "C" fn cos(value: f64) -> f64 {
        libm::cos(value)
    }
    #[unsafe(no_mangle)]
    pub extern "C" fn cosf(value: f32) -> f32 {
        libm::cosf(value)
    }
    #[unsafe(no_mangle)]
    pub extern "C" fn exp(value: f64) -> f64 {
        libm::exp(value)
    }
    #[unsafe(no_mangle)]
    pub extern "C" fn expf(value: f32) -> f32 {
        libm::expf(value)
    }
    #[unsafe(no_mangle)]
    pub extern "C" fn floor(value: f64) -> f64 {
        libm::floor(value)
    }
    #[unsafe(no_mangle)]
    pub extern "C" fn floorf(value: f32) -> f32 {
        libm::floorf(value)
    }
    #[unsafe(no_mangle)]
    pub extern "C" fn roundf(value: f32) -> f32 {
        libm::roundf(value)
    }
    #[unsafe(no_mangle)]
    pub extern "C" fn sin(value: f64) -> f64 {
        libm::sin(value)
    }
    #[unsafe(no_mangle)]
    pub extern "C" fn sqrt(value: f64) -> f64 {
        libm::sqrt(value)
    }
    #[unsafe(no_mangle)]
    pub extern "C" fn sqrtf(value: f32) -> f32 {
        libm::sqrtf(value)
    }
}
