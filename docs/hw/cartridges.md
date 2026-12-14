# Slot-1 Cartridges and Save Memory

`crates/dsemu-core/src/cart/` implements the Nintendo DS Slot-1 cartridge interface, ROM command
state machine, KEY1/KEY2 encryption, direct boot secure-area setup, and SPI save chips.

## Slot-1 registers (`0x0400_01A0`..`0x0400_01AF` and `0x0410_0010`)

Both ARM9 and ARM7 have register views arbitrated by `EXMEMCNT` bit 11 (`NdsCartSlot::set_cpu_select`):

| Offset | Register | Purpose |
|---|---|---|
| `0x0400_01A0` | `AUXSPICNT` | SPI save-chip baud rate, chip-select hold, busy flag, Slot-1 mode (`0` ROM / `1` SPI), IRQ enable, enable |
| `0x0400_01A2` | `AUXSPIDATA` | 8-bit serial shift register for cartridge EEPROM, Flash, FRAM, or IR transceiver |
| `0x0400_01A4` | `ROMCTRL` | Gap1/Gap2 delays, KEY2 data/command encryption flags, clock rate (`5` or `8` cycles/byte via bit 27), block size (`0`..`7` -> 0..16 KiB), DRQ ready (bit 23), start/busy (bit 31) |
| `0x0400_01A8`..`0x0400_01AF` | `GCCMD` | 8-byte Slot-1 ROM command buffer |
| `0x0410_0010` | `GCDATAIN` | 32-bit ROM data read FIFO (2-word FIFO, triggers Slot-1 DMA ARM9 mode `0x05` / ARM7 mode `0x12`) |

## Command encryption and direct boot

- **Unencrypted mode:** `0x00` header read, `0x3C` enter KEY1, `0x90` chip ID, `0x9F` dummy read.
- **KEY1 Blowfish mode:** `0x10` enable KEY2, `0x20` read 2 KiB secure area, `0x40` activate
  KEY2, `0xA0` enter main data mode.
- **KEY2 main mode:** `0xB7` encrypted 512-byte ROM reads (redirecting addresses `< 0x8000` on
  retail carts to `0x8000 + (addr & 0x1FF)`), `0xB8` chip ID.
- **Direct boot:** Loads ARM9 and ARM7 binaries per the `.nds` header (`0x20..0x3F`), decrypts
  the 2 KiB secure area, initializes KEY2 main mode, populates header/chip-ID structures in Main
  RAM (`0x027F_FE00`), and jumps directly to the title's ARM9 and ARM7 entry points.

### Step-by-step: a 512-byte Slot-1 ROM DMA read

1. ARM9 sets `EXMEMCNT` bit 11 = `0` (claiming Slot-1), writes command `0xB7` plus the 32-bit
   ROM address into `GCCMD` (`0x0400_01A8`), configures DMA channel 3 in Slot-1 mode (`0x05`)
   reading `0x0410_0010`, and writes `ROMCTRL` with block size `1` (512 bytes) and bit 31 = `1`.
2. `cart/` decodes the KEY2 command, schedules `EventId::CartRomTransfer9` after gap1 + word
   transfer cycles (`5` or `8` cycles/byte), and fills `GCDATAIN`.
3. Each ready word asserts level-sensitive DRQ, triggering DMA3 to copy 32 bits into Main RAM and
   scheduling the next word until all 128 words complete.
4. On the final word, `ROMCTRL` bit 31 clears and `IRQ_CART_XFER` (bit 19) fires if enabled.

## Save memory and infrared transceiver (`cart/rom_list.rs`, `cart/save.rs`)

Save hardware is identified from the 4-byte ROM game code (`0x0C..0x10`) using a sorted lookup
table ported from melonDS's `ROMList.cpp`:

| Save chip | Sizes | SPI protocol |
|---|---|---|
| EEPROM tiny | `512 B` | 8-bit addressing with high/low commands (`0x02`/`0x0A` write, `0x03`/`0x0B` read) |
| EEPROM / FRAM | `8 KiB`, `64 KiB`, `128 KiB` | 16-bit or 24-bit addressing |
| Flash | `256 KiB`, `512 KiB`, `1 MiB` | Read (`0x03`), fast read (`0x0B`), page write (`0x0A`), page program (`0x02`), page erase (`0xDB`), sector erase (`0xD8`), write enable/status |
| Infrared (`I*` game codes) | Underlying Flash | Wraps SPI commands: `0x00` passes through to Flash, `0x08` returns IR ID `0xAA` |

## Sources and known gaps

- **Sources:** Ported from melonDS (`NDSCart.cpp`, `NDSCart/CartRetail*.cpp`, `ROMList.cpp`) and
  GBATEK.
- **Known gaps:** Slot-1 NAND-save cartridges (`SaveMemType` 8..10, e.g. *WarioWare D.I.Y.*) are
  not implemented (melonDS's hardware-dumped NAND `iddata`/`iddata2` tables were intentionally
  excluded); Slot-2 GBA cartridge mounts are not implemented yet.
