//! The structure TIFF, Exif and most cameras' raw files share: directories of
//! tagged values, in either byte order. Nothing here trusts an offset or a
//! count to stay inside the file.

#[derive(Clone, Copy)]
pub struct Tags<'a> {
    pub bytes: &'a [u8],
    pub big_endian: bool,
    /// BigTIFF, whose offsets are 8 bytes.
    wide: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct Entry {
    pub tag: u16,
    pub kind: u16,
    pub count: usize,
    /// Where its values are.
    pub at: usize,
    /// Where the entry itself is.
    pub itself: usize,
}

impl Entry {
    /// Bytes per value.
    pub fn each(&self) -> usize {
        match self.kind {
            1 | 2 | 6 | 7 => 1,
            3 | 8 => 2,
            4 | 9 | 11 | 13 => 4,
            5 | 10 | 12 | 16 | 17 | 18 => 8,
            _ => 0,
        }
    }

    pub fn size(&self) -> usize {
        self.count.saturating_mul(self.each())
    }
}

/// One directory of a file.
pub struct Directory<'a> {
    pub tags: Tags<'a>,
    pub entries: Vec<Entry>,
    /// Where the next one starts, 0 for none.
    pub next: usize,
    /// Whether the file is over before all of its entries are.
    pub cut: bool,
}

impl<'a> Tags<'a> {
    /// The tags, and where the first directory is.
    pub fn new(bytes: &'a [u8]) -> Option<(Tags<'a>, usize)> {
        let (big_endian, wide) = match bytes.get(..4)? {
            [b'I', b'I', 42, 0] => (false, false),
            [b'M', b'M', 0, 42] => (true, false),
            [b'I', b'I', 43, 0] => (false, true),
            [b'M', b'M', 0, 43] => (true, true),
            // JPEG XR.
            [b'I', b'I', 0xbc, 1] => (false, false),
            // Panasonic and Olympus put their own number there.
            [b'I', b'I', b'U', 0] | [b'I', b'I', b'R', b'O' | b'S'] => (false, false),
            [b'M', b'M', b'O', b'R'] => (true, false),
            _ => return None,
        };
        let tags = Tags {
            bytes,
            big_endian,
            wide,
        };
        let first = if wide {
            tags.u64(8)? as usize
        } else {
            tags.u32(4)? as usize
        };
        Some((tags, first))
    }

    fn array<const N: usize>(&self, at: usize) -> Option<[u8; N]> {
        self.bytes.get(at..at.checked_add(N)?)?.try_into().ok()
    }

    pub fn u16(&self, at: usize) -> Option<u16> {
        let b = self.array(at)?;
        Some(if self.big_endian {
            u16::from_be_bytes(b)
        } else {
            u16::from_le_bytes(b)
        })
    }

    pub fn u32(&self, at: usize) -> Option<u32> {
        let b = self.array(at)?;
        Some(if self.big_endian {
            u32::from_be_bytes(b)
        } else {
            u32::from_le_bytes(b)
        })
    }

    pub fn u64(&self, at: usize) -> Option<u64> {
        let b = self.array(at)?;
        Some(if self.big_endian {
            u64::from_be_bytes(b)
        } else {
            u64::from_le_bytes(b)
        })
    }

