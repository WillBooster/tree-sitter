option(TREE_SITTER_GENERATE "Regenerate the parser when configuring the project" OFF)
find_program(TREE_SITTER_CLI tree-sitter DOC "Tree-sitter CLI")

set(tree_sitter_grammar "${CMAKE_CURRENT_SOURCE_DIR}/grammar.js")
set(tree_sitter_parser "${CMAKE_CURRENT_SOURCE_DIR}/src/parser.c")
set(tree_sitter_parser_header "${CMAKE_CURRENT_SOURCE_DIR}/src/tree_sitter/parser.h")
if(EXISTS "${tree_sitter_grammar}")
  set_property(DIRECTORY APPEND PROPERTY CMAKE_CONFIGURE_DEPENDS "${tree_sitter_grammar}")
endif()

if(TREE_SITTER_GENERATE OR
   NOT EXISTS "${tree_sitter_parser}" OR
   NOT EXISTS "${tree_sitter_parser_header}" OR
   (EXISTS "${tree_sitter_grammar}" AND NOT "${tree_sitter_parser}" IS_NEWER_THAN "${tree_sitter_grammar}"))
  if(NOT TREE_SITTER_CLI)
    message(FATAL_ERROR "The Tree-sitter CLI is required to generate the parser")
  endif()
  execute_process(COMMAND "${TREE_SITTER_CLI}" generate "${tree_sitter_grammar}"
                  WORKING_DIRECTORY "${CMAKE_CURRENT_SOURCE_DIR}"
                  RESULT_VARIABLE tree_sitter_generate_result)
  if(NOT tree_sitter_generate_result STREQUAL "0")
    message(FATAL_ERROR "Tree-sitter parser generation failed (${tree_sitter_generate_result})")
  endif()
endif()

if(TREE_SITTER_CLI AND EXISTS "${tree_sitter_grammar}")
  add_custom_command(OUTPUT "${tree_sitter_parser}" "${tree_sitter_parser_header}"
                     COMMAND "${TREE_SITTER_CLI}" generate "${tree_sitter_grammar}"
                     DEPENDS "${tree_sitter_grammar}"
                     WORKING_DIRECTORY "${CMAKE_CURRENT_SOURCE_DIR}"
                     VERBATIM)
  set_property(SOURCE "${tree_sitter_parser}" APPEND PROPERTY OBJECT_DEPENDS "${tree_sitter_parser_header}")
endif()
