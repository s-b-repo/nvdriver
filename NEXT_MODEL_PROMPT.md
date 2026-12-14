# Next-model prompt — Rust NVIDIA driver (GK208 laptop bring-up)

Copy everything below the line into a fresh model session as its instructions.
The human user drives this machine interactively; ask them when you need the
sudo password (never write it to disk/chat logs/commits) or a reboot.

---

**Goal:** get our Rust NVIDIA driver fully working on this laptop's GK208M
(GeForce GT 740M), no matter the blocker; keep going until 100%. Work in
`/home/ilovegod/nvdriver-pr972` (git worktree on branch `pr972` of
`/home/ilovegod/nvdriver-s-b-repo`, fork = `s-b-repo/nvdriver`). Read
`HANDOFF.md` §12 + its dated updates and `AGENTS.md` first — they contain the
full status, safety rules, and trial history. Verify every claim with evidence
(commands, test results, dmesg/probe files); don't declare victory on code
reading alone.

## Machine / safety (hard rules)

- Toshiba Satellite L50-A0329, Debian 13, kernel `6.12.121+deb13-amd64`.
  Intel HD4600 is primary display — keep it that way. NVIDIA `10de:1292`
  (GK208M, `0000:01:00.0`) is ours alone via `pci_target=0000:01:00.0`;
  nouveau is blacklisted at boot (`/etc/modprobe.d/nvdriver-gk208.conf`).
- **Never** live-unbind/bind/reset the GPU via sysfs, never `setpci` resets,
  never reboot/shutdown yourself. Hardware state persists across `rmmod`
  (falcon/GR state needs a user cold reboot to fully reset).
- Before any hardware run: `cat /proc/sys/kernel/tainted` (12288 = out-of-tree
  + unsigned is normal after our loads; look for oops bits),
  `ps -eo stat,comm | grep -E '^D'` (no stuck tasks). Every hardware-touching
  command gets its own `timeout`, foreground, checked before the next.
- Trial pattern (root): copy `kernel-open/nvidia_rs.ko` to
  `/lib/modules/$(uname -r)/updates/nvdriver/` + `depmod -a` →
  `insmod … pci_target=0000:01:00.0 hardware_inventory=1` (timeout 60) →
  `python3 ~/probe_map.py` (timeout 90) → capture
  `~/gk208-capture/probe-trialNNN.txt` + `dmesg-trialNNN.txt` → `rmmod`.
  Ready-made scripts: `~/gk208_trialNNN.sh` (clone the latest, bump number).
- Rollback (user reboot only): remove the modprobe.d blacklist, `depmod -a`,
  `update-initramfs -u`, reboot.

## Build / test

- `make modules` (in repo root) — builds kernel module + kernel gate
  (stack ≤1016, no memcpy/memset/GOT — new code must comply: byte loops,
  `MaybeUninit` instead of zero-init arrays).
- `cargo test --workspace` (2095 tests), `cargo fmt --all -- --check`,
  `cargo clippy --workspace --all-targets -- -D warnings` — keep all clean.
- `bash tools/validate_all.sh --offline` — fully green except `initramfs`
  step's in-script `sudo -n` (timestamp expires during the long run;
  verified standalone with primed sudo + placeholder console node;
  guest/guest_iommu QEMU steps pass standalone).
- Full status and trial evidence: `HANDOFF.md` §12 updates (trials 130–195),
  `~/gk208-capture/RUN-REPORT-v3.md`, per-trial probe/dmesg files.

## What works today (hardware-verified, commits on `pr972` up to `3edb6bcf`+)

1. **Admission + POST:** GK208 (Kepler arch 0x10, hal 0x16, MMU v1),
   VBIOS POST scripts executed (done_mask 0x3f), VRAM = 2048 MiB (FBPA).
2. **PMU booted:** nouveau `gt215_pmu_init` sequence with embedded GK208
   PMU fuc5 microcode (`src/nvidia/kernel/gk208_pmu_fw.rs`, 704+896 words);
   ring configs valid.
3. **GR power domain up:** exact nouveau `gk110_pmu_pgob` sequence after
   PMU boot (PMC bit12 toggle, bit27, PMU `0x10a78c`, 16 magic writes to
   `0x20520–0x20530`). GR regs answered `badf1002` before, sane after.
4. **FECS hub ready:** correct GK208 fuc5 microcode
   (`gk208_fecs_fw.rs`: hub 640+193, gpc 384+27 — extracted from compiled
   nouveau headers; the previous GK104 tables included comment-address
   tokens as words and were wrong-chip). Hub status `0x409800` bit31 set,
   ctx size `0x13800` from `0x409804`, GPCCS started by hub. GR mmio packs
   + grctx packs executed in adapter (`gk208_gr_packs.rs` 113 entries,
   `gk208_grctx_packs.rs` 223 entries — both extracted/verified from
   nouveau v6.12 sources).
5. **RMAPI chain live:** root/device/subdevice/vaspace/group/share/video/
   notifier/GPFIFO channel allocs, `BIND=0`, `PROMOTE_CTX=0`,
   `GET_GID_INFO` UUID, channel `SCHEDULE=0` (BAR1 USERD pool works).
