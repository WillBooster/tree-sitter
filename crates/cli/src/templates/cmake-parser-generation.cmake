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
  set(tree_sitter_stage "${CMAKE_CURRENT_BINARY_DIR}/tree-sitter-generated")
  set(tree_sitter_headers "${tree_sitter_parser_header}")
  set(tree_sitter_header_dir "${CMAKE_CURRENT_SOURCE_DIR}/src/tree_sitter")
  set(tree_sitter_scanner "${CMAKE_CURRENT_SOURCE_DIR}/src/scanner.c")
  if(EXISTS "${tree_sitter_scanner}")
    file(STRINGS "${tree_sitter_scanner}" tree_sitter_scanner_headers
         REGEX "tree_sitter/(alloc|array)[.]h")
  endif()
  foreach(tree_sitter_header IN ITEMS alloc array)
    set(tree_sitter_header_file "${tree_sitter_header_dir}/${tree_sitter_header}.h")
    if(EXISTS "${tree_sitter_header_file}" OR
       tree_sitter_scanner_headers MATCHES "tree_sitter/${tree_sitter_header}[.]h" OR
       (tree_sitter_header STREQUAL "alloc" AND tree_sitter_scanner_headers MATCHES "tree_sitter/array[.]h"))
      list(APPEND tree_sitter_headers "${tree_sitter_header_file}")
    endif()
  endforeach()
  if(TREE_SITTER_GENERATE)
    set(tree_sitter_force "${CMAKE_CURRENT_BINARY_DIR}/tree-sitter-force-generation")
    file(WRITE "${tree_sitter_force}" "")
  endif()

  set(tree_sitter_generate_script "${CMAKE_CURRENT_BINARY_DIR}/tree-sitter-generate.cmake")
  file(GENERATE OUTPUT "${tree_sitter_generate_script}" CONTENT [=[
    set(regenerate "${force}")
    foreach(output IN LISTS outputs)
      if(NOT EXISTS "${output}")
        set(regenerate ON)
      endif()
      foreach(input IN LISTS inputs)
        if(NOT "${output}" IS_NEWER_THAN "${input}")
          set(regenerate ON)
        endif()
      endforeach()
    endforeach()
    if(NOT regenerate)
      return()
    endif()
    file(MAKE_DIRECTORY "${stage}")
    execute_process(COMMAND "${cli}" generate "${grammar}" -o "${stage}" RESULT_VARIABLE result)
    if(NOT result STREQUAL "0")
      message(FATAL_ERROR "Tree-sitter parser generation failed (${result})")
    endif()
    file(COPY "${stage}/tree_sitter" "${stage}/grammar.json" "${stage}/node-types.json" DESTINATION "${source}")
    file(COPY "${stage}/parser.c" DESTINATION "${source}")
  ]=])
  add_custom_command(OUTPUT "${tree_sitter_parser}" ${tree_sitter_headers}
                     COMMAND "${CMAKE_COMMAND}"
                             "-Dcli=${TREE_SITTER_CLI}" "-Dgrammar=${tree_sitter_grammar}"
                             "-Dsource=${CMAKE_CURRENT_SOURCE_DIR}/src" "-Dstage=${tree_sitter_stage}"
                             "-Dforce=${TREE_SITTER_GENERATE}"
                             "-Dinputs=${tree_sitter_grammar};${TREE_SITTER_GRAMMAR_DEPENDS}"
                             "-Doutputs=${tree_sitter_parser};${tree_sitter_headers}"
                             -P "${tree_sitter_generate_script}"
                     DEPENDS "${tree_sitter_grammar}" ${TREE_SITTER_GRAMMAR_DEPENDS} ${tree_sitter_force}
                     WORKING_DIRECTORY "${CMAKE_CURRENT_SOURCE_DIR}"
                     VERBATIM)
  set_property(SOURCE "${tree_sitter_parser}" APPEND PROPERTY OBJECT_DEPENDS "${tree_sitter_headers}")
elseif(TREE_SITTER_GENERATE OR NOT EXISTS "${tree_sitter_parser}" OR NOT EXISTS "${tree_sitter_parser_header}")
  message(FATAL_ERROR "The Tree-sitter CLI and grammar.js are required to generate the parser")
endif()
