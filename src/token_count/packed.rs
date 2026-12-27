//! Experimental ordinary-text BPE. The rank bytes stay in the executable;
//! only the splitter and per-piece merge state need writable memory.

use super::TokenTable;
use fancy_regex::Regex;
use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::sync::LazyLock;

// cl100k_base in tiktoken-rs 0.12.1 (MIT) does not export its pattern.
const CL_PATTERN: &str = r"'(?i:[sdmt]|ll|ve|re)|[^\r\n\p{L}\p{N}]?+\p{L}++|\p{N}{1,3}+| ?[^\s\p{L}\p{N}]++[\r\n]*+|\s++$|\s*[\r\n]|\s+(?!\S)|\s";
const ABSENT: u32 = u32::MAX;
const SMALL: usize = 96;

pub(super) struct Counter {
    data: &'static [u8],
    shift: u32,
    splitter: Regex,
}

pub(super) fn counter(table: TokenTable) -> &'static Counter {
    static O200K: LazyLock<Counter> = LazyLock::new(|| Counter {
        data: include_bytes!(concat!(env!("OUT_DIR"), "/o200k.bin")),
        shift: 32 - 18,
        splitter: Regex::new(tiktoken_rs::O200K_BASE_PAT_STR).expect("O200k pattern"),
    });
    static CL100K: LazyLock<Counter> = LazyLock::new(|| Counter {
        data: include_bytes!(concat!(env!("OUT_DIR"), "/cl100k.bin")),
        shift: 32 - 17,
        splitter: Regex::new(CL_PATTERN).expect("Cl100k pattern"),
    });
    match table {
        TokenTable::O200k => &O200K,
        TokenTable::Cl100k => &CL100K,
    }
}

impl Counter {
    fn word(&self, offset: usize) -> u32 {
        u32::from_le_bytes(
            self.data[offset..offset + 4]
                .try_into()
                .expect("packed word"),
        )
    }

    fn rank(&self, key: &[u8]) -> u32 {
        if key.len() > 128 {
            return ABSENT;
        }
        let hash = key.iter().fold(2_166_136_261_u32, |hash, byte| {
            (hash ^ u32::from(*byte)).wrapping_mul(16_777_619)
        });
        let index = ((hash >> self.shift) as usize) * 4;
        let mut offset = self.word(index) as usize;
        let end = self.word(index + 4) as usize;
        while offset < end {
            let header = self.word(offset);
            let len = (header & 255) as usize;
            offset += 4;
            if len == key.len() && &self.data[offset..offset + len] == key {
                return header >> 8;
            }
            offset += len;
        }
        ABSENT
    }

    pub(super) fn count_ordinary(&self, text: &str) -> usize {
        let mut count = 0;
        for result in self.splitter.find_iter(text) {
            let Ok(piece) = result else {
                // Preserve the conservative byte bound even on a regex limit.
                return text.len();
            };
            let bytes = piece.as_str().as_bytes();
            count += if bytes.len() <= 1 || self.rank(bytes) != ABSENT {
                1
            } else if bytes.len() <= SMALL {
                self.small(bytes)
            } else {
                self.large(bytes)
            };
        }
        count
    }

    // Each boundary holds the rank of merging its token with the next.
    // Keep the first minimum on ties. Only two ranks change per merge.
    fn small(&self, bytes: &[u8]) -> usize {
        let mut parts = [(0, ABSENT); SMALL + 1];
        let mut count = bytes.len();
        for (i, pair) in bytes.windows(2).enumerate() {
            parts[i] = (i, self.rank(pair));
        }
        parts[count - 1].0 = count - 1;
        parts[count].0 = count;
        loop {
            let mut best = (ABSENT, 0);
            for (i, &(_, rank)) in parts[..count - 1].iter().enumerate() {
                if rank < best.0 {
                    best = (rank, i);
                }
            }
            if best.0 == ABSENT {
                return count;
            }
            let i = best.1;
            parts.copy_within(i + 2..=count, i + 1);
            count -= 1;
            if i > 0 {
                parts[i - 1].1 = self.rank(&bytes[parts[i - 1].0..parts[i + 1].0]);
            }
            parts[i].1 = if i + 1 < count {
                self.rank(&bytes[parts[i].0..parts[i + 2].0])
            } else {
                ABSENT
            };
        }
    }

    // Avoid quadratic shifting for long runs. Each live position has a
    // previous and next boundary; len is the terminal boundary. A live pair
    // can only grow and each rank denotes unique bytes, so the current rank
    // at its left position suffices to reject stale queue entries.
    fn large(&self, bytes: &[u8]) -> usize {
        struct Link {
            prev: usize,
            next: usize,
            rank: u32,
        }
        let len = bytes.len();
        let mut links: Vec<_> = (0..=len)
            .map(|i| Link {
                prev: i.saturating_sub(1),
                next: i + 1,
                rank: ABSENT,
            })
            .collect();
        let mut queue = BinaryHeap::with_capacity(len);
        let update = |queue: &mut BinaryHeap<_>, links: &mut [Link], left, end| {
            let rank = if end <= len {
                self.rank(&bytes[left..end])
            } else {
                ABSENT
            };
            links[left].rank = rank;
            if rank != ABSENT {
                queue.push(Reverse((rank, left)));
            }
        };
        for i in 0..len - 1 {
            update(&mut queue, &mut links, i, i + 2);
        }
        let mut count = len;
        while let Some(Reverse((rank, left))) = queue.pop() {
            if links[left].rank != rank {
                continue;
            }
            let prev = links[left].prev;
            let removed = links[left].next;
            let end = links[removed].next;
            links[left].next = end;
            links[end].prev = left;
            links[removed].rank = ABSENT;
            count -= 1;
            if left > 0 {
                update(&mut queue, &mut links, prev, end);
            }
            let next = links[end].next;
            update(&mut queue, &mut links, left, next);
        }
        count
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_ranks_and_ordinary_counts_match_reference() {
        for (table, reference, size) in [
            (
                TokenTable::O200k,
                tiktoken_rs::o200k_base_singleton(),
                199_998,
            ),
            (
                TokenTable::Cl100k,
                tiktoken_rs::cl100k_base_singleton(),
                100_256,
            ),
        ] {
            let packed = counter(table);
            for rank in 0..size {
                let mut key = reference.decode_bytes(&[rank]).unwrap();
                assert_eq!(packed.rank(&key), rank);
                if let Ok(s) = std::str::from_utf8(&key) {
                    assert_eq!(packed.count_ordinary(s), reference.count_ordinary(s));
                }
                key.extend([0, 255]);
                assert_eq!(packed.rank(&key), ABSENT);
            }
        }
    }

    #[test]
    fn concurrent_counts_match_across_merge_boundary() {
        std::thread::scope(|scope| {
            for i in 0..8 {
                scope.spawn(move || {
                    let (table, reference) = if i % 2 == 0 {
                        (TokenTable::O200k, tiktoken_rs::o200k_base_singleton())
                    } else {
                        (TokenTable::Cl100k, tiktoken_rs::cl100k_base_singleton())
                    };
                    let packed = counter(table);
                    for piece in ["a", "abc", "  ", "🦀", "\r\n", "工具", "<|endoftext|>"] {
                        for len in [0, 1, 95, 96, 97, 100, 128, 4096] {
                            let s = piece.repeat(len);
                            assert_eq!(packed.count_ordinary(&s), reference.count_ordinary(&s));
                        }
                    }
                });
            }
        });
    }
}
