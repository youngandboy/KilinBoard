MEMORY
{
    /* App starts after the 16 KB recovery bootloader. */
    FLASH (rx) : ORIGIN = 0x08004000, LENGTH = 232K
    RAM (rwx)  : ORIGIN = 0x20000000, LENGTH = 60K
}
