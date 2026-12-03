#ifndef TREE_SITTER_NAME_ROLE_TABLE_H_
#define TREE_SITTER_NAME_ROLE_TABLE_H_

enum {
  NameRoleIdentifier = 0x8000,
  NameRoleRequireBinding = 0x8000,
  NameRoleValueMask = 0x7fff,
  NameRoleBind = 1,
  NameRoleOpen = 6,
  NameRoleClose = 3,
  NameRoleReset = 4,
  NameRoleOtherwise = 5,
};

#endif
