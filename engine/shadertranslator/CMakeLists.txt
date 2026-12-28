# libshadertranslator.dll: ANGLE's GLSL ES shader translator behind the small
# C interface gfxstream loads (src/libShaderTranslator in Google's ANGLE fork
# for the emulator), as BUILD.gn's shared_library("shadertranslator") builds
# it, with ESSL and desktop GLSL output only. The file lists come from ANGLE's
# .gni files (gni_sources.py, see build.ps1).
#
#   -DANGLE=<ANGLE source> -DSOURCES=<sources.cmake from gni_sources.py>
cmake_minimum_required(VERSION 3.20)
project(shadertranslator C CXX)

set(CMAKE_CXX_STANDARD 20)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
# The C runtime built in: no DLL needed but Windows' own.
set(CMAKE_MSVC_RUNTIME_LIBRARY "MultiThreaded")

include(${SOURCES})

add_library(shadertranslator SHARED
    ${ANGLE_COMMON_SOURCES}
    ${ANGLE_PREPROCESSOR_SOURCES}
    ${ANGLE_TRANSLATOR_SOURCES}
    "${ANGLE}/src/libShaderTranslator/libShaderTranslator.cpp")
# The name gfxstream opens.
set_target_properties(shadertranslator PROPERTIES PREFIX "" OUTPUT_NAME libshadertranslator)

target_include_directories(shadertranslator PRIVATE
    "${ANGLE}/include"
    "${ANGLE}/src"
    "${ANGLE}/src/common/third_party/base")
target_compile_definitions(shadertranslator PRIVATE
    $<IF:$<BOOL:${WIN32}>,ANGLE_IS_WIN,ANGLE_IS_LINUX>
    ANGLE_ENABLE_ESSL
    ANGLE_ENABLE_GLSL
    AEMU_TRANSLATOR
    # What Chromium's build (GN's //build) gives every Windows target.
    $<$<BOOL:${WIN32}>:NOMINMAX>
    $<$<BOOL:${WIN32}>:WIN32_LEAN_AND_MEAN>
    $<$<BOOL:${WIN32}>:UNICODE>
    $<$<BOOL:${WIN32}>:_UNICODE>
    $<$<BOOL:${WIN32}>:_CRT_SECURE_NO_WARNINGS>)
# Only the C interface is exported (ANGLE_EXPORT there).
set_source_files_properties("${ANGLE}/src/libShaderTranslator/libShaderTranslator.cpp"
    PROPERTIES COMPILE_DEFINITIONS LIBANGLE_IMPLEMENTATION)
# ANGLE's headers count on <cstdint> and <cstring> coming along, as with Chromium's own C++
# library; GNU's (Linux) brings them only when asked.
if (NOT WIN32)
    target_compile_options(shadertranslator PRIVATE
        $<$<COMPILE_LANGUAGE:CXX>:-includecstdint>
        $<$<COMPILE_LANGUAGE:CXX>:-includecstring>)
endif()
if (CMAKE_CXX_COMPILER_ID MATCHES "Clang")
    # ANGLE's own warnings settings come from Chromium's build; here they are noise.
    target_compile_options(shadertranslator PRIVATE -Wno-unused-parameter -Wno-unreachable-code-break)
endif()
