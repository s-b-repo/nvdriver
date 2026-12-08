#!/bin/sh
# SPDX-License-Identifier: MIT
# Runs the DRM/NVKMS C-ABI bridge's own unit tests (`src/nvidia/kernel/drm_ffi.rs`).
#
# The kernel crate is built by `src/nvidia/Makefile` as a `no_std` staticlib, which never
# compiles its `#[cfg(test)]` module; this fixture builds the same crate with the `host`
# feature (std available) and `--test` so the bridge's tests run on the host, and then runs
# only the `drm_ffi` test module.
set -eu
TASK_ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
cd "$TASK_ROOT"
TASK_OUT="$TASK_ROOT/target/drm-bridge"
mkdir -p "$TASK_OUT"
if [ -z "${RUSTC:-}" ]; then
    if RUSTC=$(command -v rustc 2>/dev/null); then
        :
    elif [ -n "${CARGO_HOME:-}" ] && [ -x "$CARGO_HOME/bin/rustc" ]; then
        RUSTC="$CARGO_HOME/bin/rustc"
    else
        RUSTC="$HOME/.cargo/bin/rustc"
    fi
fi
"$RUSTC" --edition=2024 --crate-name nv_rs_abi --crate-type=rlib src/common/abi/src/lib.rs -o "$TASK_OUT/libnv_rs_abi.rlib"
"$RUSTC" --edition=2024 --crate-name nv_rs_core --crate-type=rlib src/nvidia/src/lib.rs --extern nv_rs_abi="$TASK_OUT/libnv_rs_abi.rlib" -o "$TASK_OUT/libnv_rs_core.rlib"
# Host shims for the C entry points the kernel build resolves from `kernel-open/nvidia/`
# (kvzalloc/kvfree and the RM API lock): the `--test` build compiles every module, so all
# of them are referenced and have to be resolved here.
cc -std=c11 -Wall -Wextra -Werror -pthread -c tests/drm-bridge/kv_shim.c -o "$TASK_OUT/c-adapter.o"
"$RUSTC" --edition=2024 --crate-name nv_rs_kernel --test --cfg 'feature="host"' \
    src/nvidia/kernel/lib.rs \
    --extern nv_rs_abi="$TASK_OUT/libnv_rs_abi.rlib" \
    --extern nv_rs_core="$TASK_OUT/libnv_rs_core.rlib" \
    -L dependency="$TASK_OUT" \
    -C link-arg="$TASK_OUT/c-adapter.o" \
    -C link-arg=-lpthread \
    -o "$TASK_OUT/drm-kernel-tests"
"$TASK_OUT/drm-kernel-tests" drm_ffi --test-threads=1
