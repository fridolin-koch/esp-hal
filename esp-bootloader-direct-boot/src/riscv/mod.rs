//! Entry stub for RISC-V chips.
//!
//! The ROM jumps to `_esp_bootloader_entry` (flash offset of the magic + 8) with nothing loaded
//! into RAM. The stub copies every entry of the linker-generated copy table from flash to RAM
//! without using a stack, sets up the stack, runs [`early_init`] (which loads RTC memory) and
//! continues with `_start` of riscv-rt.

#[cfg(rom_configures_pma)]
mod pma;

// The ROM leaves the L2 cache split it booted with. The RAM sections are linked for the split
// `ESP_HAL_CONFIG_L2_CACHE_SIZE` selects, so program it before copying anything there.
// `Cache_Set_L2_Cache_Mode` runs from ROM, on the stack the ROM left behind, while nothing is
// fetched from flash.
#[cfg(esp32p4)]
macro_rules! l2_cache_setup {
    () => {
        r#"
    la   a0, _direct_boot_l2_cache_size
    li   a1, 8 # ways
    li   a2, 3 # CACHE_LINE_SIZE_64B
    call Cache_Set_L2_Cache_Mode
"#
    };
}

#[cfg(not(esp32p4))]
macro_rules! l2_cache_setup {
    () => {
        ""
    };
}

// The ROM leaves flash in single-line mode at a quarter of the 32 MHz crystal clock, which is about
// 7 times slower than what the 2nd-stage bootloader sets up. This selects the "fast read dual I/O"
// command (0xBB) at the full crystal clock before anything is copied from flash. The values are the
// ones the ESP-IDF bootloader leaves in SPI0 for `dio`, except for the clock: the bootloader uses
// half of the 64 MHz flash PLL, which gives the same 32 MHz.
//
// Nothing may be fetched from flash meanwhile, so the code from `7:` to `8:` runs from the start of
// RAM. The copy loop overwrites it afterwards. It is copied, so it must not use `la` or `call`.
#[cfg(esp32h2)]
macro_rules! flash_setup {
    () => {
        r#"
    la   t0, 7f
    la   t1, 8f
    la   t2, _direct_boot_rwtext_dst
    mv   t3, t2
6:
    lw   t4, 0(t0)
    sw   t4, 0(t2)
    addi t0, t0, 4
    addi t2, t2, 4
    bltu t0, t1, 6b
    fence
    fence.i
    jalr ra, 0(t3)
    j    9f

    .balign 4
7:
    mv   s0, ra
    lui  t0, %hi(Cache_Suspend_ICache)
    jalr ra, %lo(Cache_Suspend_ICache)(t0)
    li   t0, 0x60002000 # SPI0
    li   t1, 0x00ac200c
    sw   t1, 0x08(t0)   # CTRL: fast read, address and data on two lines
    li   t1, 0x80000000
    sw   t1, 0x14(t0)   # CLOCK: not divided
    li   t1, 0x200000c0
    sw   t1, 0x18(t0)   # USER: with dummy phase
    li   t1, 0x6c000041
    sw   t1, 0x1c(t0)   # USER1: 28 address bits, 2 dummy cycles
    li   t1, 0x700000bb
    sw   t1, 0x20(t0)   # USER2: 8 command bits, 0xBB
    fence
    # a0 still is the autoload state that `Cache_Suspend_ICache` returned.
    lui  t0, %hi(Cache_Resume_ICache)
    jalr ra, %lo(Cache_Resume_ICache)(t0)
    jr   s0
    .balign 4
8:
9:
"#
    };
}

#[cfg(not(esp32h2))]
macro_rules! flash_setup {
    () => {
        ""
    };
}

core::arch::global_asm!(
    concat!(
        r#"
    .pushsection .direct_boot.entry, "ax"
    .global _esp_bootloader_entry
    .type _esp_bootloader_entry, @function
    .option push
    .option norelax
_esp_bootloader_entry:
"#,
        l2_cache_setup!(),
        flash_setup!(),
        r#"
    la   t0, _direct_boot_copy_table_start
    la   t1, _direct_boot_copy_table_end
1:
    bgeu t0, t1, 3f
    lw   t2, 0(t0)
    lw   t3, 4(t0)
    lw   t4, 8(t0)
    addi t0, t0, 12
2:
    bgeu t3, t4, 1b
    lw   t5, 0(t2)
    sw   t5, 0(t3)
    addi t2, t2, 4
    addi t3, t3, 4
    j    2b
3:
    fence
    fence.i
    la   sp, _stack_start
    call {early_init}
    la   t0, _start
    jr   t0
    .option pop
    .size _esp_bootloader_entry, . - _esp_bootloader_entry
    .popsection
"#
    ),
    early_init = sym early_init,
);

/// Hardware setup the 2nd-stage bootloader would otherwise have done before the runtime starts.
///
/// Runs from flash with a stack, but before riscv-rt initialized anything else: `.bss` is not
/// zeroed yet and `gp` is not set up, so this must not touch any statics.
extern "C" fn early_init() {
    crate::load_rtc_memory();

    #[cfg(esp32p4)]
    cache::sync_copied_sections();

    #[cfg(rom_configures_pma)]
    pma::configure();
}

/// The internal SRAM of the ESP32-P4 sits behind the L1 caches: the copy loop leaves the code it
/// copied in the write-back data cache, where instruction fetches don't see it.
#[cfg(esp32p4)]
mod cache {
    const CACHE_MAP_L1_ICACHE_0: u32 = 1 << 0;
    const CACHE_MAP_L1_ICACHE_1: u32 = 1 << 1;
    const CACHE_MAP_L1_DCACHE: u32 = 1 << 4;

    unsafe extern "C" {
        fn Cache_WriteBack_Addr(map: u32, addr: u32, size: u32);
        fn Cache_Invalidate_Addr(map: u32, addr: u32, size: u32);
        static _direct_boot_copy_table_start: [u32; 3];
        static _direct_boot_copy_table_end: [u32; 3];
        static _direct_boot_rtc_copy_table_start: [u32; 3];
        static _direct_boot_rtc_copy_table_end: [u32; 3];
    }

    pub(super) fn sync_copied_sections() {
        sync_table(
            &raw const _direct_boot_copy_table_start,
            &raw const _direct_boot_copy_table_end,
        );
        sync_table(
            &raw const _direct_boot_rtc_copy_table_start,
            &raw const _direct_boot_rtc_copy_table_end,
        );
    }

    fn sync_table(mut entry: *const [u32; 3], table_end: *const [u32; 3]) {
        while entry < table_end {
            unsafe {
                let [_, start, end] = entry.read();
                if end > start {
                    Cache_WriteBack_Addr(CACHE_MAP_L1_DCACHE, start, end - start);
                    Cache_Invalidate_Addr(
                        CACHE_MAP_L1_ICACHE_0 | CACHE_MAP_L1_ICACHE_1,
                        start,
                        end - start,
                    );
                }
                entry = entry.add(1);
            }
        }
    }
}
