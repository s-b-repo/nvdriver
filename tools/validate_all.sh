#!/bin/bash
# The handoff's full validation list. Prints one PASS/FAIL/SKIP line per step; logs go
# to target/validate-logs/. Exit status is nonzero if any step failed.
# Pass --offline (or NV_RS_SKIP_LIVE=1) to skip the host-kernel `run_live_control.py` step.
cd "$(dirname "$0")/.." || exit 2
export PATH="$HOME/.cargo/bin:$PATH"
SKIP_LIVE=${NV_RS_SKIP_LIVE:-0}
for arg in "$@"; do
    case "$arg" in
        --offline) SKIP_LIVE=1 ;;
        -h|--help)
            echo "usage: $0 [--offline]"
            exit 0
            ;;
        *)
            echo "unknown option: $arg" >&2
            exit 2
            ;;
    esac
done
LOGS=target/validate-logs; mkdir -p "$LOGS"; rc=0

# Resolve one kernel build tree and use it for *every* kernel-facing step.
#
# utils.mk auto-enables the kernel mitigation flags (retpoline / rethunk / IBT / SLS /
# kCFI) from the target kernel's .config.  The Rust artifacts are therefore
# flag-sensitive: if one step builds them against a tree with MITIGATION_RETPOLINE=y
# and another builds against a tree without it, rustc refuses to mix the crates
# ("mixing `-Zretpoline` will cause an ABI mismatch").  Exporting a single resolved
# tree keeps every step in agreement.
#
# Search order: an explicit KERNEL_OUTPUT/KERNEL_SOURCES, then NV_RS_KERNEL_TREE
# (a root holding usr/src/linux-headers-<uname>), then the usual system locations.
resolve_kernel_tree() {
    local uname_r candidate
    uname_r=$(uname -r)
    for candidate in \
        "$KERNEL_OUTPUT" \
        "$KERNEL_SOURCES" \
        "${NV_RS_KERNEL_TREE:+$NV_RS_KERNEL_TREE/usr/src/linux-headers-$uname_r}" \
        "$NV_RS_KERNEL_TREE" \
        "/lib/modules/$uname_r/build" \
        "/usr/src/linux-headers-$uname_r" \
        "/usr/src/kernels/$uname_r"; do
        [ -n "$candidate" ] || continue
        if [ -f "$candidate/.config" ]; then
            printf '%s\n' "$candidate"
            return 0
        fi
    done
    # Versioned Debian header trees (linux-headers-<uname>+<abi>).
    for candidate in /usr/src/linux-headers-"$uname_r"* \
                     "${NV_RS_KERNEL_TREE:-/usr/src}"/linux-headers-"$uname_r"*; do
        [ -f "$candidate/.config" ] || continue
        printf '%s\n' "$candidate"
        return 0
    done
    return 1
}

if ! KERNEL_TREE=$(resolve_kernel_tree); then
    echo "ERROR: no kernel build tree with a .config was found."
    echo "       Set KERNEL_OUTPUT (and KERNEL_SOURCES) to a prepared kernel build tree,"
    echo "       e.g. KERNEL_OUTPUT=/path/to/linux-headers-$(uname -r)."
    exit 2
fi
export KERNEL_OUTPUT="$KERNEL_TREE"
export KERNEL_SOURCES="$KERNEL_TREE"
echo "kernel build tree: $KERNEL_TREE"

