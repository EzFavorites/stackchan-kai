// Espressif esp-dsp 1.8.0, modules/dotprod/float/dsps_dotprod_f32_ansi.c.
// Only the ESP-IDF-dependent umbrella include is replaced by the local
// `esp_err.h`; the official function body is unchanged.
#include "esp_err.h"

esp_err_t dsps_dotprod_f32_ansi(const float *src1, const float *src2, float *dest, int len)
{
    float acc = 0;
    for (int i = 0; i < len; i++) {
        acc += src1[i] * src2[i];
    }
    *dest = acc;
    return ESP_OK;
}
