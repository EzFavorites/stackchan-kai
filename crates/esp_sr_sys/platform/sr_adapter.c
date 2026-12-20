// Thin ABI adapters around the official ESP-SR function tables.
//
// This file contains no signal-processing code. It only keeps Rust from
// duplicating the layout of version-specific C function tables.
#include <stdint.h>
#include <stdlib.h>

#include "esp_mn_iface.h"
#include "esp_mn_models.h"
#include "esp_mn_speech_commands.h"
#include "esp_nsn_iface.h"
#include "esp_nsn_models.h"
#include "esp_vadn_iface.h"
#include "esp_vadn_models.h"
#include "esp_wn_iface.h"
#include "esp_wn_models.h"

typedef struct {
    const esp_wn_iface_t *iface;
    model_iface_data_t *data;
} ember_wn_handle_t;

ember_wn_handle_t *ember_wn_create(const char *model_name, int detection_mode)
{
    const esp_wn_iface_t *iface = esp_wn_handle_from_name(model_name);
    if (iface == NULL || iface->create == NULL) {
        return NULL;
    }
    model_iface_data_t *data = iface->create(model_name, (det_mode_t)detection_mode);
    if (data == NULL) {
        return NULL;
    }
    ember_wn_handle_t *handle = malloc(sizeof(*handle));
    if (handle == NULL) {
        iface->destroy(data);
        return NULL;
    }
    handle->iface = iface;
    handle->data = data;
    return handle;
}

int ember_wn_chunk_size(ember_wn_handle_t *handle)
{
    return handle->iface->get_samp_chunksize(handle->data);
}

int ember_wn_sample_rate(ember_wn_handle_t *handle)
{
    return handle->iface->get_samp_rate(handle->data);
}

int ember_wn_word_count(ember_wn_handle_t *handle)
{
    return handle->iface->get_word_num(handle->data);
}

const char *ember_wn_word_name(ember_wn_handle_t *handle, int index)
{
    return handle->iface->get_word_name(handle->data, index);
}

int ember_wn_detect(ember_wn_handle_t *handle, int16_t *samples)
{
    return (int)handle->iface->detect(handle->data, samples);
}

void ember_wn_reset(ember_wn_handle_t *handle)
{
    handle->iface->clean(handle->data);
}

void ember_wn_destroy(ember_wn_handle_t *handle)
{
    if (handle != NULL) {
        handle->iface->destroy(handle->data);
        free(handle);
    }
}

typedef struct {
    const esp_vadn_iface_t *iface;
    model_iface_data_t *data;
} ember_vadn_handle_t;

ember_vadn_handle_t *ember_vadn_create(
    const char *model_name,
    int mode,
    int channel_count,
    int minimum_speech_ms,
    int minimum_noise_ms)
{
    const esp_vadn_iface_t *iface = esp_vadn_handle_from_name(model_name);
    if (iface == NULL || iface->create == NULL) {
        return NULL;
    }
    model_iface_data_t *data = iface->create(
        model_name,
        (vad_mode_t)mode,
        channel_count,
        minimum_speech_ms,
        minimum_noise_ms);
    if (data == NULL) {
        return NULL;
    }
    ember_vadn_handle_t *handle = malloc(sizeof(*handle));
    if (handle == NULL) {
        iface->destroy(data);
        return NULL;
    }
    handle->iface = iface;
    handle->data = data;
    return handle;
}

int ember_vadn_chunk_size(ember_vadn_handle_t *handle)
{
    return handle->iface->get_samp_chunksize(handle->data);
}

int ember_vadn_sample_rate(ember_vadn_handle_t *handle)
{
    return handle->iface->get_samp_rate(handle->data);
}

int ember_vadn_detect(ember_vadn_handle_t *handle, int16_t *samples)
{
    return (int)handle->iface->detect(handle->data, samples);
}

void ember_vadn_reset(ember_vadn_handle_t *handle)
{
    handle->iface->clean(handle->data);
}

void ember_vadn_destroy(ember_vadn_handle_t *handle)
{
    if (handle != NULL) {
        handle->iface->destroy(handle->data);
        free(handle);
    }
}

typedef struct {
    const esp_nsn_iface_t *iface;
    esp_nsn_data_t *data;
} ember_nsn_handle_t;

