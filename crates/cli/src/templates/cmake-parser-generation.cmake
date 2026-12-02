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
if(TREE_SITTER_CLI AND EXISTS "${tree_sitter_grammar}")
  if(EXISTS "${tree_sitter_scanner}")
    list(APPEND tree_sitter_files tree_sitter/alloc.h tree_sitter/array.h)
  endif()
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
    set(tree_sitter_scanner "${tree_sitter_build_dir}/scanner.c")
  endif()

  string(REPLACE "[" "[[]" tree_sitter_source_glob "${tree_sitter_source}")
  string(REPLACE "?" "[?]" tree_sitter_source_glob "${tree_sitter_source_glob}")
  string(REPLACE "*" "[*]" tree_sitter_source_glob "${tree_sitter_source_glob}")
  file(GLOB_RECURSE tree_sitter_source_files LIST_DIRECTORIES false
       RELATIVE "${tree_sitter_source}" CONFIGURE_DEPENDS "${tree_sitter_source_glob}/*")
  set(tree_sitter_source_paths)
  set(tree_sitter_extra_files)
  foreach(tree_sitter_file IN LISTS tree_sitter_source_files)
    list(APPEND tree_sitter_source_paths "${tree_sitter_source}/${tree_sitter_file}")
    if(NOT tree_sitter_file IN_LIST tree_sitter_files
       AND NOT tree_sitter_file MATCHES "^(grammar|node-types)[.]json$")
      list(APPEND tree_sitter_extra_files "${tree_sitter_file}")
      list(APPEND tree_sitter_outputs "${tree_sitter_build_dir}/${tree_sitter_file}")
    endif()
  endforeach()

  set(tree_sitter_stamp "${tree_sitter_build_dir}/complete")

  set(tree_sitter_generate_script "${CMAKE_CURRENT_BINARY_DIR}/tree-sitter-generate.cmake")
  file(GENERATE OUTPUT "${tree_sitter_generate_script}" CONTENT [=[
    set(regenerate OFF)
    file(REMOVE "${stamp}")
    foreach(name IN LISTS files)
      if(NOT EXISTS "${source}/${name}")
        set(regenerate ON)
      endif()
    endforeach()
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
      if(NOT "${source}/parser.c" IS_NEWER_THAN "${input}")
        set(regenerate ON)
      endif()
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
    foreach(name IN LISTS extra_files)
      get_filename_component(directory "${build}/${name}" DIRECTORY)
      file(MAKE_DIRECTORY "${directory}")
      execute_process(COMMAND "${CMAKE_COMMAND}" -E copy "${source}/${name}" "${build}/${name}"
                      RESULT_VARIABLE result)
      if(NOT result STREQUAL "0")
        message(FATAL_ERROR "Could not copy Tree-sitter scanner input ${name}")
      endif()
    endforeach()
    file(TOUCH "${stamp}")
  ]=])
  add_custom_command(OUTPUT "${tree_sitter_stamp}" ${tree_sitter_outputs}
                     COMMAND "${CMAKE_COMMAND}"
                             "-Dcli=${TREE_SITTER_CLI}" "-Dgrammar=${tree_sitter_grammar}"
                             "-Dsource=${tree_sitter_source}" "-Dbuild=${tree_sitter_build_dir}"
                             "-Dsource_dir=${CMAKE_CURRENT_SOURCE_DIR}" "-Dbinary_dir=${CMAKE_CURRENT_BINARY_DIR}"
                             "-Dextra_files=${tree_sitter_extra_files}" "-Dstamp=${tree_sitter_stamp}"
                             "-Dfiles=${tree_sitter_files}"
                             "-Dinputs=${tree_sitter_inputs}"
                             -P "${tree_sitter_generate_script}"
                     DEPENDS ${tree_sitter_inputs} ${tree_sitter_source_paths}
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

  execute_process(COMMAND "${TREE_SITTER_CLI}" test --help
                  OUTPUT_VARIABLE test_help ERROR_QUIET)
  if(TREE_SITTER_REUSE_ALLOCATOR OR CMAKE_CROSSCOMPILING
     OR (APPLE AND CMAKE_OSX_ARCHITECTURES
         AND NOT CMAKE_HOST_SYSTEM_PROCESSOR IN_LIST CMAKE_OSX_ARCHITECTURES)
     OR NOT test_help MATCHES "--lib-symbol")
    add_custom_target(ts-test "${TREE_SITTER_CLI}" test
                      WORKING_DIRECTORY "${CMAKE_CURRENT_SOURCE_DIR}" VERBATIM)
    return()
  endif()

  set(test_script "${CMAKE_CURRENT_BINARY_DIR}/tree-sitter-test.cmake")
  file(GENERATE OUTPUT "${test_script}" CONTENT [=[
    if(NOT symbol)
      file(STRINGS "${parser}" declaration LIMIT_COUNT 1
           REGEX "^TS_PUBLIC[ \t]+const[ \t]+TSLanguage[ \t]+\\*tree_sitter_[A-Za-z0-9_]+\\(void\\)")
      string(REGEX MATCH "tree_sitter_[A-Za-z0-9_]+" symbol "${declaration}")
      if(NOT symbol)
        message(FATAL_ERROR "Could not identify the parser export in ${parser}")
      endif()
    endif()
    if(DEFINED wrapper)
      file(WRITE "${wrapper}"
"typedef struct TSLanguage TSLanguage;
extern const TSLanguage *${symbol}(void);

#if defined(_WIN32)
__declspec(dllexport)
#elif defined(__GNUC__)
__attribute__((visibility(\"default\")))
#endif
const TSLanguage *wb_cmake_parser_test_language(void) {
  return ${symbol}();
}
")
    else()
      execute_process(COMMAND "${cli}" test --lib-path "${library}" --lang-name "${language}" --lib-symbol "${symbol}"
                      RESULT_VARIABLE result)
      if(NOT result STREQUAL "0")
        message(FATAL_ERROR "Tree-sitter corpus tests failed (${result})")
      endif()
    endif()
  ]=])

  get_target_property(parser_type "${target}" TYPE)
  set(test_parser "${target}")
  set(test_symbol "")
  if(parser_type STREQUAL "STATIC_LIBRARY")
    set(test_parser "${target}-test")
    set(test_source "${CMAKE_CURRENT_BINARY_DIR}/${test_parser}.c")
    add_custom_command(OUTPUT "${test_source}"
                       COMMAND "${CMAKE_COMMAND}" "-Dparser=${tree_sitter_parser}" "-Dwrapper=${test_source}"
                               -P "${test_script}"
                       DEPENDS "${tree_sitter_parser}" "${test_script}"
                       VERBATIM)
    if(NOT DEFINED TREE_SITTER_STATIC_TEST_LIBRARY_TYPE)
      set(TREE_SITTER_STATIC_TEST_LIBRARY_TYPE SHARED)
    endif()
    if(NOT TREE_SITTER_STATIC_TEST_LIBRARY_TYPE MATCHES "^(SHARED|MODULE)$")
      message(FATAL_ERROR "TREE_SITTER_STATIC_TEST_LIBRARY_TYPE must be SHARED or MODULE")
    endif()
    add_library("${test_parser}" "${TREE_SITTER_STATIC_TEST_LIBRARY_TYPE}" EXCLUDE_FROM_ALL "${test_source}")
    target_link_libraries("${test_parser}" PRIVATE "${target}")
    set(test_symbol wb_cmake_parser_test_language)
  endif()
  add_custom_target(ts-test
                    "${CMAKE_COMMAND}" "-Dcli=${TREE_SITTER_CLI}" "-Dparser=${tree_sitter_parser}"
                    "-Dlibrary=$<TARGET_FILE:${test_parser}>" "-Dlanguage=${language_name}" "-Dsymbol=${test_symbol}"
                    -P "${test_script}"
                    DEPENDS "${test_parser}"
                    WORKING_DIRECTORY "${CMAKE_CURRENT_SOURCE_DIR}"
                    VERBATIM)
endfunction()
