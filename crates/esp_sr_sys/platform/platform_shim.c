// Minimal ABI surface required by the official prebuilt AEC and dl_fft.
// This file deliberately contains no signal-processing implementation.
#include <stddef.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

#define ESP_SR_WEAK __attribute__((weak))

// These fallbacks are weak so a larger bare-metal application (for example
// one using esp-radio) can provide its own logging/stdio ABI without duplicate
// definitions. The AEC itself does not depend on their output.
ESP_SR_WEAK uint32_t esp_log_timestamp(void) { return 0; }

ESP_SR_WEAK void esp_log_write(int level, const char *tag, const char *format, ...)
{
    (void)level;
    (void)tag;
    (void)format;
}

ESP_SR_WEAK int printf(const char *format, ...)
{
    (void)format;
    return 0;
}

ESP_SR_WEAK int fprintf(void *stream, const char *format, ...)
{
    (void)stream;
    (void)format;
    return 0;
}

ESP_SR_WEAK size_t fwrite(const void *ptr, size_t size, size_t count, void *stream)
{
    (void)ptr;
    (void)size;
    (void)stream;
    return count;
}

ESP_SR_WEAK int putchar(int character) { return character; }
ESP_SR_WEAK int puts(const char *string)
{
    (void)string;
    return 0;
}

static void append_char(char **output, char value)
{
    **output = value;
    (*output)++;
}

static void append_unsigned(char **output, unsigned long value)
{
    char reversed[24];
    int count = 0;
    do {
        reversed[count++] = (char)('0' + value % 10);
        value /= 10;
    } while (value != 0);
    while (count != 0) {
        append_char(output, reversed[--count]);
    }
}

// The native models use sprintf to construct parameter keys such as
// "conv12_w" and in-memory pseudo paths. This intentionally small formatter
// implements the conversions found by auditing the pinned archives.
ESP_SR_WEAK int sprintf(char *output, const char *format, ...)
{
    char *start = output;
    va_list args;
    va_start(args, format);
    while (*format != '\0') {
        if (*format++ != '%') {
            append_char(&output, format[-1]);
            continue;
        }
        if (*format == '%') {
            append_char(&output, *format++);
            continue;
        }
        int precision = 3;
        while (*format >= '0' && *format <= '9') {
            format++;
        }
        if (*format == '.') {
            format++;
            precision = 0;
            while (*format >= '0' && *format <= '9') {
                precision = precision * 10 + (*format++ - '0');
            }
        }
        int is_long = *format == 'l';
        if (is_long) {
            format++;
        }
        switch (*format++) {
        case 's': {
            const char *text = va_arg(args, const char *);
            if (text == NULL) text = "(null)";
            while (*text) append_char(&output, *text++);
            break;
        }
        case 'c':
            append_char(&output, (char)va_arg(args, int));
            break;
        case 'd':
        case 'i': {
            long value = is_long ? va_arg(args, long) : va_arg(args, int);
            if (value < 0) {
                append_char(&output, '-');
                append_unsigned(&output, (unsigned long)(-(value + 1)) + 1);
            } else {
                append_unsigned(&output, (unsigned long)value);
            }
            break;
        }
        case 'u': {
            unsigned long value = is_long ? va_arg(args, unsigned long) : va_arg(args, unsigned int);
            append_unsigned(&output, value);
            break;
        }
        case 'f': {
            double value = va_arg(args, double);
            if (value < 0) {
                append_char(&output, '-');
                value = -value;
            }
            unsigned long whole = (unsigned long)value;
            append_unsigned(&output, whole);
            if (precision > 0) {
                append_char(&output, '.');
                value -= (double)whole;
                for (int i = 0; i < precision; i++) {
                    value *= 10.0;
                    int digit = (int)value;
                    append_char(&output, (char)('0' + digit));
                    value -= digit;
                }
            }
            break;
        }
        default:
            append_char(&output, '?');
            break;
        }
    }
    va_end(args);
    *output = '\0';
    return (int)(output - start);
}

ESP_SR_WEAK char *strncat(char *destination, const char *source, size_t count)
{
    char *out = destination + strlen(destination);
    while (count-- != 0 && *source != '\0') {
        *out++ = *source++;
    }
    *out = '\0';
    return destination;
}

ESP_SR_WEAK char *strdup(const char *source)
{
    size_t size = strlen(source) + 1;
    char *copy = malloc(size);
    if (copy != NULL) memcpy(copy, source, size);
    return copy;
}

static int is_delimiter(char value, const char *delimiters)
{
    while (*delimiters != '\0') {
        if (value == *delimiters++) return 1;
    }
    return 0;
}

ESP_SR_WEAK char *strtok(char *string, const char *delimiters)
{
    static char *next;
    if (string != NULL) next = string;
    if (next == NULL) return NULL;
    while (*next != '\0' && is_delimiter(*next, delimiters)) next++;
    if (*next == '\0') {
        next = NULL;
        return NULL;
    }
    char *token = next;
    while (*next != '\0' && !is_delimiter(*next, delimiters)) next++;
    if (*next != '\0') *next++ = '\0'; else next = NULL;
    return token;
}

