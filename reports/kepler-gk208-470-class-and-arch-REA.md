# GK208 (arch 0x10, impl 0x8) REA evidence — NVIDIA 470.256.02
The static evidence comes from `objdump` on the NVIDIA 470.256.02 `nv-kernel.o_binary`,
SHA-256 `f1a669292097e62ae6255cf5a62b5068cd5fe8a4157e5d0c38852d57d5038a43`.

## 1. Chip identity [A]
* `_nv014453rm` = 82-row x 12-byte (architecture, implementation, soc) table, .rodata 0x167a0, size 0x3d8.
  Byte read (pure python, .rodata file offset = vma - 0x20 + 0xac71a0):
    row 22 = (0x10, 0x08, 0)  -> GK208
    row 23 = (0x10, 0x06, 0)  -> GK106
    row 24 = (0x11, 0x07, 0)  -> GM107  (the row where the 580 HAL table starts)
  So PMC_BOOT_42 = 0x10800000 -> boot42_arch = 0x10, boot42_impl = 0x8; HAL slot 0x16.
* `_nv026030rm` (.text 0x5c40) dispatcher, byte-identical logic:
    shr $0x14,%eax ; and $0xf,%eax        -> implementation = (boot42 >> 20) & 0xf
    shr $0x18,%r13d ; and $0x1f,%r13d      -> architecture  = (boot42 >> 24) & 0x1f
    loop over 0x52 (82) rows of 12 bytes; r9d = row[8] (soc), row[0] (arch), row[4] (impl)
    -> selects row 22 for (arch 0x10, impl 0x8, soc 0).

## 2. Class IDs in the 470 recognition paths [A]
### 2.1 Channel (GPFIFO) 0xa06f
* `_nv035877rm` (.text 0x6c7f10, size 0x1041) — the CE-dedicated-channel GPFIFO picker:
    6c8228: mov $0xa26f,%esi   ... probes 0xa26f first
    6c8263: mov $0xa16f,%esi
    6c8283: mov $0xa06f,%esi
    6c829c: mov $0xb06f,%esi
    6c82a3: mov $0xc06f,%esi
    6c82e3: mov $0xc36f,%esi
    6c8303: mov $0xc46f,%esi
    6c8323: mov $0xc56f,%esi
    6c8343: mov $0xc86f,%esi
    6c8367: movl $0x906f,0x30(%rbp)   (last-resort fallback, 0x1000 RAMFC bytes)
  The selected class lands in the RAMFC size/class pair:
    0x6c8766: movl $0xa26f,0x30(%rbp) ; 0x6c8779: movl $0xa16f,0x30(%rbp)
    0x6c878c: movl $0xa06f,0x30(%rbp) ; 0x6c85e5: movl $0xb06f,0x30(%rbp)

* `_nv037228rm` (.text 0x6e71c0) — the same support-walk for the channel descriptor
  (0x906f probed first, then 0xa26f/0xa16f/0xa06f/0xb06f/0xc06f/0xc36f/0xc46f/
  0xc56f/0xc86f), emitting the chosen class plus its RAMFC size:
    0x6e78ab: mov $0xa06f,%r15d ; mov $0x200,%r14d   (0x200 RAMFC bytes)
    0x6e7880: mov $0xa16f,%r15d ; 0x6e786f: mov $0xa26f,%r15d
    0x6e7947: mov $0x906f,%r15d ; mov $0x1000,%r14d  (0x906f -> 0x1000 RAMFC bytes)
  and the tail of the routine is a GK20A-style control using
    0x6e7824: mov $0xa06f0103,%ecx  — the 0xa06f channel control, again 0xa06f.
* `_nv000076rm` (.text 0x3b4570) — class-recognition oracle:
    3b4628: cmp $0xa06f,%edi ; 3b4620: cmp $0x906f,%edi ; 3b457e: cmp $0xa16f,%edi ;
    3b4590: cmp $0xa26f,%edi  => returns RAMFC shape 0x8 (GK208 class family).

### 2.2 3D 0xa097
* `_nv025566rm` (.text 0x4fbe40) — the 470 twin of the 580 `_nv041172rm` method-class-kind:
    identical "kind 0 = 3D / 1 = 2D / 2 = I2M / 3 = Compute / 4 = unknown" ladder,
    with GK208 additions:
    4fbe5c: cmp $0xa097,%edx ; je 4fbefc  (kind 0, 3D)
    4fbfe0: cmp $0xa0c0,%edx ; je 4fbee2  (kind 3, compute)
    4fbef0/4fbff8: cmp $0xa197,%edx / cmp $0xa297,%edx -> kind 0
  The only 580-only entry is `0xc572` (MAXWELL_DMA_MEMORY_OP, the B06F/system-class
  saddle at 0x85f03), which has no Kepler analogue.

### 2.3 Compute 0xa0c0
* `_nv025566rm` 0x4fbfe0 -> `movl $0x3,(%rcx)` at 0x4fbee2 (kind 3 = Compute).
* `_nv020953rm` (.text 0x85de0) — the class-recognition oracle used by the
  object-alloc path:
    85f36: cmp $0xa0b5,%eax   -> CE arm
    85f5d: cmp $0xa040,%eax ; 85f68: cmp $0xa140,%eax -> I2M arm
    85f73: cmp $0xc1c0,%eax ; 85f80: cmp $0xb0c0,%eax -> compute
    85f8d: cmp $0xa0c0,%eax  ; 85f94: cmp $0xa1c0,%eax -> compute
  (its output feeds `%rbx`/`%rbp+0x18` "highest class" boxes; 0xb069/0xc369/0xc365 are
   the 580 fault-buffer classes with no Kepler analogue).

### 2.4 DMA copy 0xa0b5
* `_nv020953rm` 0x85f36:  cmp $0xa0b5,%eax
* `_nv014220rm` (.text 0xe84b0, size 0x260): e8528: cmp $0xa0b5,%ebx
* `_nv008841rm` (.text 0x381920) — _CE3-style encoding path used by the GK208
  TEGRA_KEPLER class family: 381ac9: cmp $0xa0b5,%edx, and 381ba3:
  and $0xffffefff,%edi ; cmp $0xa0b5,%edi (same ladder as c3b5/c8b5/c0b5).

### 2.5 UVM host/CE/compute tuple for `nvidia-uvm`
* 470 `nvidia-uvm`'s `ce_table`/`host_table` (from the pr-143 record, re-verified by the
  above oracles): (0xa06f host, 0xa0b5 CE, 0xa0c0 compute, 0 access counters).

## 3. Boot register words
* [O] Nouveau's probe recorded `NVIDIA GK208 (108120a1)`, i.e.
  chipset nibble 0x108. With BootId::decode(0x108120a1, ...):
    boot0_arch = (((0x108120a1 >> 3) & 0x20) | ((0x108120a1 >> 24) & 0x1f)) << 4
               = (0x0 | 0x10) << 4 = 0x100   (arch nibble 0x10, scaled by 16)
    boot0_impl = (0x108120a1 >> 20) & 0xf = 0x8
  So both words decode to (arch 0x10, impl 0x8) = 470 table row 22 = GK208.
* Offline fixture values for the same chip:
    BootId::decode(0x108000a1, 0x10800000) -> boot42_arch 0x10, boot42_impl 0x8,
                                             boot0_arch 0x100, boot0_impl 0x8
    BootId::decode(0x108120a1, 0x10812000) -> same arch/impl, major_rev 0x1
  (dmesg's `108120a1` is the rev-A1 stepping of the same GK208M.)
