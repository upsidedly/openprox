#ifndef OPENPROX_H
#define OPENPROX_H
#include <stddef.h>
#include <stdint.h>
#ifdef __cplusplus
extern "C" {
#endif

/* Private binding ABI. value is a positive handle, zero on success, or -1
 * with UTF-8 error text. data is binary, valid until the single opx_free. */
typedef struct { int64_t value; const uint8_t *data; size_t len; } opx_reply;
opx_reply opx_call(uint32_t handle, const char *op, const uint8_t *input, size_t len, const char *option);
void opx_free(opx_reply reply);
void opx_close(uint32_t handle);

#ifdef __cplusplus
}
#endif
#endif
