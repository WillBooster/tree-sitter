#ifndef TREE_SITTER_UNICODE_H_
#define TREE_SITTER_UNICODE_H_

#ifdef __cplusplus
extern "C" {
#endif

#include <limits.h>
#include <stdint.h>

#define U_EXPORT
#define U_EXPORT2
#include "unicode/utf8.h"
#include "unicode/utf16.h"

static const int32_t TS_DECODE_ERROR = U_SENTINEL;

static inline uint32_t ts_decode_utf8(
  const uint8_t *string,
  uint32_t length,
  int32_t *code_point
) {
  uint32_t i = 0;
  U8_NEXT(string, i, length, *code_point);
  return i;
}

// Reads single bytes, because an input chunk can start at an odd address.
static inline uint32_t ts_decode_utf16(
  const uint8_t *string,
  uint32_t length,
  unsigned low_byte_index,
  int32_t *code_point
) {
  if (length < 2) {
    *code_point = TS_DECODE_ERROR;
    return length;
  }
  unsigned high_byte_index = low_byte_index ^ 1u;
  *code_point = string[low_byte_index] | string[high_byte_index] << 8;
  if (U16_IS_LEAD(*code_point) && length >= 4) {
    int32_t trail = string[2 + low_byte_index] | string[2 + high_byte_index] << 8;
    if (U16_IS_TRAIL(trail)) {
      *code_point = U16_GET_SUPPLEMENTARY(*code_point, trail);
      return 4;
    }
  }
  return 2;
}

static inline uint32_t ts_decode_utf16_le(const uint8_t *string, uint32_t length, int32_t *code_point) {
  return ts_decode_utf16(string, length, 0, code_point);
}

static inline uint32_t ts_decode_utf16_be(const uint8_t *string, uint32_t length, int32_t *code_point) {
  return ts_decode_utf16(string, length, 1, code_point);
}

#ifdef __cplusplus
}
#endif

#endif  // TREE_SITTER_UNICODE_H_
