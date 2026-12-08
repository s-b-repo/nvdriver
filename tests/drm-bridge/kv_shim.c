// SPDX-License-Identifier: MIT
/*
 * Host-side shims the DRM/NVKMS bridge's test build (tools/test_drm_bridge.sh) needs.
 *
 * The kernel build gets these from the C module side: `nv_rs_rmapi_kvzalloc` /
 * `nv_rs_rmapi_kvfree` from `kernel-open/nvidia/rmapi_node.c` and the RM API lock from the
 * control device there. A `--test` build compiles every module, so all of them are
 * referenced and have to be resolved here.
 */
#include <pthread.h>
#include <stdlib.h>

static pthread_mutex_t nv_rs_rm_api_mtx = PTHREAD_MUTEX_INITIALIZER;

void nv_rs_rm_api_lock(void) { pthread_mutex_lock(&nv_rs_rm_api_mtx); }
void nv_rs_rm_api_unlock(void) { pthread_mutex_unlock(&nv_rs_rm_api_mtx); }

void *nv_rs_rmapi_kvzalloc(size_t size) { return calloc(1, size); }
void nv_rs_rmapi_kvfree(void *ptr) { free(ptr); }
