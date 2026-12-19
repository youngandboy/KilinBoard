MEMORY
{
    /* Bootloader code occupies the first 14 KB; the last 2 KB of the
       16 KB boot region is the OTA metadata page at 0x08003800. */
    FLASH (rx) : ORIGIN = 0x08000000, LENGTH = 14K
    RAM (rwx)  : ORIGIN = 0x20000000, LENGTH = 8K
}
