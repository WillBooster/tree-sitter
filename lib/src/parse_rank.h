#ifndef TREE_SITTER_PARSE_RANK_H_
#define TREE_SITTER_PARSE_RANK_H_
#include <stdbool.h>
#include <stdint.h>
// Negative grammar scores keep their signed representation. An enabled parser interns a pair
// for a role contradiction or for a grammar score whose bits would otherwise look like a pair ID.
typedef uint32_t TSRoleRank;
typedef struct {
  uint32_t cost;
  int32_t score;
  uint32_t observations;
} TSRoleTuple;
typedef struct NameRolesWorkspace TSNameRoleStore;
TSRoleTuple wb_ts_rank_load(const TSNameRoleStore *store, TSRoleRank rank);
TSRoleRank wb_ts_rank_save(TSNameRoleStore *store, TSRoleTuple tuple);
static inline bool ts_rank_is_indirect(TSRoleRank rank) {
  return (rank >> 30) == 2;
}
static inline int32_t ts_grammar_score(const TSNameRoleStore *store, TSRoleRank rank) {
  return store && ts_rank_is_indirect(rank) ? wb_ts_rank_load(store, rank).score : (int32_t)rank;
}
static inline TSRoleTuple ts_rank_tuple(const TSNameRoleStore *store, TSRoleRank rank) {
  return ts_rank_is_indirect(rank) ? wb_ts_rank_load(store, rank) : (TSRoleTuple){.score = (int32_t)rank};
}
bool wb_ts_rank_better_tuple(const TSNameRoleStore *, TSRoleRank, TSRoleRank);
TSRoleRank wb_ts_rank_add_tuple(TSNameRoleStore *, TSRoleRank, TSRoleRank);

static inline bool ts_rank_better(const TSNameRoleStore *store, TSRoleRank a, TSRoleRank b) {
  if (!store || (!ts_rank_is_indirect(a) && !ts_rank_is_indirect(b))) {
    return (int32_t)a > (int32_t)b;
  }
  return a != b && wb_ts_rank_better_tuple(store, a, b);
}

static inline TSRoleRank ts_rank_add(TSNameRoleStore *store, TSRoleRank a, TSRoleRank b) {
  return !store || !a || !b ? a + b : wb_ts_rank_add_tuple(store, a, b);
}

#endif
