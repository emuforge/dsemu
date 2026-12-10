# Slot-1 Cartridges and Save Memory

`crates/dsemu-core/src/cart/` implements the Nintendo DS Slot-1 cartridge bus,
ROM transfer state machine, encryption, and SPI save chips.

## Slot-1 Bus and Transfers

- Dual per-CPU interfaces (`[0]` ARM9, `[1]` ARM7) arbitrated by `EXMEMCNT`
  bit 11 (`NdsCartSlot::set_cpu_select`).
- 2-word ROM data FIFO (`GCDATAIN` at `0x04100010`), gap1/gap2 cycle delays
  (5 or 8 cycles per byte depending on `ROMCTRL` bit 27), level-sensitive DRQ
  triggering Slot-1 DMA (ARM9 mode `0x05`, ARM7 mode `0x12`), and transfer
  completion IRQ (bit 19).
- Command encryption modes: unencrypted (`0x00`, `0x3C`, `0x90`, `0x9F`),
  KEY1 Blowfish (`0x10`, `0x20`, `0x40`, `0xA0`), and KEY2 main mode (`0xB7`
  ROM reads with `< 0x8000` address redirection for retail carts, `0xB8` chip
  ID).
- Direct boot sets up KEY2 mode and decrypts the 2 KB secure area.

## Save Memory and Infrared Transceiver

`crates/dsemu-core/src/cart/rom_list.rs` identifies cartridge save chip hardware
from the 4-byte game code using a sorted table ported from melonDS's
`ROMList.cpp`. `crates/dsemu-core/src/cart/save.rs` implements:

- **EEPROM tiny (512 B):** 8-bit addressing with high/low commands (`0x02`/`0x0A`, `0x03`/`0x0B`).
- **EEPROM / FRAM (8 KB, 64 KB, 128 KB):** 16-bit or 24-bit addressing.
- **Flash (256 KB, 512 KB, 1 MB):** read (`0x03`), fast read (`0x0B`), page write (`0x0A`), page program (`0x02`), page erase (`0xDB`), and sector erase (`0xD8`).
- **Infrared cartridges (`I*` game codes such as Pokemon HG/SS, B/W, B2/W2):**
  SPI passthrough (`0x00`) to the underlying Flash chip and ID response (`0x08` -> `0xAA`).

NAND save cartridges (`SaveMemType` 8 to 10) are not yet supported and are
tracked for future work.