    pub fn directory(&self, at: usize) -> Directory<'a> {
        let (count, first, each) = if self.wide {
            (self.u64(at).unwrap_or(0) as usize, at.saturating_add(8), 20)
        } else {
            (self.u16(at).unwrap_or(0).into(), at.saturating_add(2), 12)
        };
        let entries: Vec<Entry> = (0..count)
            .map_while(|i| self.entry(first.checked_add(i.checked_mul(each)?)?))
            .collect();
        let end = first.saturating_add(entries.len() * each);
        let cut = entries.len() < count;
        let next = if cut {
            0
        } else if self.wide {
            self.u64(end).unwrap_or(0) as usize
        } else {
            self.u32(end).unwrap_or(0) as usize
        };
        Directory {
            tags: *self,
            entries,
            next,
            cut,
        }
    }

    /// The chain of directories from `first` on. One that leads back into
    /// itself ends there, and so does one with more entries than there is
    /// room for, as they would have to share it.
    pub fn directories(&self, first: usize) -> Vec<Directory<'a>> {
        let (mut all, mut seen, mut at) = (Vec::new(), Vec::new(), first);
        let mut room = self.bytes.len() / if self.wide { 20 } else { 12 };
        while at != 0 && at < self.bytes.len() && !seen.contains(&at) && all.len() < 4096 {
            seen.push(at);
            let directory = self.directory(at);
            at = directory.next;
            if directory.entries.is_empty() || directory.entries.len() > room {
                break;
            }
            room -= directory.entries.len();
            all.push(directory);
        }
        all
    }

    fn entry(&self, itself: usize) -> Option<Entry> {
        // All of it has to be there, for writing to one to be safe too.
        self.bytes
            .get(itself..itself.checked_add(if self.wide { 20 } else { 12 })?)?;
        let (tag, kind) = (self.u16(itself)?, self.u16(itself + 2)?);
        let (count, inside, room) = if self.wide {
            (self.u64(itself + 4)? as usize, itself + 12, 8)
        } else {
            (self.u32(itself + 4)? as usize, itself + 8, 4)
        };
        let mut entry = Entry {
            tag,
            kind,
            count,
            at: inside,
            itself,
        };
        if entry.size() > room {
            entry.at = if self.wide {
                self.u64(inside)? as usize
            } else {
                self.u32(inside)? as usize
            };
        }
        Some(entry)
    }

    pub fn raw(&self, e: &Entry) -> Option<&'a [u8]> {
        self.bytes.get(e.at..e.at.checked_add(e.size())?)
    }

    /// Value `i` as a whole number.
    pub fn whole(&self, e: &Entry, i: usize) -> Option<u64> {
        if i >= e.count {
            return None;
        }
        let at = e.at.checked_add(i.checked_mul(e.each())?)?;
        match e.kind {
            1 | 7 => self.bytes.get(at).map(|&b| b.into()),
            3 => self.u16(at).map(Into::into),
            4 | 13 => self.u32(at).map(Into::into),
            16 | 18 => self.u64(at),
            _ => None,
        }
    }

    /// Value `i` as a number of any kind.
    pub fn number(&self, e: &Entry, i: usize) -> Option<f64> {
        if i >= e.count {
            return None;
        }
        let at = e.at.checked_add(i.checked_mul(e.each())?)?;
        match e.kind {
            5 | 10 => {
                let (a, b) = (self.u32(at)?, self.u32(at + 4)?);
                let signed = |v: u32| {
                    if e.kind == 10 {
                        f64::from(v as i32)
                    } else {
                        f64::from(v)
                    }
                };
                (b != 0).then(|| signed(a) / signed(b))
            }
            6 => self.bytes.get(at).map(|&b| f64::from(b as i8)),
            8 => self.u16(at).map(|v| f64::from(v as i16)),
            9 => self.u32(at).map(|v| f64::from(v as i32)),
            11 => self.u32(at).map(|v| f64::from(f32::from_bits(v))),
            12 => self.u64(at).map(f64::from_bits),
            _ => self.whole(e, i).map(|v| v as f64),
        }
    }

    pub fn text(&self, e: &Entry) -> Option<String> {
        if e.kind != 2 {
            return None;
        }
        let bytes = self.raw(e)?.split(|&b| b == 0).next()?;
        let text = String::from_utf8_lossy(bytes).trim().to_string();
        (!text.is_empty()).then_some(text)
    }
}

impl<'a> Directory<'a> {
    pub fn find(&self, tag: u16) -> Option<&Entry> {
        self.entries.iter().find(|e| e.tag == tag)
    }

    pub fn whole(&self, tag: u16) -> Option<u64> {
        self.tags.whole(self.find(tag)?, 0)
    }

    pub fn whole_or(&self, tag: u16, default: u64) -> u64 {
        self.whole(tag).unwrap_or(default)
    }

    /// Every value, unless there are more than the file has room for.
    pub fn wholes(&self, tag: u16) -> Vec<u64> {
        let Some(e) = self.find(tag).filter(|e| self.tags.raw(e).is_some()) else {
            return Vec::new();
        };
        (0..e.count).map_while(|i| self.tags.whole(e, i)).collect()
    }

    pub fn raw(&self, tag: u16) -> Option<&'a [u8]> {
        self.tags.raw(self.find(tag)?)
    }

    pub fn text(&self, tag: u16) -> Option<String> {
        self.tags.text(self.find(tag)?)
    }

    /// The directory a tag points at.
    pub fn inner(&self, tag: u16) -> Option<Directory<'a>> {
        let directory = self.tags.directory(self.whole(tag)? as usize);
        (!directory.entries.is_empty()).then_some(directory)
    }
}
