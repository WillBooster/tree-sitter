option(TREE_SITTER_GENERATE "Require the Tree-sitter CLI and regenerate the parser" OFF)
set(TREE_SITTER_GRAMMAR_DEPENDS "" CACHE STRING "Additional grammar source files")

if(CMAKE_VERSION VERSION_GREATER_EQUAL 4.1)
  find_program(TREE_SITTER_CLI tree-sitter DOC "Tree-sitter CLI" OPTIONAL)
else()
  find_program(TREE_SITTER_CLI tree-sitter DOC "Tree-sitter CLI")
endif()

set(tree_sitter_grammar "${CMAKE_CURRENT_SOURCE_DIR}/grammar.js")
set(tree_sitter_parser "${CMAKE_CURRENT_SOURCE_DIR}/src/parser.c")
set(tree_sitter_parser_header "${CMAKE_CURRENT_SOURCE_DIR}/src/tree_sitter/parser.h")

if(TREE_SITTER_CLI AND EXISTS "${tree_sitter_grammar}")
  set(tree_sitter_generated "${CMAKE_CURRENT_BINARY_DIR}/tree-sitter-generated.stamp")
  set(tree_sitter_scanner_headers "${CMAKE_CURRENT_SOURCE_DIR}/src/tree_sitter/alloc.h"
                                  "${CMAKE_CURRENT_SOURCE_DIR}/src/tree_sitter/array.h")
  add_custom_command(OUTPUT "${tree_sitter_generated}" "${tree_sitter_parser}" "${tree_sitter_parser_header}"
                            ${tree_sitter_scanner_headers}
                            "${CMAKE_CURRENT_SOURCE_DIR}/src/grammar.json"
                            "${CMAKE_CURRENT_SOURCE_DIR}/src/node-types.json"
                     COMMAND "${CMAKE_COMMAND}" -E remove -f "${tree_sitter_generated}"
                     COMMAND "${TREE_SITTER_CLI}" generate "${tree_sitter_grammar}"
                     COMMAND "${CMAKE_COMMAND}" -E touch "${tree_sitter_generated}"
                     DEPENDS "${tree_sitter_grammar}" ${TREE_SITTER_GRAMMAR_DEPENDS}
                     WORKING_DIRECTORY "${CMAKE_CURRENT_SOURCE_DIR}"
                     VERBATIM)
  set_property(SOURCE "${tree_sitter_parser}" APPEND PROPERTY OBJECT_DEPENDS
               "${tree_sitter_generated};${tree_sitter_parser_header};${tree_sitter_scanner_headers}")
elseif(TREE_SITTER_GENERATE OR NOT EXISTS "${tree_sitter_parser}" OR NOT EXISTS "${tree_sitter_parser_header}")
  message(FATAL_ERROR "The Tree-sitter CLI and grammar.js are required to generate the parser")
endif()
