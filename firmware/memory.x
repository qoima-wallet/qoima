/* Raspberry Pi Pico 2: RP2350A with 4 MiB of QSPI flash. The last
   144 KiB hold the flash store (src/flash.rs, STORE_OFFSET); the image
   may only use what comes before. */
MEMORY {
    FLASH : ORIGIN = 0x10000000, LENGTH = 3952K
    /* SRAM0-7, striped. SRAM8 and SRAM9 are left out. */
    RAM : ORIGIN = 0x20000000, LENGTH = 512K
}

/* The stack takes the top 32 KiB of RAM and grows down. The firmware
   sets MSPLIM to _stack_limit at boot, so an overflow faults instead of
   running into the heap. Keep _stack_size equal to STACK_SIZE in
   src/budget.rs. */
_stack_size = 32K;
_stack_start = ORIGIN(RAM) + LENGTH(RAM);
_stack_limit = _stack_start - _stack_size;

SECTIONS {
    /* The boot ROM looks for the IMAGE_DEF block in the first 4 KiB. */
    .start_block : ALIGN(4)
    {
        __start_block_addr = .;
        KEEP(*(.start_block));
        KEEP(*(.boot_info));
    } > FLASH
} INSERT AFTER .vector_table;

/* .text follows the boot block, 8-byte aligned as cortex-m-rt expects. */
_stext = ALIGN(ADDR(.start_block) + SIZEOF(.start_block), 8);

SECTIONS {
    .bi_entries : ALIGN(4)
    {
        __bi_entries_start = .;
        KEEP(*(.bi_entries));
        . = ALIGN(4);
        __bi_entries_end = .;
    } > FLASH
} INSERT AFTER .text;

SECTIONS {
    .end_block : ALIGN(4)
    {
        __end_block_addr = .;
        KEEP(*(.end_block));
    } > FLASH
} INSERT AFTER .uninit;

PROVIDE(start_to_end = __end_block_addr - __start_block_addr);
PROVIDE(end_to_start = __start_block_addr - __end_block_addr);

/* Statics (heap included) must end below the stack. */
ASSERT(__euninit <= _stack_limit, "qoima: statics and heap run into the stack; see src/budget.rs");
