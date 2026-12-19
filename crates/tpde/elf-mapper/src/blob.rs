// SPDX-FileCopyrightText: 2025 Contributors to TPDE <https://tpde.org>
// SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception

//! The relocatable image blob (`MapperImage::export`, `ElfMapper::import`): everything the relocation walk of
//! `MapperImage::relocate_zeroed` reads from the assembler, captured after a layout, so a later process of the same
//! binary can map the image again without the assembler. All integers are little-endian.
//!
//! ```text
//! header (104 bytes)
//!   0  magic "TPDEBLOB"          8  version u32          12 ELF machine u32
//!   16 page u64                  24 image size u64       32 code end u64
//!   40 EH frame offset u64       48 local symbol count   56 permission count
//!   64 symbol count              72 relocation count     80 chunk count
//!   88 name bytes                96 data bytes                (all u64)
//! permissions  count x (offset u64, flags u32, 0 u32)
//! symbols      count x (kind u32, name length u32, value u64), locals then globals (the walk's symbol index);
//!              kind: SYM_* | SYM_EAGER; value: the name's offset in the names pool (undefined), the absolute value,
//!              or the image offset (defined)
//! relocations  count x (image offset u64, kind u32, addend i32, symbol index u64), in the walk's order
//! chunks       count x (image offset u64, length u64): the initialized sections' bytes, data pool in this order
//! names        name bytes
//! data         chunk bytes
//! checksum     FNV-1a 64 of every byte before it
//! ```

use crate::image::{relocation_width, SymbolInfo};
use crate::Permission;
use tpde_assembler::{elf::*, Architecture};

pub(crate) const MAGIC: [u8; 8] = *b"TPDEBLOB";
pub(crate) const VERSION: u32 = 1;
pub(crate) const HEADER: usize = 104;
pub(crate) const PERM: usize = 16;
pub(crate) const SYM: usize = 16;
pub(crate) const RELOC: usize = 24;
pub(crate) const CHUNK: usize = 16;
/// Header offsets of the counts `MapperImage::export` patches in once known.
pub(crate) const COUNTS: usize = 56;

pub(crate) const SYM_INVALID: u32 = 0;
pub(crate) const SYM_WEAK: u32 = 1;
pub(crate) const SYM_STRONG: u32 = 2;
pub(crate) const SYM_ABSOLUTE: u32 = 3;
pub(crate) const SYM_OFFSET: u32 = 4;
/// A global defined in a section: resolved before the relocations, as the assembler walk does.
pub(crate) const SYM_EAGER: u32 = 0x100;

pub(crate) fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for &b in bytes {
        hash = (hash ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
}
fn u64_at(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap())
}
fn usize_at(bytes: &[u8], at: usize) -> Option<usize> {
    usize::try_from(u64_at(bytes, at)).ok()
}

/// A blob whose framing, checksum, layout constants and every table entry were checked by `parse`: its accessors
/// only read in-bounds records and yield in-bounds image ranges.
pub(crate) struct BlobView<'a> {
    pub machine: u16,
    pub architecture: Architecture,
    pub page: usize,
    pub size: usize,
    pub code_end: usize,
    pub eh_frame: usize,
    pub local_count: usize,
    perms: &'a [u8],
    syms: &'a [u8],
    relocs: &'a [u8],
    chunks: &'a [u8],
    names: &'a [u8],
    data: &'a [u8],
}