# A kernel tree that lives inside a packaged sysroot (…/usr/src/linux-headers-…)
# ships the kernel build's own helpers (pahole, modinfo, modprobe, …) under that
# sysroot's usr/bin and usr/sbin.  Put them on PATH so the module build can find
# `pahole` (BTF generation) and the reporting steps can find `modinfo`.
case "$KERNEL_TREE" in
    */usr/src/*)
        SYSROOT=${KERNEL_TREE%%/usr/src/*}
        if [ -d "$SYSROOT/usr/bin" ] || [ -d "$SYSROOT/usr/sbin" ]; then
            export PATH="$SYSROOT/usr/bin:$SYSROOT/usr/sbin:$PATH"
            echo "kernel helper sysroot: $SYSROOT"
        fi
        ;;
esac

step() {
    local name=$1
    shift
    if "$@" >"$LOGS/$name.log" 2>&1; then
        echo "PASS $name"
    else
        echo "FAIL $name (see $LOGS/$name.log)"
        rc=1
        return 1
    fi
}
optional_step() {
    local n=$1
    shift
    if "$@" >"$LOGS/$n.log" 2>&1; then
        echo "PASS $n"
    elif [ "$?" -eq 2 ]; then
        echo "SKIP $n (see $LOGS/$n.log)"
    else
        echo "FAIL $n (see $LOGS/$n.log)"
        rc=1
    fi
}
step fmt cargo fmt --all -- --check
step clippy cargo clippy --workspace --all-targets -- -D warnings
step unwired_ffi python3 tools/check_unwired_ffi.py
step test cargo test --workspace
for t in device_software software_manager timeout_runtime pf_software dma_bridge drm_bridge clock_store file_cleanup gpu_arch_codegen gpu_registry pci_bridge registry_bridge rom_capture_bridge system_memory_bridge thread_state_bridge wpr_shadow_owner; do step test_$t sh tools/test_$t.sh; done
optional_step test_native_compute sh tools/test_native_compute.sh
step test_kernel_module_gate python3 tests/kernel-module-gate/test_gate_cases.py
step test_symbol_conformance python3 tests/kernel-module-gate/test_symbol_conformance.py
step test_kernel_archive python3 tests/kernel-module-gate/test_kernel_archive.py
step test_first_open_verdict python3 tests/first-open-verdict/test_runner.py
for t in gpu_firmware_owner lsf_image_owner; do step test_$t bash tools/test_$t.sh; done
step modules make modules
step audit make -C src/nvidia audit-codegen
step native_codegen python3 tools/check_native_codegen.py
optional_step gsp_620_headers python3 tools/oracle_gsp_620.py
guest_skip() {
    local name=$1 reason=$2
    echo "$reason" >"$LOGS/$name.log"
    echo "SKIP $name ($reason)"
}
if ! step guest_build sh tools/vm/build_guest_test.sh; then
    guest_skip initramfs "guest build failed"
    guest_skip guest "guest build failed"
    guest_skip guest_iommu "guest build failed"
elif ! step initramfs sh tools/vm/build_initramfs.sh; then
    guest_skip guest "initramfs build failed"
    guest_skip guest_iommu "initramfs build failed"
else
    step guest python3 tools/vm/run_guest.py
    step guest_iommu python3 tools/vm/run_guest.py --iommu
fi
step result_gate python3 tests/vm/test_result_gate.py
# The live step runs target/compat32-rust-driver; build it on a fresh tree (a failure shows up as FAIL live).
if [ "$SKIP_LIVE" = "1" ]; then
    echo "SKIP live (--offline / NV_RS_SKIP_LIVE=1)"
else
    [ -x target/compat32-rust-driver ] || python3 tools/build_compat32_probe.py --node /dev/nvidia-rsctl --out target/compat32-rust-driver >"$LOGS/compat32_build.log" 2>&1
    # Use the selected credential source only for the isolated live control test.
    if [ -n "${NV_RS_SUDO_PASSWORD_FILE:-}" ]; then
        step live sh -c 'exec sudo -S -p "" python3 tools/run_live_control.py < "$1"' sh "$NV_RS_SUDO_PASSWORD_FILE"
    elif [ -n "${NV_RS_SUDO_ASKPASS:-}" ]; then
        step live env "SUDO_ASKPASS=$NV_RS_SUDO_ASKPASS" sudo -A python3 tools/run_live_control.py
    else
        step live sudo -n python3 tools/run_live_control.py
    fi
fi
grep -h "test result" "$LOGS/test.log" | awk '{p+=$4; f+=$6} END{print "tests passed",p,"failed",f}'
MODINFO=$(command -v modinfo 2>/dev/null || ([ -x /sbin/modinfo ] && echo /sbin/modinfo) || ([ -x /usr/sbin/modinfo ] && echo /usr/sbin/modinfo) || true)
if [ -n "$MODINFO" ]; then
    "$MODINFO" -F vermagic kernel-open/nvidia_rs.ko
fi
sha256sum kernel-open/nvidia_rs.ko target/vm-module/nv_rs_edu_test.ko
exit $rc
