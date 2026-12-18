// SPDX-FileCopyrightText: 2025 Contributors to TPDE <https://tpde.org>
// SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception

use tpde_assembler::{Architecture, AssemblerElf, SectionKind, SymBinding};

/// Reuse the same executable pages with different constants. Fetching even
/// one instruction from the previous image can change the sum.
pub fn native_publication_rounds(rounds: usize) -> (usize, usize, usize) {
    use tpde_elf_mapper::ElfMapper;
    const PAGES: usize = 4;
    const INPUTS: [(u64, u64); 3] = [(1, 2), (u64::MAX, 7), (0x5555_aaaa, 0x1234)];
    let context = mcx::MemoryContext::new_bump("mapper-native-publication");
    // SAFETY: this sysconf key has no pointer or ownership preconditions.
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as usize;
    assert!(page.is_power_of_two());
    let reg = |index| tpde_disarm::GReg::new(index).unwrap();
    let (r0, r1, r2, lr) = (reg(0), reg(1), reg(2), reg(30));
    let mut mapper = ElfMapper::new(context.mcx()).unwrap();
    let mut calls = 0;
    let mut functions = 0;
    let mut reuses = 0;
    let mut previous = None;
    for round in 0..rounds {
        let mut asm = AssemblerElf::new(context.mcx(), Architecture::Aarch64).unwrap();
        asm.get_default_section(SectionKind::EHFrame).unwrap();
        let text = asm.get_default_section(SectionKind::Text).unwrap();
        let mut symbols = Vec::new();
        for index in 0..PAGES {
            let name = format!("publication.{round}.{index}");
            let symbol = asm.sym_predef_func(name.as_bytes(), SymBinding::Global).unwrap();
            let section = asm.get_section_mut(text).unwrap();
            let target = index * page;
            let padding = vec![0u8; target - section.size() as usize];
            section.write(&padding[..]).unwrap();
            let constant = ((round * PAGES + index) & 0xffff) as u64;
            let words = [
                tpde_disarm::de64_MOVZx(r2.into(), constant),
                tpde_disarm::de64_ADDx(r0.into(), r0.into(), r1.into()),
                tpde_disarm::de64_ADDx(r0.into(), r0.into(), r2.into()),
                tpde_disarm::de64_RET(lr.into()),
            ];
            for word in words {
                assert_ne!(word, 0);
                section.write(&word).unwrap();
            }
            asm.sym_def(symbol, text, target as u64, 16).unwrap();
            symbols.push((symbol, constant));
            functions += 1;
        }
        // SAFETY: the EH section is empty and terminated; every body is a verified MOVZ/ADD/ADD/RET sequence with no imports.
        assert!(unsafe { mapper.map(&mut asm, |_| 0) }.unwrap());
        let base = mapper.get_mapped_range().unwrap().address();
        reuses += usize::from(previous == Some(base));
        previous = Some(base);
        for (symbol, constant) in symbols {
            let function = mapper.get_sym_addr(symbol).unwrap();
            for (a, b) in INPUTS {
                // SAFETY: the mapped body has the two-u64 ABI and only computes a + b + constant.
                let value = unsafe { function.call2_u64(a, b) };
                assert_eq!(
                    value,
                    a.wrapping_add(b).wrapping_add(constant),
                    "round {round} constant {constant:#x} at {base:#x}"
                );
                calls += 1;
            }
        }
    }
    mapper.reset();
    assert!(reuses >= 1, "no mapping address was reused across rounds");
    (functions, calls, reuses)
}
