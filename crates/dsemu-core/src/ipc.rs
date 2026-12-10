//! ARM9 <-> ARM7 inter-processor communication (`IPCSYNC` and `IPCFIFO`).

use crate::fifo::Fifo;

/// IRQ bit for IPCSYNC (`16`).
pub const IRQ_IPC_SYNC: u32 = 16;
/// IRQ bit for IPC send FIFO empty (`17`).
pub const IRQ_IPC_SEND_DONE: u32 = 17;
/// IRQ bit for IPC receive FIFO non-empty (`18`).
pub const IRQ_IPC_RECV: u32 = 18;

/// IPC synchronization registers and dual 16-word FIFOs.
#[derive(Clone, Debug, Default)]
pub struct Ipc {
    /// ARM9 `IPCSYNC` (`0x04000180`).
    pub sync9: u16,
    /// ARM7 `IPCSYNC` (`0x04000180`).
    pub sync7: u16,
    /// ARM9 `IPCFIFOCNT` (`0x04000184`).
    pub fifo_cnt9: u16,
    /// ARM7 `IPCFIFOCNT` (`0x04000184`).
    pub fifo_cnt7: u16,
    /// FIFO written by ARM9, read by ARM7.
    pub fifo9: Fifo<u32, 16>,
    /// FIFO written by ARM7, read by ARM9.
    pub fifo7: Fifo<u32, 16>,
}

impl Ipc {
    /// Resets IPC registers and clears both FIFOs.
    pub fn reset(&mut self) {
        self.sync9 = 0;
        self.sync7 = 0;
        self.fifo_cnt9 = 0;
        self.fifo_cnt7 = 0;
        self.fifo9.clear();
        self.fifo7.clear();
    }

    /// Reads `IPCFIFOCNT` for ARM9 (`cpu == 0`) or ARM7 (`cpu == 1`).
    #[inline]
    #[must_use]
    pub fn read_fifo_cnt(&self, cpu: usize) -> u16 {
        let (mut val, send, recv) = if cpu == 0 {
            (self.fifo_cnt9, &self.fifo9, &self.fifo7)
        } else {
            (self.fifo_cnt7, &self.fifo7, &self.fifo9)
        };
        if send.is_empty() {
            val |= 0x0001;
        } else if send.is_full() {
            val |= 0x0002;
        }
        if recv.is_empty() {
            val |= 0x0100;
        } else if recv.is_full() {
            val |= 0x0200;
        }
        val
    }

    /// Writes `IPCSYNC` (16-bit) on `cpu`, returning `Some((other_cpu, IRQ_IPC_SYNC))` if IRQ triggered.
    #[inline]
    pub fn write_sync16(&mut self, cpu: usize, val: u16) -> Option<(usize, u32)> {
        if cpu == 0 {
            self.sync7 = (self.sync7 & 0xFFF0) | ((val & 0x0F00) >> 8);
            self.sync9 = (self.sync9 & 0xB0FF) | (val & 0x4F00);
            if (val & 0x2000) != 0 && (self.sync7 & 0x4000) != 0 {
                return Some((1, IRQ_IPC_SYNC));
            }
        } else {
            self.sync9 = (self.sync9 & 0xFFF0) | ((val & 0x0F00) >> 8);
            self.sync7 = (self.sync7 & 0xB0FF) | (val & 0x4F00);
            if (val & 0x2000) != 0 && (self.sync9 & 0x4000) != 0 {
                return Some((0, IRQ_IPC_SYNC));
            }
        }
        None
    }

    /// Writes `IPCSYNC` high byte (`0x04000181`) on `cpu`.
    #[inline]
    pub fn write_sync_hi(&mut self, cpu: usize, val: u8) -> Option<(usize, u32)> {
        self.write_sync16(cpu, u16::from(val) << 8)
    }

    /// Writes `IPCFIFOCNT` on `cpu`, invoking `on_irq(cpu, irq)` as needed.
    #[inline]
    pub fn write_fifo_cnt<F>(&mut self, cpu: usize, val: u16, mut on_irq: F)
    where
        F: FnMut(usize, u32),
    {
        let (cnt, send, recv) = if cpu == 0 {
            (&mut self.fifo_cnt9, &mut self.fifo9, &self.fifo7)
        } else {
            (&mut self.fifo_cnt7, &mut self.fifo7, &self.fifo9)
        };
        if (val & 0x0008) != 0 {
            send.clear();
        }
        if (val & 0x0004) != 0 && (*cnt & 0x0004) == 0 && send.is_empty() {
            on_irq(cpu, IRQ_IPC_SEND_DONE);
        }
        if (val & 0x0400) != 0 && (*cnt & 0x0400) == 0 && !recv.is_empty() {
            on_irq(cpu, IRQ_IPC_RECV);
        }
        if (val & 0x4000) != 0 {
            *cnt &= !0x4000;
        }
        *cnt = (val & 0x8404) | (*cnt & 0x4000);
    }

    /// Writes `IPCFIFOSEND` (`0x04000188`) on `cpu`, returning an optional IRQ for the peer CPU.
    #[inline]
    pub fn send(&mut self, cpu: usize, val: u32) -> Option<(usize, u32)> {
        if cpu == 0 {
            if (self.fifo_cnt9 & 0x8000) != 0 {
                if self.fifo9.is_full() {
                    self.fifo_cnt9 |= 0x4000;
                } else {
                    let was_empty = self.fifo9.is_empty();
                    self.fifo9.write(val);
                    if (self.fifo_cnt7 & 0x0400) != 0 && was_empty {
                        return Some((1, IRQ_IPC_RECV));
                    }
                }
            }
        } else if (self.fifo_cnt7 & 0x8000) != 0 {
            if self.fifo7.is_full() {
                self.fifo_cnt7 |= 0x4000;
            } else {
                let was_empty = self.fifo7.is_empty();
                self.fifo7.write(val);
                if (self.fifo_cnt9 & 0x0400) != 0 && was_empty {
                    return Some((0, IRQ_IPC_RECV));
                }
            }
        }
        None
    }

    /// Reads `IPCFIFORECV` (`0x04100000`) on `cpu`, returning `(word, optional_peer_irq)`.
    #[inline]
    pub fn recv(&mut self, cpu: usize) -> (u32, Option<(usize, u32)>) {
        if cpu == 0 {
            if (self.fifo_cnt9 & 0x8000) != 0 {
                if self.fifo7.is_empty() {
                    self.fifo_cnt9 |= 0x4000;
                    (self.fifo7.peek(), None)
                } else {
                    let ret = self.fifo7.read();
                    let irq = if self.fifo7.is_empty() && (self.fifo_cnt7 & 0x0004) != 0 {
                        Some((1, IRQ_IPC_SEND_DONE))
                    } else {
                        None
                    };
                    (ret, irq)
                }
            } else {
                (self.fifo7.peek(), None)
            }
        } else if (self.fifo_cnt7 & 0x8000) != 0 {
            if self.fifo9.is_empty() {
                self.fifo_cnt7 |= 0x4000;
                (self.fifo9.peek(), None)
            } else {
                let ret = self.fifo9.read();
                let irq = if self.fifo9.is_empty() && (self.fifo_cnt9 & 0x0004) != 0 {
                    Some((0, IRQ_IPC_SEND_DONE))
                } else {
                    None
                };
                (ret, irq)
            }
        } else {
            (self.fifo9.peek(), None)
        }
    }
}