ESP_SR_WEAK double strtod(const char *text, char **end)
{
    const char *cursor = text;
    while (*cursor == ' ' || *cursor == '\t' || *cursor == '\r' || *cursor == '\n') cursor++;
    int negative = 0;
    if (*cursor == '+' || *cursor == '-') negative = *cursor++ == '-';
    double value = 0.0;
    int digits = 0;
    while (*cursor >= '0' && *cursor <= '9') {
        value = value * 10.0 + (*cursor++ - '0');
        digits++;
    }
    if (*cursor == '.') {
        cursor++;
        double scale = 0.1;
        while (*cursor >= '0' && *cursor <= '9') {
            value += (*cursor++ - '0') * scale;
            scale *= 0.1;
            digits++;
        }
    }
    if (digits != 0 && (*cursor == 'e' || *cursor == 'E')) {
        const char *exponent_start = cursor++;
        int exponent_negative = 0;
        if (*cursor == '+' || *cursor == '-') exponent_negative = *cursor++ == '-';
        int exponent = 0;
        int exponent_digits = 0;
        while (*cursor >= '0' && *cursor <= '9') {
            exponent = exponent * 10 + (*cursor++ - '0');
            exponent_digits++;
        }
        if (exponent_digits == 0) {
            cursor = exponent_start;
        } else {
            double factor = 1.0;
            while (exponent-- > 0) factor *= 10.0;
            value = exponent_negative ? value / factor : value * factor;
        }
    }
    if (end != NULL) *end = (char *)(digits == 0 ? text : cursor);
    return negative ? -value : value;
}

ESP_SR_WEAK float strtof(const char *text, char **end) { return (float)strtod(text, end); }
ESP_SR_WEAK double atof(const char *text) { return strtod(text, NULL); }

// Filesystem paths are never selected after `srmodel_load()` installs the
// in-memory registry. These weak failure stubs satisfy dormant fallback paths.
ESP_SR_WEAK void *fopen(const char *path, const char *mode) { (void)path; (void)mode; return NULL; }
ESP_SR_WEAK void *fdopen(int fd, const char *mode) { (void)fd; (void)mode; return NULL; }
ESP_SR_WEAK int fclose(void *stream) { (void)stream; return 0; }
ESP_SR_WEAK int fseek(void *stream, long offset, int origin) { (void)stream; (void)offset; (void)origin; return -1; }
ESP_SR_WEAK long ftell(void *stream) { (void)stream; return -1; }
ESP_SR_WEAK size_t fread(void *ptr, size_t size, size_t count, void *stream)
{ (void)ptr; (void)size; (void)count; (void)stream; return 0; }
ESP_SR_WEAK char *fgets(char *text, int count, void *stream)
{ (void)text; (void)count; (void)stream; return NULL; }
ESP_SR_WEAK int feof(void *stream) { (void)stream; return 1; }

// The pinned WebRTC VAD uses pthread_once only to install its fixed function
// table. Wrapper ownership confines initialization and processing to task
// context, so this process-global one-time primitive needs no OS runtime.
ESP_SR_WEAK int pthread_once(volatile unsigned int *once, void (*initialize)(void))
{
    if (*once == 0) {
        initialize();
        *once = 1;
    }
    return 0;
}

// libhufzip was built against FreeRTOS mutex names. The direct wrappers are
// deliberately !Send/!Sync and the decompressor is called serially from one
// task, so an opaque lifetime token preserves its allocation contract without
// linking or scheduling FreeRTOS.
ESP_SR_WEAK void *xQueueCreateMutex(unsigned char queue_type)
{ (void)queue_type; return malloc(1); }
ESP_SR_WEAK int xQueueSemaphoreTake(void *mutex, unsigned int timeout)
{ (void)timeout; return mutex != NULL; }
ESP_SR_WEAK int xQueueGenericSend(void *mutex, const void *item, unsigned int timeout, int position)
{ (void)item; (void)timeout; (void)position; return mutex != NULL; }
ESP_SR_WEAK void vQueueDelete(void *mutex) { free(mutex); }

// The official AES3 assembly includes Xtensa core configuration headers that
// are not shipped by the rust-esp GCC wrapper. Keep the required ABI while
// delegating the calculation to ESP-DSP's vendored official ANSI function.
extern int dsps_dotprod_f32_ansi(const float *left, const float *right, float *result, int length);
ESP_SR_WEAK int dsps_dotprod_f32_aes3(
    const float *left,
    const float *right,
    float *result,
    int length)
{
    return dsps_dotprod_f32_ansi(left, right, result, length);
}

// Some newlib-built archive members take the address of the per-thread reent
// structure even though their formatted output is routed to the no-op shims.
ESP_SR_WEAK struct _reent *__getreent(void)
{
    static uint8_t reent_storage[1024] __attribute__((aligned(16)));
    return (struct _reent *)reent_storage;
}

ESP_SR_WEAK void bzero(void *dst, size_t size)
{
    uint8_t *out = (uint8_t *)dst;
    while (size--) {
        *out++ = 0;
    }
}
