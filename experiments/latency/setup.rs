use crate::{
    math::*,
    prepared::Window,
    search::{Diagnostics, Search},
};
use std::collections::HashMap;

pub fn search(target: Point, count: usize, dp: u32, seed: u64, g: &Window) -> Search {
    let q = Window::new(target);
    let mut rng = Rng(seed);
    let mut pairs: Vec<_> = (0..count + 128)
        .map(|_| (rng.scalar(N), rng.scalar(N)))
        .collect();
    let mut points = g.pairs(&q, &pairs);
    for (pair, point) in pairs.iter_mut().zip(points.iter_mut()) {
        while point.infinity {
            *pair = (rng.scalar(N), rng.scalar(N));
            *point = g.pairs(&q, &[*pair])[0];
        }
    }
    let table = points[..128]
        .iter()
        .zip(&pairs[..128])
        .map(|(&p, &(a, b))| Walk::new(p, a, b))
        .collect();
    let walks = points[128..]
        .iter()
        .zip(&pairs[128..])
        .map(|(&p, &(a, b))| canonical_walk(Walk::new(p, a, b), N))
        .collect();
    Search {
        version: 2,
        label: "latency experiment".into(),
        target,
        generator: G,
        order: N,
        curve_b: CURVE_B,
        walks,
        table,
        points: HashMap::new(),
        rng,
        dp_bits: dp,
        operations: 0,
        elapsed: 0.,
        diagnostics: Diagnostics::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fast_setup_preserves_original_seeded_walks_and_equations() {
        let target = G.times(1234567);
        let g = Window::new(G);
        let fast = search(target, 32, DP_BITS, 99, &g);
        let production = Search::new_prepared(
            "latency experiment".into(),
            target,
            G,
            N,
            CURVE_B,
            32,
            DP_BITS,
            99,
        );
        let slow = Search::new(
            "latency experiment".into(),
            target,
            G,
            N,
            CURVE_B,
            32,
            DP_BITS,
            99,
        );
        assert_eq!(
            bincode::serialize(&fast).unwrap(),
            bincode::serialize(&slow).unwrap()
        );
        assert_eq!(
            bincode::serialize(&production).unwrap(),
            bincode::serialize(&slow).unwrap()
        );
    }
}
