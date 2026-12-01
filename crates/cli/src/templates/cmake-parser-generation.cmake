if(CMAKE_VERSION VERSION_GREATER_EQUAL 4.1)
  find_program(TREE_SITTER_CLI tree-sitter DOC "Tree-sitter CLI" OPTIONAL)
else()
  find_program(TREE_SITTER_CLI tree-sitter DOC "Tree-sitter CLI")
endif()

set(tree_sitter_grammar "${CMAKE_CURRENT_SOURCE_DIR}/grammar.js")
set(tree_sitter_source "${CMAKE_CURRENT_SOURCE_DIR}/src")
set(tree_sitter_parser "${tree_sitter_source}/parser.c")
set(tree_sitter_scanner "${tree_sitter_source}/scanner.c")
set(tree_sitter_include_dirs "${tree_sitter_source}")

set(tree_sitter_files parser.c tree_sitter/parser.h)
if(EXISTS "${tree_sitter_scanner}")
  file(STRINGS "${tree_sitter_scanner}" tree_sitter_scanner_headers
       REGEX "tree_sitter/(alloc|array)[.]h")
endif()
foreach(tree_sitter_header IN ITEMS alloc array)
  set(tree_sitter_header_file "tree_sitter/${tree_sitter_header}.h")
  if(EXISTS "${tree_sitter_source}/${tree_sitter_header_file}" OR
     tree_sitter_scanner_headers MATCHES "tree_sitter/${tree_sitter_header}[.]h" OR
     (tree_sitter_header STREQUAL "alloc" AND tree_sitter_scanner_headers MATCHES "tree_sitter/array[.]h"))
    list(APPEND tree_sitter_files "${tree_sitter_header_file}")
  endif()
endforeach()

if(TREE_SITTER_CLI AND EXISTS "${tree_sitter_grammar}")
  set(tree_sitter_inputs "${tree_sitter_grammar}")
  foreach(tree_sitter_input IN LISTS TREE_SITTER_GRAMMAR_DEPENDS)
    string(FIND "${tree_sitter_input}" "$<" tree_sitter_genex)
    if(IS_ABSOLUTE "${tree_sitter_input}" OR NOT tree_sitter_genex EQUAL -1)
      list(APPEND tree_sitter_inputs "${tree_sitter_input}")
    elseif(EXISTS "${CMAKE_CURRENT_SOURCE_DIR}/${tree_sitter_input}")
      list(APPEND tree_sitter_inputs "${CMAKE_CURRENT_SOURCE_DIR}/${tree_sitter_input}")
    else()
      list(APPEND tree_sitter_inputs "${CMAKE_CURRENT_BINARY_DIR}/${tree_sitter_input}")
    endif()
  endforeach()

  set(tree_sitter_build_dir "${CMAKE_CURRENT_BINARY_DIR}/tree-sitter-generated")
  set(tree_sitter_parser "${tree_sitter_build_dir}/parser.c")
  set(tree_sitter_include_dirs "${tree_sitter_build_dir}" "${tree_sitter_source}")
  set(tree_sitter_outputs)
  foreach(tree_sitter_file IN LISTS tree_sitter_files)
    list(APPEND tree_sitter_outputs "${tree_sitter_build_dir}/${tree_sitter_file}")
  endforeach()
  if(EXISTS "${tree_sitter_scanner}")
    set(tree_sitter_scanner_input "${tree_sitter_scanner}")
    set(tree_sitter_scanner "${tree_sitter_build_dir}/scanner.c")
    list(APPEND tree_sitter_outputs "${tree_sitter_scanner}")
  endif()

  set(tree_sitter_stamp "${tree_sitter_build_dir}/complete")

  set(tree_sitter_generate_script "${CMAKE_CURRENT_BINARY_DIR}/tree-sitter-generate.cmake")
  file(GENERATE OUTPUT "${tree_sitter_generate_script}" CONTENT [=[
    set(regenerate OFF)
    file(REMOVE "${stamp}")
    foreach(name IN LISTS files)
      if(NOT EXISTS "${source}/${name}")
        set(regenerate ON)
      endif()
      foreach(input IN LISTS inputs)
        if(input STREQUAL "")
          continue()
        endif()
        if(NOT IS_ABSOLUTE "${input}")
          if(EXISTS "${source_dir}/${input}")
            set(input "${source_dir}/${input}")
          else()
            set(input "${binary_dir}/${input}")
          endif()
        endif()
        if(NOT "${source}/${name}" IS_NEWER_THAN "${input}")
          set(regenerate ON)
        endif()
      endforeach()
    endforeach()
    file(MAKE_DIRECTORY "${build}/tree_sitter")
    if(regenerate)
      execute_process(COMMAND "${cli}" generate "${grammar}" -o "${build}" RESULT_VARIABLE result)
      if(NOT result STREQUAL "0")
        message(FATAL_ERROR "Tree-sitter parser generation failed (${result})")
      endif()
    else()
      foreach(name IN LISTS files)
        execute_process(COMMAND "${CMAKE_COMMAND}" -E copy "${source}/${name}" "${build}/${name}"
                        RESULT_VARIABLE result)
        if(NOT result STREQUAL "0")
          message(FATAL_ERROR "Could not copy generated Tree-sitter file ${name}")
        endif()
      endforeach()
    endif()
    if(scanner)
      execute_process(COMMAND "${CMAKE_COMMAND}" -E copy "${scanner}" "${build}/scanner.c"
                      RESULT_VARIABLE result)
      if(NOT result STREQUAL "0")
        message(FATAL_ERROR "Could not copy the Tree-sitter scanner")
      endif()
    endif()
    file(TOUCH "${stamp}")
  ]=])
  set(tree_sitter_pregenerated_paths)
  foreach(tree_sitter_file IN LISTS tree_sitter_files)
    list(APPEND tree_sitter_pregenerated_paths "${tree_sitter_source}/${tree_sitter_file}")
  endforeach()
  file(GLOB tree_sitter_pregenerated CONFIGURE_DEPENDS ${tree_sitter_pregenerated_paths})
  add_custom_command(OUTPUT "${tree_sitter_stamp}" ${tree_sitter_outputs}
                     COMMAND "${CMAKE_COMMAND}"
                             "-Dcli=${TREE_SITTER_CLI}" "-Dgrammar=${tree_sitter_grammar}"
                             "-Dsource=${tree_sitter_source}" "-Dbuild=${tree_sitter_build_dir}"
                             "-Dsource_dir=${CMAKE_CURRENT_SOURCE_DIR}" "-Dbinary_dir=${CMAKE_CURRENT_BINARY_DIR}"
                             "-Dscanner=${tree_sitter_scanner_input}" "-Dstamp=${tree_sitter_stamp}"
                             "-Dfiles=${tree_sitter_files}"
                             "-Dinputs=${tree_sitter_inputs}"
                             -P "${tree_sitter_generate_script}"
                     DEPENDS ${tree_sitter_inputs} ${tree_sitter_pregenerated} ${tree_sitter_scanner_input}
                     WORKING_DIRECTORY "${CMAKE_CURRENT_SOURCE_DIR}"
                     VERBATIM)
  set_property(SOURCE "${tree_sitter_parser}" APPEND PROPERTY OBJECT_DEPENDS "${tree_sitter_stamp}")
