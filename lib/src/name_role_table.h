#ifndef TREE_SITTER_NAME_ROLE_TABLE_H_
#define TREE_SITTER_NAME_ROLE_TABLE_H_

enum {
  NameRoleIdentifier = 0x8000,
  NameRoleRequireBinding = 0x8000,
  NameRoleRepeatField = 0x8000,
  NameRoleValueMask = 0x7fff,
  NameRoleBind = 7,
  NameRoleCaptureScope = 9,
  NameRolePublishScope = 10,
  NameRoleFileBind = 11,
  NameRoleUse = 12,
  NameRoleUseFile = 1,
  NameRoleUseRequired = 2,
  NameRoleUseGuarded = 4,
  NameRoleOpen = 8,
  NameRoleClose = 3,
  NameRoleReset = 4,
  NameRoleOtherwise = 5,
};

#endif
