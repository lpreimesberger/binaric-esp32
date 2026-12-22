/* The two functions mldsa-native takes from <string.h>, for bare-metal compilers that come
 * without a C library. Rust's compiler_builtins defines them. */
#ifndef FREESTANDING_STRING_H
#define FREESTANDING_STRING_H
#include <stddef.h>
void *memcpy(void *restrict dst, const void *restrict src, size_t n);
void *memset(void *dst, int byte, size_t n);
#endif
