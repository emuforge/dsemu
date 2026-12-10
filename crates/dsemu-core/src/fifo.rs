//! Fixed-capacity ring FIFO matching the Nintendo DS hardware FIFOs
//! (IPC FIFOs and 3D geometry command FIFO).

/// A fixed-capacity FIFO ring buffer with sticky last-read semantics on underflow.
#[derive(Clone, Debug)]
pub struct Fifo<T: Copy + Default, const N: usize> {
    pub(crate) entries: [T; N],
    pub(crate) occupied: u32,
    pub(crate) read_pos: u32,
    pub(crate) write_pos: u32,
}

impl<T: Copy + Default, const N: usize> Default for Fifo<T, N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: Copy + Default, const N: usize> Fifo<T, N> {
    /// Creates an empty FIFO.
    #[must_use]
    pub fn new() -> Self {
        Self { entries: [T::default(); N], occupied: 0, read_pos: 0, write_pos: 0 }
    }

    /// Clears the FIFO back to empty.
    pub fn clear(&mut self) {
        self.occupied = 0;
        self.read_pos = 0;
        self.write_pos = 0;
        if N > 0 {
            self.entries[0] = T::default();
        }
    }

    /// Pushes one entry if space is available; silently drops writes when full.
    #[inline]
    pub fn write(&mut self, val: T) {
        if self.is_full() {
            return;
        }
        self.entries[self.write_pos as usize] = val;
        self.write_pos += 1;
        if self.write_pos as usize >= N {
            self.write_pos = 0;
        }
        self.occupied += 1;
    }

    /// Pops and returns the oldest entry, or the last read entry when empty.
    #[inline]
    pub fn read(&mut self) -> T {
        if self.is_empty() {
            let prev = if self.read_pos == 0 { N - 1 } else { (self.read_pos - 1) as usize };
            return self.entries[prev];
        }
        let ret = self.entries[self.read_pos as usize];
        self.read_pos += 1;
        if self.read_pos as usize >= N {
            self.read_pos = 0;
        }
        self.occupied -= 1;
        ret
    }

    /// Returns the front entry without popping it.
    #[inline]
    #[must_use]
    pub fn peek(&self) -> T {
        self.entries[self.read_pos as usize]
    }

    /// Returns the entry at `offset` from the front without popping.
    #[inline]
    #[must_use]
    pub fn peek_at(&self, offset: u32) -> T {
        let mut pos = self.read_pos as usize + offset as usize;
        if pos >= N {
            pos -= N;
        }
        self.entries[pos]
    }

    /// Number of occupied entries.
    #[inline]
    #[must_use]
    pub fn level(&self) -> u32 {
        self.occupied
    }

    /// Whether the FIFO is empty.
    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.occupied == 0
    }

    /// Whether the FIFO is full.
    #[inline]
    #[must_use]
    pub fn is_full(&self) -> bool {
        self.occupied as usize >= N
    }

    /// Whether `num` additional entries fit.
    #[inline]
    #[must_use]
    pub fn can_fit(&self, num: u32) -> bool {
        (self.occupied + num) as usize <= N
    }

    /// Raw snapshot accessors for savestate serialization.
    #[must_use]
    pub fn snapshot(&self) -> (&[T; N], u32, u32, u32) {
        (&self.entries, self.occupied, self.read_pos, self.write_pos)
    }

    /// Restores raw snapshot state for savestate loading.
    pub fn restore(&mut self, entries: [T; N], occupied: u32, read_pos: u32, write_pos: u32) {
        self.entries = entries;
        self.occupied = occupied.min(N as u32);
        self.read_pos = read_pos % (N as u32);
        self.write_pos = write_pos % (N as u32);
    }
}