else()
  foreach(tree_sitter_file IN LISTS tree_sitter_files)
    if(NOT EXISTS "${tree_sitter_source}/${tree_sitter_file}")
      message(FATAL_ERROR "The Tree-sitter CLI and grammar.js are required to generate the parser")
    endif()
  endforeach()
endif()


function(tree_sitter_add_test_target target language_name)
  if(NOT TREE_SITTER_CLI)
    return()
  endif()
  get_target_property(parser_type "${target}" TYPE)
  set(test_parser "${target}")
  set(test_arguments "")
  if(parser_type STREQUAL "STATIC_LIBRARY")
    set(test_parser "${target}-test")
    string(REPLACE "-" "_" language_symbol "${language_name}")
    set(test_source "${CMAKE_CURRENT_BINARY_DIR}/${test_parser}.c")
    file(GENERATE OUTPUT "${test_source}" CONTENT
"typedef struct TSLanguage TSLanguage;
extern const TSLanguage *tree_sitter_${language_symbol}(void);

#if defined(_WIN32)
__declspec(dllexport)
#elif defined(__GNUC__)
__attribute__((visibility(\"default\")))
#endif
const TSLanguage *wb_cmake_parser_test_language(void) {
  return tree_sitter_${language_symbol}();
}
")
    add_library("${test_parser}" MODULE EXCLUDE_FROM_ALL "${test_source}")
    target_link_libraries("${test_parser}" PRIVATE "$<TARGET_FILE:${target}>"
                          "$<TARGET_GENEX_EVAL:${target},$<TARGET_PROPERTY:${target},INTERFACE_LINK_LIBRARIES>>")
    target_link_options("${test_parser}" PRIVATE
                        "$<TARGET_GENEX_EVAL:${target},$<TARGET_PROPERTY:${target},INTERFACE_LINK_OPTIONS>>")
    target_link_directories("${test_parser}" PRIVATE
                            "$<TARGET_GENEX_EVAL:${target},$<TARGET_PROPERTY:${target},INTERFACE_LINK_DIRECTORIES>>")
    add_dependencies("${test_parser}" "${target}")
    list(APPEND test_arguments --lib-symbol wb_cmake_parser_test_language)
  endif()
  add_custom_target(ts-test "${TREE_SITTER_CLI}" test
                    --lib-path "$<TARGET_FILE:${test_parser}>" --lang-name "${language_name}" ${test_arguments}
                    DEPENDS "${test_parser}"
                    WORKING_DIRECTORY "${CMAKE_CURRENT_SOURCE_DIR}"
                    VERBATIM)
endfunction()