6. **CE execution works:** root cause of the original 129-trial stall was
   RAMFC `inst+0x9c` never written — now in `uvm_bind_ce_channel`
   (nouveau writes `0x100`). CE DtoD memcpy verified end-to-end
   (SET_OBJECT 0xa0b5 + virtual OFFSET_IN/LINE_LENGTH/LAUNCH_DMA 0x185 +
   CE semaphore; 4 KiB pattern copied, SEQ lands with no HOST backup;
   a HOST tail in PB1 blocks CE PBENTRY ack — don't re-add it).
   Regression: `kepler_ce_selftest` in `rmapi_engine.rs` (notes
   `0x4c470130` sem, `0x4c470133` stage 10 = won, `0x4c470a20+` memcpy).
7. **UVM ioctls real:** INITIALIZE/REGISTER_GPU/GET_UUID_TABLE/
   REGISTER_GPU_VASPACE/REGISTER_CHANNEL = 0; RESERVE_VA/RELEASE_VA/
   REGION_COMMIT/DECOMMIT track real Managed ranges; CREATE_EXTERNAL_RANGE
   + MAP_EXTERNAL_ALLOCATION + VALIDATE + UNMAP_EXTERNAL verified on
   hardware (probe_map.py); MEM_MAP honest (0x1e before map, 0 after).
   - Gotcha: **kernel VFS swallows raw ioctl cmd=2** (returns 0, never
     reaches drivers — verified on /dev/null). Stock UVM uses _IOWR-
     encoded cmds; driver decodes `_IOC_NR` fallback in
     `ioctl::route_of` (dir≠0 only) + normalizes in `KernelFile::ioctl`.
     Probes must send RELEASE_VA encoded (`0x40184002`).

## What does NOT work yet (the remaining 100%)

1. **GR compute execution — the blocker.** GR channel ctx-load stalls:
   PFIFO assigns channel to PBDMA (CCSR `0x15000003`), GP/PB fetch works,
   but FECS never acks load and HOST/CE semaphore never lands on GR
   runlist (CE runlist works fine with same machinery).
   - Host-side golden buffer generation is in tree
     (`gk208_ctx_values.rs`: csdata-ordered values at ctx+0x08, header
     pair_count=0/mmio_va>>8, empty mmio page) — still stalls.
   - FECS mailbox methods (bind 0x03, save 0x09, ctxsw-start 0x39,
     discover 0x10) are **never serviced by the hub** on this setup —
     tried legacy `0x409040`, Volta `0x409840` clear, nouveau mask-clear
     protocol, ctxsw_reset before bind, IRQ unmask, PFIFO-loaded
     instance. All time out; hub ready bit31 stays.
   - **Next step (needs REA):** disassemble hub fuc5 `ih`/`main` paths
     (labels in `hubgk208.fuc5.h`: ih_no_fifo/ih_no_ctxsw/ih_no_fwmthd)
     to find what the hub waits on after init before servicing methods
     (candidates: GPCCS-ready internal doorbell, PFIFO ctxsw segment
     valid `0x409b04` bit31, GR_CUR_CTX (0x409b00) setup). Nouveau
     reference flow is in `ctxgf100.c` `gf100_grctx_generate` (~line 1430:
     FE halt `0x404170=0x12` → fecs.reset `0x409614` → FE auto →
     SCC RAM `0x40802c=1` → bind → packs → unload trigger
     `0x409b04 &= ~bit31; wr 0x409000=0x100; poll 0x409b00 bit31=0`).
   - GR self-test (`kepler_gr_selftest`, notes `0x4c470a00+`) is kept
     but disabled in activation; ectx bind at inst+0x210 is wired.
2. **Display modeset** on GK208 — deferred by design (Intel primary).
3. UVM managed-memory fault-in path and `channel_allocate` FFI CE copies
   from userspace are untested end-to-end (kernel CE path works).

## nouveau reference sources (used for extractions)

Kernel.org plain v6.12 (GitHub raw rate-limits; gitlab is bot-walled):
`https://git.kernel.org/pub/scm/linux/kernel/git/torvalds/linux.git/plain/drivers/gpu/drm/nouveau/<path>?h=v6.12`
Key files: `nvkm/engine/gr/gf100.c` (ctxctl/fecs mailbox),
`nvkm/engine/gr/gk208.c`, `nvkm/engine/gr/ctxgk208.c` (grctx packs),
`nvkm/engine/gr/fuc/hubgk208.fuc5.h` + `gpcgk208.fuc5.h`,
`nvkm/subdev/pmu/gk208.c` + `fuc/gk208.fuc5.h` + `gt215.c`,
`nvkm/subdev/mc/gf100.c` (mc_unk260), `nvkm/engine/fifo/gk104.c` +
`gk208.c` (bind/runq), `nvkm/falcon/v1.c` (load/start semantics),
`nvkm/subdev/bios/init.c` (VBIOS interpreter semantics).
Verify extractions by compiling the C headers / re-parsing (see
`gk208-capture/` scripts and git history for the exact generators).

## Working style that succeeded

- One variable per hardware trial; diagnostic notes in unused ranges
  (`0x4c470600+` FECS, `0x4c470a00+` memcpy) — note `0x4c470200+` collides
  between CE dump and VBIOS script dump, don't reuse it.
- Commit checkpoints on `pr972` after every verified fix (local only,
  push to `fork` = `s-b-repo/nvdriver` when asked). Keep `make modules`
  gate green at every commit. Update `HANDOFF.md` §12 per breakthrough.
- When a trial fails to build, the trial script still installs the
  previous .ko — check `make modules` exit output (`passed: true`)
  before running hardware.