ember_nsn_handle_t *ember_nsn_create(char *model_name)
{
    const esp_nsn_iface_t *iface = esp_nsnet_handle_from_name(model_name);
    if (iface == NULL || iface->create == NULL) {
        return NULL;
    }
    esp_nsn_data_t *data = iface->create(model_name);
    if (data == NULL) {
        return NULL;
    }
    ember_nsn_handle_t *handle = malloc(sizeof(*handle));
    if (handle == NULL) {
        iface->destroy(data);
        return NULL;
    }
    handle->iface = iface;
    handle->data = data;
    return handle;
}

int ember_nsn_chunk_size(ember_nsn_handle_t *handle)
{
    return handle->iface->get_samp_chunksize(handle->data);
}

int ember_nsn_sample_rate(ember_nsn_handle_t *handle)
{
    return handle->iface->get_samp_rate(handle->data);
}

int ember_nsn_process(ember_nsn_handle_t *handle, int16_t *input, int16_t *output)
{
    return handle->iface->process(handle->data, input, output);
}

void ember_nsn_destroy(ember_nsn_handle_t *handle)
{
    if (handle != NULL) {
        handle->iface->destroy(handle->data);
        free(handle);
    }
}

typedef struct {
    esp_mn_iface_t *iface;
    model_iface_data_t *data;
} ember_mn_handle_t;

ember_mn_handle_t *ember_mn_create(char *model_name, int timeout_ms)
{
    esp_mn_iface_t *iface = esp_mn_handle_from_name(model_name);
    if (iface == NULL || iface->create == NULL) {
        return NULL;
    }
    model_iface_data_t *data = iface->create(model_name, timeout_ms);
    if (data == NULL) {
        return NULL;
    }
    ember_mn_handle_t *handle = malloc(sizeof(*handle));
    if (handle == NULL) {
        iface->destroy(data);
        return NULL;
    }
    handle->iface = iface;
    handle->data = data;
    if (esp_mn_commands_alloc(iface, data) != ESP_OK) {
        iface->destroy(data);
        free(handle);
        return NULL;
    }
    return handle;
}

int ember_mn_chunk_size(ember_mn_handle_t *handle)
{
    return handle->iface->get_samp_chunksize(handle->data);
}

int ember_mn_sample_rate(ember_mn_handle_t *handle)
{
    return handle->iface->get_samp_rate(handle->data);
}

int ember_mn_add_command(ember_mn_handle_t *handle, int command_id, const char *text)
{
    (void)handle;
    return esp_mn_commands_add(command_id, text);
}

int ember_mn_add_phoneme_command(ember_mn_handle_t *handle, int command_id,
                                  const char *text, const char *phonemes)
{
    (void)handle;
    return esp_mn_commands_phoneme_add(command_id, text, phonemes);
}

int ember_mn_clear_commands(ember_mn_handle_t *handle)
{
    (void)handle;
    return esp_mn_commands_clear();
}

int ember_mn_commit_commands(ember_mn_handle_t *handle)
{
    (void)handle;
    esp_mn_error_t *errors = esp_mn_commands_update();
    return errors == NULL ? 0 : errors->num;
}

int ember_mn_detect(ember_mn_handle_t *handle, int16_t *samples)
{
    return (int)handle->iface->detect(handle->data, samples);
}

static esp_mn_results_t *ember_mn_results(ember_mn_handle_t *handle)
{
    return handle->iface->get_results(handle->data);
}

int ember_mn_result_count(ember_mn_handle_t *handle)
{
    esp_mn_results_t *results = ember_mn_results(handle);
    return results == NULL ? 0 : results->num;
}

int ember_mn_result_command_id(ember_mn_handle_t *handle, int index)
{
    esp_mn_results_t *results = ember_mn_results(handle);
    return results == NULL || index < 0 || index >= results->num ? -1 : results->command_id[index];
}

int ember_mn_result_phrase_id(ember_mn_handle_t *handle, int index)
{
    esp_mn_results_t *results = ember_mn_results(handle);
    return results == NULL || index < 0 || index >= results->num ? -1 : results->phrase_id[index];
}

float ember_mn_result_probability(ember_mn_handle_t *handle, int index)
{
    esp_mn_results_t *results = ember_mn_results(handle);
    return results == NULL || index < 0 || index >= results->num ? 0.0f : results->prob[index];
}

void ember_mn_reset(ember_mn_handle_t *handle)
{
    handle->iface->clean(handle->data);
}

void ember_mn_destroy(ember_mn_handle_t *handle)
{
    if (handle != NULL) {
        esp_mn_commands_free();
        handle->iface->destroy(handle->data);
        free(handle);
    }
}
