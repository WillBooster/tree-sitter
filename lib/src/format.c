#include "./format.h"

#include <stdbool.h>
#include <string.h>

typedef struct {
  char *buffer;
  size_t capacity;
  size_t size;
} FormatWriter;

static bool ts_format__write_directive(FormatWriter *self, char directive, va_list *args);
static void ts_format__write_unsigned(FormatWriter *self, unsigned value);
static void ts_format__write(FormatWriter *self, const char *text, size_t size);

size_t wb_ts_format(char *buffer, size_t capacity, const char *format, ...) {
  va_list args;
  va_start(args, format);
  size_t size = wb_ts_format_args(buffer, capacity, format, args);
  va_end(args);
  return size;
}

size_t wb_ts_format_args(char *buffer, size_t capacity, const char *format, va_list args) {
  FormatWriter writer = {buffer, capacity, 0};
  // An array type, as `va_list` is on some platforms, decays in a parameter, so only a copy has a portable address.
  va_list remaining_args;
  va_copy(remaining_args, args);
  while (*format) {
    size_t literal_size = strcspn(format, "%");
    ts_format__write(&writer, format, literal_size);
    format += literal_size;
    if (!*format) break;
    if (!ts_format__write_directive(&writer, format[1], &remaining_args)) {
      ts_format__write(&writer, format, strlen(format));
      break;
    }
    format += 2;
  }
  va_end(remaining_args);
  if (capacity > 0) buffer[writer.size < capacity ? writer.size : capacity - 1] = '\0';
  return writer.size;
}

static bool ts_format__write_directive(FormatWriter *self, char directive, va_list *args) {
  switch (directive) {
    case 's': {
      const char *text = va_arg(*args, const char *);
      if (!text) text = "(null)";
      ts_format__write(self, text, strlen(text));
      return true;
    }
    case 'c': {
      char character = (char)va_arg(*args, int);
      ts_format__write(self, &character, 1);
      return true;
    }
    case 'd': {
      int value = va_arg(*args, int);
      if (value < 0) ts_format__write(self, "-", 1);
      ts_format__write_unsigned(self, value < 0 ? 0u - (unsigned)value : (unsigned)value);
      return true;
    }
    case 'u':
      ts_format__write_unsigned(self, va_arg(*args, unsigned));
      return true;
    case '%':
      ts_format__write(self, "%", 1);
      return true;
    default:
      return false;
  }
}

static void ts_format__write_unsigned(FormatWriter *self, unsigned value) {
  char digits[sizeof(value) * 3];
  size_t start = sizeof(digits);
  do {
    digits[--start] = (char)('0' + value % 10);
    value /= 10;
  } while (value > 0);
  ts_format__write(self, digits + start, sizeof(digits) - start);
}

static void ts_format__write(FormatWriter *self, const char *text, size_t size) {
  if (self->size < self->capacity) {
    size_t available = self->capacity - self->size;
    memcpy(self->buffer + self->size, text, size < available ? size : available);
  }
  self->size += size;
}
