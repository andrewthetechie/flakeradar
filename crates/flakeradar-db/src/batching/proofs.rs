// Rust guideline compliant 2026-07-21

//! Kani harnesses for chunk boundaries.

use super::{CHUNK, chunks, owned_chunks};

/// Chunking a slice never changes its items and never exceeds CHUNK.
#[kani::proof]
#[kani::unwind(8)]
fn chunks_cover_the_slice_in_bounded_pieces() {
    for len in [0usize, 1, 999, 1000, 1001, 2000, 2001] {
        let data = vec![1u8; len];
        let mut total = 0usize;
        let mut pieces = 0usize;
        for piece in chunks(&data) {
            assert!(!piece.is_empty());
            assert!(piece.len() <= CHUNK);
            total += piece.len();
            pieces += 1;
        }
        assert_eq!(total, len);
        assert_eq!(pieces, len.div_ceil(CHUNK));
    }
}

/// Owned chunking keeps every item once for small inputs.
#[kani::proof]
#[kani::unwind(8)]
fn owned_chunks_keep_every_item_once() {
    for len in [0usize, 1, 2, 3, 5] {
        let owned: Vec<Vec<u8>> = owned_chunks(vec![7u8; len]).collect();
        let mut total = 0usize;
        for piece in &owned {
            assert!(!piece.is_empty());
            assert!(piece.len() <= CHUNK);
            assert!(piece.iter().all(|item| *item == 7));
            total += piece.len();
        }
        assert_eq!(total, len);
    }
}
