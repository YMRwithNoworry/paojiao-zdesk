//! Small fork-join helpers for read-only catalog scans.
use std::ops::Range;

/// Worker threads for one query: the machine's cores, at most eight.
pub(super) fn workers() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get()).clamp(1, 8)
}

/// Maps every item on scoped threads, preserving order.
pub(super) fn map<T: Sync, R: Send>(items: &[T], f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let threads = workers().min(items.len());
    if threads <= 1 {
        return items.iter().map(&f).collect();
    }
    let per = items.len().div_ceil(threads);
    std::thread::scope(|scope| {
        let handles: Vec<_> = items
            .chunks(per)
            .map(|chunk| {
                let f = &f;
                scope.spawn(move || chunk.iter().map(f).collect::<Vec<_>>())
            })
            .collect();
        handles
            .into_iter()
            .flat_map(|h| h.join().unwrap_or_else(|e| std::panic::resume_unwind(e)))
            .collect()
    })
}

/// Splits `rows` into contiguous ranges for `map`. Small catalogs stay on the
/// calling thread, where spawning would cost more than the scan.
pub(super) fn ranges(rows: Range<usize>, minimum: usize) -> Vec<Range<usize>> {
    let len = rows.len();
    let parts = if len < minimum { 1 } else { workers() };
    let per = len.div_ceil(parts.max(1)).max(1);
    (0..parts)
        .map(|i| rows.start + i * per..(rows.start + (i + 1) * per).min(rows.end))
        .filter(|r| !r.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn ranges_cover_every_row_once() {
        for (start, end, min) in [(1, 2, 10), (1, 1_000_001, 10), (5, 5, 1), (1, 17, 1)] {
            let parts = super::ranges(start..end, min);
            let mut next = start;
            for r in &parts { assert_eq!(r.start, next); next = r.end; }
            assert_eq!(next, end.max(start));
        }
        assert_eq!(super::map(&[1, 2, 3, 4, 5, 6, 7, 8, 9], |v| v * 2), [2, 4, 6, 8, 10, 12, 14, 16, 18]);
    }
}
