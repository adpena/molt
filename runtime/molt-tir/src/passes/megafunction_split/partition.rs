/// Pack complete statements against a target and a 2x hard source-op limit.
/// A single statement longer than the limit becomes a chunk of its own.
/// `statements` supplies increasing, nonzero boundaries below `op_count`;
/// `is_forbidden` owns control and cleanup admission for a proposed chunk.
pub(super) fn split_boundaries(
    op_count: usize,
    target: usize,
    statements: impl Iterator<Item = usize>,
    mut is_forbidden: impl FnMut(usize, usize) -> bool,
) -> Option<Vec<usize>> {
    if target == 0 {
        return None;
    }
    let hard_limit = target.saturating_mul(2);
    let mut boundaries = vec![0];
    let mut start = 0;
    let mut pending = Vec::new();
    let mut unchecked = 0;
    for end in statements.chain(std::iter::once(op_count)) {
        // Inspect candidates only when extending a complete statement would
        // cross the target. Checking every preceding line repeatedly scans
        // control/live-in facts and turns straight-line planning quadratic in
        // the chunk budget. The latest legal cut packs the current chunk.
        while end - start > target {
            let mut candidate = None;
            while unchecked > 0 {
                unchecked -= 1;
                let boundary = pending[unchecked];
                if !is_forbidden(boundary, start) {
                    candidate = Some((unchecked, boundary));
                    break;
                }
            }
            let Some((index, boundary)) = candidate else {
                break;
            };
            boundaries.push(boundary);
            start = boundary;
            // A previously forbidden later candidate may become safe with a
            // new chunk's input environment. Retain and revalidate it.
            pending.drain(..=index);
            unchecked = pending.len();
        }
        if end - start > hard_limit {
            // A rejected candidate inside the range means control forbids the
            // cuts that would bound this chunk; refuse before rescanning.
            if !pending.is_empty() || (start == 0 && end == op_count) {
                return None;
            }
            // No statement boundary lies inside: one indivisible statement
            // longer than the limit. It becomes a chunk of its own, so every
            // other chunk stays bounded, instead of keeping the whole body.
            if end == op_count {
                boundaries.push(end);
                break;
            }
            if is_forbidden(end, start) {
                return None;
            }
            boundaries.push(end);
            start = end;
            continue;
        }
        if end == op_count {
            boundaries.push(end);
            break;
        }
        if end - start >= target {
            if !is_forbidden(end, start) {
                boundaries.push(end);
                start = end;
                pending.clear();
                unchecked = 0;
            } else {
                // Already rejected for this start; only reconsider after
                // choosing an earlier cut changes the input environment.
                pending.push(end);
            }
        } else {
            pending.push(end);
            unchecked = pending.len();
        }
    }
    (boundaries.len() > 2).then_some(boundaries)
}

#[cfg(test)]
mod tests {
    use super::split_boundaries;

    #[test]
    fn terminal_statement_is_budgeted_before_committing_the_previous_cut() {
        assert_eq!(
            split_boundaries(18, 3, [3, 5, 7, 9, 11, 13].into_iter(), |_, _| false),
            Some(vec![0, 3, 5, 7, 9, 11, 13, 18])
        );
    }

    #[test]
    fn straight_line_admission_cost_tracks_chunks_not_statement_prefixes() {
        let mut admissions = 0;
        let boundaries = split_boundaries(100_000, 2_000, 1..100_000, |_, _| {
            admissions += 1;
            false
        })
        .unwrap();
        assert_eq!(boundaries, (0..=100_000).step_by(2_000).collect::<Vec<_>>());
        assert_eq!(admissions, 49);
    }

    #[test]
    fn pending_candidates_are_revalidated_for_the_changed_chunk_start() {
        let mut queried = Vec::new();
        let boundaries = split_boundaries(11, 4, [2, 3, 6, 7].into_iter(), |end, start| {
            queried.push((end, start));
            matches!((end, start), (3, 0) | (6, 2) | (7, 2))
        });
        assert_eq!(boundaries, Some(vec![0, 2, 3, 7, 11]));
        assert!(queried.contains(&(3, 0)));
        assert!(queried.contains(&(3, 2)));
    }

    #[test]
    fn an_oversized_statement_is_isolated_and_every_other_chunk_stays_bounded() {
        // Statements [6, 20) and [24, 40) exceed the limit of 6 ops.
        let statements = [2, 4, 6, 20, 22, 24];
        let boundaries = split_boundaries(40, 3, statements.into_iter(), |_, _| false).unwrap();
        assert_eq!(boundaries, vec![0, 2, 4, 6, 20, 22, 24, 40]);
        for chunk in boundaries.windows(2) {
            let oversized = (chunk[0], chunk[1]) == (6, 20) || (chunk[0], chunk[1]) == (24, 40);
            assert!(oversized || chunk[1] - chunk[0] <= 6, "{chunk:?}");
        }
        // Control that forbids closing the oversized statement keeps it whole.
        assert!(split_boundaries(40, 3, statements.into_iter(), |end, _| end == 20).is_none());
    }

    #[test]
    fn indivisible_regions_and_invalid_budgets_refuse() {
        // One statement is the whole body: nothing to split.
        assert!(split_boundaries(10, 3, std::iter::empty(), |_, _| false).is_none());
        // Rejected candidates inside an over-limit range refuse early.
        assert!(split_boundaries(10, 3, 1..10, |_, _| true).is_none());
        assert!(split_boundaries(10, 0, 1..10, |_, _| false).is_none());
        assert!(split_boundaries(10, usize::MAX, 1..10, |_, _| false).is_none());
    }

    #[test]
    fn rejected_candidates_are_not_repeated_for_an_unchanged_start() {
        let mut admissions = 0;
        assert!(
            split_boundaries(100_000, 2_000, 1..100_000, |_, _| {
                admissions += 1;
                true
            })
            .is_none()
        );
        assert_eq!(admissions, 4_000);
    }
}
