cmake_minimum_required(VERSION 3.22)
project(openprox_jni LANGUAGES C)
add_library(openprox_native SHARED IMPORTED)
set_target_properties(openprox_native PROPERTIES IMPORTED_NO_SONAME TRUE IMPORTED_LOCATION
    "${CMAKE_CURRENT_SOURCE_DIR}/../../../build/rust/${ANDROID_ABI}/libopenprox_native.so")
add_library(openprox_jni SHARED jni.c)
target_include_directories(openprox_jni PRIVATE "${CMAKE_CURRENT_SOURCE_DIR}/../../../../native")
target_link_libraries(openprox_jni PRIVATE openprox_native)
