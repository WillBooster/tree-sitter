#include <dlfcn.h>
#include <stdio.h>
#include <stdlib.h>
#include <tree_sitter/api.h>

static bool parse_file(TSParser *parser, const char *path);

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
  TSTree *tree = wb_ts_parser_parse_string(parser, source, (uint32_t)length);
  if (!tree) return false;
  wb_ts_tree_delete(tree);
  free(source);
  return true;
}
