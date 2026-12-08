use crate::{
    math::*,
    prepared::{normalize, Projective},
};
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    io::{BufReader, BufWriter, Write},
    path::Path,
    time::Instant,
};

#[derive(Serialize, Deserialize)]
pub struct Bsgs {
    version: u32,
    p: u128,
    n: u128,
    g: Point,
    entries: Vec<(u64, u64)>,
}
impl Bsgs {
    pub fn build(bits: u32) -> Result<Self, String> {
        if BITS > 52 || !(8..=26).contains(&bits) {
            return Err("BSGS supports 36/52-bit curves and table bits 8..26".into());
        }
        let count = 1usize << bits;
        let mut entries = Vec::with_capacity(count);
        let mut next = Projective::from_point(G);
        for start in (0..count).step_by(4096) {
            let len = (count - start).min(4096);
            let mut batch = Vec::with_capacity(len);
            for _ in 0..len {
                batch.push(next);
                next = next.plus(G);
            }
            for (offset, p) in normalize(&batch).into_iter().enumerate() {
                entries.push((p.x as u64, (start + offset + 1) as u64));
            }
        }
        entries.sort_unstable_by_key(|&(x, _)| x);
        Ok(Self {
            version: 1,
            p: P,
            n: N,
            g: G,
            entries,
        })
    }
    pub fn bytes(&self) -> usize {
        self.entries.len() * 16
    }
    pub fn save(&self, path: &Path) -> Result<(), String> {
        let mut out = BufWriter::new(File::create(path).map_err(|e| e.to_string())?);
        bincode::serialize_into(&mut out, self).map_err(|e| e.to_string())?;
        out.flush().map_err(|e| e.to_string())
    }
    pub fn load(path: &Path) -> Result<Self, String> {
        let table: Self =
            bincode::deserialize_from(BufReader::new(File::open(path).map_err(|e| e.to_string())?))
                .map_err(|e| e.to_string())?;
        if table.version != 1
            || table.p != P
            || table.n != N
            || table.g != G
            || table.entries.is_empty()
            || BITS > 52
        {
            return Err("BSGS table curve/format mismatch".into());
        }
        if !table.entries.windows(2).all(|w| w[0].0 < w[1].0) {
            return Err("Unsorted or duplicate BSGS entries".into());
        }
        Ok(table)
    }
    pub fn solve(&self, target: Point, seconds: f64) -> Result<(Option<u128>, u64), String> {
        if !target.valid(CURVE_B) {
            return Err("Invalid target".into());
        }
        let count = self.entries.len() as u128;
        let stride = G.times(count);
        let negative = Point {
            x: stride.x,
            y: P - stride.y,
            infinity: false,
        };
        let bound = N.div_ceil(count) + 1;
        let start = Instant::now();
        let mut next = Projective::from_point(target);
        let mut steps = 0;
        for base in (0..bound as u64).step_by(1024) {
            if start.elapsed().as_secs_f64() >= seconds {
                return Ok((None, steps));
            }
            let len = (bound as u64 - base).min(1024);
            let mut batch = Vec::with_capacity(len as usize);
            for _ in 0..len {
                batch.push(next);
                next = next.plus(negative);
            }
            for (offset, point) in normalize(&batch).into_iter().enumerate() {
                steps += 1;
                let giant = ((base + offset as u64) as u128 * count) % N;
                if point.infinity {
                    if G.times(giant) == target {
                        return Ok((Some(giant), steps));
                    }
                } else if let Ok(index) = self
                    .entries
                    .binary_search_by_key(&(point.x as u64), |&(x, _)| x)
                {
                    let baby = self.entries[index].1 as u128;
                    for candidate in [add(giant, baby, N), sub(giant, baby, N)] {
                        if G.times(candidate) == target {
                            return Ok((Some(candidate), steps));
                        }
                    }
                }
            }
        }
        Err("BSGS exhausted the full group without a solution".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bsgs_handles_baby_giant_and_negated_boundaries() {
        if BITS > 52 {
            return;
        }
        let table = Bsgs::build(8).unwrap();
        for scalar in [1, 255, 256, 257, 512, 513, 1023, N - 1, N - 256] {
            assert_eq!(table.solve(G.times(scalar), 2.).unwrap().0, Some(scalar));
        }
    }
}