impl<'a> BlobView<'a> {
    /// `None` for anything not a well-formed blob of this version.
    pub fn parse(blob: &'a [u8]) -> Option<Self> {
        if blob.len() < HEADER + 8 || blob[..8] != MAGIC || u32_at(blob, 8) != VERSION {
            return None;
        }
        let body = blob.len() - 8;
        if fnv1a(&blob[..body]) != u64_at(blob, body) {
            return None;
        }
        let machine = u16::try_from(u32_at(blob, 12)).ok()?;
        let architecture = match machine {
            EM_AARCH64 => Architecture::Aarch64,
            EM_X86_64 => Architecture::X86_64,
            _ => return None,
        };
        let page = usize_at(blob, 16)?;
        let size = usize_at(blob, 24)?;
        let code_end = usize_at(blob, 32)?;
        let eh_frame = usize_at(blob, 40)?;
        let local_count = usize_at(blob, 48)?;
        let n_perm = usize_at(blob, 56)?;
        let n_sym = usize_at(blob, 64)?;
        let n_reloc = usize_at(blob, 72)?;
        let n_chunk = usize_at(blob, 80)?;
        let n_names = usize_at(blob, 88)?;
        let n_data = usize_at(blob, 96)?;
        if !page.is_power_of_two()
            || size == 0
            || size > isize::MAX as usize
            || code_end > size
            || eh_frame.checked_add(4)? > size
            || local_count > n_sym
            || n_sym.checked_mul(16)? > code_end
            || n_perm == 0
        {
            return None;
        }
        let mut at = HEADER;
        let mut take = |len: usize| -> Option<&'a [u8]> {
            let end = at.checked_add(len)?;
            let slice = blob[..body].get(at..end)?;
            at = end;
            Some(slice)
        };
        let view = Self {
            machine,
            architecture,
            page,
            size,
            code_end,
            eh_frame,
            local_count,
            perms: take(n_perm.checked_mul(PERM)?)?,
            syms: take(n_sym.checked_mul(SYM)?)?,
            relocs: take(n_reloc.checked_mul(RELOC)?)?,
            chunks: take(n_chunk.checked_mul(CHUNK)?)?,
            names: take(n_names)?,
            data: take(n_data)?,
        };
        if at != body {
            return None;
        }
        view.check().then_some(view)
    }

    fn check(&self) -> bool {
        // Permission windows: from 0, nondecreasing, page-aligned starts, the last one the image end with no access.
        let mut previous = 0;
        for i in 0..self.permission_count() {
            let p = self.permission(i);
            let last = i + 1 == self.permission_count();
            if p.offset < previous || (i == 0 && p.offset != 0) {
                return false;
            }
            if last {
                if p.offset != self.size || p.flags != 0 {
                    return false;
                }
            } else if p.offset % self.page != 0 {
                return false;
            }
            previous = p.offset;
        }
        for idx in 0..self.symbol_count() {
            let record = &self.syms[idx * SYM..][..SYM];
            let kind = u32_at(record, 0);
            let len = u32_at(record, 4) as usize;
            let value = u64_at(record, 8);
            if kind & !(SYM_EAGER | 0xff) != 0 {
                return false;
            }
            let fits = match kind & 0xff {
                SYM_WEAK | SYM_STRONG => usize::try_from(value)
                    .ok()
                    .and_then(|v| v.checked_add(len))
                    .is_some_and(|end| end <= self.names.len()),
                SYM_INVALID | SYM_ABSOLUTE | SYM_OFFSET => len == 0,
                _ => false,
            };
            if !fits {
                return false;
            }
        }
        for i in 0..self.relocs.len() / RELOC {
            let record = &self.relocs[i * RELOC..][..RELOC];
            let width = relocation_width(u32_at(record, 8), self.architecture);
            let in_image = usize::try_from(u64_at(record, 0))
                .ok()
                .and_then(|at| at.checked_add(width))
                .is_some_and(|end| end <= self.size);
            let symbol = usize::try_from(u64_at(record, 16)).is_ok_and(|s| s < self.symbol_count());
            if !in_image || !symbol {
                return false;
            }
        }
        let mut data = 0usize;
        for i in 0..self.chunks.len() / CHUNK {
            let (Some(offset), Some(len)) = (usize_at(self.chunks, i * CHUNK), usize_at(self.chunks, i * CHUNK + 8)) else {
                return false;
            };
            if offset.checked_add(len).is_none_or(|end| end > self.size) {
                return false;
            }
            match data.checked_add(len) {
                Some(next) => data = next,
                None => return false,
            }
        }
        data == self.data.len()
    }

    pub fn permission_count(&self) -> usize {
        self.perms.len() / PERM
    }
    pub fn permission(&self, i: usize) -> Permission {
        let record = &self.perms[i * PERM..][..PERM];
        Permission {
            // `parse` bounds every permission by the image size, itself a `usize`.
            offset: u64_at(record, 0) as usize,
            flags: u32_at(record, 8),
        }
    }
    pub fn symbol_count(&self) -> usize {
        self.syms.len() / SYM
    }
    pub fn eager(&self, idx: usize) -> bool {
        u32_at(self.syms, idx * SYM) & SYM_EAGER != 0
    }
    pub fn symbol(&self, idx: usize) -> SymbolInfo<'a> {
        let record = &self.syms[idx * SYM..][..SYM];
        let len = u32_at(record, 4) as usize;
        let value = u64_at(record, 8);
        match u32_at(record, 0) & 0xff {
            kind @ (SYM_WEAK | SYM_STRONG) => SymbolInfo::Undefined {
                name: &self.names[value as usize..value as usize + len],
                strong: kind == SYM_STRONG,
            },
            SYM_ABSOLUTE => SymbolInfo::Absolute(value as usize),
            SYM_OFFSET => SymbolInfo::Offset(value),
            _ => SymbolInfo::Invalid,
        }
    }
    /// `(image offset, kind, addend, symbol index)` in the walk's order.
    pub fn relocations(&self) -> impl Iterator<Item = (usize, u32, i32, usize)> + 'a {
        self.relocs.chunks_exact(RELOC).map(|r| {
            (u64_at(r, 0) as usize, u32_at(r, 8), u32_at(r, 12) as i32, u64_at(r, 16) as usize)
        })
    }
    /// `(image offset, bytes)` of each initialized section.
    pub fn chunks(&self) -> impl Iterator<Item = (usize, &'a [u8])> + 'a {
        let mut data = self.data;
        self.chunks.chunks_exact(CHUNK).map(move |c| {
            let (bytes, rest) = data.split_at(u64_at(c, 8) as usize);
            data = rest;
            (u64_at(c, 0) as usize, bytes)
        })
    }
}
