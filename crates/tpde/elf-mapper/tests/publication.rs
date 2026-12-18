// SPDX-FileCopyrightText: 2025 Contributors to TPDE <https://tpde.org>
// SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
#![cfg(all(target_arch = "aarch64", target_os = "linux"))]

#[path = "common/publication.rs"]
mod publication;

#[test]
fn republished_pages_execute_the_new_constants() {
    // Drop each bump arena between batches. Keep this in its own test
    // binary so another mapper cannot retain a live image in the chunk.
    for _ in 0..32 {
        let (functions, calls, reuses) = publication::native_publication_rounds(128);
        assert_eq!((functions, calls), (512, 1536));
        assert!(reuses > 0);
    }
}
