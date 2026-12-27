#ifndef TREE_SITTER_FORMAT_H_
#define TREE_SITTER_FORMAT_H_

#ifdef __cplusplus
extern "C" {
#endif

#include <stdarg.h>
#include <stddef.h>

#ifdef __GNUC__
#define TS_FORMAT_ATTRIBUTE(index) __attribute__((format(printf, index, index + 1)))
#else
#define TS_FORMAT_ATTRIBUTE(index)
#endif

// These replace `snprintf` and `vsnprintf`, which would link the floating-point formatter of libc into the Wasm build.
// They support `%s`, `%c`, `%d`, `%u` and `%%`, and copy the format unchanged from any other directive on.
size_t wb_ts_format(char *buffer, size_t capacity, const char *format, ...) TS_FORMAT_ATTRIBUTE(3);
size_t wb_ts_format_args(char *buffer, size_t capacity, const char *format, va_list args);

#ifdef __cplusplus
}
#endif

#endif  // TREE_SITTER_FORMAT_H_
