#include "tree_sitter/api.h"
#include "./atomic.h"
#include "./language.h"
#include "./length.h"
#include "./lexer.h"
#include "./subtree.h"
#include "./tree.h"

TSTree *wb_ts_tree_new(
  Subtree root,
  const TSLanguage *language,
  const TSRange *included_ranges,
  unsigned included_range_count,
  TreeArenaSlab *arena
) {
  TSTree *result = ts_malloc(sizeof(TSTree));
  result->root = root;
  result->arena = arena;
  result->language = wb_ts_language_copy(language);
#ifdef __wasm__
  result->language_context_id = wb_ts_language_current_context_id();
  result->unparseable_language = NULL;
#endif
  if (
    included_range_count == 1 &&
    (included_ranges == &wb_ts_default_range ||
     memcmp(included_ranges, &wb_ts_default_range, sizeof(TSRange)) == 0)
  ) {
    result->included_ranges = NULL;
  } else {
    result->included_ranges = ts_calloc(included_range_count, sizeof(TSRange));
    memcpy(result->included_ranges, included_ranges, included_range_count * sizeof(TSRange));
  }
  result->included_range_count = included_range_count;
  return result;
}

TSTree *wb_ts_tree_copy(const TSTree *self) {
  if (self->arena) {
    atomic_refcount_inc(&self->arena->ref_count);
  }
  TSTree *result = wb_ts_tree_new(
    self->root,
    self->language,
    self->included_ranges ? self->included_ranges : &wb_ts_default_range,
    self->included_range_count,
    self->arena
  );
#ifdef __wasm__
  result->language_context_id = self->language_context_id;
#endif
  return result;
}

void wb_ts_tree_delete(TSTree *self) {
  if (!self) return;

  if (self->arena && atomic_refcount_dec_is_last(&self->arena->ref_count)) {
    wb_ts_tree_arena_slab_free_all(self->arena);
  }
#ifdef __wasm__
  wb_ts_language_delete(__atomic_load_n(&self->unparseable_language, __ATOMIC_ACQUIRE));
#endif
  wb_ts_language_delete(self->language);
  ts_free(self->included_ranges);
  ts_free(self);
}

TSNode wb_ts_tree_root_node(const TSTree *self) {
  return wb_ts_node_new(self, &self->root, ts_subtree_padding(self->root), 0);
}

TSNode wb_ts_tree_root_node_with_offset(
  const TSTree *self,
  uint32_t offset_bytes,
  TSPoint offset_extent
) {
  Length offset = {.bytes = offset_bytes, .extent = offset_extent};
  return wb_ts_node_new(self, &self->root, length_add(offset, ts_subtree_padding(self->root)), 0);
}

const TSLanguage *wb_ts_tree_language(const TSTree *self) {
#ifdef __wasm__
  if (self->language_context_id != wb_ts_language_current_context_id()) {
    TSTree *tree = (TSTree *)self;
    const TSLanguage *result = __atomic_load_n(
      &tree->unparseable_language,
      __ATOMIC_ACQUIRE
    );
    if (!result) {
      const TSLanguage *candidate = wb_ts_language_copy_without_callbacks(self->language);
      if (__atomic_compare_exchange_n(
        &tree->unparseable_language,
        &result,
        candidate,
        false,
        __ATOMIC_RELEASE,
        __ATOMIC_ACQUIRE
      )) {
        result = candidate;
      } else {
        wb_ts_language_delete(candidate);
      }
    }
    return result;
  }
#endif
  return self->language;
}

TSRange *wb_ts_tree_included_ranges(const TSTree *self, uint32_t *length) {
  *length = self->included_range_count;
  TSRange *ranges = ts_calloc(self->included_range_count, sizeof(TSRange));
  if (self->included_ranges) {
    memcpy(ranges, self->included_ranges, self->included_range_count * sizeof(TSRange));
  } else {
    ranges[0] = wb_ts_default_range;
  }
  return ranges;
}

#ifdef _WIN32

#include <io.h>
#include <windows.h>

int wb_ts_dup(HANDLE handle) {
  HANDLE dup_handle;
  if (!DuplicateHandle(
    GetCurrentProcess(), handle,
    GetCurrentProcess(), &dup_handle,
    0, FALSE, DUPLICATE_SAME_ACCESS
  )) return -1;

  return _open_osfhandle((intptr_t)dup_handle, 0);
}

void wb_ts_tree_print_dot_graph(const TSTree *self, int fd) {
  FILE *file = _fdopen(wb_ts_dup((HANDLE)_get_osfhandle(fd)), "a");
  wb_ts_subtree_print_dot_graph(self->root, self->language, file);
  fclose(file);
}

#elif !defined(__wasm__)

#include <unistd.h>

int wb_ts_dup(int file_descriptor) {
  return dup(file_descriptor);
}

void wb_ts_tree_print_dot_graph(const TSTree *self, int file_descriptor) {
  FILE *file = fdopen(wb_ts_dup(file_descriptor), "a");
  wb_ts_subtree_print_dot_graph(self->root, self->language, file);
  fclose(file);
}

#else

void wb_ts_tree_print_dot_graph(const TSTree *self, int file_descriptor) {
  (void)self;
  (void)file_descriptor;
}

#endif
