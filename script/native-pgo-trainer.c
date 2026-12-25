#include <dlfcn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <tree_sitter/api.h>

// Finding a child by its index is linear, so walking every child of a long list would dominate the profile.
#define MAX_WALKED_CHILDREN 64

static bool parse_file(TSParser *parser, const char *path);
static void walk_cursor(TSNode root);
static void walk_children(TSNode node);

int main(int argc, char **argv) {
  if (argc < 4) return 1;
  void *handle = dlopen(argv[1], RTLD_NOW | RTLD_LOCAL);
  if (!handle) {
    fprintf(stderr, "%s\n", dlerror());
    return 1;
  }
  const TSLanguage *(*language)(void) = dlsym(handle, argv[2]);
  TSParser *parser = wb_ts_parser_new();
  if (!language || !wb_ts_parser_set_language(parser, language())) return 1;

  for (int i = 3; i < argc; i++) {
    if (!parse_file(parser, argv[i])) return 1;
  }
  wb_ts_parser_delete(parser);
  dlclose(handle);
  return 0;
}

static bool parse_file(TSParser *parser, const char *path) {
  FILE *input = fopen(path, "rb");
  if (!input || fseek(input, 0, SEEK_END)) return false;
  long length = ftell(input);
  if (length < 0 || (unsigned long)length > UINT32_MAX) return false;
  rewind(input);
  char *source = malloc((size_t)length + 1);
  if (!source || fread(source, 1, (size_t)length, input) != (size_t)length) return false;
  fclose(input);
  const char *extension = strrchr(path, '.');
  TSInputEncoding encoding = extension && !strcmp(extension, ".utf16le") ? TSInputEncodingUTF16LE : TSInputEncodingUTF8;
  TSTree *tree = wb_ts_parser_parse_string_encoding(parser, source, (uint32_t)length, encoding);
  if (!tree) return false;
  walk_cursor(wb_ts_tree_root_node(tree));
  walk_children(wb_ts_tree_root_node(tree));
  wb_ts_tree_delete(tree);
  free(source);
  return true;
}

static void walk_cursor(TSNode root) {
  TSTreeCursor cursor = wb_ts_tree_cursor_new(root);
  for (;;) {
    do {
      wb_ts_tree_cursor_current_node(&cursor);
      wb_ts_tree_cursor_current_field_id(&cursor);
    } while (wb_ts_tree_cursor_goto_first_child(&cursor));
    while (!wb_ts_tree_cursor_goto_next_sibling(&cursor)) {
      if (!wb_ts_tree_cursor_goto_parent(&cursor)) {
        wb_ts_tree_cursor_delete(&cursor);
        return;
      }
    }
  }
}

static void walk_children(TSNode node) {
  uint32_t count = wb_ts_node_child_count(node);
  for (uint32_t i = 0; i < count && i < MAX_WALKED_CHILDREN; i++) walk_children(wb_ts_node_child(node, i));
}
